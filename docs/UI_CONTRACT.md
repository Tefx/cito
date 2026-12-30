# Cito macOS UI Contract (`Option C: Calm Editorial Control Room · 100% Feature-Complete`)

- **Mode**: `redesign` (`baseline_ref`: `main @ af3e9006`, historical reference: `v0.34.1 @ a9e00617`)
- **Platform**: macOS 13–27 native SwiftUI views + thin AppKit shell (`src/macos/`). The Rust daemon adds backward-compatible companion fields for Directory coverage, local discovery, title provenance, Listen readiness, and Activity body generation. No integration-specific Swift branches or legacy manual `.frame` / `MenuControl` / `HeadlessOracle` engines.
- **Token Authority**: Native Swift code (`src/macos/CitoStatusIcon.swift` + `src/macos/CitoDesignSystem.swift`) is the single source of truth.
- **v0.39.0 Delta & Precedence**: Section 3 incorporates the `v0.39.0` onboarding, OIDC visibility, and auth recovery rules (`cito-onboarding-ux/v2`) extending Section 2 while preserving all `v0.38.0` Option C invariants. Binding contract text wins over concept plates on exact copy, command literals, capability states, and control placement where annotated. Concept plates govern visual treatment, spacing, hierarchy, and materiality under shipped `v0.38.0` Option C (`src/macos/CitoDesignSystem.swift`).

## 1. Visual Direction & Style Overrides
- **Aesthetic Universe — Calm Editorial Control Room (`Option C`)**: Warm architectural clarity centered on **ambient calm vs. salient human decisions**. Healthy agents recede into quiet typography; unread human messages, approvals, and Markdown responses command calm editorial space.
- **Palette & Materiality (Dark + Light, WCAG AA `>= 4.5:1`)**:
  - Surfaces: Warm Charcoal-Espresso Dark (`#171615` canvas, `#201F1D` elevated cards, `#292724` hover/inset) and Warm Paper Light (`#FAF9F6` canvas, `#FFFFFF` crisp cards, `#F2EFEA` subtle recess). Soft `10–12pt` card radii with whisper hairlines (`rgba(255,255,255,0.08)` / `rgba(0,0,0,0.08)`), zero nested card cages.
  - Semantic Tones (dual-cue with glyph/dot/text, never color alone): Cobalt Primary CTA (`#2563EB` / `#3B82F6`), Sage-Emerald Connected/Auto (`#16A34A` / `#22C55E`), Warm Amber Attention/Approval/Reload (`#D97706` / `#F59E0B`), Crimson Destructive (`#DC2626` / `#EF4444`), Muted Neutral secondary metadata.
- **Typography & Rhythm**: Native SF Pro + SF Mono (opaque copyable addresses/commands only), `tabular-nums` on all counts/timers/shortcuts. 4 steps: `18–20pt` editorial headlines/questions, `15–16pt` Markdown reading copy (`64ch` max measure, `1.55` line height), `13pt` UI rows/labels, `11–12pt` muted metadata. Rhythm: `4 / 8 / 12 / 16–20pt`.
- **User-Locked Override — Rationally Compact & Collapsible Menu Fleet (`360pt` width)**:
  - **Air between groups, efficiency inside groups**: `10pt` breathing space between rounded device cards; every physical device card header (`32pt`) integrates **`[▾/▸ Device · N]`** (clickable fold/unfold + `Option-Click` collapse/expand all) on the left and a quiet **`[Auto ◉]`** switch (pending or failed remote application is distinct from reported state) + device **`[⋯]`** (`Rename Device…`, `Filter in Quick Search…`, `Stop All…`) on the right (all remain usable even while folded!).
  - Use `13pt Semibold` for device headers and `13pt Regular` for session titles. Distinguish duplicate titles with About or branch; fall back to the short suffix in the projected address, never the leading bytes of a session ID.
  - Inside expanded device cards: **`38pt` inset-hairline rows** (zero per-row nested boxes), inline micro-badges ONLY when exceptional (`📌` pinned when Auto is on, `⏸` paused/offline), right-aligned icon-only `Copy` (with accessible name and tooltip) + `⋯` (`Message…`, inline `Rename…`, `Pin/Unpin`, `Visibility`, `Stop`).
