//! Shared Hub endpoint and invite admission for setup and the daemon.
use crate::core::primitives::LOCAL_HUB_URL;
use crate::core::{
    config::{
        available_hub_name, canonicalize_hub_aliases, merge_hub_config, normalize_saved_hub_auth,
        unique_hub_at_endpoint, valid_advertised_name, validate_hub_draft, HubNameUse,
    },
    identity::{resolve_explicit_hub_name, string},
};
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(super) fn tailscale_host_from_status(status: &Value) -> Option<String> {
    if status["BackendState"] != "Running" || status["Self"]["Online"] == Value::Bool(false) {
        return None;
    }
    let dns = string(&status["Self"], "DNSName").trim_end_matches('.');
    if !dns.is_empty()
        && !dns.ends_with(".local")
        && status["CurrentTailnet"]["MagicDNSEnabled"] != Value::Bool(false)
    {
        return Some(dns.to_owned());
    }
    status["Self"]["TailscaleIPs"]
        .as_array()?
        .iter()
        .filter_map(|ip| ip.as_str()?.parse::<std::net::Ipv4Addr>().ok())
        .next()
        .map(|ip| ip.to_string())
}

#[derive(Debug)]
struct ProbeError;

fn tailscale_probe_command() -> Option<Command> {
    if cfg!(test)
        || tailscale_host_override().is_some()
        || std::env::var("CITO_DISABLE_TAILSCALE_PROBE").as_deref() == Ok("1")
    {
        return None;
    }
    // Exercise the real subprocess boundary in a debug fixture without invoking
    // an installed Tailscale app or taking the daemon out of headless mode.
    #[cfg(debug_assertions)]
    {
        if let Some(path) = std::env::var_os("CITO_TEST_TAILSCALE_BIN") {
            return Some(Command::new(path));
        }
        if std::env::var("CITO_UI_HEADLESS").as_deref() == Ok("1") {
            return None;
        }
    }
    Some(Command::new(
        [
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
        .unwrap_or("tailscale"),
    ))
}

fn probe_tailscale_status(mut command: Command) -> Result<Value, ProbeError> {
    command
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let check_shutdown = || {
        if super::signals::shutdown_requested() {
            Err("Daemon is shutting down".into())
        } else {
            Ok(())
        }
    };
    // Admission belongs to the daemon's owned worker. The runner's progress
    // callback cancels an already-admitted probe, then kills and reaps its group.
    check_shutdown().map_err(|_: String| ProbeError)?;
    read_tailscale_status(command, Some(&mut |_, _| check_shutdown()))
}

const TAILSCALE_STATUS_LIMIT: usize = 4 * 1024 * 1024;

fn read_tailscale_status(
    command: Command,
    progress: Option<&mut dyn FnMut(Duration, u32) -> Result<(), String>>,
) -> Result<Value, ProbeError> {
    let output = crate::support::run_piped_command(
        command,
        None,
        Duration::from_millis(500),
        [TAILSCALE_STATUS_LIMIT, 0],
        progress,
    )
    .map_err(|_| ProbeError)?
    .ok_or(ProbeError)?;
    if !output.status.success() {
        return Err(ProbeError);
    }
    serde_json::from_slice(&output.stdout).map_err(|_| ProbeError)
}

fn retain_confirmed_host(
    previous: Option<String>,
    probe: Result<Value, ProbeError>,
) -> Option<String> {
    match probe {
        Ok(status) if status["Self"]["Online"] == false => None,
        Ok(status) if status["BackendState"] == "Running" => {
            tailscale_host_from_status(&status).or(previous)
        }
        Ok(status)
            if status["BackendState"].as_str().is_some_and(|state| {
                matches!(
                    state,
                    "Stopped" | "NeedsLogin" | "NeedsMachineAuth" | "NoState"
                )
            }) =>
        {
            None
        }
        // An incomplete response carries no confirmed online/offline observation.
        _ => previous,
    }
}

static TAILSCALE_HOST: Mutex<Option<String>> = Mutex::new(None);

fn tailscale_host_override() -> Option<String> {
    let host = std::env::var("CITO_TAILSCALE_HOST").ok()?;
    let host = host.trim().trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_owned())
}

pub(super) fn tailscale_advertised_host() -> Option<String> {
    tailscale_host_override().or_else(|| TAILSCALE_HOST.lock().ok()?.clone())
}

