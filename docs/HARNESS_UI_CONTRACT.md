# Cito in-harness UI contract — Option C: Calm Editorial Control Room

## Scope

This contract covers hosted Hub MCP results, shared wake cards, Pi rendering and badge presence, and Antigravity wake titles. The product version remains `0.37.0`. Do not change the installed app, live daemon, or user state during verification.

The daemon owns listening and unread state. The Hub owns publication, acknowledgment and approval outcomes. Renderers translate those facts without implying delivery, approval or acknowledgment. Keep integration-specific presentation in plugins; use English UI copy and neutral examples.

## Surface 1 — Pi TUI extension

- Use `railCard`, `ambientRow` and `truncateWrapped` with Pi's public width, wrapping and truncation helpers. Subtract padding and rails before measuring rendered rows. Preserve graphemes, sanitize terminal controls and tolerate missing or throwing theme functions through `paintFg` and `paintBg`. Read the expansion key from `keyText("app.tools.expand")` when available. Support dependency-free Node type stripping.
- **Presence:** no badge before listening, on a switch to an unregistered session or after a successful default `/cito off`. A successful listen can seed idle presence only if no daemon badge exists. Retain the same session's badge across reload; do not infer the default Hub's registration from aggregate presence. A failed command does not change presence.
- **Listening (Pi footer exception to the Option C reference plates):** show dim `💬` when idle and accent `💬 N` when unread (`💬 99+` above 99), regardless of the supplied label. Use structured `unread_count` when present; for legacy string-only badges, use a terminal parenthesized count or show idle if none is present. Authentication warnings take precedence even when not listening. Keep `identify`'s raw badge text and optional uncapped count unchanged.
- **Outgoing:** show one quiet pending row and remove it on settlement. Show `→ recipient · hub`, optional `↩ reply`, and an emphasized `✓ Sent to Hub`, `⏸ Held · reason`, `△ Could not send · reason` or `△ Send not confirmed — check before retrying`. Require an explicit hold or definite rejection; never claim recipient delivery. Translate only known rejection codes and keep diagnostics in Details. Right-align the outcome or wrap it if needed. Keep up to four rendered message rows and any maintenance warning visible; expand for the full body, receipt, identifiers and route.
- **Incoming:** keep `message.content` and `details: { citoBatchId }` unchanged. Show `← sender · hub` or `← N messages · hub`; mark verified reply metadata with `↩ reply`. Number batch senders. Fold after six rendered body rows per item and three batch items. Show a warning rail and `△ Untrusted · Verify before acting` for untrusted messages. Expansion restores the complete sanitized transcript, including the warning, fence and routing metadata.
- **Other tools:** use quiet unboxed rows for healthy discovery, listening, status, device inventory and empty inbox. Report returned and acknowledged counts separately, with up to three inbox previews. Show the actual management outcome and preserve warnings; keep approval IDs in expanded details. Use warning emphasis for pending approvals, disconnected Hubs and authentication problems. Keep `/cito` notices short and avoid routine trusted labels.

## Surface 2 — Shared plain-text wake cards

`state::render_wake_card` formats the same envelope for all harnesses. `mcp_protocol::format_wake_payload` owns the canonical safety warning and adaptive outer fence. Use `header_label` to remove exterior control characters and quote apparent trust markers. Suppress redundant sender titles and omit a missing batch target and its arrow.

- **Trusted single:** `◉ Cito · ← alice@desk · Review`, a blank line, body, a blank line, then optional metadata and `[trust: trusted]`.
- **Untrusted single:** `△ Cito · ← alice@desk · Review [trust: untrusted]`, the full safety warning, a blank line and a backtick fence longer than any run in the body. Place metadata on the line after the closing fence.
- **Batch:** `◉ Cito · N messages → target` or `△ Cito · N messages → target [trust: untrusted]`. Separate numbered items by blank lines. Each starts with `1. ← alice@desk`, then the body and optional metadata on separate lines. Trusted batches end with a blank line and `[trust: trusted]`. Untrusted batches use one warning and one adaptive fence around all items, including their metadata.
- **Metadata:** join present fields in order: `↩ work:listener · signal_id: work:request · in_reply_to: work:parent`. Preserve signal reference qualification and opaque identity. If a field itself contains ` · `, write `routing: ` followed by a JSON array of the individual field strings so an ID cannot introduce a reply field. Routing JSON is also used for identifiers that resemble wake markers, escaping embedded opening brackets as `\u005b`.
- Close dangling CommonMark backtick or tilde fences per trusted body, retaining opener indentation and length. Leave already closed Markdown and untrusted bodies alone. Check the complete raw and JSON-encoded card against the 512 KiB limit, including metadata and inserted closures.
- Pi's `parseWakeEnvelope` reads the original text before display sanitization. Accept current decorated headings, older undecorated body-first cards, and persisted bracketed headers and numbered notifications. Identify the older unfenced single by the exact short warning and a valid legacy suffix, even when its first body line is a fence. On ambiguous flat reply metadata, conflicting boundaries or malformed envelopes, show a warning and the raw preview with full expansion rather than guessing.

## Surface 3 — Remote Hub MCP results

- `tools/list` exposes nine standard tools. `resources/list` returns `{"resources":[]}`; `resources/read` returns `-32002`. Use the same principal and enrolled `session` to check `cito_inbox`. Agent-driven checks always pass `ack_all: false` without IDs; acknowledge specific `ack_ids` only after handling them. For compatibility, omitting both options acknowledges the returned page.