- **Action & Trust Hierarchy**: At most one `CitoPrimaryActionStyle()` action per decision region (none on healthy resting rows). On Approvals, single-use **`Approve Once`** is the sole primary CTA; persistent **`Approve & Trust`** is explicitly secondary; **`Deny`** sits left-separated with destructive styling. Zero `.searchFieldOutline()` on `Picker` or destructive buttons. Zero vertical button stacks.

## 2. Surface × State Projection

- **Sizing**: Menu Popover, Quick Search, Approvals, and Inbox Reader size synchronously in one layout pass. Cap overflow to the available viewport; do not defer measurements to a second visible resize.
- **Progressive guidance**: (1) button tooltips and keyboard hints; (2) five `?` popovers, one each for Search Directory, Inbox & This Mac, Remote MCP, Connected Hubs, and Agent Management; (3) short recovery guidance that disappears when the empty state clears; (4) `How Cito Works…` from Help, menu overflow, or Settings, as a single-screen non-scrolling modal. Healthy resting surfaces do not carry explanatory text walls.
- **Menu Bar Icon**: AppIcon-aligned `20×20pt` template `C · )` with three separate parts at 1× and 2×. Active uses full ink without erasure; idle keeps the C at full ink and the dot and wave at 40%; warning uses the full-ink mark with a small bottom-right attention dot and a tight `1.25pt` clearance confined to that corner. Status precedence is warning, active, then idle. Keep the `12pt Semibold tabular-nums` unread count (`1..99+`), synced Dock badge, and composite tooltip. FORBIDDEN: `bubble.left.and.bubble.right`, static icon, mixing approval counts into unread.
- **Menu Popover (`360pt`)**:
  - Top header: `● Cito` + Hub picker + Hub `⋯` (`This Mac Inbox: Attached ✓`, `Pause/Resume Inbox`, `Detach This Mac…`, Auth, `Channels…`, `Hub Settings…`) + `Search` + `Settings`.
  - Collapsible warm-amber **`Needs You`** card (`0pt` height when calm; consequence + `Deny` / `Review` / primary `Approve Once`).
  - Collapsible physical device cards (`10pt` air between cards) with `[▾/▸ Device · N]  [Auto ◉] [⋯]` header (`32pt`, usable even when folded; `Option-Click` collapses/expands all) and `38pt` inset-hairline rows (icon-only `Copy` + `⋯` w/ inline Rename, `📌`/`⏸` micro-badges only when exceptional).
  - `Rename Device…` appears only when the Hub advertises device rename. It opens an inline editor on the device card, including This Mac and folded or zero-session devices. The editor starts with the current name and shows the reported name as its placeholder. Return saves, Escape cancels, and a blank save restores the reported name. Failed saves keep the draft and show an inline error. This Hub-scoped name is separate from `Settings → Hubs & Network → This Mac Host Name` and takes precedence in this Hub's `This Mac · <name>` header. A device may be offline and still be renamed while its Hub is reachable.
  - `Available on This Mac` sits below the device cards and shares their `32pt` collapsed shell (`<= 8` preview when expanded, amber copy pill only for each manifest’s declared `reloadCommand` (Pi: `/reload`), `+ Listen`, empty `Refresh` / `Agent Apps…`). Menu `All Devices` filters physical devices only. `Show Cloud / Remote MCP` resets that filter to All Devices, expands the hosted group, and scrolls to it in the same popover. The hosted group shares the collapsible shell but has no physical device controls.
  - Quiet footer: `Inbox · N unread`, optional `Update vX.Y.Z ↑`, isolated `Quit`. Header and footer stay outside the single persistent fleet scroll view; sparse fleets fit their content. A manageable zero-session device keeps its Auto and options controls.
  - FORBIDDEN: per-row boxed cards, heavy `[Copy]` capsule walls, `Message` next to `Copy`, repeating device host inside its own group, permanent `Needs You` when calm, static non-interactive Auto badge, missing machine folding.