/// Called only by the daemon's owned host worker, after releasing service locks.
/// Return the next refresh time only if a probe was attempted.
pub(super) fn refresh_tailscale_advertisement(
    wants_probe: impl FnOnce() -> bool,
) -> Option<Instant> {
    let command = tailscale_probe_command()?;
    if !wants_probe() {
        return None;
    }
    let next = Instant::now() + Duration::from_secs(30);
    let probe = probe_tailscale_status(command);
    if let Ok(mut host) = TAILSCALE_HOST.lock() {
        *host = retain_confirmed_host(host.take(), probe);
    }
    super::signals::wake_daemon();
    Some(next)
}

pub(super) fn unspecified_bind(bind: &str) -> bool {
    bind.is_empty() || bind.parse::<IpAddr>().is_ok_and(|ip| ip.is_unspecified())
}

pub(super) fn advertised_hub_hosts(bind: &str) -> (String, Option<String>, String) {
    let lan = lan_advertised_host(bind);
    // Only wildcard listeners can offer a Tailscale alternative. Use the same
    // probe snapshot for that alternative and the preferred endpoint.
    let tailscale = unspecified_bind(bind)
        .then(tailscale_advertised_host)
        .flatten();
    let endpoint = tailscale.clone().unwrap_or_else(|| lan.clone());
    (endpoint, tailscale, lan)
}

fn lan_advertised_host(bind: &str) -> String {
    if !unspecified_bind(bind) {
        return bind.into();
    }
    let ipv6 = bind.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6());
    let (wildcard, destination) = if ipv6 {
        ("[::]:0", "[2001:db8::1]:9")
    } else {
        ("0.0.0.0:0", "192.0.2.1:9")
    };
    // A UDP connect selects a route's source address without sending traffic.
    let routed_ip = UdpSocket::bind(wildcard)
        .ok()
        .and_then(|socket| {
            socket.connect(destination).ok()?;
            socket.local_addr().ok().map(|address| address.ip())
        })
        .filter(|ip| usable_lan_address(*ip));
    if let Some(ip) = routed_ip {
        return ip.to_string();
    }
    // Fall back to a local interface, not synchronous hostname resolution
    // from the Settings projection. A loopback-only host advertises loopback.
    let mut list = std::ptr::null_mut();
    // SAFETY: getifaddrs owns the linked list until the matching freeifaddrs.
    unsafe {
        if libc::getifaddrs(&mut list) == 0 {
            let mut cursor = list;
            let mut fallback = None;
            while let Some(interface) = cursor.as_ref() {
                cursor = interface.ifa_next;
                if interface.ifa_flags & libc::IFF_UP as u32 == 0 {
                    continue;
                }
                let Some(address) = interface.ifa_addr.as_ref() else {
                    continue;
                };
                let ip = match address.sa_family as i32 {
                    libc::AF_INET if !ipv6 => {
                        let addr = &*interface.ifa_addr.cast::<libc::sockaddr_in>();
                        IpAddr::from(addr.sin_addr.s_addr.to_ne_bytes())
                    }
                    libc::AF_INET6 if ipv6 => {
                        let addr = &*interface.ifa_addr.cast::<libc::sockaddr_in6>();
                        IpAddr::from(addr.sin6_addr.s6_addr)
                    }
                    _ => continue,
                };
                if usable_lan_address(ip) {
                    fallback = Some(ip);
                    break;
                }
            }
            libc::freeifaddrs(list);
            if let Some(ip) = fallback {
                return ip.to_string();
            }
        }
    }
    if ipv6 { "::1" } else { "127.0.0.1" }.into()
}

fn usable_lan_address(ip: IpAddr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local() || ip.to_ipv4_mapped().is_some())
}

pub(super) const OWN_HUB_ERROR: &str = "INVALID_INPUT: This invite code belongs to this host's own shared Hub (already active as 'local'). Use it in Cito on another host to connect.";

