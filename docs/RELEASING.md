# CI and releases

Cito supports direct development on `main`. Pull requests are optional. GitHub
Actions performs continuous checks on source changes and publishes a release only
when an annotated stable version tag is selected. The public DMG procedure
below applies starting with `v0.30.0`; older tags retain their own workflows.

## Workflows

| Workflow | Triggers | Effects |
| --- | --- | --- |
| `.github/workflows/ci.yml` | Push to `main`, pull request, manual run | Checks, tests, macOS and Linux candidates, and an unpublished Hub container smoke test |
| `.github/workflows/release.yml` | Push of `v*`, manual run for an existing tag | Developer ID signing, notarization, GitHub Release, install verification, Homebrew tap update, and multi-arch GHCR publication |
| `.github/workflows/pages.yml` | Authorized `workflow_dispatch` only, on `main` | Deploys `site/` only after site, release commit and installer checks pass |

The independent Pages workflow runs the site clipboard, link, anchor, and
reference checks (`node crates/cito-native/tests/support/site-clipboard.mjs`).
`python3 packaging/release.py check-pages-release` verifies local version parity
and requires the latest public stable release to have the matching tag and all
uploaded, nonempty assets: `Cito-macos-arm64.dmg`, `cito-linux-x86_64.tar.gz`,
`cito-linux-aarch64.tar.gz`, and a checksum for each archive. Before upload, the checkout’s
`HEAD` and dispatch `GITHUB_SHA` must match the commit behind that tag, not
just its version number. This is not a substitute for signature or install
verification. Dispatch Pages only after the exact latest stable release’s public installer and documented Linux/Hub distribution are verified and its instructions are supported. Pages is a separate authorized manual dispatch; promoting a release or pushing a container image does not deploy it. A normal `main` push does not deploy Pages, publish an application
release, run notarization, or update the Homebrew tap. Local development on
multiple Macs needs no Developer ID private key when formal signing happens in
Actions.

## Checks and candidates

CI uses a macOS arm64 runner, the Rust toolchain in `rust-toolchain.toml`,
Python 3.13, and Node.js 24. Python runs release tooling; Node runs the
Pi extension tests and the Pages checks. Neither is an installed Cito runtime
dependency.

CI runs:

```sh
python3 packaging/release.py check
python3 -m unittest discover -s packaging -p 'test_*.py' -v
/usr/bin/ruby -c packaging/homebrew/cito.rb
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=2
RUSTFLAGS='-D warnings' cargo build --release --locked
python3 packaging/release.py bundle build/candidate.zip
```

Tests remain headless and sandboxed. The macOS build treats Swift warnings as
errors (`-warnings-as-errors`). The candidate is relocatable, and the packaged
CLI is checked without starting the desktop UI or a real login item. Cargo
downloads are cached. The build directory remains incremental within a job;
it is not restored independently of the post-link staged binaries.

A passing run uploads `cito-candidate-<commit-sha>-<run-attempt>` for 14 days. Its
`build/candidate.zip` is the internal CI-to-release handoff, not a public
installer. The candidate is ad-hoc signed and has not been notarized. Reuse
requires a successful **push-to-main** CI run on the exact selected commit,
with exactly one completed, successful job named `Check and build arm64 candidate`
on the selected attempt. Pull-request artifacts and artifacts from other commits
are ineligible.

A matching completed run that failed blocks release, even if a later run was
successful. If the selected run is still active, release waits up to 20 minutes;
a timeout blocks release rather than permitting a rebuild. If no matching run
exists, the selected run was cancelled, or a passing candidate is unavailable,
the workflow checks and rebuilds the same commit. It never substitutes a newer
`main` commit.

## Linux CLI candidates (Phase 1)

Build and validate `cito-linux-x86_64.tar.gz` and `cito-linux-aarch64.tar.gz` on native Linux runners. The standard CI builds target glibc 2.35; the build tool accepts a native glibc baseline up to 2.36. An artifact built against 2.36 may require that version at runtime. Test on Linux kernel 5.3 or newer with `pidfd_open` available and runtime `libsqlite3.so.0`. SQLite development headers are for builds, not for installing the archive.