- **Quick Search / Directory (`760pt` 52/48 Dual-Pane)**:
  - Floats above normal windows (including Inbox and Settings), stays visible on deactivation, and follows the active Space with full-screen auxiliary support. Confirmation sheets stack above the panel and take Escape first. Otherwise, Escape or a successful shortcut-initiated copy closes the picker and returns focus to its caller when available.
  - Opening Directory, Inbox, or Settings orders the target window forward before dismissing the transient popover and activates Cito. Retry on the next run-loop turn only if the latest target is still visible and has not received key focus; never reactivate a closed, hidden, or superseded surface, or an app that is quitting.
  - Unified search (`⌘K`) + filter row (`All | Mine`, `All Types`, `All Devices`, `All Hubs`, `N online · M local`, and a `Directory coverage` disclosure when partial). Use borderless `CitoFilterMenu` controls and vertical dividers between scope and type, and between type and device.
  - `All Types` groups People and Agent Apps; `All Devices` separates `Cloud / Remote MCP` from physical devices. Separate reset choices with dividers. Cloud sessions are not physical devices. The Quick Search footer shows `↵ Copy · ⇧↵ Message · ⌘K Search` when space allows. A selected local candidate or a compact Inspector keeps just the `⌘K Search` hint; in the Inspector, actions belong to the Inspector alone.
  - Left 52%: `CitoEntityIcon`, 1-line title + 1 discriminating `·` line (`repo @ branch`; without a repo, keep compact path and branch separate), quiet `Copy`, `Available on This Mac` (app-specific reload or restart guidance, `Listen and Compose`), actionable empty states (`Set Up Agent Apps` / `Reset Filters`).
  - Right 48%: Warm card Inspector (NOT bloated `Form(.grouped)`!): `CitoEntityIcon`, pencil `Rename` + stray-draft guard, mono selectable address + primary `Copy Address`, `Visibility` segmented (or read-only fact when ineligible), `Listen Mode` + `Pin/Unpin`, expandable `▸ Management` policy/grants, crimson `Stop Session…` + right-docked Pinned Composer (`13pt` editor, `Draft target` badge ONLY when browsing away, `Cancel` + `Send ⌘↵`).
  - Device filters, result context, and the Inspector use the name from the result's Hub. A rename updates the label, not the selected device or session identity. Resize, same-query refresh, and live device label updates preserve a focused draft, selected result, and results scroll position. Directory selection and filters are independent of Activity selection and filters.
  - FORBIDDEN: 56% empty `Form(.grouped)` void, dropping any of the 4 filters, disabled `Message…` when `!canMessage`, disabled segmented editors for read-only facts, a repeated recipient address in the composer header, `17pt` composer font.
- **Inbox, Urgent Approvals & `64ch` Editorial Reader (`840pt`)**:
  - Toolbar: `For Me | Unread | Sent | All` segmented (`Sent` only when the daemon advertises it; fall back to `For Me` otherwise). `All Hubs ▾`, `Search Inbox…`, one `N unread` pill, and bulk `⋯` (`Mark All Read…`, `Clear History…`). One row at 720pt and above, two below. The Hub label yields width first; the tooltip and VoiceOver retain its full name. `Reset Filters` clears Hub and Search, not the selected view.
  - Left 35%: unread cobalt dot, true sender `CitoEntityIcon` (neutral for people and unbound CLI), `Held` pill, two-line excerpt, and pagination. Your sent rows lead with `To <recipient>` and a short address discriminator for duplicate names, then `Hub · Time`; other rows stay sender-first.
  - Right 65%: content-fitted collapsible warm-amber **Consequence-First Approval Card** (headline first, `▸ Technical Details` UUID disclosure, bordered `Untrusted note`, left-separated `Deny` / secondary `Approve & Trust` / **sole primary `Approve Once`**, `Awaiting confirmation` receipt state); `64ch` Markdown Reader (`Sender → Dest · Hub · Source · Time` (device, hosted source via Hub, or neutral legacy label), `↩ In reply to`, visible `Original delivery held:` reason (for example, `Sender account changed`), **sole primary `Reply`** for incoming mail or **`Follow Up…`** for your sent mail, secondary `Mark Read` for eligible unread messages, and `⋯` [`Copy Raw`, `Details…`, `Load Original`, destructive `Remove…`]). Other rows have overflow actions only. Keep a visible explanation when Follow Up is unavailable. Known Hub acceptance hints appear only in `Details…`. The docked composer retains its recipient, with `Cancel` (or `Cancel Reply`) and `Send ⌘↵`; `⇧↵` opens the primary action before editing and inserts a newline in the editor.
  - Empty copy belongs to the view (`Inbox is empty`, `All caught up`, `No sent messages`, `No activity`); `No matching messages` offers in-place `Reset Filters`. `Sent` Clear History defaults to Cancel, keeps Hub/search/account scope, and explains local removal without recall or Mark Read.
  - An unresolved or ambiguous target routes to dedicated `Review`, not direct approval. Keep the Activity list/reader available below or beside the height-capped card. A superseded decision reads `Superseded (target changed — not executed)`, not `Approved`. Resizing does not replace the Activity search or Reply editor. Mark Read retires the unread mutation token without invalidating a loaded body or its body-generation token.
  - FORBIDDEN: raw 36-char UUIDs above consequence, 5-button toolbar wall above Markdown, `.searchFieldOutline()` on `Remove…`, `Approve & Trust` styled as primary over `Approve Once`, duplicate `Details` target ID rows, vacant void under 1 approval, stacked dual unread lines.
