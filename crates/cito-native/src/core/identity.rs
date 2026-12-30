use super::primitives::clean_host_display;
use crate::core::primitives::{scoped_id, split_scoped_id};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The machine hostname, independent of Cito's display-name overrides.
pub fn os_host_name() -> String {
    let mut bytes = [0u8; 256];
    // SAFETY: gethostname writes at most the provided buffer; leave a final NUL.
    if unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len() - 1) } == 0 {
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        let name = String::from_utf8_lossy(&bytes[..end]);
        if !name.trim().is_empty() {
            return name.into_owned();
        }
    }
    "localhost".into()
}

/// Resolve the display name from the environment, a validated config override, or the OS.
pub fn effective_host_name(config_host_name: Option<&str>) -> String {
    resolve_host_name(
        std::env::var("CITO_HOST_NAME").ok().as_deref(),
        config_host_name,
        os_host_name,
    )
}

/// Keep the daemon's applied name distinct from the saved override it reports.
pub(super) fn host_name_status(configured: Option<&str>, applied: Option<&str>) -> Value {
    let environment = std::env::var("CITO_HOST_NAME")
        .ok()
        .filter(|name| !name.is_empty());
    let os_default = os_host_name();
    let effective = applied.map_or_else(
        || resolve_host_name(environment.as_deref(), configured, || os_default.clone()),
        str::to_owned,
    );
    json!({"effective":effective,"configured":configured,"os_default":os_default,"environment":environment})
}

fn resolve_host_name(
    env_host_name: Option<&str>,
    config_host_name: Option<&str>,
    os_name: impl FnOnce() -> String,
) -> String {
    if let Some(name) = env_host_name
        .filter(|name| !name.is_empty())
        .or_else(|| config_host_name.filter(|name| !name.is_empty()))
    {
        return name.to_owned();
    }
    clean_host_display(&os_name()).to_owned()
}

pub fn normalize_slug(raw: &str) -> String {
    match normalize_hub_name(raw) {
        Some(mut slug) => {
            slug.make_ascii_lowercase();
            slug
        }
        None => "user".into(),
    }
}

pub(super) fn resolve_explicit_hub_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    // Do not silently turn an overlong explicit name into a different saved profile.
    if name.chars().count() > 32 {
        return None;
    }
    if crate::core::primitives::validate_hub_name(name) {
        return Some(name.to_owned());
    }
    // Only an explicit `local` can select the reserved Hub; callers enforce its URL rules.
    normalize_hub_name(name)
        .filter(|name| name != "local" && crate::core::primitives::validate_hub_name(name))
}