```sh
# Set arch to the native target: x86_64 or aarch64.
python3 packaging/release.py build-linux "$arch" dist
python3 packaging/release.py verify-linux "dist/cito-linux-$arch.tar.gz"
```

Each tarball ships `bin/cito`, the relocatable `bin/cito-mcp` shim, the `pi` agent integration (`share/cito/plugins/pi`), and the `telegram` Hub channel (`share/cito/plugins/telegram`). Verify each tarball with its `.sha256` sidecar. The Linux artifacts do not bundle `claude`, `codex`, or `antigravity` and have no GUI, auto-updater, or Homebrew Cask. The DMG and Cask procedures below are for macOS only.

Verify that an unpacked prefix can move before setup, and that setup stages the Pi integration from the new location. If a configured prefix moves, rerun setup from the new path. Use an isolated, short `CITO_STATE_DIR` (the complete socket path is limited to 107 bytes) and one profile per `CITO_PI_HOME`. The installed smoke test uses real Pi in an interactive pseudo-TTY and checks `/cito on`, wake delivery, and recovery after daemon restart. For a manual check, run `/reload` first if Pi was open during setup. Check optional `systemd --user` startup when a user manager is available; `loginctl enable-linger "$USER"` is optional for boot without sign-in. The daemon runs without either. The [Linux guide](../site/docs/guide.html#linux-cli) describes terminal setup and OIDC sign-in without a desktop.

## Hub container publication

Main CI assembles `deploy/hub/Dockerfile.release` from its Linux archive,
starts the image as a non-root user on a fresh named `/data` volume, runs
`cito hub healthcheck`, and verifies that the same volume survives a restart.
CI does not publish. The formal tagged release publishes
`ghcr.io/tefx/cito-hub` for `linux/amd64` and `linux/arm64` after the stable
GitHub Release is public, using `GITHUB_TOKEN` with `packages: write`.

Use the verified Linux archives for the exact selected commit:
`cito-linux-x86_64.tar.gz` for amd64 and `cito-linux-aarch64.tar.gz` for arm64.
The release tooling checks their sidecars and package layout, records archive
SHA-256s plus source, version and revision on the OCI index, and builds the
corresponding payload directly from each archive. The Dockerfile checks the
sidecar again before extraction; it does not recompile Rust. The image installs
only the archive’s Hub executable and bundled Telegram plugin.

The versioned `:vX.Y.Z` tag is immutable. A retry verifies the existing index
and platform manifests, commit and archive provenance, and that the pulled
payload bytes and modes match the selected archives. Reuse only on a match;
any mismatch fails the release without overwriting the tag. Verify anonymous
pulls of both platform images and their manifests before reporting success.
Keep the GHCR package public so consumers do not need registry credentials.

Only after that verification, advance `:X.Y` if the tag is the highest
published stable release in that minor, and `:latest` if it is the highest
published stable release overall (the same eligibility as GitHub Latest).
Neither alias moves backward when retrying an older release. For production,
pin the immutable `:vX.Y.Z` or its OCI index digest; use `:latest` only for
short evaluations. See [the container quickstart](../deploy/hub/README.md).

## Version preparation on main

`crates/cito-native/Cargo.toml` is the canonical product version. Prepare a normal
commit on `main` updating:

- The native crate version and the native package entry in `Cargo.lock`.
- All nine distribution manifests: the five `plugins/*/plugin.json` files
  (Pi, Codex, Claude, Antigravity, and Telegram), the two `HOST_MANIFESTS`
  (`plugins/claude/.claude-plugin/plugin.json` and
  `plugins/codex/.codex-plugin/plugin.json`), `plugins/pi/package.json`, and
  `.agents/plugins/marketplace.json` (including every nested plugin version).
- Both the `application-version` metadata and `Cito vMAJOR.MINOR.PATCH` footer
  text in all five website HTML pages, and the `# -> cito vMAJOR.MINOR.PATCH`
  example in `README.md`. Use plain, canonical footer markup with no inline
  `style` attributes on the footer, its ancestors, or its descendants.
  Update release callouts to reflect what the binaries ship.
- **Download cutover at `v0.30.0`:** Keep the public `Cito-macos-arm64.zip`
  links while `application-version` is below `0.30.0`. Starting with `0.30.0`,
  switch all 12 site download anchors (including the five header links and the
  manual download in `site/docs/guide.html`) and the `README.md` download link to
  `https://github.com/Tefx/cito/releases/latest/download/Cito-macos-arm64.dmg`.
  Remove leftover `Cito-macos-arm64.zip` download references and update the README
  and guide instructions for mounting the DMG and dragging `Cito.app` to
  Applications. Keep the header labels as **Download** and use **Download Cito
  for macOS** for the homepage hero and all page footers. Preserve the guide's
  `#installation` and `#option-2-download-cito-app-for-macos` fragments.
  `crates/cito-native/tests/support/site-clipboard.mjs` enforces the cutover
  against the website metadata. Dispatch Pages separately, only once the latest
  public release serves all required archives and checksums and supports the instructions.
- When the UI changes, refresh the matching images in `site/assets/screenshots/`
  (Menu, Directory, Activity, Agent Apps, Human Channels, and Hubs & Network).
  Check their rendered dimensions, alt text, and captions against the new images.

Update the lockfile with Cargo after changing the package version; preserve
locked dependency versions. CI uses `--locked` and checks all distribution copies
against the canonical crate version. Tests obtain the expected runtime version
from `CARGO_PKG_VERSION`.

`packaging/homebrew/cito.rb` is a **template**, not an installable development
Cask. It contains `__VERSION__` and `__SHA256__` tokens. Do not invent a future
archive checksum or copy a local-build checksum into the source tree. Release
fills both fields only after the signed, notarized, stapled DMG is final. The Cask
URL is `https://github.com/Tefx/cito/releases/download/v#{version}/Cito-macos-arm64.dmg`.
The tap stores the concrete installable Cask.

Push the version commit, wait for its CI, then tag that exact commit. For example,
if the canonical version has been updated to `0.30.0`:

```sh
git push origin main
# Wait for CI to pass for this exact commit.
git tag -a v0.30.0 -m "Release v0.30.0"
git push origin v0.30.0
```

The release workflow requires:

- A stable `vMAJOR.MINOR.PATCH` tag without leading zeroes.
- An annotated tag pointing to the checked-out commit. The workflow checks out
  the selected tag ref, not `main`.
- That commit to be reachable from `origin/main`.
- The tag version to match the native crate and distribution metadata.

Prerelease channels are not configured. Do not move an existing tag or replace
assets of an existing published version. Preparation, tagging, and runtime
configuration remain separate from internal Vectl phase and SQLite schema
versions.

## Rebuilt experience: compatibility and rollback

The preservation baseline is `v0.32.0`; the rebuilt checkout's development
version is `0.38.0`. The public `v0.32.0` installer does not contain the rebuilt UI. New optional daemon/UI fields and actions require at least a
MINOR release review (SHIP-04). Keep the release version, profile schema,
publication, and Pages dispatch separate decisions.

Before cutover, use isolated profiles to verify the current pair (rebuilt
companion and rebuilt daemon), forward migration from the previous release,
and rollback from a pre-upgrade snapshot. For the current pair, verify that
lookup-only reconciliation requires positive capability evidence and current
authority and that a late or missing receipt does not cause another publication.
Check Mark All Read and Clear History against full scoped membership, changed
membership or account, backdated arrival, and duplicate confirmation.

The `support/ui/settlement.rs`, `support/ui/capabilities.rs`, daemon Activity and
composer regressions, and `support/distribution.rs` cover producer/consumer
behavior and installed-bundle paths. Run the current-pair smoke with the rebuilt
binaries; compatibility projections do not replace it.

Older-peer fallbacks are not a cutover gate. With a previous daemon, the rebuilt
companion omits `expected_authority` and `reconcile_only` without
`composer_reconcile_only: true`. Legacy acceptance may lack a copyable reference;
an unknown outcome does not authorize a resend. Protected bulk actions require
`activity_bulk.version == 1` and the matching operation token; otherwise only
safe single-item controls remain. A legacy `activity_snapshot` is not proof
of protected capability. With a previous companion, the rebuilt daemon accepts
ordinary sends without the new fields and retains correlated legacy receipts,
`ack_signals` with `ack_all: true`, and the legacy clear operation. Protected
requests are never translated into legacy operations.

Separately exercise standalone relocation, legacy Formula migration, a Cask
upgrade/uninstall, and saved login and history. Expect compatible daemon reuse
(same major, no older release tuple), or identity-checked `SIGTERM` and clean
replacement for an incompatible daemon. Neither bundle relocation nor
ordinary Cask uninstall grants permission to purge a profile.

Before testing an upgrade, stop the relevant writers and snapshot the complete
profile, including config, credential caches, both SQLite stores and any
remaining WAL files, or use a consistent SQLite backup of each store together
with the corresponding configuration. Protect backups like credentials. Include
any separately managed Hub data only if that Hub is also in scope; a Mac
snapshot does not rewind a remote Hub. Record the original install owner,
version, and effective state directory. Upgrade a disposable copy of the profile
and verify forward migration of `config.json`, `state.sqlite`, and `hub.sqlite`,
including preserved settings, bindings, and history.

For the rollback rehearsal, stop the candidate daemon and any other writers and
preserve the post-upgrade profile separately. Restore the **pre-upgrade**
snapshot into an isolated profile, then verify it with the previous signed
`v0.32.0` binary using the original install owner.
Do not point it at a database already opened or migrated by the candidate.
Restoration will not reverse sends already accepted anywhere or restore all
later local changes. Leave uncertain sends unsent: check their durable receipt
or authoritative Hub history, and reconcile externally visible work before
resuming. Do not replay a queue or paste a draft merely because its receipt is
missing from the restored profile. A shipped fix needs a new immutable signed
release, not replacement of an existing tag or asset.

Treat `site/` and its refreshed captures as a preview until release. Keep stable
paths and fragments, version metadata, footers and download instructions aligned
with the installer. Dispatch Pages separately while `main` still points to the
latest public release commit. If `main` has moved, even to a candidate with the
same version, leave the live site in place and wait for the next matching signed
release. Recover website content through review and the same gate; never bypass
it or advertise the rebuilt walkthrough with the public `v0.32.0` download.

## Signing and notarization credentials

Configure these **Actions repository secrets** in the source repository:

| Secret | Purpose |
| --- | --- |
| `APPLE_CERTIFICATE_P12_BASE64` | Base64 representation of the exported Developer ID Application certificate and private key |
| `APPLE_CERTIFICATE_PASSWORD` | Password protecting that P12 export |
| `APPLE_SIGNING_IDENTITY` | Full `Developer ID Application: ... (TEAMID)` identity name |
| `APPLE_ID` | Apple Account email used for notarization |
| `APPLE_TEAM_ID` | Developer team identifier matching the signing certificate |
| `APPLE_APP_SPECIFIC_PASSWORD` | App-specific password for the notarization client |
| `HOMEBREW_TAP_SSH_KEY` | Dedicated, non-passphrase-protected SSH deploy key with write access only to the declared tap |

The tap is the repository named by `HOMEBREW_TAP_REPOSITORY` in the release
workflow. Its public deploy key must have **Allow write access** enabled. The
default repository `GITHUB_TOKEN` cannot push to that other repository. Do not copy a personal `gh` login token into Actions as a
shortcut. Keep an independent encrypted P12 backup for device replacement.

CI jobs receive none of these credentials. The release signing step receives the
Apple credentials; asset reuse and publication also receive `APPLE_TEAM_ID` to
verify signatures. The SSH key is scoped to tap preflight and push. Passwords travel
through standard input or native hidden prompts, not command arguments. The
release producer suppresses credential-bearing native diagnostics.

Signing uses a temporary keychain added to the user keychain search list. That
search-list step is required for private-key lookup, even when codesign also
receives an explicit keychain. Import grants access to the signing tools, and
cleanup restores the original search list and removes the temporary keychain
and exported key files. The runner is ephemeral.

## Bundle and archive verification

The outer `Cito.app` contains the launcher at `Contents/MacOS/Cito`, the native
CLI and daemon executable at `Contents/Helpers/cito-native`, the nested AppKit
companion at `Contents/Helpers/Cito.app`, and bundled plugins under
`Contents/Resources/plugins`. The nested app declares its executable in its own
`Info.plist`. The verifier checks that `Contents/Helpers/cito-ui`, used for the
Finder relocation alert, is a relative symlink to that executable. Internal
candidate checks still accept the earlier flat layout with matching Cask quit
targets. Signing and final DMG verification require the nested companion and
relative alias before the mounted CLI can run.

Candidate verification checks the app and plugin versions (including the Pi
package), artwork, and required host integration files (Codex and Claude plugin
manifests and MCP configuration, plus Claude hooks). The eight arm64 binaries
are `cito-native`, the AppKit companion, `cito-claude-hook`, and the five plugin
commands: `cito-plugin-pi`, `cito-plugin-codex`, `cito-plugin-claude`,
`cito-plugin-antigravity`, and `cito-plugin-telegram`. The verifier also checks
executable permissions (including the outer launcher) and the strict bundle
signature. The app bundle identifiers, including the nested companion's when
present, must match the Cask's quit targets.

For the final `Cito-macos-arm64.dmg`, including assets downloaded on retry,
verify the sidecar's filename and SHA-256, the image's strict signature and
exact `APPLE_TEAM_ID`, and its stapled notarization ticket before attachment.
Attach read-only with `nobrowse` at a fresh, private mount point owned by the
verifier. Check the mounted `Applications` symlink's literal target
(`/Applications`) and verify `Cito.app` for layout, versions, strict deep code
signature, and the same Team ID **before** running the packaged `Cito --version`
in an isolated environment. Always unmount the owned volume without forcing it;
never detach another mount. An unmount failure blocks reuse and publication if
verification otherwise passed, and never masks a prior verification failure.

## Release sequence

1. Validate the tag and metadata; require the scoped tap credential before any
   publication.
2. On retry, reuse existing assets only after the final DMG verification above.
3. Otherwise obtain the exact-commit `build/candidate.zip` from CI, or check and
   rebuild that source commit when no reusable candidate exists.
4. Import the Developer ID Application signing identity, validate Apple
   notarization credentials, and sign all Mach-O files and nested code bundles
   from the inside out. Sign the outer `Cito.app` last. `--deep` is used for
   verification, not release signing.
5. Copy the signed App into a clean staging directory with an `Applications`
   symlink to `/Applications`. Use `hdiutil` to create the compressed `UDZO`
   `Cito-macos-arm64.dmg` headlessly, without Finder or AppleScript, and sign
   the image with Developer ID and a secure timestamp.
6. Submit only the outer DMG to notarization, once, with a wait of up to 20
   minutes. On `Accepted`, staple and validate the ticket on the DMG itself.
   Compute `Cito-macos-arm64.dmg.sha256` **after** stapling and validation. Do
   not modify the image afterward.
7. Verify the final image and generate the Cask from its checksum, checking the
   Ruby syntax. Upload the image and sidecar to a draft GitHub Release. Before
   promotion, verify that the actual remote image and sidecar match the locally
   verified digest; asset names alone are insufficient. An older release does
   not replace a newer version as GitHub's latest release.
8. Test the actual public download through Homebrew before pushing the tap.
9. Push the verified Cask and read back the tap's `main` commit. Never force-push
   or downgrade a newer tap version.
10. Publish and verify the immutable multi-arch Hub image, then advance eligible aliases as described above. Dispatch Pages separately once the released artifacts and instructions are ready.

Release runs are serialized and never automatically cancelled by a newer run.
Ordinary CI may cancel superseded runs. There is no automatic unsigned fallback
when release signing or notarization credentials are missing.

The Homebrew test uses an isolated home/state and app directory. It verifies an
install **without `--cask`**, both command symlinks and their versions, ordinary
uninstall cleanup, and preservation of user data. It never launches the UI or
uses `--zap`. It restores the runner's local tap files afterward.

GitHub Release publication and the tap push are separate transactions. The public
Release can exist while the tap job fails. A later retry reuses those immutable
assets instead of signing/notarizing again. Install verification uses the public
release URL, not a locally substituted DMG.

## Retrying and recovery

For a tag created after this workflow was introduced, retry with its own workflow
revision and explicit tag from a checkout of the release repository:

```sh
gh workflow run release.yml --ref v0.30.0 -f tag=v0.30.0
```

Tags predating this workflow are not supported by this command. A workflow run
on a branch cannot stand in for an explicitly selected tag.

- **CI or candidate failure:** fix source through a new commit and version as
  appropriate. A failing CI result is not bypassed by rebuilding. If waiting for
  CI timed out, check the status of the exact tagged commit before retrying.
- **Notarization rejection:** inspect the Apple submission log. Correct the
  cause before another submission.
- **Notarization timeout or interrupted submission:** inspect authenticated
  `notarytool history` and the submission log first. Do not blindly rerun or
  assume a nonzero command exit means Apple received nothing. The workflow does
  not automatically resubmit an uncertain request.
- **Draft upload failure:** inspect the draft assets. A verified DMG is reused;
  its missing checksum can be reconstructed in a draft. Unexpected partial or
  mismatched state stops the workflow. No `--clobber` is used.
- **Published release / tap failure:** fix the tap credential, install failure,
  or concurrent push issue, then retry the same tag. Existing published payloads
  are not replaced.
- **Hub image failure:** retry the same tagged workflow only after diagnosing the registry, publication or provenance failure. Never move a mismatching version tag or manually rewind a floating alias. Publish a new patch if the immutable release payload itself is wrong.
- **Defective published version:** publish a new patch. If withdrawing a version,
  reconcile the Release and tap separately. Moving the tap back does not
  automatically downgrade installations that already upgraded.

Use authenticated native tools to inspect detailed Apple errors locally. Never
paste passwords, private keys, or unredacted authentication logs into issues or
agent messages. Support disclosure is opt-in: review and redact before sharing
version and install ownership, a concise reproduction, and only relevant
sanitized diagnostics. Exclude tokens, pairing codes, account subjects, private
routes, message bodies, raw state databases, and credential-bearing logs. Do not
upload the profile or backup as a diagnostic.

## Consumer and agent guidance

Use the Homebrew Cask for application and CLI ownership:

```sh
brew install tefx/tap/cito
brew upgrade --cask tefx/tap/cito
brew uninstall --cask tefx/tap/cito
```

Do not restore a same-name Formula, write unmanaged links into the Homebrew
prefix, or depend on a versioned Cellar/App path. Keep CLI consumers on the
Homebrew-managed `cito` / `cito-mcp` links. Explicit `--cask` remains supported.
Use immutable semantic release tags for non-Homebrew MCP/deployment references;
do not point production consumers at `main` or a raw commit as a substitute for
a release. An ad-hoc candidate is intended for testing, not a signed release.

The first Developer ID rollout and later changes to signing identity,
entitlements, or launch packaging need a manual first-launch check on a clean
Mac. Automated bundle/install checks do not establish Gatekeeper first-launch
behavior or replace notarization acceptance.
