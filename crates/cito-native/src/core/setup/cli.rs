use super::action::SetupAction;
use super::app_bundle;
use super::config_write::{mutate_file, mutate_locked};
use super::integration::{
    apply_plugin_setup, inspect_setup_json, plugin_setup_actions, should_setup_harness,
    try_inspect_plugin_setup, IntegrationRemoval,
};
use super::login_item::commit_login_item;
#[cfg(target_os = "macos")]
use super::login_item::{inspect_profile, set_launch_at_login};
#[cfg(target_os = "macos")]
use super::relocation;
use super::removal::{
    daemon_control_config, disconnect_offline, removal_action, uninstall_setup_native,
    validate_purge_target,
};
use super::staging::{check_staging_paths, ensure_cli_shims_native};
use crate::core::cli::{unknown_flag, write_stdout};
use crate::core::primitives::{LOCAL_HUB_REQUIRED, LOCAL_HUB_URL};
use crate::core::{
    cli_value,
    config::{self, read_normalized_config, try_normalize_existing_config, ConfigSnapshot},
    control_client, identity, presentation,
    primitives::{validate_harness_id, validate_hub_name, validate_nats_url},
};
use crate::plugins::{resolve_package_root, resolve_state_and_config_paths, PluginDescriptor};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    env,
    path::Path,
    process::{Command, Stdio},
};

