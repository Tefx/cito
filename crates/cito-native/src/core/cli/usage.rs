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
        "hub" => crate::core::hub::USAGE,
        "daemon" => "Usage: cito daemon\nRun the local Cito daemon in the foreground.",
        "mcp-stdio" => "Usage: cito mcp-stdio\nServe MCP over standard input and output.",
        _ => return None,
    })
}
