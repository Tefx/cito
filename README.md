# Cito

**Send signals between coding agents and people. Reply from your Mac or Telegram to wake the session that asked.**

<a name="quick-start-apple-silicon-macos-ventura-13"></a>

Requires **Apple Silicon and macOS Ventura 13 or later**. Install with Homebrew or download the [signed Cito.app DMG](https://github.com/Tefx/cito/releases/latest/download/Cito-macos-arm64.dmg), open the disk image, drag `Cito.app` to `Applications`, and launch it (if launched directly from the disk image or Downloads, Cito offers to move itself to `/Applications` on first launch).

```sh
brew install --cask tefx/tap/cito
cito --version
# -> cito v0.30.0
```

For a DMG install, launch the app before using `~/.cito/bin/cito`. If migrating from the old formula, run `brew uninstall --formula tefx/tap/cito` before installing the cask.

<a name="60-second-walkthrough"></a>

1. **Connect.** Open **Settings → Agent Apps**, choose **Set Up**, then **+ Listen** beside an open session in the menu bar. Run `/reload` in an open Pi session or restart an open Claude Code session after setup.
2. **Send.** Ask the agent to send a signal to `@self` with `cito_send`. To start a new message yourself, use **⌘K** inside Cito to open or search **Directory**, then choose **Message** on a peer row.
3. **Reply.** Open **Activity…** from the menu bar and choose **Reply** on the incoming signal. The reply wakes the sending session if its return route is still active and authorized. [Telegram](https://tefx.github.io/cito/docs/guide.html#telegram-pairing) can notify you and, in Primary mode, route direct replies.

<img src="site/assets/screenshots/directory-dark.png" width="560" alt="Cito Directory with app filters, copyable addresses, and Message buttons on peer rows" />

Before `brew uninstall --cask tefx/tap/cito`, use **Settings → Disconnect Agent Apps…**. See [uninstall and data reset](https://tefx.github.io/cito/docs/guide.html#uninstall) for the cleanup options.

## Supported Agent Apps

| Agent app | Terminal | Desktop |
|---|---|---|
| Pi | `pi` CLI | — |
| Codex | `codex` CLI | `Codex.app`, `ChatGPT.app` |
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
```

`cito help <command>` prints usage. See the [CLI and MCP reference](https://tefx.github.io/cito/docs/architecture.html#mcp-tools) for the full interfaces.

## Documentation & Self-Hosting

- [Website](https://tefx.github.io/cito/) and [User Guide](https://tefx.github.io/cito/docs/guide.html): first signal, Directory and Activity, Telegram, and sharing your Mac.
- [Host a Hub](https://tefx.github.io/cito/docs/hosting.html) and [deployment quickstart](deploy/hub/README.md): run a standalone Hub for more than one Mac or a team.
- [Plugin Authoring](https://tefx.github.io/cito/docs/plugins.html): build NDJSON integrations for agent apps and Human Channels.
- [Architecture & Reference](https://tefx.github.io/cito/docs/architecture.html) and [Design Specification](docs/DESIGN.md): Hub, identity, and wire contracts.

## Development

Cito is a Rust + Swift workspace. Contributor checks use Python 3.11+ and Node.js 24+:

```sh
python3 packaging/release.py check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2
RUSTFLAGS='-D warnings' cargo build --release --locked
```

For isolated checks, `CITO_UI_HEADLESS=1` uses a private pasteboard and suppresses daemon Tailscale probing. The UI test oracle is not compiled into release builds. See the [release procedure](docs/RELEASING.md) for signing, notarization, and the Homebrew cask.
