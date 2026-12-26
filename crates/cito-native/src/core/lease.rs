use serde_json::{json, Value};

pub(crate) fn is_hub_mcp_channel(id: &str) -> bool {
    id.starts_with("hub:mcp:") || id.starts_with("hub:push:")
}

const RETENTION_MS: u64 = 1_800_000;

/// Device timestamps are Hub timestamps; explicit detach remains independent of expiry.
pub fn attachment_availability(channel: &Value, hub_now_ms: u64) -> &'static str {
    if channel["state"] != "ACTIVE" {
        return "UNLISTENED";
    }
    if channel["host_id"] == "hub" {
        if let Some(until) = channel["lease_until_ms"].as_u64() {
            return match hub_now_ms.saturating_sub(until) {
                0 => "ACTIVE",
                1..=RETENTION_MS => "DISCONNECTED_RETAINED",
                _ => "EXPIRED",
            };
        }
        // Only legacy human channels have permanent, null leases.
        let id = channel["channel_id"].as_str().unwrap_or("");
        return if channel["lease_until_ms"].is_null() && !is_hub_mcp_channel(id) {
            "ACTIVE"
        } else {
            "EXPIRED"
        };
    }
    match hub_now_ms.saturating_sub(channel["updated_at_ms"].as_u64().unwrap_or(0)) {
        0..60_000 => "ACTIVE",
        60_000..=RETENTION_MS => "DISCONNECTED_RETAINED",
        _ => "EXPIRED",
    }
}

/// Cached projections use the server clock recorded by their Hub snapshot.
pub fn registration_now(registration: &Value, fallback: u64) -> u64 {
    registration["server_now_ms"].as_u64().unwrap_or(fallback)
}

/// Only pre-attachment registrations have a summary lease. An empty or malformed
/// attachment map, including the result of pruning, is not a legacy registration.
pub(crate) fn legacy_registration(reg: &Value) -> bool {
    reg.get("channels").is_none()
        && reg.get("device_generation_fences").is_none()
        && reg["state"] == "ACTIVE"
        && reg["updated_at_ms"].is_u64()
}

/// Pause affects Node availability, never device ownership or the retained profile.
pub fn evaluate_node_lease(registration: &Value, now: u64) -> &'static str {
    if registration["human_paused"] == true {
        return "UNLISTENED";
    }
    let now = registration_now(registration, now);
    let channels = registration["channels"].as_object();
    if channels.is_none() {
        return if legacy_registration(registration) {
            attachment_availability(
                &json!({"state":"ACTIVE","updated_at_ms":registration["updated_at_ms"]}),
                now,
            )
        } else {
            "UNLISTENED"
        };
    }
    let mut retained = false;
    let mut expired = false;
    for channel in channels.into_iter().flat_map(|c| c.values()) {
        match attachment_availability(channel, now) {
            "ACTIVE" => return "ACTIVE",
            "DISCONNECTED_RETAINED" => retained = true,
            "EXPIRED" => expired = true,
            _ => {}
        }
    }
    if retained {
        "DISCONNECTED_RETAINED"
    } else if expired {
        "EXPIRED"
    } else {
        "UNLISTENED"
    }
}