fn reaches(bind: IpAddr, ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    bind.to_canonical() == ip
        || (bind.is_unspecified()
            && (bind.is_ipv4() == ip.is_ipv4()
                || (bind.is_ipv6()
                    && UdpSocket::bind("[::]:0")
                        .and_then(|s| s.connect("[::ffff:127.0.0.1]:9"))
                        .is_ok()))
            && (ip.is_loopback() || UdpSocket::bind((ip, 0)).is_ok()))
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(super) struct HostLookup(String, SocketAddr);

impl HostLookup {
    pub(super) const BUDGET: Duration = Duration::from_secs(2);

    /// System DNS has no portable cancellation. Only an owned lookup enters
    /// a detached call; bound both caller wait and outstanding resolver threads.
    pub(super) fn resolve_until(&self, deadline: Instant) -> Result<bool, String> {
        #[cfg(test)]
        if let Some(ip) = super::daemon::tests::resolve_self_join_host(&self.0, self.1.port()) {
            return Ok(reaches(self.1.ip(), ip));
        }
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
        struct Permit;
        impl Drop for Permit {
            fn drop(&mut self) {
                IN_FLIGHT.fetch_sub(1, Relaxed);
            }
        }
        let unavailable = || "UNAVAILABLE: Shared Hub DNS resolution did not finish".to_owned();
        if Instant::now() >= deadline {
            return Err(unavailable());
        }
        #[allow(
            deprecated,
            reason = "Keep compatibility with the pinned Rust toolchain"
        )]
        let admission = IN_FLIGHT.fetch_update(Relaxed, Relaxed, |n| (n < 16).then_some(n + 1));
        admission.map_err(|_| unavailable())?;
        let permit = Permit;
        let lookup = self.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("cito-host-dns".into())
            .spawn(move || {
                let _permit = permit;
                let _ = tx.send(lookup.resolve());
            })
            .map_err(|_| unavailable())?;
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| unavailable())
    }

    fn resolve(&self) -> bool {
        let (host, port) = (self.0.as_str(), self.1.port());
        #[cfg(test)]
        if let Some(ip) = super::daemon::tests::resolve_self_join_host(host, port) {
            return reaches(self.1.ip(), ip);
        }
        (host, port)
            .to_socket_addrs()
            .is_ok_and(|mut addrs| addrs.any(|a| reaches(self.1.ip(), a.ip())))
    }
}

pub(super) fn is_own_host_hub_url(url_str: &str, address: Option<SocketAddr>) -> bool {
    classify_host(url_str, address).unwrap_or_else(|lookup| lookup.resolve())
}

// IP literals are decidable at admission. Only possible self hostnames need DNS.
pub(super) fn classify_host(
    url_str: &str,
    address: Option<SocketAddr>,
) -> Result<bool, HostLookup> {
    let Some(address) = address else {
        return Ok(false);
    };
    let Ok(url) = url::Url::parse(url_str) else {
        return Ok(false);
    };
    if url.port_or_known_default() != Some(address.port()) {
        return Ok(false);
    }
    let Some(host) = url.host_str() else {
        return Ok(false);
    };
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    if let Ok(ip) = host.parse() {
        return Ok(reaches(address.ip(), ip));
    }
    // Any same-port DNS alias can resolve to the shared listener. The daemon
    // resolves these lookups outside the service and publication locks.
    Err(HostLookup(host.to_owned(), address))
}

pub(super) fn remote_endpoint(hub: &Value) -> Option<String> {
    crate::core::primitives::canonical_hub_endpoint(string(hub, "url"))
        .ok()
        .filter(|endpoint| endpoint != LOCAL_HUB_URL)
}

pub(super) fn duplicate_hub_error(existing: &str) -> String {
    format!("INVALID_INPUT: Hub URL is already configured under '{existing}'")
}

pub(crate) fn validate_hub_edit(
    raw: &Value,
    live_port: Option<u16>,
    edited: Option<&str>,
) -> Result<(), String> {
    let (_, hubs, rest) =
        crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
    let host = rest.get("host_hub").unwrap_or(&Value::Null);
    let address = if live_port.is_some() || host["enabled"] == true {
        host["bind"]
            .as_str()
            .unwrap_or("0.0.0.0")
            .parse()
            .ok()
            .map(|ip| {
                SocketAddr::new(
                    ip,
                    live_port.unwrap_or_else(|| {
                        host["port"]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .unwrap_or(4291)
                    }),
                )
            })
    } else {
        None
    };
    validate_endpoints(raw, hubs, edited, |url| {
        Ok(is_own_host_hub_url(url, address))
    })
}

pub(super) fn validate_hub_endpoints(
    raw: &Value,
    address: Option<SocketAddr>,
    edited: Option<&str>,
) -> Result<(), String> {
    validate_hub_endpoints_with(raw, edited, |url| Ok(is_own_host_hub_url(url, address)))
}

