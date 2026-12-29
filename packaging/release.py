#!/usr/bin/env python3
"""Build, sign, publish, and install-test Cito's tracked release artifacts."""

import argparse
import base64
import contextlib
import hashlib
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import plistlib
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
ARCHIVE = "Cito-macos-arm64.dmg"
LINUX_ARCHIVES = {f"cito-linux-{arch}.tar.gz": (arch, machine)
                  for arch, machine in (("x86_64", 62), ("aarch64", 183))}
RELEASE_ARCHIVES = (ARCHIVE, *LINUX_ARCHIVES)
HUB_IMAGE = "ghcr.io/tefx/cito-hub"
HUB_SOURCE = "https://github.com/tefx/cito"
HUB_PLATFORMS = {"amd64": "cito-linux-x86_64.tar.gz", "arm64": "cito-linux-aarch64.tar.gz"}
OCI_INDEX = "application/vnd.oci.image.index.v1+json"
OCI_MANIFEST = "application/vnd.oci.image.manifest.v1+json"
PI_PREFIX = "share/cito/plugins/pi"
TELEGRAM_PREFIX = "share/cito/plugins/telegram"
LINUX_FILES = {
    "bin/cito": 0o755,
    "bin/cito-mcp": 0o755,
    f"{PI_PREFIX}/plugin.json": 0o644,
    f"{PI_PREFIX}/package.json": 0o644,
    f"{PI_PREFIX}/cito-bridge.ts": 0o644,
    f"{PI_PREFIX}/bin/cito-plugin-pi": 0o755,
    f"{TELEGRAM_PREFIX}/plugin.json": 0o644,
    f"{TELEGRAM_PREFIX}/bin/cito-plugin-telegram": 0o755,
}
MCP_SHIM = b'''#!/bin/sh
export CITO_ENDPOINT_PID="${CITO_ENDPOINT_PID:-$PPID}"
if [ "$#" -eq 0 ]; then
    set -- mcp-stdio
fi
exec "$(dirname -- "$0")/cito" "$@"
'''
CI_JOB = "Check and build arm64 candidate"
HOST_MANIFESTS = (
    "claude/.claude-plugin/plugin.json",
    "codex/.codex-plugin/plugin.json",
)
VERSION_FILES = (
    ".agents/plugins/marketplace.json",
    "plugins/pi/package.json",
    *(f"plugins/{name}" for name in HOST_MANIFESTS),
)
MACHO_MAGIC = {
    b"\xfe\xed\xfa\xce", b"\xce\xfa\xed\xfe",
    b"\xfe\xed\xfa\xcf", b"\xcf\xfa\xed\xfe",
    b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca",
    b"\xca\xfe\xba\xbf", b"\xbf\xba\xfe\xca",
}


class ReleaseError(Exception):
    pass


def version_tuple(value):
    if not re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", value):
        raise ReleaseError("Stable releases require a MAJOR.MINOR.PATCH version.")
    return tuple(map(int, value.split(".")))


def version(root=ROOT):
    value = tomllib.loads((root / "crates/cito-native/Cargo.toml").read_text())["package"]["version"]
    version_tuple(value)
    return value


class _FooterVersions(HTMLParser):
    """Read static footer text and reject inline styles in its element tree."""

    _VOID = frozenset("area base br col embed hr img input link meta param source track wbr".split())

    def __init__(self):
        super().__init__()
        self.elements = []
        self.text = []
        self.canonical = True

    def handle_starttag(self, tag, attrs):
        _, hidden, in_footer, styled = self.elements[-1] if self.elements else (None, False, False, False)
        attrs = dict(attrs)
        in_footer = in_footer or tag == "footer"
        styled = styled or "style" in attrs
        if in_footer and styled:
            self.canonical = False
        hidden = (hidden or tag in {"script", "style", "template"} or "hidden" in attrs
                  or (attrs.get("aria-hidden") or "").strip().lower() == "true")
        if not hidden and in_footer and tag in {"footer", "br"}:
            self.text.append(" ")
        if tag not in self._VOID:
            self.elements.append((tag, hidden, in_footer, styled))

    def handle_endtag(self, tag):
        for index in range(len(self.elements) - 1, -1, -1):
            if self.elements[index][0] == tag:
                del self.elements[index:]
                break

    def handle_data(self, data):
        if self.elements:
            _, hidden, in_footer, _ = self.elements[-1]
            if in_footer and not hidden:
                self.text.append(data)

    def versions(self):
        return re.findall(r"\bCito\s+v(\S+)", "".join(self.text))


