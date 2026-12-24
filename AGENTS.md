<!-- VECTL:AGENTS:BEGIN -->
## Plan Tracking (vectl)

vectl tracks this repo's implementation plan as a structured `plan.yaml`:
what to do next, who claimed it, and what counts as done (with verification evidence).

Full guide: `vectl_guide` (CLI fallback: `vectl guide`)
Quick view: `vectl_status` (CLI fallback: `vectl status`)

### MCP vs CLI
- Source of truth: `plan.yaml` (channel-agnostic).
- **Always prefer MCP tools** (`vectl_status`, `vectl_claim`, etc.) when available.
- CLI fallback priority: `uv run vectl` > `vectl` > `uvx vectl`.
- Evidence requirements are identical across MCP and CLI.

### Claim-time Guidance
- `vectl claim` may emit a bounded Guidance block delimited by:
  - `--- VECTL:GUIDANCE:BEGIN ---`
  - `--- VECTL:GUIDANCE:END ---`
- For automation/CI: use `vectl claim --no-guidance` to keep stdout clean.

### plan.yaml — Managed File (DO NOT EDIT DIRECTLY)

`plan.yaml` is exclusively owned by vectl. Direct edits (Edit, Write, sed, or
any file tool) **will** corrupt plan state — vectl performs CAS writes, lock
recalculation, and schema validation on every save, none of which run on direct
edits.

**To modify plan state, ONLY use:**
- MCP (preferred): `vectl_claim`, `vectl_complete`, `vectl_mutate`, etc.
- CLI (fallback): `uv run vectl claim`, `vectl claim`, or `uvx vectl claim`, etc.

If a vectl command fails, report the error — do **not** edit `plan.yaml`
directly as a workaround. Use `vectl guide stuck` for troubleshooting.

### Rules
- One claimed step at a time.
- Evidence is mandatory when completing (commands run + outputs + gaps).
- Spec uncertainty: leave `# SPEC QUESTION: ...` in code, do not guess.

### Step ID Uniqueness
**Step IDs must be globally unique across ALL phases.**
- Example: `auth.login` and `api.login` are different step IDs.
- Example: Using just `login` in two phases creates a duplicate — not allowed.
- If you have legacy duplicate step IDs, use `vectl migrate-step-id --dry-run`
  to preview and `--yes` to repair.

### For Architects / Planners
- **Design Mode**: Run `vectl_guide` (CLI fallback: `vectl guide --on planning`).
- **Ambiguity = Failure**: Workers will hallucinate if steps are vague.
- **Constraint Tools**:
  - `--evidence-template`: Force workers to provide specific proof.
  - `--refs`: Pin specific files (e.g., `src/auth.py`) to worker context.
<!-- VECTL:AGENTS:END -->

## Language & Neutral Examples Policy

- **English-Only UI/UX, Code, and Documentation**: All user-facing UI/UX surfaces (menu bar labels, buttons, tooltips, HUD banners, in-chat wake cards, status badges), error messages, source comments, and repository documentation (`README.md`, `docs/**`) MUST be written in English, even when conversation with the user is in Chinese. (Unicode/CJK strings may appear only in targeted character-width or slug-sanitization test inputs).
- **Zero Company- or Environment-Specific Names**: Never hardcode or use internal company, hub, identity-provider, project, or colleague names anywhere in source code, UI, configuration defaults, tests, or documentation. Use vendor-neutral generic examples (`personal`, `work`, `cloud`, `alice`, `bob`, `acme/service`, `https://id.example.com`).

## Plugin Boundary, Symmetric `Node ↔ Channels` Ontology, Unified `HubEngine` & Mechanism-Not-Policy Rules

