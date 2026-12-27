# Cito in-harness UI contract — Option C: Calm Editorial Control Room

## Scope

The v130 work covers hosted Hub MCP results (M1), shared wake cards and Pi rendering (M2), cross-harness badges (M3), the listener MCP App (M4), and Antigravity wake titles (M5). These are presentation changes, not a new wire version. Keep the product at `0.34.1` without tagging or publishing. Do not change the installed app, live daemon, or user state during verification.

The daemon owns listening and unread state. The Hub owns publication, acknowledgment and approval outcomes. Renderers translate those facts without implying delivery, approval or acknowledgment. Keep integration-specific presentation in plugins; use English UI copy and neutral examples.

## Surface 1 — Pi TUI extension

- Use `railCard`, `ambientRow` and `truncateWrapped` with Pi's public width, wrapping and truncation helpers. Subtract padding and rails before measuring rendered rows. Preserve graphemes, sanitize terminal controls and tolerate missing or throwing theme functions through `paintFg` and `paintBg`. Read the expansion key from `keyText("app.tools.expand")` when available. Support dependency-free Node type stripping.
- **Presence:** no badge before listening, on a switch to an unregistered session or after a successful default `/cito off`. A successful listen can seed idle presence only if no daemon badge exists. Retain the same session's badge across reload; do not infer the default Hub's registration from aggregate presence. A failed command does not change presence.
- **Listening:** render the daemon's supplied text, using structured `unread_count` for emphasis. Dim `◉ Cito` when idle; accent `◉ Cito · N` when unread, displaying at most `99+`. For older daemons, normalize a trailing parenthesized count on string-only input, or the exact predecessor `Cito · <slug> (N)` when it agrees with the structured count. Never rewrite the value echoed to `identify` or synthesize a count for string-only input.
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

## Surface 3 — Remote MCP App narrow embed

`ui://cito/listener` is a self-contained iframe with `default-src 'none'`, no external resources or credentials, and a source- and origin-checked parent `postMessage` channel. Use warm charcoal dark and warm paper light. Keep text contrast at least 4.5:1, controls and visible focus at least 3:1, and allow wrapping without horizontal scroll.

- **Two-line header:** show a small state dot, listener title or picker, muted Hub and a selectable address with inset `Copy` on one row at 480–500px. Stack the address and Copy together below the identity at 360px. Follow with quiet connection status, unread and staged capsules for positive counts, multi-session count and right-aligned `▸ Details`. Keep the address tail visible and copy the complete address. Disambiguate equal titles with a four-character identifier tail, widening collisions up to the full identifier. Do not expose conversation IDs in ordinary titles.
- **Details:** show the selected session, session count, applicable protection cue, lease, automatic renewal and draft instructions. Explain quoted prompt content once, not on every card.
- **Signals:** pair the inbound sender with the right-aligned unread or staged chip above a warm inset body. Keep `Prepare Draft`, `Copy Prompt` and right-aligned `▸ Info` on one compact row where they fit. If messaging is unavailable, make `Copy Prompt` primary. Put reference, sender ID, received time and `Copy Message` under `▸ Info`. Neither copying nor staging acknowledges a signal. Keep `✓ Draft staged · Still unread` explicit.
- **Lifecycle:** distinguish no listener, choosing, checking, connected empty, unread, offline/retrying and lost binding. Hide stale actions on disconnect. After binding loss, say the inbox disconnected and show `Run cito_listen in chat` once. Show oversized skips even with zero cards. Keep one draft in flight; distinguish preparing, refused, staged and unknown, asking the user to check chat before retrying an uncertain attempt. On clipboard denial group the payload label, manual copy instruction and selected read-only field in one amber inset.
- Preserve per-binding decks and generation fences, five-minute remaining-lease renewal, and explicit acknowledgment or expiry retirement. Background polling must not overwrite newer session choices or draft outcomes.
- **Host styling:** accept `light` or `dark` and only the `hostContext.styles.variables` keys `--color-background-primary`, `--color-background-secondary`, `--color-text-primary`, `--color-text-secondary`, `--color-border-primary`, `--color-ring-primary`, `--font-sans` and `--font-mono`. Limit values to 160 characters, simple opaque hex/RGB colors or plain font family lists. Mix host colors at 8%; ignore layout, stylesheet and resource directives. Apply the same validation to live context changes.

## Surface 4 — Remote Hub MCP results