def check_metadata(root=ROOT):
    expected = version(root)
    packages = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    if [p["version"] for p in packages if p["name"] == "cito-native"] != [expected]:
        raise ReleaseError("Cargo.lock does not match the native crate version.")
    manifests = [root / name for name in VERSION_FILES]
    manifests.extend(sorted((root / "plugins").glob("*/plugin.json")))
    for manifest in manifests:
        data = json.loads(manifest.read_text())
        versions = [data.get("version")]
        name = manifest.relative_to(root)
        if manifest.name == "marketplace.json":
            plugins = data.get("plugins")
            if not isinstance(plugins, list) or not plugins:
                raise ReleaseError(f"Marketplace must list at least one plugin: {name}")
            versions += [p.get("version") for p in plugins]
        if any(v != expected for v in versions):
            raise ReleaseError(f"Distribution version mismatch: {name}")
    for page in sorted((root / "site").rglob("*.html")):
        html = page.read_text()
        values = re.findall(r'<meta name="application-version" content="([^"]+)"', html)
        if values != [expected]:
            raise ReleaseError(f"Website version missing or mismatched: {page.relative_to(root)}")
        footer = _FooterVersions()
        footer.feed(html)
        footer.close()
        if not footer.canonical or footer.versions() != [expected]:
            raise ReleaseError(f"Website footer version missing or mismatched: {page.relative_to(root)}")
    if re.findall(r"^# -> cito v(\S+)[ \t]*$", (root / "README.md").read_text(), re.M) != [expected]:
        raise ReleaseError("README.md CLI example version missing or mismatched.")
    toolchain = tomllib.loads((root / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    dockerfile = (root / "deploy/hub/Dockerfile").read_text()
    builder = re.match(r"FROM rust:(\S+)-bookworm AS builder[ \t]*(?:\n|$)", dockerfile)
    if not builder or builder[1] != toolchain:
        raise ReleaseError("deploy/hub/Dockerfile Rust builder does not match rust-toolchain.toml.")
    return expected


def run(args, *, input=None, env=None, cwd=None, check=True, timeout=None, umask=-1):
    result = subprocess.run(
        list(map(str, args)), input=input, text=True, capture_output=True,
        env=env, cwd=cwd, timeout=timeout, umask=umask,
    )
    if check and result.returncode:
        # Native diagnostics may contain credential identifiers or private paths.
        raise ReleaseError(f"{Path(args[0]).name} failed with exit code {result.returncode}.")
    return result


def required(name):
    value = os.environ.get(name, "")
    if not value:
        raise ReleaseError(f"Required setting is missing: {name}")
    return value


def output(name, value):
    if path := os.environ.get("GITHUB_OUTPUT"):
        with open(path, "a") as stream:
            stream.write(f"{name}={value}\n")
    print(f"{name}={value}")


def render_cask(template, release_version, checksum):
    version_tuple(release_version)
    if not re.fullmatch(r"[0-9a-f]{64}", checksum):
        raise ReleaseError("The archive SHA-256 must contain 64 lowercase hexadecimal characters.")
    for token in ("__VERSION__", "__SHA256__"):
        if template.count(token) != 1:
            raise ReleaseError(f"Cask template must contain exactly one {token} token.")
    return template.replace("__VERSION__", release_version).replace("__SHA256__", checksum)


def isolated_env(home):
    inherited = {name: os.environ[name] for name in ("PATH", "TMPDIR", "LANG", "LC_ALL", "CI") if name in os.environ}
    return {
        **inherited, "HOME": str(home), "CITO_STATE_DIR": str(home / ".cito"),
        "CITO_CONFIG_PATH": str(home / ".cito/config.json"),
        "CITO_DISABLE_UI": "1", "CITO_UI_HEADLESS": "1",
        "CITO_CODESIGN_IDENTITY": "", "APPLE_SIGNING_IDENTITY": "",
    }


def verify_bundle(app, expected, *, require_nested=False):
    with (app / "Contents/Info.plist").open("rb") as stream:
        info = plistlib.load(stream)
    if info.get("CFBundleShortVersionString") != expected or info.get("CFBundleVersion") != expected:
        raise ReleaseError("App bundle version does not match the release version.")
    bundle_ids = [info.get("CFBundleIdentifier")]
    helpers = app / "Contents/Helpers"
    nested = helpers / "Cito.app"
    ui = helpers / "cito-ui"
    if require_nested and (nested.is_symlink() or not nested.is_dir()):
        raise ReleaseError("The final DMG requires the nested Contents/Helpers/Cito.app directory.")
    if nested.exists() or nested.is_symlink():
        with (nested / "Contents/Info.plist").open("rb") as stream:
            info = plistlib.load(stream)
        if any(info.get(key) != expected for key in ("CFBundleShortVersionString", "CFBundleVersion")):
            raise ReleaseError("Nested Cito.app version does not match the release version.")
        if not (nested / "Contents/Resources/AppIcon.icns").is_file():
            raise ReleaseError("Nested Cito.app is missing Resources/AppIcon.icns.")
        bundle_ids.append(info.get("CFBundleIdentifier"))
        executable = info.get("CFBundleExecutable")
        if not isinstance(executable, str) or not executable or executable in (".", "..") or "/" in executable:
            raise ReleaseError("Nested Cito.app must name a bundle executable.")
        ui = nested / "Contents/MacOS" / executable
        alias = helpers / "cito-ui"
        if not alias.is_symlink() or alias.readlink() != ui.relative_to(helpers):
            raise ReleaseError("The cito-ui helper alias must point to the bundled companion.")
    template = (ROOT / "packaging/homebrew/cito.rb").read_text()
    quit_fields = re.findall(r'^\s*(?:uninstall\s+)?quit:[ \t]*("[^"\r\n]+"|\[[^]]*\])', template, re.M)
    if len(quit_fields) != 1:
        raise ReleaseError("Cask must declare one quit field for the app bundle identifiers.")
    # Ruby permits a trailing comma in the multi-line array; JSON does not.
    quit_targets = json.loads(re.sub(r",\s*\]$", "]", quit_fields[0]))
    if isinstance(quit_targets, str):
        quit_targets = [quit_targets]
    # The Cask lists the outer app first, followed by the optional nested helper.
    if (not all(isinstance(value, str) and value for value in bundle_ids + quit_targets)
            or len(quit_targets) > 2 or len(set(quit_targets)) != len(quit_targets)
            or bundle_ids != quit_targets[:len(bundle_ids)]):
        raise ReleaseError("App bundle CFBundleIdentifier values do not match the Cask quit targets.")

    plugins = app / "Contents/Resources/plugins"
    if not plugins.is_dir():
        raise ReleaseError("App bundle is missing its bundled plugins.")
    for path in plugins.rglob("*"):
        if (path.is_symlink() or not path.is_dir()) and (path.name == "README.md" or path.name.endswith(".rs")):
            raise ReleaseError(f"Source-only file in bundled plugins: {path.relative_to(plugins)}")
    for manifest in sorted((ROOT / "plugins").glob("*/plugin.json")):
        bundled = plugins / manifest.parent.name / "plugin.json"
        try:
            matches = json.loads(bundled.read_text()).get("version") == expected
        except (OSError, ValueError):
            matches = False
        if not matches:
            raise ReleaseError(f"Built-in plugin missing or version mismatched: {manifest.parent.name}")
    launcher = app / "Contents/MacOS/Cito"
    executables = {helpers / "cito-native", ui, plugins / "claude/bin/cito-claude-hook"}
    package = plugins / "pi/package.json"
    required_files = (
        launcher, *sorted(executables), app / "Contents/Resources/AppIcon.icns", package,
        package.with_name("cito-bridge.ts"),
        *(plugins / name for name in HOST_MANIFESTS),
        plugins / "claude/.mcp.json", plugins / "claude/hooks/hooks.json", plugins / "codex/.mcp.json",
    )
    for path in required_files:
        if not path.is_file():
            raise ReleaseError(f"App bundle is missing a required release component: {path.relative_to(app)}")
    for name in HOST_MANIFESTS:
        try:
            data = json.loads((plugins / name).read_text())
        except (OSError, ValueError) as error:
            raise ReleaseError(f"Invalid bundled host manifest: {name}") from error
        if not isinstance(data, dict) or data.get("version") != expected:
            raise ReleaseError(f"Bundled host manifest version missing or mismatched: {name}")
    try:
        manifest_data = json.loads(package.read_text())
        extensions = manifest_data["pi"]["extensions"]
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise ReleaseError(f"Invalid Pi extension manifest: {package}") from error
    if manifest_data.get("version") != expected:
        raise ReleaseError("Packaged Pi extension version does not match the release version.")
    if not isinstance(extensions, list) or "./cito-bridge.ts" not in extensions:
        raise ReleaseError(f"{package} must declare the ./cito-bridge.ts extension.")
    for manifest in sorted(plugins.glob("*/plugin.json")):
        try:
            command = json.loads(manifest.read_text())["command"]
            if not isinstance(command, list) or not command or not isinstance(command[0], str) or not command[0]:
                raise ValueError("command must name an executable")
            executable = manifest.parent / command[0]
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise ReleaseError(f"Invalid bundled plugin manifest {manifest}: {error}") from error
        if not executable.is_file() or not os.access(executable, os.X_OK):
            raise ReleaseError(f"Bundled plugin command is missing or not executable: {executable}")
        executables.add(executable)
    for path in plugins.glob("*/bin/*"):
        source = ROOT / "plugins" / path.relative_to(plugins)
        if path.is_file() and (os.access(path, os.X_OK) or os.access(source, os.X_OK)):
            executables.add(path)
    for path in (app, *app.rglob("*")):
        mode = path.stat().st_mode
        required_bits = 0o005 if path.is_dir() or mode & 0o111 else 0o004
        if path == launcher or path in executables:
            required_bits = 0o105
        if mode & required_bits != required_bits:
            raise ReleaseError(f"Insufficient public permissions on {path}: {mode & 0o777:o}")
    run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app])
    for executable in sorted(executables):
        if run(["/usr/bin/lipo", "-archs", executable]).stdout.strip() != "arm64":
            raise ReleaseError("The release requires arm64 native executables.")


def verify_cli(app, expected):
    with tempfile.TemporaryDirectory() as directory:
        result = run([app / "Contents/MacOS/Cito", "--version"], env=isolated_env(Path(directory)))
    if result.stdout.strip() != f"cito v{expected}":
        raise ReleaseError("Bundled CLI version does not match the release version.")


def bundle(destination):
    expected = check_metadata()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        home = root / "home"
        home.mkdir()
        run([ROOT / "bin/cito", "setup", "--build-app", root / "build", "--json"], env=isolated_env(home))
        app = root / "build/Cito.app"
        verify_bundle(app, expected)
        verify_cli(app, expected)
        run(["/usr/bin/ditto", "-c", "-k", "--keepParent", app, destination])
    print("Candidate bundle and CLI verified.")


def signing_order(app):
    binaries = []
    bundles = []
    for path in app.rglob("*"):
        if path.is_symlink():
            continue
        if path.is_file():
            with path.open("rb") as stream:
                if stream.read(4) in MACHO_MAGIC:
                    binaries.append(path)
        elif path.suffix in (".app", ".framework", ".xpc", ".appex", ".bundle"):
            bundles.append(path)
    deepest_first = lambda p: (-len(p.parts), str(p))
    return sorted(binaries, key=deepest_first) + sorted(bundles, key=deepest_first) + [app]


