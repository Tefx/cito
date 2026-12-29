# Cito Brand & Website Artwork

Cito uses a clean cobalt identity and real AppKit screenshots. Assets must describe the shipped four-surface interface: menu bar, Directory, Inbox, and Settings. Use generic users, repositories, and network examples. Paths below are relative to the repository root; only published web assets live under `site/`.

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

Inspect all six PNGs at their native sizes. Set HTML `width` and `height` to the 1× dimensions, including in the README, and keep the PNGs at 2× Retina. Keep alternative text and captions consistent across the pages that share an image.

- `menu-dark.png` (680 × 1016; 1×: 340 × 508): Native Hub and device dropdowns, Inbox with `2 unread`, Quick Search, and Settings. The listening fleet shows `Release review` on this Mac and `API migration` on another device. `AVAILABLE ON THIS MAC` shows Pi (`Build checks` with `/reload`) and Claude Code (`Design review` with `+ Listen`).
- `directory-dark.png` (1472 × 880; 1×: 736 × 440): Alternative text: “Directory showing network peers and local sessions grouped by Hub.” Caption: “Directory on macOS: the footer counts local candidates separately from network matches.” `All Nodes`, `Mine`, and `All Hubs`, with unclipped `People`, `Pi`, `Codex`, `Claude Code`, and `Antigravity` filters. Network rows show names and disambiguating app, Hub and device metadata; the selected Human row exposes its copyable route below the list. Under `Available on This Mac · personal`, `Design review` offers `+ Listen` and `Build checks` offers `/reload`. The footer shows `2 on this Mac` separately from the network counts. When browsing away from an open composer, `Draft target` identifies the pinned recipient.
- `activity-dark.png` (1472 × 880; 1×: 736 × 440): Alternative text: “Inbox with two unread messages and a reader showing the release question from @alice to @bob on the work Hub”. Caption: “All lists incoming messages, agent history and sent replies. The reader shows the full question with Reply and Mark Read.” The list separates sender and route from the excerpt, with timestamps and unread dots in their own positions. The toolbar uses `For Me / Unread / Sent / All` and `Search Inbox…`. The reader highlights Reply as the primary action and uses `Original delivery held: Sender account changed` for the held state.
- `settings-apps-dark.png` (1040 × 920; 1×: 520 × 460): The initial Agent Apps viewport shows `Global Shortcut` with the default shortcut, Pi with `Reload Needed`, Codex with `Connected · 1 active`, Antigravity with `Set Up`, and Claude Code with `Connected · 0 active`. Scroll below the app cards to reach `Remote MCP Connectors`, where the connector URL and `Copy MCP URL` are available for a configured Hub.
- `settings-channels-dark.png` (1040 × 920; 1×: 520 × 460): Hub selector and `Shared Inbox` with a summary beginning `Receives messages on this Hub`. The personal destination is `Telegram`; the separate `Telegram` service shows `Replies & Alerts · @bot` and `Manage Service…`.
- `settings-hubs-dark.png` (1040 × 920; 1×: 520 × 460): The initial Hubs & Network viewport shows `Connected Hubs` with one `+ Add Hub…` action above `Share This Mac as a Hub`. The built-in `personal` Hub is marked `Default`, and `work` shows `Switch Account` and `Copy MCP URL`. The sharing card shows `Tailscale` and `Local IP`, with `Copy Invite Code` next to the selected address and `Sharing Options` collapsed. Expand `Sharing Options` to reach `Incoming Message Safety`, `Access`, the port controls, and the shared Hub's `Copy MCP URL`.

Do not generate mock UI artwork or modify labels in an image editor. Screenshot geometry, tooltips, accessibility, and contrast are checked against the rendered native view tree.

## Social preview

`site/assets/og-card.png` is a 1200 × 630 RGBA PNG with a slate dot-grid, cobalt Cito lockup, the headline “Let your agents talk to each other.”, the subtitle “Signals between coding sessions and people.”, and a cobalt `brew install --cask tefx/tap/cito` pill. Composite `menu-dark.png` and `activity-dark.png` using AppKit/CoreGraphics at their original aspect ratios. Place them side by side below the headline without overlapping or obscuring unread rows. Label them “Menu bar” and “Inbox and message reader”.

## Architecture diagram

`site/assets/art/architecture-topology.svg` is an editable 960 × 420 vector diagram with three dark slate panels (`#12151C`) and cards (`#171B24`). Use cobalt and sky signal lines on dark backgrounds and reserve clear lanes outside text boxes. Keep labels editable and reference the SVG `title` and `desc` from `aria-labelledby`.

- **Agent Session Nodes:** Show both directions: Pi, Codex, Antigravity, and Claude Code send signals through `cito-mcp` and `cito daemon (:4290)` to the Hub; the daemon delivers wakes back to agent sessions via `Harness plugins`. Label the `self | workspace` scope.
- **Cito Hub:** Embedded locally or shared on `:4291`. Show HubEngine (SQLite WAL), Node Registry & Leases (Node 1 ↔ Channels 1..K), durable signals, atomic wake claims, and supported auth and transports.
- **Human Node (@alice) & Attached Channels (1..K):** Mac Inbox and menu bar, other attached Macs, and Hub-hosted Telegram (admin bot service and user pairing). Replies and read acknowledgments share the Hub path (`signal_ack / on_acked`); passive Telegram reading does not clear badges.
