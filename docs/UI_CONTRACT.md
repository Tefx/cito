# Cito macOS UI Contract (`Option C: Calm Editorial Control Room · 100% Feature-Complete`)

- **Mode**: `redesign` (`baseline_ref`: `main @ af3e9006`, historical reference: `v0.34.1 @ a9e00617`)
- **Platform**: macOS 13–27 native SwiftUI views + thin AppKit shell (`src/macos/`). The Rust daemon adds backward-compatible companion fields for Directory coverage, local discovery, title provenance, Listen readiness, and Activity body generation. No integration-specific Swift branches or legacy manual `.frame` / `MenuControl` / `HeadlessOracle` engines.
- **Token Authority**: Native Swift code (`src/macos/CitoStatusIcon.swift` + `src/macos/CitoDesignSystem.swift`) is the single source of truth.

## 1. Visual Direction & Style Overrides
- **Aesthetic Universe — Calm Editorial Control Room (`Option C`)**: Warm architectural clarity centered on **ambient calm vs. salient human decisions**. Healthy agents recede into quiet typography; unread human messages, approvals, and Markdown responses command calm editorial space.
- **Palette & Materiality (Dark + Light, WCAG AA `>= 4.5:1`)**:
  - Surfaces: Warm Charcoal-Espresso Dark (`#171615` canvas, `#201F1D` elevated cards, `#292724` hover/inset) and Warm Paper Light (`#FAF9F6` canvas, `#FFFFFF` crisp cards, `#F2EFEA` subtle recess). Soft `10–12pt` card radii with whisper hairlines (`rgba(255,255,255,0.08)` / `rgba(0,0,0,0.08)`), zero nested card cages.
  - Semantic Tones (dual-cue with glyph/dot/text, never color alone): Cobalt Primary CTA (`#2563EB` / `#3B82F6`), Sage-Emerald Connected/Auto (`#16A34A` / `#22C55E`), Warm Amber Attention/Approval/Reload (`#D97706` / `#F59E0B`), Crimson Destructive (`#DC2626` / `#EF4444`), Muted Neutral secondary metadata.
- **Typography & Rhythm**: Native SF Pro + SF Mono (opaque copyable addresses/commands only), `tabular-nums` on all counts/timers/shortcuts. 4 steps: `18–20pt` editorial headlines/questions, `15–16pt` Markdown reading copy (`64ch` max measure, `1.55` line height), `13pt` UI rows/labels, `11–12pt` muted metadata. Rhythm: `4 / 8 / 12 / 16–20pt`.
- **User-Locked Override — Rationally Compact & Collapsible Menu Fleet (`360pt` width)**:
  - **Air between groups, efficiency inside groups**: `10pt` breathing space between rounded device cards; every device card header (`32pt`) integrates **`[▾/▸ Device · N]`** (clickable fold/unfold + `Option-Click` collapse/expand all) on the left and a quiet **`[Auto ◉]`** switch (pending or failed remote application is distinct from reported state) + device **`[⋯]`** (`Rename Device…`, `Filter in Quick Search…`, `Stop All…`) on the right (all remain usable even while folded!).
  - Use `13pt Semibold` for device headers and `13pt Regular` for session titles. Distinguish duplicate titles with About or branch; fall back to the short suffix in the projected address, never the leading bytes of a session ID.
  - Inside expanded device cards: **`38pt` inset-hairline rows** (zero per-row nested boxes), inline micro-badges ONLY when exceptional (`📌` pinned when Auto is on, `⏸` paused/offline), right-aligned icon-only `Copy` (with accessible name and tooltip) + `⋯` (`Message…`, inline `Rename…`, `Pin/Unpin`, `Visibility`, `Stop`).
- **Action & Trust Hierarchy**: `<= 1` `.borderedProminent` Primary CTA per decision region (healthy resting rows need `0`). On Approvals, single-use **`Approve Once`** is the sole primary CTA; persistent **`Approve & Trust`** is explicitly secondary; **`Deny`** sits left-separated with destructive styling. Zero `.searchFieldOutline()` on `Picker` or destructive buttons. Zero vertical button stacks.