def sign_bundle(app, identity, *, keychain=None, timestamp=True):
    for path in signing_order(app):
        args = ["/usr/bin/codesign", "--force", "--sign", identity, "--options", "runtime"]
        if keychain:
            args += ["--keychain", keychain]
        args += ["--timestamp" if timestamp else "--timestamp=none", path]
        run(args)
    run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app])


NOTARY_AUTH = r'''
log_user 0
set timeout 90
array set seen {key 0 apple 0 password 0 team 0}
proc answer {field value} {
    global seen spawn_id
    if {$seen($field)} {
        puts stderr "Native credential prompt repeated; refusing another authentication attempt."
        catch {exec kill -TERM [exp_pid]}
        catch {wait}
        exit 72
    }
    set seen($field) 1
    send -- "$value\r"
}
spawn -noecho /bin/bash --noprofile --norc -c {stty -echo; exec /usr/bin/xcrun notarytool store-credentials cito-release --keychain "$CITO_KEYCHAIN" --validate}
expect {
    -re {private key:} {answer key ""; exp_continue}
    -re {Apple ID:} {answer apple $env(APPLE_ID); exp_continue}
    -re {[Aa]pp-specific password[^:\r\n]*:} {answer password $env(APPLE_APP_SPECIFIC_PASSWORD); exp_continue}
    -re {Team ID[^:\r\n]*:} {answer team $env(APPLE_TEAM_ID); exp_continue}
    timeout {
        catch {exec kill -TERM [exp_pid]}
        catch {wait}
        puts stderr "Native credential validation timed out."
        exit 70
    }
    eof {}
}
set result [wait]
if {[lindex $result 2] != 0 || [lindex $result 3] != 0 || !$seen(apple) || !$seen(password) || !$seen(team)} {
    puts stderr "Native credential validation failed."
    exit 1
}
'''


def cleanup_steps(*actions):
    """Attempt every cleanup, preserving an active primary exception."""
    primary = sys.exc_info()[0] is not None
    failed = False
    for action in actions:
        try:
            action()
        except Exception:
            failed = True
            print("WARNING: Release cleanup failed; inspect local resources.", file=sys.stderr)
    if failed and not primary:
        raise ReleaseError("Release cleanup failed; inspect local resources.")


@contextlib.contextmanager
def signing_credentials():
    names = (
        "APPLE_CERTIFICATE_P12_BASE64", "APPLE_CERTIFICATE_PASSWORD", "APPLE_SIGNING_IDENTITY",
        "APPLE_ID", "APPLE_TEAM_ID", "APPLE_APP_SPECIFIC_PASSWORD",
    )
    credentials = {name: required(name) for name in names}
    original = shlex.split(run(["/usr/bin/security", "list-keychains", "-d", "user"]).stdout)
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        keychain = root / "signing.keychain-db"
        p12 = root / "identity.p12"
        pem = root / "identity.pem"
        p12.touch(mode=0o600, exist_ok=False)
        p12.write_bytes(base64.b64decode("".join(credentials["APPLE_CERTIFICATE_P12_BASE64"].split()), validate=True))
        try:
            run(["/usr/bin/openssl", "pkcs12", "-in", p12, "-passin", "stdin", "-nodes", "-out", pem],
                input=credentials["APPLE_CERTIFICATE_PASSWORD"] + "\n", umask=0o077)
            run(["/usr/bin/security", "create-keychain", "-p", "", keychain], umask=0o077)
            keychain.chmod(0o600)
            run(["/usr/bin/security", "set-keychain-settings", "-lut", "3600", keychain])
            run(["/usr/bin/security", "unlock-keychain", "-p", "", keychain])
            run(["/usr/bin/security", "list-keychains", "-d", "user", "-s", keychain, *original])
            run(["/usr/bin/security", "import", pem, "-f", "pemseq", "-k", keychain, "-T", "/usr/bin/codesign"])
            run(["/usr/bin/security", "set-key-partition-list", "-S", "apple-tool:,apple:,codesign:", "-s", "-k", "", keychain])
            p12.unlink()
            pem.unlink()
            identities = re.findall(
                r'^\s*\d+\)\s+([A-Fa-f0-9]{40})\s+"(.*)"\s*$',
                run(["/usr/bin/security", "find-identity", "-v", "-p", "codesigning", keychain]).stdout, re.M,
            )
            matches = [fingerprint for fingerprint, name in identities if name == credentials["APPLE_SIGNING_IDENTITY"]]
            if len(matches) != 1:
                raise ReleaseError("No unique, valid imported identity matches APPLE_SIGNING_IDENTITY.")
            run(["/usr/bin/expect"], input=NOTARY_AUTH, env={**os.environ, "CITO_KEYCHAIN": str(keychain)}, umask=0o077)
            yield keychain, matches[0]
        finally:
            cleanup_steps(
                lambda: run(["/usr/bin/security", "list-keychains", "-d", "user", "-s", *original]),
                lambda: run(["/usr/bin/security", "delete-keychain", keychain]) if keychain.exists() else None,
            )


def archive_digest(archive):
    with archive.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_checksum(archive):
    digest = archive_digest(archive)
    archive.with_suffix(archive.suffix + ".sha256").write_text(f"{digest}  {archive.name}\n")
    return digest


def verify_checksum(archive, checksum):
    if archive.name not in RELEASE_ARCHIVES:
        raise ReleaseError("Unexpected release archive filename.")
    digest = archive_digest(archive)
    expected = f"{digest}  {archive.name}\n".encode("ascii")
    with checksum.open("rb") as stream:
        sidecar = stream.read(len(expected) + 1)
    if sidecar[64:] != expected[64:] or sidecar[:64].lower() != expected[:64]:
        raise ReleaseError(f"Release checksum does not match the bytes and filename: {archive.name}.")
    return digest


