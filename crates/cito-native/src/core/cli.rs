use super::{
    http_boundary::{coded_error, ErrorCode},
    identity::string,
    management::{
        ControlCommand, DecisionStatus, DeviceAction, DeviceCommand, NodeAction, NodeCommand,
        Scope, SettlementStatus,
    },
};
use crate::plugins::{ensure_daemon, http_post_mcp, LoadedPlugins, NativeConfig};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Map, Value};
use std::{io::IsTerminal, time::Duration};

pub const USAGE: &str = "Usage: cito <command> [options]
       cito help [command]
       cito --version | -v

Commands:
  status     Check this host and its Hubs
  whoami     Check your current Hub identity and visibility
  login      Sign in to an OIDC Hub
  find       Find a route on the network
  listen     Pin this agent or attach this Human device
  send       Publish a signal to an exact route
  inbox      Preview with cito inbox --peek
  unlisten   Stop a session or detach this Human device
  rename     Rename a session on one Hub or across its Hubs
  devices    List or rename devices on your Hub accounts
  scope      Change a session's visibility
  pin        Switch a session attachment to manual listening
  unpin      Switch a session attachment to automatic listening
  auto-listen  Inspect or change a device's Auto-Listen policy
  grant      Inspect or change session management grants
  approvals  List or decide management approvals
  setup      Configure Cito, Hubs, and app integrations
  hub        Run a standalone Hub
  daemon     Run the local daemon
  mcp-stdio  Serve MCP over standard input and output

Use --help, -h, or help for usage. With no arguments and non-terminal
standard input, cito runs mcp-stdio.";

const SETUP_USAGE: &str = "Usage: cito setup [options]

  --status                         Inspect saved configuration and app integrations
  (no options)                    Set up or repair stable app integrations
  --print-mcp-url [--hub <name>]    Print the credential-free MCP URL for an enabled Hub
  --host-name <name>               Set this host's display name; pass an empty string to clear
  --url <url> [--hub <name>]        Add or update a Hub
    [--default] [--user <user>] [--auth none|token|oidc] [--token <token>]
    [--issuer <url>] [--client-id <id>] [--redirect-port <port>]
    Auth mode 'none' means No Auth.
  --trust trusted|untrusted        Set remote trust with --url or --hub <existing>
  --default-session-scope only-me|everyone|self|workspace
                                   Set visibility for new local sessions on an OIDC Hub
                                   (with --hub <name> or --url <url>)
  --auto-listen | --no-auto-listen  Opt in or out on a remote Hub (with --url or --hub)
                                   New remote Hubs default to off; opt in for personal Hubs.
  --enable-hub <name> | --disable-hub <name> | --remove-hub <name>
  --enable <id> | --disable <id>    Connect or disconnect an app integration
  --share-hub | --no-share-hub      Enable or disable sharing the local Hub
  --share-port <port>              Set the local Hub sharing port
  --share-trust trusted|untrusted  Set trust for local Hub sharing over HTTP
  --login-item | --no-login-item    Enable or disable launch at login
  --invite <invite>                Import a Hub invite
  --print-invite [--hub <name>] [--include-token]
                                   Export an invite; shared tokens are omitted by default
  --build-app [path] | --open-app  Build or open the app (macOS only)
  --disconnect-all                 Stop local agent listeners and remove their integrations
  --uninstall                      Also stop the daemon and remove Cito-managed runtime files
    [--purge-data]                  Explicitly delete local history, inbox data, and credentials

Disconnect and uninstall retain local data unless you pass --purge-data.
Use the package manager to uninstall a package-managed app.
Linux is CLI-only: run `cito daemon` directly, or use `cito setup --login-item`
for startup through the systemd user manager. The daemon itself does not require systemd.
Use --enable <id> again to repair one integration, or --force to replace a
conflicting registration. Mutating setup can migrate legacy configuration.
CITO_STATE_DIR and CITO_CONFIG_PATH select the profile; CITO_PLUGIN_PATH and
CITO_PLUGIN_DIR override plugin discovery. CITO_HOST_NAME overrides the saved name.
A saved change does not confirm a live reload; check the command's result.

Other options: --dry-run (preview, no writes or daemon startup), --force, --json";

pub fn command_usage(command: &str) -> Option<&'static str> {
    Some(match command {
        "status" => {
            "Usage: cito status [--hub <hub>] [--json]
Check agent sessions on this host and connection and Human inbox state.
Use --hub to inspect one Hub. This does not change any policy."
        }
        "whoami" => "Usage: cito whoami [--hub <hub>] [--json]\nCheck your current identity, administrator status and visibility on the default or selected Hub. No credentials are printed.",
        "listen" => {
            "Usage: cito listen [description] [--hub <hub>] [--harness <id> [--session <id>]]
                   [--title <title> | -t <title>] [--tag <tag>] [--json]
                   [--scope self|workspace | --only-me | --self | --everyone | --workspace | --team]
       cito listen --harness human [--hub <hub>] [--json]
Pins the agent session on the default or selected Hub; it does not send.
The Human form attaches this device only. Use cito inbox for policy."
        }
        "unlisten" => {
            "Usage: cito unlisten [<target> | --all] [--device <device>] [--hub <hub>] [--yes] [--json]
       cito unlisten [--harness <id> [--session <id>]] [--hub <hub>] [--json]
Stops one agent session on the selected Hub, or across its Hubs.
This leaves Auto-Listen unchanged. --all stops agents on this host
and turns off local Auto-Listen on the selected or all configured Hubs.
--all with an explicit device requires --yes and does not turn off its Auto-Listen.
--harness human detaches this device; cito inbox pause pauses delivery."
        }
        "rename" => "Usage: cito rename <title> [<target>] [--hub <hub>] [--json]
       cito rename <title> [--harness <id> [--session <id>]] [--json]
Quote the title when specifying a target. Use an exact route from cito find or status.
Without a target or --hub, rename updates the local session title and reports each Hub outcome.",
        "devices" => "Usage: cito devices [--hub <hub>] [--json]
       cito devices rename <device> <name> [--hub <hub>] [--json]
       cito devices rename <device> --clear [--hub <hub>] [--json]
Names are scoped to the selected Hub. Use --clear or an empty name to restore the reported name.",
        "scope" => "Usage: cito scope <self|workspace|only-me|everyone> [<target>] [--hub <hub>] [--json]\nSet Visibility to Only Me or Everyone. Pass the visibility as a positional argument.",
        "pin" => "Usage: cito pin [<target>] [--device <device>] [--hub <hub>] [--json]",
        "unpin" => "Usage: cito unpin [<target>] [--device <device>] [--hub <hub>] [--json]",
        "auto-listen" => "Usage: cito auto-listen [on|off|status] [--device <device>] [--hub <hub>] [--json]",
        "grant" => "Usage: cito grant [list|allow|revoke [<grant-id>]|revoke-all] [--hub <hub>] [--json]\nAllow permits cross-session management without prompting. Revoke without an ID restores approval prompts; revoke-all removes individual session grants.",
        "approvals" => "Usage: cito approvals [list|approve <id> [--trust]|deny <id>] [--hub <hub>] [--json]",

        "find" => {
            "Usage: cito find [query] [--hub <hub>] [--harness <id>] [--json]
                 [--user <user> | -u <user>] [--host <host>] [--repo <repo>]
                 [--query <query> | -q <query>] [--limit <1-50>]
Search visible network listeners without enrolling a session.
Pass the Hub-qualified route to cito send --to."
        }
        "send" => {
            "Usage: cito send --to <address> (--message <text> | -m <text>) [--hub <hub>]
                 [--harness <id> [--session <id>]] [--json]
                 [--reply-to <signal-id> | --in-reply-to <signal-id> | --reply-to-encoded <b64>]
                 [--idempotency-key <key>]
Use the exact route from cito find. Acceptance is not delivery.
For replies, reuse the sender route and original signal reference."
        }
        "inbox" => {
            "Usage: cito inbox [--hub <hub>] [--harness <id> [--session <id>]] [--json]
                  [--unread | --peek | --no-ack | --ack-all]
                  [--ack <signal-id> | --ack-encoded <b64>]... [--limit <1-1000>]
       cito inbox [pause|resume] [--hub <hub>] [--about <description>] [--json]
                  [--scope self|workspace | --only-me | --self | --everyone | --workspace | --team]
                  [--ack-on-delivery | --keep-unread]
Preview safely: cito inbox --peek
Default reads acknowledge only the returned page.
Do not combine --unread, --peek, or --no-ack with --ack-all, --ack, or --ack-encoded.
--ack and --ack-encoded can select IDs outside that page.
Add --ack-all to also acknowledge the returned page.
Pass raw selectors unchanged (use --ack=<id> for a leading dash)
or copy the --ack-encoded argument shown in the preview.
Pause/resume changes Human delivery, not this device's attachment.
Scope, description and delivery-read policy can be edited separately.
--ack-on-delivery marks read on external delivery; --keep-unread does not."
        }
        "login" => {
            "Usage: cito login [--hub <name>] [--switch-account] [--headless]
Sign in to an enabled OIDC Hub (the default Hub unless --hub is given).
--switch-account requests the identity provider's account picker.
--headless prints a sign-in link and instructions instead of opening a browser.
On Linux this is automatic when no display or browser override is set."
        }
        "setup" => SETUP_USAGE,
        "hub" => super::hub::USAGE,
        "daemon" => "Usage: cito daemon\nRun the local Cito daemon in the foreground.",
        "mcp-stdio" => "Usage: cito mcp-stdio\nServe MCP over standard input and output.",
        _ => return None,
    })
}

fn read_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    super::cli_value::read(args, i, flag, false).map(str::to_owned)
}
fn management_cli(cmd: &str) -> bool {
    matches!(
        cmd,
        "devices" | "scope" | "pin" | "unpin" | "auto-listen" | "grant" | "approvals"
    )
}

fn exact_node_route(raw: &str) -> bool {
    let route = raw.split_once(':').map_or(raw, |(_, route)| route);
    super::identity::canonical_node_id(route).is_ok()
        || super::identity::readable_alias(route).is_some()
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
            _ if raw.starts_with('-') => return Err(format!("Unknown flag: {raw}")),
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

pub fn exit_cli_error(command: &str, error: &str) -> ! {
    eprintln!("{command}: {}", presentation_error(error));
    std::process::exit(1)
}

pub(super) fn presentation_error(raw: &str) -> String {
    format_presentation_error(raw, false)
}

pub(super) fn companion_error(raw: &str) -> String {
    format_presentation_error(raw, true)
}

fn envelope_error_code(value: &Value) -> Option<&str> {
    value["error_code"]
        .as_str()
        .or_else(|| value["error"]["code"].as_str())
}

// Revision conflicts carry an internal snapshot rather than user-facing detail.
fn error_detail_override(raw: &str) -> Option<&'static str> {
    (ErrorCode::from_wire(raw) == Some(ErrorCode::ControlRevisionConflict))
        .then_some(REVISION_CONFLICT_COPY)
}
const REVISION_CONFLICT_COPY: &str =
    "Inbox changed on another device. Review the current state and try again.";

fn bare_error_copy(raw: &str) -> Option<&'static str> {
    use ErrorCode::*;
    let code = if raw == "AUTH_REQUIRED" {
        Unauthorized
    } else {
        ErrorCode::from_wire(raw)?
    };
    Some(match code {
        ControlRevisionConflict => REVISION_CONFLICT_COPY,
        ListenerNotFound | ListenerExpired | ForbiddenTargetScope | AmbiguousCaller => {
            super::mcp_protocol::send_error_message(code.wire(), "")
        }
        AuthUnavailable => "The sign-in service is unavailable. Try again later.",
        Unauthorized | AuthorizationViolation => {
            "Check Hub access and recovery instructions in cito status."
        }
        Forbidden | PermissionsViolation => "You don’t have permission for this request.",
        BindingRequired => "Connect a session before trying again.",
        ChannelAuthorityMismatch => {
            "The channel authority changed. Review the current channel and try again."
        }
        AmbiguousReply => "Choose a message to reply to.",
        Conflict | KvRevisionConflict | StaleGeneration | StaleDiscovery => {
            "The state changed. Refresh and try again."
        }
        DestinationInUse => "This destination is already in use.",
        DeviceUpgradeRequired => "Upgrade Hub or update the device to use remote management.",
        HubDisabled => "This Hub is disabled.",
        HubUnavailable | Unavailable => "The service is unavailable. Try again later.",
        IdempotencyConflict => {
            "The request identifier has already been used for a different request."
        }
        InvalidInput => "Check the request and try again.",
        MessageNotFound => "Message not found.",
        NotFound | StreamNotFound => "The requested item was not found.",
        OidcLoginTimeout => "Sign-in timed out. Start a new sign-in.",
        PluginExecFailed => "The plugin could not complete the request.",
        ResourceLimit => "The request exceeds a service limit.",
        SelfSendForbidden => "Choose a recipient other than the sending session.",
        StateError | InternalError => "The request failed. Try again.",
    })
}

fn send_error_copy<'a>(code: &str, detail: &'a str) -> Option<&'a str> {
    let detail = detail.trim();
    // Keep both an already-presented authorized pause and a discovery miss.
    if code == "LISTENER_NOT_FOUND"
        && (detail == "Target listener does not exist"
            || detail == super::mcp_protocol::send_error_message(code, "Human inbox is paused"))
    {
        return Some(detail);
    }
    let copy = super::mcp_protocol::send_error_message(code, detail);
    (copy != detail).then_some(copy)
}