pub(super) fn normalize_hub_name(raw: &str) -> Option<String> {
    let mut out = String::new();
    for ch in raw.chars() {
        if out.len() == 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    if out.ends_with('-') {
        out.pop();
    }
    (!out.is_empty()).then_some(out)
}
pub(crate) fn domain_slug(host: &str) -> Option<String> {
    let host = host.trim_end_matches('.');
    let mut labels = host
        .split('.')
        .filter(|s| s.bytes().any(|b| b.is_ascii_alphanumeric()))
        .peekable();
    let mut label = labels.next()?;
    if !host.ends_with(".local") && !host.ends_with(".ts.net") {
        while matches!(
            label,
            "cito" | "auth" | "sso" | "id" | "login" | "internal" | "corp" | "www"
        ) {
            let Some(next) = labels.next() else { break };
            if labels.peek().is_none() {
                break;
            }
            label = next;
        }
    }
    Some(normalize_slug(label))
}

pub(crate) fn hub_name_from_url(raw: &str) -> String {
    url::Url::parse(raw.trim())
        .ok()
        .and_then(|url| match url.host()? {
            url::Host::Domain(host) => domain_slug(host),
            url::Host::Ipv4(ip) => {
                let octets = ip.octets();
                Some(
                    if ip.is_private() {
                        "lan"
                    } else if octets[0] == 100 && (64..=127).contains(&octets[1]) {
                        "tailscale"
                    } else {
                        "remote"
                    }
                    .into(),
                )
            }
            _ => None,
        })
        .unwrap_or_else(|| "remote".into())
}

fn legacy_digest(principal: &str, harness: &str, session: &str) -> [u8; 32] {
    Sha256::digest(format!("cito-v2|{principal}|{harness}|{session}")).into()
}
fn hex_id(hash: &[u8; 32]) -> String {
    format!(
        "c_{}",
        hash[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}
pub fn listener_id(principal: &str, harness: &str, session: &str) -> String {
    let parts = [principal, harness, session];
    if !parts.iter().any(|part| part.contains('|')) {
        return hex_id(&legacy_digest(principal, harness, session));
    }
    let mut digest = Sha256::new();
    digest.update(b"cito-v3|");
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    hex_id(&digest.finalize().into())
}
/// Candidate keys preserve existing registrations when the wire's hash representation changes.
pub fn listener_id_candidates(identity: &Value, harness: &str, session: &str) -> Vec<String> {
    let principal = string(identity, "principal_id");
    let mut principals = vec![principal.to_string()];
    if let Some(legacy) = identity["legacy_principal_id"].as_str() {
        principals.push(legacy.to_string());
    } else if let Some(alias) = alternate_oidc_principal(principal) {
        principals.push(alias);
    }
    let mut ids = Vec::new();
    for principal in principals {
        let bytes = legacy_digest(&principal, harness, session);
        for id in [listener_id(&principal, harness, session), hex_id(&bytes)] {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut legacy = String::from("c_");
        let mut bits: u32 = 0;
        let mut available = 0;
        for byte in &bytes[..8] {
            bits = (bits << 8) | u32::from(*byte);
            available += 8;
            while available >= 5 && legacy.len() < 14 {
                available -= 5;
                legacy.push(
                    b"abcdefghijklmnopqrstuvwxyz234567"[((bits >> available) & 31) as usize]
                        as char,
                );
            }
        }
        if !ids.contains(&legacy) {
            ids.push(legacy);
        }
    }
    ids
}

/// Readable aliases are presentation-only; storage and fencing retain canonical IDs.
pub fn readable_alias(raw: &str) -> Option<(&str, Option<&str>, &str)> {
    let (owner, prefix) = raw.split_once('#')?;
    if prefix.is_empty()
        || prefix.len() > 16
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return None;
    }
    let (user, harness) = owner
        .split_once('/')
        .map_or((owner, None), |(u, h)| (u, Some(h)));
    if !crate::core::primitives::validate_user(user)
        || harness.is_some_and(|h| !crate::core::primitives::validate_harness_id(h))
    {
        return None;
    }
    Some((user, harness, prefix))
}

pub(crate) fn is_live_peer(row: &Value, now: u64) -> bool {
    // A fresh local registration can precede the Hub's attachment lease update.
    row["status"] == "ACTIVE"
        || matches!(
            super::lease::evaluate_node_lease(row, now),
            "ACTIVE" | "DISCONNECTED_RETAINED"
        )
}

pub fn principal_ids_equal(a: &str, b: &str) -> bool {
    !a.is_empty()
        && (a == b
            || normalize_legacy_principal(a).as_deref().unwrap_or(a)
                == normalize_legacy_principal(b).as_deref().unwrap_or(b))
}

/// Prefer an exact username across the directory before trying readable slug aliases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HumanHandleMatch {
    Slug,
    Exact,
}

/// `handle` excludes the @. Only the reserved self handle selects by principal.
pub fn match_human_handle(handle: &str, row: &Value, is_self: bool) -> Option<HumanHandleMatch> {
    if row["harness"] != "human" || handle.is_empty() {
        return None;
    }
    if handle.eq_ignore_ascii_case("self") {
        return is_self.then_some(HumanHandleMatch::Exact);
    }
    let user = string(row, "owner_user");
    if user.eq_ignore_ascii_case(handle) {
        Some(HumanHandleMatch::Exact)
    } else {
        (!user.is_empty() && normalize_slug(user) == normalize_slug(handle))
            .then_some(HumanHandleMatch::Slug)
    }
}

pub fn display_address(hub: &str, default_hub: &str, row: &Value, peers: &[Value]) -> String {
    display_address_for(hub, default_hub, row, peers, &Value::Null)
}

/// Include the viewer even when its Human node is absent from this directory page.
pub fn display_address_for(
    hub: &str,
    default_hub: &str,
    row: &Value,
    peers: &[Value],
    viewer: &Value,
) -> String {
    let user = normalize_slug(string(row, "owner_user"));
    let harness = string(row, "harness");
    let id = string(row, "listener_id");
    let suffix = if canonical_node_id(id).is_ok() {
        id.strip_prefix("c_").unwrap_or("")
    } else {
        ""
    };
    let address = if user == "self" {
        public_listener_id(&user, id)
    } else if harness == "human" {
        let handle = string(row, "owner_user");
        let address = format!("@{handle}");
        let different = |peer: &Value| {
            !principal_ids_equal(string(row, "principal_id"), string(peer, "principal_id"))
        };
        let shadowed =
            handle.eq_ignore_ascii_case(string(viewer, "owner_user")) && different(viewer);
        if human_handle(&address).is_none()
            || handle.chars().any(char::is_whitespace)
            || shadowed
            || peers.iter().any(|peer| {
                !same_node_id(id, string(peer, "listener_id"))
                    && different(peer)
                    && match_human_handle(handle, peer, false).is_some()
            })
        {
            public_listener_id(&user, id)
        } else {
            address
        }
    } else {
        let mut chosen = None;
        for length in [4, 8, 12, 16] {
            let prefix = &suffix[..suffix.len().min(length)];
            if prefix.is_empty() {
                break;
            }
            // The projected row may precede directory-cache enrollment. Count it
            // exactly once even when peers contains duplicate canonical rows.
            let mut candidates = std::collections::HashSet::from([string(row, "listener_id")]);
            candidates.extend(
                peers
                    .iter()
                    .filter(|p| {
                        normalize_slug(string(p, "owner_user")) == user
                            && string(p, "harness") == harness
                            && is_live_peer(
                                p,
                                super::lease::registration_now(p, crate::support::now_ms()),
                            )
                            && string(p, "listener_id")
                                .strip_prefix("c_")
                                .is_some_and(|s| s.starts_with(prefix))
                    })
                    .map(|p| string(p, "listener_id")),
            );
            if candidates.len() <= 1 || (length == 12 && suffix.len() == 12) {
                chosen = Some(prefix);
                break;
            }
        }
        match chosen {
            Some(fp) => format!("{user}/{harness}#{fp}"),
            None => public_listener_id(&user, string(row, "listener_id")),
        }
    };
    if hub == default_hub {
        address
    } else {
        qualify_address(hub, address)
    }
}

pub(super) fn qualify_address(hub: &str, address: String) -> String {
    if split_scoped_id(&address).is_some_and(|(name, _)| name == hub) {
        address
    } else {
        scoped_id(hub, &address, true)
    }
}

pub(super) fn normalize_legacy_principal(id: &str) -> Option<String> {
    let (issuer, subject) = id.split_once('#')?;
    (!issuer.contains('|') && crate::core::primitives::validate_oidc_url(issuer, true).is_ok())
        .then(|| format!("oidc:{issuer}|{subject}"))
}

pub(super) fn alternate_oidc_principal(id: &str) -> Option<String> {
    if let Some(canonical) = id.strip_prefix("oidc:") {
        let (issuer, subject) = canonical.split_once('|')?;
        let legacy = format!("{issuer}#{subject}");
        (normalize_legacy_principal(&legacy).as_deref() == Some(id)).then_some(legacy)
    } else {
        normalize_legacy_principal(id)
    }
}

pub(super) fn same_node_id(a: &str, b: &str) -> bool {
    !a.is_empty()
        && (a == b || canonical_node_id(a).is_ok_and(|id| canonical_node_id(b).as_ref() == Ok(&id)))
}

pub(super) fn format_signal_reference(hub: &str, id: &str, qualify: bool) -> String {
    if id.is_empty() {
        String::new()
    } else if id.starts_with("batch_") {
        format!("signal/{}", scoped_id(hub, id, true))
    } else {
        scoped_id(hub, id, qualify)
    }
}

// Raw wire IDs preserve whitespace as part of their identity.
pub(super) fn valid_raw_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
}

fn split_hub(reference: &str) -> Option<(&str, &str)> {
    split_scoped_id(reference).filter(|(hub, _)| crate::core::primitives::valid_saved_hub_name(hub))
}

/// Distinguishes an invalid marked ID from a reference that is not marked.
pub(super) fn parse_marked_signal_reference(
    reference: &str,
) -> Option<Result<(&str, &str), &'static str>> {
    let (hub, raw) = split_hub(reference.strip_prefix("signal/")?)?;
    Some(if valid_raw_id(raw) {
        Ok((hub, raw))
    } else {
        Err("INVALID_INPUT: in_reply_to must contain 1..128 UTF-8 bytes after removing the Hub prefix")
    })
}