def verify_linux_tarball(archive, *, run_cli=True, prefix=None):
    if archive.name not in LINUX_ARCHIVES:
        raise ReleaseError("Unexpected Linux tarball filename.")
    arch, machine = LINUX_ARCHIVES[archive.name]
    digest = verify_checksum(archive, archive.with_suffix(".gz.sha256"))
    expected = version()
    parents = {str(parent) for name in LINUX_FILES for parent in Path(name).parents} - {"."}
    with tarfile.open(archive, "r:gz") as tar:
        files, seen = {}, set()
        for entry in tar:
            name = entry.name
            mode = 0o755 if name in parents and entry.isdir() else LINUX_FILES.get(name)
            if (mode is None or name in seen or (name in LINUX_FILES
                    and (entry.type not in (tarfile.REGTYPE, tarfile.AREGTYPE) or entry.issparse()))):
                raise ReleaseError(f"Unexpected Linux tarball member: {name!r}.")
            if entry.mode != mode:
                raise ReleaseError(f"Incorrect Linux tarball permissions: {name}.")
            seen.add(name)
            if name in LINUX_FILES:
                files[name] = entry
        if missing := LINUX_FILES.keys() - files.keys():
            raise ReleaseError(f"Missing Linux tarball members: {', '.join(sorted(missing))}.")
        for name in ("bin/cito", f"{PI_PREFIX}/bin/cito-plugin-pi",
                     f"{TELEGRAM_PREFIX}/bin/cito-plugin-telegram"):
            with tar.extractfile(files[name]) as stream:
                header = stream.read(64)
            if (len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01"
                    or int.from_bytes(header[16:18], "little") not in (2, 3)
                    or int.from_bytes(header[18:20], "little") != machine):
                raise ReleaseError(f"Expected {arch} ELF e_machine in {name}.")
        with tar.extractfile(files["bin/cito-mcp"]) as stream:
            if stream.read(len(MCP_SHIM) + 1) != MCP_SHIM:
                raise ReleaseError("Linux tarball requires the relocatable cito-mcp shim.")
        for manifest in ("plugin.json", "package.json"):
            with tar.extractfile(files[f"{PI_PREFIX}/{manifest}"]) as stream:
                data = json.load(stream)
            if not isinstance(data, dict) or data.get("version") != expected:
                raise ReleaseError(f"Pi {manifest} version does not match the release version.")
            if manifest == "plugin.json" and (data.get("id") != "pi"
                    or data.get("command") != ["./bin/cito-plugin-pi"]):
                raise ReleaseError("Pi plugin.json does not name the packaged driver.")
            if manifest == "package.json" and data.get("pi") != {"extensions": ["./cito-bridge.ts"]}:
                raise ReleaseError("Pi package.json does not declare the packaged extension.")
        with tar.extractfile(files[f"{TELEGRAM_PREFIX}/plugin.json"]) as stream:
            data = json.load(stream)
        if not isinstance(data, dict) or data.get("version") != expected:
            raise ReleaseError("Telegram plugin.json version does not match the release version.")
        if data.get("id") != "telegram" or data.get("command") != ["./bin/cito-plugin-telegram"]:
            raise ReleaseError("Telegram plugin.json does not name the packaged driver.")
        if data.get("scope") != "hub":
            raise ReleaseError("Telegram plugin.json must declare Hub scope.")
        if run_cli:
            with tempfile.TemporaryDirectory() as directory:
                home = Path(directory) / "home"
                home.mkdir()
                target = prefix if prefix is not None else Path(directory) / "prefix"
                target.mkdir(parents=True)
                # Extract only admitted regular files; never restore tar metadata or links.
                for name, mode in LINUX_FILES.items():
                    path = target / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with tar.extractfile(files[name]) as stream, path.open("xb") as output_file:
                        shutil.copyfileobj(stream, output_file)
                    path.chmod(mode)
                actual = run([target / "bin/cito", "--version"], env=isolated_env(home), timeout=15).stdout.strip()
                if actual != f"cito v{expected}":
                    raise ReleaseError("Packaged Linux CLI version does not match the release version.")
    return digest


def build_linux(arch, destination):
    archive = destination / f"cito-linux-{arch}.tar.gz"
    glibc = os.confstr("CS_GNU_LIBC_VERSION") if sys.platform == "linux" else None
    if (not glibc or tuple(map(int, glibc.removeprefix("glibc ").split("."))) > (2, 36)
            or os.uname().machine != arch):
        raise ReleaseError(f"Build Linux {arch} on a native glibc 2.36 or older runner.")
    check_metadata()
    if any(os.path.lexists(path) for path in (archive, archive.with_suffix(".gz.sha256"))):
        raise ReleaseError("Refusing to overwrite an existing Linux release asset.")
    target = ROOT / "target"
    subprocess.run([
        "cargo", "build", "--release", "--locked", "--target-dir", target, "--bin", "cito-native",
        "--bin", "cito-plugin-pi", "--bin", "cito-plugin-telegram",
    ], cwd=ROOT, env={**os.environ, "RUSTFLAGS": "-D warnings"}, check=True)
    binary = target / "release/cito-native"
    dynamic = run(["readelf", "-d", binary]).stdout
    if not re.search(r"\(NEEDED\).*\[libsqlite3\.so\.0\]", dynamic):
        raise ReleaseError("Linux CLI must dynamically link libsqlite3.so.0.")
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination) as directory:
        root = Path(directory)
        shim = root / "cito-mcp"
        shim.write_bytes(MCP_SHIM)
        sources = {
            "bin/cito": binary, "bin/cito-mcp": shim,
            f"{PI_PREFIX}/bin/cito-plugin-pi": target / "release/cito-plugin-pi",
            f"{TELEGRAM_PREFIX}/plugin.json": ROOT / "plugins/telegram/plugin.json",
            f"{TELEGRAM_PREFIX}/bin/cito-plugin-telegram": target / "release/cito-plugin-telegram",
        }
        staged = root / archive.name
        with tarfile.open(staged, "w:gz") as tar:
            for name, mode in LINUX_FILES.items():
                source = sources[name] if name in sources else ROOT / "plugins" / Path(name).relative_to("share/cito/plugins")
                entry = tar.gettarinfo(str(source), name)
                if not entry.isfile():
                    raise ReleaseError(f"Expected a regular build input: {name}.")
                entry.mode = mode
                entry.uid = entry.gid = entry.mtime = 0
                entry.uname = entry.gname = ""
                with source.open("rb") as stream:
                    tar.addfile(entry, stream)
        write_checksum(staged)
        verify_linux_tarball(staged)
        staged.replace(archive)
        staged.with_suffix(".gz.sha256").replace(archive.with_suffix(".gz.sha256"))
    print(f"Built and verified {archive.name}.")


def verify_team_id(artifact):
    expected = required("APPLE_TEAM_ID")
    if not re.fullmatch(r"[A-Z0-9]{10}", expected):
        raise ReleaseError("APPLE_TEAM_ID must be a 10-character Apple Team ID.")
    details = run(["/usr/bin/codesign", "--display", "--verbose=4", artifact]).stderr
    if re.findall(r"^TeamIdentifier=([^\r\n]+)$", details, re.M) != [expected]:
        raise ReleaseError("Signed artifact Team ID does not match APPLE_TEAM_ID.")


def check_dmg_size(archive):
    if archive.stat().st_size > 64 * 1024 * 1024:
        raise ReleaseError("Release DMG exceeds the updater's 64 MiB download limit.")


def verify_archive(archive):
    check_dmg_size(archive)
    with tempfile.TemporaryDirectory() as directory:
        # hdiutil can reuse an attachment of the same image. A private copy also
        # binds the checksum and signature checks to the exact bytes we mount.
        image = Path(directory) / archive.name
        shutil.copyfile(archive, image)
        check_dmg_size(image)
        digest = verify_checksum(image, archive.with_suffix(archive.suffix + ".sha256"))
        run(["/usr/bin/codesign", "--verify", "--strict", image])
        verify_team_id(image)
        run(["/usr/bin/xcrun", "stapler", "validate", image])
        expected_version = version()
        # Keep the mountpoint outside recursive temporary-directory cleanup.
        mountpoint = Path(tempfile.mkdtemp(prefix="cito-release-mount-")).resolve()
        detach = lambda: run(["/usr/bin/hdiutil", "detach", mountpoint])
        try:
            try:
                run(["/usr/bin/hdiutil", "attach", "-readonly", "-nobrowse", "-noautoopen",
                     "-mountpoint", mountpoint, image])
            except BaseException:
                cleanup_steps(lambda: detach() if mountpoint.is_mount() else None)
                raise
            try:
                applications = mountpoint / "Applications"
                if not applications.is_symlink() or os.readlink(applications) != "/Applications":
                    raise ReleaseError("The DMG must contain an Applications symlink to /Applications.")
                app = mountpoint / "Cito.app"
                if app.is_symlink() or not app.is_dir():
                    raise ReleaseError("The DMG must contain Cito.app as a directory.")
                verify_bundle(app, expected_version, require_nested=True)
                verify_team_id(app)
                verify_cli(app, expected_version)
            finally:
                cleanup_steps(detach)
        finally:
            cleanup_steps(mountpoint.rmdir)
    return digest


def create_dmg(app, archive):
    with tempfile.TemporaryDirectory() as directory:
        staging = Path(directory)
        run(["/usr/bin/ditto", app, staging / "Cito.app"])
        (staging / "Applications").symlink_to("/Applications")
        run(["/usr/bin/hdiutil", "create", "-srcfolder", staging, "-fs", "HFS+",
             "-format", "UDZO", "-volname", "Cito", archive])
        check_dmg_size(archive)


