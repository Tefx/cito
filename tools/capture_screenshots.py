#!/usr/bin/env python3
"""purpose: Capture the real 18-shot macOS companion gallery for visual sign-off.
usage: python3 tools/capture_screenshots.py --ui-binary PATH; see tools/README.md.
effects: Runs only the supplied companion over private pipes, captures real windows,
         and writes PNG evidence under target/route-b-signoff/screenshots by default.
requires: Python 3.9+; live capture also needs macOS, swiftc, Pillow, an unlocked
          2× display, preauthorized Screen Recording, and a desktop operator.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from dataclasses import dataclass
import json
import os
from pathlib import Path
from shutil import copyfile
import subprocess
import sys
import tempfile
import threading
import time

from screenshot_fixture import ndjson, response, state, validate
from wcag_contrast import audit, digest, png_srgb, ratio

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUTPUT = ROOT / "target/route-b-signoff/screenshots"


@dataclass(frozen=True)
class Shot:
    key: str
    label: str
    surface: str
    appearance: str
    instructions: str
    text: str
    control: str
    overlay: str | None = None
    size: tuple[int, int] | None = None
    backdrop: int | None = None
    reduce_transparency: bool = False
    legacy_scrollbars: bool = False
    urgent: bool = False

    @property
    def checks(self):
        return {self.text: "normal_text", self.control: "ui_component", **REPAIR_CHECKS.get(self.key, {})}


REPAIR_CHECKS = {
    "a01": {"Dark popover backing on white": "ui_component"},
    "a03": {"Command-K hint": "normal_text", "Auto track vs surround": "ui_component", "Auto thumb vs track": "ui_component"},
    "b02": {"Coverage chevron": "ui_component", "Available on This Mac": "normal_text"},
    "b03": {"Coverage chevron": "ui_component", "Available on This Mac": "normal_text"},
    "c01": {"Untrusted note outline": "ui_component"},
    "c02": {"Unselected timestamp": "normal_text", "Held reason": "normal_text"},
    "c03": {"Unselected timestamp": "normal_text"},
    "c04": {"Clear History action label": "normal_text"},
    "d01": {"Selected tab text": "normal_text", "Unselected Channels text": "normal_text",
            "Remote MCP guidance": "normal_text", "Installed version": "normal_text", "Login checkbox border": "ui_component"},
    "d02": {"Selected tab text": "normal_text", "Shared Inbox guidance": "normal_text",
            "Attachment guidance": "normal_text", "Installed version": "normal_text",
            "Login checkbox border": "ui_component", "Login checkbox checkmark": "ui_component"},
    "d03": {"Suggested Hub name": "normal_text"},
}


# Reviewed glyph interior and adjacent white for the fixed 2× backing-store
# layout. WindowServer captures have separate geometry and need manual pairs.
BACKING_STORE_PAIRS = {
    "b02": {"Available on This Mac": ([57, 608], [15, 605])},
    "b03": {"Available on This Mac": ([57, 608], [15, 605])},
}


# Fixed supplemental layouts use the same 2× geometry in each appearance.
CONTROL_PAIRS = {
    "c02": {
        "Remove label": ("normal_text", [923, 243], [915, 243]),
        "Remove outline": ("ui_component", [902, 242], [908, 242]),
    },
    "b03": {
        "Sent reference": ("normal_text", [16, 161], [9, 161]),
        "Maintenance warning": ("normal_text", [15, 202], [9, 202]),
        "Dismiss label": ("normal_text", [1273, 194], [1269, 194]),
        "Dismiss outline": ("ui_component", [1246, 194], [1251, 194]),
        "Partial coverage notice": ("normal_text", [51, 278], [44, 278]),
    },
    "sharing": {
        "Listener: Stopped": ("normal_text", [1217, 1383], [1193, 1372]),
        "Active Trusted Managers: Unavailable": ("normal_text", [1205, 459], [1149, 443]),
        "Current Name: This Mac": ("normal_text", [1252, 884], [1189, 876]),
        "Account: alice": ("normal_text", [1254, 308], [1239, 291]),
        "Prompt Guard label": ("normal_text", [63, 1457], [57, 1457]),
        "Protected choice": ("normal_text", [996, 1457], [989, 1457]),
        "Prompt Guard outline": ("ui_component", [969, 1462], [975, 1462]),
        "Access label": ("normal_text", [63, 1548], [58, 1548]),
        "No Auth choice": ("normal_text", [1134, 1542], [1127, 1542]),
        "Access outline": ("ui_component", [1107, 1544], [1113, 1544]),
    },
}


@dataclass(frozen=True)
class ControlShot:
    key: str
    checks: dict[str, str]


CONTROLS = [ControlShot(f"{appearance}/{key}", {label: kind for label, (kind, _, _) in pairs.items()})
            for appearance in ("light", "dark") for key, pairs in CONTROL_PAIRS.items()]


SHOTS = (
    Shot("a01", "Dark menu on pure white", "Popover", "Dark", "Open the status popover over a pure white desktop.",
         "Session title on material", "Status control on material", backdrop=255),
    Shot("a02", "Dark menu on pure black", "Popover", "Dark", "Open the status popover over a pure black desktop.",
         "Session title on material", "Status control on material", backdrop=0),
    Shot("a03", "Light menu on dark", "Popover", "Light", "Open the status popover over a pure black desktop.",
         "Session title on material", "Status control on material", backdrop=0),
    Shot("a04", "Degraded + approval + available", "Popover", "Dark",
         "Show the Work sign-in warning, choose a pending approval, and expand Available on the same popover.",
         "Degraded warning text", "Review control", urgent=True),
    Shot("a05", "Session More menu", "Popover", "Dark", "Open a session’s native More (⋯) menu and leave it tracking.",
         "Menu item text", "More control", overlay="menu"),
    Shot("b01", "Transient Quick Search", "Directory", "Dark",
         "From another app press Control–Option–K. Search Release Review; show both distinct routes and no composer.",
         "Duplicate route context", "Search field boundary"),
    Shot("b02", "Split Directory and Inspector", "Directory", "Light",
         "Open full Directory (not Quick Search), resize to 780×520 pt, and select a row with the grouped Inspector visible.",
         "Inspector group label", "Inspector control", size=(780, 520)),
    Shot("b03", "On-demand composer", "Directory", "Light",
         "Select a messageable session; press Shift–Return. Type a draft without sending. Show intact To and expanded composer.",
         "To destination", "Composer focus boundary"),
    Shot("b04", "Narrow Directory device filter", "Directory", "Dark",
         "Resize full Directory to 540×420 pt and filter by a device; make its selected filter visible.",
         "Filtered device label", "Device filter control", size=(540, 420)),
    Shot("b05", "Reduce Transparency", "Directory", "Dark",
         "Enable Reduce Transparency in the disposable desktop account; open Directory with opaque surfaces.",
         "List row text", "Search field boundary", reduce_transparency=True),
    Shot("c01", "Urgent approval + Markdown", "Inbox", "Dark",
         "Open a split Inbox and select the v111 message. Show its code block and list, plus the urgent approval and remote note.",
         "Expiring soon text", "Urgent card outline", urgent=True),
    Shot("c02", "Held + explicit Mark Read", "Inbox", "Light",
         "Keep the v111 message unread and show both the Held pill and the explicit Mark Read action in split Inbox.",
         "Held pill text", "Mark Read control"),
    Shot("c03", "Inline reply", "Inbox", "Light",
         "Open an eligible message and activate its in-place Reply. Type an unsent draft without opening another surface.",
         "Reply destination text", "Reply focus boundary"),
    Shot("c04", "Narrow Inbox CAS confirmation", "Inbox", "Light",
         "Set Inbox below 720 pt, open a message by drilling in from its list, then open the protected bulk confirmation. Do not confirm.",
         "Confirmation scope text", "Confirmation control", overlay="sheet"),
    Shot("d01", "Settings Apps", "Settings", "Light", "Show the Apps tab, including the shortcut and app inventory.",
         "App status text", "Selected tab indicator"),
    Shot("d02", "Settings Channels", "Settings", "Light", "Show the Channels tab for the personal Hub.",
         "Personal destination text", "Channel control"),
    Shot("d03", "Settings Hubs + Hub form", "Settings", "Light",
         "Show Hubs, open Add Hub, and enter https://studio.example.com with the optional Name empty. Do not save.",
         "Hub form label", "Hub form control", overlay="sheet"),
    Shot("d04", "Update + legacy scrollbars", "Settings", "Dark",
         "Set Show scroll bars to Always in the disposable desktop account; open the Update sheet over Settings.",
         "Update version text", "Update control", overlay="sheet", legacy_scrollbars=True),
)


@contextmanager
def companion(binary, scratch, shot):
    env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "LANG") if key in os.environ}
    env.update(HOME=str(scratch), CITO_STATE_DIR=str(scratch / "state"))
    errors = []
    lock = threading.Lock()
    # These are process argument defaults, not persistent `defaults write` operations.
    stderr_path = scratch / "companion.stderr"
    with stderr_path.open("wb") as stderr, subprocess.Popen(
        [str(binary), "--daemon-stdio", "-AppleInterfaceStyle", shot.appearance], cwd=scratch, env=env,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr, encoding="utf-8", bufsize=1,
    ) as process:
        def push(frame):
            with lock:
                process.stdin.write(ndjson(frame))
                process.stdin.flush()

        def serve():
            try:
                for line in process.stdout:
                    request = json.loads(line)
                    if request["op"] == "quit":
                        with lock:
                            process.stdin.close()
                        return
                    frame = response(request, time.time_ns() // 1_000_000, shot=shot.key)
                    if frame is not None:
                        push(frame)
            except (OSError, ValueError, KeyError, TypeError) as exc:
                errors.append(str(exc))

        def check():
            if errors:
                raise RuntimeError(f"Fixture transport failed: {errors[0]}")
            detail = stderr_path.read_text(errors="replace").strip()
            if process.poll() is not None or "Invalid daemon frame" in detail:
                raise RuntimeError(f"Companion exited or rejected a projection: {detail}")

        thread = threading.Thread(target=serve, name="gallery-daemon")
        thread.start()
        try:
            push(state(time.time_ns() // 1_000_000, shot=shot.key))
            yield process.pid, push, check
        finally:
            with lock:
                process.stdin.close()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            thread.join()


def snapshot(helper, pid):
    result = subprocess.run([str(helper), str(pid)], capture_output=True, text=True, timeout=10)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or f"WindowServer probe exited {result.returncode}")
    return json.loads(result.stdout)


def rect(value):
    (x, y), (w, h) = value
    return round(x), round(y), round(w), round(h)


def contains(outer, inner):
    x, y, w, h = outer
    a, b, c, d = inner
    return x <= a <= a + c <= x + w and y <= b <= b + d <= y + h


def union(a, b):
    x, y = min(a[0], b[0]), min(a[1], b[1])
    return x, y, max(a[0] + a[2], b[0] + b[2]) - x, max(a[1] + a[3], b[1] + b[3]) - y


def locate(shot, observation):
    windows = [(window, rect(window["bounds"])) for window in observation["windows"]]
    windows = [(window, bounds) for window, bounds in windows if bounds[2] >= 140 and bounds[3] >= 60]
    cursor = (*observation["cursor"], 0, 0)
    prefix = {"Directory": ("Directory", "Quick Search"), "Inbox": ("Inbox",),
              "Settings": ("Cito Settings", "Settings"), "Popover": ()}[shot.surface]
    if prefix:
        parents = [(window, bounds) for window, bounds in windows if window["title"].startswith(prefix)]
    else:
        parents = [(window, bounds) for window, bounds in windows if 300 <= bounds[2] <= 460]
    # The operator points at the primary surface, not at the overlay or status item.
    matches = [(window, bounds) for window, bounds in parents if contains(bounds, cursor)]
    if len(matches) != 1:
        raise ValueError(f"Point inside one visible {shot.surface} window; found {len(matches)} matching windows")
    parent, bounds = matches[0]
    if shot.size:
        w, h = shot.size
        if abs(bounds[2] - w) > 4 or not h - 4 <= bounds[3] <= h + 36:
            raise ValueError(f"Expected {w}×{h} pt (allowing a native title bar); got {bounds[2]}×{bounds[3]} pt")
    if shot.key == "c04" and bounds[2] >= 720:
        raise ValueError("Compact Inbox must be narrower than 720 pt")
    if shot.reduce_transparency != observation["reduceTransparency"]:
        raise ValueError("Reduce Transparency does not match this shot")
    if shot.legacy_scrollbars and not observation["legacyScrollbars"]:
        raise ValueError("This shot requires Show scroll bars: Always")
    area = bounds
    overlay_ids = []
    if shot.overlay:
        above = windows[:windows.index((parent, bounds))]
        for window, overlay in above:
            # Native sheets overlap their parent; a native menu may adjoin its popover.
            x, y, w, h = bounds
            overlap = (x - 24 < overlay[0] + overlay[2] and overlay[0] < x + w + 24 and
                       y - 24 < overlay[1] + overlay[3] and overlay[1] < y + h + 24)
            appropriate_layer = window["layer"] > parent["layer"] if shot.overlay == "menu" else window["layer"] == parent["layer"]
            if overlap and appropriate_layer:
                area = union(area, overlay)
                overlay_ids.append(window["id"])
        if not overlay_ids:
            raise ValueError(f"No separate WindowServer {shot.overlay} found above this window")
    if shot.backdrop is not None:
        x, y, w, h = area
        area = x, y, w, h + 16
    if not any(display["scale"] == 2 and contains(rect(display["bounds"]), area) for display in observation["displays"]):
        raise ValueError("The capture must fit entirely on one 2× Retina display")
    return parent["id"], overlay_ids, area


def take(helper, pid, shot, path):
    window, overlays, area = locate(shot, snapshot(helper, pid))
    composite = shot.surface == "Popover" or bool(overlays)
    target = "-R" + ",".join(map(str, area)) if composite else f"-l{window}"
    subprocess.run(["/usr/sbin/screencapture", "-x", "-o", "-t", "png", target, str(path)],
                   check=True, timeout=15)
    image = png_srgb(path)
    if image.size != (area[2] * 2, area[3] * 2):
        raise ValueError(f"Expected a 2× WindowServer PNG for {area[2:]} pt, got {image.size} px")
    if shot.backdrop is not None:
        expected = (shot.backdrop,) * 3 + (255,)
        if image.crop((0, image.height - 4, image.width, image.height)).getcolors() != [(image.width * 4, expected)]:
            raise ValueError("The compositor crop does not have the required pure-color backdrop below the popover")
    return dict(window_id=window, overlay_ids=overlays, size_points=area[2:], size_pixels=image.size)


def contact_sheet(output, *, offscreen=False):
    from PIL import Image, ImageDraw, ImageFont

    cell_w, cell_h, gutter, caption = 440, 325, 12, 26
    sheet = Image.new("RGB", (cell_w * 4, cell_h * 5), "#17191d")
    draw = ImageDraw.Draw(sheet)
    font = ImageFont.load_default(size=15)
    for i, shot in enumerate(SHOTS):
        image = png_srgb(output / f"{shot.key}.png")
        image.thumbnail((cell_w - 2 * gutter, cell_h - caption - gutter), Image.Resampling.LANCZOS)
        x, y = (i % 4) * cell_w, (i // 4) * cell_h
        sheet.paste(image, (x + (cell_w - image.width) // 2, y + gutter), image)
        draw.text((x + gutter, y + cell_h - caption + 5), f"{shot.key.upper()}  {shot.label}",
                  font=font, fill="white")
    if offscreen:
        draw.text((2 * cell_w + gutter, 4 * cell_h + gutter), "AppKit backing-store renders", font=font, fill="white")
        draw.text((2 * cell_w + gutter, 4 * cell_h + gutter + 22), "Not live desktop captures", font=font, fill="white")
    sheet.save(output / "contact-sheet.png")


def prepare_output(output):
    if any((output / name).exists() or (output / name).is_symlink() for name in
           [*(f"{shot.key}.png" for shot in SHOTS), "contact-sheet.png", "capture-manifest.json",
            "contrast-samples.json", "contrast-report.json"]):
        raise ValueError("Output directory contains gallery files; choose a clean --output-dir")
    output.mkdir(parents=True, exist_ok=True)


def write_reports(output, evidence, *, offscreen=False):
    contact_sheet(output, offscreen=offscreen)
    (output / "capture-manifest.json").write_text(json.dumps(evidence, indent=2) + "\n")
    def checks(shot):
        pairs = BACKING_STORE_PAIRS.get(shot.key, {}) if offscreen else {}
        for label, kind in shot.checks.items():
            foreground, background = pairs.get(label, (None, None))
            yield dict(label=label, kind=kind, foreground=foreground, background=background)

    annotations = {shot.key: dict(sha256=evidence[shot.key]["sha256"], checks=list(checks(shot))) for shot in SHOTS}
    (output / "contrast-samples.json").write_text(json.dumps(annotations, indent=2) + "\n")
    audit(output, SHOTS, annotations)


def audit_controls(directory):
    annotations = {}
    for shot in CONTROLS:
        pairs = CONTROL_PAIRS[Path(shot.key).name]
        checks = [dict(label=label, kind=kind, foreground=fg, background=bg) for label, (kind, fg, bg) in pairs.items()]
        annotations[shot.key] = dict(sha256=digest(directory / f"{shot.key}.png"), checks=checks)
    (directory / "contrast-samples.json").write_text(json.dumps(annotations, indent=2) + "\n")
    if not audit(directory, CONTROLS, annotations):
        raise ValueError(f"Supplemental contrast check failed: {directory / 'contrast-report.json'}")


def capture_offscreen(output):
    if sys.platform != "darwin":
        raise ValueError("Offscreen capture requires macOS AppKit and SwiftUI")
    prepare_output(output)
    dimensions = {"Popover": (360, 0), "Directory": (700, 510), "Inbox": (790, 590), "Settings": (680, 560)}
    shot_input = []
    from screenshot_fixture import FIXED_TIME_MS
    for shot in SHOTS:
        key = shot.key
        w, h = shot.size or dimensions[shot.surface]
        if key == "d03":
            w, h = 480, 470
        elif key == "d04":
            w, h = 460, 370
        now = FIXED_TIME_MS
        snapshot_frame = state(now, shot=key)
        if key not in {"a04", "c01"}:
            snapshot_frame["pending_approvals"] = []
        request = dict(hub="", mode="directory", harness="all", harness_mode="all", request_id="offscreen")
        if shot.surface == "Settings":
            request.update(op="open_settings", hub="personal")
        else:
            request.update(op="open_directory", mode="activity" if key.startswith("c") else "directory",
                           query="Release Review" if key == "b01" else "")
        shot_input.append(dict(key=key, width=w, height=h, dark=shot.appearance == "Dark", opaque=shot.reduce_transparency,
                               state=snapshot_frame, response=response(request, now, shot=key)))
    with tempfile.TemporaryDirectory(prefix="cito-gallery-") as tmp:
        scratch = Path(tmp)
        binary = scratch / "offscreen-gallery"
        sources = sorted(p for p in (ROOT / "src/macos").glob("*.swift") if p.name != "main.swift")
        subprocess.run(["/usr/bin/swiftc", "-O", "-warnings-as-errors", "-target", "arm64-apple-macos13.0", *sources,
                        ROOT / "tools/offscreen_gallery.swift", "-o", binary], check=True, timeout=180)
        subprocess.run([binary, output], input=json.dumps(shot_input), text=True, cwd=scratch,
                       env={"HOME": tmp, "CITO_STATE_DIR": str(scratch / "state")}, check=True, timeout=30)
    exceptions = {"a01": "Flat white surround; desktop compositing unproven.",
                  "a02": "Flat black surround; desktop compositing unproven.",
                  "a03": "Flat black surround; desktop compositing unproven.",
                  "a05": "Base popover only; a tracking NSMenu is not in the view backing store.",
                  "b01": "Search results only; activation, shortcut and input unproven.",
                  "b05": "Opaque AppKit host; the system Reduce Transparency setting was not changed.",
                  "c04": "Native alert content only; attachment to the compact Inbox unproven.",
                  "d03": "Hub editor content with a valid URL and synthetic name preview; sheet attachment unproven.",
                  "d04": "Update content only; sheet attachment and legacy scrollbar setting unproven."}
    evidence = {}
    from PIL import Image
    for shot in SHOTS:
        path = output / f"{shot.key}.png"
        image = png_srgb(path)
        if shot.backdrop is not None or shot.key == "c04":
            # Display transparent native backing-store pixels on a flat surround.
            # No desktop pixels are captured or inferred.
            gray = shot.backdrop if shot.backdrop is not None else 241
            canvas = Image.new("RGBA", (image.width, image.height + (32 if shot.backdrop is not None else 0)),
                               (gray, gray, gray, 255))
            canvas.alpha_composite(image)
            canvas.save(path)
            image = canvas
        w, h = image.size
        if not w or not h or w % 2 or h % 2:
            raise ValueError(f"Invalid 2x bitmap dimensions for {shot.key}")
        evidence[shot.key] = dict(label=shot.label, appearance=shot.appearance, source="AppKit backing store (not live capture)",
                                  notes=exceptions.get(shot.key), size_points=[w // 2, h // 2], size_pixels=[w, h], sha256=digest(path))
    write_reports(output, evidence, offscreen=True)
    audit_controls(output / "controls")
    print(f"Rendered {len(SHOTS)} 2x backing-store images in {output}. See the manifest for live-only gaps.")


def capture(args, output):
    if sys.platform != "darwin" or not sys.stdin.isatty():
        raise ValueError("Live capture requires an interactive macOS Retina desktop")
    binary = args.ui_binary.resolve(strict=True)
    if binary.is_relative_to(Path("/Applications/Cito.app")) or not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("Use a separately built executable, not /Applications/Cito.app")
    prepare_output(output)
    evidence = {}
    with tempfile.TemporaryDirectory(prefix="cito-gallery-") as tmp:
        scratch = Path(tmp)
        helper = scratch / "window-snapshot"
        subprocess.run(["/usr/bin/swiftc", str(ROOT / "tools/window_snapshot.swift"), "-o", str(helper)],
                       check=True, timeout=90)
        snapshot(helper, 0)  # Fail before starting the companion if screen recording isn't authorized.
        for shot in SHOTS:
            print(f"\n{shot.key.upper()} — {shot.label} ({shot.appearance}; {shot.surface})")
            print(shot.instructions)
            input("Prepare this desktop setting, then press Return to start the fixture companion. ")
            path = scratch / "capture.png"
            with companion(binary, scratch, shot) as (pid, push, check):
                while True:
                    input(f"Press Return for a {args.delay:g}s countdown, then foreground the target and point inside its main window. ")
                    if shot.urgent:
                        push(state(time.time_ns() // 1_000_000, shot=shot.key))
                    time.sleep(args.delay)
                    check()
                    try:
                        result = take(helper, pid, shot, path)
                    except (ValueError, subprocess.CalledProcessError) as exc:
                        print(f"Capture not accepted: {exc}", file=sys.stderr)
                        continue
                    candidate = output / f"{shot.key}.png"
                    copyfile(path, candidate)
                    path.unlink()
                    print(candidate)
                    if input("Inspect the PNG for the stated scenario, appearance, privacy and legibility. Type yes to keep it: ").strip() == "yes":
                        evidence[shot.key] = dict(result, label=shot.label, appearance=shot.appearance, sha256=digest(candidate))
                        break
                    candidate.unlink()
    write_reports(output, evidence)
    print(f"Captured {len(SHOTS)} windows in {output}. Annotate contrast-samples.json and run --audit-only for contrast sign-off.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--dry-run", action="store_true", help="validate and print all 18 cases; no desktop access")
    modes.add_argument("--validate-fixture", action="store_true", help="validate all 11 NDJSON ops; no desktop access")
    modes.add_argument("--offscreen", action="store_true", help="render AppKit backing-store images without desktop interaction")
    modes.add_argument("--audit-only", action="store_true", help="read existing PNGs and run contrast measurements")
    parser.add_argument("--ui-binary", type=Path, help="path to the compiled cito-ui (required for live capture)")
    parser.add_argument("--output-dir", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--contrast-samples", type=Path, help="reviewed pixel-pair annotations for --audit-only")
    parser.add_argument("--delay", type=float, default=8, help="seconds to prepare after triggering a capture (1–30)")
    args = parser.parse_args()
    if args.dry_run or args.validate_fixture:
        frame_count = validate()
        if len(SHOTS) != 18 or len({shot.key for shot in SHOTS}) != 18 or ratio((0, 0, 0), (255, 255, 255)) != 21:
            raise ValueError("Gallery coverage or contrast calculation drift")
        print(f"Validated {frame_count} NDJSON operations and {len(SHOTS)} gallery scenarios (no desktop access).")
        if args.dry_run:
            for shot in SHOTS:
                print(f"{shot.key.upper()} {shot.label}: {shot.instructions}")
        return 0
    output = args.output_dir.resolve()
    site_assets = ROOT / "site/assets/screenshots"
    if args.output_dir == DEFAULT_OUTPUT and output.is_relative_to(site_assets.resolve()):
        parser.error("Default output must not resolve into the published screenshot directory")
    if not 1 <= args.delay <= 30:
        parser.error("--delay must be between 1 and 30 seconds")
    if args.audit_only:
        samples = args.contrast_samples or output / "contrast-samples.json"
        passed = audit(output, SHOTS, json.loads(samples.read_text()))
        controls = output / "controls"
        if controls.is_dir():
            passed = audit(controls, CONTROLS, json.loads((controls / "contrast-samples.json").read_text())) and passed
        print(f"Contrast {'passed' if passed else 'failed or not sampled'}: {output / 'contrast-report.json'}")
        return 0 if passed else 1
    if args.offscreen:
        capture_offscreen(output)
        return 0
    if not args.ui_binary:
        parser.error("live capture requires --ui-binary")
    capture(args, output)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, ImportError, EOFError, subprocess.SubprocessError) as exc:
        sys.exit(f"Capture failed: {exc}")
    except KeyboardInterrupt:
        sys.exit(130)