fn format_presentation_error(raw: &str, companion: bool) -> String {
    let protocol_code = |code: &str| {
        code.len() >= 3
            && (companion || !matches!(code, "HTTP" | "OIDC" | "TLS" | "DNS"))
            && ((code.starts_with(|c: char| c.is_ascii_uppercase())
                && code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
                || code.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut unwrapped = raw.trim().to_owned();
    loop {
        // `/control`, setup and older daemons still send text diagnostics.
        // Decode their legacy prefix at the boundary, never as presentation logic.
        if let Some(copy) =
            bare_error_copy(&unwrapped).or_else(|| error_detail_override(coded_error(&unwrapped).0))
        {
            return copy.into();
        }
        if unwrapped.starts_with(['{', '[']) {
            let Ok(value) = serde_json::from_str::<Value>(&unwrapped) else {
                return "The request failed. Try again.".into();
            };
            let code = envelope_error_code(&value);
            if let Some(copy) = code.and_then(error_detail_override) {
                return copy.into();
            }
            let detail = value["message"]
                .as_str()
                .or_else(|| value["error"]["message"].as_str())
                .or_else(|| value["error"].as_str());
            if let Some(copy) = code.and_then(|code| send_error_copy(code, detail.unwrap_or(""))) {
                return copy.to_owned();
            }
            match detail {
                Some(detail) if !detail.is_empty() && detail != unwrapped => {
                    unwrapped = detail.to_owned();
                    continue;
                }
                _ => {
                    return code
                        .and_then(bare_error_copy)
                        .unwrap_or("The request failed. Try again.")
                        .into()
                }
            }
        }
        let lower = unwrapped.to_ascii_lowercase();
        if [
            "sqlite_",
            "sqlite3 ",
            "sqlite3:",
            "unable to open database",
            "database is locked",
            "database disk image is malformed",
            "no such table:",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
            || lower.contains("(sqlite ")
            || lower.contains(": no such table:")
        {
            return "App database is unavailable. Check the app and its data location.".into();
        }
        let Some((code, rest)) = unwrapped.split_once(':') else {
            break;
        };
        if let Some(copy) = send_error_copy(code, rest) {
            return copy.to_owned();
        }
        let label = code.starts_with(|c: char| c.is_ascii_lowercase())
            && code
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        let wrapper = ["discovery rejected", "badge rejected", "error"]
            .contains(&code.to_ascii_lowercase().as_str());
        if !(rest.is_empty() || rest.starts_with(char::is_whitespace))
            || !(protocol_code(code) || label || wrapper)
        {
            break;
        }
        unwrapped = rest.trim_start().to_owned();
    }
    // Strip protocol tokens anywhere, preserving word boundaries and URL/time colons.
    let mut stripped = String::new();
    let mut chars = unwrapped.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' {
            let mut word = String::from(c);
            while chars
                .peek()
                .is_some_and(|c| c.is_alphanumeric() || *c == '_')
            {
                word.push(chars.next().unwrap());
            }
            let mut after = chars.clone();
            let http_status = !companion
                && word.len() == 3
                && word.bytes().all(|b| b.is_ascii_digit())
                && stripped.ends_with(char::is_whitespace)
                && stripped
                    .trim_end()
                    .strip_suffix("HTTP")
                    .is_some_and(|prefix| {
                        prefix
                            .chars()
                            .next_back()
                            .is_none_or(|c| !c.is_alphanumeric() && c != '_')
                    });
            if protocol_code(&word)
                && !http_status
                && after.next() == Some(':')
                && after.peek().is_none_or(|c| c.is_whitespace())
            {
                chars.next();
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
            } else {
                stripped.push_str(&word);
            }
        } else {
            stripped.push(c);
        }
    }
    let mut message = stripped.as_str();
    if let Some((prefix, suffix)) = message.rsplit_once("(os error ") {
        if suffix
            .strip_suffix(')')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        {
            message = prefix.trim_end();
        }
    }
    if !companion && message.starts_with("The local hub must use local://") {
        return message.into();
    }
    if message.starts_with("Hub URL must use") {
        return "Enter a Hub URL using HTTP or HTTPS, without credentials, query, or fragment."
            .into();
    }
    if message.starts_with("CITO_NATS_URL") {
        return "Enter a valid Hub URL (http://ip:4291 or https://host).".into();
    }
    if let Some(reason) = message.strip_prefix("Cannot bind host hub listener: ") {
        return format!("Cannot start sharing: {reason}");
    }
    let mut message = message.to_owned();
    for (token, copy) in [
        ("DISCONNECTED_RETAINED", "Temporarily offline"),
        ("UNLISTENED", "Not listening"),
        ("EXPIRED", "Offline"),
        ("ACTIVE", "Active"),
        (
            "local://",
            if companion {
                "Built-in on this Mac"
            } else {
                "Built-in on this host"
            },
        ),
        ("CITO_OIDC_ISSUER", "OIDC issuer URL"),
        ("CITO_OIDC_CLIENT_ID", "OIDC client ID"),
        ("CITO_OIDC_REQUIRED_ROLE", "required OIDC role"),
        ("CITO_HUB_TOKEN", "shared access token"),
        ("CITO_AUTH_MODE", "access mode"),
        (" (http://127.0.0.1 is allowed for tests)", ""),
    ] {
        if token.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
            let mut replaced = String::new();
            let mut cursor = 0;
            for (start, _) in message.match_indices(token) {
                let end = start + token.len();
                let word = |c: char| c.is_alphanumeric() || c == '_';
                if message[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !word(c))
                    && message[end..].chars().next().is_none_or(|c| !word(c))
                {
                    replaced.push_str(&message[cursor..start]);
                    replaced.push_str(copy);
                    cursor = end;
                }
            }
            replaced.push_str(&message[cursor..]);
            message = replaced;
        } else {
            message = message.replace(token, copy);
        }
    }
    if companion {
        for (start, _) in message
            .to_ascii_lowercase()
            .match_indices("channel inventory")
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let end = start + "channel inventory".len();
            let word = |c: char| c.is_alphanumeric() || c == '_';
            if !message[..start].chars().next_back().is_some_and(word)
                && !message[end..].chars().next().is_some_and(word)
            {
                message.replace_range(start..end, "Channel list");
            }
        }
    }
    message
}
fn available_on(candidate: &Value, hub: &Value) -> bool {
    !candidate["listening_hubs"]
        .as_array()
        .is_some_and(|hubs| hubs.contains(hub))
}

pub(super) fn project_status(
    mut payload: Value,
    hub: Option<&Value>,
    configured_host_name: Option<&str>,
) -> Result<Value, String> {
    let host_trust = payload["settings"]["host_hub"]["trust"]
        .as_str()
        .map(str::to_owned);
    // An enabled profile rejected at admission, like a disabled profile, has
    // a Settings row but no routable slot. Include it for status reporting only.
    let configured = payload.pointer_mut("/settings/hubs").map(Value::take);
    if let (Some(Value::Array(configured)), Some(rows)) = (
        configured,
        payload.get_mut("hubs").and_then(Value::as_array_mut),
    ) {
        for mut row in configured {
            if rows.iter().any(|live| live["name"] == row["name"]) {
                continue;
            }
            if hub_disabled(&row) {
                row["status"] = json!("disabled");
                row["error"] = Value::Null;
            } else if row["status"] != "disconnected" {
                continue;
            }
            rows.push(row);
        }
    }
    payload
        .as_object_mut()
        .ok_or("Invalid status receipt")?
        .retain(|key, _| {
            matches!(
                key.as_str(),
                "op" | "status"
                    | "hub"
                    | "hubs"
                    | "listeners"
                    | "available"
                    | "discovery"
                    | "fleet"
                    | "directory_online_count"
                    | "harnesses"
            )
        });
    if let Some(hub) = hub {
        scope_status(&mut payload, hub)?;
    }
    if let Some(trust) = host_trust {
        payload["host_hub"] = json!({"trust":trust});
    }
    payload["host_name"] = super::identity::host_name_status(configured_host_name, None);
    Ok(payload)
}

fn scope_status(payload: &mut Value, hub: &Value) -> Result<(), String> {
    let hubs = payload["hubs"]
        .as_array_mut()
        .ok_or("Invalid status receipt")?;
    hubs.retain(|row| &row["name"] == hub && !hub_disabled(row));
    if hubs.is_empty() {
        return Err(format!(
            "Unknown or disabled Hub: {}",
            hub.as_str().unwrap_or("")
        ));
    }
    payload
        .as_object_mut()
        .map(|m| m.remove("directory_online_count"));
    payload["hub"] = hub.clone();
    if let Some(listeners) = payload["listeners"].as_array_mut() {
        listeners.retain(|row| &row["hub"] == hub);
        payload["status"] = json!(if listeners.is_empty() {
            "idle"
        } else {
            "active"
        });
    }
    if let Some(available) = payload["available"].as_array_mut() {
        available.retain(|row| available_on(row, hub));
    }
    if let Some(remote) = payload["fleet"].as_array_mut() {
        remote.retain(|row| &row["hub"] == hub);
    }
    if let Some(discovery) = payload["discovery"].as_array_mut() {
        // Provider health is local to this daemon, not specific to a Hub.
        discovery.retain(|row| row["hub"].is_null() || &row["hub"] == hub);
    }
    Ok(())
}

pub(super) fn hub_disabled(hub: &Value) -> bool {
    hub["enabled"] == false || hub["status"] == "disabled"
}

pub(super) fn hub_auth_copy(capabilities: &Value) -> (&'static str, &'static str) {
    match capabilities["auth_reason"].as_str() {
        Some("oidc_sign_in") => ("Sign-in required", "Sign in to this Hub in Cito."),
        Some("oidc_role_denied") => (
            "Account lacks the required Hub role",
            "Choose Switch Account in Cito.",
        ),
        Some("token_missing" | "token_rejected") => (
            "Access token required",
            "Check or replace the shared access token in Settings → Hubs & Network.",
        ),
        Some("anonymous_rejected") => (
            "Authentication required",
            "This Hub requires authentication — check Access in Settings → Hubs & Network.",
        ),
        _ => (
            "Authentication required",
            "Check Access in Settings → Hubs & Network.",
        ),
    }
}

pub(super) fn hub_blocked_copy(hub: &Value) -> Option<(&'static str, Option<&'static str>)> {
    if hub_disabled(hub) {
        return Some(("Disabled", None));
    }
    match hub["status"].as_str() {
        Some("auth_required") => {
            let (title, hint) = hub_auth_copy(&hub["capabilities"]);
            Some((title, Some(hint)))
        }
        Some("disconnected") => Some(("Hub unavailable", None)),
        _ => None,
    }
}

fn cli_hub_hint<'a>(hub: &Value, hint: Option<&'a str>) -> Option<std::borrow::Cow<'a, str>> {
    let companion_hint = hint?;
    let name = hub["name"]
        .as_str()
        .filter(|name| super::primitives::validate_hub_name(name));
    let reason = hub["capabilities"]["auth_reason"]
        .as_str()
        .or_else(|| hub["auth_reason"].as_str());
    if let (Some(name), Some("oidc_sign_in")) = (name, reason) {
        #[cfg(target_os = "macos")]
        return Some(
            format!("Run cito login --hub {name}. macOS companion: {companion_hint}").into(),
        );
        #[cfg(not(target_os = "macos"))]
        return Some(
            format!("Run cito login --hub {name}. Add --headless if no browser is available.")
                .into(),
        );
    }
    #[cfg(target_os = "macos")]
    return Some(match (name, reason) {
        (Some(name), Some("oidc_role_denied")) => format!(
            "{} macOS companion: {companion_hint}",
            switch_account_hint(name)
        )
        .into(),
        _ => companion_hint.into(),
    });
    #[cfg(not(target_os = "macos"))]
    {
        let _ = companion_hint;
        Some(match (name, reason) {
            (Some(name), Some("oidc_role_denied")) => switch_account_hint(name).into(),
            (_, Some("token_missing" | "token_rejected")) => {
                "Check or replace the shared access token. Run cito setup --status to review your setup.".into()
            }
            _ => "Check the Hub authentication configuration. Run cito setup --status to review your setup.".into(),
        })
    }
}

fn switch_account_hint(name: &str) -> String {
    format!("Run cito login --hub {name} --switch-account.")
}

pub(super) fn format_host_name_status(host: &Value) -> String {
    let name = |field: &str| match host[field].as_str() {
        Some(value) => value
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>(),
        None => "(not set)".into(),
    };
    format!(
        "Host name: {}\n  Configured override: {}\n  OS default: {}\n  CITO_HOST_NAME override: {}\n",
        name("effective"), name("configured"), name("os_default"), name("environment")
    )
}

