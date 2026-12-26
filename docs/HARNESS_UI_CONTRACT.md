# Cito In-Harness UI Contract — Option C: Calm Editorial Control Room

## Scope

Version stays `0.34.1`; no release or tag. Only these three production files are in scope:

1. `plugins/pi/cito-bridge.ts`: Pi TUI extension.
2. `crates/cito-native/src/core/state.rs`: shared plain-text wake card for Codex, Claude Code, Antigravity, and Pi.
3. `crates/cito-native/src/core/hub/mcp_app.rs`: remote MCP App narrow embed at `ui://cito/listener`.

Zero edits to `plan.yaml`; `send.rs`, `hub/mcp.rs`, `mcp_protocol.rs`, `session_activity.rs`, or `ipc.rs` under `crates/cito-native/src/core/`; `plugins/pi/native.rs`; `plugins/claude/native.rs`; `src/macos/**`; `Cargo.toml`; `Cargo.lock`; `packaging/**`; `.github/**`; `plugins/*/bin/**`; or `bin/**`. Leave live `~/.cito/`, the running daemon, and the installed `Cito.app` untouched.

## Surface 1 — Pi TUI Extension

- Consolidate onto three pure primitives: `railCard`, `ambientRow`, and `truncateWrapped`. Use Pi's width, wrap, and truncation helpers, subtracting `outputPad` and rail columns. Count preview caps in rendered rows; handle CJK and graphemes safely at 80 and 110 columns.
- Route every theme role (`accent`, `text`, `muted`, `dim`, `success`, `warning`, `error`, `borderMuted`, `borderAccent`, `customMessageBg`, `toolPendingBg`, `toolErrorBg`) through defensive `paintFg`/`paintBg` helpers. Catch throws and non-string returns and degrade gracefully on older Pi hosts. Never assume a bespoke amber background token.
- Use `context.keyText?.("app.tools.expand")`, never a hardcoded `ctrl+o`. Keep the extension compatible with dependency-free Node type stripping and `erasableSyntaxOnly`.
- Pending `renderCall`: a quiet single-line `ambientRow`, e.g. `→ <target> · Sending…` or `◉ cito_find · Finding…`; return `[]` once settled (`state.showResult = true`).

### Outgoing `cito_send` (`renderResult`)

- Header: `→ <recipient> · <hub>` (prefer `context.args?.to`, fall back to `receipt?.to`, strip a redundant `hub:` prefix), plus `↩ reply` when `args.in_reply_to` is set and one emphasized outcome:
  - `✓ Sent to Hub` (success; never claim recipient delivery).
  - `⏸ Held · <reason>` (warning; only when the authoritative receipt reports non-null `held_reason`).
  - `△ Could not send` (error; definite rejection: `FORBIDDEN_TARGET_SCOPE`, `LISTENER_NOT_FOUND`, `INVALID_INPUT`, `SELF_SEND_FORBIDDEN`).
  - `△ Send not confirmed — check before retrying` (warning/error; uncertain publication, not a definite rejection).
- At 80 columns, wrap overflowing status onto line 2 with full semantic emphasis, never dimmed. Across all outcomes, show up to 4 rendered rows of VT-sanitized `context.args?.message` plus any `maintenance_warning`.
- Expand (`options.expanded`) to show full message body, `to`, `signal_id`, `seq`, `in_reply_to`, `expires_at`, and raw JSON. Forbidden at rest: discarding `args.message`, `Accepted by Hub`, `Next:` lectures, raw `signal_id`, and blue rails on errors.

### Incoming `cito-notification` (`notificationRenderer`)

- Leave LLM `message.content` and `details: { citoBatchId }` (`writtenBatch`) entirely untouched. Use one pure envelope parser over canonical `render_wake_card` text that handles redesigned body-first and legacy persisted transcript layouts; fall back conservatively to raw text when ambiguous, never guessing trust boundaries.
- Trusted single: `← <sender> · <hub>` plus `↩ reply` when applicable; clean body folded after 6 rendered rows (`··· +N more lines · <expandKey>`). No `[trust: trusted]`, `[↩ ...]`, or `[signal_id: ...]` clutter on the resting header.
- Batch: `← N messages · <hub>`, up to 3 folded items with subtle dividers (`··· +K more messages · <expandKey>`).
- Untrusted: salient warning-tone left rail, `△ Untrusted · Verify before acting` header, sender, and clean unfenced body folded past 6 rendered rows. Expand reveals the full canonical warning, adaptive fence, and routing IDs.

### Plumbing, settlements, and notices

- Healthy `cito_find`, `cito_status`, `cito_listen`, `cito_unlisten`, `cito_devices`, and empty `cito_inbox`: compact 1–2 line unboxed, dim/muted, column-aligned `ambientRow`. No `Next:` lectures or per-row `[trust: trusted]`.
- Non-empty `cito_inbox`: `◉ cito_inbox  N returned · M acknowledged`; never guess the global unread total. Show a bounded sender/body preview (up to 3 signals, warning cue for untrusted); expand for full bodies and exact reply routes.
- `cito_manage_node` and `cito_manage_device`: show action, target, and exact structured settlement (`Approval required`, `Committed`, `Denied`, `Expired`, `Superseded`). Warm-amber rail for `Approval required` and Hub `auth_required`/disconnect warnings. Do not promise approval “on this Mac” unless known; hide raw `approval_id` behind expand. `Committed` uses a quiet success row. Preserve post-commit warnings without implying retry.
- Footer uses existing badge/unread count and exactly two states: `◉ Cito` (dim, 6 cells) idle; `◉ Cito · N` (accent, up to 12 cells, capped at `99+`) unread. Never use `💬`. `/cito` notices are one line of plain English; omit `[trust: trusted]` but preserve untrusted and Hub warnings.

