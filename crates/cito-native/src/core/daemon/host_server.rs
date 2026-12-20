use super::DaemonService;
use crate::core::{
    auth::HubAuth,
    host_hub::tailscale_advertised_host,
    hub::{HubServer, PreparedHubServer},
    identity::string,
};
use serde_json::{json, Value};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

pub(super) struct HostHubConfig {
    pub(super) address: SocketAddr,
    auth: HubAuth,
}

impl HostHubConfig {
    pub(super) fn prepare(self, current: Option<&HubServer>) -> Result<PreparedHubServer, String> {
        PreparedHubServer::prepare(self.address, Arc::new(self.auth), current)
    }

    // Read the effective listener without provisioning credentials on reload.
    pub(super) fn from_value(host: &Value) -> Result<Option<Self>, String> {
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
        if host.get("auth_mode").is_some_and(|v| !v.is_string())
            || !matches!(mode, "none" | "token")
        {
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
                "INVALID_INPUT: Host hub token cannot contain whitespace or control characters"
                    .into(),
            );
        }
        let mut auth = HubAuth::new(mode, host["token"].as_str().map(str::to_string), None, None)?;
        auth.advertise_name(None)?;
        Ok(Some(Self {
            address: SocketAddr::new(bind, port),
            auth,
        }))
    }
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
        let trust = crate::core::config::HubTrust::from_config(host.get("trust"), false)?;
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
        match HostHubConfig::from_value(host).and_then(|settings| {
            settings
                .map(|s| s.prepare(self.host_server.as_ref()))
                .transpose()
        }) {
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