/// Only reserved, class-specific address syntax makes a colon a routing delimiter.
/// Callers keep the entire original string for opaque or legacy keys on `None`.
#[derive(Clone, Copy, Debug)]
pub enum ReferenceClass {
    Signal,
    Listener,
}

impl ReferenceClass {
    pub fn split_qualified(self, reference: &str) -> Option<(&str, &str)> {
        if let (Self::Signal, Some(parsed)) = (self, parse_marked_signal_reference(reference)) {
            return parsed.ok();
        }
        let (hub, raw) = split_hub(reference)?;
        let valid = match self {
            Self::Signal => raw.strip_prefix("sig_").is_some_and(|id| {
                id.len() == 32
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }),
            Self::Listener => {
                canonical_node_id(raw).is_ok()
                    || readable_alias(raw).is_some()
                    || human_handle(raw).is_some()
            }
        };
        valid.then_some((hub, raw))
    }
}

// Older inbox projections wrap opaque signal keys in a known Hub's name.
// Outside that context a colon in an opaque key is data, not a routing instruction.
pub(super) fn signal_reference(
    reference: &str,
    legacy_hub: impl FnOnce(&str) -> bool,
) -> Option<(Option<&str>, &str)> {
    if let Some(parsed) = parse_marked_signal_reference(reference) {
        return parsed.ok().map(|(hub, id)| (Some(hub), id));
    }
    let (hub, id) = ReferenceClass::Signal
        .split_qualified(reference)
        .or_else(|| split_hub(reference).filter(|(hub, _)| legacy_hub(hub)))
        .map_or((None, reference), |(hub, id)| (Some(hub), id));
    valid_raw_id(id).then_some((hub, id))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InboxAckSelector<'a> {
    Signal {
        hub: Option<&'a str>,
        id: &'a str,
        seq: Option<i64>,
    },
    Batch {
        hub: &'a str,
        id: &'a str,
    },
    LegacyBatchOrSignal {
        hub: Option<&'a str>,
        id: &'a str,
    },
}

