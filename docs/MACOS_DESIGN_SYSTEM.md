# Cito macOS Native Design System Specification

> This document is a supporting reference for native primitives and behavior. The [Option C UI contract](UI_CONTRACT.md) is the sole active visual and surface authority for Cito's macOS 13–27 companion (`src/macos/`). It supersedes all visual tokens, layout prescriptions and surface tables below, including those marked `[SHARP]`. Those specifications are historical, not implementation requirements. [DESIGN.md](DESIGN.md) owns architecture and wire protocols; [EXPERIENCE.md](EXPERIENCE.md) owns product journeys, state authority, and parity. Inbox uses the daemon's actual page size of 80 and displays the resulting `start–end of N` range without changing the wire.

## Scope, Substrate & Design Foundations

Cito's macOS companion runs as a **thin AppKit shell** (`src/macos/AppShell.swift`) hosting **native SwiftUI surfaces** backed by typed `@MainActor` stores (`AppStore`, `MenuStore`, `WorkspaceStore`, `SettingsStore`). Every rule in this specification operates strictly on native AppKit/SwiftUI layout, typography, semantic materials, and accessibility primitives:

- **Non-regression boundary `[SHARP]`:** Never resurrect manual `.frame` geometry layout engines, `MenuControl`, or a test-only `HeadlessOracle`. All layout changes compose native SwiftUI stacks, grids, disclosures, and AppKit windows/menus/alerts.
- **Zero integration hardcoding `[SHARP]`:** Shared primitives consume manifest-projected metadata (`display_name`, `sf_symbol`, `icon_path`, `tint`, `service_*_label`, `pairing_*`, `setup_guide`) and never branch on concrete agent or channel IDs.
- **Contract classification:**
  - `[SHARP]` — Violation breaks brand identity, WCAG contrast, destructive-action safety, lifecycle state honesty, or core interaction invariants.
  - `[FLEXIBLE]` — Shared visual intent permitting local adaptation for viewport density, platform version (macOS 13–27), or dynamic content.

### Grounding in HCI & Visual Principles

| Foundation | Design Principle Applied | Governing Rule |
|---|---|---|
| **Apple macOS HIG** | Native window chrome, semantic materials, system focus rings, stock `NSMenu`, `NSAlert` sheets, and platform control idioms. | Rules 1, 4, 5 |
| **Progressive Disclosure (Nielsen)** | Reveal configuration, protocol IDs, setup steps, and infrequent maintenance only on explicit demand; keep steady state calm. | Rules 2, 3, 6 |
| **Hick–Hyman Law** | Bound choices per decision region (`<= 1` prominent CTA, `<= 1` row quick action + `⋯`) to minimize decision latency. | Rules 3, 4 |
| **Fitts's Law** | Place primary triggers along predictable trailing edges and persistent footers; isolate destructive actions behind `Divider()` or far-end guards. | Rules 4, 5 |
| **Gestalt Principles** | Encode hierarchy via proximity (`4 / 8 / 12 / 16–20pt`), similarity (`CitoCard` / `CitoInlineRow`), and clean enclosure instead of nested chrome. | Rules 2, 5 |
| **Tufte's Data-Ink Ratio** | Maximize meaningful signal per pixel; prohibit duplicated status words, repeated addresses, idle edit fields, and decorative boxes. | Rules 2, 3, 6 |

---

## 1. Rule 1 — Brand & Ambient Signaling `[SHARP]`

Ambient signaling communicates Cito's live state across the macOS menu bar and Dock without floating popups or modal interruptions.

### 1.1 Menu Bar Brand Mark (`CitoStatusIcon`)
- **Geometry:** Custom `20 × 20pt` template vector (`NSImage.isTemplate = true`) derived from Cito's C-relay brand mark (`site/assets/brand/cito-mark.svg`): open outer C-arc, centered relay node dot, and outbound signal arc. Replaces generic system symbols (`bubble.left.and.bubble.right`) in `NSStatusBarButton`.
- **State Precedence (`.warning > .active > .idle`):**
  1. **`.warning`**: Highest priority. Active when any enabled Hub requires authentication or attention (`auth_required`, `offline` while expected) or when one or more pending Management Approvals require Human review. Renders a compact warning badge cutout at the mark's lower-right corner.
  2. **`.active`**: Active when no `.warning` condition holds and either `unread > 0` across enabled Hubs or at least one agent session is actively listening on an enabled Hub. Renders a crisp active relay dot cutout.
  3. **`.idle`**: Connected and quiet (`unread == 0`, zero active listeners, zero warnings). Renders the unadorned C-relay template glyph.
- **Cutout Compositing:** The `.warning` and `.active` indicator overlays punch a clearance halo through the base vector using `.destinationOut` before drawing the solid indicator inside the cutout. Because the image remains a template vector, macOS automatically adapts ink polarity over light, dark, vibrant, and macOS 27 Liquid Glass menu bars.

### 1.2 Unread Count, Dock Badge & Presentation Equality
- **Menu Bar Unread Counter:** Rendered beside the `20 × 20pt` mark strictly when global `unread > 0`. Uses `12pt Semibold` with `tabular-nums` (`monospacedDigit()`). Formats `1...99` verbatim and `"99+"` for `>= 100`. At `unread == 0`, omits the text completely (zero `"0"` clutter).
- **Synchronized Dock Tile Badge:** `NSApp.dockTile.badgeLabel` mirrors the exact formatted unread string (`nil` at `0`, `"1"..."99"`, or `"99+"`) whenever Cito has visible windows (`.regular` activation policy) and clears immediately when `unread` returns to `0`.
- **Derived `StatusItemPresentation`:** `AppShell` derives a pure, `Equatable` `StatusItemPresentation` struct (`iconState`, `badgeText`, `dockBadge`, `accessibilityLabel`, `tooltip`) from `AppStore` / `WorkspaceStore` / `MenuStore`. When `next == current`, `AppShell` skips `NSStatusBarButton` and `NSApp.dockTile` reassignment completely.
- **Composite Tooltip:** Summarizes independent global facts on separate concise clauses without conflating global online counts with the selected Hub's fleet count:
  - Active agents online across enabled Hubs (e.g., `"3 agents listening"`).
  - Unread Human messages across all Hubs (e.g., `"2 unread across all Hubs"`).
  - Active attention reasons (pending approvals, Hub sign-in/offline, paused inbox, detached Mac).
  - `accessibilityLabel` always exposes the exact numeric unread count even when the visual badge displays `"99+"`.

### 1.3 Cached Entity Icons (`CitoEntityIcon`)
- All four surfaces (Menu Popover, Directory/Inspector, Inbox/Reader, Settings Apps & Channels) render plugin and entity glyphs through `CitoEntityIcon`.
- `CitoEntityIcon` loads file-backed `icon_path` artwork through a process-lifetime in-memory `NSCache` keyed by canonical path (with file metadata validation on miss) — **zero** `NSImage(contentsOfFile:)` disk reads may execute inside SwiftUI `body`.
- When `icon_path` is absent or unreadable, `CitoEntityIcon` falls back deterministically to the manifest `sf_symbol` rendered in the semantic `CitoTone` derived from `tint`.

---

## 2. Rule 2 — 4-Tier Information Hierarchy & Zero-Duplication Invariant `[SHARP]`

Every row, card, header, and inspector projects information along four strict tiers so users scan identity first and inspect protocol details only when needed.

### 2.1 The Four Tiers (`T0`–`T3`)