def notarize(app, archive):
    if archive.name != ARCHIVE:
        raise ReleaseError(f"The release archive must be named {ARCHIVE}.")
    if os.path.lexists(archive):
        raise ReleaseError("Refusing to overwrite an existing release archive.")
    expected = version()
    verify_bundle(app, expected, require_nested=True)
    archive.parent.mkdir(parents=True, exist_ok=True)
    with signing_credentials() as (keychain, identity):
        sign_bundle(app, identity, keychain=keychain)
        verify_team_id(app)
        create_dmg(app, archive)
        run(["/usr/bin/codesign", "--force", "--sign", identity, "--keychain", keychain, "--timestamp", archive])
        run(["/usr/bin/codesign", "--verify", "--strict", archive])
        verify_team_id(archive)
        try:
            result = run([
                "/usr/bin/xcrun", "notarytool", "submit", archive,
                "--keychain-profile", "cito-release", "--keychain", keychain,
                "--wait", "--timeout", "20m", "--output-format", "json",
            ], check=False, timeout=1260)
        except subprocess.TimeoutExpired as error:
            raise ReleaseError("Apple notarization timed out; reconcile the submission before retrying.") from error
        try:
            report = json.loads(result.stdout)
        except json.JSONDecodeError:
            report = {}
        if not isinstance(report, dict):
            report = {}
        submission_id = report.get("id")
        if isinstance(submission_id, str) and re.fullmatch(r"[0-9a-fA-F-]{36}", submission_id):
            print(f"Apple notarization submission ID: {submission_id}")
        if result.returncode or report.get("status") != "Accepted":
            raise ReleaseError("Notarization did not complete as Accepted. Reconcile Apple's submission history/log before retrying; no release was published.")
        run(["/usr/bin/xcrun", "stapler", "staple", archive])
        run(["/usr/bin/xcrun", "stapler", "validate", archive])
    write_checksum(archive)
    verify_archive(archive)
    print("Developer ID signing, notarization, staple, and final archive verification passed.")


def repository():
    value = required("GITHUB_REPOSITORY")
    if not re.fullmatch(r"[\w.-]+/[\w.-]+", value):
        raise ReleaseError("Invalid GitHub repository target.")
    return value


def gh(args, *, missing_ok=False):
    result = run(["gh", *args], check=False)
    if result.returncode:
        if missing_ok and ("release not found" in result.stderr.lower() or "HTTP 404" in result.stderr):
            return None
        raise ReleaseError("GitHub operation failed; reconcile the target state before retrying.")
    return json.loads(result.stdout) if result.stdout.strip() else None


def release_info(tag):
    return gh(["release", "view", tag, "--repo", repository(), "--json", "assets,isDraft,tagName"], missing_ok=True)


def check_pages_release():
    expected = check_metadata()
    repo = repository()
    tag = f"v{expected}"
    latest = gh(["api", f"repos/{repo}/releases/latest"])
    if (not isinstance(latest, dict) or latest.get("tag_name") != tag
            or latest.get("draft") is not False or latest.get("prerelease") is not False):
        raise ReleaseError("Pages metadata must match the latest public stable release.")
    assets = latest.get("assets")
    if not isinstance(assets, list) or not set(asset_names(RELEASE_ARCHIVES)).issubset(
        asset.get("name") for asset in assets if isinstance(asset, dict)
        and isinstance(asset.get("name"), str) and asset.get("state") == "uploaded"
        and type(asset.get("size")) is int and asset["size"] > 0
    ):
        raise ReleaseError("The latest release must serve every macOS and Linux asset and checksum before Pages deploys.")

    # Pages uses a shallow checkout. Resolve the published ref, not target_commitish (often a branch).
    ref = gh(["api", f"repos/{repo}/git/ref/tags/{tag}"])
    if not isinstance(ref, dict) or ref.get("ref") != f"refs/tags/{tag}":
        raise ReleaseError("Pages requires the latest release tag ref.")
    target = ref.get("object")
    if isinstance(target, dict) and target.get("type") == "tag":
        sha = target.get("sha")
        if not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha):
            raise ReleaseError("Invalid annotated release tag SHA.")
        annotation = gh(["api", f"repos/{repo}/git/tags/{sha}"])
        target = annotation.get("object") if isinstance(annotation, dict) else None
    head = run(["git", "rev-parse", "HEAD"], cwd=ROOT).stdout.strip()
    if (not isinstance(target, dict) or target.get("type") != "commit" or target.get("sha") != head
            or os.environ.get("GITHUB_SHA", head) != head):
        raise ReleaseError("Pages checkout and dispatch must match the latest release commit.")
    return expected


def candidate(sha, destination):
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ReleaseError("Candidate lookup requires an exact source commit.")
    repo = repository()
    pages = gh(["api", "--paginate", "--slurp",
                f"repos/{repo}/actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={sha}&per_page=100"])
    runs = [item for page in pages for item in page["workflow_runs"]
            if item["head_sha"] == sha and item["head_branch"] == "main" and item["event"] == "push"]
    if not runs:
        output("reused", "false")
        return
    if any(item["status"] == "completed" and item["conclusion"] not in ("success", "cancelled") for item in runs):
        raise ReleaseError("CI for the selected source commit did not pass.")
    current = runs[0]
    run_id = str(current["id"])
    if current["status"] != "completed":
        try:
            run(["gh", "run", "watch", run_id, "--repo", repo, "--interval", "10", "--exit-status"],
                check=False, timeout=1200)
        except subprocess.TimeoutExpired as error:
            raise ReleaseError("Timed out after 20 minutes waiting for CI on the selected source commit.") from error
    current = gh(["run", "view", run_id, "--repo", repo, "--json", "status,conclusion,attempt"])
    if current["status"] != "completed":
        raise ReleaseError("CI for the selected source commit has not completed.")
    if current["conclusion"] == "cancelled":
        output("reused", "false")
        return
    if current["conclusion"] != "success":
        raise ReleaseError("CI for the selected source commit did not pass.")
    attempt = current.get("attempt")
    if type(attempt) is not int or attempt < 1:
        raise ReleaseError("CI did not report a valid run attempt.")
    # A rerun can start between API calls. Read the jobs from the observed attempt, not the latest one.
    details = gh(["run", "view", run_id, "--repo", repo, "--attempt", str(attempt), "--json", "jobs"])
    jobs = [job for job in details["jobs"] if job["name"] == CI_JOB]
    if len(jobs) != 1 or jobs[0]["status"] != "completed" or jobs[0]["conclusion"] != "success":
        raise ReleaseError(f"CI did not pass the required job: {CI_JOB}.")
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
        result = run(["gh", "run", "download", run_id, "--repo", repo, "--name",
                      f"cito-candidate-{sha}-{attempt}", "--dir", directory], check=False)
        archive = Path(directory) / "candidate.zip"
        if result.returncode == 0 and archive.is_file():
            archive.replace(destination)
            output("reused", "true")
            return
    output("reused", "false")


def validate_tag(tag):
    if tag != f"v{check_metadata()}":
        raise ReleaseError("The selected tag does not match the canonical release version.")
    if run(["git", "cat-file", "-t", f"refs/tags/{tag}"], cwd=ROOT).stdout.strip() != "tag":
        raise ReleaseError("Release tags must be annotated.")
    sha = run(["git", "rev-parse", f"refs/tags/{tag}^{{commit}}"], cwd=ROOT).stdout.strip()
    run(["git", "merge-base", "--is-ancestor", sha, "origin/main"], cwd=ROOT)
    if run(["git", "rev-parse", "HEAD"], cwd=ROOT).stdout.strip() != sha:
        raise ReleaseError("Checkout does not match the selected release tag.")
    output("sha", sha)
    output("version", version())


def download_asset(tag, directory, name):
    run(["gh", "release", "download", tag, "--repo", repository(), "--pattern", name, "--dir", directory])
    return directory / name


def asset_names(archives):
    return tuple(member for name in archives for member in (name, name + ".sha256"))


