use super::DaemonService;
pub(super) use crate::core::config::host_hub_auth_mode;
use crate::core::{
    auth::HubAuth,
    config::{HostHubSettings, HOST_LISTENER_FIELDS},
    host_hub::tailscale_advertised_host,
    hub::{HubServer, PreparedHubServer},
    identity::string,
};
use serde_json::{json, Value};
use std::{net::SocketAddr, sync::Arc};

pub(super) struct HostHubConfig {
    pub(super) address: SocketAddr,
    auth: HubAuth,
}

impl HostHubConfig {
    pub(super) fn prepare(self, current: Option<&HubServer>) -> Result<PreparedHubServer, String> {
        PreparedHubServer::prepare(self.address, Arc::new(self.auth), current)
    }

    pub(super) fn from_settings(settings: HostHubSettings) -> Result<Option<Self>, String> {
        if !settings.enabled {
            return Ok(None);
        }
        let mut auth = HubAuth::new(settings.mode, settings.token, None, None)?;
        auth.advertise_name(None)?;
        Ok(Some(Self {
            address: settings.address,
            auth,
        }))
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
            HOST_LISTENER_FIELDS
                .iter()
                .all(|key| applied.get(*key) == host.get(*key))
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
        match HostHubSettings::from_value(host)
            .and_then(HostHubConfig::from_settings)
            .and_then(|settings| {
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
