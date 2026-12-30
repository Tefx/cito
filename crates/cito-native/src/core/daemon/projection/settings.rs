//! Profile, Hub, application, and channel settings.

use super::super::{
    host_hub::{advertised_hub_host, lan_advertised_host, tailscale_advertised_host},
    host_server::host_hub_auth_mode,
    DaemonService, HubAccess,
};
use super::{own_inbox, sample::InventorySample, HubSample, InventoryStatus};
use crate::core::{
    config::ordered_hub_names,
    hub::configured_auth_mode,
    identity::{host_name_status, hub_name_from_url, string},
    plugins::PluginDescriptor,
    primitives::LOCAL_HUB_URL,
    transport::HubClient,
};
use crate::plugins::now_ms;
use crate::setup::inspect_profile_login_item;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::time::Instant;

pub(super) fn plugin_icon_path(plugin: &PluginDescriptor) -> Option<String> {
    let path = std::path::absolute(plugin.plugin_dir.join("icon.png")).ok()?;
    if !path.is_file() {
        return None;
    }
    std::fs::File::open(&path).ok()?;
    path.into_os_string().into_string().ok()
}

#[cfg(test)]
#[test]
fn inventory_expiry_and_human_age_do_not_reorder_inbox_evidence() -> Result<(), String> {
    use std::{net::TcpListener, time::Duration};
    let mut f = super::super::event_tests::Fixture::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let slot = HubClient::new(
        "personal".into(),
        json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
        "alice",
        None,
    );
    f.service.slots.insert(slot.name.clone(), slot.clone());
    let owner = f.service.channel_inventory(&slot);
    let directory = |revision| {
        (
            200,
            json!({"ok":true,"result":[{"listener_id":"human","principal_id":"none#alice","harness":"human","human_control_revision":revision,"human_paused":false}]}),
        )
    };
    let server = super::super::tests::serve_responses(
        listener,
        [
            directory(1),
            (
                200,
                json!({"ok":true,"result":{"channels":[{"id":"fixture","inbox_paused":true,"can_test":true,"enabled":true,"configured":true}]}}),
            ),
            directory(3),
        ],
    );
    slot.directory()?;
    let first = slot.directory_observation().0;
    owner.refresh(&slot, 0)?;
    assert_eq!(
        slot.inbox_override(first + 1, Some(false)),
        None,
        "Equal order cannot override"
    );
    let project = |seconds| {
        let now = Instant::now() + Duration::from_secs(seconds);
        let inventory = InventorySample::cached(&owner.cached.lock().unwrap(), &slot, now);
        let sample = HubSample::observed(&slot, inventory, now);
        let hub = f
            .service
            .hub_dto(&slot.name, &slot.config, Some((&slot, &sample)));
        let samples = HashMap::from([(slot.name.as_str(), sample)]);
        let (channels, status, _) = f
            .service
            .channel_settings_snapshot(&slot.name, &[], &samples);
        assert_eq!(status.wire(), "stale");
        assert_eq!(channels[0]["delivery_enabled"], false);
        assert_eq!(channels[0]["can_test"], false);
        assert_eq!(channels[0]["inbox_paused"], hub["human_paused"]);
        assert_eq!(hub["human_state_status"], "stale");
        hub
    };
    let expired = project(30);
    assert_eq!(expired["human_paused"], true);
    assert_eq!(expired["human_control_revision"], Value::Null);
    slot.directory()?;
    let aged = project(60);
    assert_eq!(aged["human_paused"], false);
    assert_eq!(aged["human_control_revision"], 3);
    server.join().unwrap()
}

impl HubAccess {
    pub(in crate::core::daemon) fn hub_projection_config(
        &self,
    ) -> (Vec<String>, Map<String, Value>, Value) {
        let raw = self.raw_config().unwrap_or_default();
        let (_, mut hubs, mut rest) =
            crate::core::config::try_normalize_existing_config(Some(&raw.to_string()))
                .unwrap_or_default();
        // Keep the live projection available if the file cannot be read or normalized.
        for (name, slot) in &self.slots {
            if !hubs.contains_key(name) {
                hubs.insert(name.clone(), slot.config.clone());
            }
        }
        let order = ordered_hub_names(&hubs, raw.get("hub_order"), &self.config.default_hub);
        (order, hubs, rest.remove("host_hub").unwrap_or_default())
    }

