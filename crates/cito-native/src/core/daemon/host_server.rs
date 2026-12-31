use super::{host_hub, DaemonLifecycle, DaemonService};
pub(super) use crate::core::config::host_hub_auth_mode;
use crate::core::{
    auth::HubAuth,
    config::{HostHubSettings, HOST_LISTENER_FIELDS},
    host_hub::tailscale_advertised_host,
    hub::{HubServer, PreparedHubServer},
    identity::string,
};
use serde_json::{json, Value};
use std::{
    borrow::BorrowMut,
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
};

pub(super) enum HostChange {
    Unchanged,
    Replace(Option<PreparedHubServer>),
}

impl HostChange {
    pub(super) fn prepare(
        settings: HostHubSettings,
        current: Option<&HubServer>,
    ) -> Result<Self, String> {
        if !settings.enabled {
            return Ok(Self::Replace(None));
        }
        let mut auth = HubAuth::new(settings.mode, settings.token, None, None)?;
        auth.advertise_name(None)?;
        PreparedHubServer::prepare(settings.address, Arc::new(auth), current)
            .map(|s| Self::Replace(Some(s)))
            .map_err(|error| error.into_control_diagnostic())
    }

    pub(super) fn address(&self, current: Option<&HubServer>) -> Option<SocketAddr> {
        match self {
            Self::Unchanged => current.map(|s| s.address),
            Self::Replace(next) => next.as_ref().map(|s| s.address),
        }
    }

    pub(super) fn apply<'a, S: BorrowMut<DaemonService>>(
        self,
        owner: &'a Mutex<S>,
        mut guard: MutexGuard<'a, S>,
    ) -> Result<MutexGuard<'a, S>, String> {
        let Self::Replace(prepared) = self else {
            return Ok(guard);
        };
        let s = (*guard).borrow_mut();
        if let Some(old) = s.host.server.take() {
            // Keep admission fenced until every old credential user has exited.
            s.host.draining = true;
            drop(guard);
            drop(old);
            guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
            (*guard).borrow_mut().host.draining = false;
        }
        let s = (*guard).borrow_mut();
        if !s.lifecycle.is_closing() && !super::shutdown_requested() {
            s.install_host_server(prepared);
        }
        Ok(guard)
    }
}

pub(super) type HostChecks = HashMap<host_hub::HostLookup, bool>;

// `applied_config` normally contains a settings object. This sentinel pins a
// stopped listener across failed preference writes; only an explicit enable
// can resume sharing.
pub(super) const STOPPED_OVERRIDE: Value = Value::Bool(false);

// Replace observations rather than accumulating historical DNS names. Bind
// each answer to the exact listener and never resolve while holding service.
pub(super) fn resolve_hosts(
    raw: &Value,
    address: Option<SocketAddr>,
) -> Result<HostChecks, String> {
    scan_hosts(raw, address, true)
}

fn scan_hosts(
    raw: &Value,
    address: Option<SocketAddr>,
    require_complete: bool,
) -> Result<HostChecks, String> {
    let mut checks = HostChecks::new();
    if address.is_some() {
        let (default, hubs, _) =
            crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
        let default = std::env::var("CITO_HUB")
            .ok()
            .filter(|h| !h.trim().is_empty())
            .unwrap_or(default);
        let deadline = std::time::Instant::now() + host_hub::HostLookup::BUDGET;
        for (name, mut profile) in hubs {
            for effective in [false, true] {
                if effective {
                    crate::plugins::apply_hub_url_override(&name, &default, &mut profile)?;
                }
                if let Err(lookup) = host_hub::classify_host(string(&profile, "url"), address) {
                    if let std::collections::hash_map::Entry::Vacant(entry) = checks.entry(lookup) {
                        match entry.key().resolve_until(deadline) {
                            Ok(own) => {
                                entry.insert(own);
                            }
                            Err(error) if require_complete => return Err(error),
                            // Reload defers this endpoint until a later observation.
                            Err(_) => {}
                        }
                    }
                }
            }
        }
    }
    Ok(checks)
}