pub fn format_status(payload: &Value) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    let mut attention = false;
    for hub in snapshot_rows(payload, "hubs").filter(|hub| !hub_disabled(hub)) {
        let Some(name) = hub["name"]
            .as_str()
            .filter(|name| super::primitives::validate_hub_name(name))
        else {
            continue;
        };
        let (status, hint) = if hub["status"] == "auth_required" {
            let (status, hint) = hub_auth_copy(&hub["capabilities"]);
            (status, cli_hub_hint(hub, Some(hint)).unwrap_or_default())
        } else if hub["status"] == "connected"
            && hub["auth_mode"] == "oidc"
            && hub["human_scope"] == "self"
        {
            (
                "Human Inbox: Only Me",
                format!("Run cito inbox --hub {name} --everyone to let teammates start new chats.")
                    .into(),
            )
        } else {
            continue;
        };
        if !attention {
            text.push_str("ATTENTION\n");
            attention = true;
        }
        let _ = writeln!(text, "  {name}: {status} · {hint}");
    }
    if attention {
        text.push('\n');
    }
    let label = |row: &Value| {
        payload["harnesses"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["id"] == row["harness"])
            .and_then(|p| p["display_name"].as_str())
            .unwrap_or_else(|| row["harness"].as_str().unwrap_or("Agent"))
            .to_owned()
    };
    let hub_label = payload["hub"]
        .as_str()
        .map_or_else(|| " (This host)".into(), |hub| format!(" ({hub})"));
    let _ = writeln!(text, "LISTENING AGENT SESSIONS{hub_label}");
    let mut listeners = payload["listeners"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["harness"] != "human" && (payload["hub"].is_null() || r["hub"] == payload["hub"])
        })
        .peekable();
    if listeners.peek().is_none() {
        let _ = writeln!(text, "  (none)");
    }
    for row in listeners {
        let _ = writeln!(
            text,
            "  {} · {} · {}",
            label(row),
            super::state::header_label(row["title"].as_str().unwrap_or("Session")),
            row["display_address"].as_str().unwrap_or("")
        );
    }
    let _ = writeln!(text, "AVAILABLE SESSIONS{hub_label}");
    let mut available = payload["available"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|candidate| available_on(candidate, &payload["hub"]))
        .take(8)
        .peekable();
    if available.peek().is_none() {
        let _ = writeln!(text, "  (none)");
    }
    let home = super::plugins::system_home_dir();
    let home_basename = std::path::Path::new(&home)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let user = payload["hubs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|hub| hub["name"] == payload["hub"])
        .and_then(|hub| hub["user"].as_str())
        .unwrap_or("");
    for row in available {
        let app = label(row);
        let title = row["title"].as_str().unwrap_or("").trim();
        let harness = row["harness"].as_str().unwrap_or("");
        let compact_id;
        let title = if title.is_empty()
            || crate::core::registration::available_session_uses_title_fallback(
                row,
                user,
                home_basename,
            )
            || (row["custom_title"] != true
                && (title.eq_ignore_ascii_case(&app) || title.eq_ignore_ascii_case(harness)))
        {
            compact_id = row["session_id"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(8)
                .collect::<String>();
            compact_id.as_str()
        } else {
            title
        };
        let cwd = row["cwd"].as_str().unwrap_or("");
        let compact_cwd = std::path::Path::new(cwd)
            .strip_prefix(&home)
            .ok()
            .map(|path| {
                if path.as_os_str().is_empty() {
                    "~".into()
                } else {
                    format!("~/{}", path.display())
                }
            });
        let _ = writeln!(
            text,
            "  {} · {} · {}{}",
            app,
            super::state::header_label(title),
            super::identity::sanitize_single_line_text(compact_cwd.as_deref().unwrap_or(cwd)),
            if row["needs_reload"] == true {
                " · Reload the app integration to listen"
            } else {
                ""
            }
        );
    }
    let _ = writeln!(text, "HUMAN INBOXES");
    for hub in payload["hubs"].as_array().into_iter().flatten() {
        let device = payload["listeners"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["harness"] == "human" && r["hub"] == hub["name"]);
        let blocked = hub_blocked_copy(hub);
        let status = if let Some((status, _)) = blocked {
            status
        } else if hub["human_state_status"] == "unknown" {
            "Unknown"
        } else if hub["human_paused"] == true {
            "Paused"
        } else {
            match hub["human_availability"].as_str() {
                Some("ACTIVE") => "Active",
                Some("DISCONNECTED_RETAINED") => "Reconnecting",
                _ => "Unavailable",
            }
        };
        let _ = write!(
            text,
            "  {} · {status}",
            hub["name"].as_str().unwrap_or("Hub")
        );
        // The device attachment is separate from the Hub's inbox readiness.
        if !hub_disabled(hub) {
            let _ = write!(
                text,
                " · This device {}",
                if device { "attached" } else { "detached" }
            );
            if hub["human_state_status"] == "stale" {
                text.push_str(" · Cached state");
            }
            if let Some(hint) = cli_hub_hint(hub, blocked.and_then(|(_, hint)| hint)) {
                let _ = write!(text, " · {hint}");
            }
        }
        text.push('\n');
    }
    let _ = writeln!(text, "HUBS");
    for hub in payload["hubs"].as_array().into_iter().flatten() {
        let blocked = hub_blocked_copy(hub);
        let status =
            blocked
                .map(|(status, _)| status)
                .unwrap_or_else(|| match hub["status"].as_str() {
                    Some("connected") => "Connected",
                    Some("connecting") => "Connecting",
                    _ => "Unavailable",
                });
        let _ = write!(
            text,
            "  {} · {status}",
            hub["name"].as_str().unwrap_or("Hub")
        );
        let hint = cli_hub_hint(hub, blocked.and_then(|(_, hint)| hint));
        if hint.is_none() && !hub_disabled(hub) {
            if let Some(raw) = hub["error"].as_str() {
                let error = presentation_error(raw);
                if !error.trim().is_empty() {
                    let _ = write!(text, " · {error}");
                }
            }
        }
        let _ = write!(text, "{}", trust_label(&hub["trust"]));
        if let Some(on) = hub["auto_listen"].as_bool().filter(|_| !hub_disabled(hub)) {
            let _ = write!(text, " · Auto-Listen: {}", if on { "on" } else { "off" });
        }
        if hub["status"] == "connected"
            && !hub_disabled(hub)
            && hub["capabilities"]["auth_valid"] != false
        {
            if let Some(admin) = hub["can_configure_hub"].as_bool() {
                let _ = write!(
                    text,
                    " · Hub administrator: {}",
                    if admin { "yes" } else { "no" }
                );
            }
        }
        if let Some(hint) = hint {
            let _ = write!(text, " · {hint}");
        }
        text.push('\n');
        if hub["status"] == "disconnected" && !hub_disabled(hub) {
            #[cfg(target_os = "macos")]
            text.push_str("  Check this Hub in Settings → Hubs & Network.\n");
            #[cfg(not(target_os = "macos"))]
            text.push_str("  Check the Hub URL and network connection. Run cito setup --status to review your setup.\n");
        }
    }
    let sharing = trust_label(&payload["host_hub"]["trust"]);
    if !sharing.is_empty() {
        let _ = writeln!(text, "  Local Hub HTTP ingress{sharing}");
    }
    if let Some(host) = payload.get("host_name") {
        text.push('\n');
        text.push_str(&format_host_name_status(host));
    }
    text
}
const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub fn control_request(config: &NativeConfig, action: &Value) -> Result<Value, String> {
    control_request_for(config, action, CONTROL_REQUEST_TIMEOUT)
}

pub(super) fn control_request_with_commit_receipt(
    config: &NativeConfig,
    action: &Value,
) -> Result<Value, String> {
    match request_control(config, action, CONTROL_REQUEST_TIMEOUT)? {
        Ok(value) => Ok(value),
        Err(rejection)
            if rejection.receipt["ok"] == false && rejection.receipt["committed"] == true =>
        {
            Ok(rejection.receipt)
        }
        Err(rejection) => Err(rejection.error),
    }
}

struct ControlRejection {
    receipt: Value,
    error: String,
}

fn control_request_for(
    config: &NativeConfig,
    action: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    request_control(config, action, timeout)?.map_err(|rejection| rejection.error)
}

fn request_control(
    config: &NativeConfig,
    action: &Value,
    timeout: Duration,
) -> Result<Result<Value, ControlRejection>, String> {
    let response = crate::plugins::http_post_json(
        config.daemon_port,
        "/control",
        &action.to_string(),
        timeout,
    )?;
    let value: Value = serde_json::from_str(&response.body).map_err(|e| e.to_string())?;
    if response.status != 200 || value["ok"] == false {
        let error = value["error"].as_str().unwrap_or(&response.body).to_owned();
        return Ok(Err(ControlRejection {
            receipt: value,
            error,
        }));
    }
    Ok(Ok(value))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct LoginOptions {
    hub: Option<String>,
    switch_account: bool,
    headless: bool,
}

fn parse_login(args: &[String]) -> Result<LoginOptions, String> {
    let mut options = LoginOptions::default();
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "--hub" if options.hub.is_none() => {
                let hub = read_value(args, &mut i, "--hub")?;
                if !super::primitives::validate_hub_name(&hub) {
                    return Err("Invalid Hub name".into());
                }
                options.hub = Some(hub);
            }
            "--switch-account" if !options.switch_account => options.switch_account = true,
            "--headless" if !options.headless => options.headless = true,
            _ => return Err("Invalid login option. Run cito login --help.".into()),
        }
        i += 1;
    }
    Ok(options)
}

fn headless_login(explicit: bool, linux: bool, is_set: impl Fn(&str) -> bool) -> bool {
    explicit
        || linux
            && !["DISPLAY", "WAYLAND_DISPLAY", "CITO_BROWSER_BIN"]
                .into_iter()
                .any(is_set)
}

// Allow the daemon's authenticated Hub probe after the callback and exchange.
const LOGIN_REQUEST_TIMEOUT: Duration =
    super::login::HEADLESS_LOGIN_TIMEOUT.saturating_add(Duration::from_secs(15));

pub fn run_login(args: &[String]) -> Result<(), String> {
    let options = parse_login(args)?;
    let headless = headless_login(options.headless, cfg!(target_os = "linux"), |key| {
        std::env::var_os(key).is_some()
    });
    let config = crate::plugins::load_native_config_only()?;
    let hub = options.hub.as_deref().unwrap_or(&config.default_hub);
    ensure_daemon(&config)?;
    let session = crate::plugins::try_random_hex(16)?;
    // The daemon owns the exchange in both modes. Request a session that never
    // launches a browser there; only this process knows the caller's display and opener.
    let action = json!({"op":"hub_action","hub":hub,
        "action":if options.switch_account { "switch_account" } else { "login" },
        "login_mode":"headless","session":session});
    // An older daemon can interpret these actions as enable-and-open-browser.
    // Confirm the login protocol before sending hub_action.
    let status = login_session_request(&config, hub, &session, "status", None).map_err(|_| {
        "Daemon does not support CLI sign-in. Restart it with the current cito binary."
    })?;
    if status["active"] != false {
        return Err("Daemon did not acknowledge the CLI sign-in protocol".into());
    }
    let receipt = run_login_session(&config, &action, &session, headless)?;
    let (lines, authorized) = login_outcome(&receipt, hub)?;
    use std::io::Write;
    writeln!(std::io::stdout().lock(), "{lines}").map_err(|error| error.to_string())?;
    if let Some(warning) = receipt["warning"].as_str() {
        eprintln!(
            "cito login: {}",
            terminal_text(&presentation_error(warning))
        );
    }
    if authorized {
        Ok(())
    } else {
        Err("Hub access was not confirmed".into())
    }
}

fn login_outcome(receipt: &Value, hub: &str) -> Result<(String, bool), String> {
    if receipt["credential_saved"] != true || !receipt["daemon_adopted"].is_boolean() {
        return Err(
            "Daemon did not return a sign-in receipt. Check the daemon version and try again."
                .into(),
        );
    }
    let adopted = receipt["daemon_adopted"] == true;
    let authorization = receipt["hub_authorization"].as_str();
    let (status, authorized) = match (adopted, authorization) {
        (true, Some("authorized")) => ("Authorized".into(), true),
        (true, Some("role_denied")) => (
            format!(
                "Denied: account lacks the required Hub role. {}",
                switch_account_hint(hub)
            ),
            false,
        ),
        (true, Some("denied")) => ("Denied: Hub rejected the saved credential".into(), false),
        _ => ("Unconfirmed".into(), false),
    };
    Ok((
        format!(
            "Credential saved: Yes\nDaemon adopted: {}\nHub authorization: {status}",
            if adopted { "Yes" } else { "Unconfirmed" }
        ),
        authorized,
    ))
}

static LOGIN_INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn interrupt_login(_: libc::c_int) {
    LOGIN_INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

struct LoginInterrupt(Vec<(libc::c_int, libc::sigaction)>);

impl LoginInterrupt {
    fn install() -> Result<Self, String> {
        LOGIN_INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut guard = Self(Vec::with_capacity(3));
        // SAFETY: both sigaction buffers are initialized, live and exclusively borrowed.
        // The handler only sets a lock-free atomic flag; it never touches termios.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = interrupt_login as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                let mut old = std::mem::zeroed();
                if libc::sigaction(signal, &action, &mut old) != 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                guard.0.push((signal, old));
            }
        }
        Ok(guard)
    }
}

impl Drop for LoginInterrupt {
    fn drop(&mut self) {
        for (signal, old) in &self.0 {
            // SAFETY: restore the captured action without a write-back buffer.
            unsafe {
                libc::sigaction(*signal, old, std::ptr::null_mut());
            }
        }
    }
}

struct HiddenInput<'a> {
    fd: std::os::fd::BorrowedFd<'a>,
    original: libc::termios,
    line: Vec<u8>,
}

impl<'a> HiddenInput<'a> {
    fn new(fd: std::os::fd::BorrowedFd<'a>) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        // SAFETY: fd stays live, and tcgetattr writes into a live termios buffer.
        let original = unsafe {
            let mut original = std::mem::zeroed();
            if libc::tcgetattr(fd.as_raw_fd(), &mut original) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            original
        };
        let guard = Self {
            fd,
            original,
            line: Vec::new(),
        };
        let mut hidden = original;
        // Canonical line discipline can silently truncate pasted URLs at a
        // platform-specific length. Assemble a bounded line in user space.
        hidden.c_lflag =
            (hidden.c_lflag | libc::ISIG) & !(libc::ICANON | libc::ECHO | libc::ECHONL);
        hidden.c_iflag = (hidden.c_iflag | libc::ICRNL) & !(libc::IGNCR | libc::INLCR);
        hidden.c_cc[libc::VMIN] = 0;
        hidden.c_cc[libc::VTIME] = 0;
        guard.set(&hidden)?;
        Ok(guard)
    }

    fn read(
        &mut self,
        mut paste: impl FnMut(Option<&str>) -> Result<bool, String>,
    ) -> Result<bool, String> {
        use super::login::MAX_CALLBACK_URL;
        use std::os::fd::AsRawFd;
        let mut chunk = [0; 1024];
        // SAFETY: fd stays live and chunk is writable for its full length.
        // VMIN=VTIME=0 also prevents blocking if a signal flushes ready input.
        let n = unsafe { libc::read(self.fd.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) };
        if n < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error.to_string());
            }
            return Ok(false);
        }
        for &byte in &chunk[..n as usize] {
            if byte == b'\n' {
                let url = (self.line.len() <= MAX_CALLBACK_URL)
                    .then(|| std::str::from_utf8(&self.line).ok())
                    .flatten()
                    .map(str::trim);
                let done = paste(url)?;
                self.line.clear();
                if done {
                    return Ok(true);
                }
            } else if self.line.len() <= MAX_CALLBACK_URL {
                // Keep exactly one overflow byte as an invalid-line marker.
                self.line.push(byte);
            }
        }
        Ok(false)
    }

    fn set(&self, mode: &libc::termios) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        loop {
            // SAFETY: the descriptor and termios pointer are live for the call.
            if unsafe { libc::tcsetattr(self.fd.as_raw_fd(), libc::TCSAFLUSH, mode) } == 0 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

impl Drop for HiddenInput<'_> {
    fn drop(&mut self) {
        // Drop also discards partial input, so a shell cannot execute a pasted URL.
        let _ = self.set(&self.original);
    }
}