- **Settings — 2-Column Sidebar Preferences (`Agent Apps` / `Human Channels` / `Hubs & Network`) + Content-Fitted Sheets**:
  - Left `184pt` source-list sidebar with green healthy, muted neutral/checking, and amber real failure indicators + bottom `[✓] Start at Login`, version, `Updates…`.
  - **Apps**: `Agent Apps` inventory with a dismissible cold-start `First Signal Guide` (`dismissFirstSignalGuide()`) when needed; `50–52pt` serene rows (`CitoEntityIcon`, optional `Experimental`, single green `Connected` pill, `⋯` [`Check & Repair`, `First Signal Guide…`, `Disconnect…`]; **`S3 repair_needed`** primary `Repair` + accessible `Disconnect…`; `S0` `Set Up` with neutral status for uninstalled or never-configured optional apps); `Remote MCP` card (`Hub ▾`, mono URL, `Copy URL`, `▸ Setup instructions`); 1-row `Global Search Shortcut` (`Record…` / `Turn Off`, omit `Restore Default` at the default); separated `Disconnect All Apps…`.
  - **Channels**: `Settings → Human Channels` uses a single-capsule Hub picker without nested borders (hidden if 1 Hub); consolidated `Inbox & This Mac` 2-row card (`Shared Inbox` status/`Visibility`/`Pause`, `Receives messages on this Hub…` summary, `Auto-mark read on external delivery` switch, `This Mac` Attached/`Detach…`); **`S2` `Telegram` under `Personal Destinations`** = 1 row (`@alice · Replies active`, `Connected`, `Send Test`, `⋯` [`Edit…` inline drawer, `Pause`, `Re-pair…`, `Setup Guide`, `Unpair…`]); **`S0 reusable`** = primary `Link @alice`; unconfigured optional channels are neutral; **`S1` pairing** = live countdown + `Cancel Pairing`; separate **`Hub Services`** card (`Telegram`, `Replies & Alerts · @bot`, `Manage Service…`, `⋯` `Clear Service…`).
  - **Hubs & Network**: `Connected Hubs` (one `+ Add Hub…` action for a `cito setup` invite command, JSON invite, or HTTPS Hub URL; review parsed details before saving; `This Mac` and remote rows with readiness, `Manage…`, and `⋯` [Enable/Default/Move/Remove]); `▸ Agent Management` beneath the rows (Hub picker when multiple Hubs qualify, independent policy, trusted manager count, and `Revoke All…` when applicable); 1-line `This Mac Host Name`; 1-line stopped `Share This Mac` (switch and collapsed `▸ Sharing Options`). Copy the selected address’s `MCP URL` from the running sharing card, or select a Hub in `Agent Apps → Remote MCP`.
  - **Content-Fitted Sheets**: **`Manage Hub`** (`Incoming Message Safety`: `Warn Agents (Default)` → `untrusted`, `Trust All` → `trusted`; collapsed `▸ Manual OIDC Override`) & **`Software Update`** (primary `Install & Relaunch` only when offered). For unmanaged copies, `update.unmanaged_reason` selects the guidance: `unsigned_or_dev_build` explains that this development or test copy is not signed for automatic updates and points to official releases or Homebrew; `outside_applications` asks the user to move Cito.app to Applications; missing or unknown values explain that automatic installation is unavailable and link to GitHub Releases.
  - A Settings tab round-trip keeps the Channel editor and draft mounted. A committed Channel save waits for current inventory before closing its editor; an intervening stale readback does not clear the pending save. Collapsing the Manual OIDC Override preserves a dirty draft.
  - FORBIDDEN: duplicated `"Connected"` or `@handle`, permanent `First Signal Guide` on healthy apps, 3-button walls, `Connect` on `repair_needed`, manual `Chat ID`/`Save Destination`/10-min pairing text/sibling `Open Setup Guide` on connected Channel (`S2`), inline `Management Policy` / `Active Trusted Managers: 0` on every Hub row, exposed `Port`/`Incoming Message Safety` when Sharing is stopped, fixed `480×410`/`460×370` empty voids, parent+sheet duplicate errors.