def admitted_assets(info, archives):
    names = {asset["name"] for asset in info["assets"]}
    for name in archives:
        checksum = name + ".sha256"
        if name not in names and (checksum in names or not info["isDraft"]):
            raise ReleaseError(f"Existing release assets are incomplete: missing {name}. Reconcile before retrying.")
        if checksum not in names and not info["isDraft"]:
            raise ReleaseError(f"Published release is missing its checksum for {name}; refusing to mutate it.")
    return names


def verify_release_asset(archive, *, run_linux_cli):
    if archive.name == ARCHIVE:
        return verify_archive(archive)
    return verify_linux_tarball(archive, run_cli=run_linux_cli)


def existing_assets(tag, directory, archives=RELEASE_ARCHIVES):
    info = release_info(tag)
    if info is None:
        return False
    names = admitted_assets(info, archives)
    for name in archives:
        if name not in names:
            continue
        directory.mkdir(parents=True, exist_ok=True)
        archive = download_asset(tag, directory, name)
        if name + ".sha256" in names:
            download_asset(tag, directory, name + ".sha256")
        else:
            write_checksum(archive)
        # A producer uses one --archive and runs the CLI on its native release runner.
        verify_release_asset(archive, run_linux_cli=(sys.platform == "linux"
                             and LINUX_ARCHIVES.get(name, (None,))[0] == os.uname().machine))
    return all(name in names for name in archives)


def verify_remote_assets(tag, digests, names):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        for name, digest in digests.items():
            if name not in names:
                continue
            archive = download_asset(tag, root, name)
            checksum_name = name + ".sha256"
            if checksum_name in names:
                checksum = download_asset(tag, root, checksum_name)
                actual = verify_checksum(archive, checksum)
            else:
                actual = archive_digest(archive)
            if actual != digest:
                raise ReleaseError(f"Existing release payload differs for {name}; immutable assets will not be replaced.")


def stable_release_versions():
    pages = gh(["api", "--paginate", "--slurp", f"repos/{repository()}/releases?per_page=100"])
    versions = set()
    for item in (item for page in pages for item in page):
        if item["draft"] or item["prerelease"] or not item["tag_name"].startswith("v"):
            continue
        try:
            versions.add(version_tuple(item["tag_name"][1:]))
        except ReleaseError:
            continue
    return versions


def publish(tag, directory):
    # Native Linux producers have already run the CLI on their own architecture.
    digests = {name: verify_release_asset(directory / name, run_linux_cli=False) for name in RELEASE_ARCHIVES}
    expected = asset_names(RELEASE_ARCHIVES)
    info = release_info(tag)
    if info is None:
        run(["gh", "release", "create", tag, "--repo", repository(), "--draft", "--verify-tag", "--title", f"Cito {tag}", "--generate-notes"])
        info = release_info(tag)
        if info is None or not info["isDraft"]:
            raise ReleaseError("Created draft could not be read back. Reconcile it before retrying.")
    names = admitted_assets(info, RELEASE_ARCHIVES)
    missing = [name for name in expected if name not in names]
    if missing:
        # Validate every existing pair (or lone archive) before adding to a partial draft.
        verify_remote_assets(tag, digests, names)
        for name in missing:
            run(["gh", "release", "upload", tag, directory / name, "--repo", repository()])
    # Read back all payloads and checksums before the single promotion.
    verify_remote_assets(tag, digests, set(expected))
    if info["isDraft"]:
        selected = version_tuple(tag[1:])
        newer = any(published > selected for published in stable_release_versions())
        run(["gh", "release", "edit", tag, "--repo", repository(), "--draft=false", f"--latest={str(not newer).lower()}"])
    final = release_info(tag)
    if final is None or final["isDraft"] or not set(expected).issubset({asset["name"] for asset in final["assets"]}):
        raise ReleaseError("Published release could not be verified. Reconcile it before retrying.")
    print(f"Release {tag} is published; existing assets were not overwritten.")


def hub_aliases(selected, published):
    if selected not in published:
        raise ReleaseError("The Hub image requires a published stable GitHub release.")
    aliases = []
    if not any(other[:2] == selected[:2] and other > selected for other in published):
        aliases.append(f"{selected[0]}.{selected[1]}")
    if selected == max(published):
        aliases.append("latest")
    return aliases