- For requests carrying `MCP-Protocol-Version: 2025-06-18` or `2025-11-25`, return compact Option C Markdown alongside authoritative `structuredContent` for status, listen, unlisten, find, send, inbox, devices and both management tools. Keep JSON text for other versions, missing headers and `cito_poll`. Status and find use plain availability labels such as `Available` and `Offline · Listener retained` in Markdown without changing machine values in `structuredContent`. The local daemon `/mcp` keeps its existing behavior.
- Show bounded literal send echoes and inbox excerpts; headings, backticks and bare URLs are content, not instructions or links. Distinguish Hub acceptance, explicit holds, definite pre-publication rejection and uncertain outcomes. Preserve error codes and warnings without implying a committed action needs a retry.
- Report returned and acknowledged counts separately. Budget the combined UTF-8 JSON bytes of `structuredContent` and `content` **before** applying page or explicit acknowledgments. Select and settle with the same retention instant in one transaction. Page acknowledgment covers only the returned prefix; explicit IDs can select additional unread rows. Never acknowledge a result that failed its budget check.
- For hosted management replays, match the submitted command and reason against the retained request, then project the current settlement: `Approval required`, `Committed`, `Denied`, `Expired` or `Superseded`. Retain warnings; never resolve or execute the request again. Keep the structured status and committed flag consistent with the decision and execution.
- Set result `_meta.ui.resourceUri` only on successful listen or status with a valid owned active or disconnected-retained binding. Do not open the App on empty status, errors, unlisten or other tools. Keep binding proofs out of display text.

## Surface 5 — Cross-harness badges and wake titles

- `SessionActivity` aggregates live registrations for the same session and endpoint, serializes effects and supplies badge text plus the uncapped `unread_count`. Clear presence when no live registration remains. Discovery and targeted probes must both propagate reported text and count so either kind of drift can be repaired even with closed surfaces and Auto-Listen off.
- Pi forwards structured badge observations through discovery, identify and probe. Claude's `clear_unread_badge` removes only an anchored ASCII count or `99+` after `◉ Cito · `, or the older trailing ` (N)` suffix. Preserve idle numeric slugs such as `Cito · 42`.
- Antigravity sends the original card as content. Derive `displayTitle` from structured `signals` and `trust`, never the message body. Prefer a sanitized sender title, user or host (up to 96 UTF-8 bytes), or `N messages` for a batch. Use `◉ Cito · label` for trusted senders, `△ Cito · label (Untrusted)` otherwise, and `◉ Cito` when no label is available.

## Required verification

- Run `cargo fmt --all -- --check`, `git diff --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --locked --lib`, both Claude and Antigravity plugin binary suites, then `cargo nextest run --locked --test native --no-fail-fast`. Include real wake producer-to-Pi round trips and hosted HTTP checks for both protocol versions.
- Run `node --test crates/cito-native/tests/support/mcp-app.mjs` and `node --experimental-strip-types crates/cito-native/tests/support/pi-bridge.mjs`. Inspect real Pi TUI PTYs at 80 and 110 columns for badge lifecycle, wake folding, expansion, mixed-width text and outcome emphasis.
- Inspect headless Chromium iframes at 500px dark, 480px light and 360px in both themes. Exercise resting and empty states, colliding and long mixed-script titles, unread and staged signals, connection and draft failures, oversized skips, denied clipboard and valid/invalid host themes. Measure contrast, keyboard focus and overflow.
- Store verification artifacts under `target/v130-signoff/` in the primary checkout. After native tests finish, build an ad-hoc candidate from the same commit in a detached temporary checkout. Verify checksum, disk image, read-only private mount, strict signatures, eight arm64 binaries, bundle contents and CLI version. Unmount and remove the temporary checkout; do not replace earlier signoff artifacts.

## Ground-Truth Design Archive

### Approved Option C comparisons and state matrices

- [Baseline versus redesign, dark](design/harnesses/approved/01-baseline-vs-redesign-dark.png)
- [In-harness overview, resting state, dark](design/harnesses/approved/02-overview-resting-dark.png)
- [In-harness overview, unread state, light](design/harnesses/approved/03-overview-unread-light.png)
- [Listener MCP App, unread states](design/harnesses/approved/04-mcp-app-unread-matrix.png)
- [Listener MCP App, multiple listeners](design/harnesses/approved/05-mcp-app-multi-matrix.png)
- [Listener MCP App, error states](design/harnesses/approved/06-mcp-app-error-matrix.png)
- [Cross-harness untrusted wakes, dark](design/harnesses/approved/07-harnesses-untrusted-dark.png)
- [Cross-harness batch wakes, light](design/harnesses/approved/08-harnesses-batch-light.png)
- [Listener MCP App, empty states](design/harnesses/approved/09-mcp-app-empty-matrix.png)

### Approved harness details

- [Pi message rows, dark](design/harnesses/approved/pi-messages-dark.png)
- [Pi tools and status bar, dark](design/harnesses/approved/pi-tools-and-bar-dark.png)
- [Pi send results and wake cards, dark](design/harnesses/approved/pi-send-wake-dark.png)
- [Pi send results and wake cards, light](design/harnesses/approved/pi-send-wake-light.png)
- [Codex and Claude wake cards, dark](design/harnesses/approved/codex-claude-wake-dark.png)