pub(super) fn validate_hub_endpoints_with(
    raw: &Value,
    edited: Option<&str>,
    own: impl Fn(&str) -> Result<bool, String>,
) -> Result<(), String> {
    let (_, hubs, _) = crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
    validate_endpoints(raw, hubs, edited, own)
}

fn validate_endpoints(
    raw: &Value,
    hubs: serde_json::Map<String, Value>,
    edited: Option<&str>,
    own: impl Fn(&str) -> Result<bool, String>,
) -> Result<(), String> {
    let global_user = std::env::var("CITO_USER")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .or_else(|| raw["user"].as_str().map(str::to_owned))
        .or_else(|| std::env::var("USER").ok())
        .unwrap_or_else(|| "user".into());
    let mut endpoints = std::collections::HashMap::new();
    for (name, hub) in &hubs {
        if hub["enabled"] == false {
            continue;
        }
        let Some(url) = remote_endpoint(hub) else {
            continue;
        };
        if name != "local" && own(url.as_str())? {
            return Err(OWN_HUB_ERROR.into());
        }
        let user = hub["user"]
            .as_str()
            .unwrap_or(&global_user)
            .to_ascii_lowercase();
        let oidc =
            (hub["authMode"] == "oidc").then(|| (string(hub, "issuer"), string(hub, "clientId")));
        if let Some(existing) = endpoints.insert((url, user, oidc), name.as_str()) {
            // Report the incumbent even when a newly submitted name sorts first.
            return Err(duplicate_hub_error(if Some(existing) == edited {
                name
            } else {
                existing
            }));
        }
    }
    Ok(())
}

/// Keep instructions separate from the text that can be pasted into Add Hub.
pub struct HubInviteExport {
    pub invite: String,
    pub notice: Option<&'static str>,
}

pub fn format_hub_invite(
    url: &str,
    auth_mode: &str,
    token: Option<&str>,
    include_token: bool,
) -> Result<HubInviteExport, String> {
    let url = crate::core::primitives::validate_nats_url(url)?;
    if url == LOCAL_HUB_URL {
        return Err("INVALID_INPUT: An invite requires a remote Hub URL".into());
    }
    let safe_word = |word: &str| {
        !word.starts_with('-')
            && word.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'_' | b'-' | b'.' | b':' | b'/' | b'%' | b'@' | b'+' | b'='
                    )
            })
    };
    let mut invite = json!({"url":url,"auth_mode":auth_mode});
    let mut command = format!("cito setup --url {url} --auth {auth_mode}");
    let mut shell_safe = safe_word(&url);
    let notice = match auth_mode {
        "oidc" => None,
        "none" => Some("No Auth: share this invite only on a private network."),
        "token" if include_token => {
            let token = token
                .filter(|t| super::config::valid_hub_token(t))
                .ok_or("INVALID_INPUT: No valid shared access token is available to export")?;
            invite["token"] = json!(token);
            shell_safe &= safe_word(token);
            if shell_safe {
                command.push_str(" --token ");
                command.push_str(token);
            }
            Some("This invite contains a shared access token. Share it only with intended recipients.")
        }
        "token" => {
            shell_safe = false;
            Some("Redacted invite template: paste into Add Hub and enter the access token separately.")
        }
        _ => return Err("INVALID_INPUT: Unknown Hub auth mode".into()),
    };
    Ok(HubInviteExport {
        invite: if shell_safe {
            command
        } else {
            invite.to_string()
        },
        notice,
    })
}

