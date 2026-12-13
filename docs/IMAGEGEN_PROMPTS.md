# Cito Brand & Website Artwork

Cito uses a clean cobalt identity and real AppKit screenshots. Assets must describe the shipped four-surface interface: menu bar, Directory, Activity, and Settings. Use generic users, repositories, and network examples. Paths below are relative to the repository root; only published web assets live under `site/`.

## App icon

- **Master:** `docs/assets/app-icon-master.png`, 1024 × 1024.
- **Design:** A satin cobalt squircle with the gradient `#1B6EF3 → #0057BF → #0048A8`. Center a white open C-shaped transceiver arc and signal core, with a pale `#E0F2FE` outbound wave. Keep the mark legible at 16 pixels and its contrast at least 4.5:1 against the background. No metal bezel, screws, amber light, or text.
- **Outputs:** All ten standard macOS iconset slices (`16×16` through `512×512@2x`), compiled with `iconutil` into `bin/AppIcon.icns`; a 180 × 180 `site/apple-touch-icon.png`.
- **Production:** The current master and derivatives are generated with native CoreGraphics and AppKit, then downsampled with `sips` and compiled with `iconutil`.

## Vector identity

`site/assets/brand/cito-mark.svg`, both `cito-logo-*.svg` wordmarks, and `site/favicon.svg` use the same white C/core and pale outbound wave on cobalt. Wordmarks use plain contrasting type without stroke outlines. Keep contrast above 4.5:1 in both page themes.

## Mountain relay illustration

`site/assets/art/mountain-relay.svg` uses a 640 × 480 cobalt landscape with two bright relay endpoints at separate peaks and one continuous arc between them. Keep endpoint rings and the main arc legible at phone widths. All labels and the story belong in HTML, not in the illustration. The vector is decorative; it does not carry instructions or act as a control.

## Native interface captures

From the repository root, regenerate the six assets directly into `site/assets/screenshots/` with the manifest-driven `generate_site_screenshots` integration test. It captures real headless AppKit views at 2× Retina resolution:

```sh
CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER=/usr/bin/env CITO_UPDATE_SCREENSHOTS=1 \
  cargo test --offline --locked -p cito-native --test native \
  -- ui::oracle_e2e::generate_site_screenshots --ignored --test-threads=1
```

Inspect all six PNGs at their native sizes. Set HTML `width` and `height` to the 1× dimensions, including in the README, and keep the PNGs at 2× Retina. Keep alternative text and captions consistent across the pages that share an image. If a renderer assertion stops the run, distinguish the captures actually written from the previous files; do not relabel an earlier view as the current one.

- `menu-dark.png` (680 × 1034; 1×: 340 × 517): Personal and work Hub selectors, Inbox with `2 unread`, Quick Search, and Settings. The listening fleet shows `Release review` on this Mac and `API migration` on another device. `AVAILABLE ON THIS MAC` shows Pi (`Build checks` with `/reload`) and Claude Code (`Design review` with `+ Listen`).
- `directory-dark.png` (1472 × 880; 1×: 736 × 440): Alternative text: “Directory showing network peers and local sessions grouped by Hub.” Caption: “Directory on macOS: the footer counts local candidates separately from network matches.” `All Nodes`, `Mine`, and `All Hubs`, with unclipped `People`, `Pi`, `Codex`, `Claude Code`, and `Antigravity` filters. Network rows show names and disambiguating app, Hub and device metadata; the selected Human row exposes its copyable route below the list. Under `Available on This Mac · personal`, `Design review` offers `+ Listen` and `Build checks` offers `/reload`. The footer shows `2 on this Mac` separately from the network counts.
- `activity-dark.png` (1472 × 880; 1×: 736 × 440): The retained earlier All Activity layout shows unread inbox messages, agent history and a sent reply with a quote. The current renderer stops before writing this file when the Activity fixture's list title exceeds its available width. After that check passes, use the new native reader capture and update its caption and social-card label. The Settings captures below were also retained because the renderer stops before those tabs.
- `settings-apps-dark.png` (1040 × 1304; 1×: 520 × 652): The default global shortcut and local app controls appear above `Remote MCP Connectors`, which displays `https://cito.example.com/mcp` and `Copy MCP URL`.
- `settings-channels-dark.png` (1040 × 920; 1×: 520 × 460): Hub selector, Hub-scoped `Inbox · @alice` showing `Telegram · Activity`, and paired Telegram with `@example_bot · Replies enabled`. Manage Service… is separate from the personal account controls.
- `settings-hubs-dark.png` (1040 × 1148; 1×: 520 × 574): Hubs & Network shows Tailscale and Local IP, expanded Sharing Options, and connected Hubs. Sharing Options contains Prompt Guard, access, port, and Copy MCP URL. Copy Invite Code stays next to the selected address. The built-in `personal` Hub is marked Default; `work` has its own Copy MCP URL.

Do not generate mock UI artwork or modify labels in an image editor. Screenshot geometry, tooltips, accessibility, and contrast are checked against the rendered native view tree.

## Social preview

`site/assets/og-card.png` is a 1200 × 630 RGBA PNG with a slate dot-grid, cobalt Cito lockup, the headline “Let your agents talk to each other.”, the subtitle “Signals between coding sessions and people.”, and a cobalt `brew install --cask tefx/tap/cito` pill. Composite menu and Activity using AppKit/CoreGraphics at their original aspect ratios. Place them side by side below the headline without overlapping or obscuring unread rows. The current labels are “Menubar inbox” and “Earlier Activity layout”; replace the latter after the reader capture is refreshed.

## Architecture diagram

`site/assets/art/architecture-topology.svg` is an editable 960 × 420 vector diagram with three dark slate panels (`#12151C`) and cards (`#171B24`). Use cobalt and sky signal lines on dark backgrounds and reserve clear lanes outside text boxes. Keep labels editable and reference the SVG `title` and `desc` from `aria-labelledby`.

- **Agent Session Nodes:** Show both directions: Pi, Codex, Antigravity, and Claude Code send signals through `cito-mcp` and `cito daemon (:4290)` to the Hub; the daemon delivers wakes back to agent sessions via `Harness plugins`. Label the `self | workspace` scope.
- **Cito Hub:** Embedded locally or shared on `:4291`. Show HubEngine (SQLite WAL), Node Registry & Leases (Node 1 ↔ Channels 1..K), durable signals, atomic wake claims, and supported auth and transports.
- **Human Node (@alice) & Attached Channels (1..K):** Mac Inbox and menu bar, other attached Macs, and Hub-hosted Telegram (admin bot service and user pairing). Replies and read acknowledgments share the Hub path (`signal_ack / on_acked`); passive Telegram reading does not clear badges.
