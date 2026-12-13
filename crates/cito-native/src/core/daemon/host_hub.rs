use super::DaemonService;
use crate::core::{
    auth::HubAuth,
    config::{
        available_hub_name, canonicalize_hub_aliases, merge_hub_config, normalize_saved_hub_auth,
        unique_hub_at_endpoint, valid_advertised_name, validate_hub_draft, HubNameUse,
    },
    hub::{HubServer, PreparedHubServer},
    identity::{normalize_slug, os_host_name, resolve_explicit_hub_name, string},
};
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) fn prepare_host_hub_server(
    current: Option<&HubServer>,
    settings: Option<(IpAddr, u16, Arc<HubAuth>)>,
) -> Result<Option<PreparedHubServer>, String> {
    settings
        .map(|(ip, port, auth)| {
            PreparedHubServer::prepare(SocketAddr::new(ip, port), auth, current)
        })
        .transpose()
}

pub(super) fn host_hub_server_config(
    host: &Value,
) -> Result<Option<(IpAddr, u16, Arc<HubAuth>)>, String> {
    if !host.is_null() && !host.is_object() {
        return Err("INVALID_INPUT: Host hub must be an object".into());
    }
    if host.get("enabled").is_some_and(|v| !v.is_boolean()) {
        return Err("INVALID_INPUT: Host hub enabled must be a boolean".into());
    }
    if host.get("token").is_some_and(|v| !v.is_string()) {
        return Err("INVALID_INPUT: Host hub token must be a string".into());
    }
    let bind = match host.get("bind") {
        Some(value) => value
            .as_str()
            .filter(|bind| !bind.trim().is_empty())
            .ok_or("INVALID_INPUT: Host hub bind must be a non-empty string")?,
        None => "0.0.0.0",
    };
    let bind = bind
        .parse::<IpAddr>()
        .map_err(|_| "INVALID_INPUT: Invalid host hub bind address")?;
    let port = match host.get("port") {
        Some(value) => value
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .ok_or("INVALID_INPUT: Host hub port must be an integer from 0 to 65535")?,
        None => 4291,
    };
    let mode = host_hub_auth_mode(host);
    if host.get("auth_mode").is_some_and(|v| !v.is_string()) || !matches!(mode, "none" | "token") {
        return Err("INVALID_INPUT: Host hub auth_mode must be none or token".into());
    }
    if host["enabled"] != true {
        return Ok(None);
    }
    if mode == "token"
        && string(host, "token")
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(
            "INVALID_INPUT: Host hub token cannot contain whitespace or control characters".into(),
        );
    }
    let mut auth = HubAuth::new(mode, host["token"].as_str().map(str::to_string), None, None)?;
    auth.advertise_name(None)?;
    Ok(Some((bind, port, Arc::new(auth))))
}

pub(super) fn host_hub_auth_mode(host: &Value) -> &str {
    host["auth_mode"].as_str().unwrap_or_else(|| {
        if string(host, "token").is_empty() {
            "none"
        } else {
            "token"
        }
    })
}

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

fn probe_tailscale_status() -> Result<Value, ProbeError> {
    let executable = [
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ]
    .into_iter()
    .find(|path| std::path::Path::new(path).is_file())
    .unwrap_or("tailscale");
    let mut command = Command::new(executable);
    command
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    read_tailscale_status(command)
}

const TAILSCALE_STATUS_LIMIT: usize = 4 * 1024 * 1024;