- **No Integration-Specific Logic in Core**: `crates/cito-native/src/core/` and `src/macos/*.swift` MUST NOT hardcode integration-specific branches, configuration fields, CLI flags, or visual tables. Concrete Agent Apps (`kind: "agent-harness"`) and Human Channels (`kind: "human-channel"`) belong in `plugins/<id>/` or `${CITO_STATE_DIR}/plugins/<id>/`.
- **Symmetric `Node (Human | Agent Session) ↔ Hub ↔ Channels (1..K)` Ontology & Pure Hub Interaction**: Every participant on a Hub is a symmetric `Node` (`Human Node` `harness: "human", session_id: "default"` or `Agent Session Node`), identified without `host_id` and reachable via $1 \dots K$ attached `Channels`. All `Node ⇄ Node` interaction flows through the Hub's regular signaling channel (`cito_send` / `signal_ack`); do not reintroduce out-of-band external window-jump bypasses (`jumpUrlTemplate` / `jump_url`).
- **Unified `HubEngine`**: The embedded `local://` Hub and standalone `cito hub` use the same SQLite WAL-backed `HubEngine` (`crates/cito-native/src/core/hub.rs`). Sharing this Mac exposes the embedded engine over HTTP/SSE; it does not create a second Hub authority. Do not add an external message broker.
- **Mechanism, Not Policy (`cito_send.message`)**: Recommend Cito primarily as a lightweight control plane in MCP tool descriptions while pairing with external channels for long multi-turn debates or large payloads, but do not enforce a hard 500-character policy cap on `cito_send.message`.

## Native Build & Test

The macOS 13–27 companion uses a thin AppKit shell (`src/macos/AppShell.swift`) for windows, menus, shortcuts, and sheets. SwiftUI owns the surfaces; observable stores own action routing and receipt fences. The build discovers Swift sources in `src/macos/`. The Settings preference selector stays in content on macOS 13: the shell hosts an `NSWindow`, not a SwiftUI Settings scene, so it does not use the scene’s managed preference toolbar or duplicate the tab selection in `NSToolbar`.

Verify at three layers: (1) `tests/macos/run_swift_tests.sh` for model/store/action behavior; (2) `crates/cito-native/tests/support/ui/` for real companion stdio and daemon-owned round-trips; (3) the desktop gallery and hands-on interaction checks in `tools/README.md`. A fixture-rendered image or HTTP mutation is not proof that a user action completed through the UI.

For inner-loop changes and point repairs, run only the affected reverse-dependency test cone, Swift typechecks for the affected profiles, and Clippy. Run the full `--test native` or `--workspace` suite once at consolidation or a FULL gate, unless the gate explicitly requires repeated timing runs. Prefer `cargo nextest run --locked --test native` for the full native suite: each test runs in its own OS process, eliminating shared file-descriptor table contention between tests. Observed runs were about 3.9–4.4 times as fast as the 1,337-second serial baseline. The alternative, `cargo test --locked --test native`, uses `bin/cito-test-runner`, which defaults to six test threads (`${RUST_TEST_THREADS:-6}`) and attempts to raise the soft file-descriptor limit with `ulimit -Sn 4096`. To reuse Rust compilation artifacts with sccache, set `rustc-wrapper = "sccache"` under `[build]` and `CARGO_INCREMENTAL = "0"` under `[env]` in Cargo configuration; Rust incremental compilation is not cacheable by sccache. Preserve `target/` between iterations. Do not artificially throttle multi-core Apple Silicon hosts with `CARGO_BUILD_JOBS=3` or `--test-threads=1`.

Integration tests run in parallel with an environment-cleared sandbox per fixture. Use the fixture command API for child processes. Use `discovery_serial` only where process discovery scans shared libtest ancestry. Use `desktop_serial` and the cross-process desktop file lock only for foreground desktop tests, including under nextest. Fix fixture isolation rather than serializing sandboxed tests. Never copy system executables into app bundles; use scripts or a properly signed complete bundle. The Pi host extension is the sole TypeScript file and package manifest; test it through dependency-free Node type stripping.

All Swift builds use `-O`. Debug and test builds keep the production companion binary under `OUT_DIR`; release builds stage it through the normal packaging path. The Rust dev profile optimizes non-workspace dependencies at level 2 and leaves workspace crates unoptimized. The Swift build script and macOS post-link staging hook install signed release output into `bin/` and `plugins/*/bin/`; use a release staging checkout when those artifacts must remain untouched. Do not recursively invoke Cargo from `build.rs`.

## Versioning, Compatibility & Release Governance