fn login_session_request(
    config: &NativeConfig,
    hub: &str,
    session: &str,
    action: &str,
    url: Option<&str>,
) -> Result<Value, String> {
    control_request_for(
        config,
        &json!({"op":"hub_login_session","action":action,
        "hub":hub,"session":session,"redirect_url":url}),
        Duration::from_secs(2),
    )
}

enum LoginProgress<'a> {
    WaitingForUrl,
    OpeningBrowser {
        browser: super::login::BrowserGuard,
        url: url::Url,
        port: u64,
    },
    WaitingForCallback(Option<HiddenInput<'a>>),
    Confirming {
        _terminal: HiddenInput<'a>,
    },
    Cancelling(String),
    Draining(String),
}

fn run_login_session(
    config: &NativeConfig,
    action: &Value,
    session: &str,
    headless: bool,
) -> Result<Value, String> {
    use std::io::Write;
    use std::os::fd::{AsFd, AsRawFd};
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    let _interrupt = LoginInterrupt::install()?;
    let stdin = std::io::stdin();
    let manual = |url: &url::Url, port, opener_error: Option<&str>| {
        if let Some(error) = opener_error {
            eprintln!("cito login: {}", terminal_text(&presentation_error(error)));
        }
        let tty = stdin
            .is_terminal()
            .then(|| HiddenInput::new(stdin.as_fd()))
            .transpose()
            .map_err(|e| format!("Cannot disable terminal echo: {e}"))?;
        let mut out = std::io::stdout().lock();
        writeln!(out, "Open this authorization URL in your browser:\n{url}\n\nTo forward the callback, run on the browser host:\nssh -L {port}:127.0.0.1:{port} <host>")
            .map_err(|error| error.to_string())?;
        if tty.is_some() {
            writeln!(
                out,
                "Or paste the full redirect URL here and press Enter (input is hidden)."
            )
            .map_err(|error| error.to_string())?;
        }
        out.flush().map_err(|error| error.to_string())?;
        Ok::<_, String>(LoginProgress::WaitingForCallback(tty))
    };
    // Keep the original authenticated control request open for the final
    // receipt. Follow-ups only address its live daemon-owned callback session.
    std::thread::scope(|scope| {
        let (done, receipt) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                let result = control_request_for(config, action, LOGIN_REQUEST_TIMEOUT);
                let _ = done.send(result);
            })
            .map_err(|error| error.to_string())?;
        let control = |operation, url: Option<&str>| {
            login_session_request(
                config,
                super::identity::string(action, "hub"),
                session,
                operation,
                url,
            )
        };
        let mut input = LoginProgress::WaitingForUrl;
        let result = loop {
            match receipt.try_recv() {
                Ok(result) => {
                    break result.map_err(|error| match input {
                        LoginProgress::Cancelling(reason) | LoginProgress::Draining(reason) => {
                            reason
                        }
                        _ => error,
                    })
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    break Err("Login request worker stopped".into())
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if LOGIN_INTERRUPTED.load(Ordering::Relaxed)
                && !matches!(
                    input,
                    LoginProgress::Cancelling(_) | LoginProgress::Draining(_)
                )
            {
                input = LoginProgress::Cancelling("Sign-in interrupted".into());
            }
            match &mut input {
                LoginProgress::Cancelling(reason) => {
                    if control("cancel", None).is_ok_and(|reply| reply["active"] == true) {
                        input = LoginProgress::Draining(std::mem::take(reason));
                    }
                }
                LoginProgress::WaitingForUrl => {
                    let start = (|| {
                        let status = control("status", None)?;
                        let Some(raw) = status["authorization_url"].as_str() else {
                            return Ok(LoginProgress::WaitingForUrl);
                        };
                        let port = status["redirect_port"]
                            .as_u64()
                            .filter(|port| (1..=65535).contains(port))
                            .ok_or("Daemon returned an invalid redirect port")?;
                        let url = url::Url::parse(raw)
                            .ok()
                            .filter(|url| {
                                matches!(url.scheme(), "http" | "https")
                                    && !raw.chars().any(char::is_control)
                            })
                            .ok_or("Daemon returned an invalid authorization URL")?;
                        if headless {
                            return manual(&url, port, None);
                        }
                        match super::login::BrowserGuard::open(&url) {
                            Ok(browser) => Ok(LoginProgress::OpeningBrowser { browser, url, port }),
                            Err(error) => manual(&url, port, Some(&error)),
                        }
                    })();
                    input = start.unwrap_or_else(LoginProgress::Cancelling);
                }
                LoginProgress::OpeningBrowser { browser, url, port } => match browser.check() {
                    Ok(true) => input = LoginProgress::WaitingForCallback(None),
                    Ok(false) => {}
                    Err(error) => {
                        input = manual(url, *port, Some(&error))
                            .unwrap_or_else(LoginProgress::Cancelling)
                    }
                },
                _ => {}
            }
            let until = Instant::now() + Duration::from_millis(100);
            let mut fds = [libc::pollfd {
                fd: stdin.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let fds = if matches!(input, LoginProgress::WaitingForCallback(Some(_))) {
                &mut fds[..]
            } else {
                &mut []
            };
            match crate::support::poll_until(fds, Some(until)) {
                Err(error) => input = LoginProgress::Cancelling(error),
                Ok(true) if !LOGIN_INTERRUPTED.load(Ordering::Relaxed) => {
                    if let LoginProgress::WaitingForCallback(tty @ Some(_)) = &mut input {
                        if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                            *tty = None;
                            continue;
                        }
                        let Some(mut terminal) = tty.take() else {
                            continue;
                        };
                        let pasted = terminal.read(|url| {
                            if LOGIN_INTERRUPTED.load(Ordering::Relaxed) {
                                return Ok(true);
                            }
                            if let Some(url) = url {
                                let reply = control("paste", Some(url))?;
                                if reply["accepted"] == true || reply["active"] == false {
                                    return Ok(true);
                                }
                            }
                            eprintln!("That redirect URL did not match this sign-in. Try again or use the SSH tunnel.");
                            Ok(false)
                        });
                        match pasted {
                            Ok(true) => {
                                input = LoginProgress::Confirming {
                                    _terminal: terminal,
                                }
                            }
                            Ok(false) => *tty = Some(terminal),
                            Err(error) => input = LoginProgress::Cancelling(error),
                        }
                    }
                }
                _ => {}
            }
        };
        worker.join().map_err(|_| "Login request worker stopped")?;
        result
    })
}

fn inbox_policy(input: &Value) -> bool {
    ["paused", "scope", "about", "ack_on_delivery"]
        .iter()
        .any(|key| input.get(*key).is_some())
}

fn trust_label(trust: &Value) -> &'static str {
    match trust.as_str() {
        Some("trusted") => " [trust: trusted]",
        Some("untrusted") => " [trust: untrusted]",
        _ => "",
    }
}

// Encode the whole selector, including any namespace and Hub qualifier,
// when it cannot be copied as one literal shell argument.
fn terminal_reference(reference: &str, encoded_flag: &str) -> String {
    if reference.starts_with('-')
        || reference
            .bytes()
            .any(|b| !b.is_ascii_alphanumeric() && !b"-_.:/".contains(&b))
    {
        format!("{encoded_flag} {}", URL_SAFE_NO_PAD.encode(reference))
    } else {
        reference.into()
    }
}

fn decode_inbox_reference(encoded: &str) -> Result<String, String> {
    URL_SAFE_NO_PAD
        .decode(encoded)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| "INVALID_INPUT: Invalid encoded signal reference".into())
}

fn visibility(scope: &str) -> &str {
    match scope {
        "self" => "Only Me",
        "workspace" => "Everyone",
        _ => "Unknown",
    }
}

// Keep the CLI allowlist independent of future daemon receipt fields.
const WHOAMI_FIELDS: [(&str, &str); 10] = [
    ("Hub", "hub"),
    ("Endpoint", "endpoint"),
    ("Authentication", "auth_mode"),
    ("Status", "status"),
    ("User", "user"),
    ("OIDC subject", "subject"),
    ("Principal ID", "principal_id"),
    ("Hub administrator", "is_admin"),
    ("Human Inbox visibility", "human_scope"),
    ("New session visibility", "default_session_scope"),
];

fn project_whoami(receipt: &Value) -> Value {
    Value::Object(
        WHOAMI_FIELDS
            .into_iter()
            .map(|(_, key)| {
                let value = if key == "is_admin" {
                    json!(receipt[key].as_bool())
                } else {
                    json!(receipt[key].as_str())
                };
                (key.to_owned(), value)
            })
            .collect(),
    )
}

fn format_whoami(payload: &Value) -> String {
    use std::fmt::Write;
    let mut output = String::new();
    for (label, key) in WHOAMI_FIELDS {
        let value = match key {
            "is_admin" => match payload[key].as_bool() {
                Some(true) => "Yes",
                Some(false) => "No",
                None => "Unknown",
            },
            "human_scope" | "default_session_scope" => visibility(string(payload, key)),
            _ => payload[key].as_str().unwrap_or("Unknown"),
        };
        let _ = writeln!(
            output,
            "{label}: {}",
            super::identity::sanitize_single_line_text(value)
        );
    }
    output
}