pub(super) const AMBIGUOUS_ACK_PUBLICATION: &str =
    "INVALID_INPUT: Ambiguous ack ID across publications; use a signal_id and seq";

impl<'a> InboxAckSelector<'a> {
    pub(super) fn reference(value: &'a Value) -> Option<&'a str> {
        value.as_str().or_else(|| value["signal_id"].as_str())
    }

    pub(super) fn parse_value(
        value: &'a Value,
        legacy_hub: impl FnOnce(&str) -> bool,
    ) -> Option<Self> {
        let reference = Self::reference(value)?;
        if value.is_string() {
            return Self::parse(reference, legacy_hub);
        }
        let seq = value["seq"].as_i64().filter(|&seq| seq > 0)?;
        if value.as_object()?.len() != 2 {
            return None;
        }
        let (hub, id) = signal_reference(reference, legacy_hub)?;
        Some(Self::Signal {
            hub,
            id,
            seq: Some(seq),
        })
    }

    fn parse(reference: &'a str, legacy_hub: impl FnOnce(&str) -> bool) -> Option<Self> {
        if let Some((hub, id)) = reference.strip_prefix("batch/").and_then(split_hub) {
            return valid_raw_id(id).then_some(Self::Batch { hub, id });
        }
        let (hub, id) = signal_reference(reference, legacy_hub)?;
        if id.starts_with("batch_") && !reference.starts_with("signal/") {
            Some(Self::LegacyBatchOrSignal { hub, id })
        } else {
            Some(Self::Signal { hub, id, seq: None })
        }
    }
}

/// Directory handles can contain display characters outside the local config username grammar.
pub fn human_handle(address: &str) -> Option<&str> {
    let handle = address.strip_prefix('@')?;
    (!handle.is_empty()
        && handle.chars().count() <= 64
        && !handle
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '@' | '/')))
    .then_some(handle)
}

