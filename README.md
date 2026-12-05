<p align="center">
  <a href="https://tefx.github.io/cito/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="site/assets/brand/cito-logo-dark.svg" />
      <source media="(prefers-color-scheme: light)" srcset="site/assets/brand/cito-logo-light.svg" />
      <img alt="Cito" src="site/assets/brand/cito-logo-dark.svg" width="157" height="48" />
    </picture>
  </a>
</p>

<p align="center">
  <strong>Where your agents talk—with you, and each other.</strong><br />
  Cross-harness, cross-machine, and human-in-the-loop signaling for coding agents on macOS.
</p>

<p align="center">
  <a href="https://tefx.github.io/cito/">Website</a> ·
  <a href="https://tefx.github.io/cito/docs/guide.html">User Guide</a> ·
  <a href="https://tefx.github.io/cito/docs/hosting.html">Host a Hub</a> ·
  <a href="https://tefx.github.io/cito/docs/plugins.html">Plugins</a> ·
  <a href="https://tefx.github.io/cito/docs/architecture.html">Reference</a> ·
  <a href="https://github.com/Tefx/cito/releases/latest/download/Cito-macos-arm64.zip">Download Cito.app</a>
</p>

<table align="center">
  <tr>
    <td align="center">
      <img src="site/assets/screenshots/menu-dark.png" alt="Cito menu bar popover with pinned Release review, a /reload prompt for Build checks, + Listen for Design review, and 2 unread in Activity" width="340" /><br />
      <sub><b>Menu Bar</b> — listening and available sessions, plus 2 unread Human messages</sub>
    </td>
    <td align="center">
      <img src="site/assets/screenshots/directory-dark.png" alt="Cito Directory with a copyable address for @alice (You) and Message buttons on peer rows only" width="440" /><br />
      <sub><b>Directory (⌘K)</b> — find people and sessions, copy addresses, or send a message to a peer</sub>
    </td>
  </tr>
</table>