pub(super) fn parse_hub_invite(raw: &str) -> Result<Value, String> {
    let raw = raw.trim();
    let invalid = || "INVALID_INPUT: Invalid hub invite".to_owned();
    let value = if raw.starts_with('{') {
        let mut value: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
        if value["edit"] == true || !value["original_name"].is_null() || value["reset_name"] == true
        {
            return Err(invalid());
        }
        let fields = value.as_object_mut().ok_or_else(invalid)?;
        if !fields.contains_key("url")
            || ["trust", "--trust", "config"]
                .iter()
                .any(|key| fields.contains_key(*key))
        {
            return Err(invalid());
        }
        for key in ["edit", "original_name", "reset_name"] {
            fields.remove(key);
        }
        value
    } else if raw.starts_with("http://") || raw.starts_with("https://") {
        json!({"url":raw})
    } else {
        // Join codes generated by Cito contain no shell quoting or expansion.
        // Reject malformed/unknown options rather than executing clipboard text.
        let mut words = raw.split_whitespace();
        if words.next() != Some("cito") || words.next() != Some("setup") {
            return Err(invalid());
        }
        let mut value = json!({});
        while let Some(word) = words.next() {
            if word == "--default" {
                value["set_default"] = json!(true);
                continue;
            }
            let (option, argument) = match word.split_once('=') {
                Some(pair) => pair,
                None => (word, words.next().ok_or_else(invalid)?),
            };
            let key = match option {
                "--hub" => "name",
                "--url" => "url",
                "--auth" => "auth_mode",
                "--token" => "token",
                "--issuer" => "issuer",
                "--client-id" => "client_id",
                "--redirect-port" => "redirect_port",
                "--user" => "user",
                _ => return Err(invalid()),
            };
            if argument.is_empty() || argument.starts_with("--") {
                return Err(invalid());
            }
            value[key] = if key == "redirect_port" {
                json!(argument.parse::<u16>().map_err(|_| invalid())?)
            } else {
                json!(argument)
            };
        }
        value
    };
    normalize_hub_invite(value)
}

fn normalize_hub_invite(mut value: Value) -> Result<Value, String> {
    let invalid = || "INVALID_INPUT: Invalid hub invite".to_owned();
    if value["name"].is_null() {
        value["name"] = value["hub"].clone();
    }
    let name = string(&value, "name");
    if !(value["name"].is_null() || value["name"].is_string())
        || name.trim().eq_ignore_ascii_case("local")
        || (!name.is_empty() && !name.chars().any(|c| c.is_ascii_alphanumeric()))
    {
        return Err(invalid());
    }
    canonicalize_hub_aliases(&mut value);
    if let Some(fields) = value.as_object_mut() {
        // An invite describes access, not the receiver's enrollment or visibility policy.
        fields.remove("autoListen");
        fields.remove("auto_listen");
        fields.remove("defaultSessionScope");
    }
    let url = crate::core::primitives::validate_nats_url(
        value["url"]
            .as_str()
            .ok_or("INVALID_INPUT: Hub URL must be a string")?,
    )?;
    if url == LOCAL_HUB_URL {
        return Err(invalid());
    }
    value["url"] = json!(url);
    value["op"] = json!("setup_save_hub");
    if value["set_default"].is_null() {
        value["set_default"] = json!(true);
    }
    Ok(value)
}

/// Only an unnamed, unmatched invite may take its name from discovery.
/// Both the patch and the draft can contain secrets. Project review fields explicitly.
pub(in crate::core) struct HubInvite<'a> {
    pub(super) patch: Value,
    pub(super) draft: Value,
    pub(super) target: Option<String>,
    pub(super) base: Option<&'a Value>,
}

pub(in crate::core) fn admit_hub_invite<'a>(
    text: &str,
    raw: &'a Value,
) -> Result<HubInvite<'a>, String> {
    admit_invite_patch(parse_hub_invite(text)?, raw)
}

/// Clipboard text is untrusted. Only fields represented by the review are writable;
/// in particular it cannot inject policy, client secrets or profile extensions.
pub(super) fn admit_invite_review<'a>(
    intent: &Value,
    raw: &'a Value,
) -> Result<HubInvite<'a>, String> {
    let mut patch = parse_hub_invite(string(intent, "invite"))?;
    let fields = patch.as_object_mut().unwrap();
    const EDITABLE: &[&str] = &[
        "url",
        "name",
        "authMode",
        "user",
        "issuer",
        "clientId",
        "redirectPort",
        "token",
    ];
    fields.retain(|key, _| {
        EDITABLE.contains(&key.as_str())
            || matches!(key.as_str(), "op" | "set_default" | "enabled" | "disabled")
    });
    for key in ["enabled", "disabled", "set_default"] {
        if fields
            .get(key)
            .is_some_and(|value| !value.is_boolean() && !value.is_null())
        {
            return Err(format!("INVALID_INPUT: Hub {key} must be a boolean"));
        }
    }
    if let Some(changes) = intent.get("changes") {
        let changes = changes
            .as_object()
            .ok_or("INVALID_INPUT: Invalid invite changes")?;
        if let Some(url) = changes.get("url").and_then(Value::as_str) {
            if !crate::core::primitives::same_canonical_hub_endpoint(
                fields["url"].as_str().unwrap(),
                url,
            ) {
                fields.remove("token");
            }
        }
        for (key, value) in changes {
            if !EDITABLE.contains(&key.as_str()) {
                return Err("INVALID_INPUT: Invalid invite changes".into());
            }
            fields.insert(key.clone(), value.clone());
        }
        // Reuse URL, name and alias admission for edited input as well.
        patch = normalize_hub_invite(patch)?;
    }
    let invite = admit_invite_patch(patch, raw)?;
    if intent["changes"].get("token").is_some() {
        check_token_url(&intent["token_url"], &invite.draft)?;
    }
    Ok(invite)
}