    pub(in crate::core::daemon) fn hub_trust(&self, hub: &str, config: &Value) -> &'static str {
        self.slots.get(hub).map_or_else(
            || {
                crate::core::config::HubTrust::from_config(
                    config.get("trust"),
                    config["url"] == LOCAL_HUB_URL,
                )
                .unwrap_or(crate::core::config::HubTrust::Untrusted)
                .as_str()
            },
            // The local daemon uses its in-process route. Share This Mac's
            // separate HTTP ingress policy is projected under host_hub.
            |slot| {
                crate::core::state::effective_trust(
                    string(&slot.config, "url"),
                    Some(0),
                    slot.route_trust(),
                )
                .as_str()
            },
        )
    }
}

impl DaemonService {
    pub fn settings(&self) -> Value {
        self.settings_for_hub(self.selected_settings_hub())
    }
    pub(super) fn selected_settings_hub(&self) -> &str {
        self.companion
            .active_settings_hub
            .as_deref()
            .filter(|h| self.hub_control(h).is_some())
            .unwrap_or(&self.config.default_hub)
    }

    pub(super) fn mcp_health(&self, name: &str) -> Option<&super::super::HubMcpHealth> {
        self.hub_workers
            .hubs
            .get(name)?
            .mcp_health
            .as_ref()?
            .health
            .as_ref()
    }