fn format_receipt(
    cmd: &str,
    payload: &Value,
    input: &Value,
    meta: &Value,
    interactive: bool,
) -> String {
    use std::fmt::Write;
    let string = |key: &str| payload[key].as_str().unwrap_or("");
    let count = |key: &str| payload[key].as_u64().unwrap_or(0);
    let address = || {
        payload["display_address"]
            .as_str()
            .unwrap_or_else(|| string("listener_id"))
    };
    let selected = input["hub"].as_str();
    let default_scope = selected.unwrap_or("default Hub");
    match cmd {
        "status" => format_status(payload),
        "whoami" => format_whoami(payload),
        "listen" => {
            let hub = payload["hub"].as_str().unwrap_or(default_scope);
            let route = payload["hub"].as_str().map_or_else(
                || address().to_owned(),
                |hub| {
                    super::identity::qualify_address(
                        hub,
                        payload["canonical_listener_id"]
                            .as_str()
                            .unwrap_or_else(address)
                            .into(),
                    )
                },
            );
            if payload["harness"] == "human" || meta["expected_harness"] == "human" {
                return format!("Human device attached on {hub}\n  Route: {}\n  Inbox policy was not changed.\n", address());
            }
            let mut output = format!(
                "Listening as {}\n  Hub: {hub} · Visibility: {}\n",
                address(),
                visibility(string("scope"))
            );
            let _ = writeln!(output, "  Exact route: {route}");
            for (label, field) in [("Title", "title"), ("About", "about")] {
                if !string(field).is_empty() {
                    let _ = writeln!(
                        output,
                        "  {label}: {}",
                        super::state::header_label(string(field))
                    );
                }
            }
            if !receipt_warnings(payload).is_empty() {
                output.push_str("  Check cito status before relying on the binding.\n");
            }
            output
        }
        "unlisten" if input["all"] == true => {
            let scope = selected.unwrap_or("all configured Hubs");
            let stop = if payload["local_errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty())
            {
                "Incomplete stop of"
            } else {
                "Stopped"
            };
            let policy = match payload["policy_errors"].as_array() {
                Some(errors) if !errors.is_empty() => "Local Auto-Listen update incomplete.",
                None if !receipt_warnings(payload).is_empty() => {
                    "Check warnings for incomplete changes."
                }
                _ => "Local Auto-Listen turned off.",
            };
            let pending = if payload["detach_status"] == "pending" {
                "\n  Remote cleanup is pending. Check the affected sessions below."
            } else {
                ""
            };
            format!("{stop} this host's agent listeners on {scope}\n  Removed: {}\n  {policy}{pending}\n  Human delivery and remote agents are unaffected.\n", count("removed"))
        }
        "unlisten" if meta["expected_harness"] == "human" => {
            let result = if count("removed") == 0 {
                "was not attached"
            } else {
                "detached"
            };
            format!("This Human device {result} on {default_scope}\n  Inbox delivery policy was not changed.\n")
        }
        "unlisten" => {
            let scope = selected.unwrap_or("this session's Hubs");
            format!("Stopped this agent session on {scope}\n  Removed: {} · Hub Auto-Listen unchanged\n  Use cito listen to pin the session again.\n", count("removed"))
        }
        "rename" => {
            let mut output = format!("Renamed session to {}\n", string("title"));
            for row in payload["outcomes"].as_array().into_iter().flatten() {
                if row["committed"] == true {
                    let _ = writeln!(
                        output,
                        "  {}: Renamed",
                        row["hub"].as_str().unwrap_or_default()
                    );
                }
            }
            output
        }
        "send" => {
            let reference = terminal_reference(string("signal_id"), "--reply-to-encoded");
            let mut output = format!("Hub accepted signal for {}\n  Signal: {reference}\n  Acceptance does not confirm delivery.\n", string("to"));
            for warning in receipt_warnings(payload) {
                let _ = writeln!(output, "  Warning: {warning}");
            }
            output
        }
        "find" => {
            let rows = payload["listeners"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            let shown = rows.len() as u64;
            let matched = payload["matched_count"].as_u64().unwrap_or(shown);
            let online = count("online_count");
            let noun = if matched == 1 {
                "listener"
            } else {
                "listeners"
            };
            let mut output = if shown < matched {
                format!("Showing {shown} of {matched} {noun} ({online} online)\n")
            } else {
                format!("{matched} {noun} ({online} online)\n")
            };
            if interactive {
                let scope = selected.unwrap_or("network");
                output.insert_str(0, &format!("Find: {scope}\n"));
                if rows.is_empty() {
                    let guidance = if receipt_warnings(payload).is_empty() {
                        "Try a broader query or choose another Hub."
                    } else {
                        "Check Hub warnings before retrying."
                    };
                    let _ = writeln!(output, "  {guidance}");
                } else {
                    output.push_str("  Use an exact route with cito send --to.\n");
                }
            }
            for row in rows {
                if let Some(mut address) = row["display_address"].as_str().map(str::to_owned) {
                    if let Some(hub) = row["hub"].as_str().or(selected) {
                        address = super::identity::qualify_address(hub, address);
                    }
                    let _ = writeln!(output, "  {address}");
                }
                if interactive {
                    if let Some(title) = row["display_title"]
                        .as_str()
                        .or_else(|| row["title"].as_str())
                        .filter(|s| !s.is_empty())
                    {
                        let _ = writeln!(output, "  Title: {}", super::state::header_label(title));
                    }
                    for route in row["addresses"].as_array().into_iter().flatten() {
                        if let Some(exact) = route["scoped_id"].as_str() {
                            let availability = if route["availability"] == "DISCONNECTED_RETAINED" {
                                " (reconnecting)"
                            } else {
                                ""
                            };
                            let _ = writeln!(output, "    {exact}{availability}");
                        }
                    }
                }
            }
            output
        }
        "inbox" => {
            if let Some(signals) = payload["signals"].as_array() {
                let total = signals.len();
                let noun = if total == 1 { "signal" } else { "signals" };
                let mut output = format!(
                    "{total} {noun} ({} acknowledged)\n",
                    count("acknowledged_count")
                );
                let mode = match (input["ack_all"].as_bool(), input["ack_ids"].is_array()) {
                    (Some(false), _) => "Preview only; nothing marked read.",
                    (Some(true), true) => "Returned page and explicit IDs selected.",
                    (None, true) => "Only explicit IDs selected (may be off-page).",
                    _ => "Only the returned page selected.",
                };
                let scope = selected.unwrap_or(if meta["expected_harness"] == "human" {
                    "Human inboxes"
                } else {
                    "eligible inboxes"
                });
                let _ = writeln!(output, "  Scope: {scope}\n  {mode}");
                if input["ack_all"] != false {
                    output.push_str("  Preview without ACK: cito inbox --peek\n");
                }
                for signal in signals {
                    let from = &signal["from"];
                    let sender = from["title"]
                        .as_str()
                        .or_else(|| from["user"].as_str())
                        .unwrap_or("Unknown sender");
                    let sender = super::state::header_label(sender);
                    let id = signal["signal_id"].as_str().unwrap_or("");
                    let reference = terminal_reference(id, "--ack-encoded");
                    let _ = write!(
                        output,
                        "  {sender} ({reference}){}",
                        trust_label(&signal["trust"])
                    );
                    if let Some(reply) = signal["in_reply_to"].as_str().filter(|id| !id.is_empty())
                    {
                        let _ = write!(
                            output,
                            " · Reply {}",
                            terminal_reference(reply, "--reply-to-encoded")
                        );
                    }
                    output.push('\n');
                    if let Some(route) = from["reply_address"].as_str().filter(|_| !id.is_empty()) {
                        let parent = terminal_reference(id, "--reply-to-encoded");
                        let _ = writeln!(output, "  Reply route: {route}");
                        if parent == id {
                            let _ = writeln!(output, "  Reply selector: --reply-to={parent}");
                        } else {
                            let _ = writeln!(output, "  Reply selector: {parent}");
                        }
                    }
                    if let Some(message) = signal["message"].as_str() {
                        for line in message
                            .lines()
                            .flat_map(|line| line.split(['\r', '\u{85}', '\u{2028}', '\u{2029}']))
                        {
                            let line = super::identity::sanitize_single_line_text(line);
                            let _ = writeln!(output, "    {line}");
                        }
                    }
                }
                output
            } else if let Some(record) = payload["record"].as_object() {
                let status = if record.get("human_paused") == Some(&Value::Bool(true)) {
                    "paused"
                } else {
                    "active"
                };
                let scope = visibility(
                    record
                        .get("scope")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                let ack = if record
                    .get("human_ack_on_delivery")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                {
                    "enabled"
                } else {
                    "disabled"
                };
                let pause_state = match input["paused"].as_bool() {
                    Some(true) => "; delivery paused",
                    Some(false) => "; delivery resumed",
                    None => "",
                };
                format!("Human inbox policy updated on {default_scope}{pause_state}\n  Inbox: {status} · Visibility: {scope}\n  Acknowledge on external delivery: {ack}\n  This device's attachment was not changed.\n")
            } else {
                format!("Human inbox policy updated on {default_scope}\n")
            }
        }
        _ => format!("{payload}\n"),
    }
}

fn receipt_warnings(payload: &Value) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut push = |hub: Option<&str>, raw: &str| {
        let message = presentation_error(raw);
        if !message.is_empty() {
            let warning = match hub {
                Some(hub) => format!("{hub}: {message}"),
                None => message,
            };
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    };
    let mut details = Vec::new();
    for row in payload["warnings"].as_array().into_iter().flatten() {
        if let Some(message) = row.as_str().or_else(|| row["message"].as_str()) {
            details.push(message);
            push(row["hub"].as_str(), message);
        }
    }
    // Legacy receipts may repeat the detail messages as a single aggregate.
    if let Some(warning) = payload["warning"].as_str() {
        if warning != details.join("; ") {
            push(None, warning);
        }
    }
    if let Some(warning) = payload["maintenance_warning"].as_str() {
        push(None, warning);
    }
    warnings
}

fn terminal_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

// The snapshot is a cooperative local projection, not authorization. The daemon
// revalidates the captured authority and the Hub admits the exact typed command.
fn snapshot_rows<'a>(snapshot: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    snapshot[key].as_array().into_iter().flatten()
}

fn device_inventory(snapshot: &Value, local_id: &str, hub: &Value) -> Vec<Value> {
    if snapshot["devices"].is_array() {
        return snapshot_rows(snapshot, "devices")
            .filter(|row| row["hub"] == hub["name"])
            .cloned()
            .collect();
    }
    // Compatibility when this client reuses a daemon without device snapshots.
    use std::collections::BTreeMap;
    let mut devices = BTreeMap::new();
    for row in snapshot_rows(snapshot, "fleet").filter(|row| row["hub"] == hub["name"]) {
        let id = string(row, "host_id");
        if id != local_id && !id.is_empty() {
            devices.insert(
                id,
                json!({"hub":hub["name"],"host_id":id,"host_name":row["host_name"],
                "is_local":false,"device_control":row["device_control"],
                "supports_remote_management":row["supports_remote_management"]}),
            );
        }
    }
    let control = snapshot_rows(snapshot, "fleet").find(|row| {
        row["hub"] == hub["name"] && row["host_id"] == local_id && row["device_control"].is_object()
    });
    devices.insert(
        local_id,
        json!({"hub":hub["name"],"host_id":local_id,"is_local":true,
        "host_name":snapshot["settings"]["host_name"]["effective"],"auto_listen":hub["auto_listen"],
        "supports_remote_management":hub["supports_remote_management"],
        "device_control":control.map(|row| &row["device_control"])}),
    );
    devices.into_values().collect()
}

fn select_device<'a>(devices: &'a [Value], selector: &str) -> Result<&'a Value, String> {
    // IDs take precedence over labels even if another device advertises that ID as its label.
    if let Some(device) = devices.iter().find(|row| row["host_id"] == selector) {
        return Ok(device);
    }
    let mut matches = devices.iter().filter(|row| row["host_name"] == selector);
    match (matches.next(), matches.next()) {
        (Some(row), None) => Ok(row),
        (None, _) => Err("Device not found. Run cito devices for device IDs.".into()),
        _ => Err("Device name is ambiguous. Pass an exact device ID from cito devices.".into()),
    }
}

fn node_matches(row: &Value, target: &str) -> bool {
    let display = string(row, "display_address");
    let display = display
        .strip_prefix(string(row, "hub"))
        .and_then(|s| s.strip_prefix(':'))
        .unwrap_or(display);
    row["listener_id"] == target
        || row["scoped_id"]
            .as_str()
            .and_then(|s| s.split_once(':'))
            .is_some_and(|(_, route)| route == target)
        || (!display.is_empty() && display == target)
}

fn cli_control(config: &NativeConfig, action: &Value) -> Result<Value, String> {
    match request_control(config, action, CONTROL_REQUEST_TIMEOUT)? {
        Ok(receipt) => Ok(receipt),
        Err(rejected) if approval_required(&rejected.receipt).is_some() => Ok(rejected.receipt),
        Err(rejected) => Err(rejected.error),
    }
}

fn management_request(
    cmd: &str,
    input: &Value,
    meta: &Value,
    config: &NativeConfig,
) -> Result<Value, String> {
    let snapshot = control_request(config, &json!({"op":"get_snapshot","read_only":true}))?;
    let explicit_hub = input["hub"].as_str();
    let target = input["target"].as_str();
    let qualified = target.and_then(|target| target.split_once(':'));
    if qualified.is_some_and(|(hub, _)| explicit_hub.is_some_and(|selected| selected != hub)) {
        return Err("The target's Hub conflicts with --hub".into());
    }
    let hub = explicit_hub
        .or_else(|| qualified.map(|(hub, _)| hub))
        .unwrap_or(string(&snapshot, "hub"));
    let find_hub = |name| {
        snapshot_rows(&snapshot, "hubs")
            .find(|row| row["name"] == name && !hub_disabled(row))
            .ok_or_else(|| format!("Unknown or disabled Hub: {name}"))
    };
    let hub_row = find_hub(hub)?;
    let request = |mut action: Value| {
        action["hub"] = json!(hub);
        if let Some(authority) = hub_row.get("action_authority") {
            action["expected_authority"] = authority.clone();
        }
        cli_control(config, &action)
    };
    let subcommand = string(input, "subcommand");
    match (cmd, subcommand) {
        ("grant", "list") => return request(json!({"op":"session_grants"})),
        ("grant", "revoke") if input["id"].is_string() => {
            return request(json!({"op":"session_grants","revoke_grant_id":input["id"]}));
        }
        ("grant", "allow" | "revoke") => {
            let policy = if subcommand == "allow" {
                "allow"
            } else {
                "ask"
            };
            return request(json!({"op":"management_policy","policy":policy}));
        }
        ("grant", "revoke-all") => {
            let before = request(json!({"op":"session_grants"}))?;
            let grants = before["grants"]
                .as_array()
                .ok_or("Invalid grant inventory")?;
            let ids = grants
                .iter()
                .map(|row| row["grant_id"].as_str().ok_or("Invalid grant ID"))
                .collect::<Result<Vec<_>, _>>()?;
            let outcomes = ids
                .into_iter()
                .map(|id| {
                    let mut receipt = request(json!({"op":"session_grants","revoke_grant_id":id}))
                        .unwrap_or_else(
                            |error| json!({"ok":false,"committed":false,"error":error}),
                        );
                    receipt["grant_id"] = json!(id);
                    // Single-grant revocation returns the entire remaining inventory.
                    receipt
                        .as_object_mut()
                        .map(|fields| fields.remove("grants"));
                    receipt
                })
                .collect::<Vec<_>>();
            return Ok(json!({"ok":outcomes.iter().all(|row| row["ok"] == true),
                "committed":outcomes.iter().any(|row| row["committed"] == true),"outcomes":outcomes}));
        }
        ("approvals", "list") => {
            let approvals = ["pending_approvals", "recent_approvals"]
                .into_iter()
                .flat_map(|key| snapshot_rows(&snapshot, key))
                .filter(|row| row["hub"] == hub)
                .collect::<Vec<_>>();
            return Ok(json!({"ok":true,"hub":hub,"approvals":approvals}));
        }
        ("approvals", "approve" | "deny") => {
            let decision = if input["trust"] == true {
                "trust"
            } else {
                subcommand
            };
            return request(
                json!({"op":"approval_decide","approval_id":input["id"],"decision":decision}),
            );
        }
        _ => {}
    }

    let local_id = crate::support::read_optional(&config.state_dir.join("host-id"))?
        .filter(|raw| crate::is_valid_transcript_uuid(raw.trim()))
        .ok_or("Daemon host ID is missing or invalid")?;
    let local_id = local_id.trim();
    if cmd == "devices" && subcommand != "rename" {
        let devices = snapshot_rows(&snapshot, "hubs")
            .filter(|row| !hub_disabled(row) && explicit_hub.is_none_or(|hub| row["name"] == hub))
            .flat_map(|row| device_inventory(&snapshot, local_id, row))
            .collect::<Vec<_>>();
        return Ok(json!({"ok":true,"devices":devices}));
    }
    let needs_device = matches!(
        cmd,
        "devices" | "pin" | "unpin" | "unlisten" | "auto-listen"
    );
    let devices = needs_device.then(|| device_inventory(&snapshot, local_id, hub_row));
    let selected_device = input["device"]
        .as_str()
        .map(|device| select_device(devices.as_deref().unwrap_or_default(), device))
        .transpose()?;
    let device_id = |device: &Value| string(device, "host_id").to_owned();
    if cmd == "devices" {
        let device = selected_device.ok_or("Select a device to rename")?;
        return request(
            json!({"op":"set_device_host_name","host_id":device_id(device),"host_name":input["host_name"]}),
        );
    }
    if cmd == "auto-listen" || input["all"] == true {
        let device = selected_device.unwrap_or(select_device(
            devices.as_deref().unwrap_or_default(),
            local_id,
        )?);
        if subcommand == "status" {
            return Ok(json!({"ok":true,"device":device}));
        }
        let action = if input["all"] == true {
            DeviceAction::StopAll
        } else {
            DeviceAction::SetAutoListen {
                enabled: subcommand == "on",
            }
        };
        let mut request_body = json!({"op":"control","command":ControlCommand::Device(DeviceCommand {host_id:device_id(device),action})});
        if cmd == "auto-listen" {
            if let Some(revision) = device
                .pointer("/device_control/desired_revision")
                .filter(|r| r.is_i64())
            {
                request_body["expected_revision"] = revision.clone();
            }
        }
        return request(request_body);
    }

    let explicit_target = target.is_some();
    let target = qualified.map(|(_, target)| target).or(target);
    let caller_status;
    let target = if let Some(target) = target {
        target
    } else if meta["expected_session_id"].is_string() {
        // Preserve explicit, cross-terminal selectors without treating them as
        // credentials or asking a provider to bind the invoking terminal.
        ""
    } else {
        caller_status = mcp_cli_request(config, "status", &json!({"hub":hub}), meta)?;
        if envelope_error_code(&caller_status) == Some("AMBIGUOUS_CALLER") {
            return Ok(caller_status);
        }
        if caller_status["registered"] != true {
            return Err("No listening session on this Hub. Specify an exact target.".into());
        }
        let address = string(&caller_status, "display_address");
        address
            .strip_prefix(hub)
            .and_then(|s| s.strip_prefix(':'))
            .unwrap_or(address)
    };
    let matches = |row: &&Value| {
        row["hub"] == hub
            && row["harness"] != "human"
            && if target.is_empty() {
                row["is_local"] == true
                    && row["harness"] == meta["expected_harness"]
                    && row["session_id"] == meta["expected_session_id"]
            } else {
                node_matches(row, target)
            }
    };
    let mut nodes = snapshot_rows(&snapshot, "fleet").filter(matches).peekable();
    let first = nodes.peek().copied();
    let id = if let Some(row) = first {
        string(row, "listener_id").to_owned()
    } else if explicit_target && !needs_device {
        // Exact canonical IDs also cover hosted nodes with no Fleet device.
        super::identity::canonical_node_id(target)?
    } else {
        return Err("Session not found. Use an exact route from cito find or status.".into());
    };
    let mut hosts = std::collections::BTreeSet::new();
    let mut local_binding = None;
    for node in nodes {
        if node["listener_id"] != id {
            return Err("Target is ambiguous. Use an exact session route.".into());
        }
        if let Some(host) = node["host_id"].as_str() {
            hosts.insert(host);
            if host == local_id {
                local_binding = node.get("local_binding");
            }
        }
    }
    let device = if needs_device {
        let id = if let Some(selected) = selected_device {
            let id = string(selected, "host_id");
            if !hosts.contains(id) {
                return Err("Session is not attached to the selected device.".into());
            }
            id
        } else if !explicit_target && hosts.contains(local_id) {
            local_id
        } else if hosts.len() == 1 {
            hosts.first().copied().unwrap()
        } else {
            return Err(
                "Specify --device for this session. Run cito devices for device IDs.".into(),
            );
        };
        Some(id.to_owned())
    } else {
        None
    };
    let action = match cmd {
        "scope" => NodeAction::SetScope {
            scope: if input["scope"] == "self" {
                Scope::SelfOnly
            } else {
                Scope::Workspace
            },
        },
        "rename" => NodeAction::Rename {
            title: string(input, "title").to_owned(),
        },
        "pin" => NodeAction::Pin,
        "unpin" => NodeAction::Unpin,
        "unlisten" => NodeAction::Stop,
        _ => unreachable!("CLI management dispatch and admission differ"),
    };
    let use_binding = device.as_deref().is_none_or(|id| id == local_id);
    let mut body = json!({"op":"control","command":ControlCommand::Node(NodeCommand {listener_id:id,device,action})});
    if let Some(binding) = local_binding.filter(|_| use_binding) {
        body["expected_binding"] = binding.clone();
    }
    request(body)
}