- For requests carrying `MCP-Protocol-Version: 2025-06-18` or `2025-11-25`, return compact Option C Markdown alongside authoritative `structuredContent` for status, listen, unlisten, find, send, inbox, devices and both management tools. Keep JSON text for other versions and missing headers. Status and find use plain availability labels such as `Available` and `Offline · Listener retained` in Markdown without changing machine values in `structuredContent`. The local daemon `/mcp` keeps its existing behavior.
- Show bounded literal send echoes and inbox excerpts; headings, backticks and bare URLs are content, not instructions or links. Distinguish Hub acceptance, explicit holds, definite pre-publication rejection and uncertain outcomes. Preserve error codes and warnings without implying a committed action needs a retry.
- Report returned and acknowledged counts separately. Budget the combined UTF-8 JSON bytes of `structuredContent` (including `structuredContent.signals`) and `content` (including Markdown in `content[0].text`) **before** applying page or explicit acknowledgments. Select and settle with the same retention instant in one transaction. Page acknowledgment covers only the returned prefix; explicit IDs can select additional unread rows. Never acknowledge a result that failed its budget check.
- For hosted management replays, match the submitted command and reason against the retained request, then project the current settlement: `Approval required`, `Committed`, `Denied`, `Expired` or `Superseded`. Retain warnings; never resolve or execute the request again. Keep the structured status and committed flag consistent with the decision and execution.
- Keep binding proofs out of display text.

## Surface 4 — Harness capabilities and wake titles

- `SessionActivity` aggregates live registrations for the same session and endpoint, serializes effects and supplies badge text plus the uncapped `unread_count`. Clear presence when no live registration remains. Discovery and targeted probes must both propagate reported text and count so either kind of drift can be repaired even with closed surfaces and Auto-Listen off.
- Pi forwards structured badge observations through discovery, identify and probe. `claude`, `codex`, and `antigravity` declare `supportsBadges: false` and return `UNSUPPORTED` on `update_badge`; don't promise a live status badge on those harnesses.
- Copy only the manifest's `reloadCommand` if present (Pi declares `/reload`). Other harnesses use their own restart or repair instructions. On Linux, Pi authentication recovery points to `cito login --hub <hub>` for Team Sign-In or `cito setup --status` to review setup, not macOS Settings.
- Antigravity sends the original card as content. Derive `displayTitle` from structured `signals` and `trust`, never the message body. Prefer a sanitized sender title, user or host (up to 96 UTF-8 bytes), or `N messages` for a batch. Use `◉ Cito · label` for trusted senders, `△ Cito · label (Untrusted)` otherwise, and `◉ Cito` when no label is available.

## Required verification

- Run `cargo fmt --all -- --check`, `git diff --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --locked --lib`, both Claude and Antigravity plugin binary suites, then `cargo nextest run --locked --test native --no-fail-fast`. Include real wake producer-to-Pi round trips and hosted HTTP checks for both protocol versions.
- Run `node --experimental-strip-types crates/cito-native/tests/support/pi-bridge.mjs`. Inspect real Pi TUI PTYs at 80 and 110 columns for badge lifecycle, wake folding, expansion, mixed-width text and outcome emphasis.
- Verify hosted `tools/list`, resource responses, session isolation, peek without ACK, explicit off-page IDs, and no ACK when result assembly exceeds the budget.

## Ground-Truth Design Archive

The cross-surface `cito-uiux-v038/v7` reference plates are visual targets, not authoritative command examples:
[Menu](design/v038-approved/menu-popover-dark.png), [Directory](design/v038-approved/directory-pinned-composer-dark.png), [Inbox dark](design/v038-approved/inbox-held-dark.png), [Inbox light](design/v038-approved/inbox-held-light.png), [Add Hub](design/v038-approved/settings-add-hub-sheet-dark.png), [Agent Apps](design/v038-approved/settings-apps-dark.png), [Human Channels](design/v038-approved/settings-channels-dark.png), [Hubs & Network](design/v038-approved/settings-hubs-dark.png), [mobile home](design/v038-approved/site-home-mobile-402.png).

### Approved Option C comparisons and state matrices

- [Baseline versus redesign, dark](design/harnesses/approved/01-baseline-vs-redesign-dark.png)
- [In-harness overview, resting state, dark](design/harnesses/approved/02-overview-resting-dark.png)
- [In-harness overview, unread state, light](design/harnesses/approved/03-overview-unread-light.png)
- [Cross-harness untrusted wakes, dark](design/harnesses/approved/07-harnesses-untrusted-dark.png)
- [Cross-harness batch wakes, light](design/harnesses/approved/08-harnesses-batch-light.png)

### Approved harness details

- [Pi message rows, dark](design/harnesses/approved/pi-messages-dark.png)
- [Pi tools and status bar, dark](design/harnesses/approved/pi-tools-and-bar-dark.png)
- [Pi send results and wake cards, dark](design/harnesses/approved/pi-send-wake-dark.png)
- [Pi send results and wake cards, light](design/harnesses/approved/pi-send-wake-light.png)
- [Codex and Claude wake cards, dark](design/harnesses/approved/codex-claude-wake-dark.png)