pub(super) fn refresh_host<S: BorrowMut<DaemonService>>(owner: &Mutex<S>) -> Result<(), String> {
    let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
    let s = (*guard).borrow_mut();
    if s.lifecycle != DaemonLifecycle::Running || s.host.draining {
        return Ok(());
    }
    let raw = s.raw_config()?;
    let (_, hubs, rest) =
        crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))?;
    crate::plugins::validate_saved_profile(&hubs, raw.as_object().unwrap())?;
    if let Ok(change) = s.prepare_host_reload(&rest["host_hub"]) {
        guard = change.apply(owner, guard)?;
    }
    let address = (*guard)
        .borrow_mut()
        .host
        .server
        .as_ref()
        .map(|server| server.address);
    drop(guard);
    let checks = scan_hosts(&raw, address, false)?;
    let mut guard = owner.lock().map_err(|_| "Daemon lock poisoned")?;
    let s = (*guard).borrow_mut();
    if s.host.server.as_ref().map(|server| server.address) == address
        && !s.lifecycle.purge_in_flight()
        && s.raw_config()? == raw
    {
        s.host.checks = checks;
    }
    Ok(())
}

pub(super) fn own_host(
    checks: &HostChecks,
    url: &str,
    address: Option<SocketAddr>,
) -> Result<bool, String> {
    host_hub::classify_host(url, address).or_else(|lookup| {
        checks
            .get(&lookup)
            .copied()
            .ok_or_else(|| "STALE_GENERATION: Shared Hub changed during discovery; retry".into())
    })
}

impl DaemonService {
    pub(super) fn install_host_server(&mut self, prepared: Option<PreparedHubServer>) {
        self.host.server = prepared.map(|server| server.start(&self.local));
        self.reconcile_local_channels_active();
    }

    /// A stopped listener has no authority, regardless of cached settings.
    pub(super) fn host_listener_authority(&self) -> Option<(SocketAddr, String, Option<String>)> {
        let server = self
            .host
            .server
            .as_ref()
            .filter(|server| server.is_running())?;
        let applied = self.host.applied_config.as_ref().unwrap_or(&Value::Null);
        let mode = host_hub_auth_mode(applied);
        let token = applied["token"].as_str().filter(|_| mode == "token");
        Some((server.address, mode.to_owned(), token.map(str::to_owned)))
    }

    pub(super) fn host_socket_unchanged(&self, host: &Value) -> bool {
        self.host.applied_config.as_ref().is_some_and(|applied| {
            HOST_LISTENER_FIELDS
                .iter()
                .all(|key| applied.get(*key) == host.get(*key))
                && (host["enabled"] != true
                    || self.host.server.as_ref().is_some_and(HubServer::is_running))
        })
    }

    #[cfg(test)]
    pub(super) fn sync_host_hub(&mut self, host: &Value) -> Result<(), String> {
        let change = self.prepare_host_reload(host)?;
        let owner = Mutex::new(self);
        drop(change.apply(&owner, owner.lock().unwrap())?);
        Ok(())
    }

    fn prepare_host_reload(&mut self, host: &Value) -> Result<HostChange, String> {
        if self.host.applied_config.as_ref() == Some(&STOPPED_OVERRIDE) {
            return Ok(HostChange::Unchanged);
        }
        let running = self.host.server.as_ref().is_some_and(HubServer::is_running);
        let advertised_config = self
            .host
            .applied_config
            .as_ref()
            .filter(|_| running)
            .unwrap_or(host);
        if self.companion.active_settings_hub.is_some()
            && host_hub::unspecified_bind(string(advertised_config, "bind"))
        {
            let observed = tailscale_advertised_host();
            let projected = self.companion.last_frame.lock().ok().and_then(|frame| {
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
                if let Ok(mut revision) = self.companion.last_revision.lock() {
                    *revision = None;
                }
            }
        }
        // Pinning the selected ephemeral port does not rotate the listener.
        let pinned = self
            .host
            .server
            .as_ref()
            .filter(|s| s.is_running())
            .zip(self.host.applied_config.as_ref())
            .is_some_and(|(server, applied)| {
                if applied["port"] != 0 {
                    return false;
                }
                let mut pinned = applied.clone();
                pinned["port"] = json!(server.port());
                pinned == *host
            });
        if self.host_socket_unchanged(host) || pinned {
            self.host.applied_config = Some(host.clone());
            if pinned || matches!(self.host.error, Some(super::HostHubError::Reload(_))) {
                self.host.error = None;
            }
            return Ok(HostChange::Unchanged);
        }
        let change = if host["enabled"] == false {
            HostChange::Replace(None)
        } else {
            HostHubSettings::from_value(host)
                .and_then(|settings| HostChange::prepare(settings, self.host.server.as_ref()))
                .inspect_err(|error| {
                    self.host.error = Some(super::HostHubError::Reload(error.clone()))
                })?
        };
        self.host.applied_config = Some(host.clone());
        self.host.error = None;
        Ok(change)
    }
}