fn approval_required(payload: &Value) -> Option<Value> {
    let settlement = payload.get("settlement").unwrap_or(payload);
    let (id, expires) = if payload["status"] == "approval_required" {
        (
            payload["approval_id"].as_str()?,
            payload["expires_at"].as_i64()?,
        )
    } else {
        if settlement["decision_status"] != "pending" {
            return None;
        }
        let status = serde_json::from_value::<SettlementStatus>(settlement.clone()).ok()?;
        if status.decision_status != DecisionStatus::Pending {
            return None;
        }
        (settlement["approval_id"].as_str()?, status.expires_at_ms)
    };
    Some(
        json!({"ok":false,"status":"approval_required","error_code":"APPROVAL_REQUIRED","approval_id":id,"expires_at":expires}),
    )
}

fn cli_settlement(mut payload: Value) -> (Value, u8) {
    if let Some(mut approval) = approval_required(&payload) {
        for field in ["hub", "committed", "settlement"] {
            if let Some(value) = payload.get(field) {
                approval[field] = value.clone();
            }
        }
        return (approval, 2);
    }
    let pending_outcome = snapshot_rows(&payload, "outcomes").find_map(approval_required);
    if let Some(Value::Object(fields)) = pending_outcome {
        payload.as_object_mut().unwrap().extend(fields);
        return (payload, 2);
    }
    let exit = u8::from(
        payload["ok"] == false
            || envelope_error_code(&payload) == Some("AMBIGUOUS_CALLER")
            || payload["settlement"]["execution_status"] == "superseded",
    );
    (payload, exit)
}

fn mcp_cli_request(
    config: &NativeConfig,
    cmd: &str,
    input: &Value,
    meta: &Value,
) -> Result<Value, String> {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":format!("cito_{cmd}"),"arguments":input,"_meta":meta}});
    let response = http_post_mcp(
        config.daemon_port,
        &body.to_string(),
        Duration::from_secs(30),
    )?;
    let rpc = crate::extract_jsonrpc_from_http_body(&response.body)
        .ok_or_else(|| format!("HTTP {}", response.status))?;
    decode_mcp_cli_response(rpc)
}

fn decode_mcp_cli_response(rpc: Value) -> Result<Value, String> {
    let diagnostic =
        |value: &Value| crate::support::response_diagnostic(value, "The request failed");
    if let Some(error) = rpc.get("error") {
        if approval_required(&error["data"]).is_some() {
            return Ok(error["data"].clone());
        }
        return Err(diagnostic(&rpc));
    }
    let result = &rpc["result"];
    let text = result["content"][0]["text"].as_str();
    let payload = result
        .get("structuredContent")
        .filter(|value| value.is_object())
        .cloned()
        .or_else(|| text.and_then(|text| serde_json::from_str(text).ok()));
    let payload = payload.ok_or_else(|| {
        if result["isError"] == true {
            text.unwrap_or("Invalid daemon response").to_owned()
        } else {
            "Invalid daemon response".to_owned()
        }
    })?;
    if result["isError"] == true
        && envelope_error_code(&payload) != Some("AMBIGUOUS_CALLER")
        && approval_required(&payload).is_none()
    {
        return Err(diagnostic(&payload));
    }
    Ok(payload)
}

