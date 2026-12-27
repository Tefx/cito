# Native screenshot gallery

The gallery starts a separately compiled `cito-ui` with `--daemon-stdio` and feeds it synthetic daemon projections. It uses the real SwiftUI companion and WindowServer; it does not start a daemon, contact a Hub, execute changes, or exercise real delivery. Run the real daemon/companion checks separately (see [verification](../docs/DESIGN.md#81-verification-must)).

## Validate without a desktop

```sh
python3 -m py_compile tools/*.py
python3 tools/capture_screenshots.py --validate-fixture
python3 tools/capture_screenshots.py --dry-run
```

## Capture 36 scenarios

Use a disposable macOS desktop account, a 2× Retina display, a build containing the complete native surfaces, Python 3.9+, Pillow 10.1+ and the Swift compiler. Authorize Screen Recording for the invoking terminal beforehand. Do not use the installed application, a desktop containing private material, or one with another app already using Cito's shortcut. The script does not grant permissions or change global settings.

```sh
python3 tools/capture_screenshots.py --ui-binary /path/to/build/cito-ui
```

The tool opens a separate fixture companion for each shot. Use the displayed instructions to invoke the production shortcuts and controls, resize windows and stage menus or sheets. Prepare the solid desktop backdrops, appearance and accessibility settings in the disposable account and restore them afterward. After arming a shot, you have eight seconds by default (`--delay` overrides it) to return to and point inside the target window, away from an open menu or sheet. Use a neutral pointer location that does not expose unwanted tooltips. For popovers and overlays, the tool captures the actual screen region, so other visible content must not overlap the crop. Review the PNG at the reported path without closing the fixture companion; type `yes` only if the intended scenario is present and the capture contains no private content. Retake or abort rather than accepting a placeholder or incorrect appearance. An incomplete capture is not sign-off.

The default output is `target/route-b-signoff/screenshots/`. Use a clean `--output-dir`, such as `target/route-b-signoff/screenshots-v125/`, to preserve the comparison baseline. The tool refuses to overwrite existing gallery artifacts and never updates published screenshots automatically. The original PNGs remain at 2×; `contact-sheet.png` is a separate four-column preview. `capture-manifest.json` records window IDs, point and pixel sizes, and image digests.

Compare a04 and a06 at the same popover width: only the fleet changes between the top and bottom of its scroll range. Check that the attention strips, Inbox count, Quick Search, Settings, and Quit stay visible, and that discovery shows the reload command plus at most eight candidates despite the total of twelve. Compare d01 (healthy and repair rows, guide absent) and d05 (explicitly opened guide). In d02, verify the paired destination has one account label and no editor, pairing instructions, or Save; the reusable destination offers Link before editing. Compare stopped and running sharing in d06 and d07, with Sharing Options collapsed. B02 shows row-level Listen and a read-only Inspector, c01 shows the consequence before the requester and a collapsed Technical Details section, and d04 shows the content-fitted update sheet. D11 shows a complete, non-mutating Invite Review with a masked token notice. Compare d12 (passive failure with check and install recovery), d13 (correlated check refusal) and d14 (correlated install refusal). D15 shows the environment-managed host name and the expanded read-only Agent Management policy.

## Option C configured gallery (dark and light)

Use a clean output directory in the primary checkout, not under the active worktree. The paired gallery covers the nine-agent fleet (calm and attention), the Directory inspector and pinned draft, approval and Reply in the Inbox with 97 messages, three Settings tabs, both fitted sheets, the How Cito Works guide, and the Search Directory help content. The help capture renders the production popover body without its native attachment or arrow. Captures are AppKit backing stores at 2×, not WindowServer or accessibility recordings. The four `-status.png` crops show the production C-relay artwork and unread projection separately from the popover; they are not real menu-bar captures.

```sh
out=/absolute/path/to/primary-checkout/target/route-b-signoff/screenshots-v126
uv run --no-project --with pillow python3 tools/capture_screenshots.py --offscreen --option-c --output-dir "$out"
uv run --no-project --with pillow python3 tools/capture_screenshots.py --audit-only --option-c --output-dir "$out"
```

Inspect both appearances at full size. In the calm popover, check that the folded device retains its Auto switch and overflow without its session rows. In the attention capture, check the consequence and the sole filled approval button. In the Inbox, check that Deny is separated, Approve & Trust is secondary, and the technical details are hidden. In Settings, check for a single account label and Connected badge, no manual destination editor or pairing hint, a Repair action rather than Connect, and no Sharing port or Prompt Guard outside the disclosure. The viewport sizes and build-specific pixel pairs are in the manifest and sample file. The Swift runner separately compares actual Settings backings while changing hidden fixture fields; visible state changes serve as positive controls. The macOS fixture cannot track native menus or prove a click, window attachment, or external delivery.

## Locked desktop fallback (legacy scenarios)

```sh
python3 tools/capture_screenshots.py --offscreen --output-dir /path/to/clean/output
```

To add only the N13 editor PNG to an existing sign-off directory without changing earlier images, the contact sheet, or reports:

```sh
python3 tools/capture_screenshots.py --offscreen --shot d16 --output-dir /path/to/existing/output
```

D16 opens the production credentials editor on a ready Hub Service by triggering the real SwiftUI button action in-process. Check that the Bot Token field has no exposed value, that `Delivery Mode` shows `Alerts Only (Shared Bot) (environment)` as text without a picker, and that Cancel and Save Service are visible. The fixture supplies the environment override; it does not read or change the real environment or submit credentials.

The fallback compiles the production view and store sources into a separate gallery executable. It renders the same fixtures using AppKit view backing stores at two pixels per point, with the native effect view available in the host. It does not read desktop pixels, inject input, or launch the installed companion. A06 moves the actual fleet clip view to the bottom without synthesizing a wheel event. The manifest records live-only gaps such as desktop vibrancy, a tracking menu, sheet attachment, or system accessibility settings. Do not use those images to certify window focus, the first keystroke, marked-text IME handling, shortcut delivery, caller restoration, or display/Space placement. A tracking menu's item text has no backing-store sample; leave that check unsampled rather than substituting unrelated text. On an unlocked test desktop, use the compiled companion to check those paths in that order, including `⌘2` from Settings and a copy from a different frontmost application.

The offscreen gallery also renders six supplementary contrast targets under `controls/{light,dark}/`: `b03.png` follows a simulated committed send with a maintenance warning, `c02.png` shows the Reader Actions ellipsis, and `sharing.png` shows the stopped sharing disclosure. Remove is no longer inline; inspect it in the stock tracking menu on a live desktop. `--audit-only` rechecks these pixel pairs in `controls/contrast-report.json` alongside the main report. Capture success means the files were rendered, not that contrast passed. The supplemental samples do not exercise real mutations. Legacy coordinates are retained for older captures; review and re-annotate them before auditing a new legacy render after the Option C redesign. The stock tracking menu remains unsampled offscreen.

Long titles and routes may elide, especially in the 360 pt popover and in split Directory. Menu title and subtitle tooltips retain the full identity; Directory rows have tooltips and the Inspector exposes the full selectable title and address. The c04 fixture reviews three current-account records. Protected Clear History hides all three from local history and acknowledges the two unread messages; none are skipped. The stand-alone alert is not proof of a live confirmation or settlement.

## Integration verification boundaries

- **Local Stop All:** The baseline daemon’s `unlisten_all` reads and mutates the current local enrollments and Hub Auto Listen policy. It does not compare a reviewed enrollment list. The companion keeps it unavailable rather than presenting an exact-session confirmation it cannot honor. Remote Stop All still carries the reviewed `expected_stop` data.
- **Unread counts:** `unread_count` is all-Hub, including in scoped pages and count-only state. `activity_unread_count` is the count matching the current Activity selectors. The Inbox shows those with different labels.
- **Trusted manager grants:** `session_grants` lists active grants; the same op with `revoke_grant_id` revokes one ID. The companion reviews the inventory, re-reads it after confirmation, then revokes only the reviewed IDs and stops on a changed inventory or an unconfirmed result. The frozen protocol does not provide an atomic bulk operation or a grant-generation fence against a same-ID regrant between read and write.
- **Layer 1:** The Swift suite exercises the device handoff and stale response rejection, the send-protection boundary, reader raw-copy routing, local and remote Stop All guards, global and scoped counts, channel-specific failures, and grant inventory changes. These tests do not substitute for system shortcut delivery, sheet presentation, or real services.
- **Layer 2:** Three tests exercise the daemon-owned production companion (reopen, oversized frame, and Settings reopen with delayed inventory); five other tests exercise stdio process or daemon boundaries, including replay of recorded daemon frames through the rebuilt companion for decode and EOF checks. One of the 23 baseline `ClosedLoop` cases is retained as a matching pathway (Settings reopen with delayed inventory). **0 of the remaining 22** have matching automated user-action closed loops: Menu (5), readiness/cross-surface and unread workflows (7), Directory visual placeholder (1), Settings Hub/host/invite workflows (8), and OIDC sign-in settlement (1). Some underlying store and daemon behaviors have separate coverage, but these cases still need desktop interaction for parity. An HTTP mutation, fixture frame, or rendered backing store does not prove the companion performed a user action.

## Measure contrast

The tool writes `contrast-samples.json` and an initially unreviewed `contrast-report.json`. In a pixel inspector, use the **original PNG**, not the contact sheet. For each named check, enter `[x, y]` coordinates (origin at the upper left) for the solid interior of the glyph/control and its immediately adjacent background. Avoid antialiasing fringes and translucent pixels. Add extra pairs for normal text, large text or UI components where the backdrop varies; sample the weakest areas, not just the most legible ones. Use `normal_text`, `large_text`, or `ui_component` for each check's category.

```sh
python3 tools/capture_screenshots.py --audit-only
```

Use the same `--output-dir` if you specified one at capture time. To read a retained gallery without changing it, pass `--contrast-samples /path/to/gallery/contrast-samples.json` and a separate `--output-dir` for the reports. The audit converts embedded profiles to sRGB, computes WCAG relative luminance from the PNG samples, and writes raw coordinates, sampled colors, ratios, and counts. Reviewed backing-store coordinates may move on a different OS build; inspect the original pixels before accepting them. Missing samples (including live-only tracking menu text), changed PNGs, and ratios below 4.5:1 for normal text or 3:1 for large text and meaningful UI components fail the command. Do not substitute an unrelated visible control for an unsampled native menu. These are targeted checks, not an automated accessibility certification.