    fn hub_dto(&self, name: &str, config: &Value, live: Option<(&HubClient, &HubSample)>) -> Value {
        let enabled = config["enabled"].as_bool().unwrap_or(true);
        let live = live.filter(|_| enabled);
        let saved_url = &config["url"];
        let mut offline_profile;
        let config = match live {
            Some((slot, _)) => &slot.config,
            None => {
                offline_profile = config.clone();
                if crate::plugins::apply_hub_url_override(
                    name,
                    &self.config.default_hub,
                    &mut offline_profile,
                )
                .is_ok()
                {
                    &offline_profile
                } else {
                    config
                }
            }
        };
        let status = if enabled {
            live.map_or("disconnected", |(_, sample)| sample.capabilities.status())
        } else {
            "disabled"
        };
        let builtin = config["url"] == LOCAL_HUB_URL;
        let trust = self.hub_trust(name, config);
        let auth_mode = configured_auth_mode(config);
        let oidc = auth_mode == Some("oidc");
        let mut hub = json!({"name":name,"authority_epoch":self.hub_authority_epoch(name),"url":config["url"],"endpoint":crate::core::primitives::canonical_hub_endpoint(string(config, "url")).ok(),"trust":trust,"auth_mode":auth_mode,"enabled":enabled,
            "redirect_port":config["redirectPort"],"issuer":config["issuer"],"client_id":config["clientId"],
            "auto_listen":config["autoListen"].as_bool().unwrap_or(false),"status":status,"connected":enabled && status == "connected",
            "is_default":name==self.config.default_hub,"is_builtin":builtin,"supports_workspace_scope":oidc,
            "can_login":enabled && oidc && status != "connected",
            "error":live.filter(|(_,sample)| sample.capabilities.role_denied()).map(|_|crate::core::http_boundary::OIDC_ROLE_DENIAL).or_else(|| self.hub_error(name).filter(|_| enabled).map(|(error,_)|error))});
        hub["saved_url"] = saved_url.clone();
        hub["default_session_scope"] = json!(crate::core::config::default_session_scope(config));
        hub["supports_scoped_reply_grant"] =
            json!(live.is_some_and(|(_, sample)| sample.capabilities.supports_scoped_reply_grant));
        hub["profile_generation"] = json!(self.profile_generation(name));
        if !builtin {
            // Legacy token-mode profiles may have an empty or missing credential.
            hub["has_saved_token"] = json!(config["token"]
                .as_str()
                .is_some_and(crate::core::config::valid_hub_token));
            let mcp = live.and_then(|_| self.mcp_health(name));
            hub["mcp_enabled"] = json!(mcp.map(|health| health.enabled));
            hub["mcp_url"] = json!(mcp.and_then(|health| health.url.as_deref()));
        }
        let projection = if let Some((slot, sample)) = live {
            hub["established"] = json!(Self::established(slot));
            hub["action_authority"] = self.hub_authority(slot);
            hub["this_mac_human"] = self.this_mac_human(slot);
            let managed = &sample.management;
            hub["can_manage_trust"] = json!(
                managed.supported && status == "connected" && sample.capabilities.auth_valid()
            );
            if let Some(device) = managed.devices.get(&self.host_id) {
                hub["supports_remote_management"] = device["supports_remote_management"].clone();
            }
            hub["user"] = slot.identity["owner_user"].clone();
            hub["principal_id"] = slot.identity["principal_id"].clone();
            hub["sub"] = slot.identity["sub"].clone();
            if sample.capabilities.auth_valid() {
                let summary = match &slot.local {
                    Some(engine) => engine.management_summary(&slot.identity).ok(),
                    None => managed.summary.clone(),
                };
                if let Some(summary) = summary {
                    for key in ["management_policy", "trusted_manager", "active_grant_count"] {
                        hub[key] = summary[key].clone();
                    }
                }
                let account = if let Some(engine) = &slot.local {
                    engine
                        .rpc("account_info", &json!({}), Some(&slot.identity))
                        .ok()
                } else {
                    (sample.inventory.status == InventoryStatus::Current)
                        .then(|| sample.inventory.value["account"].clone())
                };
                let account = account
                    .as_ref()
                    .filter(|account| account["principal_id"].is_string())
                    .unwrap_or(&slot.identity);
                for key in ["principal_id", "sub", "can_configure_hub"] {
                    hub[key] = account[key].clone();
                }
            }
            hub["capabilities"] = sample.capabilities.into_json();
            let record = sample.directory.iter().find(|row| own_inbox(slot, row));
            hub["attachments"] = json!(record
                .map(|row| crate::core::lease::attachments(row, &self.host_id, now_ms()))
                .unwrap_or_default());
            let mut human =
                self.project_human(record, sample.human_current, status == "connected" && oidc);
            if record.is_none() {
                human["human_paused"] = json!(sample.inbox_override);
            }
            human
        } else {
            hub["established"] = json!(false);
            hub["user"] = json!(self.config.effective_user(name).ok());
            hub["attachments"] = json!([]);
            if !enabled {
                hub["capabilities"] = json!({"status":"disabled","auth_valid":false,"auth_reason":null,"role_denied":false,"rpc_status":"disconnected","sse_live":false,"observation_current":false});
            }
            self.project_human(None, false, false)
        };
        hub["auth_reason"] = hub["capabilities"]["auth_reason"].clone();
        if let (Some(out), Value::Object(fields)) = (hub.as_object_mut(), projection) {
            out.extend(fields);
        }
        hub
    }

    /// This Mac's attachment is a local durable binding, not a count of
    /// devices on the shared Inbox. Echo `binding` and `action_authority` in
    /// `set_human_device` as `expected_binding` and `expected_authority`.
    fn this_mac_human(&self, slot: &HubClient) -> Value {
        let Ok(row) = crate::core::registration::local_node(&self.state, slot, "human", "default")
        else {
            return json!({"state":"unknown","can_attach":false,"can_detach":false});
        };
        let attached = row.as_ref().is_some_and(|row| row["status"] == "ACTIVE");
        let cleanup = row
            .as_ref()
            .filter(|row| row["status"] == "UNLISTENED")
            .map_or(Ok(false), |row| {
                self.state
                    .db
                    .read(|db| {
                        crate::core::state::DetachTarget::pending_on(
                            db,
                            &slot.name,
                            string(row, "listener_id"),
                        )
                    })
                    .map(|pending| pending.is_some())
            })
            .ok();
        json!({"state":if attached {"attached"} else {"detached"},
            "binding":crate::core::registration::binding_stamp(row.as_ref()),
            "can_attach":!attached && slot.capability_state().status() == "connected",
            "can_detach":attached,"cleanup_pending":cleanup})
    }

