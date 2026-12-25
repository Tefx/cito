"""purpose: Measure WCAG contrast at reviewed foreground/background pixels in native PNGs.
usage: capture_screenshots.py --audit-only --contrast-samples <annotated JSON>.
effects: Reads PNGs and pixel annotations and writes contrast-report.json.
requires: Python 3.9+; Pillow with ImageCms for capture and audit, not for dry runs.
"""

import hashlib
import io
import json

LIMITS = {"normal_text": 4.5, "large_text": 3.0, "ui_component": 3.0}


def luminance(rgb):
    def linear(channel):
        value = channel / 255
        return value / 12.92 if value <= 0.04045 else ((value + 0.055) / 1.055) ** 2.4
    return sum(weight * linear(channel) for weight, channel in zip((0.2126, 0.7152, 0.0722), rgb))


def ratio(foreground, background):
    lo, hi = sorted((luminance(foreground), luminance(background)))
    return (hi + 0.05) / (lo + 0.05)


def png_srgb(path):
    from PIL import Image, ImageCms

    with Image.open(path) as image:
        if image.format != "PNG":
            raise ValueError(f"Not a PNG: {path}")
        rgba = image.convert("RGBA")
        if profile := image.info.get("icc_profile"):
            srgb = ImageCms.profileToProfile(rgba.convert("RGB"), io.BytesIO(profile),
                                              ImageCms.createProfile("sRGB"), outputMode="RGB")
            srgb.putalpha(rgba.getchannel("A"))
            return srgb
        return rgba


def sample(image, xy):
    if (not isinstance(xy, list) or len(xy) != 2 or any(type(x) is not int for x in xy)
            or not (0 <= xy[0] < image.width and 0 <= xy[1] < image.height)):
        raise ValueError(f"Invalid pixel coordinate: {xy!r}")
    r, g, b, a = image.getpixel(tuple(xy))
    if a != 255:
        raise ValueError(f"Nonopaque pixel at {xy}; sample a composited foreground/background")
    return [r, g, b]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def audit(directory, shots, annotations, *, output=None):
    entries = []
    expected = {shot.key for shot in shots}
    if not isinstance(annotations, dict) or annotations.keys() != expected:
        raise ValueError(f"Contrast annotations must name each of the {len(expected)} shots exactly once")
    for shot in shots:
        spec = annotations[shot.key]
        path = directory / f"{shot.key}.png"
        measurements = []
        errors = []
        seen = set()
        try:
            if digest(path) != spec["sha256"]:
                raise ValueError("PNG changed since annotation")
            image = png_srgb(path)
            if "size_pixels" in spec and list(image.size) != spec["size_pixels"]:
                raise ValueError("PNG extent differs from annotated viewport")
            for check in spec["checks"]:
                name, kind = check["label"], check["kind"]
                if name in seen or shot.checks.get(name, kind) != kind:
                    raise ValueError(f"Duplicate check or incorrect category: {name}")
                seen.add(name)
                required = LIMITS[kind]
                if check["foreground"] is None or check["background"] is None:
                    errors.append(f"Not sampled: {name}")
                    continue
                fg, bg = (sample(image, check[key]) for key in ("foreground", "background"))
                measured = ratio(fg, bg)
                measurements.append(dict(check, foreground_srgb=fg, background_srgb=bg,
                                         ratio=round(measured, 4), required=required, passed=measured >= required))
            for missing in sorted(shot.checks.keys() - seen):
                errors.append(f"Missing required check: {missing}")
        except (OSError, ValueError, TypeError, KeyError, AttributeError) as exc:
            errors.append(str(exc))
        passed = not errors and all(check["passed"] for check in measurements)
        entries.append(dict(shot=shot.key, measurements=measurements, errors=errors, passed=passed))
    passed = all(entry["passed"] for entry in entries)
    measurements = [check for entry in entries for check in entry["measurements"]]
    summary = dict(measured=len(measurements), below_threshold=sum(not check["passed"] for check in measurements),
                   incomplete_shots=sum(bool(entry["errors"]) for entry in entries))
    report_dir = directory if output is None else output
    report_dir.mkdir(parents=True, exist_ok=True)
    (report_dir / "contrast-report.json").write_text(json.dumps(dict(passed=passed, summary=summary, shots=entries), indent=2) + "\n")
    return passed