pub fn canonical_node_id(raw: &str) -> Result<String, String> {
    let suffix = if let Some(suffix) = raw.strip_prefix("c_") {
        suffix
    } else {
        let (slug, suffix) = raw
            .rsplit_once('-')
            .ok_or("INVALID_INPUT: Invalid Node address")?;
        if slug.is_empty()
            || slug.len() > 64
            || !slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("INVALID_INPUT: Invalid Node address".into());
        }
        suffix
    };
    if !(suffix.len() == 16
        && suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || suffix.len() == 12
            && suffix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)))
    {
        return Err("INVALID_INPUT: Invalid Node address".into());
    }
    Ok(format!("c_{suffix}"))
}

pub fn public_listener_id(slug: &str, id: &str) -> String {
    format!(
        "{}-{}",
        normalize_slug(slug),
        id.strip_prefix("c_").unwrap_or(id)
    )
}
pub fn principal(user: &str) -> Value {
    json!({"principal_id":format!("none#{}",user.to_ascii_lowercase()),"owner_user":user.to_ascii_lowercase()})
}
pub fn hash(raw: &str) -> String {
    Sha256::digest(raw.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn is_single_line_control(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Strip formatting controls from single-line display fields, not message bodies.
pub fn sanitize_single_line_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !is_single_line_control(*c))
        .collect()
}

pub fn sanitize_message(raw: &str) -> Result<String, String> {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t') || c.is_whitespace())
        .collect();
    if clean.trim().is_empty() || raw.chars().count() > 65_536 {
        Err("INVALID_INPUT: message must contain 1..65,536 characters".into())
    } else {
        Ok(clean.trim().to_string())
    }
}
pub fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
pub fn iso(ms: u64) -> String {
    let seconds = (ms / 1000) as libc::time_t;
    // SAFETY: tm is initialized by reentrant conversion and output buffer is fixed and sized.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::gmtime_r(&seconds, &mut tm).is_null() {
            return format!("{ms}");
        }
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            ms % 1000
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_name_precedence_only_strips_the_os_fallback() {
        let (_, _, rest) = crate::core::config::try_normalize_existing_config(Some(
            r#"{"host_name":" Workstation.local "}"#,
        ))
        .unwrap();
        let saved = rest["host_name"].as_str();
        let os = || "device.local".into();
        assert_eq!(resolve_host_name(Some("env.local"), saved, os), "env.local");
        assert_eq!(
            resolve_host_name(Some(""), saved, os),
            " Workstation.local "
        );
        assert_eq!(resolve_host_name(None, Some(""), os), "device");
        assert_eq!(
            resolve_host_name(None, None, || "studio.local.example.com".into()),
            "studio.local.example.com"
        );
    }

    #[test]
    fn host_name_changes_do_not_change_listener_ids_or_readable_addresses() {
        let id = listener_id("none#alice", "agent", "session");
        let mut row = json!({"listener_id":id,"principal_id":"none#alice","owner_user":"alice","harness":"agent","host_name":"Old"});
        let before = display_address("work", "local", &row, &[]);
        let candidates = listener_id_candidates(&row, "agent", "session");
        row["host_name"] = json!("New");
        assert_eq!(listener_id_candidates(&row, "agent", "session"), candidates);
        assert_eq!(display_address("work", "local", &row, &[]), before);
        assert!(before.starts_with("work:alice/agent#"));
    }

    #[test]
    fn slugs_and_node_ids() {
        assert_eq!(normalize_slug("Alice._Smith"), "alice-smith");
        assert_eq!(normalize_slug("___"), "user");
        assert_eq!(listener_id("p", "human", "default"), "c_5305ba8fab061fe4");
        let ids: std::collections::HashSet<_> =
            [("p|q", "r", "s"), ("p", "q|r", "s"), ("p", "q", "r|s")]
                .into_iter()
                .map(|(p, h, s)| {
                    let candidates = listener_id_candidates(&json!({"principal_id":p}), h, s);
                    assert!(candidates.iter().any(|id| id == "c_2f5266e8ba2c66be"));
                    assert_eq!(candidates[0], listener_id(p, h, s));
                    candidates[0].clone()
                })
                .collect();
        assert_eq!(ids.len(), 3);
    }
    #[test]
    fn readable_addresses_preserve_hub_routing_and_disambiguate_live_collisions() {
        let row = |id: &str| json!({"listener_id":id,"owner_user":"Alice","harness":"agent","state":"ACTIVE","updated_at_ms":crate::plugins::now_ms()});
        let first = row("c_abcd123456789012");
        let second = row("c_abcd987654321098");
        assert_eq!(
            display_address("work", "work", &first, std::slice::from_ref(&first)),
            "alice/agent#abcd"
        );
        assert_eq!(
            display_address("local", "work", &first, &[first.clone(), second]),
            "local:alice/agent#abcd1234"
        );
        assert_eq!(
            display_address("work", "work", &first, &[row("c_abcd987654321098")]),
            "alice/agent#abcd1234"
        );
        assert_eq!(
            display_address("work", "work", &first, &[first.clone(), first.clone()]),
            "alice/agent#abcd"
        );
        for (other, expected) in [
            ("c_abcd123498765432", "alice/agent#abcd12345678"),
            ("c_abcd123456789099", "alice/agent#abcd123456789012"),
        ] {
            assert_eq!(
                display_address("work", "work", &first, &[row(other)]),
                expected
            );
        }
        let mut stale = first.clone();
        stale["state"] = json!("UNLISTENED");
        assert_eq!(
            display_address("work", "work", &first, &[stale, row("c_abcd987654321098")]),
            "alice/agent#abcd1234"
        );
        let mut expired = row("c_abcd987654321098");
        expired["updated_at_ms"] = json!(crate::plugins::now_ms() - 1_800_001);
        assert_eq!(
            display_address("work", "work", &first, &[expired]),
            "alice/agent#abcd"
        );
        let legacy = row("c_abcdefabcdef");
        let extended = row("c_abcdefabcdef1234");
        let peers = [legacy.clone(), extended.clone()];
        assert_eq!(
            display_address("work", "work", &legacy, &peers),
            "alice/agent#abcdefabcdef"
        );
        assert_eq!(
            display_address("work", "work", &extended, &peers),
            "alice/agent#abcdefabcdef1234"
        );
        assert_eq!(
            display_address(
                "local",
                "work",
                &json!({"harness":"human","owner_user":"alice"}),
                &[]
            ),
            "local:@alice"
        );
        for (owner, harness) in [("self", "human"), ("SELF.", "agent")] {
            let row =
                json!({"owner_user":owner,"harness":harness,"listener_id":"c_abcd123456789012"});
            assert_eq!(
                display_address("work", "local", &row, &[]),
                "work:self-abcd123456789012"
            );
        }
        assert!(readable_alias("alice/agent#abcd").is_some());
        assert!(readable_alias("agent#abcd").is_some());
        assert!(readable_alias("alice/agent#").is_none());
        assert!(readable_alias("SELF/agent#abcd").is_none());
    }
    #[test]
    fn human_addresses_disambiguate_principals_and_absent_viewer_nodes() {
        let row = |principal: &str, owner: &str| json!({"listener_id":listener_id(principal,"human","default"), "principal_id":principal,"owner_user":owner,"harness":"human"});
        let first = row("oidc:https://id.example.com|a", "Alice");
        let legacy = row("https://id.example.com#a", "alice");
        let other = row("oidc:https://id.example.com|b", "ALICE");
        let canonical = public_listener_id("alice", string(&first, "listener_id"));
        assert_eq!(
            display_address("work", "work", &first, &[first.clone(), legacy]),
            "@Alice"
        );
        assert_eq!(
            display_address("work", "work", &first, std::slice::from_ref(&other)),
            canonical
        );
        assert_eq!(
            display_address_for("work", "local", &first, &[], &other),
            format!("work:{canonical}")
        );
        assert_eq!(
            display_address_for("work", "work", &first, &[], &first),
            "@Alice"
        );
        assert_eq!(
            match_human_handle("a.b", &row("b", "A-B"), false),
            Some(HumanHandleMatch::Slug)
        );
        assert_eq!(
            match_human_handle("alice", &first, false),
            Some(HumanHandleMatch::Exact)
        );
        assert_eq!(match_human_handle("SELF", &first, false), None);
        assert_eq!(
            match_human_handle("SELF", &first, true),
            Some(HumanHandleMatch::Exact)
        );
    }

    #[test]
    fn display_address_collision_liveness_matches_the_hub_clock() {
        let row =
            json!({"listener_id":"c_abcd123456789012","owner_user":"alice","harness":"agent"});
        let mut peer = json!({"listener_id":"c_abcd987654321098","owner_user":"alice","harness":"agent","state":"ACTIVE","updated_at_ms":1000,"server_now_ms":1001});
        assert!(is_live_peer(
            &peer,
            super::super::lease::registration_now(&peer, crate::plugins::now_ms())
        ));
        assert_eq!(
            display_address("work", "work", &row, &[peer.clone()]),
            "alice/agent#abcd1234"
        );
        peer["server_now_ms"] = json!(1_801_001);
        assert_eq!(
            super::super::lease::evaluate_node_lease(&peer, crate::plugins::now_ms()),
            "EXPIRED"
        );
        assert_eq!(
            display_address("work", "work", &row, &[peer]),
            "alice/agent#abcd"
        );
    }
    #[test]
    fn qualified_references_only_split_reserved_rhs_in_their_own_class() {
        let signal = format!("sig_{}", crate::support::random_hex(16));
        let node = listener_id("none#alice", "agent", "session");
        for (class, raw) in [
            (ReferenceClass::Signal, signal.as_str()),
            (ReferenceClass::Listener, node.as_str()),
            (ReferenceClass::Listener, "alice/agent#abcd"),
            (ReferenceClass::Listener, "@self"),
        ] {
            let reference = format!("work:{raw}");
            assert_eq!(class.split_qualified(&reference), Some(("work", raw)));
            assert_eq!(class.split_qualified(&format!("bad.hub:{raw}")), None);
        }
        assert!(ReferenceClass::Listener
            .split_qualified(&format!("work:{signal}"))
            .is_none());
        assert!(ReferenceClass::Signal
            .split_qualified(&format!("work:{node}"))
            .is_none());
        for raw in ["work:retry:1", "job:42", "work:sig_nonhex", "work:"] {
            for class in [ReferenceClass::Signal, ReferenceClass::Listener] {
                assert_eq!(class.split_qualified(raw), None);
            }
        }
    }

    #[test]
    fn signal_reference_preserves_nested_ids_and_pins_batch_like_signals() {
        let batch = "batch_x";
        for qualify in [false, true] {
            assert_eq!(format_signal_reference("local", "", qualify), "");
            assert_eq!(
                format_signal_reference("local", batch, qualify),
                "signal/local:batch_x"
            );
            for id in [
                batch,
                "signal/work:batch_x",
                "batch/work:batch_x",
                "nested:id",
            ] {
                let reference = format_signal_reference("local", id, qualify);
                assert_eq!(
                    signal_reference(&reference, |hub| hub == "local"),
                    Some((Some("local"), id))
                );
                assert_eq!(
                    InboxAckSelector::parse(&reference, |hub| hub == "local"),
                    Some(InboxAckSelector::Signal {
                        hub: Some("local"),
                        id,
                        seq: None,
                    })
                );
            }
        }
        let raw = "é".repeat(64);
        let reference = format!("signal/work:{raw}");
        assert_eq!(
            ReferenceClass::Signal.split_qualified(&reference),
            Some(("work", raw.as_str()))
        );
        assert_eq!(ReferenceClass::Listener.split_qualified(&reference), None);
        for malformed in ["signal/work:".to_owned(), format!("{reference}x")] {
            assert_eq!(ReferenceClass::Signal.split_qualified(&malformed), None);
            assert_eq!(signal_reference(&malformed, |_| true), None);
            assert_eq!(InboxAckSelector::parse(&malformed, |_| true), None);
        }
        assert_eq!(
            ReferenceClass::Signal.split_qualified("signal/LOCAL:batch_x"),
            None
        );
        assert_eq!(
            InboxAckSelector::parse("batch/work:batch_x", |_| false),
            Some(InboxAckSelector::Batch {
                hub: "work",
                id: batch
            })
        );
        assert_eq!(
            InboxAckSelector::parse("work:batch_x", |hub| hub == "work"),
            Some(InboxAckSelector::LegacyBatchOrSignal {
                hub: Some("work"),
                id: batch
            })
        );
        assert_eq!(
            InboxAckSelector::parse(batch, |_| false),
            Some(InboxAckSelector::LegacyBatchOrSignal {
                hub: None,
                id: batch
            })
        );
    }

    #[test]
    fn single_line_fields_strip_controls_without_changing_other_unicode() {
        let mut text = "alphaé".to_owned();
        text.extend([
            '\r', '\n', '\0', '\t', '\u{85}', '\u{2028}', '\u{2029}', '\u{061c}', '\u{200e}',
            '\u{200f}',
        ]);
        text.extend('\u{202a}'..='\u{202e}');
        text.extend('\u{2066}'..='\u{2069}');
        text.push_str(" β");
        assert_eq!(sanitize_single_line_text(&text), "alphaé β");
        assert!(resolve_explicit_hub_name(&"w".repeat(33)).is_none());
    }

    #[test]
    fn message_validation() {
        for raw in ["\u{0}", "\u{0081}", " \u{0081}\t\u{0085}"] {
            assert_eq!(
                sanitize_message(raw),
                Err("INVALID_INPUT: message must contain 1..65,536 characters".into())
            );
        }
        for (raw, expected) in [
            ("a\u{0}\nb", "a\nb"),
            ("a\u{0081}b", "ab"),
            (" \ta\u{0081}b\u{2003}", "ab"),
            (
                "a\n\r\t\u{000b}\u{000c}\u{0085}b",
                "a\n\r\t\u{000b}\u{000c}\u{0085}b",
            ),
        ] {
            assert_eq!(sanitize_message(raw).as_deref(), Ok(expected));
        }
        assert!(sanitize_message(&"x".repeat(65537)).is_err());
        assert!(sanitize_message(&format!("{}\u{81}", "x".repeat(65536))).is_err());
    }
}
