# Cito Brand & Website Artwork

Cito uses a clean cobalt identity and real AppKit screenshots. Assets must describe the shipped four-surface interface: menu bar, Directory, Activity, and Settings. Use generic users, repositories, and network examples.

## App icon

- **Master:** `site/assets/art/app-icon-master.png`, 1024 × 1024.
- **Design:** A satin cobalt squircle with the gradient `#1B6EF3 → #0057BF → #0048A8`. Center a white open C-shaped transceiver arc and signal core, with a pale `#E0F2FE` outbound wave. Keep the mark legible at 16 pixels and its contrast at least 4.5:1 against the background. No metal bezel, screws, amber light, or text.
- **Outputs:** All ten standard macOS iconset slices (`16×16` through `512×512@2x`), compiled with `iconutil` into `bin/AppIcon.icns`; a 180 × 180 `site/apple-touch-icon.png`.
- **Production:** The current master and derivatives are generated with native CoreGraphics and AppKit, then downsampled with `sips` and compiled with `iconutil`.

## Vector identity

`site/assets/brand/cito-mark.svg`, both `cito-logo-*.svg` wordmarks, and `site/favicon.svg` use the same white C/core and pale outbound wave on cobalt. Wordmarks use plain contrasting type without stroke outlines. Keep contrast above 4.5:1 in both page themes.

## Native interface captures

From the repository root, regenerate the six v79 assets directly into `site/assets/screenshots/` with the manifest-driven `generate_site_screenshots` integration test. It captures real headless AppKit views at 2× Retina resolution:

```sh
CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER=/usr/bin/env CITO_UPDATE_SCREENSHOTS=1 \
  cargo test --offline --locked -p cito-native --test native \
  -- ui::oracle_e2e::generate_site_screenshots --test-threads=1
```

Inspect all six PNGs at their native sizes and keep HTML `width` and `height` in sync. Where the proportional stage uses `--logical-w` and `--logical-h`, those values are half the pixel dimensions.

- `menu-dark.png` (760 × 424): Personal and work Hub selectors, a pinned listening session, Available Sessions expanded to show an Antigravity conversation with `+ Listen`, and Activity with two unread items.
- `directory-dark.png` (1120 × 880): `All Nodes`, `Mine`, and `All Hubs`, with unclipped `People`, `Pi Coding Agent`, `Codex`, `Claude Code`, and `Antigravity` filters. Rows show readable addresses and `Message` buttons.
- `activity-dark.png` (1120 × 880): Unread markers, complete sender labels such as `personal · @bob (Design) → You`, and visible `Reply`, `Copy`, `Read All`, and `Clear…` controls.
- `settings-apps-dark.png` (1040 × 920): Pi Coding Agent connected with `Check & Repair`; Codex, Claude Code, and Antigravity each have `Set Up`. Claude Code alone is labeled Experimental.
- `settings-channels-dark.png` (1040 × 920): Hub selector, Hub-scoped `Inbox · @alice`, and paired Telegram with generic bot `@example_bot` and visible `Use Outbound-Only`.
- `settings-hubs-dark.png` (1040 × 920): Sharing controls and `Copy Invite Code`, plus `Join from Clipboard` and personal/work Hub rows with the personal Hub marked `Default`.

Do not generate mock UI artwork or modify labels in an image editor. Screenshot geometry, tooltips, accessibility, and contrast are checked against the rendered native view tree.

## Social preview

`site/assets/og-card.png` is 1200 × 630. Use a neutral slate dot-grid, cobalt Cito lockup, the headline “Signals that wake the right session.”, the subtitle “One inbox. Every device. Your coding apps.”, a cobalt `brew install --cask tefx/tap/cito` pill, and the labels “Menubar badge + Activity replies” and “Human ↔ Hub ↔ Agent”. Composite the current menu and Activity captures with AppKit/CoreGraphics at their original aspect ratios, and export an RGBA PNG. Stack the menu in front of the lower part of Activity without obscuring the unread rows. Keep the install command readable at social-preview scale.

## Architecture diagram

`site/assets/art/architecture-topology.svg` is an editable 960 × 420 vector diagram with three dark slate panels (`#12151C`) and cards (`#171B24`). Use cobalt and sky signal lines on dark backgrounds and reserve clear lanes outside text boxes. Keep labels editable and reference the SVG `title` and `desc` from `aria-labelledby`.

- **Agent Session Nodes:** Pi Coding Agent, Codex, Antigravity, and Claude Code converge on `cito-mcp`, then `cito daemon (:4290)` and the Hub. Label the `self | workspace` scope.
- **Cito Hub:** Embedded locally or shared on `:4291`. Show HubEngine (SQLite WAL), Node Registry & Leases (Node 1 ↔ Channels 1..K), durable signals, atomic wake claims, and supported auth and transports.
- **Human Node (@alice) & Attached Channels (1..K):** MacBook menu bar and Activity inbox, Mac Studio menu bar, and Hub-hosted Telegram (admin bot service and user pairing). Replies and read acknowledgments share the Hub path (`signal_ack / on_acked`); passive Telegram reading does not clear badges.