def oci_digest(value):
    if not isinstance(value, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", value):
        raise ReleaseError("Expected an OCI SHA-256 digest.")
    return value


def hub_image_digest(docker, tag, *, missing_ok=False):
    ref = f"{HUB_IMAGE}:{tag}"
    result = run([*docker, "buildx", "imagetools", "inspect", "--format", "{{.Manifest.Digest}}", ref],
                 check=False, timeout=60)
    if result.returncode:
        if missing_ok and result.stderr.strip() == f"ERROR: {ref}: not found":
            return None
        raise ReleaseError(f"Cannot resolve the Hub image tag {tag}; check registry access before retrying.")
    return oci_digest(result.stdout.strip())


def hub_image_index(docker, digest):
    raw = run([*docker, "buildx", "imagetools", "inspect", "--raw", f"{HUB_IMAGE}@{digest}"], timeout=60).stdout
    index = json.loads(raw)
    if (not isinstance(index, dict) or index.get("mediaType") != OCI_INDEX or index.get("schemaVersion") != 2
            or not isinstance(index.get("manifests"), list) or not isinstance(index.get("annotations"), dict)):
        raise ReleaseError("Expected a release OCI image index with provenance annotations.")
    return index


def verify_hub_index(index, annotations):
    if any(index["annotations"].get(key) != value for key, value in annotations.items()):
        raise ReleaseError("Hub image provenance does not match the selected commit and verified tarballs.")
    manifests = {}
    for entry in index["manifests"]:
        platform = entry.get("platform") if isinstance(entry, dict) else None
        arch = platform.get("architecture") if isinstance(platform, dict) else None
        if (not isinstance(arch, str) or arch not in HUB_PLATFORMS or arch in manifests or platform.get("os") != "linux"
                or platform.get("variant", "") not in (("", "v8") if arch == "arm64" else ("",))
                or entry.get("mediaType") != OCI_MANIFEST):
            raise ReleaseError("Hub image index must contain only Linux amd64 and arm64 release manifests.")
        manifests[arch] = oci_digest(entry.get("digest"))
    if manifests.keys() != HUB_PLATFORMS.keys() or len(set(manifests.values())) != len(HUB_PLATFORMS):
        raise ReleaseError("Hub image index must contain distinct Linux amd64 and arm64 manifests.")
    return manifests


def build_hub_index(docker, directory, labels, annotations):
    with tempfile.TemporaryDirectory() as scratch:
        metadata = Path(scratch) / "build.json"
        run([*docker, "buildx", "build", "--platform", ",".join(f"linux/{arch}" for arch in HUB_PLATFORMS),
             "--provenance=false", "--sbom=false", "--metadata-file", metadata,
             "--output", f"type=image,name={HUB_IMAGE},push-by-digest=true,name-canonical=true,push=true,oci-mediatypes=true",
             "--build-arg", f"VERSION={labels['org.opencontainers.image.version']}",
             "--build-arg", f"REVISION={labels['org.opencontainers.image.revision']}",
             *(arg for key, value in annotations.items() for arg in ("--annotation", f"index:{key}={value}")),
             "--file", ROOT / "deploy/hub/Dockerfile.release", directory], timeout=900)
        return oci_digest(json.loads(metadata.read_text()).get("containerimage.digest"))


def tag_hub_image(docker, tag, digest):
    run([*docker, "buildx", "imagetools", "create", "--tag", f"{HUB_IMAGE}:{tag}", f"{HUB_IMAGE}@{digest}"], timeout=60)


def verify_public_hub_image(tag, digest, labels, annotations, directory):
    # An explicit empty registry entry prevents Docker's automatic credential-store fallback.
    # Keep CLI plugin discovery available without importing any credentials or config from it.
    docker_home = Path(os.environ.get("DOCKER_CONFIG") or Path.home() / ".docker")
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        (root / "config.json").write_text(json.dumps({
            "auths": {"ghcr.io": {}}, "cliPluginsExtraDirs": [str(docker_home / "cli-plugins")],
        }))
        docker = ("docker", "--config", root)
        if hub_image_digest(docker, tag) != digest:
            raise ReleaseError("Public Hub image tag does not point to the verified OCI index.")
        manifests = verify_hub_index(hub_image_index(docker, digest), annotations)
        for arch, child in manifests.items():
            platform = f"linux/{arch}"
            ref = f"{HUB_IMAGE}@{child}"
            run([*docker, "pull", "--platform", platform, ref], timeout=180)
            image, = json.loads(run([*docker, "image", "inspect", ref], timeout=30).stdout)
            config_labels = image["Config"].get("Labels") or {}
            if (image["Os"] != "linux" or image["Architecture"] != arch
                    or any(config_labels.get(key) != value for key, value in labels.items())):
                raise ReleaseError(f"Hub image configuration does not match the selected release for {platform}.")
            # Read the installed files from the digest-pinned filesystem without executing it.
            container = run([*docker, "create", "--platform", platform, ref], timeout=30).stdout.strip()
            try:
                with tarfile.open(directory / HUB_PLATFORMS[arch], "r:gz") as archive:
                    for name in ("bin/cito", *(name for name in LINUX_FILES if name.startswith(TELEGRAM_PREFIX + "/"))):
                        path = root / Path(name).name
                        run([*docker, "cp", f"{container}:/usr/local/{name}", path], timeout=30)
                        try:
                            with archive.extractfile(name) as stream:
                                expected = hashlib.file_digest(stream, "sha256").hexdigest()
                            if (path.is_symlink() or not path.is_file() or path.stat().st_mode & 0o777 != LINUX_FILES[name]
                                    or archive_digest(path) != expected):
                                raise ReleaseError(f"Hub image payload differs from the verified release tarball for {platform}: {name}.")
                        finally:
                            path.unlink(missing_ok=True)
            finally:
                cleanup_steps(lambda: run([*docker, "rm", "-v", container], timeout=30))
    print(f"Verified anonymous Hub image pulls and release payloads for linux/amd64 and linux/arm64: {digest}.")


def advance_hub_alias(docker, alias, digest, selected):
    current = hub_image_digest(docker, alias, missing_ok=True)
    if current == digest:
        return
    if current:
        prior = hub_image_index(docker, current)["annotations"].get("org.opencontainers.image.version")
        if not isinstance(prior, str):
            raise ReleaseError(f"Cannot determine the version of the existing Hub alias {alias}.")
        prior = version_tuple(prior)
        if prior > selected:
            return
        if prior == selected:
            raise ReleaseError(f"Hub alias {alias} points to a different digest for the same version.")
    tag_hub_image(docker, alias, digest)
    if hub_image_digest(docker, alias) != digest:
        raise ReleaseError(f"Hub alias {alias} does not point to the verified OCI index after publication.")


def publish_hub_image(tag, sha, directory):
    if (f"https://github.com/{repository().lower()}" != HUB_SOURCE or tag != f"v{version()}"
            or not re.fullmatch(r"[0-9a-f]{40}", sha)
            or run(["git", "rev-parse", "HEAD"], cwd=ROOT).stdout.strip() != sha):
        raise ReleaseError("Hub image publication requires the selected source commit and canonical release target.")
    selected = version_tuple(tag[1:])
    if selected not in stable_release_versions():
        raise ReleaseError("The Hub image requires a published stable GitHub release.")
    labels = {"org.opencontainers.image.source": HUB_SOURCE, "org.opencontainers.image.version": tag[1:],
              "org.opencontainers.image.revision": sha}
    annotations = {**labels, **{f"io.cito.archive.{arch}.sha256": verify_linux_tarball(directory / name, run_cli=False)
                                for arch, name in HUB_PLATFORMS.items()}}
    docker = ("docker",)
    digest = hub_image_digest(docker, tag, missing_ok=True)
    if digest is None:
        # Build and push by digest only. The immutable tag is assigned after validating the index.
        digest = build_hub_index(docker, directory, labels, annotations)
        verify_hub_index(hub_image_index(docker, digest), annotations)
        observed = hub_image_digest(docker, tag, missing_ok=True)
        if observed is None:
            tag_hub_image(docker, tag, digest)
        elif observed != digest:
            raise ReleaseError("The immutable Hub image tag appeared with a different digest; refusing to overwrite it.")
    verify_public_hub_image(tag, digest, labels, annotations, directory)
    # Sample GitHub's release list again after the potentially long build and pull.
    for alias in hub_aliases(selected, stable_release_versions()):
        advance_hub_alias(docker, alias, digest, selected)


def brew_failure_details(result):
    # Keep only structured RuboCop results and known Homebrew error phrases.
    # Paths, source excerpts, URLs and free-form error text may contain secrets.
    patterns = (
        r"(?:[^\r\n]*/)?(Casks/cito\.rb:[0-9]{1,6}:[0-9]{1,6}: [A-Z]: (?:\[Correctable\] )?Cask/[A-Za-z]{1,64}):",
        r"([0-9]{1,6} files? inspected, (?:no|[0-9]{1,6}) offenses? detected)(?:,|$)",
        r"(?:Error: |fatal: )?(Failed to download|Download failed|Permission denied|Could not resolve host|No Cask with this name exists)\b",
    )
    details = []
    for stream in (result.stderr, result.stdout):
        for line in stream[:8192].splitlines():
            for pattern in patterns:
                if match := re.match(pattern, line):
                    detail = match[1]
                    if detail not in details:
                        details.append(detail)
                        if len(details) == 8:
                            return "; ".join(details)
                    break
    return "; ".join(details) or "No safe Homebrew output to display."


def smoke_cask(cask, tap, expected):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        home = root / "home"
        home.mkdir()
        env = {**isolated_env(home), "HOMEBREW_NO_AUTO_UPDATE": "1", "HOMEBREW_NO_INSTALL_CLEANUP": "1", "HOMEBREW_NO_ANALYTICS": "1"}
        def brew(command, *args, check=True):
            # command names (unlike arguments) are fixed at these call sites.
            label = f"brew {command}"
            try:
                result = run(["brew", *command.split(), *args], env=env, check=False)
            except OSError:
                raise ReleaseError(f"{label} could not be started.") from None
            if check and result.returncode:
                raise ReleaseError(f"{label} failed with exit code {result.returncode}. {brew_failure_details(result)}")
            return result

        prefix = Path(brew("--prefix").stdout.strip())
        links = [prefix / "bin" / name for name in ("cito", "cito-mcp")]
        if any(os.path.lexists(path) for path in links):
            raise ReleaseError("Install test requires a clean runner with no existing Cito command links.")
        installed = brew("list --cask --versions", "cito", check=False)
        if installed.returncode == 0 and installed.stdout.strip():
            raise ReleaseError("Install test requires a runner without an existing Cito cask.")
        brew("tap", tap)
        tap_root = Path(brew("--repo", tap).stdout.strip())
        destination = tap_root / "Casks/cito.rb"
        original = destination.read_bytes() if destination.exists() else None
        legacy = tap_root / "Formula/cito.rb"
        legacy_contents = legacy.read_bytes() if legacy.exists() else None
        app = root / "Applications/Cito.app"
        marker = home / ".cito/keep-on-uninstall"
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_text("preserve\n")
        try:
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(cask.read_bytes())
            legacy.unlink(missing_ok=True)
            brew("style --cask", f"{tap}/cito")
            brew("install", f"{tap}/cito", f"--appdir={app.parent}")
            if not app.is_dir():
                raise ReleaseError("Cask did not install the App into its configured appdir.")
            for link in links:
                if not link.is_symlink() or link.resolve() != (app / "Contents/MacOS/Cito").resolve():
                    raise ReleaseError("Cask command link does not point into the installed App.")
                if run([link, "--version"], env=env).stdout.strip() != f"cito v{expected}":
                    raise ReleaseError("Installed command reported the wrong version.")
            brew("uninstall", f"{tap}/cito")
            if os.path.lexists(app) or any(os.path.lexists(link) for link in links):
                raise ReleaseError("Ordinary cask uninstall left the App or command links behind.")
            if marker.read_text() != "preserve\n":
                raise ReleaseError("Ordinary cask uninstall changed user data.")
        finally:
            cleanup_steps(
                lambda: brew("uninstall --cask", f"{tap}/cito", check=False),
                *(lambda link=link: link.unlink() if link.is_symlink() and link.resolve() == (app / "Contents/MacOS/Cito").resolve() else None for link in links),
                lambda: destination.unlink(missing_ok=True) if original is None else destination.write_bytes(original),
                lambda: legacy.write_bytes(legacy_contents) if legacy_contents is not None else None,
            )
    print("Cask install, both CLI links, uninstall, and user-data preservation verified.")


@contextlib.contextmanager
def tap_ssh(root):
    key = required("HOMEBREW_TAP_SSH_KEY")
    keys = gh(["api", "meta"])["ssh_keys"]
    known_hosts = root / "known_hosts"
    known_hosts.touch(mode=0o600, exist_ok=False)
    known_hosts.write_text("".join(f"github.com {value}\n" for value in keys))
    agent = run(["ssh-agent", "-s"]).stdout
    env = {**os.environ, **dict(re.findall(r"(SSH_AUTH_SOCK|SSH_AGENT_PID)=([^;]+);", agent))}
    env["GIT_SSH_COMMAND"] = f"ssh -o StrictHostKeyChecking=yes -o UserKnownHostsFile={shlex.quote(str(known_hosts))}"
    try:
        run(["ssh-add", "-"], input=key + "\n", env=env)
        yield env
    finally:
        cleanup_steps(lambda: run(["ssh-agent", "-k"], env=env))


def tap_allows_update(current, desired, expected):
    def fields(text):
        versions = re.findall(r'^\s*version "([^"]+)"', text, re.M)
        hashes = re.findall(r'^\s*sha256 "([0-9a-f]{64})"', text, re.M)
        if len(versions) != 1 or len(hashes) != 1:
            raise ReleaseError("Cask must have one concrete version and archive checksum.")
        version_tuple(versions[0])
        return versions[0], hashes[0]

    desired_version, desired_hash = fields(desired)
    if desired_version != expected:
        raise ReleaseError("Generated Cask does not match the selected release version.")
    if current is None:
        return True
    current_version, current_hash = fields(current)
    if version_tuple(current_version) > version_tuple(expected):
        return False
    if current_version == expected and current_hash != desired_hash:
        raise ReleaseError("Refusing to change the archive checksum of an existing tap version.")
    return True


def update_tap(tag, cask):
    target = required("HOMEBREW_TAP_REPOSITORY")
    if not re.fullmatch(r"[\w.-]+/homebrew-[\w.-]+", target):
        raise ReleaseError("Tap target must be an explicit GitHub owner/homebrew-name repository.")
    owner, name = target.split("/")
    tap = f"{owner}/{name.removeprefix('homebrew-')}"
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        clone = root / "tap"
        run(["git", "clone", "--depth", "1", "--branch", "main", f"https://github.com/{target}.git", clone])
        destination = clone / "Casks/cito.rb"
        current = destination.read_text() if destination.exists() else None
        if not tap_allows_update(current, cask.read_text(), version()):
            print("Tap already contains a newer release; refusing a downgrade.")
            return
        smoke_cask(cask, tap, version())
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(cask.read_bytes())
        (clone / "Formula/cito.rb").unlink(missing_ok=True)
        run(["git", "add", "-A"], cwd=clone)
        if not run(["git", "diff", "--cached", "--name-only"], cwd=clone).stdout.strip():
            print("Tap already matches the verified release.")
            return
        run(["git", "config", "user.name", "github-actions[bot]"], cwd=clone)
        run(["git", "config", "user.email", "41898282+github-actions[bot]@users.noreply.github.com"], cwd=clone)
        run(["git", "-c", "commit.gpgsign=false", "commit", "-m", f"Update Cito to {tag}"], cwd=clone)
        with tap_ssh(root) as env:
            run(["git", "push", f"git@github.com:{target}.git", "HEAD:refs/heads/main"], cwd=clone, env=env)
        expected = run(["git", "rev-parse", "HEAD"], cwd=clone).stdout.strip()
        observed = run(["git", "ls-remote", f"https://github.com/{target}.git", "refs/heads/main"]).stdout.split()
        if not observed or observed[0] != expected:
            raise ReleaseError("Tap head changed after push. Reconcile its current contents before retrying.")
        print(f"Verified Cask pushed to {target} main.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check")
    commands.add_parser("check-pages-release")
    command = commands.add_parser("bundle")
    command.add_argument("destination", type=Path)
    command = commands.add_parser("render-cask")
    command.add_argument("--sha256", required=True)
    command.add_argument("--output", required=True, type=Path)
    command = commands.add_parser("validate-tag")
    command.add_argument("tag")
    command = commands.add_parser("candidate")
    command.add_argument("sha")
    command.add_argument("destination", type=Path)
    command = commands.add_parser("assets")
    command.add_argument("tag")
    command.add_argument("directory", type=Path)
    command.add_argument("--archive", choices=RELEASE_ARCHIVES)
    command = commands.add_parser("build-linux")
    command.add_argument("arch", choices=[arch for arch, _ in LINUX_ARCHIVES.values()])
    command.add_argument("directory", type=Path)
    command = commands.add_parser("verify-linux")
    command.add_argument("archive", type=Path)
    command.add_argument("--extract-to", type=Path)
    command = commands.add_parser("sign")
    command.add_argument("app", type=Path)
    command.add_argument("archive", type=Path)
    command = commands.add_parser("publish")
    command.add_argument("tag")
    command.add_argument("directory", type=Path)
    command = commands.add_parser("publish-hub-image")
    command.add_argument("tag")
    command.add_argument("sha")
    command.add_argument("directory", type=Path)
    command = commands.add_parser("tap")
    command.add_argument("tag")
    command.add_argument("cask", type=Path)
    args = parser.parse_args()
    try:
        if args.command in ("assets", "publish", "tap") and args.tag != f"v{version()}":
            raise ReleaseError("Selected release does not match the canonical version.")
        if args.command == "check":
            print(check_metadata())
        elif args.command == "check-pages-release":
            print(check_pages_release())
        elif args.command == "bundle":
            bundle(args.destination.resolve())
        elif args.command == "render-cask":
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(render_cask((ROOT / "packaging/homebrew/cito.rb").read_text(), version(), args.sha256))
        elif args.command == "validate-tag":
            validate_tag(args.tag)
        elif args.command == "candidate":
            candidate(args.sha, args.destination.resolve())
        elif args.command == "assets":
            archives = (args.archive,) if args.archive else RELEASE_ARCHIVES
            output("reused", str(existing_assets(args.tag, args.directory.resolve(), archives)).lower())
        elif args.command == "build-linux":
            build_linux(args.arch, args.directory.resolve())
        elif args.command == "verify-linux":
            print(verify_linux_tarball(args.archive.absolute(), prefix=args.extract_to))
        elif args.command == "sign":
            notarize(args.app.resolve(), args.archive.absolute())
        elif args.command == "publish":
            publish(args.tag, args.directory.resolve())
        elif args.command == "publish-hub-image":
            publish_hub_image(args.tag, args.sha, args.directory.resolve())
        elif args.command == "tap":
            update_tap(args.tag, args.cask.resolve())
    except (ReleaseError, OSError, ValueError, KeyError, tarfile.TarError, EOFError, subprocess.SubprocessError) as error:
        message = str(error) if isinstance(error, ReleaseError) else "Release input or native tool operation failed. No credential values are logged."
        print(f"ERROR: {message}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
