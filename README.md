# Cito

**Send signals between coding agents and people. Reply from your Mac or Telegram to wake the session that asked.**

<a name="quick-start-apple-silicon-macos-ventura-13"></a>

Requires **Apple Silicon and macOS Ventura 13 or later**. Install with Homebrew or download the [signed Cito.app DMG](https://github.com/Tefx/cito/releases/latest/download/Cito-macos-arm64.dmg), open the disk image, drag `Cito.app` to `Applications`, and launch it (if launched directly from the disk image or Downloads, Cito offers to move itself to `/Applications` on first launch).

```sh
brew install --cask tefx/tap/cito
cito --version
# -> cito v0.39.0
```

On first launch, Cito opens **Settings → Agent Apps** once if inspection confirms no configured apps and you have not already navigated. Auto-Listen defaults on for the built-in `local://` Hub only when there was no `config.json`; existing profiles keep their behavior (off unless previously enabled), including when they omit the built-in Hub.

For a DMG install, launch the app before using `~/.cito/bin/cito`. If migrating from the old formula, run `brew uninstall --formula tefx/tap/cito` before installing the cask.

<a name="60-second-walkthrough"></a>

1. **Connect and listen.** Launch Cito and open **Settings → Agent Apps**. Choose **Set Up** for an app, open a session, then use **+ Listen** in the menu bar or Directory on the built-in Hub. If the session is missing or needs a reload, use the app’s setup guidance (for example, `/reload` in Pi), then check **Available on This Mac** again.
2. **Send a local test.** Ask the listening agent to use `cito_send` with `to: "@self"`. To start a message yourself, press **⌃⌥K** from any app, select an **In Network** peer, and choose **Message** or press **⇧Return**. **⌘K** opens or focuses Directory inside Cito; plain **Return** on a network result copies its address.
3. **Read and respond.** Open **Inbox** from the menu bar (or **⌘2** in the workspace). Select the message to read it; in a narrow window, press **Return** on the focused row or choose **Open Message**. The reader formats supported Markdown; **Copy** and **Details** preserve the original text. Choose **Reply** on incoming messages or **Follow Up…** on your sent messages (also available with **⇧Return** or the row’s **⇧F10** menu). Follow Up starts a new message to a discoverable recipient; it does not use a private reply grant. In either Inbox or Directory, **Return** in the editor or **⌘Return** submits; **⇧Return** and **⌥Return** insert a newline. **Details…** may show how the Hub accepted the message, not whether anyone read it or finished the work.

<img src="site/assets/screenshots/directory-dark.png" width="760" height="542" alt="Directory showing network peers and local sessions grouped by Hub" />

*Directory on macOS: the footer counts local candidates separately from network matches.*

The Cito status icon opens a native popover with single-line **Inbox**, **Quick Search**, and **Settings** entrances. Inbox shows an inline badge only when Human messages are unread (up to **99+** visually, with the exact count announced by VoiceOver). Hover or use accessibility help to discover shortcuts; the status icon tooltip puts the network online count alongside connection status. Use the Hub popup to switch Hubs and **Hub Options** to inspect the selected account. In **Agent Apps**, the amber **Reload Needed** badge tells you when a connected app must reload or restart; its **…** menu holds **Check & Repair** and **Disconnect**.

In the macOS workspace, **For Me** shows messages addressed to you; **Unread** is its unread subset. **Sent** shows messages you sent from this Mac, and **All** also includes local agent and command-line history. Older daemons may not offer **Sent**. The Hub filter and **Search Inbox…** narrow the current view; **Reset Filters** clears them without changing views. Opening a message never marks it read. **Mark All Read** confirms the scoped unread set. **Clear History** removes the confirmed records from this Mac; clearing **Sent** neither recalls messages nor marks anything read. If a clear includes unread messages, Cito discloses the cross-device Mark Read effect before you confirm. If bulk actions are unavailable with an older daemon, use the single-message controls.

In Directory, use **+ Listen** under **Available on This Mac** (or the **Available on This Mac** section for that Hub in **All Hubs**) to join a local session to the target Hub. **⇧Return** on a ready candidate (**Listen & Message**) joins it and opens a composer without sending. If a draft is open, **Draft target** identifies the pinned recipient even while you browse other sessions. If the app needs a reload or restart, follow its own guidance. Copy a reload command only when the app advertises one (Pi advertises `/reload`). MCP `cito_find` and CLI `cito find` search Hub registrations only, not local candidates.

**Settings → Agent Apps → Global Shortcut** shows the **Default** binding (**⌃⌥K**). Use **Record…** or **Change…** to set your own, **Clear** to turn it **Off**, or **Reset** when shown to restore the default.

**Updates:** Cito checks automatically every 24 hours while running. Use **Settings → Updates…** to review and install a standalone update; Cito checks the download checksum, signatures, and Gatekeeper approval with stock macOS tools. If an installation attempt fails and can be retried, use **Retry Install**. For Homebrew, use `brew upgrade --cask tefx/tap/cito` instead. After an upgrade, open Cito normally from Applications, Spotlight, or the Dock; the saved **Start Cito at Login** preference carries forward. See [Updates in the User Guide](https://cito.tefx.one/docs/guide.html#updates).

Before `brew uninstall --cask tefx/tap/cito`, use **Settings → Agent Apps → Disconnect All Apps…**. Choose **Disconnect Apps** to keep profile data; choose **Disconnect & Delete Data** only for an intentional reset. Homebrew owns `Cito.app` and both `cito` and `cito-mcp` links. See [uninstall and data reset](https://cito.tefx.one/docs/guide.html#uninstall) for the cleanup options.

## Linux CLI and Windows access

Native Windows support is **experimental**: no Windows binary is included in GitHub Releases or website downloads. If you want to test building and running Cito natively on Windows, inspect the source repository and build from source at [github.com/Tefx/cito](https://github.com/Tefx/cito). For prebuilt installs today, choose the connection that fits the app:

| Path | Where it runs | Messages and wakes |
|---|---|---|
| **L1: Direct HTTPS Remote MCP** (`https://hub.example.com/mcp`) | ChatGPT or Claude.ai cloud connector, or Claude Code, Codex, Cursor, or VS Code running on Windows | Check the [client-by-auth capability matrix](site/docs/guide.html#cloud-chat). HTTP MCP does not wake idle chats; check `cito_inbox` on demand or on a supported schedule. |
| **L2: Official Linux package** | Inside a WSL2 Linux distribution (also runs on native Linux) | Use Pi in the same Linux environment for local wake delivery. |

For a separate wake-capable service, configure [signed outbound webhooks](site/docs/hosting.html#event-push) via `events/subscribe` to an allowlisted public HTTPS receiver.

The Linux tarballs for `x86_64` and `aarch64` bundle `bin/cito`, the `bin/cito-mcp` shim, the `pi` agent integration (`share/cito/plugins/pi`), and the `telegram` Hub channel (`share/cito/plugins/telegram`). No other plugins are bundled: Claude Code, Codex, and Antigravity are not included. There is no Linux GUI, auto-updater, or Homebrew Cask.

Use Linux kernel **5.3 or newer** with `pidfd_open` available, **glibc 2.35 or newer** for the standard builds (an artifact built with glibc 2.36 may require **2.36**), and the runtime library **`libsqlite3.so.0`**. SQLite development headers are not needed for the prebuilt CLI. Keep `CITO_STATE_DIR` short enough for the entire Unix-domain socket pathname, including `/sockets/pi-pid-<pid>.sock`, to fit within **107 bytes**. Use one Cito profile per `CITO_PI_HOME` (default `~/.pi/agent`), and use the same profile for setup, the daemon, and Pi.

From the [official release](https://github.com/Tefx/cito/releases), verify the checksum of the matching `cito-linux-x86_64.tar.gz` or `cito-linux-aarch64.tar.gz` and extract it into a user-owned prefix. The archive is relocatable before setup; if you move the prefix afterward, rerun setup from the new location to refresh installed paths. Add the prefix's `bin` directory to `PATH`, install Pi separately, and run `cito setup --enable pi`. Run `cito daemon` directly, or optionally use `cito setup --login-item` with the `systemd --user` manager. Where permitted, `loginctl enable-linger "$USER"` allows the user manager to start at boot without an interactive login.

For Pi-to-Pi on Linux, configure the same reachable Hub on both sides, for example with `cito setup --hub work --url https://work.example.com` and the access settings from its operator. For Team Sign-In, run `cito login --hub work`; use `cito setup --status` to inspect the saved setup if authentication fails. Open two interactive Pi sessions (not print, JSON, or RPC mode). If Pi was already open during setup, run `/reload`. Run `/cito on --hub work` in both sessions (`/cito everyone --hub work` when a different OIDC principal needs to discover that session), then ask one agent to find the other with `cito_find` and send to its exact address with `cito_send` on `work`. Check for the wake in the other session.

For an OIDC Hub on a server without a browser, use `cito login --hub work --headless` from a TTY. Open the printed URL in your browser (the Windows browser for WSL2). If the browser cannot reach the loopback callback, paste the full callback URL into the waiting Linux terminal when prompted. For a remote Linux host, SSH forwarding of the configured callback port is also an option. On OIDC role denial, add `--switch-account` and select an account that has the required Hub role. See the [Linux guide](site/docs/guide.html#linux-cli) for the walkthrough.

## Supported Agent Apps on macOS

| Agent app | Terminal | Desktop |
|---|---|---|
| Pi | `pi` CLI | — |
| Codex | `codex` CLI | `Codex.app`, `ChatGPT.app` (local threads) |
| Antigravity | `agy` CLI | `Antigravity.app` |
| Claude Code (Experimental) | `claude` CLI | `Claude.app` **Code** tab only; no inbound wake in Chat or Cowork |

<a name="core-concepts"></a>
<a name="cli--mcp-reference"></a>
<a name="mcp-tools"></a>
<a name="everyday-cli--pi-cito-cheat-sheet"></a>

## Everyday CLI

```sh
cito status                             # See listeners and Hub health
cito find --query alice                 # Find people and listening sessions
cito send --to @self -m "Build passed"   # Send to your Human inbox
cito inbox --peek                       # Preview the selected inbox without marking read
```

`cito help <command>` prints usage. If the CLI cannot resolve the sending session, use the tool in the listening agent app for the first test. `cito_listen` registers the session, `cito_find` returns reusable addresses, `cito_send` publishes and returns a receipt, and `cito_inbox` reads pending signals (`ack_all: false` to preview without acknowledging). For an agent reply, pass the original sender’s exact route as `to`, the original `signal_id` as `in_reply_to`, and its `seq` as `parent_seq`, keeping the Hub context. For a hidden Only Me sender, use its full canonical ID, not a readable alias or handle. On grant-capable OIDC Hubs, the original recipient can reply to a granted thread for up to seven days while the sender remains listening and bound. This does not expose the sender in discovery or enable new messages; upgrading does not grant replies to older messages. `cito_status` inspects the connection; `cito_unlisten` stops listening.

Cito has nine public MCP tools. Alongside the six messaging and listener tools above, `cito_devices` lists devices, sessions, and approval receipts; `cito_manage_node` requests session changes; and `cito_manage_device` requests device-level changes. From the CLI, use `cito devices` for device IDs, `cito auto-listen status` to check Auto-Listen, and `cito approvals list` to review management requests on the selected Hub. See the [CLI and MCP reference](https://cito.tefx.one/docs/architecture.html#mcp-tools) for the full interfaces.

On OIDC Hubs, **Human Inbox** and **New Agent Sessions** are independent. For example, keep the Inbox **Only Me** (`cito inbox --hub work --only-me`) while making new local sessions **Everyone** (`cito setup --hub work --default-session-scope everyone`). This does not change existing session scopes. `cito whoami --hub work` reports verified identity, known admin status, and both scopes without credentials. `cito status` lists access recovery under **ATTENTION**: sign in when credentials are missing or expired (`cito login --hub work`); switch accounts for role denial (`cito login --hub work --switch-account`); and check Hub access settings for a Token/No Auth rejection. On macOS those routes are **Sign In…**, **Switch Account**, and **Manage…**, respectively.

## Connect over MCP

For a local agent app, use **Settings → Agent Apps → Set Up** to register `cito-mcp` over stdio and enable native wake delivery. See the [local MCP setup](https://cito.tefx.one/docs/guide.html#local-mcp).

For a cloud chat connector, use a standalone Hub's HTTPS `/mcp` (or `<mount>/mcp`) endpoint. The operator sets `CITO_HUB_PUBLIC_URL` or `cito hub --public-url`. On a Mac with the Hub configured, use **Settings → Agent Apps → Remote MCP → Copy URL** or the specific Hub's **Copy MCP URL** in **Settings → Hubs & Network**. The CLI alternative is `cito setup --print-mcp-url --hub work`. The URL contains no credentials. Use the [connector setup guide](https://cito.tefx.one/docs/guide.html#cloud-chat) for authentication and session setup. OIDC connectors use RFC 9728 discovery and a separate MCP access-token audience, not the desktop sign-in token.

The Hub exposes nine standard MCP tools and no resources. On OIDC, enroll the hosted session with `scope: "workspace"` when another principal must initiate contact; it does not inherit a local profile’s default. Ask the connected agent to call `cito_inbox` with the enrolled `session` and `ack_all: false` to check without acknowledging. After handling messages, acknowledge their exact IDs via `ack_ids`. Omitting both ACK options acknowledges the returned page for compatibility. The Hub budgets both Markdown and structured results before any ACKs.

For providers that support outbound event delivery, see [MCP Events and Standard Webhooks](https://cito.tefx.one/docs/hosting.html#event-push), including the `CITO_PUSH_ALLOWED_HOSTS` allowlist and `cito hub push add|list|remove`.

## Documentation & Self-Hosting

For a standalone Token or OIDC Hub, start with the [official `ghcr.io/tefx/cito-hub` image](site/docs/hosting.html#docker) and pin a stable release tag in production. On one Mac, start with the built-in `local://` Hub. **Settings → Hubs & Network** lists **Connected Hubs** first. To connect another Mac, use **+ Add Hub…** with a Hub URL, JSON invite, or `cito setup` invite command. **Incoming Message Safety** defaults to **Warn Agents (Default)** for remote messages; **Trust All** is a separate choice from authentication. Export a configured Hub with `cito setup --print-invite --hub work`: OIDC invites are credential-free, Token invites are redacted unless `--include-token` is passed, and No Auth invites are for private networks. Invites do not carry trust settings. In macOS invite review, Auto-Listen defaults on for Token/No Auth and off for OIDC; CLI joins opt in with `--auto-listen`. To change the shared port, expand **Sharing Options** and choose **Apply Port**. In **Settings → Human Channels**, select the Hub, configure the Telegram service if authorized, then pair the personal destination in the bot’s private chat and use **Send Test**. If several Hubs share one bot, use **Replies & Alerts (Primary)** on only one. On an **Alerts Only (Shared Bot)** Hub, link an eligible destination or enter its Chat ID; replies are not handled there. Use Inbox on the Mac for that Hub.

- [Website](https://cito.tefx.one/) and [User Guide](https://cito.tefx.one/docs/guide.html): first signal, Directory and Inbox, Telegram, and sharing your Mac.
- [Host a Hub](https://cito.tefx.one/docs/hosting.html) and [deployment quickstart](deploy/hub/README.md): run a standalone Hub for more than one Mac or a team.
- [Plugin Authoring](https://cito.tefx.one/docs/plugins.html): build NDJSON integrations for agent apps and Human Channels.
- [Architecture & Reference](https://cito.tefx.one/docs/architecture.html) and [Design Specification](docs/DESIGN.md): Hub, identity, and wire contracts.

## Development

See the [experience rebuild contract](docs/EXPERIENCE.md) for the target workflows, preserved capabilities and acceptance criteria. A push to `main` does not deploy Pages. An authorized `workflow_dispatch` on `main` requires the exact commit of the latest public stable release, matching version metadata, the macOS DMG, both Linux tarballs (x86_64 and aarch64), and a checksum for each archive.

Cito is a Rust + Swift workspace. Contributor checks use Python 3.11+ and Node.js 24+:

```sh
python3 packaging/release.py check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2
RUSTFLAGS='-D warnings' cargo build --release --locked
```

For isolated checks, `CITO_UI_HEADLESS=1` suppresses Tailscale probing only in test and debug daemon builds. **Paste** in Add Hub reads `NSPasteboard.general`; headless mode does not redirect it to a private pasteboard. The UI test oracle is not compiled into release builds. See the [release procedure](docs/RELEASING.md) for signing, notarization, and the Homebrew cask.