pub(super) fn check_token_url(bound: &Value, draft: &Value) -> Result<(), String> {
    if !crate::core::primitives::same_canonical_hub_endpoint(
        bound.as_str().unwrap_or_default(),
        string(draft, "url"),
    ) {
        return Err(
            "INVALID_INPUT: Hub URL changed. Enter a token for this Hub and review again.".into(),
        );
    }
    Ok(())
}

fn admit_invite_patch(patch: Value, raw: &Value) -> Result<HubInvite<'_>, String> {
    let hubs = raw["hubs"].as_object();
    let requested = string(&patch, "name");
    let target = if requested.is_empty() {
        unique_hub_at_endpoint(hubs, &patch)?.map(str::to_owned)
    } else {
        let name = resolve_explicit_hub_name(requested)
            .filter(|name| valid_advertised_name(name))
            .ok_or("INVALID_INPUT: Invalid hub name")?;
        Some(available_hub_name(
            Some(name),
            hubs,
            &patch["url"],
            HubNameUse::Rejoin,
        ))
    };
    let base = target.as_ref().and_then(|name| raw["hubs"].get(name));
    let mut draft = merge_hub_config(base.unwrap_or(&Value::Null), &patch)?;
    validate_hub_draft(&mut draft)?;
    Ok(HubInvite {
        patch,
        draft,
        target,
        base,
    })
}