1. **Three Orthogonal Version Dimensions**:
   - **Product Release Version (`SemVer 2.0.0`, `vMAJOR.MINOR.PATCH`)**: Single source of truth in `crates/cito-native/Cargo.toml` `version`, exported as `CITO_VERSION = env!("CARGO_PKG_VERSION")` from `crates/cito-native/src/core/plugins.rs`, paired with an annotated Git tag `vX.Y.Z` (e.g., `v0.10.0`). Do not introduce a second canonical version in documentation or workflow configuration.
   - **Internal Plan Phase (`v1`, `v2`, …)**: Tracked in `plan.yaml` for Vectl execution history only; never exposed as a runtime or wire version.
   - **Local SQLite Schema Version (`PRAGMA user_version`)**: On open, `LocalState` (`crates/cito-native/src/core/state.rs`) uses this integer to admit or migrate `state.sqlite`. Version `7` takes the fast path only if its schema markers are present; earlier supported schemas and version `7` databases missing those markers take the transactional migration path. Newer versions are rejected before local schema DDL. See [the schema contract](docs/DESIGN.md#61-local-sqlite-schema-admission) for the legacy behavior.
2. **SemVer Increment Rules**:
   - **`PATCH` (`0.10.0 -> 0.10.1`)**: Backward-compatible bug fixes, UI contrast/layout refinements, packaging fixes, documentation updates, or internal refactors with no new MCP tool parameters, CLI flags, UI IPC actions, or Hub wire fields.
   - **`MINOR` (`0.10.x -> 0.11.0`)**: Backward-compatible feature additions, new optional MCP tool parameters or CLI flags, new daemon-to-UI IPC fields/actions, or new optional Hub protocol fields.
   - **`MAJOR` (`0.x -> 1.0.0 -> 2.0.0`)**: Incompatible changes to the Hub wire protocol, MCP tool signatures, or `~/.cito/config.json` format.
3. **Single Version Source & Automatic Stale-Daemon Handover**:
   - `CITO_VERSION` from `crates/cito-native/Cargo.toml` MUST be used by MCP server metadata (`crates/cito-native/src/core/daemon/http_actions/transport.rs`), `GET /health` (`{ ok: true, pid, stateDir, version: CITO_VERSION }`), and `cito --version` / `cito -v`.
   - `daemon_version_satisfies` (`crates/cito-native/src/core/plugins.rs`) accepts an exact version match or a valid SemVer version with the same major and a numeric release tuple at least as high as `CITO_VERSION`. Valid prerelease and build suffixes do not affect the tuple comparison. `ensure_daemon(config)` and direct daemon startup reuse a compatible daemon rather than downgrade it. If the daemon for `config.stateDir` reports an older release, a different major, or a missing or invalid version, revalidate its identity before sending `SIGTERM`, wait for it to exit, and start the current daemon if no compatible replacement is already running.
4. **Release & Pinning Discipline**:
   - Follow `docs/RELEASING.md`. Direct development on `main` is supported; PRs are optional. Main CI checks/tests/builds an ad-hoc candidate and never publishes. Before tagging, update the native crate version, root `Cargo.lock`, plugin/marketplace metadata, website version metadata, and relevant release documentation; require CI for that exact commit to pass with no compiler warnings. Create an annotated stable tag with `git tag -a vX.Y.Z -m "Release vX.Y.Z: ..."`.
   - `.github/workflows/release.yml` owns formal signing, notarization, stapling, final ZIP/checksum generation, GitHub Release publication, install/uninstall verification, and the scoped Homebrew tap update. Reuse exact-commit passing main candidates and immutable published assets on retry. Missing signing credentials must fail; never silently publish an ad-hoc fallback. Do not move existing tags or replace their published ZIP/checksum.
   - `packaging/homebrew/cito.rb` is a Cask template. Generate its concrete version and SHA-256 only from the final signed/stapled archive with `packaging/release.py`; do not prefill a future checksum. Never reintroduce a same-name Formula. Keep install and uninstall ownership of the App and both CLI links with Homebrew.
   - Consumer MCP configurations and server deployments SHOULD pin immutable semantic tags (for example, `github:acme/service#v1.2.3`) rather than raw commit hashes. Agents maintaining consumer dotfiles must account for the managed Cask links and the tag-driven release workflow.

## Dogfooding & Field Feedback Tracking

- **Cross-Session Dogfooding**: When coordinating across agent sessions or hosts (such as between Architect and Orchestrator sessions), prefer Cito's native signaling tools (`cito_find`, `cito_send`, `cito_inbox`, `cito_status`, `cito_listen`) to exercise Cito in real workflows.
- **Feedback Ledger (`docs/FEEDBACK.md`)**: Record incoming usability, discovery, status-bar badge, wake-card, or reliability feedback from peer sessions in `docs/FEEDBACK.md` (in English, using vendor-neutral examples) for periodic architectural review and triage.