| Tier | Purpose | Typography & Visual Form | Truncation & Disclosure |
|---|---|---|---|
| **`T0` Pre-attentive** | Immediate category or state recognition | `CitoEntityIcon` (`16–20pt`) and/or `CitoStatusPill` (dual-cue shape/dot + concise `11pt Semibold` label — never color alone). | Never truncated; fixed horizontal priority. |
| **`T1` Primary Identity** | What the entity is or what will happen | Human title, sender/destination, or Hub-derived consequence sentence (`13pt Medium/Semibold` in rows; `17pt Semibold` headers; `16pt` reader body). | Single line in dense rows (`lineLimit(1)`) with full `help()` tooltip; multi-line wrap in Inspector, Reader, and Approvals. |
| **`T2` Deduplicated Context** | Disambiguating location, time, or state | Single-line `·`-joined string (`12pt` / `11pt` secondary ink, `tabular-nums`), omitting empty or already-implied segments. | Bounded sweet-spot: `ViewThatFits` preserves `#shortID` while tail-truncating middle context; full text in tooltip and accessibility label. |
| **`T3` Technical Disclosure** | Exact protocol handles, overrides, raw text, guides | `listener_id`, `scoped_id`, `signal_id`, `seq`, OIDC issuer/client ID, manual fields, `setup_guide`, raw message body. | Hidden by default behind `DisclosureGroup`, `Details…`, or `⋯`; selectable (`textSelection(.enabled)`) when revealed. |

### 2.2 Zero-Duplication Invariant

No single row, card, header, or detail view may state the same fact twice across `T0`, `T1`, `T2`, badges, or labels:

| Forbidden Redundancy | Required Resolution |
|---|---|
| `"Connected"` in both `CitoStatusPill` and `detail` prose | Show `"Connected"` once in `CitoStatusPill`; omit redundant `"Connected"` detail text (display only additional facts such as destination identity or surfaces). |
| `@handle` / `display_label` repeated in both card title/subtitle and `detail` | Render `display_label` once in `T1`/`T2`; strip or suppress duplicate handle text from `detail`. |
| `"To: <addr>"` + `"Pinned to <addr>"` repeating `<addr>` in Composer | Keep `"To: <addr>"` on the address line; show a concise `"Pinned"` pill/caption when browsing away without repeating `<addr>`. |
| Host name repeated inside session subtitles under a device rail | Omit `host_name` from `FleetEntry` subtitles whenever the row is nested inside that device's rail (both `THIS MAC` and named remote device rails). |
| Both `To` and `Target ID` shown when `target_display_address == target_scoped_id` | Omit `Target ID` in Message Details whenever `target_scoped_id` equals `target_display_address` byte-for-byte. |
| `"Hub: work"` inside a view already scoped to `work` | Show the Hub name in row metadata only when viewing `All Hubs` with `> 1` enabled Hub. |

---

## 3. Rule 3 — Lifecycle State Machine (`S0 / S1 / S2 / S3`) `[SHARP]`

> **Core Axiom — Capability is NOT Presentation State.**
> Daemon flags such as `can_edit_personal`, `can_configure_hub`, `can_pair`, or `can_rename` express *authorization*, not whether an editor is currently open. In `S2 Healthy`, `can_edit_* == true` **never** auto-mounts text fields, pickers, or a `Save` button. Transitioning into `S1 Editing · Pairing` requires an explicit user trigger (`Edit…`, `Manage Service…`, `Change…`, `Pair…`, `Rename…`).

### 3.1 Canonical Lifecycle States

| State | Meaning | Visual Density & Action Posture |
|---|---|---|
| **`S0 Unconfigured`** | Capability exists but no active binding/configuration yet. | Calm summary + `1` prominent Primary CTA (`Connect`, `Pair…`, `Link…`, `Set Up…`) or collapsed options disclosure. |
| **`S1 Editing · Pairing`** | User explicitly initiated setup, editing, rename, or live pairing. | Focused inline form or sheet with `Save` / `Cancel` (or live pairing countdown + `Cancel Pairing`). |
| **`S2 Healthy`** | Configured, operational, and requiring no user intervention. | Compact identity row + status pill + `0` prominent buttons + `<= 1` quiet quick action + `⋯` overflow for editing/maintenance. |
| **`S3 Attention`** | Actionable failure, reload requirement, paused state, or repair need. | Semantic warning/danger `CitoStatusPill` + inline `CitoBanner` diagnostic + `1` clear recovery CTA + `⋯` retaining removal. |

### 3.2 Domain State Projections

#### Agent Apps (`AppSetupItem`)
States: `unconfigured | checking | healthy | reloadNeeded | repairNeeded`

| Projected State | Trigger Condition | Visible Presentation & Actions |
|---|---|---|
| **`checking`** | `status == "checking"` | `Checking…` pill/spinner; controls disabled; never shown as `Not connected`. |
| **`unconfigured`** (`S0`) | `configured != true` (and not `checking`/`error`/`repair_needed`) | Neutral `Not Connected` pill + single prominent `Connect` CTA. |
| **`healthy`** (`S2`) | `hasCleanInspection && needs_reload != true` | Green `Connected` pill (optional `✓ Checked` only after clean inspection), zero prominent buttons, `⋯` overflow (`Check & Repair`, `First Signal Guide`, `Divider()`, `Disconnect…`). |
| **`reloadNeeded`** (`S3`) | `needs_reload == true` | Amber `Reload Needed` pill, concise reload instruction, copyable `reload_command` (`CitoCopyableValue`), `⋯` overflow (`Check & Repair`, `First Signal Guide`, `Divider()`, `Disconnect…`). |
| **`repairNeeded`** (`S3`) | `status == "repair_needed" \|\| status == "error"` | Warning/danger pill (`Repair Needed` / `Inspection Failed`), diagnostic `CitoBanner`, prominent **`Repair`** CTA (**never** `Connect`), and `⋯` retaining `Disconnect…`. |

#### `FirstSignalGuide` (Agent Apps Onboarding)
- Dismissible single-flow onboarding card (`setup → listen → test`) shown beneath Global Shortcut only when active.
- **Auto-open once:** Opens automatically once when the user configures their first Agent App, provided the user has not already dismissed the guide. Passive refreshes never resurrect a dismissed guide.
- **Manual re-entry:** Always re-openable via any configured app's `⋯` overflow menu (`First Signal Guide`), and dismissible at any time via an explicit `Dismiss` (`×`) button.

#### Personal Channels (`ChannelSetupItem`, `scope == "user"`)
States: `unpaired | reusableAvailable | pairing | editing | connected | paused | attention`