fn disconnect_plugin(plugin: &PluginDescriptor, dry_run: bool) -> Result<Vec<SetupAction>, String> {
    if dry_run {
        return plugin_setup_actions(plugin, "setup_remove", false, true);
    }
    let (config, _) = crate::plugins::load_native_config()?;
    crate::plugins::ensure_daemon(&config)?;
    let result = control_client::control_request(
        &config,
        &json!({"op":"setup_remove_app","harness":plugin.id}),
    )?;
    Ok(vec![removal_action(
        &plugin.id,
        &config.state_dir,
        &result,
        "Disconnected integration",
    )])
}
fn setup_mcp_url(
    state_dir: &Path,
    config_path: &Path,
    home_dir: &Path,
    selected: Option<&str>,
) -> Result<String, String> {
    use crate::plugins::{apply_hub_url_override, probe_daemon_health};
    use config::{configured_hub_url, hub_enabled, probe_hub_health, HubProbeOutcome};

    let (default, mut hubs, rest) = read_normalized_config(config_path)?;
    let default = env::var("CITO_HUB")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(default);
    let hub = selected.unwrap_or(&default);
    let mut profile = hubs.remove(hub).ok_or("Unknown Hub")?;
    if !hub_enabled(&profile) {
        return Err("Hub is disabled".into());
    }
    apply_hub_url_override(hub, &default, &mut profile)?;
    let endpoint = configured_hub_url(&profile);
    if endpoint == LOCAL_HUB_URL {
        if rest
            .get("host_hub")
            .is_none_or(|host| host["enabled"] != true)
        {
            return Err("Hub sharing is disabled".into());
        }
        let daemon = daemon_control_config(state_dir, config_path, home_dir, None)?;
        if probe_daemon_health(&daemon).is_none() {
            return Err("Shared Hub is not running".into());
        }
        let snapshot = control_client::control_request(
            &daemon,
            &json!({"op":"get_snapshot","read_only":true}),
        )
        .map_err(|_| "Cannot read shared Hub settings")?;
        let host = &snapshot["settings"]["host_hub"];
        if host["enabled"] != true || host["running"] != true {
            return Err("Shared Hub is not running".into());
        }
        return host["mcp_url"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Shared Hub MCP URL is unavailable".into());
    }
    let outcome = probe_hub_health(endpoint, true);
    match outcome {
        HubProbeOutcome::Unreachable(_) => Err("Hub is unreachable".into()),
        HubProbeOutcome::InvalidHubResponse(_) => {
            Err("Hub returned an invalid health response".into())
        }
        HubProbeOutcome::Skipped
        | HubProbeOutcome::Healthy {
            mcp_enabled: None | Some(false),
            ..
        } => Err("Hub does not advertise MCP support".into()),
        HubProbeOutcome::Healthy { mcp_url, .. } => {
            mcp_url.ok_or_else(|| "Hub does not advertise a usable MCP URL".into())
        }
    }
}

fn setup_invite(selected: Option<&str>, include_token: bool) -> Result<Value, String> {
    let config = crate::plugins::load_native_config_only()?;
    let name = selected.unwrap_or(&config.default_hub);
    let (_, mut hubs, _) = read_normalized_config(&config.config_path)?;
    let mut profile = hubs.remove(name).ok_or("Unknown Hub")?;
    crate::plugins::apply_hub_url_override(name, &config.default_hub, &mut profile)?;
    crate::plugins::ensure_daemon(&config)?;
    if config::configured_hub_url(&profile) != LOCAL_HUB_URL {
        return control_client::control_request(
            &config,
            &json!({"op":"export_hub_invite","hub":name,"include_token":include_token}),
        );
    }
    // The embedded profile itself has no join URL. Export its running HTTP ingress.
    let snapshot =
        control_client::control_request(&config, &json!({"op":"get_snapshot","read_only":true}))?;
    let host = &snapshot["settings"]["host_hub"];
    if host["enabled"] != true {
        return Err("Hub sharing is disabled".into());
    }
    if host["running"] != true {
        return Err("Shared Hub is not running".into());
    }
    let url = host["endpoint_url"]
        .as_str()
        .ok_or("Shared Hub URL unavailable")?;
    let mode = host["auth_mode"]
        .as_str()
        .ok_or("Shared Hub auth mode unavailable")?;
    let export = config::format_hub_invite(url, mode, host["token"].as_str(), include_token)?;
    let mut receipt = json!({"hub":name,"invite":export.invite,"notice":export.notice,
        "auth_mode":mode,"includes_token":mode == "token" && include_token});
    // Retain the previous JSON field for anonymous shared Hubs only; never relay
    // the legacy token-bearing command. The canonical output is always `invite`.
    if mode == "none" {
        receipt["ok"] = json!(true);
        receipt["invite_command"] = host["invite_command"].clone();
    }
    Ok(receipt)
}

pub fn run_setup_cli(args: &[String]) {
    let run = || -> Result<bool, String> {
        #[cfg(not(target_os = "macos"))]
        if let Some(flag) = args
            .iter()
            .map(|arg| arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag))
            .find(|flag| matches!(*flag, "--build-app" | "--open-app"))
        {
            return Err(format!(
                "{flag} is macOS-only; use `cito daemon` or `cito setup --login-item`"
            ));
        }
        #[cfg(target_os = "macos")]
        if args == ["--open-app"] {
            if relocation::intercept()? {
                return Ok(false);
            }
            let (config, plugins) = crate::plugins::load_native_config()?;
            crate::core::config::with_config_lock(&config.config_path, || {
                let (_, _, rest) = read_normalized_config(&config.config_path)?;
                if let Some(enabled) = config::read_launch_at_login(rest.get("launch_at_login"))? {
                    if !enabled
                        || !inspect_profile(
                            &config.state_dir,
                            &config.config_path,
                            &config.home_dir,
                        )
                    {
                        set_launch_at_login(
                            enabled,
                            &config.state_dir,
                            &config.home_dir,
                            &plugins,
                        )?;
                    }
                }
                Ok(())
            })?;
            relocation::ensure_installed_daemon(&config)?;
            if env::var("CITO_DISABLE_UI").as_deref() != Ok("1") {
                control_client::control_request(&config, &json!({"op":"reopen_ui"}))?;
            }
            return Ok(false);
        }
        let (state_dir, config_path, home_dir) = resolve_state_and_config_paths()?;

        let mut status_only = false;
        let mut dry_run = false;
        let mut force = false;
        let mut json_output = false;
        let mut uninstall = false;
        let mut invite: Option<String> = None;
        let mut print_invite = false;
        let mut include_token = false;
        let mut print_mcp_url = false;
        let mut disconnect_all = false;
        let mut purge_data = false;
        let mut set_default = false;
        let mut launch_at_login: Option<bool> = None;
        let mut build_app = false;
        let mut build_app_dest: Option<String> = None;
        let mut share_hub: Option<bool> = None;
        let mut share_port: Option<i64> = None;
        let mut share_trust = None;
        let mut hub_trust = None;
        let mut default_session_scope = None;
        let mut auto_listen = None;
        let mut host_name = None;
        let mut hub_name: Option<String> = None;
        let mut hub_url: Option<String> = None;
        let mut hub_auth: Option<String> = None;
        let mut hub_user: Option<String> = None;
        let mut hub_token: Option<String> = None;
        let mut hub_issuer: Option<String> = None;
        let mut hub_client_id: Option<String> = None;
        let mut hub_redirect_port: Option<Value> = None;
        let mut enable_hubs: Vec<String> = Vec::new();
        let mut disable_hubs: Vec<String> = Vec::new();
        let mut remove_hubs: Vec<String> = Vec::new();
        let mut enable_harnesses: Vec<String> = Vec::new();
        let mut disable_harnesses: Vec<String> = Vec::new();

        let read_val = |arg: &str, idx: usize, flag: &str| -> Result<(String, usize), String> {
            let mut next = idx;
            let allow_empty = matches!(flag, "--issuer" | "--client-id" | "--redirect-port");
            let value = cli_value::read(args, &mut next, flag, allow_empty)?;
            let value = if arg.contains('=') && !matches!(flag, "--client-id" | "--issuer") {
                value.trim()
            } else {
                value
            };
            if value.is_empty() && !allow_empty {
                return Err(format!("Missing value for {flag}"));
            }
            Ok((value.to_owned(), next))
        };

        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--status" {
                status_only = true;
            } else if arg == "--dry-run" {
                dry_run = true;
            } else if arg == "--force" {
                force = true;
            } else if arg == "--json" {
                json_output = true;
            } else if arg == "--uninstall" {
                uninstall = true;
            } else if arg == "--invite" || arg.starts_with("--invite=") {
                let (v, next_i) = read_val(arg, i, "--invite")?;
                invite = Some(v);
                i = next_i;
            } else if arg == "--print-invite" {
                print_invite = true;
            } else if arg == "--include-token" {
                include_token = true;
            } else if arg == "--print-mcp-url" {
                print_mcp_url = true;
            } else if arg == "--disconnect-all" {
                disconnect_all = true;
            } else if arg == "--purge-data" {
                purge_data = true;
            } else if arg == "--default" {
                set_default = true;
            } else if matches!(arg.as_str(), "--login-item" | "--no-login-item") {
                let enabled = arg == "--login-item";
                if launch_at_login.replace(enabled) == Some(!enabled) {
                    return Err("--login-item and --no-login-item are mutually exclusive".into());
                }
            } else if matches!(arg.as_str(), "--share-hub" | "--no-share-hub") {
                let enabled = arg == "--share-hub";
                if share_hub.replace(enabled) == Some(!enabled) {
                    return Err("--share-hub and --no-share-hub are mutually exclusive".into());
                }
            } else if let flag @ ("--trust" | "--share-trust") =
                arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag)
            {
                let (value, next_i) = read_val(arg, i, flag)?;
                let trust = crate::core::config::HubTrust::from_config(Some(&json!(value)), false)?
                    .as_str();
                if flag == "--trust" {
                    hub_trust = Some(trust);
                } else {
                    share_trust = Some(trust);
                }
                i = next_i;
            } else if arg == "--default-session-scope"
                || arg.starts_with("--default-session-scope=")
            {
                let (value, next_i) = read_val(arg, i, "--default-session-scope")?;
                default_session_scope =
                    Some(match value.as_str() {
                        "self" | "only-me" => "self",
                        "workspace" | "everyone" => "workspace",
                        _ => return Err(
                            "--default-session-scope expects only-me, everyone, self or workspace"
                                .into(),
                        ),
                    });
                i = next_i;
            } else if matches!(arg.as_str(), "--auto-listen" | "--no-auto-listen") {
                let enabled = arg == "--auto-listen";
                if auto_listen.replace(enabled) == Some(!enabled) {
                    return Err("--auto-listen and --no-auto-listen are mutually exclusive".into());
                }
            } else if arg == "--share-port" || arg.starts_with("--share-port=") {
                let (v, next_i) = read_val(arg, i, "--share-port")?;
                share_port = Some(v.parse::<i64>().unwrap_or(-1));
                i = next_i;
            } else if arg == "--build-app" || arg.starts_with("--build-app=") {
                build_app = true;
                if let Some(rest) = arg.strip_prefix("--build-app=") {
                    if !rest.trim().is_empty() {
                        build_app_dest = Some(rest.trim().to_string());
                    }
                } else if let Some(next) = args.get(i + 1) {
                    if !next.starts_with('-') {
                        build_app_dest = Some(next.clone());
                        i += 1;
                    }
                }
            } else if arg == "--host-name" || arg.starts_with("--host-name=") {
                let value = json!(cli_value::read(args, &mut i, "--host-name", true)?);
                host_name = Some(config::validate_host_name(&value)?.map(str::to_owned));
            } else if arg == "--hub" || arg.starts_with("--hub=") {
                let (v, next_i) = read_val(arg, i, "--hub")?;
                hub_name = Some(v);
                i = next_i;
            } else if arg == "--url" || arg.starts_with("--url=") {
                let (v, next_i) = read_val(arg, i, "--url")?;
                hub_url = Some(v);
                i = next_i;
            } else if arg == "--user" || arg.starts_with("--user=") {
                let (v, next_i) = read_val(arg, i, "--user")?;
                if !crate::core::primitives::validate_user(&v) {
                    return Err("INVALID_INPUT: Invalid user".into());
                }
                hub_user = Some(v);
                i = next_i;
            } else if arg == "--auth" || arg.starts_with("--auth=") {
                let (v, next_i) = read_val(arg, i, "--auth")?;
                hub_auth = Some(crate::core::config::canonical_auth_mode(&v)?);
                i = next_i;
            } else if arg == "--token" || arg.starts_with("--token=") {
                let (v, next_i) = read_val(arg, i, "--token")?;
                hub_token = Some(v);
                i = next_i;
            } else if arg == "--issuer" || arg.starts_with("--issuer=") {
                let (v, next_i) = read_val(arg, i, "--issuer")?;
                hub_issuer = Some(v);
                i = next_i;
            } else if arg == "--client-id" || arg.starts_with("--client-id=") {
                let (v, next_i) = read_val(arg, i, "--client-id")?;
                hub_client_id = Some(v);
                i = next_i;
            } else if arg == "--redirect-port" || arg.starts_with("--redirect-port=") {
                let (v, next_i) = read_val(arg, i, "--redirect-port")?;
                hub_redirect_port = Some(if v.is_empty() {
                    Value::Null
                } else {
                    json!(v.parse::<u16>().map_err(|_| {
                        "INVALID_INPUT: redirect port must be an integer from 0 to 65535"
                    })?)
                });
                i = next_i;
            } else if arg == "--enable-hub" || arg.starts_with("--enable-hub=") {
                let (v, next_i) = read_val(arg, i, "--enable-hub")?;
                enable_hubs.push(v);
                i = next_i;
            } else if arg == "--disable-hub" || arg.starts_with("--disable-hub=") {
                let (v, next_i) = read_val(arg, i, "--disable-hub")?;
                disable_hubs.push(v);
                i = next_i;
            } else if arg == "--remove-hub" || arg.starts_with("--remove-hub=") {
                let (v, next_i) = read_val(arg, i, "--remove-hub")?;
                remove_hubs.push(v);
                i = next_i;
            } else if arg == "--enable" || arg.starts_with("--enable=") {
                let (v, next_i) = read_val(arg, i, "--enable")?;
                enable_harnesses.push(v);
                i = next_i;
            } else if arg == "--disable" || arg.starts_with("--disable=") {
                let (v, next_i) = read_val(arg, i, "--disable")?;
                disable_harnesses.push(v);
                i = next_i;
            } else if arg.starts_with('-') {
                return Err(unknown_flag(arg));
            } else {
                return Err(format!("Unexpected argument: {arg}"));
            }
            i += 1;
        }

        if purge_data && !(uninstall || disconnect_all) {
            return Err("--purge-data requires --uninstall or --disconnect-all".into());
        }
        for (present, flag) in [
            (hub_user.is_some(), "--user"),
            (set_default, "--default"),
            (hub_auth.is_some(), "--auth"),
            (hub_token.is_some(), "--token"),
            (hub_issuer.is_some(), "--issuer"),
            (hub_client_id.is_some(), "--client-id"),
            (hub_redirect_port.is_some(), "--redirect-port"),
        ] {
            if present && hub_url.is_none() {
                return Err(format!("{flag} requires --url"));
            }
        }
        if include_token && !print_invite {
            return Err("--include-token requires --print-invite".into());
        }
        let mut metadata_patch = json!({});
        for (key, flag, value) in [
            ("trust", "--trust", json!(hub_trust)),
            (
                "default_session_scope",
                "--default-session-scope",
                json!(default_session_scope),
            ),
            (
                "autoListen",
                "--auto-listen or --no-auto-listen",
                json!(auto_listen),
            ),
        ] {
            if !value.is_null() {
                if hub_url.is_none() && hub_name.is_none() {
                    return Err(format!("{flag} requires --url or --hub <existing>"));
                }
                metadata_patch[key] = value;
            }
        }
        let metadata_edit =
            hub_trust.is_some() || default_session_scope.is_some() || auto_listen.is_some();
        if hub_name.is_some()
            && hub_url.is_none()
            && !metadata_edit
            && !print_mcp_url
            && !print_invite
        {
            return Err(
                "--hub requires --url, a Hub setting, --print-invite or --print-mcp-url".into(),
            );
        }
        let mut host_patch = json!({});
        for (key, value) in [
            ("enabled", json!(share_hub)),
            ("port", json!(share_port)),
            ("trust", json!(share_trust)),
        ] {
            if !value.is_null() {
                host_patch[key] = value;
            }
        }
        let host_edit = share_hub.is_some() || share_port.is_some() || share_trust.is_some();
        let hub_edit = hub_url.is_some() || metadata_edit;

        // Status can accompany build-app as a read-only query; it must never publish a bundle.
        let primary = [
            status_only,
            uninstall,
            build_app && !status_only,
            invite.is_some(),
            print_invite,
            print_mcp_url,
            disconnect_all,
        ];
        let editing = hub_edit
            || host_name.is_some()
            || host_edit
            || !enable_hubs.is_empty()
            || !disable_hubs.is_empty()
            || !remove_hubs.is_empty()
            || !enable_harnesses.is_empty()
            || !disable_harnesses.is_empty()
            || launch_at_login.is_some();
        if primary.into_iter().filter(|active| *active).count() > 1
            || (primary.contains(&true) && editing)
        {
            return Err(
                "Primary setup operations must be used separately from other setup operations"
                    .into(),
            );
        }
        if enable_hubs
            .iter()
            .any(|hub| disable_hubs.contains(hub) || remove_hubs.contains(hub))
            || disable_hubs.iter().any(|hub| remove_hubs.contains(hub))
            || enable_harnesses
                .iter()
                .any(|harness| disable_harnesses.contains(harness))
        {
            return Err("Conflicting setup operations for the same target".into());
        }
        if print_mcp_url {
            let url = setup_mcp_url(&state_dir, &config_path, &home_dir, hub_name.as_deref())?;
            write_stdout(format_args!("{url}\n"))?;
            return Ok(false);
        }
        if print_invite {
            if dry_run {
                let (default, hubs, _) = read_normalized_config(&config_path)?;
                let default = env::var("CITO_HUB")
                    .ok()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(default);
                let name = hub_name.as_deref().unwrap_or(&default);
                if !hubs.contains_key(name) {
                    return Err("Unknown Hub".into());
                }
                let receipt = json!({"ok":true,"dry_run":true,"op":"export_hub_invite",
                    "hub":name,"configPath":config_path,"stateDir":state_dir,
                    "detail":"Preview invite export; no credentials printed or live availability checked"});
                write_stdout(format_args!("{receipt}\n"))?;
                return Ok(false);
            }
            let receipt = setup_invite(hub_name.as_deref(), include_token)?;
            let invite = receipt["invite"].as_str().ok_or("Invite unavailable")?;
            if json_output {
                write_stdout(format_args!("{receipt}\n"))?;
            } else {
                write_stdout(format_args!("{invite}\n"))?;
            }
            if let Some(notice) = receipt["notice"].as_str() {
                eprintln!("{notice}");
            }
            return Ok(false);
        }
        if invite.is_some() || disconnect_all {
            let action = if let Some(invite) = invite {
                json!({"op":"paste_hub_invite","invite":invite})
            } else {
                json!({"op":"setup_disconnect_all","purge_data":purge_data})
            };
            if dry_run {
                if disconnect_all {
                    let target = crate::support::publication_target(&config_path)?;
                    let before = ConfigSnapshot::read(&config_path)?;
                    let config =
                        daemon_control_config(&state_dir, &config_path, &home_dir, Some(&before))?;
                    if purge_data {
                        validate_purge_target(&config, &target)?;
                    }
                    let plugins = crate::plugins::load_plugins_readonly(&state_dir);
                    let actions = IntegrationRemoval::preflight(&plugins).preview();
                    let mut receipt = json!({"ok":true,"dry_run":true,"op":action["op"],
                        "purge_data":purge_data,"configPath":config_path,"stateDir":state_dir,
                        "actions":actions.iter().map(SetupAction::to_json).collect::<Vec<_>>()});
                    receipt["detail"] = json!(if purge_data {
                        "Disconnect local agent integrations, reset configuration and delete local data"
                    } else {
                        "Disconnect local agent integrations; retain configuration and local data"
                    });
                    write_stdout(format_args!("{receipt}\n"))?;
                } else {
                    let mut receipt = json!({"ok":true,"dry_run":true,"op":action["op"],
                        "configPath":config_path,"stateDir":state_dir});
                    let invite = action["invite"].as_str().ok_or("Missing invite")?;
                    let (raw, _) = ConfigSnapshot::read(&config_path)?.invite_config()?;
                    let admitted = crate::core::host_hub::admit_hub_invite(invite, &raw)?;
                    receipt["config"] = admitted.summary(&raw);
                    receipt["detail"] =
                        json!("Import an invite into this profile; live availability not checked");
                    write_stdout(format_args!("{receipt}\n"))?;
                }
                return Ok(false);
            }
            if disconnect_all {
                let target = crate::support::publication_target(&config_path)?;
                let before = ConfigSnapshot::read(&config_path)?;
                let config =
                    daemon_control_config(&state_dir, &config_path, &home_dir, Some(&before))?;
                let receipt = if crate::plugins::probe_daemon_health(&config).is_none() {
                    // Do not start a daemon just to remove data it may not be able to open.
                    disconnect_offline(&config, &before, &target, purge_data)?
                } else {
                    before.check_current(&config_path)?;
                    control_client::control_request_with_commit_receipt(&config, &action)?
                };
                if receipt["ok"] == false {
                    if json_output {
                        let _ = write_stdout(format_args!("{receipt}\n"));
                    }
                    return Err(receipt["error"]
                        .as_str()
                        .map_or_else(|| receipt.to_string(), str::to_owned));
                }
                write_stdout(format_args!("{receipt}\n"))?;
                return Ok(false);
            }
            let (config, _) = crate::plugins::load_native_config()?;
            crate::plugins::ensure_daemon(&config)?;
            let result = control_client::control_request(&config, &action)?;
            write_stdout(format_args!("{result}\n"))?;
            return Ok(false);
        }
        let plugins = crate::plugins::load_plugins_readonly(&state_dir);
        for h in enable_harnesses.iter().chain(&disable_harnesses) {
            if plugins.rejected_ids.contains(h) {
                return Err(format!(
                    "PLUGIN_LOAD_ERROR: Invalid plugin manifest for {h}"
                ));
            }
            if !validate_harness_id(h) || !plugins.agent_plugins().iter().any(|p| &p.id == h) {
                return Err(format!("Unknown harness: {h}"));
            }
        }
        if dry_run && !status_only && (build_app || uninstall) {
            let before = uninstall
                .then(|| ConfigSnapshot::read(&config_path))
                .transpose()?;
            let current_default =
                daemon_control_config(&state_dir, &config_path, &home_dir, before.as_ref())?
                    .default_hub;
            let action = SetupAction {
                target: "cito".to_string(),
                path: if build_app {
                    app_bundle::bundle_inputs(
                        build_app_dest.as_deref(),
                        &state_dir,
                        &resolve_package_root(),
                    )?
                    .destination
                    .to_string_lossy()
                    .into_owned()
                } else {
                    state_dir.to_string_lossy().into_owned()
                },
                status: "planned".to_string(),
                backup_path: None,
                detail: if build_app {
                    "Build application bundle".to_string()
                } else if purge_data {
                    "Unlisten all, stop daemon, remove integrations and purge local data"
                        .to_string()
                } else {
                    "Stop local agent listeners and daemon, remove integrations and runtime files; retain local data".to_string()
                },
            };
            let mut actions = vec![action];
            if uninstall {
                actions.extend(IntegrationRemoval::preflight(&plugins).preview());
            }
            emit_setup_result(
                &config_path,
                &current_default,
                true,
                &actions,
                json_output,
                Ok(None),
            )?;
            return Ok(false);
        }

        if status_only {
            let inspection = inspect_setup_json(&state_dir, &config_path, &home_dir, &plugins);
            if json_output {
                let printed = write_stdout(format_args!("{inspection:#}\n"));
                if inspection["ok"] == false {
                    std::process::exit(1);
                }
                printed?;
            } else {
                if inspection["ok"] == false {
                    return Err(inspection["error"]
                        .as_str()
                        .unwrap_or("Configuration inspection failed")
                        .into());
                }
                let exists_str = if config_path.exists() {
                    "exists"
                } else {
                    "default"
                };
                write_stdout(format_args!(
                    "Cito Configuration: {} ({exists_str})\nDefault Hub: {}\n{}",
                    config_path.display(),
                    inspection["default_hub"].as_str().unwrap_or("local"),
                    presentation::format_host_name_status(&inspection["host_name"]),
                ))?;
                if let Some(hubs) = inspection.get("hubs").and_then(|v| v.as_object()) {
                    for (name, h) in hubs {
                        let u = h
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or(LOCAL_HUB_URL);
                        let a = h.get("authMode").and_then(|v| v.as_str()).unwrap_or("none");
                        let e = h.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                        write_stdout(format_args!(
                            "  - hub {name}: {u} (auth={a}, enabled={e})\n"
                        ))?;
                    }
                }
                if let Some(hs) = inspection.get("harnesses").and_then(|v| v.as_array()) {
                    for h in hs {
                        let id = h.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let tier = h.get("tier").and_then(|v| v.as_str()).unwrap_or("stable");
                        if let Some(error) = h["error"].as_str() {
                            write_stdout(format_args!(
                                "  - harness {id} [{tier}]: status=unknown, error={error}\n"
                            ))?;
                            continue;
                        }
                        let inst = h
                            .get("installed")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let cfg = h
                            .get("configured")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        write_stdout(format_args!(
                            "  - harness {id} [{tier}]: installed={inst}, configured={cfg}\n"
                        ))?;
                    }
                }
            }
            return Ok(false);
        }

        if uninstall {
            let (default_hub, actions) =
                uninstall_setup_native(&state_dir, &config_path, &home_dir, &plugins, purge_data)
                    .inspect_err(|e| {
                    if json_output {
                        let receipt =
                            json!({"ok":false,"error":presentation::presentation_error(e)});
                        let _ = write_stdout(format_args!("{receipt}\n"));
                    }
                })?;
            emit_setup_result(
                &config_path,
                &default_hub,
                false,
                &actions,
                json_output,
                Ok(None),
            )?;
            return Ok(false);
        }
        let raw_config = crate::core::config::read_config_text(&config_path)?;
        let (default_hub, existing_hubs, rest) =
            try_normalize_existing_config(raw_config.as_deref())?;
        let refresh_apps =
            !host_edit || !enable_harnesses.is_empty() || !disable_harnesses.is_empty();
        let reconcile = |built_app: Option<&Path>| -> Result<(), String> {
            let config = daemon_control_config(&state_dir, &config_path, &home_dir, None)?;
            if let Some(existing) = crate::plugins::probe_daemon_health(&config) {
                if let Some(app) = built_app {
                    crate::plugins::stop_daemon(&config, &existing)?;
                    // status runs ensure_daemon from the published helper, even if setup
                    // itself was invoked from a checkout or a different installation.
                    let status = Command::new(app.join("Contents/MacOS/Cito"))
                        .env_remove("CITO_UI_BINARY")
                        .env_remove("CITO_BUILTIN_PLUGINS_DIR")
                        .arg("status")
                        .stdout(Stdio::null())
                        .status()
                        .map_err(|e| e.to_string())?;
                    if !status.success() {
                        return Err(format!("Rebuilt application status failed: {status}"));
                    }
                } else {
                    crate::plugins::ensure_daemon(&config)?;
                }
                let mut failures = Vec::new();
                for op in [
                    host_edit.then_some("set_host_hub"),
                    refresh_apps.then_some("refresh_available"),
                ]
                .into_iter()
                .flatten()
                {
                    let problem = match control_client::control_request(&config, &json!({"op":op}))
                    {
                        Ok(result) => result["warning"]
                            .as_str()
                            .or_else(|| result["maintenance_warning"].as_str())
                            .map(str::to_owned),
                        Err(error) => Some(error),
                    };
                    if let Some(problem) = problem {
                        let stage = if op == "set_host_hub" {
                            "Hub reload"
                        } else {
                            "App discovery refresh"
                        };
                        failures.push(format!(
                            "{stage}: {}",
                            presentation::presentation_error(&problem)
                        ));
                    }
                }
                if !failures.is_empty() {
                    return Err(failures.join("; "));
                }
            }
            Ok(())
        };
        if build_app {
            // Keep the displaced helper verifiable until the old daemon exits.
            let (app_path, bytes, _previous) = app_bundle::build_mac_app_bundle_from_root(
                build_app_dest.as_deref(),
                &state_dir,
                &plugins,
                &resolve_package_root(),
            )?;
            reconcile(Some(&app_path))
                .map_err(|e| format!("Application built; daemon update incomplete: {e}"))?;
            if json_output {
                let out = json!({
                    "appPath": app_path.to_string_lossy(),
                    "bytes": bytes,
                });
                write_stdout(format_args!("{out:#}\n"))?;
            } else {
                write_stdout(format_args!(
                    "Built {} ({bytes} bytes)\n",
                    app_path.display()
                ))?;
            }
            return Ok(true);
        }

        let only_disable = !disable_harnesses.is_empty()
            && enable_harnesses.is_empty()
            && host_name.is_none()
            && !hub_edit
            && enable_hubs.is_empty()
            && disable_hubs.is_empty()
            && remove_hubs.is_empty()
            && launch_at_login.is_none()
            && !host_edit;

        if only_disable {
            let mut actions = Vec::new();
            let disconnect = disable_harnesses.iter().try_for_each(|h| {
                if let Some(p) = plugins.find_by_id(h) {
                    actions.extend(disconnect_plugin(p, dry_run)?);
                }
                Ok::<_, String>(())
            });
            let plugin_committed = !dry_run && !actions.is_empty();
            let report = disconnect.and_then(|()| {
                if dry_run { Ok(()) } else { reconcile(None) }.map_err(|error| {
                    if plugin_committed {
                        format!("Integration changes saved; daemon update incomplete: {error}")
                    } else {
                        error
                    }
                })
            });
            if report.is_ok() || plugin_committed {
                emit_setup_result(
                    &config_path,
                    &default_hub,
                    dry_run,
                    &actions,
                    json_output,
                    report.as_ref().map(|()| None).map_err(String::as_str),
                )?;
            }
            return report.map(|()| !dry_run);
        }

        for n in enable_hubs
            .iter()
            .chain(disable_hubs.iter())
            .chain(remove_hubs.iter())
        {
            if !existing_hubs.contains_key(n) && !validate_hub_name(n) {
                return Err(format!("Invalid hub name: {n}"));
            }
        }
        for n in &remove_hubs {
            if n == "local" {
                return Err("Cannot remove reserved 'local' hub; disable it instead".to_string());
            }
        }

        let explicit_name = hub_name
            .as_deref()
            .map(|name| {
                let name = name.trim();
                if existing_hubs.contains_key(name) {
                    Ok(name.to_owned())
                } else {
                    identity::resolve_explicit_hub_name(name)
                        .ok_or_else(|| format!("Invalid hub name: {name}"))
                }
            })
            .transpose()?;
        let url = hub_url.as_deref().map(validate_nats_url).transpose()?;
        let selects_embedded = url.as_deref() == Some(LOCAL_HUB_URL)
            || explicit_name.as_deref() == Some("local")
            || (url.is_none()
                && explicit_name
                    .as_ref()
                    .and_then(|name| existing_hubs.get(name))
                    .is_some_and(|profile| config::configured_hub_url(profile) == LOCAL_HUB_URL));
        if selects_embedded && hub_trust.is_some() {
            return Err("Use --share-trust to set trust for local Hub sharing".into());
        }
        if selects_embedded && auto_listen.is_some() {
            return Err(
                "Use cito auto-listen to change the built-in Hub's Auto-Listen policy".into(),
            );
        }
        let metadata_only = metadata_edit
            && !set_default
            && hub_user.is_none()
            && hub_auth.is_none()
            && hub_token.is_none()
            && hub_issuer.is_none()
            && hub_client_id.is_none()
            && hub_redirect_port.is_none();
        let metadata_target = if metadata_only {
            let mut matches = existing_hubs.iter().filter(|(name, profile)| {
                explicit_name
                    .as_ref()
                    .is_none_or(|selected| selected == *name)
                    && url.as_deref().is_none_or(|url| {
                        crate::core::primitives::same_canonical_hub_endpoint(
                            url,
                            identity::string(profile, "url"),
                        )
                    })
            });
            let found = matches.next();
            if matches.next().is_some() {
                return Err("More than one Hub uses this URL; specify --hub".into());
            }
            match found {
                Some((name, _)) if remove_hubs.contains(name) => {
                    return Err("Conflicting setup operations for the same target".into());
                }
                Some((name, profile)) => Some((name.as_str(), profile)),
                None if url.is_none() => return Err("Unknown Hub to edit".into()),
                None => None,
            }
        } else {
            None
        };
        let isolated = host_name.is_none()
            && launch_at_login.is_none()
            && enable_hubs.is_empty()
            && disable_hubs.is_empty()
            && remove_hubs.is_empty()
            && enable_harnesses.is_empty()
            && disable_harnesses.is_empty();
        if isolated && !dry_run {
            // URL-selected metadata edits use the config snapshot check below.
            let action = if !host_edit && url.is_none() {
                metadata_target.map(|(name, profile)| json!({"op":"setup_save_hub","edit":true,
                    "original_name":name,"expected_url":config::configured_hub_url(profile),"config":metadata_patch}))
            } else if !hub_edit && share_trust.is_some() {
                let mut action = host_patch.clone();
                action["op"] = json!("set_host_hub");
                Some(action)
            } else {
                None
            };
            if let Some(action) = action {
                let config = daemon_control_config(&state_dir, &config_path, &home_dir, None)?;
                if crate::plugins::probe_daemon_health(&config).is_some() {
                    crate::plugins::ensure_daemon(&config)?;
                    let result = control_client::control_request(&config, &action)?;
                    if let Some(warning) = result["maintenance_warning"]
                        .as_str()
                        .or_else(|| result["warning"].as_str())
                    {
                        return Err(warning.into());
                    }
                    emit_setup_result(
                        &config_path,
                        &default_hub,
                        false,
                        &[SetupAction {
                            target: "cito".into(),
                            path: config_path.display().to_string(),
                            status: "updated".into(),
                            backup_path: None,
                            detail: "Updated Hub settings".into(),
                        }],
                        json_output,
                        Ok(None),
                    )?;
                    return Ok(false);
                }
            }
        }
        let editing_endpoints = (url.is_some() && metadata_target.is_none())
            || !enable_hubs.is_empty()
            || !disable_hubs.is_empty()
            || !remove_hubs.is_empty()
            || host_edit;
        // An ephemeral listener's port belongs to the daemon, not the file.
        let host = rest.get("host_hub").unwrap_or(&Value::Null);
        let live_port = if editing_endpoints
            && share_hub != Some(false)
            && share_port.is_none()
            && host["enabled"] == true
            && host["port"] == 0
        {
            let control = daemon_control_config(&state_dir, &config_path, &home_dir, None)?;
            if crate::plugins::probe_daemon_health(&control).is_some() {
                let snapshot = control_client::control_request(
                    &control,
                    &json!({"op":"get_snapshot","read_only":true}),
                )?;
                let host = &snapshot["settings"]["host_hub"];
                host["port"]
                    .as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|_| host["running"] == true)
            } else {
                None
            }
        } else {
            None
        };
        let mut validated_hub: Option<(String, Value)> = None;
        let mut hub_warning = None;
        if let Some(url) = url.as_deref().filter(|_| metadata_target.is_none()) {
            if explicit_name.as_ref().is_some_and(|name| {
                existing_hubs
                    .keys()
                    .any(|other| other != name && other.eq_ignore_ascii_case(name))
            }) {
                return Err("INVALID_INPUT: Hub name already exists".into());
            }
            if explicit_name.as_deref() == Some("local") && url != LOCAL_HUB_URL {
                return Err(format!("INVALID_INPUT: {LOCAL_HUB_REQUIRED}"));
            }
            let mut entry = metadata_patch.as_object().cloned().unwrap_or_default();
            entry.insert("url".to_string(), json!(url));
            if let Some(ref user) = hub_user {
                entry.insert("user".into(), json!(user));
            }
            if let Some(ref auth) = hub_auth {
                entry.insert("authMode".into(), json!(auth));
            }
            if let Some(ref t) = hub_token {
                entry.insert("token".to_string(), json!(t.trim()));
            }
            if let Some(ref iss) = hub_issuer {
                entry.insert(
                    "issuer".to_string(),
                    if iss.is_empty() {
                        Value::Null
                    } else {
                        json!(iss)
                    },
                );
            }
            if let Some(ref cid) = hub_client_id {
                entry.insert(
                    "clientId".to_string(),
                    if cid.is_empty() {
                        Value::Null
                    } else {
                        json!(cid)
                    },
                );
            }
            if let Some(port) = hub_redirect_port {
                entry.insert("redirectPort".into(), port);
            }
            let patch = Value::Object(entry);
            let selected = match explicit_name {
                Some(name) => Some(name),
                None => {
                    config::unique_hub_at_endpoint(Some(&existing_hubs), &patch)?.map(str::to_owned)
                }
            };
            // Only credential-free discovery may be needed to choose an unnamed target.
            let health = selected
                .is_none()
                .then(|| config::probe_hub_health(url, true));
            let name = selected.unwrap_or_else(|| {
                config::available_hub_name(
                    health.as_ref().and_then(|h| h.name()).map(str::to_owned),
                    Some(&existing_hubs),
                    &patch["url"],
                    config::HubNameUse::Fresh,
                )
            });
            if remove_hubs.contains(&name) {
                return Err("Conflicting setup operations for the same target".into());
            }
            let base = existing_hubs.get(&name).unwrap_or(&Value::Null);
            if default_session_scope.is_some()
                && base.is_object()
                && !crate::core::primitives::same_canonical_hub_endpoint(
                    config::configured_hub_url(base),
                    url,
                )
            {
                return Err("Set --default-session-scope after saving the Hub's new URL".into());
            }
            let mut entry = config::merge_hub_config(base, &patch)?;
            if disable_hubs.contains(&name) || enable_hubs.contains(&name) || base.is_null() {
                entry["enabled"] = json!(!disable_hubs.contains(&name));
            }
            if host["enabled"] == true
                && share_hub != Some(false)
                && share_port.is_none()
                && config::hub_enabled(&entry)
            {
                // Check the selected endpoint before sending a submitted credential.
                crate::core::host_hub::validate_hub_edit(
                    &json!({"host_hub":host,"hubs":{&name:{"url":url}}}),
                    live_port,
                    Some(&name),
                )?;
            }
            let (mut entry, warning, _) = config::admit_hub_config(
                base,
                entry,
                hub_auth.is_some(),
                hub_user.is_none() && hub_trust.is_none(),
                health,
            )?;
            entry.as_object_mut().unwrap().remove("discovered_name");
            validated_hub = Some((name, entry));
            hub_warning = warning;
        }

        let removal_generation = (!dry_run && !remove_hubs.is_empty())
            .then(|| crate::support::try_random_hex(16))
            .transpose()?;
        let mut resolved_default_hub = "local".to_string();
        let mut transform = |existing: Option<&str>| {
            let (mut def_hub, mut hubs, mut rest) = try_normalize_existing_config(existing)?;
            let had_enabled_hub = hubs.values().any(config::hub_enabled);
            let had_remote_before = hubs
                .iter()
                .any(|(name, hub)| name != "local" && hub["url"] != LOCAL_HUB_URL);

            if (validated_hub.is_some() || metadata_target.is_some() || live_port.is_some())
                && existing != raw_config.as_deref()
            {
                let compatible = raw_config
                    .as_deref()
                    .zip(existing)
                    .map(|(before, current)| {
                        let before = Value::Object(config::parse_config_object(before)?);
                        let current = Value::Object(config::parse_config_object(current)?);
                        Ok::<_, String>(config::unchanged_since_discovery(&before, &current))
                    })
                    .transpose()?
                    .unwrap_or(false);
                if !compatible {
                    return Err(
                        "INVALID_INPUT: Configuration changed during discovery; retry".into(),
                    );
                }
            }
            if let Some((ref hname, ref hentry)) = validated_hub {
                hubs.insert(hname.clone(), hentry.clone());
                if set_default || (!had_remote_before && def_hub == "local" && hname != "local") {
                    def_hub = hname.clone();
                }
            }
            if let Some((name, base)) = metadata_target {
                crate::core::primitives::canonical_hub_endpoint(config::configured_hub_url(base))?;
                let draft = config::merge_hub_config(base, &metadata_patch)?;
                // Same-authority metadata edits use the saved profile's admission rules.
                let (profile, _, _) = config::admit_hub_config(base, draft, false, false, None)?;
                hubs.insert(name.to_owned(), profile);
            }
            for n in &enable_hubs {
                let Some(Value::Object(ref mut m)) = hubs.get_mut(n) else {
                    return Err(format!("Unknown hub: {n}"));
                };
                m.remove("disabled");
                m.insert("enabled".to_string(), json!(true));
            }
            for n in &disable_hubs {
                let Some(Value::Object(ref mut m)) = hubs.get_mut(n) else {
                    return Err(format!("Unknown hub: {n}"));
                };
                m.remove("disabled");
                m.insert("enabled".to_string(), json!(false));
            }
            for n in &remove_hubs {
                if hubs.remove(n).is_none() {
                    return Err(format!("Unknown hub: {n}"));
                }
            }
            if let Some(generation) = &removal_generation {
                let pending = rest
                    .entry(ConfigSnapshot::PENDING_HUB_REMOVALS)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("Invalid pending Hub removals")?;
                for name in &remove_hubs {
                    pending.insert(name.clone(), json!(generation));
                }
            }
            // Preserve an enabled Hub without blocking edits to legacy all-disabled profiles.
            if had_enabled_hub && !hubs.values().any(config::hub_enabled) {
                return Err("INVALID_INPUT: At least one Hub must remain enabled".into());
            }
            if let Some(order) = rest.get_mut("hub_order").and_then(Value::as_array_mut) {
                order.retain(|name| name.as_str().is_some_and(|name| hubs.contains_key(name)));
            }

            let listener = if host_edit {
                let (host, settings) =
                    config::apply_host_hub_patch(&rest["host_hub"], &host_patch)?;
                rest.insert("host_hub".into(), host);
                Some(settings)
            } else {
                None
            };

            if launch_at_login.is_some() {
                config::write_launch_at_login(&mut rest, launch_at_login);
            }
            match &host_name {
                Some(Some(name)) => {
                    rest.insert("host_name".into(), json!(name));
                }
                Some(None) => {
                    rest.remove("host_name");
                }
                None => {}
            }

            let mut next_obj = Map::new();
            next_obj.insert("default_hub".to_string(), json!(def_hub));
            next_obj.insert("hubs".to_string(), Value::Object(hubs));
            for (k, v) in rest {
                next_obj.insert(k, v);
            }
            let mut next = Value::Object(next_obj);
            if editing_endpoints {
                let edited = validated_hub
                    .as_ref()
                    .map(|(name, _)| name.as_str())
                    .or_else(|| enable_hubs.first().map(String::as_str));
                if let Some(settings) = listener {
                    let mut address = settings.address;
                    if let Some(port) = live_port {
                        address.set_port(port);
                    }
                    crate::core::host_hub::validate_hub_endpoints(
                        &next,
                        settings.enabled.then_some(address),
                        edited,
                    )?;
                } else {
                    crate::core::host_hub::validate_hub_edit(&next, live_port, edited)?;
                }
            } else {
                try_normalize_existing_config(Some(&next.to_string()))?;
            }
            config::repair_default_hub(&mut next);
            resolved_default_hub = next["default_hub"].as_str().unwrap_or("local").to_owned();
            let next_content = format!("{}\n", serde_json::to_string_pretty(&next).unwrap());
            match existing {
                None => Ok((
                    "created".to_string(),
                    Some(next_content),
                    format!(
                        "Created {} (default_hub: {resolved_default_hub})",
                        config_path.display()
                    ),
                )),
                Some(ex) if ex == next_content => Ok((
                    "unchanged".to_string(),
                    None,
                    format!("{} already up to date", config_path.display()),
                )),
                Some(_) => Ok((
                    "updated".to_string(),
                    Some(next_content),
                    format!(
                        "Updated {} (default_hub: {resolved_default_hub})",
                        config_path.display()
                    ),
                )),
            }
        };
        let (config_action, login_item) = if let Some(enabled) =
            launch_at_login.filter(|_| !dry_run)
        {
            let canonical = crate::support::publication_target(&config_path)?;
            let (action, update) = config::with_config_lock(&canonical, || {
                let saved = config::read_config_text(&canonical)?;
                let change = transform(saved.as_deref())?;
                commit_login_item(
                    enabled,
                    &state_dir,
                    &config_path,
                    &home_dir,
                    &plugins,
                    || {
                        mutate_locked("cito", &canonical, false, Some(0o600), |old| {
                            if old != saved.as_deref() {
                                return Err("Configuration changed during login item update".into());
                            }
                            Ok(change)
                        })
                    },
                )
            })?;
            (
                action,
                update.map(|update| {
                    update.changed.then(|| SetupAction {
                        target: "cito".into(),
                        path: update.path.display().to_string(),
                        status: "updated".into(),
                        backup_path: None,
                        detail: if enabled {
                            "Installed login item"
                        } else {
                            "Removed login item"
                        }
                        .into(),
                    })
                }),
            )
        } else {
            (
                mutate_file("cito", &config_path, dry_run, Some(0o600), transform)?,
                Ok(None),
            )
        };

        let committed = !dry_run && matches!(config_action.status.as_str(), "created" | "updated");
        let setup_error = |error: String| {
            if committed {
                format!(
                    "Configuration saved; setup incomplete: {}",
                    presentation::presentation_error(&error)
                )
            } else {
                error
            }
        };
        let saved_error = |error: String| {
            format!(
                "Configuration saved; daemon update incomplete: {}",
                presentation::presentation_error(&error)
            )
        };

        // The config commit already removed every target. Its backup proves
        // membership even to a daemon started after the commit.
        let removed_from = config_action.backup_path.clone();
        let mut actions = vec![config_action];
        let mut failures = Vec::new();
        match login_item {
            Ok(update) => actions.extend(update),
            Err(error) => failures.push(format!(
                "Configuration saved; login item update failed: {error}"
            )),
        }
        if let Some(generation) = removal_generation {
            let daemon = crate::plugins::load_native_config_only()
                .and_then(|config| crate::plugins::ensure_daemon(&config).map(|()| config));
            match daemon {
                Err(error) => failures.push(saved_error(error)),
                Ok(config) => {
                    for hub in &remove_hubs {
                        let request =
                            json!({"op":"setup_remove_hub","hub":hub,"removed_from":removed_from});
                        match control_client::control_request(&config, &request) {
                            Ok(result) => {
                                let action =
                                    removal_action(hub, &config_path, &result, "Removed hub");
                                if action.status != "warning"
                                    && result["ok"] == true
                                    && result["committed"] == true
                                    && result["durability"] != "unverified"
                                {
                                    let clear = || {
                                        let target =
                                            crate::support::publication_target(&config_path)?;
                                        config::with_config_lock(&target, || {
                                            ConfigSnapshot::read(&config_path)?
                                                .complete_hub_removal_locked(
                                                    &config_path,
                                                    &target,
                                                    hub,
                                                    &generation,
                                                )
                                        })
                                    };
                                    if let Err(error) = clear() {
                                        failures.push(saved_error(error));
                                    }
                                }
                                actions.push(action);
                            }
                            Err(error) => failures.push(saved_error(error)),
                        }
                    }
                }
            }
        }
        if !failures.is_empty() {
            let error = failures.join("; ");
            emit_setup_result(
                &config_path,
                &resolved_default_hub,
                false,
                &actions,
                json_output,
                Err(&error),
            )?;
            return Err(error);
        }

        let bare_setup = enable_harnesses.is_empty()
            && disable_harnesses.is_empty()
            && host_name.is_none()
            && !hub_edit
            && enable_hubs.is_empty()
            && disable_hubs.is_empty()
            && remove_hubs.is_empty()
            && launch_at_login.is_none()
            && !host_edit;
        let plugins = if dry_run {
            check_staging_paths(&state_dir)?;
            plugins
        } else {
            ensure_cli_shims_native(&state_dir, &plugins).map_err(setup_error)?;
            crate::plugins::load_plugins_readonly(&state_dir)
        };
        let enabled_set: HashSet<String> = enable_harnesses.into_iter().collect();
        let disabled_set: HashSet<String> = disable_harnesses.into_iter().collect();

        let mut plugin_committed = false;
        let plugin_result = (|| {
            for plugin in plugins.agent_plugins() {
                if disabled_set.contains(&plugin.id) {
                    let removed = disconnect_plugin(plugin, dry_run).map_err(setup_error)?;
                    plugin_committed |= !dry_run && !removed.is_empty();
                    actions.extend(removed);
                    continue;
                }
                let should_cfg = should_setup_harness(plugin, &enabled_set, bare_setup);
                if !should_cfg {
                    let (paths, inspection_error) = match try_inspect_plugin_setup(plugin) {
                        Ok((_, _, paths)) => (paths, None),
                        Err(error) => (Vec::new(), Some(error)),
                    };
                    if paths.is_empty() && !plugin.is_builtin && inspection_error.is_none() {
                        continue;
                    }
                    actions.push(SetupAction {
                        target: plugin.id.clone(),
                        path: paths.first().cloned().unwrap_or_else(|| plugin.id.clone()),
                        status: if inspection_error.is_some() {
                            "warning"
                        } else {
                            "skipped"
                        }
                        .into(),
                        backup_path: None,
                        detail: inspection_error
                            .map(|error| {
                                format!(
                                    "Plugin inspection failed: {}",
                                    presentation::presentation_error(&error)
                                )
                            })
                            .unwrap_or_else(|| {
                                format!(
                                    "Skipped {} harness '{}' (pass --enable {} to configure)",
                                    plugin.tier, plugin.id, plugin.id
                                )
                            }),
                    });
                    continue;
                }
                let applied = apply_plugin_setup(plugin, force, dry_run).map_err(setup_error)?;
                plugin_committed |= !dry_run
                    && applied
                        .iter()
                        .any(|a| matches!(a.status.as_str(), "created" | "updated" | "removed"));
                actions.extend(applied);
            }
            Ok(())
        })();
        let report = plugin_result.and_then(|()| {
            if dry_run { Ok(()) } else { reconcile(None) }.map_err(|error| {
                if committed {
                    saved_error(error)
                } else if plugin_committed {
                    format!("Integration changes saved; daemon update incomplete: {error}")
                } else {
                    error
                }
            })
        });
        if report.is_ok() || committed || plugin_committed {
            emit_setup_result(
                &config_path,
                &resolved_default_hub,
                dry_run,
                &actions,
                json_output,
                report
                    .as_ref()
                    .map(|()| hub_warning)
                    .map_err(String::as_str),
            )?;
        }
        report.map(|()| !dry_run)
    };

    match run() {
        Ok(true) => {
            // Cleanup also requires the resulting native configuration to be valid.
            let _ = crate::plugins::load_native_config();
        }
        Ok(false) => {}
        Err(err) => presentation::exit_cli_error("cito setup", &err),
    }
}