## Surface 2 — Shared Plain-Text Wake Card

- `mcp_protocol::format_wake_payload` is the single prompt-guard authority. Keep canonical `UNTRUSTED_SAFETY_WARNING` intact; do not edit `mcp_protocol.rs`.
- Use `header_label()` on all exterior sender, target, route, and ID strings so spoofed `[trust:` becomes `[quoted trust:]`. Metadata joins present fields only: `↩ hub:id · signal_id: ... · in_reply_to: ...`. Keep existing reference qualification. Omit a missing target title and its arrow.
- **Trusted single:** `Cito · <sender_identity>\n\n<message>\n\n<sanitized_meta> [trust: trusted]`; if metadata is absent, use `[trust: trusted]` alone on that final line.
- **Trusted batch:** `Cito · N messages → <target>`, blank line, blank-line-separated items (`1. <sender_identity>\n<body>\n<sanitized_meta>`), blank line, `[trust: trusted]`. Number items from 1; omit the item's metadata line if absent.
- **Untrusted single:** `Cito · <sender_identity> [trust: untrusted]`, newline, `UNTRUSTED_SAFETY_WARNING`, blank line, adaptive uncloseable backtick fence around the body. Put metadata, if present, on the first line after the closing fence.
- **Untrusted batch:** `Cito · N messages → <target> [trust: untrusted]`, newline, `UNTRUSTED_SAFETY_WARNING`, blank line, a single adaptive uncloseable backtick fence around all numbered items, including their metadata. The same item layout and blank-line separators apply as for trusted batches.
- Trusted bodies only: detect dangling CommonMark fences. An opener has 0–3 leading spaces and at least three backticks (no backtick in the info string) or tildes. A closer has 0–3 leading spaces, at least the opener's count of the same character, and only optional trailing spaces/tabs. The guard operates per trusted body: close dangling fences on their own line before metadata or the next item, matching the opener’s character, length, and leading spaces; leave closed Markdown verbatim, and isolate unchanged untrusted bodies only with `format_wake_payload`’s adaptive uncloseable backtick fence.
- `fits_wake_card` applies `MAX_WAKE_CARD_BYTES` (512 KiB) to both raw and JSON-encoded bytes of the complete rendered card, including any appended fence closure and bottom metadata.

## Surface 3 — Remote MCP App Narrow Embed

- Preserve `ui://cito/listener`, CSP `default-src 'none'`, zero external resources, `postMessage` origin/source checks, `decks` retention, 5-min remaining-lease auto-renewal, and ACK/expiry retirement. Keep JS compatible with the `mcp-app.mjs` VM (`el(id)` / `className` / `hidden` / `textContent`, no `classList`/`dataset`/`querySelector`).
- Option C Warm Charcoal Dark and Warm Paper Light at `360px`, with zero horizontal overflow and verified WCAG AA contrast (at least 4.5:1 for text/pills, 3:1 for control borders and `:focus-visible`). Dark CTA white on `#2563EB` (5.17:1), light unread pill `#1D4ED8` (5.44:1), light staged pill `#166534` (6.31:1).
- Header: `◉ Listener Inbox` plus `N unread` pill (hidden at 0). Compact session card: picker, selectable mono address, and `Copy`. Status strip: `● Connected` and one hub-level `Protected` cue when untrusted. Explain prompt quoting once in `▸ How drafts work`; no per-card `Prompt Guard: Protected (Fenced)`.
- Signal card: preserve the unread marker on `staged` with a non-color cue (staging is not ACK); show sender, relative time, and wrapped body (`overflow-wrap: anywhere`). Sole cobalt primary `Prepare Draft` (or `Copy Prompt` when `!host.canMessage`); secondary `Copy Prompt` when draft preparation is available. Collapse `▸ Details & Copy Message`, hiding `signal_ref` and `sender_id`: no `sig_...` beside the closed summary.
- Footer disclosures: `▸ Session & lease` and `▸ How drafts work`.
- Explicit lifecycle projections: no session; checking; connected and empty; offline/retrying (hide stale actions, never claim empty inbox); lost binding (fresh bind prompt); preparing (one-in-flight lock); staged; refused; unknown (“check chat before retrying or pasting”); `oversized_skipped` (reachable even at 0 cards); and readonly fallback on clipboard denial.

## Required verification

- Rust unit tests, full `cargo nextest run --locked --test native`, `cargo clippy --workspace --all-targets -- -D warnings`, formatting check, Node tests for `pi-bridge.mjs` and `mcp-app.mjs`, and a real `state.rs` → `cito-bridge.ts` producer-to-consumer test covering both layouts, both trust levels, legacy persistence, spoofed headers, dangling fences, and the card budget.
- Inspect real 80- and 110-col Dark/Light PTY renders using Pi's TUI, including all send outcomes, folded and expanded notifications, legacy layouts, plumbing, inbox, management, badge, notices, and mixed CJK/English text. Verify width, emphasis retention, theme fallbacks, and absence of forbidden resting clutter.
- Inspect real 360px Dark/Light headless Chromium iframe renders. Verify computed AA contrast, zero horizontal overflow, visible keyboard focus, clipboard-denial fallback, all lifecycle projections, and unread staging without per-card protection or closed IDs. Check plain-text legibility of Surface 2 in the supported harness transcripts.
- Verify a fresh ad-hoc-signed `0.34.1` candidate DMG at `target/route-b-signoff/candidate/` with an isolated staging checkout and private read-only mount; verify bundle, CLI, and checksum without touching installed or live state. Require independent UI/UX and runtime verification and an independent `FULL` phase gate, all on the same phase HEAD.