## 2. Surface × State Projection Table (100% Feature Parity with `src/macos/*.swift`)
- **Menu Bar Icon**: AppIcon-aligned `20×20pt` template `C · )` with three separate parts at 1× and 2×. Active uses full ink without erasure; idle keeps the C at full ink and the dot and wave at 40%; warning uses the full-ink mark with a small bottom-right attention dot and a tight `1.25pt` clearance confined to that corner. Status precedence is warning, active, then idle. Keep the `12pt Semibold tabular-nums` unread count (`1..99+`), synced Dock badge, and composite tooltip. FORBIDDEN: `bubble.left.and.bubble.right`, static icon, mixing approval counts into unread.
- **Menu Popover (`360pt`)**:
  - Top header: `● Cito` + Hub picker + Hub `⋯` (`This Mac Inbox: Attached ✓`, `Pause/Resume Inbox`, `Detach This Mac…`, Auth, `Channels…`, `Hub Settings…`) + `Search` + `Settings`.
  - Collapsible warm-amber **`Needs You`** card (`0pt` height when calm; consequence + `Deny` / `Review` / primary `Approve Once`).
  - Collapsible device cards (`10pt` air between cards) with `[▾/▸ Device · N]  [Auto ◉] [⋯]` header (`32pt`, usable even when folded; `Option-Click` collapses/expands all) and `38pt` inset-hairline rows (icon-only `Copy` + `⋯` w/ inline Rename, `📌`/`⏸` micro-badges only when exceptional).
  - `Rename Device…` appears only when the Hub advertises device rename. It opens an inline editor on the device card, including This Mac and folded or zero-session devices. The editor starts with the current name and shows the reported name as its placeholder. Return saves, Escape cancels, and a blank save restores the reported name. Failed saves keep the draft and show an inline error. This Hub-scoped name is separate from `Settings → Hubs & Network → This Mac Host Name` and takes precedence in this Hub's `This Mac · <name>` header. A device may be offline and still be renamed while its Hub is reachable.
  - Collapsible `Available on This Mac` (`<= 8` preview, `/reload` amber copy pill, `+ Listen`, empty `Refresh` / `Agent Apps…`).
  - Quiet footer: `Inbox · N unread`, optional `Update vX.Y.Z ↑`, isolated `Quit`. Header and footer stay outside the single persistent fleet scroll view; sparse fleets fit their content. A manageable zero-session device keeps its Auto and options controls.
  - FORBIDDEN: per-row boxed cards, heavy `[Copy]` capsule walls, `Message` next to `Copy`, repeating device host inside its own group, permanent `Needs You` when calm, static non-interactive Auto badge, missing machine folding.
- **Quick Search / Directory (`760pt` 52/48 Dual-Pane)**:
  - Floats above normal windows (including Inbox and Settings), stays visible on deactivation, and follows the active Space with full-screen auxiliary support. Confirmation sheets stack above the panel and take Escape first. Otherwise, Escape or a successful shortcut-initiated copy closes the picker and returns focus to its caller when available.
  - Opening Directory, Inbox, or Settings orders the target window forward before dismissing the transient popover and activates Cito. Retry on the next run-loop turn only if the latest target is still visible and has not received key focus; never reactivate a closed, hidden, or superseded surface, or an app that is quitting.
  - Unified search (`⌘K`) + filter row (`All | Mine` segmented + `All Types ▾` + `All Devices ▾` + `All Hubs ▾` + `N online · M local`, plus `Directory coverage` disclosure when partial).
  - Left 52%: `CitoEntityIcon`, 1-line title + 1 discriminating `·` line (`repo @ branch`; without a repo, keep compact path and branch separate), quiet `Copy`, `Available on This Mac` (`/reload`, `Listen and Compose`), actionable empty states (`Set Up Agent Apps` / `Reset Filters`).
  - Right 48%: Warm card Inspector (NOT bloated `Form(.grouped)`!): `CitoEntityIcon`, pencil `Rename` + stray-draft guard, mono selectable address + primary `Copy Address`, `Visibility` segmented (or read-only fact when ineligible), `Listen Mode` + `Pin/Unpin`, expandable `▸ Management` policy/grants, crimson `Stop Session…` + right-docked Pinned Composer (`13pt` editor, `📌 Pinned` badge ONLY when browsing away, `Cancel` + `Send ⌘↵`).
  - Device filters, result context, and the Inspector use the name from the result's Hub. A rename updates the label, not the selected device or session identity. Resize, same-query refresh, and live device label updates preserve a focused draft, selected result, and results scroll position. Directory selection and filters are independent of Activity selection and filters.
  - FORBIDDEN: 56% empty `Form(.grouped)` void, dropping any of the 4 filters, disabled `Message…` when `!canMessage`, disabled segmented editors for read-only facts, duplicate `To:` + `Pinned to:`, `17pt` composer font.
- **Inbox, Urgent Approvals & `64ch` Editorial Reader (`840pt`)**:
  - Single toolbar: `For Me | Unread | All Activity` segmented, `All Hubs ▾`, `Search Activity…`, single `N unread` pill, bulk `⋯` (`Mark All Read…`, `Clear History…`).
  - Left 35%: unread cobalt dot, sender `CitoEntityIcon`, `Held` pill, 2-line excerpt, `1–80 of N · First · Next` pagination.
  - Right 65%: content-fitted collapsible warm-amber **Consequence-First Approval Card** (headline first, `▸ Technical Details` UUID disclosure, bordered `Untrusted note`, left-separated `Deny` / secondary `Approve & Trust` / **sole primary `Approve Once`**, `Awaiting confirmation` receipt state); `64ch` Markdown Reader (`Sender → Dest · Hub · Device · Time`, `↩ In reply to`, visible `Held` reason, **sole primary `Reply`** + secondary `Mark Read` + `⋯` [`Copy Raw`, `Details…`, `Load Original`, destructive `Remove…`]); docked inline Reply composer (`Cancel Reply` + `Send ⌘↵`).
  - An unresolved or ambiguous target routes to dedicated `Review`, not direct approval. Keep the Activity list/reader available below or beside the height-capped card. A superseded decision reads `Superseded (target changed — not executed)`, not `Approved`. Resizing does not replace the Activity search or Reply editor. Mark Read retires the unread mutation token without invalidating a loaded body or its body-generation token.
  - FORBIDDEN: raw 36-char UUIDs above consequence, 5-button toolbar wall above Markdown, `.searchFieldOutline()` on `Remove…`, `Approve & Trust` styled as primary over `Approve Once`, duplicate `Details` target ID rows, vacant void under 1 approval, stacked dual unread lines.