fn emit_setup_result(
    config_path: &Path,
    default_hub: &str,
    dry_run: bool,
    actions: &[SetupAction],
    json_output: bool,
    report: Result<Option<&str>, &str>,
) -> Result<(), String> {
    let advisory = report.ok().flatten();
    let ok = report.is_ok() && !actions.iter().any(|a| a.status == "conflict");
    let printed = if json_output {
        let mut out = json!({
            "ok": ok,
            "dryRun": dry_run,
            "configPath": config_path.to_string_lossy(),
            "default_hub": default_hub,
            "actions": actions.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
        });
        if let Some(warning) = advisory {
            out["warning"] = json!(warning);
            if !dry_run {
                out["committed"] = json!(true);
            }
        }
        if let Err(error) = report {
            out["committed"] = json!(true);
            out["error"] = json!(presentation::presentation_error(error));
        }
        write_stdout(format_args!("{out:#}\n"))
    } else {
        if let Some(warning) = advisory {
            eprintln!("{warning}");
        }
        actions.iter().try_for_each(|a| {
            write_stdout(format_args!(
                "[{}] {}: {} ({})\n",
                a.status, a.target, a.path, a.detail
            ))
        })
    };
    if report.is_ok() && !ok {
        for conflict in actions.iter().filter(|a| a.status == "conflict") {
            eprintln!(
                "cito setup: conflict in {}: {}",
                conflict.path, conflict.detail
            );
        }
        std::process::exit(1);
    }
    // The caller reports the primary operation failure, if any.
    if report.is_err() {
        Ok(())
    } else {
        printed
    }
}