    pub(super) fn enabled_hubs(
        &self,
        order: &[String],
        configured: &Map<String, Value>,
        samples: &HashMap<&str, HubSample>,
    ) -> Vec<Value> {
        order
            .iter()
            .filter_map(|name| {
                let slot = self.slots.get(name)?;
                Some(self.hub_dto(
                    name,
                    &configured[name],
                    Some((slot, &samples[name.as_str()])),
                ))
            })
            .collect()
    }

    pub(in crate::core::daemon) fn ui_settings(&self) -> Value {
        let include_channels = self.companion.active_settings_hub.is_some();
        self.settings_snapshot(
            self.selected_settings_hub(),
            &self.hub_samples(include_channels),
            include_channels,
        )
        .0
    }

    pub(in crate::core::daemon) fn settings_for_hub(&self, channel_hub: &str) -> Value {
        self.settings_snapshot(channel_hub, &self.hub_samples(true), true)
            .0
    }

    pub(super) fn project_profile_settings(&self, fields: &mut Value, raw: &Value) {
        fields["update"] = self.updates.projection();
        fields["global_shortcut"] = raw
            .get("global_shortcut")
            .cloned()
            .unwrap_or_else(|| json!("default"));
    }

    pub(super) fn project_host_name(&self, raw: &Value) -> Value {
        host_name_status(raw["host_name"].as_str(), Some(&self.host_name.current()))
    }

    pub(super) fn app_settings_snapshot(&self) -> Vec<Value> {
        let reload: HashSet<String> = self
            .discovery
            .session_activity
            .iter()
            .flat_map(|a| a.candidates())
            .filter(|r| r["needs_reload"] == true)
            .map(|r| string(&r, "harness").to_owned())
            .collect();
        self.plugins
            .agent_plugins()
            .into_iter()
            .map(|p| {
                let (installed, configured, paths, status, detail) = match self.inspect_setup(p) {
                    None => (false, None, &[][..], "checking", "Checking setup…"),
                    Some(Err(error)) => (false, None, &[][..], "error", error.as_str()),
                    Some(Ok((installed, configured_in_host, paths))) => {
                        let repair = *configured_in_host
                            && (!self.config.state_dir.join("bin/cito-mcp").is_file()
                                || !crate::core::setup::is_staged_plugin_intact(&self.config.state_dir, p));
                        let (status, detail) = if repair {
                            ("repair_needed", "Staged Cito files missing — click Repair to restore")
                        } else if *configured_in_host {
                            ("ready", if reload.contains(&p.id) { p.reload_hint.as_deref().or(p.post_setup_hint.as_deref()).unwrap_or("Restart the app to finish setup") } else { "Connected" })
                        } else if *installed {
                            ("not_configured", "Click Set Up to connect")
                        } else {
                            ("not_configured", "Not detected; Set Up to pre-configure")
                        };
                        (*installed, Some(*configured_in_host && !repair), paths.as_slice(), status, detail)
                    }
                };
                json!({"id":p.id,"display_name":p.display_name,"tier":p.tier,"surfaces":p.surfaces,
                    "installed":installed,"configured":configured,"paths":paths,"status":status,"detail":detail,"needs_reload":reload.contains(&p.id)})
            })
            .collect()
    }