| Projected State | Trigger Condition | Visible Presentation & Actions |
|---|---|---|
| **`reusableAvailable`** (`S0`) | `!configured && reusable_binding != nil && pairing_code == nil && !editing` | Surfaces **`Link <display_label>`** (from `<source_hub>`) as the single Primary CTA **before** manual field entry or pairing instructions. Secondary `Pair…` / `Edit Manually…` in quiet action or `⋯`. |
| **`unpaired`** (`S0`) | `!configured && reusable_binding == nil && pairing_code == nil && !editing` | Status pill `Not Paired` (never `Connected` to a non-admin on a ready gateway). Primary CTA `pairing_action_label ?? "Pair…"` when `can_pair`; manual entry behind `Edit Manually…` (never auto-mounting raw `Chat ID` + `Save`). |
| **`pairing`** (`S1`) | `pairing_code != nil` | Live expiry countdown, HTTPS launch `Link` (`pairing_open_url_label`), `CitoCopyableValue` code/command, optional `Pair Manually` disclosure (`pairing_manual_disclosure == true`), and `Cancel Pairing`. |
| **`editing`** (`S1`) | User triggered `Edit…` / `Edit Manually…` (`can_edit_personal == true`) | Mounts `user`-scoped fields, `Save`, `Send Test`, `Cancel`. Collapses back to `connected`/`paused` on confirmed save while retaining visible confirmation. |
| **`connected`** (`S2`) | `configured && enabled && warning != true && inbox_paused != true && !editing` | Compact identity row: `CitoEntityIcon`, `T1` `display_name`, `T0` `Connected` pill, `T2` `display_label` (once), `.switch` for `Enabled` (or quiet `Send Test`), and `⋯` (`Edit…`, `Send Test`, `Divider()`, `Unpair…`). Zero open fields, zero `Save`, zero pairing text. |
| **`paused`** (`S2`/`S3`) | `configured && (!enabled \|\| inbox_paused == true) && !editing` | Distinct amber/neutral pill (`Paused` vs `Inbox Paused`), `Resume` / `.switch` quick action, `⋯` (`Edit…`, `Send Test`, `Divider()`, `Unpair…`). |
| **`attention`** (`S3`) | `warning == true \|\| error_origin == "user" \|\| channelFailure != nil` | Warning/danger pill + `CitoBanner` diagnostic + recovery CTA (`Edit…` / `Send Test`) + `⋯` (`Unpair…`). |

#### Hub Services (`ChannelSetupItem`, `scope == "hub"`)
States: `unconfigured | summary | editing`

| Projected State | Trigger Condition | Visible Presentation & Actions |
|---|---|---|
| **`unconfigured`** (`S0`) | `has_hub_service != true && hub_ready != true && !editing` | If `can_configure_hub`: calm description + prominent `service_save_label ?? "Set Up Service…"` button + single collapsed `Setup Guide` disclosure (containing any `setup_guide_url` link inside it). If non-admin: collapse unavailable admin-managed services behind one calm read-only notice. |
| **`summary`** (`S2`) | `hub_ready == true && !editing` | `CitoEntityIcon`, `T1` `display_name`, `T0` `Ready` pill, committed mode pill (`Replies enabled` or `Alerts only` when `supports_outbound_only`), `T2` `service_label` (once). If `can_configure_hub`: one quiet button using **`service_change_label ?? "Manage Service…"`** + `⋯` containing `service_clear_label ?? "Clear Service…"` below `Divider()` (when `can_clear_hub`). |
| **`editing`** (`S1`) | User triggered `service_change_label` / `Set Up Service…` (`can_configure_hub == true`) | Mounts `hub`-scoped fields (masked `SecureField` with `configured_placeholder`), `Delivery Mode` selector (`Replies & Alerts (Primary)` / `Alerts Only (Shared Bot)`, with `Current:` committed label distinct from draft; plain read-only fact when `inbound_mode_env != nil`), `service_save_label ?? "Save"`, `Cancel`, and collapsed `Setup Guide` disclosure. |

#### Share This Mac (`HostHubSummary`)
States: `stopped | running | attention`

| Projected State | Trigger Condition | Visible Presentation & Actions |
|---|---|---|
| **`stopped`** (`S0`) | `!host.enabled && !host.running` | Single compact header: `Share This Mac` `.switch` (`Off`) + `Stopped` pill. **`Incoming Message Safety`, `Access`, `Port`, and `Apply Port` stay hidden inside a collapsed `> Sharing Options` disclosure.** |
| **`running`** (`S2`) | `host.running && host.error == nil && host.action_error == nil` | Header with `.switch` (`On`) + `Running · :<port>` pill; deduplicated share endpoints (Tailscale / Local IP / loopback selector when multiple exist) with `CitoCopyableValue` for Invite, MCP URL, and Access Token (only when `access == .token`); `> Sharing Options` disclosure for `Incoming Message Safety`, `Access`, and `Port` + `Apply Port`. |
| **`attention`** (`S3`) | `host.error != nil \|\| host.action_error != nil` | `CitoBanner` surfaces `action_error` (e.g., failed `Apply Port`) separately from listener health (`error`). If the listener remains running, its committed port, invite, and MCP URL stay active and copyable. |

---

## 4. Rule 4 — Action Hierarchy & Strict Button Budget `[SHARP]`

### 4.1 Prominence & Row Budgets
- **Primary CTA budget:** At most **`1`** `.borderedProminent` button per decision region (window footer, modal sheet, alert strip, or setup card). Healthy `S2` rows and summary cards may have **`0`** prominent buttons.
- **Row action budget:** At most **`1`** quiet quick action + **`⋯`** (`CitoOverflowMenu`) per list or card row.
- **Zero vertical button stacks:** Never stack two or more sibling buttons vertically inside a card or row. Place peers horizontally in `CitoActionBar` or fold secondary verbs into `⋯`.
- **Destructive isolation:** Every destructive action (`Stop`, `Stop All…`, `Disconnect…`, `Unpair…`, `Clear Service…`, `Remove…`, `Revoke All…`, `Clear History…`, `Deny`) MUST appear either:
  1. Strictly below `Divider()` inside `⋯` (`CitoOverflowMenu`), or
  2. At the far destructive end of a `CitoActionBar` / footer bar, using `role: .destructive` (and backed by a native `NSAlert` sheet when scope confirmation applies).
- **Zero `.searchFieldOutline()` misuse:** `.searchFieldOutline()` is **forbidden** on `Picker`, `Menu`, `Button` (including `Remove` and `Dismiss`), and non-search controls. Search inputs use native rounded-border styling with system focus rings and `>= 3:1` control-boundary contrast.

### 4.2 Strict Control Bijection

| Data / Interaction Type | Required Native Control | Prohibited Substitute |
|---|---|---|
| Immediate runtime boolean (`Auto`, `Share This Mac`, Hub `Enabled`, Channel `Enabled`, `Auto-Mark-Read`) | Native `.switch` (`Toggle` with `.toggleStyle(.switch)`) | Push button or mismatched checkbox |
| Form-commit boolean (`Start Cito at Login`, `Set as default Hub`) | Native `.checkbox` | `.switch` inside a submit-gated sheet |
| 2–4 mutually exclusive editable modes (`All / Mine`, `For Me / Unread / Sent / All`, editable `Only Me / Everyone`, editable `Off / Ask / Allow`) | `.segmented` `Picker` | Vertical radio stack or ungrouped buttons |
| 3+ choices or variable lists (Hubs, Devices, Types, Access modes, Delivery Mode, Incoming Message Safety) | Native pop-up `Picker` or `Menu` | Custom overlay dropdown or `.searchFieldOutline()` border |
| Read-only or unauthorized property (`Visibility` on non-OIDC Hub, env-locked `Delivery Mode`, env-overridden `Host Name`, non-pinnable `Listen Mode`) | Plain `CitoInlineRow` / `LabeledContent` fact | Disabled `.segmented` `Picker` or disabled `TextField` |

### 4.3 Stock Native `NSMenu` Policy (`M9`)
All overflow menus (`⋯`), table context menus, and Hub/device pop-up menus MUST use Apple's stock native `NSMenu` / SwiftUI `Menu`. **Never** fabricate a custom floating SwiftUI overlay menu to chase macOS 27 Liquid Glass menu-backdrop contrast. Offscreen screenshot contrast audits record tracking-menu text honestly as unsampled (`tools/README.md`) and verify native menu legibility on unlocked macOS desktops.

---

## 5. Rule 5 — Native Surface Grammar, Spatial Rhythm & Per-Surface Contracts