fn read_tailscale_status(command: Command) -> Result<Value, ProbeError> {
    let output = crate::support::run_piped_command(
        command,
        None,
        Duration::from_millis(500),
        [TAILSCALE_STATUS_LIMIT, 0],
        None,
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

pub(super) fn tailscale_advertised_host() -> Option<String> {
    if let Ok(host) = std::env::var("CITO_TAILSCALE_HOST") {
        let host = host.trim().trim_end_matches('.');
        if !host.is_empty() {
            return Some(host.to_owned());
        }
    }
    // Unit tests use the pure JSON projection; integration fixtures are headless.
    if cfg!(test)
        || std::env::var("CITO_UI_HEADLESS").as_deref() == Ok("1")
        || std::env::var("CITO_DISABLE_TAILSCALE_PROBE").as_deref() == Ok("1")
    {
        return None;
    }
    // Snapshots and endpoint validation can run under DaemonService. They
    // consume the last observation without waiting for the subprocess.
    static CACHE: Mutex<(Option<Instant>, Option<String>)> = Mutex::new((None, None));
    let mut cached = CACHE.lock().ok()?;
    if cached
        .0
        .is_none_or(|time| time.elapsed() >= Duration::from_secs(30))
    {
        cached.0 = Some(Instant::now());
        let _ = std::thread::Builder::new()
            .name("cito-tailscale-probe".into())
            .spawn(|| {
                let probe = probe_tailscale_status();
                if let Ok(mut cached) = CACHE.lock() {
                    cached.1 = retain_confirmed_host(cached.1.take(), probe);
                }
                super::wake_daemon();
            });
    }
    cached.1.clone()
}

pub(super) fn advertised_hub_host(bind: &str) -> String {
    if !matches!(bind, "" | "0.0.0.0" | "::") {
        return bind.into();
    }
    if let Some(host) = tailscale_advertised_host() {
        return host;
    }
    lan_advertised_host(bind)
}

pub(super) fn lan_advertised_host(bind: &str) -> String {
    if !matches!(bind, "" | "0.0.0.0" | "::") {
        return bind.into();
    }
    // A UDP connect selects the default route's source IPv4 without sending traffic.
    let routed_ip = UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|socket| {
            socket.connect("192.0.2.1:9").ok()?;
            socket.local_addr().ok().map(|address| address.ip())
        })
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
    if let Some(ip) = routed_ip {
        return ip.to_string();
    }
    let hostname = os_host_name();
    if !hostname.is_empty()
        && (hostname.as_str(), 0)
            .to_socket_addrs()
            .is_ok_and(|mut addresses| {
                addresses.any(|addr| !addr.ip().is_loopback() && !addr.ip().is_unspecified())
            })
    {
        return hostname;
    }
    "127.0.0.1".into()
}

pub(super) const OWN_HUB_ERROR: &str = "INVALID_INPUT: This invite code belongs to this Mac's own shared Hub (already active as 'local'). Paste it in Cito on your other Mac to connect.";

pub(super) fn is_own_host_hub_url(url_str: &str, address: Option<SocketAddr>) -> bool {
    let Some(address) = address else {
        return false;
    };
    let port = address.port();
    let Ok(url) = url::Url::parse(url_str) else {
        return false;
    };
    if url.port_or_known_default() != Some(port) {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    let bind = address.ip();
    let reaches = |ip: IpAddr| {
        let ip = ip.to_canonical();
        bind.to_canonical() == ip
            || (bind.is_unspecified()
                && (bind.is_ipv4() == ip.is_ipv4()
                    || (bind.is_ipv6()
                        && UdpSocket::bind("[::]:0")
                            .and_then(|s| s.connect("[::ffff:127.0.0.1]:9"))
                            .is_ok()))
                && (ip.is_loopback() || UdpSocket::bind((ip, 0)).is_ok()))
    };
    if let Ok(ip) = host.parse() {
        return reaches(ip);
    }
    let hostname = os_host_name();
    let matches = |s: &str| host.eq_ignore_ascii_case(s.trim_end_matches('.'));
    if !(matches("localhost")
        || matches(&hostname)
        || matches(&format!("{}.local", hostname.trim_end_matches(".local")))
        // A MagicDNS self-invite can arrive before the first probe completes.
        // Still require the resolved address to reach this listener below.
        || host.to_ascii_lowercase().ends_with(".ts.net")
        || tailscale_advertised_host().as_deref().is_some_and(matches))
    {
        return false;
    }
    #[cfg(test)]
    if let Some(ip) = super::tests::resolve_self_join_host(host, port) {
        return reaches(ip);
    }
    (host, port)
        .to_socket_addrs()
        .is_ok_and(|mut addrs| addrs.any(|a| reaches(a.ip())))
}

pub(super) fn remote_endpoint(hub: &Value) -> Option<String> {
    crate::plugins::canonical_hub_endpoint(string(hub, "url"))
        .ok()
        .filter(|endpoint| endpoint != "local://")
}

pub(super) const DUPLICATE_HUB_ERROR: &str = "INVALID_INPUT: Hub URL is already configured under";

pub(super) fn duplicate_hub_error(existing: &str) -> String {
    format!("{DUPLICATE_HUB_ERROR} '{existing}'")
}

pub(crate) fn validate_hub_edit(
    raw: &Value,
    live_port: Option<u16>,
    edited: Option<&str>,
) -> Result<(), String> {
    let (_, hubs, rest) = crate::plugins::try_normalize_existing_config(Some(&raw.to_string()))?;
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
    validate_endpoints(raw, hubs, address, edited)
}

pub(super) fn validate_hub_endpoints(
    raw: &Value,
    address: Option<SocketAddr>,
    edited: Option<&str>,
) -> Result<(), String> {
    let (_, hubs, _) = crate::plugins::try_normalize_existing_config(Some(&raw.to_string()))?;
    validate_endpoints(raw, hubs, address, edited)
}

fn validate_endpoints(
    raw: &Value,
    hubs: serde_json::Map<String, Value>,
    address: Option<SocketAddr>,
    edited: Option<&str>,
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
        if name != "local" && is_own_host_hub_url(url.as_str(), address) {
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
    let url = crate::plugins::validate_nats_url(
        value["url"]
            .as_str()
            .ok_or("INVALID_INPUT: Hub URL must be a string")?,
    )?;
    if url == "local://" {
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
            if !crate::plugins::same_canonical_hub_endpoint(fields["url"].as_str().unwrap(), url) {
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
    if !crate::plugins::same_canonical_hub_endpoint(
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
        if self.draft["url"] == "local://" {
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

impl DaemonService {
    pub(super) fn install_host_server(&mut self, prepared: Option<PreparedHubServer>) {
        // Finish all workers using old credentials before accepting on the new generation.
        self.host_server.take();
        self.host_server = prepared.map(|server| server.start(&self.local));
        self.reconcile_local_channels_active();
    }

    pub(super) fn host_socket_unchanged(&self, host: &Value) -> bool {
        self.applied_host_config.as_ref().is_some_and(|applied| {
            ["enabled", "bind", "port", "auth_mode", "token"]
                .iter()
                .all(|key| applied[*key] == host[*key])
                && (host["enabled"] != true
                    || self.host_server.as_ref().is_some_and(HubServer::is_running))
        })
    }

    pub(super) fn sync_host_hub(&mut self, host: &Value) -> Result<(), String> {
        if self.closing {
            return Ok(());
        }
        let trust = crate::plugins::HubTrust::from_config(host.get("trust"), false)?;
        for slot in self.slots.values().filter(|slot| slot.local.is_some()) {
            slot.set_route_trust(trust);
        }
        let running = self.host_server.as_ref().is_some_and(HubServer::is_running);
        if !running && self.host_server.is_some() {
            self.install_host_server(None);
        }
        let advertised_config = self
            .applied_host_config
            .as_ref()
            .filter(|_| running)
            .unwrap_or(host);
        if self.active_settings_hub.is_some()
            && matches!(string(advertised_config, "bind"), "" | "0.0.0.0" | "::")
        {
            // Poll maintenance also runs when the probe wakes the daemon. A
            // changed advertisement must invalidate an otherwise unchanged
            // Settings frame (including a confirmed transition to offline).
            let observed = tailscale_advertised_host();
            let projected = self.last_ui_frame.lock().ok().and_then(|frame| {
                let value = frame.as_ref()?["settings"]["host_hub"].get("tailscale_url")?;
                Some(value.as_str().and_then(|url| url::Url::parse(url).ok()))
            });
            if projected.is_some_and(|url| {
                match (
                    url.as_ref().and_then(url::Url::host_str),
                    observed.as_deref(),
                ) {
                    (None, None) => false,
                    (Some(old), Some(new)) => !old.eq_ignore_ascii_case(new),
                    _ => true,
                }
            }) {
                if let Ok(mut revision) = self.last_ui_revision.lock() {
                    *revision = None;
                }
            }
        }
        if self.host_socket_unchanged(host) {
            self.applied_host_config = Some(host.clone());
            // Restoring the applied config resolves reload errors, not rejected UI actions.
            if matches!(self.host_hub_error, Some(super::HostHubError::Reload(_))) {
                self.host_hub_error = None;
            }
            return Ok(());
        }
        // Pinning the port chosen for an ephemeral bind leaves the live socket and credentials unchanged.
        if let (Some(server), Some(applied)) = (&self.host_server, &self.applied_host_config) {
            let mut pinned = applied.clone();
            if pinned.is_object() && pinned["port"] == 0 {
                pinned["port"] = json!(server.port());
                if &pinned == host {
                    self.applied_host_config = Some(pinned);
                    self.host_hub_error = None;
                    return Ok(());
                }
            }
        }
        match host_hub_server_config(host)
            .and_then(|settings| prepare_host_hub_server(self.host_server.as_ref(), settings))
        {
            Ok(prepared) => {
                self.install_host_server(prepared);
                self.applied_host_config = Some(host.clone());
                self.host_hub_error = None;
                Ok(())
            }
            Err(error) => {
                self.host_hub_error = Some(super::HostHubError::Reload(error.clone()));
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;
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
            let result = read_tailscale_status(command);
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