impl HubInvite<'_> {
    fn auth_mode(&self) -> &str {
        if self.draft["url"] == LOCAL_HUB_URL {
            "none"
        } else {
            // Credential hints are only a fallback when discovery has no answer.
            self.draft["authMode"].as_str().unwrap_or("auto")
        }
    }

    // Only the matched saved profile owns an account, even when the draft
    // replaces its issuer, client or access mode. Keep the raw merge base intact.
    pub(super) fn oidc_target(&self) -> Option<(&str, &Value)> {
        let (name, base) = self.target.as_deref().zip(self.base)?;
        (normalize_saved_hub_auth(&mut base.clone()).as_deref() == Ok("oidc"))
            .then_some((name, base))
    }

    // Bind the verified account, not the rotating bearer or its expiry.
    pub(super) fn review_revision(&self, raw: &Value, state_dir: &std::path::Path) -> String {
        let account = self
            .oidc_target()
            .and_then(|(name, base)| crate::core::login::offline_identity(state_dir, name, base));
        // A refresh may also change the display handle without changing the subject.
        let principal = account.as_ref().map(|identity| &identity["principal_id"]);
        crate::core::identity::hash(&serde_json::to_string(&(raw, &self.patch, principal)).unwrap())
    }

    pub(super) fn check_review(
        &self,
        intent: &Value,
        raw: &Value,
        state_dir: &std::path::Path,
    ) -> Result<(), String> {
        if intent["revision"] != self.review_revision(raw, state_dir) {
            return Err("INVALID_INPUT: Hub configuration or account changed. Review the invite again before joining.".into());
        }
        Ok(())
    }

    pub(super) fn resolved_name(&self, raw: &Value, advertised: Option<&str>) -> String {
        self.target.clone().unwrap_or_else(|| {
            available_hub_name(
                advertised.map(str::to_owned),
                raw["hubs"].as_object(),
                &self.patch["url"],
                HubNameUse::Fresh,
            )
        })
    }

    pub(in crate::core) fn summary(&self, raw: &Value) -> Value {
        json!({"resolved_name":self.resolved_name(raw, None),"auth_mode":self.auth_mode(),"trust":self.draft["trust"]})
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    #[test]
    fn exported_invites_round_trip_without_importing_trust_or_personal_credentials() {
        let url = "https://hub.example.com";
        let oidc = format_hub_invite(url, "oidc", Some("private"), true).unwrap();
        assert_eq!(oidc.invite, format!("cito setup --url {url} --auth oidc"));
        assert!(oidc.notice.is_none());
        let redacted = format_hub_invite(url, "token", Some("secret"), false).unwrap();
        assert!(redacted
            .notice
            .unwrap()
            .starts_with("Redacted invite template"));
        let review = admit_invite_review(&json!({"invite":redacted.invite}), &Value::Null).unwrap();
        assert_eq!(review.draft["url"], url);
        assert_eq!(review.draft["authMode"], "token");
        assert!(review.draft.get("token").is_none());
        for token in ["safe-token", "key$()'&;"] {
            let export = format_hub_invite(url, "token", Some(token), true).unwrap();
            assert_eq!(export.invite.starts_with('{'), token != "safe-token");
            let parsed = parse_hub_invite(&export.invite).unwrap();
            assert_eq!(parsed["token"], token);
            assert!(parsed.get("trust").is_none());
        }
        let none = format_hub_invite(url, "none", Some("unused"), true).unwrap();
        assert_eq!(none.invite, format!("cito setup --url {url} --auth none"));
        assert!(none.notice.unwrap().contains("private network"));
        assert!(format_hub_invite(url, "token", None, true).is_err());
        assert!(format_hub_invite(LOCAL_HUB_URL, "none", None, false).is_err());
        let hostile_url = "https://hub.example.com/a;b";
        let escaped = format_hub_invite(hostile_url, "oidc", Some("private"), true).unwrap();
        assert!(escaped.invite.starts_with('{'));
        let escaped = parse_hub_invite(&escaped.invite).unwrap();
        assert_eq!(escaped["url"], hostile_url);
        assert!(escaped.get("token").is_none());
        assert!(escaped.get("trust").is_none());

        let saved = json!({"hubs":{"work":{"url":url,"authMode":"oidc","defaultSessionScope":"self","autoListen":false}}});
        let imported = admit_hub_invite(
            &json!({"url":url,"auth_mode":"oidc","autoListen":true,
            "default_session_scope":"workspace"})
            .to_string(),
            &saved,
        )
        .unwrap();
        assert_eq!(imported.draft["defaultSessionScope"], "self");
        assert_eq!(imported.draft["autoListen"], false);
    }

    #[test]
    fn probe_rejects_stdout_beyond_the_limit_even_when_it_is_valid_json() {
        for extra in [0, 1] {
            // JSON allows arbitrarily long trailing whitespace. The byte limit
            // must be enforced before parsing, not on the decoded value.
            let mut command = Command::new("/usr/bin/printf");
            command
                .arg("{}%*s")
                .arg((TAILSCALE_STATUS_LIMIT - 2 + extra).to_string())
                .arg("")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let result = read_tailscale_status(command, None);
            if extra == 0 {
                assert_eq!(result.unwrap(), json!({}));
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn probe_errors_retain_last_confirmed_host_until_confirmed_offline() {
        let host = Some("device.tailnet.ts.net".to_owned());
        assert_eq!(retain_confirmed_host(host.clone(), Err(ProbeError)), host);
        for status in [
            json!({}),
            json!({"BackendState":"Running"}),
            json!({"BackendState":"Running","Self":null}),
            json!({"BackendState":"Running","Self":{}}),
            json!({"BackendState":"Running","Self":{"Online":true,"DNSName":"","TailscaleIPs":[]}}),
            json!({"BackendState":"Starting"}),
        ] {
            assert_eq!(
                retain_confirmed_host(host.clone(), Ok(status.clone())),
                host,
                "{status}"
            );
            assert_eq!(retain_confirmed_host(None, Ok(status)), None);
        }
        assert_eq!(
            retain_confirmed_host(host.clone(), Ok(json!({"BackendState":"Stopped"}))),
            None
        );
        assert_eq!(
            retain_confirmed_host(
                host.clone(),
                Ok(json!({"BackendState":"Running","Self":{"Online":false}}))
            ),
            None
        );
        assert_eq!(
            retain_confirmed_host(
                None,
                Ok(json!({"BackendState":"Running","Self":{"DNSName":"device.tailnet.ts.net."}}))
            ),
            host
        );
    }
}