### 5.1 Typography, Spacing & Contrast Tokens (`CitoTokens`) `[SHARP]`

| Token Group | Values | Usage |
|---|---|---|
| **Typography (4-step scale)** | **`17pt` Semibold** (primary headings) / **`16pt` Regular** (message reader; `20pt` prominent question lead)<br>**`13pt`** Regular / Medium / Semibold (body, row titles, section headers)<br>**`12pt`** Regular (secondary metadata, subtitles; `12pt Semibold tabular-nums` menu bar unread counter)<br>**`11pt`** Regular / Semibold `tabular-nums` (status pills, counts, timestamps, compact badges) | Always apply `.monospacedDigit()` (`tabular-nums`) to counts, countdowns, versions, ports, and pagination indices. Never shrink text below `11pt` to squeeze a layout; reflow or scroll instead. |
| **Spacing (4-step scale)** | **`4pt`** intra-control / tight label-to-badge gap<br>**`8pt`** peer controls / row internal vertical gap<br>**`12pt`** between control groups / standard pane & card padding<br>**`16–20pt`** between top-level sections / Settings page outer padding (`20pt` page, `16pt` section gap) | Align sibling cards and action bars along shared leading and trailing keylines. |
| **Material & Color** | Semantic AppKit backgrounds (`windowBackgroundColor`, `.regularMaterial` with opaque fallback under `accessibilityReduceTransparency`), cobalt brand accent (`#0057BF`, [DESIGN §7.1](DESIGN.md#71-cobalt-paper-and-charcoal)), semantic `CitoTone` (`neutral`, `info`, `positive`, `warning`, `danger`). | `>= 4.5:1` contrast for normal text; `>= 3.0:1` for large text (`>= 18pt` / `14pt Bold`) and meaningful control boundaries in both Light and Dark appearances. |

### 5.2 Container Discipline (`Form(.grouped)` vs. Shared Primitives) `[SHARP]`
- **`Form(.grouped)` modal sheets only:** `Form { ... }.formStyle(.grouped)` is reserved strictly for compact, content-fitted modal sheets (`SettingsHubEditor`, `SettingsInviteReview`, `UpdateSheetView`), sized to fit their active fields with zero vacant vertical void below the final section.
- **Shared native primitives for persistent surfaces:** All three Settings tabs (`SettingsAppsView`, `SettingsChannelsView`, `SettingsHubsView`) and the Directory Inspector (`QuickSearchInspector`) compose `CitoSettingsPage`, `CitoSection`, `CitoCard`, `CitoInlineRow`, `CitoOverflowMenu`, `CitoActionBar`, `CitoCopyableValue`, `CitoBanner`, and `CitoEmptyState` inside a native `ScrollView` — eliminating `Form(.grouped)` nested-box bloat, double horizontal insets, and clipped trailing controls.

### 5.3 `AppShell` Window & Panel Geometry `[SHARP]`

| Surface | AppKit Container | Default Size (`pt`) | Min Size (`pt`) | Window Level & Breakpoints |
|---|---|---|---|---|
| **Menu Popover** | `NSPopover` (`.transient`) wrapping single `NSScrollView` | `360 × auto` (clamped to `visibleFrame.height - 28`) | `360 × 120` | Single vertical scroll owner; preserves scroll origin on rebuild. |
| **Directory / Quick Search** | `DirectoryPanel: NSPanel` | **`760 × 510`** | `320 × 240` | **`DirectoryPanel.level == .normal`**, `hidesOnDeactivate = false`; split `>= 600pt` (`44%` list / `56%` Inspector), drill-in `< 600pt`. |
| **Inbox** | `NSWindow` | **`840 × 590`** | `320 × 240` | Split `>= 720pt` (`38%` list / `62%` Reader), drill-in `< 720pt`. |
| **Settings** | `NSWindow` | **`800 × 600`** | `320 × 240` | Content-hosted preference tab bar (`Apps ⌘1`, `Channels ⌘2`, `Hubs ⌘3`), persistent `40pt` footer. |
| **Software Update** | Modal Sheet (`NSWindow` on Settings) | **`460 × 370`** | Fixed content-fitted | Content-fitted `Form(.grouped)`; yields slot if restart `NSAlert` fires. |
| **Hub Add/Edit & Join Invite** | Modal Sheet on Settings | **`480 × content-fitted`** | Content-fitted | `Form(.grouped)` sized tightly to active auth/review fields (zero empty void). |

---

### 5.4 Menu Bar & Popover (`M1–M9`)

| ID | Contract `[SHARP]` unless noted |
|---|---|
| **`M1`** | **Status Item & Dock Sync:** `20×20pt` template C-relay `CitoStatusIcon` (`.warning > .active > .idle`, `.destinationOut` cutout), `12pt Semibold tabular-nums` unread badge (`1..99+`, hidden at `0`), synchronized `NSApp.dockTile.badgeLabel`, derived `StatusItemPresentation` equality skip, and composite global tooltip. |
| **`M2`** | **Popover Header:** Hub readiness dot + `Cito` + Hub switcher (`Menu` when `> 1` enabled Hub, static label when `1`) + selected-Hub online count (`tabular-nums`) + `Hub Options` `⋯` menu (always present, including on a sole healthy built-in Hub). |
| **`M3`** | **Priority Alert Strips:** Mounted directly below header when non-empty: (1) cross-Hub pending approvals strip (count, selector if `> 1`, `Review` + destructive `Deny`, never blind approval); (2) selected-Hub attention strip (auth/offline/paused/detached with `1` recovery CTA); (3) other-Hubs attention jump strip. |
| **`M4`** | **Device Fleet Grouping & Picker:** Groups selected Hub's fleet by device. Shows native device filter picker when `>= 2` devices exist. In `All Devices`, defaults to expanded `THIS MAC` + online remotes for `<= 3` devices, and `THIS MAC` only for `>= 4`. Keeps `THIS MAC` rail visible under a remote filter, when offline, or with zero sessions. |
| **`M5`** | **Device Rail Anatomy:** Reserves fixed widths for disclosure chevron, count, status, `Auto` `.switch` (`Auto: On / Off / —`, always present on `THIS MAC`), and device `⋯` (`Filter in Quick Search…`, `Divider()`, reviewed `Stop All Sessions on <Device>…`) before truncating only the hostname with full tooltip. |
| **`M6`** | **Session Fleet Row:** Cached `CitoEntityIcon`, `T1` title (with compact pin/offline cues), `T2` deduplicated subtitle (omitting host name already on rail, preserving `#shortID`), `<= 1` quiet quick action (`Copy` with transient `Copied` state), and `⋯` (`Message…`, `Copy Address`, `Rename…`, `Pin/Unpin`, `Visibility`, `Divider()`, `Stop`). Active inline rename editor survives sibling refreshes. |
| **`M7`** | **`AVAILABLE ON THIS MAC` Section:** Collapsible disclosure below fleet; caps preview at 8 interleaved candidates; shows reload notice when selected Hub is connected; each row uses cached `CitoEntityIcon`, `T1` title, `T2` path/reload hint, and `+ Listen` (disabled when blocked). |
| **`M8`** | **Entrances & Footer:** Single vertical scroll owner (`NSScrollView`); direct entrances for `Quick Search` (`⌘K` + live global shortcut tooltip), `Inbox` (with `1..99+` badge only when `> 0` and exact accessible label), `Settings` (`⌘,`), and `Quit` (`⌘Q`). Slim update bar appears only when an update is available/staged (zero steady-state update chrome). |
| **`M9`** | **Stock Native `NSMenu`:** All `⋯` menus, submenus, and popups use native `NSMenu`; never substitute a custom fake overlay menu to alter macOS 27 Liquid Glass backdrop contrast. |

---

### 5.5 Directory, Quick Search, Inspector & Composer (`D1–D9`)

| ID | Contract `[SHARP]` unless noted |
|---|---|
| **`D1`** | **Panel & Quick-Picker Semantics:** `DirectoryPanel` (`760×510pt`, `level == .normal`, `hidesOnDeactivate = false`). Global hotkey (`⌃⌥K` / custom) opens quick picker or focuses search on an already-open panel; external quick copy closes and reactivates caller; ordinary workspace copy stays open. |
| **`D2`** | **Search & Single Filter Rail:** Clean native search field (`ProgressView` when `queryPending`) above one compact filter rail: `All \| Mine` segmented picker, Type `Menu` (`All Types`, `People`, plugins), conditional Device `Menu`, and Hub `Menu` (`All Hubs` + enabled Hubs when `> 1`). |
| **`D3`** | **Coverage & Recovery Disclosure:** Partial Hub failures or unauthenticated/offline Hubs in scope display a `CitoBanner` / collapsible coverage disclosure with recovery actions while preserving healthy results; unavailable coverage never masquerades as `"No matches"`. |
| **`D4`** | **Sectioned Results List:** **In Network** peers (`CitoEntityIcon`, `T1` title, `T2` deduplicated subtitle + `display_about` match snippet) and **Available on This Mac** candidates (`· <hub>` in All Hubs; non-actionable headers). Unified table context menu targets clicked row (pointer) or selected row (`Shift-F10`), suppressed on headers/empty areas. |
| **`D5`** | **Adaptive Split vs. Drill-In Inspector:** `>= 600pt`: side-by-side (`44%` list / `56%` independently scrollable Inspector composed from `CitoCard`/`CitoSection`/`CitoInlineRow`, never `Form(.grouped)`). `< 600pt`: drill-in Inspector with `Back to Results` restoring list focus; `⌘I`, `Inspect…`, or double-click enters inspection. |
| **`D6`** | **Peer Inspector & Capability Gating:** `T1` selectable title + on-demand `Rename` (`pencil` when `can_rename`), `CitoCopyableValue` canonical address, `Visibility` (`.segmented` **only** when `can_set_scope && supportsSessionVisibility`; otherwise plain read-only `CitoInlineRow` fact), `Listen Mode` (`Pinned` / `Automatic` + `Pin`/`Unpin` when `can_pin`), `Management` summary + `T3` disclosure (`Trusted Manager` explicit grant vs Hub policy + active grant count), and footer `CitoActionBar` (`Message… ⇧↵` only when `canMessage`, plus destructive `Stop` at far end when `can_stop`). |
| **`D7`** | **Candidate Inspector:** Shared-primitive card showing candidate title, deduplicated context, single primary CTA `Listen & Compose` (`⇧↵`) when ready, or `Reload Needed` guidance + `CitoCopyableValue` `reload_command` when `needs_reload == true` (never fabricating a send address). |
| **`D8`** | **Docked Composer & Pinned Draft:** Height-capped `ComposerField` (1–4 lines), `To: <address>` header with concise `Draft target` indicator when browsing away (never repeating `<address>` twice), IME-safe `Return` submit / `⇧↵`·`⌥↵` newline, honest status (`Sending…`, `Delivery is unconfirmed.`, `Blocked`, `Sent`), and `Cancel` + single `.borderedProminent` `Send ⌘↵` (`Check Send Status` during reconcile window; either Return in the editor or ⌘Return submits). |
| **`D9`** | **Escape Ladder & Footer Summary:** Escape resolves innermost scope first (sheet → clear focused search → cancel rename → dismiss composer/discard prompt → clear remaining search → compact Back → close panel). Footer displays concise `tabular-nums` summary (`N online · M local` / `shown of matched`) and omits controls already mounted in the split Inspector. |

---

### 5.6 Inbox, Management Approvals & Markdown Reader (`I1–I9`)

| ID | Contract `[SHARP]` unless noted |
|---|---|
| **`I1`** | **Window & Adaptive Split:** `840×590pt`; `>= 720pt` reader-priority split (`35%` list / `65%` Reader); `< 720pt` drill-in reader with `Back` restoring list selection and focus. |
| **`I2`** | **Toolbar & Dual Unread Telemetry:** `For Me \| Unread \| Sent \| All` segmented control (capability-gated `Sent`), Hub `Menu` with a compressible visible label and full accessible value, protected bulk `⋯` menu (`Mark All Read…`, `Divider()`, `Clear History…`), `Search Inbox…` field, and a global `tabular-nums` unread pill with separate scoped count in its accessible summary. One row at 720pt and above; two below, without replacing the search field. Reset Hub and Search without changing the view. |
| **`I3`** | **Management Approvals Isolation (`ApprovalsView`):** Physically separate collapsible panel above list/reader; excluded from `unread_count`, `Delete`, `Mark All Read`, and `Clear History`. Cards display Hub, `In Review` badge, single-line sanitized requester/target metadata, Hub-derived `T1` consequence, visible-only 1s countdown (`Expiring soon` high-contrast capsule `< 60s`), separate untrusted note box for `reason`, and decision bar (`Approve Once`, `Approve & Trust`, destructive `Deny`). |
| **`I4`** | **Concise Activity List:** Keyed by Hub, signal ID, sequence, and backing row direction. Use the actual sender icon and title, or `To <recipient>` for your sent messages. Discriminate duplicate recipient titles and expose the full recipient to VoiceOver. Sent metadata is `Hub · Time`. Keep the unread dot, two-line sanitized excerpt, and textual `Held` reason. |
| **`I5`** | **Reader Header & Metadata Hygiene:** `T1` sender → destination heading; `T2` Hub · source · time, then optional parent excerpt. Show held reasons as `Original delivery held:` followed by a specific reason such as `Sender account changed`. Only known Hub acceptance hints appear in Details. They describe how the Hub accepted the message, not whether anyone read it. |
| **`I6`** | **Reader Action Bar (`CitoActionBar`):** Primary `Reply` on incoming messages or `Follow Up…` on your sent messages; neither on other history. Reader, pointer menu, and `⇧F10` use the same eligibility. An unavailable Follow Up has a readable explanation, and `⇧↵` never invokes a row action while editing. Keep `Mark Read` for unread incoming messages and secondary actions in `⋯`: Copy Raw, Details, Load Original when needed, and destructive Remove. |
| **`I7`** | **Markdown & Selectable Body:** `16pt` body (`20pt` prominent question lead) via `SelectableAttributedText`; Foundation Markdown for complete bodies, literal text fallback for truncated previews (`Message preview`) or incomplete markup; `Copy` / `Copy Raw Message` always copies exact original bytes; links validated (`http`/`https`, credential-free) before opening. |
| **`I8`** | **Message Details (`T3`):** Selectable key-value rows (`Hub`, `Signal ID`, `Sequence`, `From`, `To`, `Target ID` **omitted when `target_scoped_id == target_display_address`**, `From device`, `Time`, `Parent`, `Held`) + monospaced raw original/preview body. |
| **`I9`** | **Inline Composer & Send Advisory:** Reply and Follow Up are docked below the reader and pinned to the source row, destination, and authority. Follow Up starts a new message without attaching the source as a parent. `SendAdvisory` renders as `CitoBanner` (**zero** `.searchFieldOutline()` on `Dismiss`) preserving committed receipt + maintenance warning independently of history arrival; `Window → Last Sent Message…` exposes exact copyable receipt. |

---

### 5.7 Settings — Agent Apps (`A1–A9`)

| ID | Contract `[SHARP]` unless noted |
|---|---|
| **`A1`** | **Settings Shell & Footer:** `800×600pt` window, content-hosted preference bar (`Apps ⌘1`, `Channels ⌘2`, `Hubs ⌘3`), `CitoSettingsPage` scrollable body, persistent `40pt` footer (`Start Cito at Login` checkbox, `vX.Y.Z` `tabular-nums`, `Check for Updates…`). |
| **`A2`** | **Global Shortcut Card:** First section of Agent Apps. Displays live chord (`⌃⌥K`, custom chord, or `Off`), `Record…` / `Change…` (or `Cancel Recording`), `Clear` (hidden when `Off`), and **`Restore Default` / `Reset` visible ONLY when not `.default`** (never a disabled `Restore Default` button at default). |
| **`A3`** | **Dismissible `FirstSignalGuide`:** Conditional single-flow onboarding card beneath Global Shortcut. Auto-opens once on first newly configured app if undismissed; explicit `Dismiss` (`×`); always re-openable via any configured app's `⋯` menu. |
| **`A4`** | **Agent Apps Inventory:** `CitoSection` + `CitoCard` rows in manifest `order`: cached `CitoEntityIcon`, `T1` `display_name` (+ compact `Experimental` pill if `tier == "experimental"`), `T0` `CitoStatusPill`, and `T2` deduplicated `detail`/`surfaces` (omitting empty `surfaces` and redundant `"Connected"` prose). |
| **`A5`** | **State-Projected Actions:** `checking` (spinner, disabled), `unconfigured` (prominent `Connect`), `healthy` (`0` prominent buttons; `⋯` with `Check & Repair`, `First Signal Guide`, `Divider()`, `Disconnect…`), `reloadNeeded` (amber pill + app-specific guidance + `CitoCopyableValue` only for a manifest-declared `reloadCommand` + `⋯`), `repairNeeded` (prominent **`Repair`** — never `Connect` — + `⋯` retaining `Disconnect…`). |
| **`A6`** | **Remote MCP Connectors Card:** Below app cards. Vendor-neutral `CitoCopyableValue` for credential-free MCP URL, `Choose Hub…` picker when `> 1` eligible endpoint exists (default Hub preferred; running shared Mac included if distinct), collapsible `Setup Instructions` disclosure, and `Hubs & Network` navigation when no endpoint is ready. |
| **`A7`** | **Disconnect Apps / Data Purge Modal:** Scoped modal / `NSAlert` distinguishing `Disconnect Apps` (retains local history and login preference) from `Disconnect & Delete Data` (full purge), updating primary verb to match choice and fencing concurrent `Disconnect All` submissions. |
| **`A8`** | **Inspection Continuity:** Cold `status == "checking"` displays `Checking…` without flashing `Not connected`; `✓ Checked` displays only after clean inspection; inspection failure shows `Inspection Failed` + recovery action. |
| **`A9`** | **Empty & Compact Responsiveness:** Calm `CitoEmptyState` when no apps are discovered; footer degrades `Check for Updates…` cleanly to an accessible icon button before clipping. |

---

### 5.8 Settings — Human Channels (`C1–C11`)

| ID | Contract `[SHARP]` unless noted |
|---|---|
| **`C1`** | **Pinned Hub Selector:** Shown above content when `> 1` enabled Hub exists; preserves mounted tab chrome and unrelated tab state when switching Hubs. |
| **`C2`** | **Shared Inbox Card (`Inbox · @<user>`):** `T0` status pill (`Active` / `Paused` with amber surface when paused), `T2` delivery summary starting with `Receives messages on this Hub`, `Pause Inbox` / `Resume Inbox` quick action, `Mark read when delivered to an external channel` (`Auto-Mark-Read`) `.switch`, and `Visibility` (`Only Me` / `Everyone`) shown **only** when `canSetScope` on an OIDC Hub. |
| **`C3`** | **Hub-Blocked Readiness:** When selected Hub is unauthenticated, role-denied, invalid-token, or offline, replaces cached inbox controls with `HubReadiness` status and exact recovery CTA (`Sign In…`, `Switch Account`, `Edit Hub…`, `Hub Settings…`), keeping pause/scope unavailable. |
| **`C4`** | **This Mac Attachment Card:** Distinct from Shared Inbox. Shows `Attached` / `Detached` / `Unavailable` pill, optional `cleanup_pending` note, and `Attach This Mac` or destructive `Detach This Mac…` (scoped `NSAlert`). |
| **`C5`** | **Inventory Lifecycle States:** Distinguishes `waiting` (spinner), `stale`/`error` (`CitoBanner` + `Retry`, preserving valid cache), and `current`; never presents unfetched or errored inventory as an empty account. |
| **`C6`** | **Personal Destinations Section (Before Hub Services):** Cached `CitoEntityIcon`, `T1` `display_name`, `T0` `CitoStatusPill` (`Connected` / `Paused` / `Pairing` / `Not Paired` / `Attention` — never `Connected` to a non-admin on an unpaired gateway), `T2` deduplicated `display_label`. |
| **`C7`** | **`reusable_binding` Priority (`Link` First):** When `!configured && reusable_binding != nil`, presents `Link <display_label>` (from `<source_hub>`) as the single Primary CTA before manual setup fields or pairing instructions. |
| **`C8`** | **Personal `S2 Connected` vs. `S1 Editing`:** `S2 Connected` shows compact summary + `Enabled` `.switch` + `⋯` (`Edit…`, `Send Test`, `Divider()`, `Unpair…`) with **zero** open `Chat ID` field, **zero** `Save`, and **zero** pairing instructions. Explicit `Edit…` opens `S1` (`Save`, `Send Test`, `Cancel`) and collapses on confirmed save. |
| **`C9`** | **Personal Pairing Flow (`S1`):** `pairing_action_label ?? "Pair…"` starts pairing; active pairing shows live countdown, HTTPS launch `Link` (`pairing_open_url_label`), `CitoCopyableValue` code/command, optional `Pair Manually` disclosure (`pairing_manual_disclosure`), and `Cancel Pairing`. |
| **`C10`** | **Hub Services Section (After Personal Destinations):** Unconfigured admin-only services collapse to one calm notice for non-admins. Ready services render `S2 summary` (`service_label`; e.g. `Telegram` with `Replies & Alerts · @bot` for a configured primary bot, plus a separate status pill, quiet `service_change_label ?? "Manage Service…"` button, and `⋯` with `service_clear_label ?? "Clear Service…"` below `Divider()`). Clicking `service_change_label` opens `S1 editing` (masked `SecureField` with `configured_placeholder`, `Delivery Mode` selector with `Current:` committed label or read-only fact when `inbound_mode_env != nil`, `service_save_label ?? "Save"`, `Cancel`). |
| **`C11`** | **Setup Guide Consolidation & Authority Isolation:** Manifest `setup_guide` steps and `setup_guide_url` live together inside a single collapsed `Setup Guide` disclosure (zero sibling `Open Setup Guide` button outside it). Drafts, pairing codes, and test results isolate strictly by `(hub, principal_id)`. |

---

### 5.9 Settings — Hubs & Network (`H1–H9`)

| ID | Contract `[SHARP]` unless noted |
|---|---|
| **`H1`** | **Section Ordering:** `Connected Hubs` first (one header action: `+ Add Hub…`), then `This Mac Host Name`, then `Share This Mac as a Hub`. |
| **`H2`** | **Hub Profile Card (`CitoCard`):** `T0` `CitoStatusPill` (`Connected`, `Connecting…`, neutral `Disabled`, `Offline`, or exact `HubReadiness`), `T1` Hub name + subtle `Default` tag, `T2` monospaced endpoint + account (`@user`), inline `CitoBanner` on error, `Enabled` `.switch` (disabled with tooltip on last enabled Hub), quiet `Edit…` / recovery CTA (`Sign In…` / `Switch Account`), and `⋯` (`Set as Default`, `Move Up`, `Move Down`, `Copy MCP URL` when eligible, `Divider()`, destructive `Remove…` on non-built-in Hubs). |
| **`H3`** | **Agent Management Policy & Grants:** Displays committed `Agent Management` policy (`.segmented` `Off \| Ask \| Allow` when `can_manage_trust`, else plain read-only `CitoInlineRow` fact), `Active Trusted Managers` count (`tabular-nums`), and destructive `Revoke All…` only when `active_grant_count > 0` (reporting confirmed partial progress honestly). |
| **`H4`** | **Add / Edit Hub Sheet (`SettingsHubEditor`):** Content-fitted `480pt` `Form(.grouped)` modal sheet (zero empty void). Live URL-derived name preview (requiring re-confirmation if discovery revises it), `Access` pop-up (`Automatic`, `No Auth`, `Shared Access Token`, `Team Sign-In`), native `Incoming Message Safety` pop-up (`Warn Agents (Default)` / `Trust All`, **zero** `.searchFieldOutline()`), `Agent Management` below it when editable, compact Team Sign-In discovery default with manual OIDC disclosure pinned open while dirty, and inline error preservation without clearing fields. |
| **`H5`** | **Add Hub Review:** `Invite or Hub URL` accepts a `cito setup` invite command, JSON invite, or HTTPS Hub URL. Preview parsed Hub name, endpoint and access before `Add Hub`; keep default selection, masked token notice and receiver-local safety separate. |
| **`H6`** | **This Mac Host Name Card:** Shows effective host name. When `CITO_HOST_NAME` overrides it, renders as a read-only `CitoInlineRow` fact + explanation; otherwise inline `TextField` + `Apply` (disabled until dirty; blank restores OS default). |
| **`H7`** | **Share This Mac — Stopped (`S0`) vs. Running (`S2`):** Single stable header with `Share This Mac` `.switch` and `CitoStatusPill` (`Stopped` / `Running · :<port>`). When **stopped**, `Incoming Message Safety`, `Access`, and `Port` + `Apply Port` stay collapsed behind `> Sharing Options`. When **running**, shows deduplicated endpoints (Tailscale / Local IP / loopback selector when multiple exist) with `CitoCopyableValue` for Invite, MCP URL, and Access Token (`access == .token`). |
| **`H8`** | **Sharing Options & Orthogonal Writes:** Inside `Sharing Options`, `Incoming Message Safety` (native `Picker`, zero `.searchFieldOutline()`), `Access` (`No Auth` / `Token`, native `Picker`, zero `.searchFieldOutline()`), and `Port` (`1..=65535`) + `Apply Port` write independently without clobbering unsaved port drafts. Failed `Apply Port` renders as `action_error` `CitoBanner` while keeping the live running listener's committed port, invite, and MCP URL available. |
| **`H9`** | **Cross-Tab Draft Protection:** Recovery links targeting a Hub never overwrite another Hub's unsaved form; they surface how to save or cancel the open draft first. |

---

### 5.10 Software Update Sheet (`U1–U3`)

| ID | Contract `[SHARP]` unless noted |
|---|---|
| **`U1`** | **Content-Fitted Modal Sheet:** `460 × 370pt` `Form(.grouped)` sheet attached to Settings; header (`Software Update`), installed & latest versions (`tabular-nums`), ownership explanation (`StandaloneManaged`, `HomebrewManaged`, `Unmanaged`), and validated `Release Notes` link. |
| **`U2`** | **Ownership-Gated Action & Major Jump Gate:** `StandaloneManaged` presents single prominent `Download and Install vX.Y.Z…` (or `Retry Install` + `Download Manually` link on failure) and an inline `Major Update` gate for major version jumps. `HomebrewManaged` shows `CitoCopyableValue` (`brew upgrade --cask cito`) and never offers self-replacement. `Unmanaged` hides install actions. |
| **`U3`** | **Staged Handover & Sheet Yield:** Displays progress (`Checking…`, `Downloading and installing…`, `Verifying…`, `Update staged` with 10-minute expiry window) and automatically dismisses/yields its sheet slot when `AppShell` presents the restart approval `NSAlert`. |

---

## 6. Rule 6 — Steady-State Negative Visual Assertions `[SHARP]`

For outbound Activity visual verification, run `uv run --no-project --with pillow python3 tools/capture_screenshots.py --offscreen --outbound --output-dir /path/to/signoff/screenshots`. The suite captures each key state at 840, 720, 719, and 320 pt in both appearances. Use the native tests for editor identity and focus; the backing-store gallery does not exercise native menu tracking or sheet attachment.

The following elements MUST be **strictly absent** in `S2 Healthy` (and applicable steady states). Every assertion below is a blocking acceptance check for Layer 1 Swift tests and Layer 3 WindowServer gallery reviews (`tools/README.md`).

| ID | Element That MUST Be Absent | Surface / Condition |
|---|---|---|
| **`N01`** | Manual `Chat ID` or personal destination text field | Settings → Human Channels, Personal Destination in `S2 Connected` / `S2 Paused` (unless user clicked `Edit…`). |
| **`N02`** | `Save` / `Save Destination` / `Save Service` button | Settings → Human Channels, any `S2 Healthy` personal destination or Hub service not in `S1 Editing`. |
| **`N03`** | 10-minute pairing instructions or pairing code block | Settings → Human Channels, any `S2 Connected` channel or `S0 Unpaired` channel before `Pair…` is triggered. |
| **`N04`** | Sibling `Open Setup Guide` link button outside the disclosure | Settings → Human Channels, any channel with `setup_guide_url` (must live inside collapsed `Setup Guide` disclosure). |
| **`N05`** | Duplicate `"Connected"` text or duplicate `@handle` / `display_label` | Settings → Agent Apps & Human Channels, any `S2` row/card (title, pill, and detail must each add distinct information). |
| **`N06`** | Permanent `First Signal Guide` card | Settings → Agent Apps, once dismissed or when no first-signal flow is active. |
| **`N07`** | `Connect` button on a `repair_needed` Agent App | Settings → Agent Apps, when `status == "repair_needed"` (must render `Repair`, never `Connect`). |
| **`N08`** | Disabled `Message…` button on self-owned Human / non-messageable rows | Menu Popover & Directory Inspector, on rows where `can_message == false` (e.g., self-owned Human node). |
| **`N09`** | Disabled `Restore Default` / `Reset` button on Global Shortcut | Settings → Agent Apps, when `shortcut == .default` (omit button when already default). |
| **`N10`** | Open `Incoming Message Safety`, `Access`, `Port`, or `Apply Port` controls | Settings → Hubs & Network → `Share This Mac` when `S0 Stopped` (must remain collapsed behind `> Sharing Options`). |
| **`N11`** | Vacant vertical void below the last form section | Modal sheets (`SettingsHubEditor`, `SettingsInviteReview`, `UpdateSheetView`). |
| **`N12`** | `.searchFieldOutline()` stroke on `Picker`, `Menu`, `Remove`, or `Dismiss` | All 4 surfaces (`PromptGuardPicker`, `Access` picker, `InboxReader` `Remove`, `SendAdvisory` `Dismiss`). |
| **`N13`** | Disabled `.segmented` `Picker` representing a read-only fact | Directory Inspector (`Visibility` on non-OIDC/non-owned peer) and Settings (`Delivery Mode`, `Agent Management`). |
| **`N14`** | Repeated address in `"To: <addr>"` + `"Pinned to <addr>"`, or duplicate `To` + `Target ID` when `target_display_address == target_scoped_id` | Directory/Inbox Composer (`QuickSearchComposer`) and Inbox Message Details (`InboxReader`). |
| **`N15`** | Steady-state software update row in Menu Popover | Menu Popover when no update candidate is available and no update is staged. |

---

## 7. Shared Component Contract (`v125.shared-mechanism`)

All macOS surfaces compose the 14 shared primitives below so spacing, tone, typography, icon caching, and overflow ergonomics remain uniform without duplicating per-view styling.

| Component | Role & Purpose | Core API & Variants | Accessibility & Contrast | `avoidFor` |
|---|---|---|---|---|
| **`CitoTone`** | Semantic status & emphasis enum shared by pills, banners, and icons. | `.neutral`, `.info`, `.positive`, `.warning`, `.danger` mapping to adaptive Light/Dark foreground, subtle surface fill, and border colors. | Normal text `>= 4.5:1`, icon/border `>= 3:1` in Light, Dark, and Reduce Transparency. | Encoding meaning by color alone without text or icon. |
| **`CitoTokens`** | Single source of typography, spacing, radius, and window constants. | `Font` scale (`17/16/13/12/11pt`, `20pt` question, `tabular-nums`), spacing (`4 / 8 / 12 / 16 / 20pt`), radii (`6 / 8 / 10pt`), breakpoints (`600pt`, `720pt`). | Respects system font legibility; never scales body below `11pt`. | Hardcoding ad-hoc magic padding or font sizes inside leaf views. |
| **`CitoEntityIcon`** | Cached entity/plugin icon view used across all 4 surfaces. | `init(iconPath: String?, sfSymbol: String, tint: String?, size: CGFloat = 18)`; process-lifetime `NSCache` loader + SF Symbol fallback. | Decorative inside titled rows (`accessibilityHidden(true)`); explicit label only when standalone. | Calling `NSImage(contentsOfFile:)` directly inside SwiftUI `body`. |
| **`CitoStatusPill`** | Dual-cue `T0` status capsule (dot/symbol + concise label). | `init(_ text: String, tone: CitoTone, symbol: String? = nil)`; `11pt Semibold` (`tabular-nums` when numeric). | Always pairs shape/symbol + text; `>= 4.5:1` label contrast; accessible combined element. | Repeating the same status word in adjacent subtitle prose. |
| **`CitoSettingsPage`** | Standard scrollable container for persistent Settings tabs. | `ScrollView` + `VStack(alignment: .leading, spacing: 16)` with `20pt` outer padding and optional pinned top bar (e.g., Channels Hub selector). | Preserves scroll position and focus across passive snapshots; respects system scroller style. | Modal sheets (use content-fitted `Form(.grouped)` instead). |
| **`CitoSection`** | Titled group container with optional header trailing action. | `init(_ title: String, subtitle: String? = nil, trailing: (() -> View)? = nil, content: () -> View)`; `13pt Semibold` header + `8pt` gap. | Exposes `.isHeader` trait on section title; stable reading order. | Deeply nested sub-sections inside a single `CitoCard`. |
| **`CitoCard`** | Lightweight native enclosure for one logical entity (App, Channel, Hub, Inspector block). | Adaptive surface fill + `1px` subtle `separatorColor` border (`8–10pt` radius, `12pt` internal padding); optional `CitoTone` tint (e.g., amber paused inbox). | `>= 3:1` card/control boundary contrast; opaque background under Reduce Transparency. | Stacking cards inside cards or wrapping every individual row of a `List`. |
| **`CitoInlineRow`** | Standard key-value / label-control horizontal row. | Leading `T1`/`T2` label (+ optional `CitoEntityIcon` / subtitle) + trailing value, `.switch`, `CitoStatusPill`, or `<= 1` quiet action + `⋯`. | Keeps controls keyboard-focusable and VoiceOver-grouped; graceful `ViewThatFits` wrap at compact widths. | Multi-line essays or vertical button stacks. |
| **`CitoOverflowMenu`** | Standard `⋯` (`ellipsis`) native `NSMenu` container. | `init(label: String, @ViewBuilder content: () -> Content)`; `.menuStyle(.borderlessButton)`, `.menuIndicator(.hidden)`. Destructive verbs placed below `Divider()`. | Mandatory descriptive `accessibilityLabel` & `help` (e.g., `"Actions for <name>"`); stock `NSMenu` (`M9`). | Placing the sole Primary CTA of an `S0` unconfigured card inside `⋯`. |
| **`CitoActionBar`** | Horizontal action group enforcing Rule 4 button budgets. | Trailing-aligned (or leading destructive + trailing commit) `HStack(spacing: 8)` with `<= 1` `.borderedProminent` Primary CTA and graceful narrow-width wrap. | Stable Tab order; destructive actions separated at far end with `role: .destructive`. | Vertical button stacks or multiple `.borderedProminent` peers. |
| **`CitoCopyableValue`** | Selectable monospaced credential-free value with correlated Copy feedback. | `init(label: String? = nil, value: String, copyTitle: String = "Copy", copiedTitle: String = "Copied")`; copies exact raw bytes, transient checkmark state, manual fallback on pasteboard failure. | `textSelection(.enabled)`, exact accessible value, clear failure feedback without stealing focus. | Displaying raw saved secrets or auth tokens in plaintext. |
| **`CitoBanner`** | Inline status, warning, error, or maintenance advisory bar. | `init(_ message: String, tone: CitoTone, title: String? = nil, actionTitle: String? = nil, onAction: (() -> Void)? = nil, onDismiss: (() -> Void)? = nil)`. | Dual-cue icon + text, `>= 4.5:1` contrast, zero `.searchFieldOutline()` on dismiss. The `Copy Message` context-menu action copies the whole message. Do not enable inline text selection: on macOS 27.0.1 SwiftUI can render selectable text upside down when it is inserted into a retained closed window. The upright Repair banner measured `8.08:1`. | Routine steady-state instructions or redundant `"Connected"` notices. |
| **`CitoEmptyState`** | Calm placeholder for empty lists, unconfigured scopes, or filtered zero-matches. | `init(symbol: String, title: String, detail: String? = nil, actionTitle: String? = nil, onAction: (() -> Void)? = nil)`. | Centered calm hierarchy; distinguishes no-matches from Hub-unavailable coverage (`D3`, `C5`). | Masking an authentication error or failed inventory fetch as `"No items"`. |
| **`CitoStatusIcon` / `StatusItemPresentation`** | Template vector `20×20pt` C-relay menu bar icon renderer & derived status-item view model. | `CitoStatusIcon.image(for: IconState)` (`.warning > .active > .idle`, `.destinationOut` cutout); `StatusItemPresentation: Equatable` (`iconState`, `badgeText`, `dockBadge`, `accessibilityLabel`, `tooltip`). | Template polarity adapts to all macOS 13–27 menu bars; exact numeric count in `accessibilityLabel`; equality guard prevents redundant AppKit updates. | Hardcoding RGB menu-bar ink colors or using generic SF Symbols for the app brand mark. |