fn format_ambiguous_caller(payload: &Value, meta: &Value) -> String {
    use std::fmt::Write;
    let detail = super::mcp_protocol::send_error_message(
        "AMBIGUOUS_CALLER",
        string(&payload["error"], "message"),
    );
    let mut output = format!("{}\n", super::identity::sanitize_single_line_text(detail));
    if meta["expected_harness"].is_null() {
        output.push_str(
            "Specify --harness <id> with --session when retrying from a neutral terminal.\n",
        );
    }
    for row in snapshot_rows(payload, "candidates") {
        let Some(id) = row["session_id"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        let id = super::identity::sanitize_single_line_text(id);
        let title = super::identity::sanitize_single_line_text(string(row, "title"));
        let _ = write!(output, "  {id}");
        if !title.is_empty() {
            let _ = write!(output, " · {title}");
        }
        output.push('\n');
    }
    output
}

fn format_management_receipt(cmd: &str, input: &Value, payload: &Value) -> String {
    use std::fmt::Write;
    let clean = |row: &Value, key| super::identity::sanitize_single_line_text(string(row, key));
    match (cmd, string(input, "subcommand")) {
        ("devices", "rename") => {
            let device = &payload["device_name"];
            if device["custom_host_name"].is_null() {
                format!("Restored the reported name for device [{}] on {}.\n", clean(device, "host_id"), clean(payload, "hub"))
            } else {
                format!("Renamed device [{}] to {} on {}.\n", clean(device, "host_id"), clean(device, "host_name"), clean(payload, "hub"))
            }
        }
        ("devices", _) => {
            let mut text = String::from("Devices\n");
            for row in snapshot_rows(payload, "devices") {
                let local = if row["is_local"] == true { " (this device)" } else { "" };
                let _ = writeln!(text, "  {} · {} [{}]{local}", clean(row, "hub"), clean(row, "host_name"), clean(row, "host_id"));
            }
            text
        }
        ("scope", _) => format!("Visibility: {}\n", visibility(string(input, "scope"))),
        ("rename", _) => format!("Renamed session to {} on {}\n", clean(input, "title"), clean(payload, "hub")),
        ("pin", _) => "Pinned session on the selected device.\n".into(),
        ("unpin", _) => "Unpinned session on the selected device.\n".into(),
        ("unlisten", _) if input["all"] == true => "Stop-all committed on the Hub. Auto-Listen was not changed.\n".into(),
        ("unlisten", _) => "Stopped the selected session attachment. Auto-Listen was not changed.\n".into(),
        ("auto-listen", "status") => {
            let row = &payload["device"];
            let status = |value: &Value| match value.as_bool() { Some(true) => "On", Some(false) => "Off", None => "Unknown" };
            let reported = row.get("auto_listen").unwrap_or(&row["device_control"]["reported_auto_listen"]);
            let mut text = format!("Auto-Listen: {} on {} [{}]\n", status(reported), clean(row, "host_name"), clean(row, "host_id"));
            if let Some(desired) = row.pointer("/device_control/desired_auto_listen").filter(|v| v.is_boolean()) {
                let _ = writeln!(text, "  Hub policy: {}", status(desired));
            }
            text
        }
        ("auto-listen", mode) => format!("Auto-Listen {mode} committed on the Hub. Check status for the device's applied state.\n"),
        ("grant", "revoke-all") => format!("Revocation requests committed: {}\n", snapshot_rows(payload, "outcomes").filter(|row| row["committed"] == true).count()),
        ("grant", _) => {
            let policy = match string(payload, "policy") {
                "allow" => "Allow without approval",
                "ask" => "Ask for approval unless the session is trusted",
                "off" => "Cross-session management disabled",
                _ => "Unknown",
            };
            let mut text = format!("Management policy: {policy}\n");
            for row in snapshot_rows(payload, "grants") {
                let _ = writeln!(text, "  {} · {}", clean(row, "grant_id"), clean(row, "listener_id"));
            }
            text
        }
        ("approvals", "list") => {
            let mut text = String::from("Approvals\n");
            for row in snapshot_rows(payload, "approvals") {
                let settlement = &row["settlement"];
                let _ = writeln!(text, "  {} · {} · {}", clean(settlement, "approval_id"), clean(settlement, "decision_status"), clean(row, "consequence"));
            }
            text
        }
        ("approvals", "deny") => "Approval denied. No control command was executed.\n".into(),
        ("approvals", _) if payload["settlement"]["grant_status"] == "granted" => "Approved and executed. Session trusted.\n".into(),
        ("approvals", _) => "Approved and executed.\n".into(),
        _ => unreachable!(),
    }
}

pub fn run_cli_command(cmd: &str, args: &[String], config: &NativeConfig, plugins: &LoadedPlugins) {
    let json_output = args.iter().any(|a| a == "--json");
    let result = (|| -> Result<u8, String> {
        let (input, meta) = parse_cli(cmd, args, plugins)?;
        ensure_daemon(config)?;
        let managed = management_cli(cmd)
            || (cmd == "rename" && (input["target"].is_string() || input["hub"].is_string()))
            || (cmd == "unlisten" && (input["target"].is_string() || input["device"].is_string()));
        let payload = if managed {
            management_request(cmd, &input, &meta, config)?
        } else if cmd == "whoami" {
            let mut action = input.clone();
            action["op"] = json!("whoami");
            project_whoami(&control_request(config, &action)?)
        } else if cmd == "inbox" && inbox_policy(&input) {
            let mut action = input.clone();
            action["op"] = json!("human_inbox_update");
            cli_control(config, &action)?
        } else if matches!(cmd, "listen" | "unlisten") && meta["expected_harness"] == "human" {
            let mut action = json!({"op":"set_human_device","attach":cmd=="listen"});
            if let Some(hub) = input.get("hub") {
                action["hub"] = hub.clone();
            }
            cli_control(config, &action)?
        } else if cmd == "rename" || cmd == "status" || input["all"] == true {
            let action = match cmd {
                "rename" => json!({"op":"rename_session","title":input["title"],"meta":meta}),
                "status" => json!({"op":"get_snapshot","read_only":true}),
                _ => {
                    let mut action = json!({"op":"unlisten_all"});
                    if let Some(hub) = input.get("hub") {
                        action["hub"] = hub.clone();
                    }
                    action
                }
            };
            // Untargeted rename preserves daemon-side caller attribution, local
            // title persistence, and its explicit per-Hub ControlCommand fanout.
            let payload = cli_control(config, &action)?;
            if cmd == "status" {
                let (_, _, rest) =
                    crate::core::config::read_normalized_config(&config.config_path)?;
                project_status(
                    payload,
                    input.get("hub"),
                    rest.get("host_name").and_then(Value::as_str),
                )?
            } else {
                payload
            }
        } else {
            mcp_cli_request(config, cmd, &input, &meta)?
        };
        let (payload, exit) = cli_settlement(payload);
        if json_output {
            println!("{payload}");
        } else if envelope_error_code(&payload) == Some("AMBIGUOUS_CALLER") {
            eprint!("{}", format_ambiguous_caller(&payload, &meta));
        } else if exit == 2 {
            eprintln!(
                "Approval required: {}. Run cito approvals list on the target Hub.",
                super::identity::sanitize_single_line_text(string(&payload, "approval_id"))
            );
        } else {
            if exit == 0
                || (cmd == "grant"
                    && input["subcommand"] == "revoke-all"
                    && payload["committed"] == true)
            {
                let text = if managed {
                    format_management_receipt(cmd, &input, &payload)
                } else {
                    format_receipt(
                        cmd,
                        &payload,
                        &input,
                        &meta,
                        std::io::stdout().is_terminal(),
                    )
                };
                // Let the terminal soft-wrap without altering literal data.
                print!("{}", terminal_text(&text));
            } else if payload["settlement"]["execution_status"] == "superseded" {
                eprintln!("Approved, but not executed because the target or session changed.");
            }
            if cmd != "send" || exit != 0 {
                for warning in receipt_warnings(&payload) {
                    eprintln!("Warning: {}", terminal_text(&warning));
                }
            }
            if cmd == "grant" && input["subcommand"] == "revoke-all" {
                for row in snapshot_rows(&payload, "outcomes").filter(|row| row["ok"] == false) {
                    eprintln!(
                        "Could not revoke {}: {}",
                        string(row, "grant_id"),
                        presentation_error(string(row, "error"))
                    );
                }
            }
        }
        Ok(exit)
    })();
    match result {
        Ok(0) => {}
        Ok(code) => std::process::exit(i32::from(code)),
        Err(e) => {
            if json_output {
                eprintln!("{e}");
            } else {
                if cmd == "unlisten" && coded_error(&e).0 == "DETACH_PENDING" {
                    eprintln!("Stop or detach incomplete. Some changes may have applied. Check cito status before retrying.");
                }
                eprintln!("{}", presentation_error(&e));
            }
            std::process::exit(1);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_cli_parses_options_and_selects_modes() {
        assert_eq!(parse_login(&[]).unwrap(), LoginOptions::default());
        assert_eq!(
            parse_login(&["--hub", "work", "--headless", "--switch-account"].map(str::to_owned))
                .unwrap(),
            LoginOptions {
                hub: Some("work".into()),
                headless: true,
                switch_account: true,
            }
        );
        for args in [
            vec!["--callback-url", "secret"],
            vec!["--callback-url=secret"],
            vec!["--hub"],
            vec!["--headless", "--headless"],
        ] {
            let error =
                parse_login(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).unwrap_err();
            assert!(!error.contains("secret"));
        }
        for linux in [false, true] {
            assert!(headless_login(true, linux, |_| true));
            assert_eq!(headless_login(false, linux, |_| false), linux);
            for set in ["DISPLAY", "WAYLAND_DISPLAY", "CITO_BROWSER_BIN"] {
                assert!(!headless_login(false, linux, |key| key == set));
            }
        }
    }

    #[test]
    fn login_cli_reports_only_the_stages_the_daemon_confirms() {
        for (adopted, status, expected, success) in [
            (false, "unconfirmed", "Unconfirmed", false),
            (true, "unconfirmed", "Unconfirmed", false),
            (true, "role_denied", "Denied: account lacks the required Hub role. Run cito login --hub work --switch-account.", false),
            (true, "denied", "Denied: Hub rejected the saved credential", false),
            (true, "authorized", "Authorized", true),
        ] {
            let (text, authorized) = login_outcome(&json!({"credential_saved":true,
                "daemon_adopted":adopted, "hub_authorization":status}), "work").unwrap();
            let adoption = if adopted { "Yes" } else { "Unconfirmed" };
            assert_eq!(text, format!("Credential saved: Yes\nDaemon adopted: {adoption}\nHub authorization: {expected}"));
            assert_eq!(authorized, success);
        }
        assert!(login_outcome(&json!({"ok":true,"authenticated":true}), "work").is_err());
    }

    fn format_receipt(cmd: &str, payload: &Value) -> String {
        super::format_receipt(cmd, payload, &Value::Null, &Value::Null, false)
    }

    #[test]
    fn whoami_admits_only_hub_selection_and_projects_typed_public_fields() {
        let plugins = LoadedPlugins {
            plugins: vec![],
            rejected_ids: Default::default(),
        };
        let (input, meta) =
            parse_cli("whoami", &["--hub=work".into(), "--json".into()], &plugins).unwrap();
        assert_eq!(input, json!({"hub":"work"}));
        assert_eq!(meta, json!({}));
        for flag in ["--harness=human", "--session=review", "--json=yes", "work"] {
            assert!(
                parse_cli("whoami", &[flag.into()], &plugins).is_err(),
                "{flag}"
            );
        }
        for admin in [json!(true), json!(false), Value::Null] {
            let mut identity = json!({"hub":"work","endpoint":"https://hub.example.com","auth_mode":"oidc",
                "status":"connected","user":"alice","subject":"Exact Sub","principal_id":"oidc:principal",
                "is_admin":admin,"human_scope":"self","default_session_scope":"workspace"});
            let mut receipt = identity.clone();
            for secret in ["token", "access_token", "refresh_token", "client_secret"] {
                receipt[secret] = json!("private-value");
            }
            assert_eq!(project_whoami(&receipt), identity);
            let text = format_whoami(&identity);
            assert!(text.contains("OIDC subject: Exact Sub"));
            assert!(text.contains("Human Inbox visibility: Only Me"));
            assert!(text.contains("New session visibility: Everyone"));
            assert!(!format_whoami(&project_whoami(&receipt)).contains("private-value"));
            identity["is_admin"] = Value::Null;
            receipt["is_admin"] = json!("invalid");
            assert_eq!(project_whoami(&receipt), identity);
        }
    }

    #[test]
    fn send_formats_structured_post_commit_warnings_in_the_stdout_receipt() {
        let warning = "Sent. The recipient can reply to this message for up to 7 days.";
        let payload = json!({"to":"work:alice","signal_id":"signal","warnings":[warning]});
        let output = format_receipt("send", &payload);
        assert!(output.contains("Acceptance does not confirm delivery."));
        assert!(
            output.ends_with(&format!("  Warning: {warning}\n")),
            "{output}"
        );
    }

    #[test]
    fn status_attention_lists_only_actionable_hubs() {
        let payload = json!({"hubs":[
            {"name":"personal","status":"auth_required","auth_mode":"oidc","capabilities":{"auth_reason":"oidc_sign_in"}},
            {"name":"work","status":"connected","auth_mode":"oidc","human_scope":"self"},
            {"name":"public","status":"connected","auth_mode":"oidc","human_scope":"workspace"},
            {"name":"stale","status":"disconnected","auth_mode":"oidc","human_scope":"self"},
            {"name":"disabled","enabled":false,"status":"auth_required","capabilities":{"auth_reason":"oidc_role_denied"}},
            {"name":"legacy","status":"connected","auth_mode":"token","human_scope":"self"}
        ]});
        let output = format_status(&payload);
        let attention = output.split_once("\n\n").unwrap().0;
        assert!(attention.starts_with("ATTENTION\n"), "{output}");
        assert!(attention.contains("cito login --hub personal."), "{output}");
        assert!(
            attention.contains("cito inbox --hub work --everyone"),
            "{output}"
        );
        assert_eq!(attention.lines().count(), 3, "{attention}");
        let scoped = project_status(payload, Some(&json!("public")), None).unwrap();
        assert!(!format_status(&scoped).contains("ATTENTION"));
    }

    #[test]
    fn status_projects_only_cli_fields_and_scopes_hub_rows() {
        let payload = json!({
            "hub":"local", "status":"active",
            "hubs":[{"name":"local"},{"name":"work"}],
            "listeners":[{"hub":"local"}],
            "available":[{"listening_hubs":["work"]},{"listening_hubs":["local"]}],
            "fleet":[{"hub":"local"},{"hub":"work"}],
            "discovery":[{"harness":"editor","status":"scanning"},
                         {"harness":"editor","hub":"local"},
                         {"harness":"editor","hub":"work"}],
            "settings":{"host_hub":{"token":"secret","invite_command":"join --token secret"}},
            "activity":[{"message":"A private message"}], "activity_query":"private",
            "directory_online_count":4
        });
        let unscoped = project_status(payload.clone(), None, None).unwrap();
        assert!(unscoped.get("settings").is_none());
        assert!(unscoped.get("activity").is_none());
        assert!(unscoped.get("activity_query").is_none());
        assert_eq!(unscoped["directory_online_count"], 4);
        assert_eq!(unscoped["fleet"], payload["fleet"]);
        assert_eq!(unscoped["discovery"], payload["discovery"]);
        assert_eq!(
            project_status(payload, Some(&json!("work")), None).unwrap(),
            json!({
                "host_name": unscoped["host_name"],
                "hub":"work", "status":"idle", "hubs":[{"name":"work"}],
                "listeners":[], "available":[{"listening_hubs":["local"]}],
                "fleet":[{"hub":"work"}],
                "discovery":[{"harness":"editor","status":"scanning"},
                             {"harness":"editor","hub":"work"}]
            })
        );
    }

    #[test]
    fn status_formats_readable_available_sessions_for_the_selected_hub() {
        let home = super::super::plugins::system_home_dir();
        let output = format_status(&json!({
            "hub":"work", "harnesses":[{"id":"editor","display_name":"Editor"}],
            "listeners":[
                {"harness":"human","hub":"work"},
                {"harness":"editor","hub":"work","title":"On work","display_address":"work:alice/editor#abcd"},
                {"harness":"editor","hub":"personal","title":"On personal"}
            ],
            "available":[
                {"harness":"editor","title":"Review routing","session_id":"visible-id","cwd":format!("{home}/service"),"listening_hubs":["personal"]},
                {"harness":"editor","title":"Session","session_id":"baadf00d-cafe-47b1-beca-238e0bd64e9d","cwd":format!("{home}-other/service"),"needs_reload":true},
                {"harness":"editor","title":"Editor","session_id":"pid-24","cwd":home},
                {"harness":"editor","title":"Already listening","listening_hubs":["work"]}
            ]
        }));
        assert_eq!(
            output,
            format!("LISTENING AGENT SESSIONS (work)\n  Editor · On work · work:alice/editor#abcd\nAVAILABLE SESSIONS (work)\n  Editor · Review routing · ~/service\n  Editor · baadf00d · {home}-other/service · Reload the app integration to listen\n  Editor · pid-24 · ~\nHUMAN INBOXES\nHUBS\n")
        );
        let empty = format_status(&json!({"hub":"work","available":[{"listening_hubs":["work"]}]}));
        assert!(empty.starts_with(
            "LISTENING AGENT SESSIONS (work)\n  (none)\nAVAILABLE SESSIONS (work)\n  (none)\n"
        ));
    }

    #[test]
    fn status_caps_available_sessions_after_excluding_target_hub_listeners() {
        let available: Vec<_> = (0..17)
            .map(|i| {
                json!({"title":format!("Candidate {i:02}"),"harness":"editor",
                "listening_hubs":[if i < 8 { "work" } else { "personal" }]})
            })
            .collect();
        let payload = json!({"hub":"personal","available":available});
        for (hub, first) in [("personal", 0), ("work", 8)] {
            let mut payload = payload.clone();
            payload["hub"] = json!(hub);
            let output = format_status(&payload);
            for i in 0..17 {
                assert_eq!(
                    output.contains(&format!("Candidate {i:02}")),
                    (first..first + 8).contains(&i),
                    "{output}"
                );
            }
        }
    }

    #[test]
    fn inbox_ignores_retired_replay_gap_indicator() {
        let mut payload =
            json!({"signals":[{"signal_id":"sig_1","from":{"user":"alice"},"message":"Review"}]});
        let formatted = format_receipt("inbox", &payload);
        assert_eq!(
            formatted,
            "1 signal (0 acknowledged)\n  Scope: eligible inboxes\n  Only the returned page selected.\n  Preview without ACK: cito inbox --peek\n  alice (sig_1)\n    Review\n"
        );
        payload["replay_gap_detected"] = json!(true);
        assert_eq!(format_receipt("inbox", &payload), formatted);
    }

    #[test]
    fn inbox_receipt_reports_acknowledgement_on_delivery() {
        for (record, expected) in [
            (
                json!({"human_paused":true,"scope":"self","human_ack_on_delivery":true}),
                "Human inbox policy updated on default Hub\n  Inbox: paused · Visibility: Only Me\n  Acknowledge on external delivery: enabled\n  This device's attachment was not changed.\n",
            ),
            (
                json!({"human_paused":false,"scope":"workspace","human_ack_on_delivery":false}),
                "Human inbox policy updated on default Hub\n  Inbox: active · Visibility: Everyone\n  Acknowledge on external delivery: disabled\n  This device's attachment was not changed.\n",
            ),
            (
                json!({"scope":"self"}),
                "Human inbox policy updated on default Hub\n  Inbox: active · Visibility: Only Me\n  Acknowledge on external delivery: enabled\n  This device's attachment was not changed.\n",
            ),
        ] {
            assert_eq!(format_receipt("inbox", &json!({"record":record})), expected);
        }
    }

    #[test]
    fn explicit_and_plugin_harness_selectors_conflict_in_both_orders() {
        let descriptor = super::super::plugins::parse_manifest(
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
        let editor = super::super::plugins::parse_manifest(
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
            let descriptor = super::super::plugins::parse_manifest(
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
        assert_eq!(
            presentation_error("Cannot bind host hub listener: Address in use (os error 48)"),
            "Cannot start sharing: Address in use"
        );
        assert_eq!(
            presentation_error("CONTROL_REVISION_CONFLICT: stale"),
            "Inbox changed on another device. Review the current state and try again."
        );
    }
    #[test]
    fn status_auth_and_disabled_override_cached_inbox_state() {
        let output = format_status(&json!({"hubs":[
            {"name":"personal","auth_mode":"token","status":"auth_required","human_state_status":"stale",
                "capabilities":{"auth_reason":"token_rejected"},
                "human_availability":"ACTIVE","error":"UNAUTHORIZED: bearer token required"},
            {"name":"work","auth_mode":"oidc","status":"auth_required","human_state_status":"stale",
                "capabilities":{"auth_reason":"oidc_role_denied"},"human_paused":true},
            {"name":"studio","auth_mode":"none","status":"auth_required",
                "capabilities":{"auth_reason":"anonymous_rejected"},"error":"invalid_grant"},
            {"name":"offline","status":"disconnected","human_availability":"ACTIVE"},
            {"name":"duplicate","status":"disconnected","error":"INVALID_INPUT: Hub URL is already configured under 'personal'."},
            {"name":"empty","status":"disconnected","error":"FAILED: "},
            {"name":"local","enabled":false,"status":"auth_required","human_state_status":"stale",
                "error":"UNAUTHORIZED: Stale diagnostic"}
        ]}));
        let (inboxes, hubs) = output.split_once("HUBS\n").unwrap();
        for section in [inboxes, hubs] {
            assert!(
                section.contains("personal · Access token required"),
                "{section}"
            );
            assert!(
                section.contains("Check or replace the shared access token"),
                "{section}"
            );
            assert!(
                section.contains("work · Account lacks the required Hub role"),
                "{section}"
            );
            assert!(
                section.contains("cito login --hub work --switch-account"),
                "{section}"
            );
            assert!(
                section.contains("studio · Authentication required"),
                "{section}"
            );
            #[cfg(target_os = "macos")]
            {
                assert!(
                    section.contains("check Access in Settings → Hubs & Network"),
                    "{section}"
                );
                assert!(
                    section.contains("macOS companion: Choose Switch Account in Cito."),
                    "{section}"
                );
            }
            #[cfg(not(target_os = "macos"))]
            {
                assert!(!section.contains("Settings → Hubs & Network"), "{section}");
                assert!(!section.contains("macOS companion"), "{section}");
                assert!(
                    section.contains("Check the Hub authentication configuration"),
                    "{section}"
                );
            }
            assert!(section.contains("offline · Hub unavailable"), "{section}");
            assert!(section.contains("local · Disabled\n"), "{section}");
        }
        assert!(hubs.contains(
            "duplicate · Hub unavailable · Hub URL is already configured under 'personal'.\n"
        ));
        #[cfg(target_os = "macos")]
        assert!(
            hubs.contains("Check this Hub in Settings → Hubs & Network."),
            "{hubs}"
        );
        #[cfg(not(target_os = "macos"))]
        assert!(
            hubs.contains("Check the Hub URL and network connection. Run cito setup --status"),
            "{hubs}"
        );
        for name in ["offline", "empty"] {
            assert!(hubs.contains(&format!("{name} · Hub unavailable\n")));
        }
        for absent in [
            "bearer token required",
            "Sign-in required",
            "invalid_grant",
            "Paused",
            "Stale diagnostic",
        ] {
            assert!(!output.contains(absent), "{output}");
        }
    }

    #[test]
    fn diagnostics_use_word_boundaries_and_strip_protocol_wrappers() {
        for (raw, expected) in [
            (
                "LISTENER_NOT_FOUND",
                "This agent session is no longer listening. Run cito_find to check active sessions.",
            ),
            ("work: AUTH_REQUIRED", "Check Hub access and recovery instructions in cito status."),
            ("FORBIDDEN_TARGET_SCOPE: Human inbox is paused", "Target is private (Only Me) on this Hub. Ask them to switch visibility to Everyone, or reply directly to a message they sent you."),
            ("LISTENER_NOT_FOUND: Human inbox is paused", "Recipient's Human Inbox is paused on this Hub."),
            ("LISTENER_EXPIRED: Target is inactive", "This agent session is no longer listening. Run cito_find to check active sessions."),
            ("LISTENER_NOT_FOUND: Target listener does not exist", "Target listener does not exist"),
            (
                r#"{"error":{"code":"FORBIDDEN"}}"#,
                "You don’t have permission for this request.",
            ),
        ] {
            assert_eq!(presentation_error(raw), expected);
            assert_eq!(companion_error(raw), expected);
        }
        for (input,expected) in [
            ("INACTIVE EXPIRED_UNSENT ACTIVE EXPIRED","INACTIVE EXPIRED_UNSENT Active Offline"),
            ("work: PLUGIN_EXEC_FAILED: fixture: Discovery rejected: OFFLINE: Retry; AUTH_FAILED: Sign in","Retry; Sign in"),
            ("10071: 10037: Conflict","Conflict"),
            (r#"{"ok":false,"error":{"code":"CONTROL_REVISION_CONFLICT","message":"Stale","snapshot":{"human_paused":true}}}"#,
                "Inbox changed on another device. Review the current state and try again."),
            ("Badge rejected: BADGE_UNAVAILABLE: Retry later","Retry later"),
            (r#"{"ok":false,"error_code":"OFFLINE","message":"Retry later"}"#,"Retry later"),
            ("SQLITE_CANTOPEN: unable to open database file (SQLite 14)","App database is unavailable. Check the app and its data location."),
            ("unknown subcommand 'SQLITE_ERROR: no such table: private_name'", "App database is unavailable. Check the app and its data location."),
        ] { assert_eq!(presentation_error(input),expected,"{input}"); }
        let vectors: Vec<[String; 2]> =
            serde_json::from_str(include_str!("../../tests/support/diagnostics.json")).unwrap();
        for [input, expected] in vectors {
            let expected = expected.replace("Built-in on this Mac", "Built-in on this host");
            assert_eq!(presentation_error(&input), expected, "{input}");
        }
    }
    #[test]
    fn diagnostics_preserve_operator_details() {
        for message in [
            "HTTP 409: Conflict",
            "Hub returned HTTP 409: Conflict",
            "Hub returned an error (HTTP 409: Conflict)",
            "OIDC: Issuer rejected the request",
            "TLS: Certificate verification failed",
            "DNS: Could not resolve the Hub",
            "The local hub must use local://",
            "Unknown harness: sqlite3",
        ] {
            assert_eq!(presentation_error(message), message);
            assert_eq!(
                presentation_error(&format!("work: FAILED: {message}")),
                message
            );
            assert_eq!(
                presentation_error(&json!({"error":{"message":message}}).to_string()),
                message
            );
        }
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
    fn human_receipts_use_addresses_and_preserve_committed_warnings() {
        let find = json!({"matched_count":3,"online_count":2,"listeners":[
            {"display_address":"alice/agent#review","listener_id":"internal-id"}
        ]});
        assert_eq!(
            format_receipt("find", &find),
            "Showing 1 of 3 listeners (2 online)\n  alice/agent#review\n"
        );
        assert_eq!(
            format_receipt("send", &json!({"to":"alice","signal_id":"signal-a"})),
            "Hub accepted signal for alice\n  Signal: signal-a\n  Acceptance does not confirm delivery.\n"
        );
        assert_eq!(
            format_receipt("rename", &json!({"title":"Review"})),
            "Renamed session to Review\n"
        );
        let inbox = json!({"signals":[{"signal_id":"signal-a","from":{"user":"alice"},"message":"Review\nReady"}],"acknowledged_count":1});
        assert_eq!(
            format_receipt("inbox", &inbox),
            "1 signal (1 acknowledged)\n  Scope: eligible inboxes\n  Only the returned page selected.\n  Preview without ACK: cito inbox --peek\n  alice (signal-a)\n    Review\n    Ready\n"
        );
        for (n, listener, signal) in [
            (0, "listeners", "signals"),
            (1, "listener", "signal"),
            (2, "listeners", "signals"),
        ] {
            assert!(
                format_receipt("find", &json!({"listeners":vec![json!({}); n]}))
                    .starts_with(&format!("{n} {listener} ("))
            );
            assert!(
                format_receipt("inbox", &json!({"signals":vec![json!({}); n]}))
                    .starts_with(&format!("{n} {signal} ("))
            );
        }
        assert_eq!(
            format_receipt("find", &json!({"matched_count":1,"listeners":[]})),
            "Showing 0 of 1 listener (0 online)\n"
        );
        let mut receipt = json!({"ok":true,"committed":true,"removed":1,"warning":"UNAVAILABLE: Reconciliation pending; Retry deferred",
            "warnings":[{"hub":"work","message":"UNAVAILABLE: Reconciliation pending"},"Retry deferred"],"maintenance_warning":"Cleanup pending"});
        assert_eq!(
            format_receipt("unlisten", &receipt),
            "Stopped this agent session on this session's Hubs\n  Removed: 1 · Hub Auto-Listen unchanged\n  Use cito listen to pin the session again.\n"
        );
        assert_eq!(
            receipt_warnings(&receipt),
            [
                "work: Reconciliation pending",
                "Retry deferred",
                "Cleanup pending"
            ]
        );
        receipt["warning"] = json!("UNAVAILABLE: Inbox refresh pending");
        assert_eq!(
            receipt_warnings(&receipt),
            [
                "work: Reconciliation pending",
                "Retry deferred",
                "Inbox refresh pending",
                "Cleanup pending"
            ]
        );
        assert_eq!(
            receipt_warnings(
                &json!({"warning":"Cleanup pending","maintenance_warning":"Cleanup pending"})
            ),
            ["Cleanup pending"]
        );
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
    fn devices_rename_accepts_a_hub_scoped_selector_and_two_clear_spellings() {
        let plugins = LoadedPlugins {
            plugins: Vec::new(),
            rejected_ids: Default::default(),
        };
        let parse = |args: &[&str]| {
            parse_cli(
                "devices",
                &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
                &plugins,
            )
            .map(|(input, _)| input)
        };
        let rename = parse(&["rename", "Travel Desk", "Studio", "--hub=work", "--json"]).unwrap();
        assert_eq!(
            rename,
            json!({"subcommand":"rename","device":"Travel Desk","host_name":"Studio","hub":"work"})
        );
        let clear = parse(&["rename", "desk", "--clear", "--hub", "work", "--json"]).unwrap();
        assert_eq!(
            clear,
            parse(&["rename", "desk", "", "--hub", "work", "--json"]).unwrap()
        );
        assert_eq!(clear["host_name"], "");
        for args in [
            &["rename", "desk"][..],
            &["rename", "desk", "Studio", "--clear"],
            &["rename", "desk", "--clear=true"],
            &["rename", "desk", "Bad\nName"],
            &["--clear"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        let snapshot = json!({"devices":[
            {"hub":"personal","host_id":"other","host_name":"Travel Desk"},
            {"hub":"work","host_id":"desk","host_name":"Travel Desk","availability":"DISCONNECTED_RETAINED"}
        ], "fleet":[]});
        let devices = device_inventory(&snapshot, "local-id", &json!({"name":rename["hub"]}));
        assert_eq!(
            select_device(&devices, string(&rename, "device")).unwrap()["host_id"],
            "desk"
        );
        assert_eq!(
            select_device(&devices, string(&clear, "device")).unwrap()["host_id"],
            "desk"
        );
        let (receipt, exit) = cli_settlement(json!({"ok":true,"committed":true,"hub":"work",
            "device_name":{"host_id":"desk","host_name":"Studio","custom_host_name":"Studio"}}));
        assert_eq!(exit, 0);
        assert_eq!(
            format_management_receipt("devices", &rename, &receipt),
            "Renamed device [desk] to Studio on work.\n"
        );
    }

    #[test]
    fn pending_hub_settlement_maps_to_exit_two_without_hiding_partial_commits() {
        use super::super::{
            hub::{HubEngine, TestDirectory},
            identity::{listener_id, principal},
        };
        let dir = TestDirectory(std::env::temp_dir().join(crate::support::random_uuid_v4()));
        let hub = HubEngine::open(&dir.0).unwrap();
        let account = principal("alice");
        let rpc = |op, args| hub.rpc(op, &args, Some(&account)).unwrap();
        let enroll = |session| {
            let id = listener_id(string(&account, "principal_id"), "agent", session);
            rpc(
                "kv_create",
                json!({"key":id,"data":{"listener_id":id,"principal_id":account["principal_id"],
                "harness":"agent","session_id":session,"scope":"workspace","state":"ACTIVE","channels":{
                    "desk:agent":{"state":"ACTIVE","host_id":"desk","owner_token":"fixture-owner","binding_generation":1}
                }}}),
            );
            id
        };
        let caller = enroll("caller");
        let target = enroll("target");
        rpc("management_policy", json!({"policy":"ask"}));
        let pending = rpc(
            "node_control",
            json!({"idempotency_key":"cli-pending",
            "caller":{"kind":"native","listener_id":caller,"host_id":"desk","owner_token":"fixture-owner"},
            "command":{"kind":"node","action":"rename","listener_id":target,"title":"Review"}}),
        );
        assert_eq!(pending["decision_status"], "pending");
        let wire = json!({"ok":true,"hub":"work","committed":false,"settlement":pending});
        let (payload, code) = cli_settlement(wire.clone());
        assert_eq!(code, 2);
        assert_eq!(
            payload,
            json!({"ok":false,"status":"approval_required","error_code":"APPROVAL_REQUIRED",
            "approval_id":pending["approval_id"],"expires_at":pending["expires_at_ms"],
            "hub":"work","committed":false,"settlement":pending})
        );
        let outcomes = json!([{"ok":true,"hub":"local","committed":true},wire]);
        let (fanout, code) =
            cli_settlement(json!({"ok":true,"committed":true,"outcomes":outcomes}));
        assert_eq!(
            (code, &fanout["committed"], &fanout["outcomes"]),
            (2, &json!(true), &outcomes)
        );
        let denied = rpc(
            "approval_decide",
            json!({"approval_id":pending["approval_id"],"decision":"deny"}),
        );
        assert_eq!(cli_settlement(json!({"ok":true,"settlement":denied})).1, 0);
        hub.shutdown();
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