    fn channel_settings_snapshot(
        &self,
        hub: &str,
        order: &[String],
        samples: &HashMap<&str, HubSample>,
    ) -> (Vec<Value>, InventoryStatus, Option<String>) {
        let sample = samples.get(hub);
        let InventorySample {
            value: inventory,
            mut status,
        } = sample
            .map(|sample| sample.inventory.clone())
            .unwrap_or_else(|| self.settings_channel_inventory(hub));
        let authorized = sample.is_some_and(|sample| sample.capabilities.auth_valid());
        if sample.is_some() && !authorized {
            status = if inventory["channels"].is_array() {
                InventoryStatus::Stale
            } else {
                InventoryStatus::Unfetched
            };
        }
        let paused = sample.filter(|_| authorized).and_then(|s| {
            let slot = self.slots.get(hub)?;
            s.inbox_override
                .or_else(|| {
                    s.directory
                        .iter()
                        .find(|row| own_inbox(slot, row))
                        .map(|row| row["human_paused"].as_bool().unwrap_or(false))
                })
                .or_else(|| {
                    (s.human_current && s.capabilities.status() == "connected").then_some(false)
                })
        });
        let mut channels = inventory["channels"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let authority = self
            .slots
            .get(hub)
            .filter(|_| {
                matches!(status, InventoryStatus::Current | InventoryStatus::Stale) && authorized
            })
            .map(|slot| self.hub_authority(slot));
        for channel in &mut channels {
            channel["channel_authority"] = json!(authority);
            // Only the Hub owns the destination generation, including redacted fields.
            if status != InventoryStatus::Current {
                channel["channel_binding_revision"] = Value::Null;
                channel["service_config_generation"] = Value::Null;
            }
            // Suggestions and file paths belong to this daemon, not the target Hub.
            let icon_path = self
                .plugins
                .find_by_id(string(channel, "id"))
                .filter(|plugin| plugin.kind == "human-channel")
                .and_then(plugin_icon_path);
            if let Some(fields) = channel.as_object_mut() {
                fields.remove("reusable_binding");
                fields.insert("icon_path".into(), json!(icon_path));
            }
            if let Some(inbox_paused) = paused {
                super::super::channels::overlay_inbox_state(channel, inbox_paused);
            } else if status != InventoryStatus::Current {
                channel["inbox_paused"] = Value::Null;
            }
            if status != InventoryStatus::Current || !authorized {
                // Retain the row for layout, not its former grants or delivery claim.
                for key in [
                    "delivery_enabled",
                    "can_configure_hub",
                    "can_clear_hub",
                    "can_edit_personal",
                    "can_pair",
                    "can_test",
                    "can_unpair",
                ] {
                    channel[key] = json!(false);
                }
            }
        }
        if !authorized || status != InventoryStatus::Current {
            // Retained rows describe the last successful read, not the current service.
            let error = (authorized && matches!(status, InventoryStatus::Error { .. }))
                .then(|| string(&inventory, "detail").to_owned());
            return (channels, status, error);
        }
        let mut targets = channels
            .iter_mut()
            .filter(|channel| {
                channel["hub_ready"] == true
                    && channel["configured"] != true
                    && !string(channel, "service_identity").is_empty()
                    && !string(channel, "id").is_empty()
            })
            .peekable();
        if targets.peek().is_some() {
            let sources: Vec<_> = order
                .iter()
                .filter(|name| {
                    name.as_str() != hub
                        && samples
                            .get(name.as_str())
                            .is_some_and(|sample| sample.capabilities.status() == "connected")
                })
                .filter_map(|name| {
                    let inventory = &samples[name.as_str()].inventory;
                    (inventory.status == InventoryStatus::Current)
                        .then_some((name, &inventory.value))
                })
                .collect();
            for channel in targets {
                let suggestion = sources.iter().find_map(|(name, inventory)| {
                    let mut binding = super::super::channels::reusable_binding(channel, inventory)?;
                    binding["source_hub"] = json!(name);
                    // Echo as expected_reuse_source on Link; ordinary manual saves omit it.
                    binding["source_authority"] = self.hub_authority(self.slots.get(*name)?);
                    Some(binding)
                });
                if let Some(binding) = suggestion {
                    channel["reusable_binding"] = binding;
                }
            }
        }
        (channels, status, None)
    }

    pub(super) fn effective_sharing<'a>(&'a self, saved: &'a Value) -> (&'a Value, bool, u64) {
        match self
            .host
            .server
            .as_ref()
            .filter(|server| server.is_running())
        {
            Some(server) => (
                self.host.applied_config.as_ref().unwrap_or(saved),
                true,
                u64::from(server.port()),
            ),
            None => (saved, false, saved["port"].as_u64().unwrap_or(4291)),
        }
    }