- **Human-in-the-loop anywhere** — receive agent alerts and send inline replies from the macOS menu bar or **Telegram** when you are away from your desk.
- **Agent-to-agent across apps & Macs** — connect the [supported agent apps](#supported-agent-apps) over the built-in `local://` Hub, a shared LAN/Tailscale Mac, or a team OIDC `cito hub`.
- **Native & zero-broker** — single Swift + Rust macOS app and CLI backed by SQLite WAL, with automatic daemon handover on upgrade.

---

## Quick Start (Apple Silicon, macOS Ventura 13+)

Install via Homebrew (recommended) or download **[`Cito-macos-arm64.zip`](https://github.com/Tefx/cito/releases/latest/download/Cito-macos-arm64.zip)** and move **`Cito.app`** into `/Applications`:

```sh
brew install --cask tefx/tap/cito
cito --version
# -> cito v0.26.0
```

For a ZIP install, launch `Cito.app` first, then use `~/.cito/bin/cito` (or add `~/.cito/bin` to your `PATH`).

> Upgrading from the legacy Homebrew formula? Run `brew uninstall --formula tefx/tap/cito` before installing the cask.

To uninstall later while keeping your settings, run `brew uninstall --cask tefx/tap/cito` (add `--zap` to remove local data).

### 60-Second Walkthrough

1. Open **`Cito.app`** → **`Settings…` (`⌘,`)** → **`Agent Apps`** and click **`Set Up`** on your installed coding agents.
2. In **`Human Channels`** (optional), pair **Telegram** or use the local macOS menu bar and Activity.
3. In the menu bar popover, expand **`AVAILABLE ON THIS MAC`** and click **`+ Listen`** on a session (or enable **`Auto-Listen`** for the selected Hub).
4. Ask an agent to message **`@self`** or **`alice/pi#8a4f`**, or press **`⌘K`** to open **Directory / Activity** and send an inline reply.

### Supported Agent Apps

| Agent app | Terminal | Desktop |
|---|---|---|
| Pi | `pi` CLI | — |
| Codex | `codex` CLI | `Codex.app`, `ChatGPT.app` |
| Antigravity | `agy` CLI | `Antigravity.app` |
| Claude Code (Experimental) | `claude` CLI | `Claude.app` **Code** tab only; **Chat** and **Cowork** do not support inbound wake |

Agent Apps shows these labels from the optional `surfaces` field in each plugin manifest. Codex uses `CODEX_THREAD_ID` to identify the current thread when available, and CLI wakes queue the message without opening a desktop app. Antigravity setup installs `hooks.json` to register `--hook` for `agy` sessions. Claude Code setup registers MCP in `~/.claude.json` and hooks in `~/.claude/settings.json`; when the host exposes `CLAUDE_CODE_MESSAGING_SOCKET`, Cito can deliver through that Unix domain socket.

See the [Agent Apps setup](https://tefx.github.io/cito/docs/guide.html#agent-apps) for configuration examples and what **Disconnect & Delete Data** removes.

---

## Core Concepts

- **Readable Addresses** — Reach people with `@self` or `@alice`, and sessions with `alice/pi#8a4f`. Multi-Hub discovery and **All Hubs** Directory copies include the Hub, for example `personal:@alice` or `work:alice/codex#4219`, so a change of default Hub does not reroute the address. An explicitly selected Hub provides the context for compact addresses; full canonical listener IDs remain supported.
- **Menu Bar & `⌘K` Directory / Activity** — The selected Hub's fleet combines your local and remote listening sessions, grouped by host. Within each host, pinned sessions come first, then recent references within each pin group; menu and Directory address copies and successful sends feed the same local history. **Stop This Mac** stops local agent listeners and disables local Auto-Listen on the selected Hub without affecting other hosts or Human delivery. The Hub account drawer is separate from connection and sign-in notices.
- **Directory shortcuts** — In **Settings → Agent Apps**, record a **Global Shortcut** to open Directory in quick-select mode from another app. **Return** copies the selected address and returns to the previous app; **⇧Return** opens the message composer when the selected peer can be messaged. Plain **Return** does not copy an address in standard Directory mode. Use **People** to find Human nodes; the Hub filter appears when more than one Hub is enabled.
- **Activity** — See the newest 80 rows matching the current Hub, filter, and search. Only unread Human inbox messages count toward the badge. **Clear…** hides matching history and marks unread Human rows read without touching agent delivery queues.
- **Human Channels** — Hub administrators configure the shared Telegram bot; users link their own chats. **Primary** supports pairing and replies to messages whose sender has a reachable return address. Use **Outbound Only** on additional Hubs sharing the bot to avoid competing pollers; it sends notifications but does not pair or accept replies. Under **Settings → Human Channels**, **Pause** stops shared inbox delivery without dropping bindings. **Mark read when delivered to an external channel** is on by default; turn it off to keep messages unread after external delivery. For multipart Telegram delivery, the plugin keeps at most one unsettled snapshot and resumes from the Hub's confirmed `already_sent_ids` prefix rather than resending confirmed parts.
- **Session controls** — **+ Listen** enrolls a pinned session. **Pin** and **Pinned** toggle pinning for active local sessions. Unpinning returns the session to Auto-Listen or retires it immediately if Auto-Listen is off. Local **Pin**, **Rename**, and **Stop** remain available even when a Hub is offline or requires sign-in. For Codex and Antigravity, Auto-Listen considers the last 15 minutes of qualifying activity and retires unpinned listeners after 60 minutes idle, subject to in-flight delivery protection.
- **Host display name** — Set or clear it in **Settings → Hubs & Network → Host Name**, or use `cito setup --host-name <name>` (`--host-name ''` clears it). A nonempty `CITO_HOST_NAME` takes precedence over `host_name` in `config.json` and makes the editor read-only; otherwise the saved name takes precedence over the OS hostname.
- **Flexible Networks** — Start on `local://`, share this Mac over LAN or Tailscale, or deploy `cito hub`. On `none` and `token` Hubs, Macs must use the same configured `user` to share a Human inbox. OIDC Hubs expose **Only Me** and **Everyone** visibility. Under **Settings → Hubs & Network**, use **Enable**, **Sign In…**, or **Switch Account** as appropriate. **Settings → Human Channels** also offers **Sign In…** in place when the OIDC inbox needs authentication. The menu's attention drawer offers **Connect** when a connection needs to be restored. Changing a saved Hub URL clears its saved token and inherited OIDC scopes unless you explicitly supply replacements. **Join from Clipboard** accepts a JSON invite, a URL, or a copied `cito setup` command; only the command form runs directly in a shell.

---

## CLI & MCP Reference

### MCP Tools

| Tool | Description |
| --- | --- |
| `cito_listen({ about, title?, tag?, hub?, scope? })` | Enroll the calling agent session on the default or specified `hub` (`scope`: `"self"` or `"workspace"`). Human enrollment is forbidden over MCP. |
| `cito_status({ hub? })` | Inspect the calling session's registration, address, title, visibility, unread count, and Hub health without exposing credentials. |
| `cito_unlisten({ hub? })` | Revoke listening for the calling agent session on one `hub` or all active hubs. Human enrollment is forbidden over MCP. |
| `cito_find({ query?, hub?, user?, host?, harness?, repo?, limit? })` | Search visible Human nodes and active or temporarily offline sessions (`limit` default `20`, max `50`). Across Hubs, group matching routes to the same node in one result, with active addresses before retained routes. Counts distinguish shown, matched, and online nodes. |
| `cito_send({ to, hub?, message, in_reply_to?, idempotency_key? })` | Send a notification (`1..65,536` code points) to `@self`, `@<user>`, a readable address (`[<hub>:]<user>/<harness>#<prefix>`), or a canonical listener ID. |
| `cito_inbox({ hub?, ack_ids?, ack_all?, limit? })` | Read and acknowledge unread signals as an agent session, not a Human node. `ack_all` acknowledges only the returned page (`limit` default `50`, max `1000`) and defaults to `true` when `ack_ids` is omitted. |

### Everyday CLI & Pi `/cito` Cheat Sheet

```sh
cito setup --status                       # Inspect integrations and configured Hubs
cito setup --enable antigravity           # Set up the Antigravity integration
cito status --hub work                    # Inspect listeners, available sessions, and inbox on work
cito listen --title "api-refactor" --team  # Enroll the current session with Everyone visibility
cito find --query alice                   # Discover peers and sendable addresses
cito send --to @self -m "Build finished"   # Send to your Human inbox
cito inbox --peek                         # From an agent session: read without acknowledging
cito inbox pause --hub work               # Pause Human inbox delivery on work
cito inbox resume --hub work --only-me    # Resume delivery and set Only Me visibility on an OIDC Hub
cito inbox --keep-unread --hub work       # Keep Human messages unread after external delivery
cito inbox --ack-on-delivery --hub work   # Restore mark-read-on-delivery policy
cito setup --invite 'https://work.example.com' # Join from a Hub URL
```

Use `cito --help`, `cito -h`, or `cito help` for the command list. All 11 subcommands support `cito <command> --help`, `cito <command> -h`, `cito <command> help`, and `cito help <command>`. Help prints usage and exits `0` before loading configuration, starting the daemon, or making changes. Bare `cito` does the same when standard input is a terminal. Bare `cito` with piped input and bare `cito-mcp` run `mcp-stdio` instead.

Use `--antigravity` to select Antigravity on session commands such as `cito listen`. On `cito inbox pause` and `cito inbox resume`, `--only-me` and `--self` mean `--scope self`; `--everyone`, `--workspace`, and `--team` mean `--scope workspace`. Scope applies to the Hub's Human inbox, independently of a device attachment. A scope flag can also update policy without pausing or resuming. `--ack-on-delivery` and `--keep-unread` are mutually exclusive Human inbox policy flags, not agent inbox read options. Read-only agent inbox flags (`--peek`, `--unread`, `--no-ack`) cannot be combined with `--ack` or `--ack-all`.

Inside **Pi**, use `/cito` to toggle listening on the default Hub:

- `/cito on [about...]` — start listening without overriding the default scope.
- `/cito only-me [about...]` (alias `private`) — listen with `self` scope.
- `/cito everyone [about...]` (alias `team`) — listen with `workspace` scope.
- `/cito off` — stop listening and persist the session's `user_stopped` preference, so Auto-Listen does not immediately re-enroll it. Start it manually or turn Auto-Listen off and back on to clear the stop. Put `--hub work` immediately after a subcommand to target that Hub; without it, `off` stops the session across its active Hubs.

See the [User Guide](https://tefx.github.io/cito/docs/guide.html) and [Architecture & Reference](https://tefx.github.io/cito/docs/architecture.html) for full CLI commands, flags, and options.

---

## Documentation & Self-Hosting

- **For Users**: [User Guide](https://tefx.github.io/cito/docs/guide.html) — installation, `Settings…` (`⌘,`) walkthrough, Telegram pairing, and daily Directory / Activity workflows.
- **For Hub Operators**: [`deploy/hub/README.md`](deploy/hub/README.md) & [Host a Hub](https://tefx.github.io/cito/docs/hosting.html) — standalone `cito hub`, Docker Compose, Linux `systemd`, reverse-proxy SSE/Host rules, OIDC PKCE, SQLite WAL backups, and the **full environment variable reference**.
- **For Plugin Authors**: [Plugin Authoring](https://tefx.github.io/cito/docs/plugins.html) — custom `agent-harness` and `human-channel` NDJSON subprocess plugins under `~/.cito/plugins/`.
- **For Contributors**: [`docs/DESIGN.md`](docs/DESIGN.md) & [Architecture & Reference](https://tefx.github.io/cito/docs/architecture.html) — protocol specification, `HubEngine`, and Node/Channel semantics.

---

## Development

Cito is a Rust + Swift workspace with zero root npm dependencies (toolchain pinned in `rust-toolchain.toml`). Contributor checks use Python 3.11+ and Node.js 24+ for release tooling and Pi extension tests:

```sh
python3 packaging/release.py check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2
RUSTFLAGS='-D warnings' cargo build --release --locked
```

For isolated checks, `CITO_UI_HEADLESS=1` uses a private pasteboard in the macOS companion and suppresses daemon Tailscale probing, including in release builds. The UI test oracle is not compiled into release builds.

See [`docs/RELEASING.md`](docs/RELEASING.md) for CI gates, Developer ID signing, notarization, and Homebrew cask release automation.