- **Settings — 2-Column Sidebar Preferences (`Agent Apps` / `Human Channels` / `Hubs & Network`) + Content-Fitted Sheets**:
  - Left `184pt` source-list sidebar with green healthy, muted neutral/checking, and amber real failure indicators + bottom `[✓] Start at Login`, version, `Updates…`.
  - **Apps**: 1-row `Global Search Shortcut` (`Record…` / `Turn Off`, hide disabled `Restore Default`); `50–52pt` serene rows (`CitoEntityIcon`, optional `Experimental`, single green `Connected` pill, `⋯` [`Check & Repair`, `First Signal Guide…`, `Disconnect…`]; **`S3 repair_needed`** primary `Repair` + accessible `Disconnect…`; `S0` `Set Up` with neutral status for uninstalled or never-configured optional apps); `Remote MCP` card (`Hub ▾`, mono URL, `Copy URL`, `▸ Setup instructions`); separated `Disconnect All Apps…`; dismissible cold-start `First Signal Guide` (`dismissFirstSignalGuide()`).
  - **Channels**: Multi-Hub pill (hidden if 1 Hub); consolidated `Inbox & This Mac` 2-row card (`Shared Inbox` status/`Visibility`/`Pause`, `Auto-mark read on external delivery` switch, `This Mac` Attached/`Detach…`); **`S2` `Telegram · Personal`** = 1 row (`@alice · Replies active`, `Connected`, `Send Test`, `⋯` [`Edit…` inline drawer, `Pause`, `Re-pair…`, `Setup Guide`, `Unpair…`]); **`S0 reusable`** = primary `Link @alice`; unconfigured optional channels are neutral; **`S1` pairing** = live countdown + `Cancel Pairing`; separate **`Hub Services`** card (`Primary mode · @cito_bot`, `Manage Service…`, `⋯` `Clear Service…`).
  - **Hubs & Network**: `Connected Hubs` (`Join Hub…`, `+ Add Hub…`; `This Mac` / remote rows w/ readiness, eligible `Copy MCP URL`, `Manage…`, `⋯` [Enable/Default/Move/Remove]); 1-line `This Mac Host Name`; 1-line stopped `Share This Mac` (`Switch` + collapsed `▸ Sharing Options`).
  - **Content-Fitted Sheets**: **`Manage Hub`** (`Prompt Guard`, independent **`Agent Management`** + `Revoke All…`, collapsed `▸ Manual OIDC Override`) & **`Check for Updates`** (`Later` / primary `Install & Relaunch`).
  - A Settings tab round-trip keeps the Channel editor and draft mounted. A committed Channel save waits for current inventory before closing its editor; an intervening stale readback does not clear the pending save. Collapsing the Manual OIDC Override preserves a dirty draft.
  - FORBIDDEN: duplicated `"Connected"` or `@handle`, permanent `First Signal Guide` on healthy apps, 3-button walls, `Connect` on `repair_needed`, manual `Chat ID`/`Save Destination`/10-min pairing text/sibling `Open Setup Guide` on connected Channel (`S2`), inline `Management Policy` / `Active Trusted Managers: 0` on every Hub row, exposed `Port`/`Prompt Guard` when Sharing is stopped, fixed `480×410`/`460×370` empty voids, parent+sheet duplicate errors.

## Ground-Truth Design Archive

### Baseline captures

- [Menu popover, v0.34 reference](design/macos/baseline/menu-v034.png)
- [Menu popover, pre-redesign baseline](design/macos/baseline/menu-current.png)
- [Quick Search / Directory](design/macos/baseline/directory-current.png)
- [Inbox](design/macos/baseline/inbox-current.png)
- [Settings — Agent Apps](design/macos/baseline/settings-apps-current.png)
- [Settings — Human Channels](design/macos/baseline/settings-channels-current.png)
- [Settings — Hubs & Network](design/macos/baseline/settings-hubs-current.png)

### Approved Option C designs

- [Menu popover, dark](design/macos/approved/menu-dark.png)
- [Menu popover, compact fleet layout](design/macos/approved/menu-compact.png)
- [Inbox workspace, dark](design/macos/approved/workspace-inbox-dark.png)
- [Settings, all three tabs, dark](design/macos/approved/settings-all-tabs-dark.png)
- [macOS surface overview, light](design/macos/approved/overview-light.png)
- [Complete macOS surface preview](design/macos/approved/option-c-complete.html)