    pub(super) fn settings_snapshot(
        &self,
        hub: &str,
        samples: &HashMap<&str, HubSample>,
        include_channels: bool,
    ) -> (Value, Vec<String>) {
        let apps = self.app_settings_snapshot();
        let (order, configured, host) = self.hub_projection_config();
        let hubs: Vec<_> = order
            .iter()
            .map(|name| {
                let config = &configured[name];
                self.hub_dto(
                    name,
                    config,
                    self.slots
                        .get(name)
                        .map(|slot| (slot, &samples[name.as_str()])),
                )
            })
            .collect();
        let projected_channels =
            include_channels.then(|| self.channel_settings_snapshot(hub, &order, samples));
        let channel_inventory_error = projected_channels
            .as_ref()
            .and_then(|(_, _, error)| error.as_deref());
        let (host, running, port) = self.effective_sharing(&host);
        let token = string(host, "token");
        let endpoint = |host: &str| {
            let authority = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            format!("http://{authority}:{port}")
        };
        let endpoint_url = endpoint(&advertised_hub_host(string(host, "bind")));
        let invite = |url: &str| {
            let name = hub_name_from_url(url);
            let mut command = format!("cito setup --hub {name} --url {url}");
            if host_hub_auth_mode(host) == "token" && !token.is_empty() {
                if token.starts_with("--")
                    || !token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-/=".contains(&b))
                {
                    return json!({"name":name,"url":url,"auth_mode":"token","token":token,"set_default":true}).to_string();
                }
                command.push_str(&format!(" --auth token --token {token}"));
            }
            command.push_str(" --default");
            command
        };
        let invite_command = invite(&endpoint_url);
        // Explicit binds only accept traffic on that interface. A Tailscale
        // alternative is valid only when the listener accepts all interfaces.
        let tailscale_url = if super::super::host_hub::unspecified_bind(string(host, "bind")) {
            tailscale_advertised_host().map(|host| endpoint(&host))
        } else {
            None
        };
        let lan_url = endpoint(&lan_advertised_host(string(host, "bind")));
        let tailscale_invite_command = tailscale_url.as_deref().map(invite);
        let lan_invite_command = invite(&lan_url);
        let mcp = |base: &str| {
            (host["enabled"] == true && running)
                .then(|| crate::core::primitives::hub_endpoint_url(base, "/mcp").ok())
                .flatten()
                .map(String::from)
        };
        let mut settings = json!({"apps":apps,"settings_hub":hub,"channel_inventory_error":channel_inventory_error,"hubs":hubs,"host_hub":{"enabled":host["enabled"].as_bool().unwrap_or(false),"running":running,"port":port,"endpoint_url":endpoint_url,"mcp_url":mcp(&endpoint_url),"tailscale_mcp_url":tailscale_url.as_deref().and_then(mcp),"lan_mcp_url":mcp(&lan_url),"tailscale_url":tailscale_url,"tailscale_invite_command":tailscale_invite_command,"lan_url":lan_url,"lan_invite_command":lan_invite_command,"token":token,"invite_command":invite_command,"auth_mode":host_hub_auth_mode(host),"trust":host["trust"].as_str().unwrap_or("untrusted"),"error":self.host.error.as_ref().map(super::super::HostHubError::message)},"launch_at_login":inspect_profile_login_item(&self.config.state_dir, &self.config.config_path, &self.config.home_dir)});
        settings["host_hub"]["action_error"] = json!(self
            .host
            .error
            .as_ref()
            .and_then(|error| error.action_diagnostic(running)));
        if let Some((channels, status, _)) = projected_channels {
            settings["channels"] = json!(channels);
            settings["channel_inventory_status"] = json!(status.wire());
            if let InventoryStatus::Error {
                test_request: Some(request),
            } = status
            {
                settings["channel_inventory_test_request_id"] = json!(request);
            }
        }
        let raw = self.raw_config().unwrap_or_default();
        self.project_profile_settings(&mut settings, &raw);
        settings["host_name"] = self.project_host_name(&raw);
        (settings, order)
    }
}