## 3. v0.39.0 Onboarding, Visibility & Auth Recovery Delta

Extends Section 2 under Option C ("Calm Editorial Control Room", `src/macos/CitoDesignSystem.swift`). Binding contract text wins over concept plates on exact copy, command literals, capability states, and control placement where annotated; concept plates govern visual treatment, spacing, hierarchy, and materiality.

- **Approved Concept Plates**: Visum `cito-onboarding-ux/v2` ([review](https://visum.platy-atlas.ts.net/?review=cito-onboarding-ux&v=2)), archived under `docs/design/v039-approved/` with `SHA256SUMS`:
  1. `docs/design/v039-approved/menu-oidc-visibility.png`
  2. `docs/design/v039-approved/menu-empty-auto-expanded.png`
  3. `docs/design/v039-approved/settings-apps-first-run.png`
  4. `docs/design/v039-approved/settings-hub-manage-oidc.png`
  5. `docs/design/v039-approved/inbox-auth-and-reply-guard.png`

### 3.1 Menu Popover (`MenuPopoverView.swift`, `MenuStore`)

1. **OIDC Inbox Visibility Guide Strip** ([`menu-oidc-visibility.png`](design/v039-approved/menu-oidc-visibility.png)):
   - Shown ONLY when selected Hub is an enabled, connected OIDC Hub, `human_scope == "self"`, `human_can_set_scope == true`, and user has not dismissed the prompt for this Hub in local preferences.
   - Single compact non-blocking amber editorial strip beneath the Hub header stating ONLY verified Inbox state (never claiming new sessions are private when they may differ):
     - Copy: `Inbox is Only Me on <hub> · Teammates can’t find you or start new chats.`
     - Actions: **`Share Inbox`** (calls existing `human_inbox_update` with `scope: "workspace"`), **`Visibility…`** (opens `Settings → Hubs & Network` with `Manage <hub>` sheet), and trailing `×` (dismisses for this Hub while keeping `Only Me`).
2. **Per-Session `Only Me` Indicator** ([`menu-oidc-visibility.png`](design/v039-approved/menu-oidc-visibility.png)):
   - On OIDC Hubs only, listening agent rows with `scope == "self"` show a quiet muted `lock` SF Symbol immediately left of `Copy Address`, without shifting `Copy Address` or `···` alignment.
   - Tooltip: `"Only Me — teammates can’t find this session or start new chats (peers you message can still reply in-thread)."`
3. **Auto-Expanded `Available on This Mac` on Zero Active Listeners** ([`menu-empty-auto-expanded.png`](design/v039-approved/menu-empty-auto-expanded.png)):
   - State hosted in `MenuStore`: default expanded for the selected Hub whenever local active listeners == `0` and `localDiscoveryGroups` total `>= 1`, honoring explicit user collapse across refreshes during the current popover open session.
   - When `Auto` is OFF for `This Mac` on that Hub, show a 1-line muted guide inside the expanded card: `"Turn Auto on above to listen automatically, or choose Listen below."` (omit when `Auto` is ON).
4. **Menu Overflow Quick Access**:
   - When the selected Hub is a connected OIDC Hub with `human_can_set_scope == true`, add `Inbox Visibility` (`Only Me` / `Everyone`) to the Hub header `···` menu (calling `human_inbox_update`).

### 3.2 Settings → Agent Apps (`SettingsAppsView.swift`, `SettingsStore.swift`, `AppShell.swift`)

1. **First-Run 3-Step `Getting Started` Card** ([`settings-apps-first-run.png`](design/v039-approved/settings-apps-first-run.png)):
   - Auto-open `Settings → Agent Apps` on first launch ONLY after definitive app inspection finishes with `0` configured apps, preserving the existing "user already navigated" guard and consuming the one-shot first-run latch.
   - Non-modal card above `Agent Apps` shown while incomplete and undismissed (mutually exclusive with `First Signal Guide` so two guide cards never stack):
     - Step 1: `Connect an agent app` (complete when `>= 1` app is configured)
     - Step 2: `Start listening on This Mac` (complete when local/default Hub has `auto_listen == true` OR `>= 1` active local listener; copy matches actual state: `"Auto-listen is on for This Mac"` when Auto is on, `"Listening on This Mac"` when pinned/active with Auto off)
     - Step 3: `Send a test message or add a Hub` (complete when `>= 1` outbound signal was sent OR `>= 1` remote Hub is connected)
   - Disappears automatically once all 3 steps complete or user clicks `×`.
2. **Deterministic `First Signal Guide` Hub Selection**:
   - Select: default Hub if enabled & connected -> else first enabled connected Hub -> else default Hub (replacing hardcoded `is_builtin == true`).

### 3.3 Settings → Hubs & Network (`SettingsHubsView.swift`, `SettingsHubSheets.swift`, `SettingsStore.swift`)

1. **Decoupled `Team Visibility` Section in OIDC `Manage <hub>` Sheet** ([`settings-hub-manage-oidc.png`](design/v039-approved/settings-hub-manage-oidc.png)):
   - Positioned directly below `Incoming Message Safety` when `auth == .oidc`:
     - **`Human Inbox`** (`Only Me | Everyone`): **immediate live control** bound to `SettingsStore.sharedInbox(for: hub)` via `human_inbox_update` (shared 1:1 with `SettingsChannelsView`). Enabled only when `hub.human_can_set_scope == true` and URL/auth drafts are clean; otherwise disabled with a short reconnect/save hint.
     - **`New Agent Sessions`** (`Only Me | Everyone`): local profile field (`defaultSessionScope`) committed atomically on `Save Hub` (`setup_save_hub`).
     - Caption: `"Controls whether teammates on this Hub can find or start new chats with your Inbox or newly listening local sessions. Peers you message can still reply in-thread for up to 7 days."`
   - Connected OIDC Hub row subtitle summarizes both scopes accurately: e.g. `Default · alice · Inbox: Only Me · New Sessions: Only Me`.
2. **`Copy Invite…` Placement & Safety** ([`settings-hub-manage-oidc.png`](design/v039-approved/settings-hub-manage-oidc.png)):
   - Placed strictly in two locations: the **`Manage <hub>` sheet footer** (leading subtle button) and each remote Hub's **`···` overflow menu** (never crowding the primary Hub row).
   - OIDC Hubs copy credential-free invite immediately. Token Hubs copy a redacted reviewable template by default, with an explicit secondary confirmation option `Copy with Access Token…`.
3. **Add Hub Defaults & Manual Setup Parity**:
   - In Manual setup and invite review, resolve Automatic access for the current URL before enabling `Add Hub`. Show the `Auto-listen on this Mac` checkbox before submission: checked by default for new Token / No Auth Hubs, unchecked for Team Sign-In. Keep the user’s choice for that URL and access mode. Never inherit it from an invite.
   - A redacted Token invite shows an empty `Access Token` secure field. Require a token unless the same Hub can reuse a saved one. Changing the URL or resetting review clears the entry. Invites with a token do not show a replacement field.
   - `Add Hub → Manual setup…` includes `Set as default Hub on this Mac` matching invite review.

### 3.4 Inbox & Quick Search (`InboxView.swift`, `QuickSearchView.swift`, `QuickSearchComposer.swift`)

1. **Reason-Specific Auth Recovery Banner** ([`inbox-auth-and-reply-guard.png`](design/v039-approved/inbox-auth-and-reply-guard.png)):
   - Compact non-blocking amber banner at top of Inbox and Quick Search when `>= 1` enabled Hub requires auth recovery (distinct from Quick Search's query-scoped coverage warning):
     - Single Hub (OIDC sign-in/expired): `"<hub> sign-in expired — messages from this Hub are paused."` + **`Sign In…`**
     - Single Hub (OIDC role denied): `"<hub> requires a different account."` + **`Switch Account`**
     - Single Hub (Token / No-Auth error): `"<hub> access needs attention — messages from this Hub are paused."` + **`Manage…`**
     - Multiple Hubs: `"<N> Hubs need attention — messages from those Hubs are paused."` + **`Open Hubs…`**
2. **Pre-Send Composer `Only Me` Cross-Principal Notice** ([`inbox-auth-and-reply-guard.png`](design/v039-approved/inbox-auth-and-reply-guard.png)):
   - Implemented once in shared `QuickSearchComposer` using structured `principal_id` comparison. Both Inbox replies and Quick Search sends publish as the Human Inbox; an inspected agent session is the recipient, not the sender.
   - Shown inline above the send bar when messaging a different principal on a connected OIDC Hub while the sending Human Inbox is `Only Me`:
     - Grant-capable Hub: `"Your Inbox is Only Me on <hub> — <target> can reply to this thread for up to 7 days, but teammates can’t find you or start new chats."` + **`Set Everyone`**
     - Legacy Hub (no grant capability): `"Your Inbox is Only Me on <hub> — <target> cannot reply unless you switch visibility to Everyone."` + **`Set Everyone`**
   - **`Set Everyone`** updates only the sending Human Inbox (`human_inbox_update`), never an individual agent session or `defaultSessionScope`. It preserves the unsent draft text and keyboard shortcuts (`Return` / `⌘↩`).

### 3.5 Help Sheet (`HowCitoWorksView.swift`)

- Add concise `Visibility (Only Me vs Everyone)` topic explaining OIDC directory visibility vs 7-day in-thread replies so all topics remain scannable without scrolling.

## Ground-Truth Design Archive

### Approved `cito-onboarding-ux/v2` plates (`v0.39.0`)

Visum review: [`cito-onboarding-ux/v2`](https://visum.platy-atlas.ts.net/?review=cito-onboarding-ux&v=2). Visual targets only — binding contract text above wins over concept plates on exact copy, command literals, capability states, and control placement where annotated.

- [Menu popover — OIDC visibility guide & lock indicator](design/v039-approved/menu-oidc-visibility.png)
- [Menu popover — empty fleet auto-expanded](design/v039-approved/menu-empty-auto-expanded.png)
- [Settings — Agent Apps first-run Getting Started card](design/v039-approved/settings-apps-first-run.png)
- [Settings — Hubs & Network OIDC Manage Hub sheet](design/v039-approved/settings-hub-manage-oidc.png)
- [Inbox & Quick Search — auth recovery banner & reply guard](design/v039-approved/inbox-auth-and-reply-guard.png)

### Approved `cito-uiux-v038/v7` plates

Visual targets, not command or capability examples: use the current workflows above if example copy in a plate differs.

- [Menu popover](design/v038-approved/menu-popover-dark.png)
- [Directory with pinned composer](design/v038-approved/directory-pinned-composer-dark.png)
- [Inbox held delivery, dark](design/v038-approved/inbox-held-dark.png)
- [Inbox held delivery, light](design/v038-approved/inbox-held-light.png)
- [Add Hub sheet](design/v038-approved/settings-add-hub-sheet-dark.png)
- [Agent Apps](design/v038-approved/settings-apps-dark.png)
- [Human Channels](design/v038-approved/settings-channels-dark.png)
- [Hubs & Network](design/v038-approved/settings-hubs-dark.png)
- [Mobile website home](design/v038-approved/site-home-mobile-402.png)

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