pub(crate) fn raw_machine_name(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn machine_name(channel: &Value) -> Option<&str> {
    // Older Human device records used host_name for the raw OS name.
    ["os_host_name", "host_name"]
        .into_iter()
        .find_map(|key| raw_machine_name(&channel[key]))
}

pub fn reconcile_registration_state(reg: &mut Value, now: u64) {
    // Reconciliation at the Hub always uses its current clock, not a cached stamp.
    if let Some(fields) = reg.as_object_mut() {
        fields.remove("server_now_ms");
    }
    // Keep generation high-water marks after pruning so delayed attach retries
    // cannot resurrect an expired or superseded device incarnation.
    let removed: Vec<_> = reg["channels"]
        .as_object()
        .into_iter()
        .flat_map(|channels| {
            channels.iter().filter_map(|(id, channel)| {
                let human_device = id.ends_with(":human") && channel["host_id"] != "hub";
                let availability = attachment_availability(channel, now);
                let superseded = human_device
                    && availability == "UNLISTENED"
                    && machine_name(channel).is_some_and(|name| {
                        channels.iter().any(|(other_id, other)| {
                            other_id != id
                                && other["host_id"] != "hub"
                                && machine_name(other) == Some(name)
                                && matches!(
                                    attachment_availability(other, now),
                                    "ACTIVE" | "DISCONNECTED_RETAINED"
                                )
                        })
                    });
                (availability == "EXPIRED" || superseded).then(|| {
                    (
                        id.clone(),
                        human_device.then(|| channel["binding_generation"].as_u64().unwrap_or(0)),
                    )
                })
            })
        })
        .collect();
    for (id, generation) in removed {
        if let Some(generation) = generation {
            if !reg["device_generation_fences"].is_object() {
                reg["device_generation_fences"] = json!({});
            }
            let previous = reg["device_generation_fences"][&id].as_u64().unwrap_or(0);
            reg["device_generation_fences"][&id] = json!(previous.max(generation));
        }
        if let Some(entries) = reg["channels"].as_object_mut() {
            entries.remove(&id);
        }
    }
    reg["state"] = json!(if matches!(
        evaluate_node_lease(reg, now),
        "ACTIVE" | "DISCONNECTED_RETAINED"
    ) {
        "ACTIVE"
    } else {
        "UNLISTENED"
    });
}

/// Public attachment projection deliberately excludes fencing tokens and credentials.
pub fn attachments(reg: &Value, local_host: &str, now: u64) -> Vec<Value> {
    let now = registration_now(reg, now);
    let mut projected = std::collections::BTreeMap::new();
    for (id, channel) in reg["channels"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.iter())
    {
        let availability = attachment_availability(channel, now);
        if !matches!(availability, "ACTIVE" | "DISCONNECTED_RETAINED") {
            continue;
        }
        let hub = channel["host_id"] == "hub";
        let host = channel["host_id"].as_str().unwrap_or("");
        let host_name = channel["host_name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .or_else(|| {
                (!hub && !host.is_empty() && reg["host_id"] == host)
                    .then(|| reg["host_name"].as_str().unwrap_or_default())
                    .filter(|name| !name.is_empty())
            })
            .map(|name| {
                if !hub
                    && id.ends_with(":human")
                    && raw_machine_name(&channel["os_host_name"]).is_none()
                    && channel["display_name"] != name
                {
                    crate::core::primitives::clean_host_display(name)
                } else {
                    name
                }
            });
        let display = channel["display_name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(host_name)
            .unwrap_or(if hub { "Channel" } else { "Device" });
        let location = if hub { "hub" } else { "device" };
        let mut attachment = json!({"channel_id":id,"location":location,"display_name":display,"availability":availability,"is_local":!hub && host==local_host});
        let identity = if hub {
            if reg["harness"] == "human" {
                if let Some(plugin) = id
                    .strip_prefix("hub:")
                    .filter(|id| crate::core::primitives::validate_harness_id(id))
                {
                    attachment["plugin_id"] = json!(plugin);
                }
            }
            id.as_str()
        } else {
            attachment["host_id"] = json!(host);
            attachment["host_name"] = json!(host_name.unwrap_or(display));
            channel["host_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .unwrap_or(id)
        };
        let key = (location, identity);
        let rank = |a: &Value| (a["is_local"] == true, a["availability"] == "ACTIVE");
        if projected
            .get(&key)
            .is_none_or(|old| rank(&attachment) > rank(old))
        {
            projected.insert(key, attachment);
        }
    }
    projected.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hub_leases_expire_independently_of_permanent_channel_plugins() {
        let mut reg = json!({"harness":"human", "channels":{}});
        for id in ["hub:mcp:pull", "hub:push:sub"] {
            reg["channels"][id] =
                json!({"channel_id":id,"host_id":"hub","state":"ACTIVE","lease_until_ms":50});
        }
        for (now, expected) in [
            (49, "ACTIVE"),
            (50, "ACTIVE"),
            (51, "DISCONNECTED_RETAINED"),
            (50 + RETENTION_MS, "DISCONNECTED_RETAINED"),
            (51 + RETENTION_MS, "EXPIRED"),
        ] {
            assert_eq!(evaluate_node_lease(&reg, now), expected);
            let projected = attachments(&reg, "local", now);
            assert_eq!(projected.len(), if expected == "EXPIRED" { 0 } else { 2 });
            for item in projected {
                assert_eq!(item["availability"], expected);
                assert!(item.get("plugin_id").is_none());
            }
        }
        reg["channels"]["hub:messenger"] =
            json!({"host_id":"hub", "state":"ACTIVE", "lease_until_ms":null});
        reconcile_registration_state(&mut reg, 51 + RETENTION_MS);
        assert_eq!(reg["channels"].as_object().unwrap().len(), 1);
        assert_eq!(
            attachments(&reg, "local", u64::MAX)[0]["plugin_id"],
            "messenger"
        );
    }

    #[test]
    fn explicit_empty_channels_never_use_legacy_active_summary() {
        let mut reg = json!({"harness":"human","state":"ACTIVE","channels":{
            "host:human":{"host_id":"host","state":"ACTIVE","updated_at_ms":1,"binding_generation":4}
        }});
        reconcile_registration_state(&mut reg, 1_900_000);
        assert_eq!(reg["channels"], json!({}));
        assert!(!legacy_registration(&reg));
        for reg in [
            json!({"state":"ACTIVE"}),
            json!({"state":"ACTIVE","channels":null,"updated_at_ms":1}),
            json!({"state":"ACTIVE","channels":{},"updated_at_ms":1}),
        ] {
            assert_eq!(evaluate_node_lease(&reg, 2), "UNLISTENED");
        }
        assert_eq!(reg["state"], "UNLISTENED");
        assert_eq!(evaluate_node_lease(&reg, 1_900_001), "UNLISTENED");
        assert_eq!(
            evaluate_node_lease(
                &json!({"state":"ACTIVE","updated_at_ms":1_900_000}),
                1_900_001
            ),
            "ACTIVE"
        );
    }
    #[test]
    fn projection_deduplicates_live_attachments_and_pruning_retains_fences() {
        let mut reg = json!({"harness":"human","human_paused":false,"scope":"self","human_control_revision":4,"channels":{
            "old:human":{"host_id":"old","host_name":"Laptop","state":"UNLISTENED","binding_generation":7},
            "unknown:human":{"host_id":"unknown","state":"UNLISTENED","binding_generation":2},
            "remote:human":{"host_id":"remote","host_name":"Laptop","state":"ACTIVE","updated_at_ms":1,"binding_generation":1},
            "local:human":{"host_id":"local","host_name":"Laptop","state":"ACTIVE","updated_at_ms":100000,"binding_generation":2},
            "expired:human":{"host_id":"expired","host_name":"Retired","state":"ACTIVE","updated_at_ms":1,"binding_generation":9},
            "hub:messenger":{"host_id":"hub","display_name":"Messenger","state":"ACTIVE"}
        }});
        let projected = attachments(&reg, "local", 100001);
        assert_eq!(projected.len(), 4);
        assert!(projected.iter().any(|a| a["host_id"] == "remote"
            && a["display_name"] == "Laptop"
            && a["availability"] == "DISCONNECTED_RETAINED"));
        reg["channels"]["hub:alternate"] = reg["channels"]["hub:messenger"].clone();
        assert_eq!(
            attachments(&reg, "local", 100001)
                .iter()
                .filter(|a| a["display_name"] == "Messenger")
                .count(),
            2
        );
        let laptop = projected.iter().find(|a| a["is_local"] == true).unwrap();
        assert_eq!(laptop["host_id"], "local");
        assert_eq!(laptop["availability"], "ACTIVE");
        reg["channels"]["expired:human"]["updated_at_ms"] = json!(0);
        reg["channels"]["remote:human"]["updated_at_ms"] = json!(1900000);
        reg["channels"]["local:human"]["updated_at_ms"] = json!(2000000);
        reconcile_registration_state(&mut reg, 2000001);
        assert!(reg["channels"].get("old:human").is_none());
        assert!(reg["channels"].get("expired:human").is_none());
        assert!(
            reg["channels"].get("unknown:human").is_some(),
            "Missing hostnames never establish supersession"
        );
        assert_eq!(reg["device_generation_fences"]["old:human"], 7);
        assert_eq!(reg["device_generation_fences"]["expired:human"], 9);
        assert_eq!(reg["human_control_revision"], 4);
        assert_eq!(reg["scope"], "self");
        assert_eq!(attachments(&reg, "local", 2000001).len(), 4);
    }
    #[test]
    fn supersession_prefers_os_names_and_falls_back_for_legacy_attachments() {
        let mut reg = json!({"channels":{
            "old:human":{"host_id":"old","os_host_name":"device.local","host_name":"Old Label","state":"UNLISTENED","binding_generation":3},
            "legacy:human":{"host_id":"legacy","host_name":"device.local","state":"UNLISTENED","binding_generation":5},
            "different:human":{"host_id":"different","os_host_name":"other.local","host_name":"Shared Label","state":"UNLISTENED","binding_generation":7},
            "current:human":{"host_id":"current","os_host_name":"device.local","host_name":"Shared Label","state":"ACTIVE","updated_at_ms":99},
            "not-a-device:human":{"host_id":"not-a-device","host_name":"Hub","state":"UNLISTENED"},
            "hub:channel":{"host_id":"hub","host_name":"Hub","state":"ACTIVE"}
        }});
        reconcile_registration_state(&mut reg, 100);
        for (id, generation) in [("old:human", 3), ("legacy:human", 5)] {
            assert!(reg["channels"].get(id).is_none());
            assert_eq!(reg["device_generation_fences"][id], generation);
        }
        assert!(reg["channels"].get("different:human").is_some());
        assert!(reg["channels"].get("not-a-device:human").is_some());
    }

    #[test]
    fn exact_hub_clock_boundaries_and_stale_summary() {
        let mut reg = json!({"harness":"human","human_paused":false,"about":"Keep me","scope":"self","human_control_revision":3,"state":"UNLISTENED","channels":{"a":{"host_id":"laptop","state":"ACTIVE","updated_at_ms":1000,"owner_token":"private"}}});
        for (now, expected) in [
            (60_999, "ACTIVE"),
            (61_000, "DISCONNECTED_RETAINED"),
            (1_801_000, "DISCONNECTED_RETAINED"),
        ] {
            assert_eq!(
                attachment_availability(&reg["channels"]["a"], now),
                expected
            );
            assert_eq!(evaluate_node_lease(&reg, now), expected);
            reconcile_registration_state(&mut reg, now);
            assert_eq!(reg["channels"]["a"]["state"], "ACTIVE");
            assert_eq!(reg["about"], "Keep me");
            assert_eq!(reg["human_control_revision"], 3);
        }
        reg["server_now_ms"] = json!(1001);
        assert_eq!(evaluate_node_lease(&reg, u64::MAX), "ACTIVE");
        let projected = attachments(&reg, "laptop", u64::MAX);
        assert_eq!(projected[0]["is_local"], true);
        assert!(projected[0].get("owner_token").is_none());
        reg["channels"]["hub:messenger"] =
            json!({"host_id":"hub","state":"ACTIVE","updated_at_ms":1});
        assert_eq!(
            attachment_availability(&reg["channels"]["a"], 1_801_001),
            "EXPIRED"
        );
        assert_eq!(
            attachment_availability(&reg["channels"]["hub:messenger"], 1_801_001),
            "ACTIVE"
        );
        assert_eq!(
            attachment_availability(
                &json!({"state":"UNLISTENED","updated_at_ms":1_801_001}),
                1_801_001
            ),
            "UNLISTENED"
        );
        reconcile_registration_state(&mut reg, 1_801_001);
        assert!(reg["channels"].get("a").is_none());
        assert!(reg.get("device_generation_fences").is_none());
        assert_eq!(reg["state"], "ACTIVE");
        reg["human_paused"] = json!(true);
        reconcile_registration_state(&mut reg, 4_000_000);
        assert_eq!(reg["state"], "UNLISTENED");
        assert_eq!(reg["channels"]["hub:messenger"]["state"], "ACTIVE");
    }
}
