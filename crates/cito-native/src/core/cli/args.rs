use super::{terminal::decode_inbox_reference, usage::command_usage};
use crate::core::primitives::split_scoped_id;
use crate::plugins::LoadedPlugins;
use serde_json::{json, Map, Value};

pub fn unknown_flag(raw: &str) -> String {
    let name = raw.split_once('=').map_or(raw, |(name, _)| name);
    format!("Unknown flag: {}", super::terminal::terminal_text(name))
}

pub(super) fn read_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    crate::core::cli_value::read(args, i, flag, false).map(str::to_owned)
}
pub(super) fn management_cli(cmd: &str) -> bool {
    matches!(
        cmd,
        "devices" | "scope" | "pin" | "unpin" | "auto-listen" | "grant" | "approvals"
    )
}

fn exact_node_route(raw: &str) -> bool {
    let route = split_scoped_id(raw).map_or(raw, |(_, route)| route);
    crate::core::identity::canonical_node_id(route).is_ok()
        || crate::core::identity::readable_alias(route).is_some()
}

pub fn parse_cli(
    cmd: &str,
    args: &[String],
    plugins: &LoadedPlugins,
) -> Result<(Value, Value), String> {
    const INBOX_ACK_CONFLICT: &str =
        "INVALID_INPUT: --unread, --peek and --no-ack cannot be combined with --ack-all, --ack or --ack-encoded";
    let mut input = Map::new();
    let mut meta = Map::new();
    let mut positionals = Vec::new();
    let mut scope_alias_seen = false;
    let mut reply_is_encoded = None;
    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        let flag = raw.split('=').next().unwrap_or(raw);
        let scope_alias = matches!(cmd, "listen" | "inbox")
            && matches!(flag, "--only-me" | "--everyone" | "--self" | "--workspace");
        let new_switch = matches!(
            (cmd, flag),
            ("unlisten", "--yes") | ("approvals", "--trust") | ("devices", "--clear")
        );
        if raw.contains('=')
            && (scope_alias
                || new_switch
                || matches!(
                    flag,
                    "--team"
                        | "--all"
                        | "--unread"
                        | "--peek"
                        | "--no-ack"
                        | "--ack-all"
                        | "--json"
                ))
        {
            return Err(format!("{flag} does not accept a value"));
        }
        if let Some(plugin) = plugins.agent_plugins().into_iter().find(|p| {
            !management_cli(cmd)
                && cmd != "whoami"
                && !matches!(flag, "--device" | "--yes" if cmd == "unlisten")
                && p.cli_flag
                && !crate::core::primitives::reserved_cli_flag(flag.trim_start_matches('-'))
                && flag == format!("--{}", p.id)
        }) {
            if let Some(old) = meta.get("expected_harness") {
                if old != &plugin.id {
                    return Err("INVALID_INPUT: Conflicting harness flags".into());
                }
            }
            meta.insert("expected_harness".into(), json!(plugin.id));
            if raw.contains('=') {
                meta.insert(
                    "expected_session_id".into(),
                    json!(read_value(args, &mut i, flag)?),
                );
            } else if args.get(i + 1).is_some_and(|s| !s.starts_with('-'))
                && (matches!(cmd, "unlisten" | "inbox")
                    || crate::is_valid_transcript_uuid(&args[i + 1]))
            {
                i += 1;
                meta.insert("expected_session_id".into(), json!(args[i]));
            }
            i += 1;
            continue;
        }
        match flag {
            "--hub" => {
                input.insert("hub".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--device" if matches!(cmd, "pin" | "unpin" | "unlisten" | "auto-listen") => {
                input.insert("device".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--yes" if cmd == "unlisten" => {
                input.insert("yes".into(), json!(true));
            }
            "--clear" if cmd == "devices" => {
                input.insert("clear".into(), json!(true));
            }
            "--trust" if cmd == "approvals" => {
                input.insert("trust".into(), json!(true));
            }
            "--harness" if !management_cli(cmd) && cmd != "whoami" => {
                let harness = read_value(args, &mut i, flag)?;
                if meta
                    .get("expected_harness")
                    .is_some_and(|old| old != &harness)
                {
                    return Err("INVALID_INPUT: Conflicting harness flags".into());
                }
                meta.insert("expected_harness".into(), json!(harness));
            }
            "--session" if !management_cli(cmd) && cmd != "whoami" => {
                meta.insert(
                    "expected_session_id".into(),
                    json!(read_value(args, &mut i, flag)?),
                );
            }
            "--scope" | "--team" | "--only-me" | "--everyone" | "--self" | "--workspace"
                if scope_alias
                    || (matches!(flag, "--scope" | "--team")
                        && matches!(cmd, "listen" | "unlisten" | "inbox")) =>
            {
                let scope = match flag {
                    "--scope" => {
                        let value = read_value(args, &mut i, flag)?;
                        if !matches!(value.as_str(), "self" | "workspace") {
                            return Err("Invalid --scope: expected self or workspace".into());
                        }
                        value
                    }
                    "--only-me" | "--self" => "self".into(),
                    _ => "workspace".into(),
                };
                if input
                    .get("scope")
                    .and_then(Value::as_str)
                    .is_some_and(|old| old != scope)
                    && (flag != "--scope" || scope_alias_seen)
                {
                    return Err("Conflicting scope flags: choose self or workspace".into());
                }
                scope_alias_seen |= flag != "--scope";
                input.insert("scope".into(), json!(scope));
            }
            "--about" if cmd == "inbox" => {
                input.insert("about".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--about" if matches!(cmd, "listen" | "unlisten") => {
                return Err(
                    "INVALID_INPUT: Use cito inbox to change the Human inbox description".into(),
                )
            }
            "--title" | "-t" if cmd == "listen" => {
                input.insert("title".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--title" | "-t" | "--tag" if cmd == "unlisten" => {
                return Err("INVALID_INPUT: Unlisten does not accept title or tag flags; use cito inbox to change Human inbox policy".into());
            }
            "--all" if cmd == "unlisten" => {
                input.insert("all".into(), json!(true));
            }
            "--tag" if cmd == "listen" => {
                input.insert("tag".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--to" if cmd == "send" => {
                input.insert("to".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--message" | "-m" if cmd == "send" => {
                input.insert("message".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--reply-to" | "--in-reply-to" | "--reply-to-encoded" if cmd == "send" => {
                let encoded = flag == "--reply-to-encoded";
                if reply_is_encoded
                    .replace(encoded)
                    .is_some_and(|old| old != encoded)
                {
                    return Err("INVALID_INPUT: --reply-to-encoded cannot be combined with --reply-to or --in-reply-to".into());
                }
                let value = read_value(args, &mut i, flag)?;
                let reference = if encoded {
                    decode_inbox_reference(&value)?
                } else {
                    value
                };
                input.insert("in_reply_to".into(), json!(reference));
            }
            "--idempotency-key" if cmd == "send" => {
                input.insert(
                    "idempotency_key".into(),
                    json!(read_value(args, &mut i, flag)?),
                );
            }
            "--wake" if cmd == "send" => {
                return Err(
                    "--wake is not supported by send; delivery follows the target's channel policy"
                        .into(),
                );
            }
            "--user" | "-u" if cmd == "find" => {
                input.insert("user".into(), json!(read_value(args, &mut i, flag)?));
            }
            "--host" | "--repo" if cmd == "find" => {
                input.insert(flag[2..].into(), json!(read_value(args, &mut i, flag)?));
            }
            "--query" | "-q" if cmd == "find" => {
                positionals.push(read_value(args, &mut i, flag)?);
            }
            "--limit" if matches!(cmd, "find" | "inbox") => {
                let value = read_value(args, &mut i, flag)?;
                let number = value
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0 && *n <= if cmd == "find" { 50 } else { 1000 })
                    .ok_or("Invalid --limit")?;
                input.insert("limit".into(), json!(number));
            }
            "--ack-on-delivery" | "--keep-unread" if cmd == "inbox" => {
                if raw.contains('=') {
                    return Err(format!("{flag} does not accept a value"));
                }
                let ack = flag == "--ack-on-delivery";
                if input
                    .get("ack_on_delivery")
                    .and_then(Value::as_bool)
                    .is_some_and(|old| old != ack)
                {
                    return Err(
                        "INVALID_INPUT: --ack-on-delivery and --keep-unread cannot be combined"
                            .into(),
                    );
                }
                input.insert("ack_on_delivery".into(), json!(ack));
            }
            "--unread" | "--peek" | "--no-ack" | "--ack-all" if cmd == "inbox" => {
                let ack_all = flag == "--ack-all";
                if input
                    .insert("ack_all".into(), json!(ack_all))
                    .is_some_and(|old| old != ack_all)
                {
                    return Err(INBOX_ACK_CONFLICT.into());
                }
            }
            "--ack" | "--ack-encoded" if cmd == "inbox" => {
                let value = read_value(args, &mut i, flag)?;
                let value = if flag == "--ack-encoded" {
                    decode_inbox_reference(&value)?
                } else {
                    value
                };
                let list = input.entry("ack_ids").or_insert_with(|| json!([]));
                if let Some(list) = list.as_array_mut() {
                    list.push(json!(value));
                }
            }
            "--json" => {}
            _ if raw.starts_with('-') => return Err(unknown_flag(raw)),
            _ => positionals.push(raw.clone()),
        }
        i += 1;
    }
    if meta.contains_key("expected_session_id") {
        if cmd == "find" {
            return Err("INVALID_INPUT: cito find does not accept session selectors; use --harness to filter by app".into());
        }
        if !meta.contains_key("expected_harness") {
            return Err("--session requires --harness".into());
        }
    }
    if let Some(h) = meta.get("expected_harness").and_then(Value::as_str) {
        if cmd == "find" {
            if !crate::core::primitives::validate_harness_id(h) {
                return Err(format!("INVALID_INPUT: Invalid harness ID: {h}"));
            }
        } else if h != "human" && plugins.find_by_id(h).is_none() {
            return Err(format!("Unknown harness: {h}"));
        }
    }
    if matches!(cmd, "listen" | "unlisten")
        && meta.get("expected_harness") == Some(&json!("human"))
        && (input.contains_key("title")
            || input.contains_key("tag")
            || input.contains_key("scope")
            || !positionals.is_empty()
            || meta.contains_key("expected_session_id"))
    {
        return Err("INVALID_INPUT: Human device commands do not accept session selectors, policy flags or descriptions; use cito inbox".into());
    }
    if cmd == "unlisten" && input.contains_key("scope") {
        return Err("INVALID_INPUT: Use cito inbox for scope policy".into());
    }
    if cmd == "find" {
        if let Some(h) = meta.remove("expected_harness") {
            input.insert("harness".into(), h);
        }
        if !positionals.is_empty() {
            input.insert("query".into(), json!(positionals.join(" ")));
        }
    } else if cmd == "listen" {
        input.insert(
            "about".into(),
            json!(if positionals.is_empty() {
                "CLI session".into()
            } else {
                positionals.join(" ")
            }),
        );
    } else if cmd == "inbox"
        && positionals.len() == 1
        && matches!(positionals[0].as_str(), "pause" | "resume")
    {
        input.insert("paused".into(), json!(positionals[0] == "pause"));
    } else if cmd == "rename" {
        if positionals.is_empty() {
            return Err("rename requires a title".into());
        }
        if positionals.len() == 2
            && (exact_node_route(&positionals[1]) || input.contains_key("hub"))
        {
            if !meta.is_empty() {
                return Err(
                    "A rename target cannot be combined with session selector flags".into(),
                );
            }
            input.insert("target".into(), json!(positionals.pop().unwrap()));
        }
        input.insert("title".into(), json!(positionals.join(" ")));
    } else if cmd == "unlisten" || management_cli(cmd) {
        parse_management_positionals(cmd, &positionals, &mut input)?;
        if cmd == "unlisten" {
            if !meta.is_empty() && (input.contains_key("target") || input.contains_key("device")) {
                return Err(
                    "A target or device cannot be combined with session selector flags".into(),
                );
            }
            if input.contains_key("all")
                && input.contains_key("device")
                && !input.contains_key("yes")
            {
                return Err("Stopping all sessions on an explicit device requires --yes".into());
            }
            input.remove("yes");
        }
    } else if !positionals.is_empty() {
        return Err(format!("Unexpected argument: {}", positionals[0]));
    }
    if cmd == "inbox" {
        if input.get("ack_all") == Some(&Value::Bool(false)) && input.contains_key("ack_ids") {
            return Err(INBOX_ACK_CONFLICT.into());
        }
        if inbox_policy(&Value::Object(input.clone()))
            && (!meta.is_empty()
                || input.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "hub" | "scope" | "about" | "paused" | "ack_on_delivery"
                    )
                }))
        {
            return Err("Inbox policy commands accept only pause/resume, --hub, --about, scope flags, --ack-on-delivery or --keep-unread, and --json".into());
        }
    }
    if let Some(title) = input.get("title").and_then(Value::as_str) {
        crate::core::primitives::validate_title(title)?;
    }
    if input.get("all") == Some(&json!(true))
        && (input
            .keys()
            .any(|key| !matches!(key.as_str(), "all" | "hub" | "device"))
            || !meta.is_empty())
    {
        return Err("--all cannot be combined with session selectors".into());
    }
    if cmd == "status" && (input.keys().any(|key| key != "hub") || !meta.is_empty()) {
        return Err("status accepts only --hub <hub> and --json".into());
    }
    if cmd == "send" && (!input.contains_key("to") || !input.contains_key("message")) {
        return Err("send requires --to and --message".into());
    }
    if matches!(
        cmd,
        "status" | "whoami" | "devices" | "auto-listen" | "grant" | "approvals"
    ) {
        return Ok((Value::Object(input), Value::Object(meta)));
    }
    meta.insert(
        "_stdio".into(),
        json!({"endpoint_pid":crate::support::enclosing_endpoint_pid_for(
            plugins,
            std::env::var("CITO_ENDPOINT_PID").ok().and_then(|s|s.parse().ok()),
            // SAFETY: getppid only reads the process parent.
            unsafe { libc::getppid() as u32 }),
            "caller_env":plugins.capture_caller_env()}),
    );
    meta.insert("cli_cmd".into(), json!(cmd));
    meta.insert(
        "cwd".into(),
        json!(std::env::current_dir().map_err(|e| e.to_string())?),
    );
    Ok((Value::Object(input), Value::Object(meta)))
}

fn parse_management_positionals(
    cmd: &str,
    args: &[String],
    input: &mut Map<String, Value>,
) -> Result<(), String> {
    let words = args.iter().map(String::as_str).collect::<Vec<_>>();
    let clear = input.remove("clear").is_some();
    let mut put = |key: &str, value: &str| {
        input.insert(key.into(), json!(value));
    };
    match (cmd, words.as_slice()) {
        ("devices", []) if !clear => {}
        ("devices", ["rename", device, rest @ ..]) if !device.trim().is_empty() => {
            let name = match (clear, rest) {
                (true, []) => "",
                (false, [name]) => name,
                _ => return Err("Pass a name or --clear, not both".into()),
            };
            let name = json!(name);
            crate::core::config::validate_host_name(&name)?;
            put("subcommand", "rename");
            put("device", device);
            input.insert("host_name".into(), name);
        }
        ("pin" | "unpin" | "unlisten", []) => {}
        ("pin" | "unpin" | "unlisten", [target]) if !target.is_empty() => put("target", target),
        ("scope", [visibility, rest @ ..]) if rest.len() <= 1 => {
            let scope = match *visibility {
                "self" | "only-me" => "self",
                "workspace" | "everyone" => "workspace",
                _ => {
                    return Err("Expected visibility: self, workspace, only-me, or everyone".into())
                }
            };
            put("scope", scope);
            if let [target] = rest {
                if target.is_empty() {
                    return Err("Empty target".into());
                }
                put("target", target);
            }
        }
        ("auto-listen", [] | ["status"]) => put("subcommand", "status"),
        ("auto-listen", [mode @ ("on" | "off")]) => put("subcommand", mode),
        ("grant" | "approvals", [] | ["list"]) => put("subcommand", "list"),
        ("grant", [op @ ("allow" | "revoke" | "revoke-all")]) => put("subcommand", op),
        ("grant", ["revoke", id]) if !id.trim().is_empty() => {
            put("subcommand", "revoke");
            put("id", id);
        }
        ("approvals", [op @ ("approve" | "deny"), id]) if !id.trim().is_empty() => {
            put("subcommand", op);
            put("id", id);
        }
        _ => {
            return Err(format!(
                "Invalid arguments. {}",
                command_usage(cmd).unwrap()
            ))
        }
    }
    if input.contains_key("trust") && input["subcommand"] != "approve" {
        return Err("--trust requires approvals approve <id>".into());
    }
    Ok(())
}

pub(super) fn inbox_policy(input: &Value) -> bool {
    ["paused", "scope", "about", "ack_on_delivery"]
        .iter()
        .any(|key| input.get(*key).is_some())
}

#[cfg(test)]
mod tests {
    use super::super::status::format_status;
    use super::*;
    use crate::core::presentation::presentation_error;

    #[test]
    fn explicit_and_plugin_harness_selectors_conflict_in_both_orders() {
        let descriptor = crate::core::plugins::parse_manifest(
            std::path::Path::new("/tmp/editor"),
            false,
            &json!({"id":"editor","displayName":"Editor","cliFlag":true,"command":["./driver"]}),
        )
        .unwrap();
        let plugins = LoadedPlugins {
            plugins: vec![descriptor],
            rejected_ids: Default::default(),
        };
        for args in [
            vec!["--editor", "--harness", "human"],
            vec!["--harness", "human", "--editor"],
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(parse_cli("listen", &args, &plugins)
                .unwrap_err()
                .starts_with("INVALID_INPUT: Conflicting harness"));
        }
        let args = ["--editor", "--harness", "editor"].map(str::to_owned);
        assert!(parse_cli("listen", &args, &plugins).is_ok());
    }
    #[test]
    fn mixed_find_keeps_query_terms_in_order_and_status_skips_caller_discovery() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        let args = [
            "first",
            "--user",
            "alice",
            "--query=second",
            "--repo",
            "acme/service",
            "third",
        ]
        .map(String::from);
        assert_eq!(
            parse_cli("find", &args, &plugins).unwrap().0,
            json!({"query":"first second third","user":"alice","repo":"acme/service"})
        );
        assert_eq!(parse_cli("status", &[], &plugins).unwrap().1, json!({}));
    }

    #[test]
    fn find_filters_remote_harnesses_without_binding_a_session() {
        let editor = crate::core::plugins::parse_manifest(
            std::path::Path::new("/tmp/editor"),
            false,
            &json!({"id":"editor","displayName":"Editor","cliFlag":true,"command":["./driver"]}),
        )
        .unwrap();
        let plugins = LoadedPlugins {
            plugins: vec![editor],
            rejected_ids: Default::default(),
        };
        let args = ["--harness", "remote_app-2"].map(str::to_owned);
        let (input, meta) = parse_cli("find", &args, &plugins).unwrap();
        assert_eq!(input, json!({"harness":"remote_app-2"}));
        assert!(meta.get("expected_harness").is_none());
        assert!(meta.get("expected_session_id").is_none());
        for cmd in ["listen", "unlisten", "rename", "send", "inbox"] {
            assert_eq!(
                parse_cli(cmd, &args, &plugins).unwrap_err(),
                "Unknown harness: remote_app-2"
            );
        }
        for args in [
            vec!["--session", "s"],
            vec!["--harness=remote_app-2", "--session=s"],
            vec!["--editor=s"],
            vec!["--editor", "--session", "s"],
            vec!["--editor", "01234567-89ab-cdef-0123-456789abcdef"],
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(
                parse_cli("find", &args, &plugins)
                    .unwrap_err()
                    .starts_with("INVALID_INPUT: cito find does not accept session selectors"),
                "{args:?}"
            );
        }
        for bad in [
            "-invalid",
            "Editor",
            "app/name",
            "abcdefghijklmnopqrstuvwxyz1234567",
        ] {
            let error = parse_cli("find", &[format!("--harness={bad}")], &plugins).unwrap_err();
            assert!(
                error.starts_with("INVALID_INPUT: Invalid harness ID"),
                "{error}"
            );
        }
    }

    #[test]
    fn reserved_scope_aliases_cannot_select_plugins_implicitly() {
        for id in ["only-me", "everyone", "self", "workspace"] {
            let dir = std::path::Path::new("/tmp").join(id);
            let descriptor = crate::core::plugins::parse_manifest(
                &dir,
                false,
                &json!({"id":id,"displayName":"Editor","cliFlag":true,"command":["./driver"]}),
            )
            .unwrap();
            assert!(!descriptor.cli_flag, "{id}");
            let plugins = LoadedPlugins {
                plugins: vec![descriptor],
                rejected_ids: Default::default(),
            };
            let flag = format!("--{id}");
            assert_eq!(
                parse_cli("find", std::slice::from_ref(&flag), &plugins).unwrap_err(),
                format!("Unknown flag: {flag}")
            );
            let (input, _) = parse_cli("find", &["--harness".into(), id.into()], &plugins).unwrap();
            assert_eq!(input["harness"], id);
        }
    }

    #[test]
    fn human_device_policy_rejection_distinguishes_generated_description() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        for cmd in ["listen", "unlisten"] {
            for extra in [
                vec!["--title", "Title"],
                vec!["--tag", "review"],
                vec!["--scope", "workspace"],
                vec!["--team"],
                vec!["Description"],
                vec!["--about", "Description"],
                vec!["--session", "default"],
                vec!["--session", "session-a"],
            ] {
                let args = [vec!["--harness", "human"], extra]
                    .concat()
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                let error = parse_cli(cmd, &args, &plugins).unwrap_err();
                assert!(
                    error.starts_with("INVALID_INPUT:") && error.contains("cito inbox"),
                    "{error}"
                );
            }
        }
        assert!(parse_cli("listen", &["--harness".into(), "human".into()], &plugins).is_ok());
        let formatted = format_status(
            &json!({"listeners":[{"harness":"human","hub":"work"},{"harness":"agent","title":"Review","display_address":"alice/agent#abc"}],"harnesses":[{"id":"agent","display_name":"Editor"}],"available":[{"harness":"agent","session_id":"pending","cwd":"/repo","needs_reload":true}],"hubs":[{"name":"work","status":"connected","human_state_status":"current","human_paused":true}]}),
        );
        assert!(formatted.contains("Editor · Review"));
        assert!(formatted.contains("Reload the app integration"));
        assert!(formatted.contains("Paused · This device attached"));
        assert!(formatted.contains("work · Connected"));
        assert_eq!(
            presentation_error("work: FAILED: Detail: ACTIVE on local://"),
            "Detail: Active on Built-in on this host"
        );
        for error in [
            r#"{"error_code":"HOST_HUB_BIND_FAILED","message":"Address in use (os error 48)"}"#,
            "INVALID_INPUT: Cannot bind host hub listener: Address in use (os error 48)",
        ] {
            assert_eq!(
                presentation_error(error),
                "Cannot start sharing: Address in use"
            );
        }
        assert_eq!(
            presentation_error("CONTROL_REVISION_CONFLICT: stale"),
            "Inbox changed on another device. Review the current state and try again."
        );
    }

    #[test]
    fn inbox_policy_and_boolean_flags_are_unambiguous() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        let (input, _) = parse_cli("inbox", &["pause".into()], &plugins).unwrap();
        assert_eq!(input["paused"], true);
        for extra in ["--unread", "--harness=human"] {
            assert!(parse_cli("inbox", &["pause".into(), extra.into()], &plugins).is_err());
        }
        for (cmd, flag) in [
            ("inbox", "--team"),
            ("inbox", "--only-me"),
            ("inbox", "--everyone"),
            ("inbox", "--self"),
            ("inbox", "--workspace"),
            ("unlisten", "--all"),
            ("inbox", "--unread"),
            ("inbox", "--peek"),
            ("inbox", "--no-ack"),
            ("inbox", "--ack-all"),
            ("status", "--json"),
        ] {
            assert!(parse_cli(cmd, &[format!("{flag}=false")], &plugins).is_err());
        }
        for flags in [
            ["--only-me", "--scope=workspace"],
            ["--scope=self", "--everyone"],
        ] {
            assert!(parse_cli("inbox", &flags.map(str::to_owned), &plugins)
                .unwrap_err()
                .contains("Conflicting scope flags"));
        }
        let (input, _) = parse_cli(
            "send",
            &["--to=alice".into(), "--message=-value".into()],
            &plugins,
        )
        .unwrap();
        assert_eq!(input["message"], "-value");
    }

    #[test]
    fn inbox_read_only_and_ack_flags_conflict_in_both_orders() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        for read in ["--unread", "--peek", "--no-ack"] {
            for ack in ["--ack-all", "--ack=signal-a"] {
                for flags in [[read, ack], [ack, read]] {
                    assert!(parse_cli("inbox", &flags.map(str::to_owned), &plugins)
                        .unwrap_err()
                        .starts_with("INVALID_INPUT:"));
                }
            }
        }
        let signal = format!("sig_{}", "a".repeat(32));
        let scoped = format!("work:{signal}");
        let flags = [format!("--ack={scoped}"), "--hub=work".into()];
        assert_eq!(
            parse_cli("inbox", &flags, &plugins).unwrap().0["ack_ids"],
            json!([scoped])
        );
        let flags = ["--hub=work".into(), format!("--ack=other:{signal}")];
        // Only the inbox can tell if this is an exact stored key on the selected Hub.
        assert_eq!(
            parse_cli("inbox", &flags, &plugins).unwrap().0["ack_ids"],
            json!([format!("other:{signal}")])
        );
        for (flags, expected) in [
            (&["--peek", "--no-ack"][..], json!({"ack_all":false})),
            (
                &["--ack-all", "--ack=work:part:id"][..],
                json!({"ack_all":true,"ack_ids":["work:part:id"]}),
            ),
            (
                &["--ack=work:part:id", "--hub=work", "--ack=plain"][..],
                json!({"hub":"work","ack_ids":["work:part:id","plain"]}),
            ),
        ] {
            let args: Vec<_> = flags.iter().map(|arg| (*arg).to_owned()).collect();
            assert_eq!(parse_cli("inbox", &args, &plugins).unwrap().0, expected);
        }
    }

    #[test]
    fn inbox_delivery_flags_are_human_policy_updates() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        assert!(command_usage("inbox")
            .unwrap()
            .contains("[--ack-on-delivery | --keep-unread]"));
        let args = ["--unread", "--limit", "1"].map(str::to_owned);
        let (input, _) = parse_cli("inbox", &args, &plugins).unwrap();
        assert_eq!(input, json!({"ack_all":false,"limit":1}));
        assert!(!inbox_policy(&input));

        for (flag, ack, position, paused, scope) in [
            ("--ack-on-delivery", true, "pause", true, "self"),
            ("--keep-unread", false, "resume", false, "workspace"),
        ] {
            let (input, _) = parse_cli("inbox", &[flag.to_owned()], &plugins).unwrap();
            assert_eq!(input, json!({"ack_on_delivery":ack}));
            assert!(inbox_policy(&input));

            let args = [position, "--hub", "work", "--scope", scope, flag].map(str::to_owned);
            let (input, _) = parse_cli("inbox", &args, &plugins).unwrap();
            assert_eq!(
                input,
                json!({"ack_on_delivery":ack,"paused":paused,"hub":"work","scope":scope})
            );
        }
    }

    #[test]
    fn inbox_delivery_flags_reject_conflicts_values_and_read_options() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        for (flag, opposite) in [
            ("--ack-on-delivery", "--keep-unread"),
            ("--keep-unread", "--ack-on-delivery"),
        ] {
            assert_eq!(
                parse_cli("inbox", &[flag, opposite].map(str::to_owned), &plugins).unwrap_err(),
                "INVALID_INPUT: --ack-on-delivery and --keep-unread cannot be combined"
            );
            for value in ["false", "true"] {
                assert_eq!(
                    parse_cli("inbox", &[format!("{flag}={value}")], &plugins).unwrap_err(),
                    format!("{flag} does not accept a value")
                );
            }
            for extra in [
                &["--unread"][..],
                &["--ack", "signal-a"],
                &["--limit", "1"],
                &["--harness", "human"],
                &["--harness", "human", "--session", "default"],
            ] {
                let args: Vec<_> = std::iter::once(flag)
                    .chain(extra.iter().copied())
                    .map(str::to_owned)
                    .collect();
                assert!(
                    parse_cli("inbox", &args, &plugins)
                        .unwrap_err()
                        .starts_with("Inbox policy commands accept only"),
                    "{args:?}"
                );
            }
        }
    }

    #[test]
    fn scope_aliases_combine_with_hub_selection_only_for_agent_listen() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        for (flag, scope) in [
            ("--scope=self", "self"),
            ("--scope=workspace", "workspace"),
            ("--self", "self"),
            ("--only-me", "self"),
            ("--workspace", "workspace"),
            ("--everyone", "workspace"),
            ("--team", "workspace"),
        ] {
            for flags in [["--hub=work", flag], [flag, "--hub=work"]] {
                let (input, _) = parse_cli("listen", &flags.map(str::to_owned), &plugins).unwrap();
                assert_eq!(input["hub"], "work");
                assert_eq!(input["scope"], scope);
            }
            let flags = ["--hub=work", flag, "--harness=human"].map(str::to_owned);
            assert!(parse_cli("listen", &flags, &plugins)
                .unwrap_err()
                .contains("cito inbox"));
        }
        let flags = ["--hub=work", "--team"].map(str::to_owned);
        assert!(parse_cli("unlisten", &flags, &plugins)
            .unwrap_err()
            .contains("cito inbox"));
        let flags = ["resume", "--hub", "work", "--team"].map(str::to_owned);
        let (input, _) = parse_cli("inbox", &flags, &plugins).unwrap();
        assert_eq!(input["scope"], "workspace");
        assert_eq!(input["hub"], "work");
    }

    #[test]
    fn management_arguments_keep_legacy_selectors_and_make_visibility_positional() {
        let plugins = LoadedPlugins {
            plugins: Vec::new(),
            rejected_ids: Default::default(),
        };
        let parse = |cmd, args: &[&str]| {
            parse_cli(
                cmd,
                &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
                &plugins,
            )
            .map(|(input, _)| input)
        };
        for (arg, scope) in [
            ("self", "self"),
            ("only-me", "self"),
            ("workspace", "workspace"),
            ("everyone", "workspace"),
        ] {
            assert_eq!(
                parse(
                    "scope",
                    &[arg, "work:alice/agent#abcd", "--hub=work", "--json"]
                )
                .unwrap(),
                json!({"scope":scope,"hub":"work","target":"work:alice/agent#abcd"})
            );
        }
        for flag in [
            "--scope=workspace",
            "--only-me",
            "--everyone",
            "--team",
            "--self",
            "--workspace",
        ] {
            assert!(parse("scope", &["self", flag]).is_err(), "{flag}");
        }
        assert_eq!(
            parse("rename", &["Backend", "API"]).unwrap(),
            json!({"title":"Backend API"})
        );
        assert_eq!(
            parse("rename", &["Backend API", "work:alice/agent#abcd"]).unwrap(),
            json!({"title":"Backend API","target":"work:alice/agent#abcd"})
        );
        for (cmd, args) in [
            ("approvals", &["approve"][..]),
            ("approvals", &["deny", "ap_id", "--trust"]),
            ("approvals", &["list", "extra"]),
            ("grant", &["allow", "extra"]),
            ("auto-listen", &["invalid"]),
            ("devices", &["--device", "desk"]),
            ("unlisten", &["--all", "--device", "desk"]),
            ("unlisten", &["--all", "target", "--yes"]),
            ("unpin", &["--device="]),
        ] {
            assert!(parse(cmd, args).is_err(), "{cmd} {args:?}");
        }
        assert_eq!(
            parse("unlisten", &["--all", "--device", "desk", "--yes"]).unwrap(),
            json!({"all":true,"device":"desk"})
        );
        assert_eq!(
            parse("approvals", &["approve", "ap_id", "--trust"]).unwrap(),
            json!({"subcommand":"approve","id":"ap_id","trust":true})
        );
        assert_eq!(
            parse("grant", &["revoke", "grant-id"]).unwrap(),
            json!({"subcommand":"revoke","id":"grant-id"})
        );
    }

    #[test]
    fn unknown_flag_reports_only_the_name() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        for args in [
            vec!["--token=private=value"],
            vec!["--token", "private=value"],
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(
                parse_cli("find", &args, &plugins).unwrap_err(),
                "Unknown flag: --token"
            );
        }
    }

    #[test]
    fn flag_errors_precede_effects() {
        let p = LoadedPlugins {
            plugins: Vec::new(),
            rejected_ids: Default::default(),
        };
        for (cmd, args) in [
            ("send", vec!["--to", "--message", "x"]),
            ("find", vec!["--limit", "bad"]),
            ("inbox", vec!["--unknown"]),
            ("listen", vec!["--session", "s"]),
            ("listen", vec!["--title", " "]),
            ("listen", vec!["--team", "--scope", "self"]),
            ("listen", vec!["--scope", "self", "--team"]),
            ("listen", vec!["--only-me", "--everyone"]),
            ("listen", vec!["--everyone=false"]),
            ("status", vec!["--harness=human"]),
            ("rename", vec![]),
            ("rename", vec![" "]),
        ] {
            assert!(parse_cli(
                cmd,
                &args.into_iter().map(str::to_string).collect::<Vec<_>>(),
                &p
            )
            .is_err());
        }
        for (cmd, args, key, expected) in [
            (
                "listen",
                vec!["-t", "Backend API", "about"],
                "title",
                json!("Backend API"),
            ),
            (
                "rename",
                vec!["Backend API", "--json"],
                "title",
                json!("Backend API"),
            ),
            ("unlisten", vec!["--all"], "all", json!(true)),
            (
                "unlisten",
                vec!["--all", "--hub", "work"],
                "hub",
                json!("work"),
            ),
        ] {
            let (input, _) = parse_cli(
                cmd,
                &args.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                &p,
            )
            .unwrap();
            assert_eq!(input[key], expected);
        }
    }
}
