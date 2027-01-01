"""Behavior tests for version, Cask, artifact, and native signing contracts."""

import contextlib
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler
import importlib.util
import io
import json
import os
from pathlib import Path
import plistlib
import pty
import select
import shutil
import socket
import socketserver
import subprocess
import sys
import tarfile
import tempfile
import termios
import threading
import time
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("cito_release", Path(__file__).with_name("release.py"))
release = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release)

HOST_FILES = (
    "claude/.claude-plugin/plugin.json", "claude/.mcp.json", "claude/hooks/hooks.json",
    "codex/.codex-plugin/plugin.json", "codex/.mcp.json",
)
HOOK = "Resources/plugins/claude/bin/cito-claude-hook"


def bundle_fixture(app, version, plugin_ids, *, nested=True):
    contents = app / "Contents"
    quit_targets = cask_data(release.ROOT / "packaging/homebrew/cito.rb")["uninstall"]["quit"]
    outer_id, *nested_ids = [quit_targets] if isinstance(quit_targets, str) else quit_targets
    info = {"CFBundleIdentifier": outer_id, "CFBundleShortVersionString": version, "CFBundleVersion": version}
    ui = "Helpers/cito-ui"
    files = {
        "Info.plist": plistlib.dumps(info),
        "MacOS/Cito": b"launcher", "Helpers/cito-native": b"helper",
        "Resources/AppIcon.icns": b"icon",
        "Resources/plugins/pi/package.json": json.dumps({"version": version, "pi": {"extensions": ["./cito-bridge.ts"]}}).encode(),
        "Resources/plugins/pi/cito-bridge.ts": b"export {};",
        HOOK: b"hook",
        **{f"Resources/plugins/{name}": b"{}" for name in HOST_FILES},
        **{f"Resources/plugins/{name}": json.dumps({"version": version}).encode()
           for name in release.HOST_MANIFESTS},
    }
    if nested:
        nested_id, = nested_ids
        ui = "Helpers/Cito.app/Contents/MacOS/cito-ui"
        files["Helpers/Cito.app/Contents/Resources/AppIcon.icns"] = b"icon"
        files["Helpers/Cito.app/Contents/Info.plist"] = plistlib.dumps({
            **info, "CFBundleIdentifier": nested_id, "CFBundleExecutable": "cito-ui",
        })
    files[ui] = b"helper"
    for plugin in plugin_ids:
        files[f"Resources/plugins/{plugin}/plugin.json"] = json.dumps({"version": version, "command": ["./driver"]}).encode()
        files[f"Resources/plugins/{plugin}/driver"] = b"plugin driver"
    for name, data in files.items():
        path = contents / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        executable = name in ("MacOS/Cito", "Helpers/cito-native", ui, HOOK) or name.endswith("/driver")
        path.chmod(0o755 if executable else 0o644)
    if nested:
        alias = contents / "Helpers/cito-ui"
        alias.unlink(missing_ok=True)
        alias.symlink_to((contents / ui).relative_to(alias.parent))
    for path in (app, *app.rglob("*")):
        if path.is_dir():
            path.chmod(0o755)
    return contents / ui


class BundleVerificationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.app = Path(self.directory.name) / "Cito.app"
        self.plugin_ids = [path.parent.name for path in (release.ROOT / "plugins").glob("*/plugin.json")]
        bundle_fixture(self.app, "1.2.3", self.plugin_ids, nested=False)
        self.plugin = self.app / "Contents/Resources/plugins/claude"
        self.driver = self.plugin / "driver"

    def test_pi_extension_requires_a_readable_package_and_declared_file(self):
        pi = self.plugin.parent / "pi"
        with patch.object(release, "run", side_effect=self.command):
            for name in ("package.json", "cito-bridge.ts"):
                path = pi / name
                original = path.read_bytes()
                path.unlink()
                with self.subTest(name=name, missing=True), self.assertRaisesRegex(release.ReleaseError, name):
                    release.verify_bundle(self.app, "1.2.3")
                path.write_bytes(original)
                path.chmod(0o600)
                with self.subTest(name=name, private=True), self.assertRaisesRegex(release.ReleaseError, name):
                    release.verify_bundle(self.app, "1.2.3")
                path.chmod(0o644)
            package = pi / "package.json"
            package.write_text('{"version":"1.2.3","pi":{"extensions":["./other.ts"]}}')
            with self.assertRaisesRegex(release.ReleaseError, "must declare"):
                release.verify_bundle(self.app, "1.2.3")
            package.write_text('{"version":"1.2.2","pi":{"extensions":["./cito-bridge.ts"]}}')
            with self.assertRaisesRegex(release.ReleaseError, "Packaged Pi extension version"):
                release.verify_bundle(self.app, "1.2.3")

    def test_host_integration_files_and_executable_hook_are_required(self):
        with patch.object(release, "run", side_effect=self.command) as native:
            for name in (HOOK, *(f"Resources/plugins/{name}" for name in HOST_FILES)):
                path = self.app / "Contents" / name
                absent = path.with_suffix(".absent")
                path.rename(absent)
                with self.subTest(name=name), self.assertRaisesRegex(release.ReleaseError, "missing a required release component"):
                    release.verify_bundle(self.app, "1.2.3")
                absent.rename(path)
            hook = self.app / "Contents" / HOOK
            hook.chmod(0o655)
            with self.assertRaisesRegex(release.ReleaseError, "public permissions"):
                release.verify_bundle(self.app, "1.2.3")
            native.assert_not_called()
            hook.chmod(0o755)
            release.verify_bundle(self.app, "1.2.3")
            native.assert_any_call(["/usr/bin/lipo", "-archs", hook])

    def test_cask_matches_outer_and_nested_bundle_identifiers(self):
        nested_app = self.app.parent / "nested" / "Cito.app"
        nested_ui = bundle_fixture(nested_app, "1.2.3", self.plugin_ids)
        outer_id, nested_id = cask_data(release.ROOT / "packaging/homebrew/cito.rb")["uninstall"]["quit"]
        for app, ui in ((self.app, self.app / "Contents/Helpers/cito-ui"), (nested_app, nested_ui)):
            with self.subTest(app=app), patch.object(release, "run", side_effect=self.command) as native:
                release.verify_bundle(app, "1.2.3")
                native.assert_any_call(["/usr/bin/lipo", "-archs", ui])

        flat_plist = self.app / "Contents/Info.plist"
        outer_plist = nested_app / "Contents/Info.plist"
        nested_plist = nested_app / "Contents/Helpers/Cito.app/Contents/Info.plist"
        for app, replacements in (
            (self.app, {flat_plist: "com.example.wrong"}),
            (self.app, {flat_plist: nested_id}),
            (nested_app, {outer_plist: "com.example.wrong"}),
            (nested_app, {nested_plist: "com.example.wrong"}),
            (nested_app, {outer_plist: nested_id, nested_plist: outer_id}),
        ):
            originals = {path: path.read_bytes() for path in replacements}
            for path, identifier in replacements.items():
                info = plistlib.loads(originals[path])
                path.write_bytes(plistlib.dumps({**info, "CFBundleIdentifier": identifier}))
            with self.subTest(replacements=replacements), patch.object(release, "run") as native:
                with self.assertRaisesRegex(release.ReleaseError, "Cask quit target"):
                    release.verify_bundle(app, "1.2.3")
                native.assert_not_called()
            for path, data in originals.items():
                path.write_bytes(data)

    def test_nested_app_requires_both_versions_and_icon(self):
        bundle_fixture(self.app, "1.2.3", self.plugin_ids)
        contents = self.app / "Contents/Helpers/Cito.app/Contents"
        plist = contents / "Info.plist"
        original = plist.read_bytes()
        with patch.object(release, "run") as native:
            for key in ("CFBundleShortVersionString", "CFBundleVersion"):
                plist.write_bytes(plistlib.dumps({**plistlib.loads(original), key: "1.2.4"}))
                with self.subTest(key=key), self.assertRaisesRegex(release.ReleaseError, "Nested Cito.app version"):
                    release.verify_bundle(self.app, "1.2.3")
            plist.write_bytes(original)
            (contents / "Resources/AppIcon.icns").unlink()
            with self.assertRaisesRegex(release.ReleaseError, "Nested Cito.app is missing Resources/AppIcon.icns"):
                release.verify_bundle(self.app, "1.2.3")
            native.assert_not_called()

    def test_nested_companion_requires_a_relocatable_finder_alert_alias(self):
        nested_ui = bundle_fixture(self.app, "1.2.3", self.plugin_ids)
        alias = self.app / "Contents/Helpers/cito-ui"
        for target in (None, "cito-native", nested_ui):
            alias.unlink(missing_ok=True)
            if target is not None:
                alias.symlink_to(target)
            with self.subTest(target=target), self.assertRaisesRegex(release.ReleaseError, "helper alias"):
                release.verify_bundle(self.app, "1.2.3")

    def test_host_manifests_require_the_expected_version(self):
        with patch.object(release, "run") as native:
            for name in release.HOST_MANIFESTS:
                manifest = self.plugin.parent / name
                original = manifest.read_bytes()
                for broken in ('{"version":"1.2.4"}', '{}', '{'):
                    manifest.write_text(broken)
                    with self.subTest(name=name, broken=broken), self.assertRaisesRegex(release.ReleaseError, name):
                        release.verify_bundle(self.app, "1.2.3")
                manifest.write_bytes(original)
            native.assert_not_called()

    def test_source_only_files_are_rejected_at_any_plugin_depth(self):
        source = self.plugin / "nested/source"
        source.mkdir(parents=True)
        with patch.object(release, "run") as native:
            for path in (source / "lib.rs", self.plugin / "README.md"):
                path.write_text("source-only fixture")
                with self.subTest(path=path), self.assertRaisesRegex(release.ReleaseError, "Source-only file"):
                    release.verify_bundle(self.app, "1.2.3")
                path.unlink()
            native.assert_not_called()

    def test_private_directories_and_executables_fail_before_native_checks(self):
        with patch.object(release, "run") as native:
            for path in (self.app, self.plugin, self.driver, self.app / "Contents/Helpers/cito-ui"):
                path.chmod(0o744)
                with self.subTest(path=path), self.assertRaisesRegex(release.ReleaseError, "public permissions"):
                    release.verify_bundle(self.app, "1.2.3")
                path.chmod(0o755)
            native.assert_not_called()

    def test_all_builtin_plugins_must_be_present_at_the_expected_version(self):
        manifest = self.plugin / "plugin.json"
        value = json.loads(manifest.read_text())
        manifest.unlink()
        with patch.object(release, "run", side_effect=self.command):
            with self.assertRaisesRegex(release.ReleaseError, "Built-in plugin missing or version mismatched: claude"):
                release.verify_bundle(self.app, "1.2.3")
            value["version"] = "1.2.2"
            manifest.write_text(json.dumps(value))
            with self.assertRaisesRegex(release.ReleaseError, "Built-in plugin missing or version mismatched: claude"):
                release.verify_bundle(self.app, "1.2.3")

    def command(self, argv, **kwargs):
        output = "arm64" if str(argv[0]).endswith("lipo") else "cito v1.2.3"
        return subprocess.CompletedProcess(argv, 0, output, "")

    def test_missing_and_nonexecutable_manifest_commands_are_rejected(self):
        self.driver.unlink()
        with patch.object(release, "run", side_effect=self.command):
            for exists in (False, True):
                if exists:
                    self.driver.write_text("fixture")
                    self.driver.chmod(0o600)
                with self.subTest(exists=exists), self.assertRaisesRegex(release.ReleaseError, "missing or not executable"):
                    release.verify_bundle(self.app, "1.2.3")

    def test_manifest_command_outside_bin_is_architecture_verified(self):
        self.driver.write_text("fixture")
        self.driver.chmod(0o755)
        with patch.object(release, "run", side_effect=self.command) as run:
            release.verify_bundle(self.app, "1.2.3")
            self.assertTrue(any(call.args[0] == ["/usr/bin/lipo", "-archs", self.driver] for call in run.call_args_list))
        def wrong_arch(argv, **kwargs):
            if argv[-1] == self.driver:
                return subprocess.CompletedProcess(argv, 0, "x86_64", "")
            return self.command(argv, **kwargs)
        with patch.object(release, "run", side_effect=wrong_arch), self.assertRaisesRegex(release.ReleaseError, "arm64"):
            release.verify_bundle(self.app, "1.2.3")


@unittest.skipUnless(sys.platform == "darwin", "The native test bundle requires macOS")
class BundleLauncherTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory()
        cls.addClassCleanup(directory.cleanup)
        cls.root = Path(directory.name).resolve()
        # A debug build does not publish into the repository's bin directories.
        build = subprocess.run(
            ["cargo", "build", "--locked", "-p", "cito-native", "--bin", "cito-native", "--message-format=json"],
            cwd=release.ROOT, text=True, stdout=subprocess.PIPE, check=True, timeout=900,
        )
        native, = (item["executable"] for item in map(json.loads, build.stdout.splitlines())
                   if item["reason"] == "compiler-artifact" and item["target"]["name"] == "cito-native"
                   and item.get("executable"))
        home = cls.root / "home"
        home.mkdir()
        cls.env = release.isolated_env(home)
        app = cls.root / "Cito.app"
        subprocess.run([native, "setup", "--build-app", app, "--json"],
                       env=cls.env, cwd=cls.root, check=True, stdout=subprocess.PIPE, timeout=60)
        cls.launcher = cls.root / "cito"
        cls.launcher.symlink_to(app / "Contents/MacOS/Cito")
        cls.app = app

    def test_symlinked_cito_without_args_prints_usage_on_a_terminal(self):
        env = {**self.env, "CITO_CONFIG_PATH": str(self.root / "missing.json")}
        master, slave = pty.openpty()
        try:
            result = subprocess.run([self.launcher], stdin=slave, env=env, cwd=self.root,
                                    text=True, capture_output=True, timeout=10)
        finally:
            os.close(slave)
            os.close(master)
        self.assertEqual(result.returncode, 0, result.stderr)
        help_result = release.run([self.launcher, "--help"], env=env, cwd=self.root, timeout=10)
        self.assertIn("Usage:", result.stdout)
        self.assertEqual(result.stdout, help_result.stdout)

    def test_symlinked_cito_without_args_initializes_mcp_and_exits_on_eof(self):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        env = {**self.env, "CITO_DAEMON_PORT": str(port)}
        Path(env["CITO_CONFIG_PATH"]).write_text("{}\n")
        # Own the daemon so MCP connects to it without leaving a background process behind.
        with subprocess.Popen([self.launcher, "daemon"], env=env, cwd=self.root, stdin=subprocess.DEVNULL) as daemon:
            try:
                deadline = time.monotonic() + 10
                while True:
                    self.assertIsNone(daemon.poll(), "Test daemon exited before becoming healthy")
                    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=0.1)) as connection:
                        try:
                            connection.request("GET", "/health")
                            health = json.load(connection.getresponse())
                        except (OSError, http.client.HTTPException):
                            health = {}
                    if health.get("pid") == daemon.pid and health.get("stateDir") == env["CITO_STATE_DIR"]:
                        break
                    self.assertLess(time.monotonic(), deadline, "Test daemon did not become healthy")
                    time.sleep(0.05)
                initialize = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": "2024-11-05", "capabilities": {},
                    "clientInfo": {"name": "bundle-fixture", "version": "1.0"},
                }}
                result = subprocess.run([self.launcher], input=json.dumps(initialize) + "\n",
                                        env=env, cwd=self.root, text=True, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                response = json.loads(result.stdout)
                self.assertEqual(response["id"], initialize["id"])
                self.assertEqual(response["result"]["serverInfo"]["version"], release.version())
            finally:
                if daemon.poll() is None:
                    daemon.terminate()
                    try:
                        daemon.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        daemon.kill()
                        daemon.wait()

    def test_real_dmg_passes_release_verification_and_detaches_owned_mount(self):
        archive = self.root / release.ARCHIVE
        release.create_dmg(self.app, archive)
        release.run(["/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none", archive])
        digest = release.write_checksum(archive)
        native = release.run
        mountpoints = []

        def observe_native(argv, **kwargs):
            if argv[:3] == ["/usr/bin/xcrun", "stapler", "validate"]:
                return subprocess.CompletedProcess(argv, 0, "", "")
            if argv[:2] == ["/usr/bin/hdiutil", "attach"]:
                mountpoints.append(argv[argv.index("-mountpoint") + 1])
            return native(argv, **kwargs)

        # An attachment of the original image must neither be reused nor detached.
        preexisting = self.root / "preexisting-mount"
        preexisting.mkdir()
        native(["/usr/bin/hdiutil", "attach", "-readonly", "-nobrowse", "-noautoopen",
                "-mountpoint", preexisting, archive])
        try:
            with patch.object(release, "run", side_effect=observe_native), patch.object(release, "verify_team_id"):
                self.assertEqual(release.verify_archive(archive), digest)
            self.assertTrue(preexisting.is_mount())
        finally:
            native(["/usr/bin/hdiutil", "detach", preexisting])
        mountpoint, = mountpoints
        self.assertEqual(release.archive_digest(archive), digest)
        self.assertNotIn(str(mountpoint), native(["/sbin/mount"]).stdout)
        self.assertFalse(mountpoint.exists())

    def test_generated_bundle_passes_release_verification(self):
        release.verify_bundle(self.app, release.version())
        staged = Path(self.env["CITO_STATE_DIR"]) / "runtime/plugins"
        for manifest in (release.ROOT / "plugins").glob("*/plugin.json"):
            self.assertEqual((staged / manifest.parent.name / "plugin.json").read_bytes(), manifest.read_bytes())
        self.assertFalse(list(staged.rglob("*.rs")))
        self.assertFalse(list(staged.rglob("README.md")))


class CleanupTests(unittest.TestCase):
    def test_secondary_failure_does_not_skip_cleanup_or_mask_primary(self):
        observed = []
        def failed():
            observed.append("first")
            raise OSError("sensitive cleanup diagnostic")
        def last():
            observed.append("last")
        with contextlib.redirect_stderr(io.StringIO()) as output:
            with self.assertRaisesRegex(RuntimeError, "primary"):
                try:
                    raise RuntimeError("primary")
                finally:
                    release.cleanup_steps(failed, last)
            self.assertEqual(observed, ["first", "last"])
            self.assertNotIn("sensitive", output.getvalue())
            observed.clear()
            with self.assertRaises(release.ReleaseError):
                release.cleanup_steps(failed, last)
            self.assertEqual(observed, ["first", "last"])


class MetadataTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        crate = self.root / "crates/cito-native/Cargo.toml"
        crate.parent.mkdir(parents=True)
        crate.write_text('[package]\nname = "cito-native"\nversion = "1.2.3"\n')
        (self.root / "Cargo.lock").write_text('version = 4\n[[package]]\nname = "cito-native"\nversion = "1.2.3"\n')
        for name in (*release.VERSION_FILES, "plugins/sample/plugin.json"):
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            value = {"version": "1.2.3"}
            if name.endswith("marketplace.json"):
                value["plugins"] = [{"version": "1.2.3"}]
            path.write_text(json.dumps(value))
        (self.root / "site/docs").mkdir(parents=True)
        for name in ("site/index.html", "site/docs/guide.html"):
            (self.root / name).write_text('<meta name="application-version" content="1.2.3" />\n'
                                          '<footer><strong>Cito v1.2.3</strong></footer>\n')
        (self.root / "README.md").write_text('```sh\ncito --version\n# -> cito v1.2.3\n```\n')
        (self.root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.93.1"\n')
        dockerfile = self.root / "deploy/hub/Dockerfile"
        dockerfile.parent.mkdir(parents=True)
        dockerfile.write_text('FROM rust:1.93.1-bookworm AS builder\nFROM debian:bookworm-slim\n')

    def test_all_metadata_matches_canonical_crate(self):
        self.assertEqual(release.check_metadata(self.root), "1.2.3")

    def test_metadata_matches_all_five_repository_pages(self):
        self.assertEqual(len(list((release.ROOT / "site").rglob("*.html"))), 5)
        self.assertEqual(release.check_metadata(), release.version())

    def test_lock_plugin_marketplace_and_website_drift_are_rejected(self):
        for relative in (
            "Cargo.lock", *release.VERSION_FILES, "plugins/sample/plugin.json", "site/index.html",
        ):
            with self.subTest(path=relative):
                path = self.root / relative
                original = path.read_text()
                path.write_text(original.replace("1.2.3", "1.2.4"))
                with self.assertRaises(release.ReleaseError):
                    release.check_metadata(self.root)
                path.write_text(original)

    def test_missing_stale_and_nonvisible_footer_are_rejected_on_nested_pages(self):
        page = self.root / "site/docs/guide.html"
        original = page.read_text()
        for footer in (
            '', '<footer>Cito v1.2.4</footer>', '<footer><!-- Cito v1.2.3 --></footer>',
            '<footer><span title="Cito v1.2.3"></span></footer>', '<p>Cito v1.2.3</p>',
            '<footer><script>Cito v1.2.3</script><style>Cito v1.2.3</style></footer>',
            '<footer><template><strong>Cito v1.2.3</strong></template></footer>',
            '<footer><span hidden>Cito v1.2.3</span></footer>',
            '<footer><span aria-hidden="true">Cito v1.2.3</span></footer>',
            '<footer hidden>Cito v1.2.3</footer>',
            '<div hidden><footer>Cito v1.2.3</footer></div>',
            '<footer><span hidden>Cito v1.2.3</span><strong>Cito v1.2.4</strong></footer>',
        ):
            page.write_text(original.split('<footer>')[0] + footer)
            with self.subTest(footer=footer), self.assertRaisesRegex(release.ReleaseError, "footer version.*site/docs/guide.html"):
                release.check_metadata(self.root)

    def test_nested_hidden_text_cannot_mask_a_visible_footer_version(self):
        page = self.root / "site/docs/guide.html"
        head = page.read_text().split('<footer>')[0]
        page.write_text(head + '<footer><span aria-hidden="TRUE"><br><em>Cito v1.2.4</em>'
                               '<strong>Cito v1.2.4</strong></span>'
                               '<strong>Cito <span hidden>v1.2.4</span>v1.2.3</strong></footer>')
        self.assertEqual(release.check_metadata(self.root), "1.2.3")

    def test_inline_styles_on_or_around_the_footer_are_noncanonical(self):
        page = self.root / "site/docs/guide.html"
        meta = page.read_text().split('<footer>')[0]
        footer = '<footer>Cito v1.2.3</footer>'
        for markup in (
            f'<html style=""><head>{meta}</head><body>{footer}</body></html>',
            f'<html><head>{meta}</head><body style="color: red">{footer}</body></html>',
            meta + f'<div style="display:none"><section>{footer}</section></div>',
            meta + '<footer style>Cito v1.2.3</footer>',
            meta + '<footer><span style="display: /* hide */ none">Cito v1.2.3</span></footer>',
            meta + '<footer><span style="display:none;display:inline">Cito v1.2.3</span></footer>',
            meta + '<footer><span style="display:none!important"></span>Cito v1.2.3</footer>',
            meta + '<footer><span hidden style="color: red; VISIBILITY: HIDDEN !IMPORTANT;">'
            'Ignored</span>Cito v1.2.3</footer>',
            meta + '<footer><img style="--logical-w: 380;">Cito v1.2.3</footer>',
            meta + '<footer><img style="">Cito v1.2.3</footer>',
        ):
            with self.subTest(markup=markup), self.assertRaisesRegex(
                release.ReleaseError, "Website footer version.*site/docs/guide.html",
            ):
                page.write_text(markup)
                release.check_metadata(self.root)

    def test_inline_styles_outside_footer_do_not_affect_visible_footer_text(self):
        page = self.root / "site/docs/guide.html"
        meta = page.read_text().split('<footer>')[0]
        page.write_text(meta + '<main style="color: red"><img style="--logical-w: 380;"></main>'
                               '<img style="--logical-w: 380;">'
                               '<footer><strong aria-hidden="false">Cito v1.2.3</strong></footer>')
        self.assertEqual(release.check_metadata(self.root), "1.2.3")

    def test_readme_cli_version_must_be_present_and_current(self):
        for line in ('cito --version', '# -> cito v1.2.4'):
            (self.root / "README.md").write_text(line + '\n')
            with self.subTest(line=line), self.assertRaisesRegex(release.ReleaseError, "README.md CLI example"):
                release.check_metadata(self.root)

    def test_docker_builder_must_match_the_declared_toolchain(self):
        dockerfile = self.root / "deploy/hub/Dockerfile"
        for image in ("rust:1-bookworm", "rust:1.94.0-bookworm", "rust:1.93.1-slim-bookworm"):
            dockerfile.write_text(f"FROM {image} AS builder\n")
            with self.subTest(image=image), self.assertRaisesRegex(release.ReleaseError, "Rust builder"):
                release.check_metadata(self.root)
        dockerfile.write_text("FROM rust:1.94.0-bookworm AS builder\n")
        (self.root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.94.0"\n')
        self.assertEqual(release.check_metadata(self.root), "1.2.3")

    def test_nested_marketplace_version_is_checked(self):
        path = self.root / release.VERSION_FILES[0]
        data = json.loads(path.read_text())
        data["plugins"][0]["version"] = "1.2.4"
        path.write_text(json.dumps(data))
        with self.assertRaises(release.ReleaseError):
            release.check_metadata(self.root)

    def test_empty_marketplace_cannot_pass_with_matching_top_level_version(self):
        path = self.root / release.VERSION_FILES[0]
        path.write_text(json.dumps({"version": "1.2.3", "plugins": []}))
        with self.assertRaisesRegex(release.ReleaseError, "at least one plugin"):
            release.check_metadata(self.root)

    def test_versions_compare_numerically_and_reject_unsupported_tags(self):
        self.assertGreater(release.version_tuple("0.10.0"), release.version_tuple("0.9.99"))
        for value in ("01.2.3", "1.2", "v1.2.3", "1.2.3-rc.1", '1.2.3"; exit'):
            with self.subTest(value=value), self.assertRaises(release.ReleaseError):
                release.version_tuple(value)


RUBY_CASK = r'''
require "json"
class Probe
  attr_reader :data
  def initialize
    @data = { "binaries" => [] }
  end
  def version(value = nil)
    @data["version"] = value if value
    @data["version"]
  end
  def appdir
    ENV.fetch("TEST_APPDIR")
  end
  def binary(source, target:)
    @data["binaries"] << [source, target]
  end
  def depends_on(**kwargs)
    (@data["depends_on"] ||= {}).merge!(kwargs)
  end
  def method_missing(name, *args, **kwargs)
    @data[name.to_s] = kwargs.empty? ? args : kwargs
  end
end
def cask(name, &block)
  probe = Probe.new
  probe.instance_eval(&block)
  puts JSON.generate(probe.data.merge("token" => name))
end
load ARGV.fetch(0)
'''


def cask_data(path, appdir="/Applications", home=None):
    result = subprocess.run(
        ["/usr/bin/ruby", "-e", RUBY_CASK, str(path)],
        env={**os.environ, "TEST_APPDIR": appdir, "HOME": str(home or path.parent)},
        text=True, capture_output=True, check=True,
    )
    return json.loads(result.stdout)


def linux_fixture(archive, *, machine=62, changes=None):
    header = bytearray(64)
    header[:7] = b"\x7fELF\x02\x01\x01"
    header[16:20] = b"\x03\x00" + machine.to_bytes(2, "little")
    pi = "share/cito/plugins/pi"
    telegram = "share/cito/plugins/telegram"
    files = {
        "bin/cito": (header, 0o755),
        "bin/cito-mcp": (release.MCP_SHIM, 0o755),
        f"{pi}/bin/cito-plugin-pi": (header, 0o755),
        f"{pi}/plugin.json": (json.dumps({"version": release.version(), "id": "pi",
                                          "command": ["./bin/cito-plugin-pi"]}).encode(), 0o644),
        f"{pi}/package.json": (json.dumps({"version": release.version(),
                                           "pi": {"extensions": ["./cito-bridge.ts"]}}).encode(), 0o644),
        f"{pi}/cito-bridge.ts": (b"export {};", 0o644),
        f"{telegram}/plugin.json": ((release.ROOT / "plugins/telegram/plugin.json").read_bytes(), 0o644),
        f"{telegram}/bin/cito-plugin-telegram": (header, 0o755),
        **(changes or {}),
    }
    with tarfile.open(archive, "w:gz") as tar:
        for name, file in files.items():
            if file is None:
                continue
            data, mode = file
            entry = tarfile.TarInfo(name)
            entry.mode = mode
            if isinstance(data, str):
                entry.type = tarfile.SYMTYPE
                entry.linkname = data
                tar.addfile(entry)
            else:
                entry.size = len(data)
                tar.addfile(entry, io.BytesIO(data))
    return release.write_checksum(archive)


class LinuxTarballTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.archive = self.root / "cito-linux-x86_64.tar.gz"

    def test_both_architectures_validate_checksum_layout_and_extracted_cli(self):
        for arch, machine in (("x86_64", 62), ("aarch64", 183)):
            with self.subTest(arch=arch):
                archive = self.root / f"cito-linux-{arch}.tar.gz"
                digest = linux_fixture(archive, machine=machine)
                prefix = self.root / f"{arch} prefix"

                def native(argv, **kwargs):
                    self.assertEqual(argv, [prefix / "bin/cito", "--version"])
                    self.assertEqual(argv[0].stat().st_mode & 0o777, 0o755)
                    self.assertEqual({str(p.relative_to(prefix)) for p in prefix.rglob("*") if p.is_file()}, {
                        "bin/cito", "bin/cito-mcp", "share/cito/plugins/pi/cito-bridge.ts",
                        "share/cito/plugins/pi/plugin.json", "share/cito/plugins/pi/package.json",
                        "share/cito/plugins/pi/bin/cito-plugin-pi",
                        "share/cito/plugins/telegram/plugin.json", "share/cito/plugins/telegram/bin/cito-plugin-telegram",
                    })
                    return subprocess.CompletedProcess(argv, 0, f"cito v{release.version()}\n", "")

                with patch.object(release, "run", side_effect=native) as command:
                    self.assertEqual(release.verify_linux_tarball(archive, prefix=prefix), digest)
                    command.assert_called_once()

    def test_wrong_architecture_and_non_elf_driver_fail_before_execution(self):
        for machine, changes in ((183, {}), (62, {"share/cito/plugins/pi/bin/cito-plugin-pi": (b"Darwin binary", 0o755)})):
            linux_fixture(self.archive, machine=machine, changes=changes)
            with self.subTest(machine=machine), patch.object(release, "run") as native:
                with self.assertRaisesRegex(release.ReleaseError, "x86_64 ELF e_machine"):
                    release.verify_linux_tarball(self.archive)
                native.assert_not_called()

    def test_telegram_driver_requires_the_archive_architecture(self):
        name = "share/cito/plugins/telegram/bin/cito-plugin-telegram"
        arm_archive = self.root / "cito-linux-aarch64.tar.gz"
        linux_fixture(arm_archive, machine=183)
        with tarfile.open(arm_archive) as tar:
            wrong_driver = tar.extractfile(name).read()
        linux_fixture(self.archive, changes={name: (wrong_driver, 0o755)})
        with patch.object(release, "run") as native:
            with self.assertRaisesRegex(release.ReleaseError, f"x86_64 ELF e_machine in {name}"):
                release.verify_linux_tarball(self.archive)
            native.assert_not_called()

    def test_rejects_bad_permissions_missing_and_forbidden_members(self):
        cases = (
            ("bin/cito-mcp", (release.MCP_SHIM, 0o644), "permissions"),
            ("share/cito/plugins/pi/package.json", (b"{}", 0o600), "permissions"),
            ("bin/cito-mcp", (b"#!/bin/sh\n", 0o755), "relocatable cito-mcp shim"),
            ("bin/cito", ("/bin/sh", 0o755), "Unexpected Linux tarball member"),
            ("share/cito/plugins/pi/cito-bridge.ts", None, "Missing Linux tarball members"),
            ("share/cito/plugins/telegram/plugin.json", None, "Missing Linux tarball members"),
            ("share/cito/plugins/telegram/bin/cito-plugin-telegram", None, "Missing Linux tarball members"),
            ("share/cito/plugins/telegram/plugin.json", (b"{}", 0o600), "permissions"),
            ("share/cito/plugins/telegram/bin/cito-plugin-telegram", (b"", 0o644), "permissions"),
            ("share/cito/plugins/pi/README.md", (b"docs", 0o644), "Unexpected Linux tarball member"),
            ("share/cito/plugins/claude/plugin.json", (b"{}", 0o644), "Unexpected Linux tarball member"),
            ("../bin/cito", (b"ELF", 0o755), "Unexpected Linux tarball member"),
            ("bin", (b"not a directory", 0o755), "Unexpected Linux tarball member"),
        )
        for name, file, message in cases:
            with self.subTest(name=name, message=message), patch.object(release, "run") as native:
                linux_fixture(self.archive, changes={name: file})
                with self.assertRaisesRegex(release.ReleaseError, message):
                    release.verify_linux_tarball(self.archive)
                native.assert_not_called()

    def test_manifests_cli_and_sidecar_must_match(self):
        for manifest in ("plugin.json", "package.json"):
            linux_fixture(self.archive, changes={f"share/cito/plugins/pi/{manifest}": (b'{"version":"0.0.0"}', 0o644)})
            with self.subTest(manifest=manifest), patch.object(release, "run") as native:
                with self.assertRaisesRegex(release.ReleaseError, "version does not match"):
                    release.verify_linux_tarball(self.archive)
                native.assert_not_called()
        digest = linux_fixture(self.archive)
        with patch.object(release, "run", return_value=subprocess.CompletedProcess([], 0, "cito v0.0.0\n", "")):
            with self.assertRaisesRegex(release.ReleaseError, "CLI version does not match"):
                release.verify_linux_tarball(self.archive)
        self.archive.with_suffix(".gz.sha256").write_text(f"{digest}  cito-linux-aarch64.tar.gz\n")
        with patch.object(release, "run") as native, self.assertRaisesRegex(release.ReleaseError, "checksum.*filename"):
            release.verify_linux_tarball(self.archive)
        native.assert_not_called()

    def test_telegram_manifest_must_match_the_packaged_hub_channel(self):
        name = "share/cito/plugins/telegram/plugin.json"
        manifest = json.loads((release.ROOT / "plugins/telegram/plugin.json").read_bytes())
        for field, value, message in (
            ("version", "0.0.0", "version does not match"),
            ("id", "other", "does not name the packaged driver"),
            ("command", ["./bin/other"], "does not name the packaged driver"),
            ("scope", "user", "must declare Hub scope"),
        ):
            data = json.dumps({**manifest, field: value}).encode()
            linux_fixture(self.archive, changes={name: (data, 0o644)})
            with self.subTest(field=field), patch.object(release, "run") as native:
                with self.assertRaisesRegex(release.ReleaseError, f"Telegram plugin.json {message}"):
                    release.verify_linux_tarball(self.archive)
                native.assert_not_called()

    def test_extracted_shell_shim_defaults_and_preserves_endpoint_and_arguments(self):
        linux_fixture(self.archive)
        prefix = self.root / "moved prefix"
        with patch.object(release, "run", return_value=subprocess.CompletedProcess([], 0, f"cito v{release.version()}", "")):
            release.verify_linux_tarball(self.archive, prefix=prefix)
        (prefix / "bin/cito").write_text('#!/bin/sh\nprintf "%s\\n" "$CITO_ENDPOINT_PID" "$@"\n')
        launcher = prefix / "bin/cito-mcp"
        for endpoint, args, expected in ((None, [], [str(os.getpid()), "mcp-stdio"]),
                                         ("", [], [str(os.getpid()), "mcp-stdio"]),
                                         ("1234", ["find", "two words"], ["1234", "find", "two words"])):
            with self.subTest(endpoint=endpoint, args=args):
                env = {"PATH": "/usr/bin:/bin"}
                if endpoint is not None:
                    env["CITO_ENDPOINT_PID"] = endpoint
                actual = subprocess.check_output([launcher, *args], env=env, text=True, timeout=5)
                self.assertEqual(actual.splitlines(), expected)


@unittest.skipUnless(sys.platform == "linux" and os.environ.get("CITO_LINUX_TEST_PREFIX"),
                     "Requires an extracted Linux artifact and the real Pi CLI")
class LinuxInstalledTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="cito-linux-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.home = self.root / "home"
        self.pi_home = self.home / ".pi/agent"
        self.pi_home.mkdir(parents=True)
        self.state = self.home / "test-profile"
        self.prefix = Path(os.environ["CITO_LINUX_TEST_PREFIX"])
        self.cito = self.prefix / "bin/cito"
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            self.port = listener.getsockname()[1]
        self.env = {**release.isolated_env(self.home), "CITO_STATE_DIR": str(self.state),
                    "CITO_CONFIG_PATH": str(self.state / "config.json"), "CITO_DAEMON_PORT": str(self.port),
                    "XDG_CONFIG_HOME": str(self.home / ".config"), "TERM": "xterm-256color", "PI_OFFLINE": "1"}

    def command(self, *argv, stdin=None):
        result = subprocess.run(argv, env=self.env, cwd=self.root, text=True, input=stdin,
                                capture_output=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result.stdout

    def health(self):
        try:
            with contextlib.closing(http.client.HTTPConnection("127.0.0.1", self.port, timeout=0.5)) as conn:
                conn.request("GET", "/health")
                return json.load(conn.getresponse())
        except (OSError, http.client.HTTPException):
            return {}

    def ready(self, pid):
        health = self.health()
        return (health.get("ok") is True and health.get("stateDir") == str(self.state)
                and health.get("version") == release.version() and health.get("pid") == pid)

    @contextlib.contextmanager
    def daemon(self):
        with (self.root / "daemon.log").open("w+") as log:
            child = subprocess.Popen([self.cito, "daemon"], cwd=self.root, env=self.env,
                                     stdout=log, stderr=log, stdin=subprocess.DEVNULL)
            try:
                yield child
            except Exception:
                log.seek(0)
                print(log.read(), file=sys.stderr)
                raise
            finally:
                self.stop(child)

    @staticmethod
    def stop(child):
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=5)

    def test_real_pi_wakes_twice_with_daemon_restart(self):
        output = json.loads(self.command(self.cito, "setup", "--enable", "pi", "--json"))
        self.assertTrue(output["ok"], output)
        staged = self.state / "runtime/plugins/pi"
        self.assertIn(str(staged), json.loads((self.pi_home / "settings.json").read_text())["packages"])
        self.assertEqual((staged / "cito-bridge.ts").read_bytes(),
                         (self.prefix / "share/cito/plugins/pi/cito-bridge.ts").read_bytes())

        model_requests = []

        class Model(BaseHTTPRequestHandler):
            # Only inference is replaced. Pi, its extension API, and both Cito processes are real.
            def do_POST(self):
                if self.path != "/v1/chat/completions":
                    self.send_error(404)
                    return
                model_requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                chunk = {"id": "fixture", "object": "chat.completion.chunk", "created": 1, "model": "smoke",
                         "choices": [{"index": 0, "finish_reason": "stop",
                                      "delta": {"role": "assistant", "content": "Smoke response"}}]}
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())

            def log_message(self, *_args):
                pass

        class Server(socketserver.ThreadingTCPServer):
            allow_reuse_address = True
            daemon_threads = True

        server = Server(("127.0.0.1", 0), Model)
        self.addCleanup(server.server_close)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(lambda: (server.shutdown(), thread.join(timeout=5)))
        (self.pi_home / "models.json").write_text(json.dumps({"providers": {"fixture": {
            "baseUrl": f"http://127.0.0.1:{server.server_address[1]}/v1", "api": "openai-completions",
            "apiKey": "fixture", "models": [{"id": "smoke"}],
        }}}))
        sessions = self.root / "sessions"
        sessions.mkdir()
        transcript = bytearray()
        pi = None

        def wait_for(description, predicate):
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                if pi is not None:
                    if select.select([master], [], [], 0.05)[0]:
                        try:
                            transcript.extend(os.read(master, 65536))
                        except OSError:
                            if pi.poll() is None:
                                raise
                    self.assertIsNone(pi.poll(), transcript[-3000:].decode(errors="replace"))
                else:
                    time.sleep(0.05)
                if value := predicate():
                    return value
            self.fail(f"Timed out waiting for {description}. Pi output:\n{transcript[-5000:].decode(errors='replace')}")

        def session_rows():
            return [json.loads(line) for path in sessions.glob("*.jsonl")
                    for line in path.read_bytes().splitlines(keepends=True) if line.endswith(b"\n")]

        def online_pi_address():
            found = json.loads(self.command(self.cito, "find", "--harness", "pi", "--json"))
            if found["online_count"] == 1:
                target, = found["listeners"]
                return target["display_address"]
            return None

        def wait_for_wake(address, message):
            # This process is not an agent session. Publish as the local Human
            # through the authenticated daemon, not as the receiving Pi process.
            with contextlib.closing(http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)) as conn:
                conn.request("POST", "/control", json.dumps({"op": "send_signal", "to": address, "message": message}),
                             {"Content-Type": "application/json",
                              "x-cito-daemon-secret": (self.state / "daemon.secret").read_text().strip()})
                response = conn.getresponse()
                sent = json.load(response)
                self.assertEqual(response.status, 200, sent)
            self.assertTrue(sent.get("signal_id"), sent)
            rows = wait_for(f"persisted notification: {message}", lambda: [row for row in session_rows()
                if row.get("type") == "custom_message" and row.get("customType") == "cito-notification"
                and message in str(row.get("content"))])
            self.assertEqual(len(rows), 1)
            batch_id = rows[0]["details"]["citoBatchId"]
            self.assertTrue(batch_id)
            wait_for(f"Pi wake turn: {message}", lambda: message in json.dumps(model_requests))
            return batch_id

        with self.daemon() as daemon:
            wait_for("initial daemon health", lambda: self.ready(daemon.pid))
            first_pid = daemon.pid
            init = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "fixture", "version": "1"},
            }}
            mcp = self.command(self.prefix / "bin/cito-mcp", stdin=json.dumps(init) + "\n")
            self.assertEqual(json.loads(mcp)["result"]["serverInfo"]["version"], release.version())
            master, slave = pty.openpty()
            self.addCleanup(os.close, master)
            try:
                termios.tcsetwinsize(slave, (40, 120))
                pi = subprocess.Popen(["pi", "--model", "fixture/smoke", "--session-dir", sessions, "Initialize smoke session"],
                                      cwd=self.root, env=self.env, stdin=slave, stdout=slave, stderr=slave,
                                      start_new_session=True)
            finally:
                os.close(slave)
            self.addCleanup(self.stop, pi)
            wait_for("staged Pi bridge and initial turn", lambda: (
                (self.state / "sockets" / f"pi-pid-{pi.pid}.sock").is_socket()
                and any(row.get("message", {}).get("role") == "assistant"
                        and "Smoke response" in str(row["message"].get("content")) for row in session_rows())))
            os.write(master, b"/cito on Release smoke\r")
            wait_for("/cito on notification", lambda: b"Cito listening as " in transcript or b"Error:" in transcript)
            self.assertNotIn(b"HTTP 401", transcript)
            self.assertTrue(b"Cito listening as " in transcript, transcript[-3000:].decode(errors="replace"))
            address = wait_for("online Pi route", online_pi_address)
            first = wait_for_wake(address, "Inbound smoke signal one")

        with self.daemon() as restarted:
            self.assertNotEqual(restarted.pid, first_pid)
            wait_for("restarted daemon health", lambda: self.ready(restarted.pid))
            self.assertEqual(wait_for("restored online Pi route", online_pi_address), address)
            second = wait_for_wake(address, "Inbound smoke signal two")
            self.assertNotEqual(first, second)
            self.assertEqual([row["details"]["citoBatchId"] for row in session_rows()
                              if row.get("customType") == "cito-notification"], [first, second])

    def test_login_unit_starts_the_installed_daemon_when_user_bus_exists(self):
        def systemctl(*args, check=True):
            return subprocess.run(["systemctl", "--user", "--no-ask-password", *args], check=check,
                                  text=True, capture_output=True, timeout=15)

        if not shutil.which("systemctl") or systemctl("show-environment", check=False).returncode:
            self.skipTest("systemd user manager is not reachable")
        for name in ("XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"):
            if name in os.environ:
                self.env[name] = os.environ[name]
        setup = json.loads(self.command(self.cito, "setup", "--login-item", "--json"))
        self.assertTrue(setup["ok"], setup)
        unit, = (self.home / ".config/systemd/user").glob("cito-daemon-*.service")
        link = unit.parent / "default.target.wants" / unit.name
        self.assertEqual(link.resolve(), unit)
        self.assertNotEqual(systemctl("cat", unit.name, check=False).returncode, 0)
        try:
            systemctl("link", "--runtime", unit)
            systemctl("start", unit.name)
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                pid = int(systemctl("show", "--property=MainPID", "--value", unit.name).stdout)
                if pid and self.ready(pid):
                    break
                time.sleep(0.1)
            else:
                self.fail(f"systemd unit did not start the isolated CLI daemon: {self.health()}")
        finally:
            release.cleanup_steps(lambda: systemctl("stop", unit.name),
                                  lambda: systemctl("disable", "--runtime", unit.name),
                                  lambda: self.command(self.cito, "setup", "--no-login-item", "--json"))
        self.assertFalse(link.is_symlink())
        self.assertFalse(unit.exists())
        self.assertFalse(self.health())


class ReleaseAssetTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.local = self.root / "local"
        self.local.mkdir()
        self.tag = f"v{release.version()}"
        self.archive = self.local / release.ARCHIVE
        self.app = self.root / "Cito.app"
        bundle_fixture(self.app, release.version(), [path.parent.name for path in (release.ROOT / "plugins").glob("*/plugin.json")])
        self.archive.write_bytes(b"opaque DMG fixture")
        release.write_checksum(self.archive)
        for name, machine in (("cito-linux-x86_64.tar.gz", 62), ("cito-linux-aarch64.tar.gz", 183)):
            linux_fixture(self.local / name, machine=machine)
        self.remote = {
            path.name: path.read_bytes() for path in self.local.iterdir()
        }
        self.output = self.root / "outputs"
        self.output.write_text("sentinel=yes\n")
        self.infos = []
        self.commands = []
        self.reject_staple = False
        self.applications_target = "/Applications"
        self.reject_detach = False
        self.team_details = "TeamIdentifier=A1B2C3D4E5\n"
        for patcher in (
            patch.dict(os.environ, {"GITHUB_OUTPUT": str(self.output), "GITHUB_REPOSITORY": "acme/service",
                                    "APPLE_TEAM_ID": "A1B2C3D4E5"}),
            patch.object(release, "run", side_effect=self.command),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def info(self, draft=False, names=None):
        if names is None:
            names = self.remote.keys()
        return {"tagName": self.tag, "isDraft": draft, "assets": [{"name": name} for name in names]}

    def command(self, argv, **kwargs):
        self.commands.append(argv)
        stdout = ""
        if argv[:3] == ["gh", "release", "view"]:
            self.assertTrue(self.infos, "Unexpected release query")
            info = self.infos.pop(0)
            if info is None:
                return subprocess.CompletedProcess(argv, 1, "", "release not found")
            stdout = json.dumps(info)
        elif argv[:3] == ["gh", "release", "download"]:
            name = argv[argv.index("--pattern") + 1]
            if name not in self.remote:
                raise release.ReleaseError("Remote asset download failed.")
            (Path(argv[argv.index("--dir") + 1]) / name).write_bytes(self.remote[name])
        elif argv[:2] == ["gh", "api"]:
            stdout = "[[]]"
        elif argv[:3] == ["gh", "release", "edit"]:
            # The next view response models the external publish result.
            return subprocess.CompletedProcess(argv, 0, "", "")
        elif argv[:3] in (["gh", "release", "create"], ["gh", "release", "upload"]):
            if argv[2] == "create":
                self.assertEqual(argv[4], "--repo")
                self.assertIn("--draft", argv)
                self.assertIn("--verify-tag", argv)
            for asset in argv[4:5] if argv[2] == "upload" else ():
                self.assertNotIn(asset.name, self.remote)
                self.remote[asset.name] = asset.read_bytes()
        elif argv[:2] == ["/usr/bin/hdiutil", "attach"]:
            self.assertIn("-readonly", argv)
            self.assertIn("-nobrowse", argv)
            mountpoint = argv[argv.index("-mountpoint") + 1]
            self.assertEqual(list(mountpoint.iterdir()), [])
            shutil.copytree(self.app, mountpoint / "Cito.app", symlinks=True)
            if self.applications_target is not None:
                (mountpoint / "Applications").symlink_to(self.applications_target)
        elif argv[:2] == ["/usr/bin/hdiutil", "detach"]:
            mountpoint, = argv[2:]  # Non-forced and only on the owned mountpoint.
            shutil.rmtree(mountpoint / "Cito.app")
            (mountpoint / "Applications").unlink(missing_ok=True)
            if self.reject_detach:
                raise release.ReleaseError("Native detach failed.")
        elif argv[:2] == ["/usr/bin/codesign", "--verify"]:
            return subprocess.CompletedProcess(argv, 0, "", "")
        elif argv[:2] == ["/usr/bin/codesign", "--display"]:
            return subprocess.CompletedProcess(argv, 0, "", self.team_details)
        elif argv[:3] == ["/usr/bin/xcrun", "stapler", "validate"]:
            if self.reject_staple:
                raise release.ReleaseError("Native staple verification failed.")
        elif argv[:2] == ["/usr/bin/lipo", "-archs"]:
            stdout = "arm64"
        elif argv[-1] == "--version":
            stdout = f"cito v{release.version()}"
        else:
            self.fail(f"Unexpected external command: {argv}")
        return subprocess.CompletedProcess(argv, 0, stdout, "")

    def test_create_and_verify_dmg_share_the_inclusive_download_limit(self):
        limit = 64 * 1024 * 1024
        for size in (limit, limit + 1):
            def create(argv, **kwargs):
                if argv[:2] == ["/usr/bin/hdiutil", "create"]:
                    with argv[-1].open("wb") as output:
                        output.truncate(size)

            with self.subTest(size=size), patch.object(release, "run", side_effect=create):
                if size == limit:
                    release.create_dmg(self.app, self.archive)
                else:
                    with self.assertRaisesRegex(release.ReleaseError, "64 MiB"):
                        release.create_dmg(self.app, self.archive)

            self.commands.clear()
            if size == limit:
                digest = release.write_checksum(self.archive)
                self.assertEqual(release.verify_archive(self.archive), digest)
            else:
                with self.assertRaisesRegex(release.ReleaseError, "64 MiB"):
                    release.verify_archive(self.archive)
                self.assertFalse(self.commands)

    def test_sign_submits_only_the_signed_dmg_and_checksums_after_stapling(self):
        archive = self.root / "signing" / release.ARCHIVE
        sidecar = archive.with_suffix(".dmg.sha256")
        identity = "fixture-identity"
        keychain = self.root / "fixture-keychain"
        submission_id = "f01a2fac-10c0-422d-bf0b-cdcb99e356cf"
        stages = []

        def sign_command(argv, **kwargs):
            if argv[:2] == ["/usr/bin/codesign", "--force"]:
                if argv[-1] == archive:
                    self.assertEqual(argv[2:-1], ["--sign", identity, "--keychain", keychain, "--timestamp"])
                    stages.append("sign DMG")
                else:
                    self.assertIn("runtime", argv)
                    self.assertIn("--timestamp", argv)
                    stages.append(f"sign {argv[-1].relative_to(self.app.parent)}")
            elif argv[0] == "/usr/bin/ditto":
                shutil.copytree(argv[1], argv[2], symlinks=True)
            elif argv[:2] == ["/usr/bin/hdiutil", "create"]:
                staging = argv[argv.index("-srcfolder") + 1]
                self.assertEqual({path.name for path in staging.iterdir()}, {"Cito.app", "Applications"})
                self.assertEqual(os.readlink(staging / "Applications"), "/Applications")
                self.assertEqual(argv[argv.index("-format") + 1], "UDZO")
                self.assertEqual(argv[argv.index("-volname") + 1], "Cito")
                self.assertEqual(argv[-1], archive)
                archive.write_bytes(b"signed fixture")
                stages.append("create DMG")
            elif argv[:3] == ["/usr/bin/xcrun", "notarytool", "submit"]:
                self.assertEqual(argv[3], archive)
                self.assertIn("--wait", argv)
                self.assertEqual(argv[argv.index("--timeout") + 1], "20m")
                self.assertEqual(kwargs, {"check": False, "timeout": 1260})
                stages.append("submit DMG")
                return subprocess.CompletedProcess(argv, 0, json.dumps({"id": submission_id, "status": "Accepted"}), "")
            elif argv[:3] == ["/usr/bin/xcrun", "stapler", "staple"]:
                self.assertEqual(argv[3], archive)
                self.assertFalse(sidecar.exists())
                archive.write_bytes(b"stapled fixture")
                stages.append("staple DMG")
            else:
                if argv[:3] == ["/usr/bin/xcrun", "stapler", "validate"] and argv[3] == archive:
                    self.assertFalse(sidecar.exists())
                    stages.append("validate staple")
                if argv[-1] == "--version":
                    self.assertEqual(sidecar.read_text(), f"{release.archive_digest(archive)}  {archive.name}\n")
                    stages.append("verify final pair")
                return self.command(argv, **kwargs)
            return subprocess.CompletedProcess(argv, 0, "", "")

        with patch.object(release, "signing_credentials", return_value=contextlib.nullcontext((keychain, identity))), \
                patch.object(release, "run", side_effect=sign_command), contextlib.redirect_stdout(io.StringIO()) as stdout:
            with self.assertRaisesRegex(release.ReleaseError, "must be named"):
                release.notarize(self.app, archive.with_name("other.dmg"))
            release.notarize(self.app, archive)
            with self.assertRaisesRegex(release.ReleaseError, "Refusing to overwrite"):
                release.notarize(self.app, archive)
        self.assertEqual(stages, ["sign Cito.app/Contents/Helpers/Cito.app", "sign Cito.app", "create DMG",
                                  "sign DMG", "submit DMG", "staple DMG", "validate staple", "verify final pair"])
        self.assertIn(f"Apple notarization submission ID: {submission_id}", stdout.getvalue())

    def test_assets_cli_reports_reuse_only_for_verified_assets(self):
        for info, reused in ((None, False), (self.info(True, []), False), (self.info(), True),
                             (self.info(True, [release.ARCHIVE]), True)):
            with self.subTest(info=info):
                self.output.write_text("sentinel=yes\n")
                self.infos = [info]
                self.commands.clear()
                destination = self.root / "lookup"
                argv = ["release.py", "assets", self.tag, str(destination), "--archive", release.ARCHIVE]
                with patch.object(sys, "argv", argv), contextlib.redirect_stdout(io.StringIO()) as stdout:
                    previous = os.umask(0o077)
                    try:
                        self.assertEqual(release.main(), 0)
                    finally:
                        os.umask(previous)
                line = f"reused={str(reused).lower()}\n"
                self.assertEqual(stdout.getvalue(), line)
                self.assertEqual(self.output.read_text(), "sentinel=yes\n" + line)
                if reused:
                    self.assertEqual((destination / (release.ARCHIVE + ".sha256")).read_bytes(),
                                     self.remote[release.ARCHIVE + ".sha256"])
                    cli, = (index for index, argv in enumerate(self.commands) if argv[-1] == "--version")
                    attach, = (index for index, argv in enumerate(self.commands)
                               if argv[:2] == ["/usr/bin/hdiutil", "attach"])
                    for gate in (["/usr/bin/codesign", "--verify"], ["/usr/bin/codesign", "--display"]):
                        outer, bundle = (index for index, argv in enumerate(self.commands) if argv[:len(gate)] == gate)
                        self.assertLess(outer, attach)
                        self.assertLess(attach, bundle)
                        self.assertLess(bundle, cli)
                    staple, = (index for index, argv in enumerate(self.commands)
                               if argv[:3] == ["/usr/bin/xcrun", "stapler", "validate"])
                    self.assertLess(staple, attach)

    def test_publish_retry_reuses_assets_without_emitting_workflow_outputs(self):
        partial = [name for name in self.remote if name not in (release.ARCHIVE + ".sha256", "cito-linux-aarch64.tar.gz", "cito-linux-aarch64.tar.gz.sha256")]
        for draft, names in ((False, None), (True, None), (True, partial)):
            with self.subTest(draft=draft, names=names):
                self.commands.clear()
                info = self.info(draft, names)
                final = self.info()
                self.infos = [info, final]
                if names is not None:
                    self.remote = {name: payload for name, payload in self.remote.items() if name in names}
                with contextlib.redirect_stdout(io.StringIO()) as stdout:
                    release.publish(self.tag, self.local)
                self.assertIn("is published", stdout.getvalue())
                self.assertNotIn("reused=", stdout.getvalue())
                self.assertEqual(self.output.read_text(), "sentinel=yes\n")
                mutations = [argv[2] for argv in self.commands
                             if argv[:2] == ["gh", "release"] and argv[2] in ("create", "upload", "edit")]
                expected = ["edit"] if draft else []
                if names is not None:
                    expected[:0] = ["upload"] * 3
                self.assertEqual(mutations, expected)
                self.assertEqual(self.infos, [])

    def test_publish_rejects_disappeared_draft_assets(self):
        self.infos = [self.info(True)]
        self.remote.clear()
        with self.assertRaisesRegex(release.ReleaseError, "download failed"):
            release.publish(self.tag, self.local)
        self.assert_no_mutations()

    def assert_no_mutations(self):
        self.assertFalse([argv for argv in self.commands if argv[:2] == ["gh", "release"]
                          and argv[2] in ("create", "upload", "edit")])

    def test_incomplete_and_unverified_assets_are_rejected_by_lookup_and_publish(self):
        checksum = release.ARCHIVE + ".sha256"
        cases = [
            (False, [], False, "incomplete"),
            (True, [checksum], False, "incomplete"),
            (False, [checksum], False, "incomplete"),
            (False, [release.ARCHIVE], False, "missing its checksum"),
            (False, None, True, "checksum"),
            (True, None, True, "checksum"),
        ]
        original = self.remote[checksum]
        for draft, names, corrupt, message in cases:
            for publishing in (False, True):
                with self.subTest(draft=draft, names=names, corrupt=corrupt, publishing=publishing):
                    self.commands.clear()
                    self.remote[checksum] = b"invalid checksum\n" if corrupt else original
                    info = self.info(draft, names)
                    self.infos = [info]
                    with self.assertRaisesRegex(release.ReleaseError, message):
                        if publishing:
                            release.publish(self.tag, self.local)
                        else:
                            release.existing_assets(self.tag, self.root / "rejected", (release.ARCHIVE,))
                    self.assert_no_mutations()
                    self.assertEqual(self.output.read_text(), "sentinel=yes\n")
                    self.assertEqual(self.infos, [])

    def test_staple_verification_failure_prevents_mount_and_publish_mutations(self):
        self.reject_staple = True
        for draft in (False, True):
            with self.subTest(draft=draft):
                self.commands.clear()
                self.infos = [self.info(draft)]
                with self.assertRaisesRegex(release.ReleaseError, "staple verification"):
                    release.existing_assets(self.tag, self.root / "invalid-staple")
                self.assert_no_mutations()
                self.assertFalse(any(argv[-1] == "--version" for argv in self.commands))
                self.assertEqual(self.infos, [])
                self.assertEqual(self.output.read_text(), "sentinel=yes\n")

                self.commands.clear()
                with self.assertRaisesRegex(release.ReleaseError, "staple verification"):
                    release.publish(self.tag, self.local)
                self.assert_no_mutations()
                self.assertFalse(any(argv[0] == "/usr/bin/hdiutil" for argv in self.commands))
                self.assertEqual(self.output.read_text(), "sentinel=yes\n")

    def test_asset_lookup_recovers_a_partial_draft_without_rebuilding_existing_pairs(self):
        missing = "cito-linux-aarch64.tar.gz"
        for name in (missing, missing + ".sha256", "cito-linux-x86_64.tar.gz.sha256"):
            del self.remote[name]
        self.infos = [self.info(True)]
        destination = self.root / "partial"
        self.assertFalse(release.existing_assets(self.tag, destination))
        for name in release.asset_names(release.RELEASE_ARCHIVES):
            recovered = destination / name
            if name.startswith(missing):
                self.assertFalse(recovered.exists())
            else:
                self.assertEqual(recovered.read_bytes(), (self.local / name).read_bytes())
        self.assert_no_mutations()

    def test_draft_creation_uploads_and_reads_back_all_six_assets_before_promotion(self):
        expected = release.asset_names(release.RELEASE_ARCHIVES)
        complete = self.info()
        self.infos = [None, self.info(True, []), complete]
        self.remote.clear()
        with contextlib.redirect_stdout(io.StringIO()):
            release.publish(self.tag, self.local)
        commands = [argv for argv in self.commands if argv[:2] == ["gh", "release"]]
        self.assertEqual([argv[2] for argv in commands],
                         ["view", "create", "view", *["upload"] * 6, *["download"] * 6, "edit", "view"])
        self.assertEqual([argv[4].name for argv in commands if argv[2] == "upload"], list(expected))
        self.assertEqual([argv[argv.index("--pattern") + 1] for argv in commands if argv[2] == "download"], list(expected))

    def test_draft_promotion_requires_every_remote_archive_and_sidecar_to_match(self):
        for name in (*release.RELEASE_ARCHIVES, "cito-linux-aarch64.tar.gz.sha256"):
            for partial in (False, True):
                with self.subTest(name=name, partial=partial):
                    self.commands.clear()
                    with patch.dict(self.remote, {name: b"different remote bytes"}):
                        if partial:
                            sibling = "x86_64" if "aarch64" in name else "aarch64"
                            del self.remote[f"cito-linux-{sibling}.tar.gz.sha256"]
                        self.infos = [self.info(True)]
                        with self.assertRaisesRegex(release.ReleaseError, "checksum"):
                            release.publish(self.tag, self.local)
                    self.assert_no_mutations()

    def test_draft_promotion_requires_remote_dmg_bytes_and_matching_sidecar(self):
        checksum = release.ARCHIVE + ".sha256"
        local_sidecar = self.remote[checksum]
        self.remote[release.ARCHIVE] = payload = b"different DMG fixture"
        remote_digest = hashlib.sha256(payload).hexdigest()
        for sidecar, message in ((local_sidecar, "checksum"),
                                 (f"{remote_digest}  {release.ARCHIVE}\n".encode(), "payload differs"),
                                 (None, "payload differs")):
            with self.subTest(sidecar=sidecar):
                if sidecar is None:
                    del self.remote[checksum]
                else:
                    self.remote[checksum] = sidecar
                self.infos = [self.info(True)]
                self.commands.clear()
                with self.assertRaisesRegex(release.ReleaseError, message):
                    release.publish(self.tag, self.local)
                self.assert_no_mutations()

    def test_flat_dmg_is_rejected_before_cli_and_detached(self):
        helpers = self.app / "Contents/Helpers"
        ui = helpers / "cito-ui"
        executable = ui.resolve(strict=True)
        ui.unlink()
        executable.rename(ui)
        shutil.rmtree(helpers / "Cito.app")
        with self.assertRaisesRegex(release.ReleaseError, "requires the nested"):
            release.verify_archive(self.archive)
        self.assertFalse(any(argv[-1] == "--version" for argv in self.commands))
        self.assertEqual(self.commands[-1][:2], ["/usr/bin/hdiutil", "detach"])

    def test_invalid_applications_symlink_is_rejected_before_cli_and_detached(self):
        for target in (None, "/Applications/", "/tmp"):
            with self.subTest(target=target):
                self.applications_target = target
                self.commands.clear()
                with self.assertRaisesRegex(release.ReleaseError, "Applications symlink"):
                    release.verify_archive(self.archive)
                self.assertFalse(any(argv[-1] == "--version" for argv in self.commands))
                self.assertEqual(self.commands[-1][:2], ["/usr/bin/hdiutil", "detach"])

    def test_detach_failure_fails_closed_and_preserves_a_primary_validation_error(self):
        self.reject_detach = True
        for target, error in (("/Applications", "Release cleanup failed"), (None, "Applications symlink")):
            with self.subTest(target=target), contextlib.redirect_stderr(io.StringIO()) as stderr:
                self.applications_target = target
                with self.assertRaisesRegex(release.ReleaseError, error):
                    release.verify_archive(self.archive)
                self.assertIn("WARNING: Release cleanup failed", stderr.getvalue())
                self.assertEqual(self.commands[-1][:2], ["/usr/bin/hdiutil", "detach"])

    def test_downloaded_archive_requires_expected_team_before_running_cli(self):
        for details, expected, message in (
            ("TeamIdentifier=X1Y2Z3W4V5\n", "A1B2C3D4E5", "does not match"),
            ("TeamIdentifier=not set\n", "A1B2C3D4E5", "does not match"),
            ("TeamIdentifier=not set\n", "not set", "must be a 10-character Apple Team ID"),
            ("", "A1B2C3D4E5", "does not match"),
            ("TeamIdentifier=A1B2C3D4E5\n", "", "Required setting is missing"),
        ):
            with self.subTest(details=details, configured=bool(expected)), patch.dict(os.environ, {"APPLE_TEAM_ID": expected}):
                self.team_details = details
                self.infos = [self.info()]
                self.commands.clear()
                with self.assertRaisesRegex(release.ReleaseError, message):
                    release.existing_assets(self.tag, self.root / "wrong-team")
                self.assertFalse(any(argv[-1] == "--version" for argv in self.commands))
                self.assert_no_mutations()


class HubImageTests(unittest.TestCase):
    sha = "a" * 40
    digest = "sha256:" + "1" * 64
    children = {"amd64": "sha256:" + "2" * 64, "arm64": "sha256:" + "3" * 64}

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.version = release.version()
        self.tag = f"v{self.version}"
        self.minor = ".".join(self.version.split(".")[:2])
        self.labels = {"org.opencontainers.image.source": release.HUB_SOURCE,
                       "org.opencontainers.image.version": self.version, "org.opencontainers.image.revision": self.sha}
        self.annotations = dict(self.labels)
        for arch, machine in (("amd64", 62), ("arm64", 183)):
            self.annotations[f"io.cito.archive.{arch}.sha256"] = linux_fixture(
                self.root / release.HUB_PLATFORMS[arch], machine=machine)
        self.indexes = {self.digest: {
            "schemaVersion": 2, "mediaType": release.OCI_INDEX, "annotations": self.annotations,
            "manifests": [{"mediaType": release.OCI_MANIFEST, "digest": child,
                           "platform": {"os": "linux", "architecture": arch}}
                          for arch, child in self.children.items()],
        }}
        self.tags = {self.tag: self.digest}
        self.published = [{"tag_name": self.tag, "draft": False, "prerelease": False}]
        self.mutations = []
        self.pulls = []
        self.containers = {}
        self.corrupt = None
        self.deny_tag = None
        self.deny_pull = None
        for patcher in (
            patch.dict(os.environ, {"GITHUB_REPOSITORY": release.HUB_SOURCE.removeprefix("https://github.com/")}),
            patch.object(release, "run", side_effect=self.command),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            self.enterContext(patcher)

    def command(self, argv, **kwargs):
        def ok(stdout=""):
            return subprocess.CompletedProcess(argv, 0, stdout, "")

        if argv == ["git", "rev-parse", "HEAD"]:
            return ok(self.sha)
        if argv[:4] == ["gh", "api", "--paginate", "--slurp"]:
            self.assertTrue(argv[-1].endswith("/releases?per_page=100"))
            return ok(json.dumps([self.published[:1], self.published[1:]]))
        self.assertEqual(argv[0], "docker")
        anonymous = argv[1] == "--config"
        args = argv[3:] if anonymous else argv[1:]
        if anonymous:
            config = json.loads((argv[2] / "config.json").read_text())
            self.assertEqual(config["auths"], {"ghcr.io": {}})
            self.assertNotIn("credsStore", config)
        if args[:3] == ["buildx", "imagetools", "inspect"]:
            if args[3] == "--raw":
                ref = args[4]
                self.assertEqual(ref, f"{release.HUB_IMAGE}@{ref.split('@')[-1]}")
                return ok(json.dumps(self.indexes[ref.split("@")[-1]]))
            self.assertEqual(args[3:5], ["--format", "{{.Manifest.Digest}}"])
            ref = args[5]
            image, tag = ref.rsplit(":", 1)
            self.assertEqual(image, release.HUB_IMAGE)
            if tag == self.deny_tag:
                return subprocess.CompletedProcess(argv, 1, "", "ERROR: registry access denied")
            if tag not in self.tags:
                return subprocess.CompletedProcess(argv, 1, "", f"ERROR: {ref}: not found\n")
            return ok(self.tags[tag])
        if args[:2] == ["buildx", "build"]:
            self.assertFalse(anonymous)
            self.assertEqual(args[args.index("--platform") + 1], "linux/amd64,linux/arm64")
            self.assertIn("push-by-digest=true", args[args.index("--output") + 1])
            self.assertNotIn("--tag", args)
            self.assertEqual(args[-1], self.root)
            expected = [f"index:{k}={v}" for k, v in self.annotations.items()]
            self.assertEqual([args[i + 1] for i, arg in enumerate(args) if arg == "--annotation"], expected)
            args[args.index("--metadata-file") + 1].write_text(json.dumps({"containerimage.digest": self.digest}))
            self.mutations.append(("build", self.digest))
        elif args[:3] == ["buildx", "imagetools", "create"]:
            self.assertFalse(anonymous)
            _, tag = args[4].rsplit(":", 1)
            self.assertEqual(args[5], f"{release.HUB_IMAGE}@{self.digest}")
            self.assertFalse(tag == self.tag and tag in self.tags, "Immutable tag must never be written twice")
            self.mutations.append(("tag", tag))
            self.tags[tag] = self.digest
        elif args[0] in ("pull", "create"):
            self.assertTrue(anonymous)
            platform, ref = args[2:]
            arch = platform.split("/")[1]
            self.assertEqual(ref, f"{release.HUB_IMAGE}@{self.children[arch]}")
            if args[0] == "pull":
                if arch == self.deny_pull:
                    raise release.ReleaseError("Anonymous pull denied.")
                self.pulls.append(arch)
            else:
                self.assertIn(arch, self.pulls)
                container = f"container-{arch}"
                self.containers[container] = arch
                return ok(container + "\n")
        elif args[:2] == ["image", "inspect"]:
            self.assertTrue(anonymous)
            arch, = (arch for arch, digest in self.children.items() if args[2] == f"{release.HUB_IMAGE}@{digest}")
            return ok(json.dumps([{"Os": "linux", "Architecture": arch, "Config": {"Labels": self.labels}}]))
        elif args[0] == "cp":
            self.assertTrue(anonymous)
            container, remote = args[1].split(":", 1)
            arch = self.containers[container]
            name = remote.removeprefix("/usr/local/")
            with tarfile.open(self.root / release.HUB_PLATFORMS[arch], "r:gz") as archive:
                with archive.extractfile(name) as stream:
                    args[2].write_bytes(b"different bytes" if (arch, name) == self.corrupt else stream.read())
                args[2].chmod(archive.getmember(name).mode)
        elif args[:2] == ["rm", "-v"]:
            self.assertTrue(anonymous)
            del self.containers[args[2]]
        else:
            self.fail(f"Unexpected Docker command: {argv}")
        return ok()

    def publish(self):
        release.publish_hub_image(self.tag, self.sha, self.root)
        self.assertFalse(self.containers)

    def add_release(self, version, **fields):
        self.published.append({"tag_name": f"v{version}", "draft": False, "prerelease": False, **fields})

    def test_immutable_matching_image_is_reused_and_first_publish_tags_by_digest(self):
        self.publish()
        self.assertEqual(self.mutations, [("tag", self.minor), ("tag", "latest")])
        self.assertCountEqual(self.pulls, self.children)
        self.mutations.clear()
        self.pulls.clear()
        self.publish()
        self.assertEqual(self.mutations, [])
        self.assertCountEqual(self.pulls, self.children)
        self.mutations.clear()
        self.tags.clear()
        self.publish()
        self.assertEqual(self.mutations, [("build", self.digest), ("tag", self.tag),
                                          ("tag", self.minor), ("tag", "latest")])

    def test_immutable_mismatch_or_denied_pull_prevents_version_and_alias_writes(self):
        index = self.indexes[self.digest]
        for annotations, manifests, error in (
            ({**self.annotations, "org.opencontainers.image.revision": "b" * 40}, index["manifests"], "provenance"),
            ({**self.annotations, "io.cito.archive.arm64.sha256": "b" * 64}, index["manifests"], "provenance"),
            (self.annotations, index["manifests"][:1], "amd64 and arm64"),
            (self.annotations, index["manifests"] * 2, "amd64 and arm64"),
            (self.annotations, [{**entry, "digest": self.children["amd64"]} for entry in index["manifests"]], "distinct"),
        ):
            with self.subTest(error=error), patch.dict(index, annotations=annotations, manifests=manifests):
                with self.assertRaisesRegex(release.ReleaseError, error):
                    self.publish()
                self.assertEqual(self.pulls, [])
                self.assertEqual(self.mutations, [])
        self.corrupt = ("arm64", "bin/cito")
        with self.assertRaisesRegex(release.ReleaseError, "payload differs"):
            self.publish()
        self.assertFalse(self.containers)
        self.corrupt = None
        self.deny_pull = "arm64"
        with self.assertRaisesRegex(release.ReleaseError, "Anonymous pull denied"):
            self.publish()
        self.assertFalse(self.containers)
        self.assertEqual(self.mutations, [])

    def test_registry_errors_are_not_tag_absence_and_bad_archives_never_build(self):
        self.deny_tag = self.tag
        with self.assertRaisesRegex(release.ReleaseError, "Cannot resolve"):
            self.publish()
        self.deny_tag = None
        self.tags.clear()
        (self.root / (release.HUB_PLATFORMS["arm64"] + ".sha256")).write_text("bad checksum\n")
        with self.assertRaisesRegex(release.ReleaseError, "checksum"):
            self.publish()
        self.assertEqual(self.mutations, [])

    def test_aliases_follow_only_the_highest_published_stable_semver(self):
        major, minor, patch_version = release.version_tuple(self.version)
        self.add_release(f"{major}.{minor}.{patch_version + 10}", draft=True)
        self.add_release(f"{major}.{minor}.{patch_version + 11}", prerelease=True)
        self.add_release(f"{major}.{minor}.{patch_version + 12}-rc.1")
        self.add_release(f"{major}.{minor + 1}.0")
        self.publish()
        self.assertEqual(self.mutations, [("tag", self.minor)])
        self.mutations.clear()
        self.tags.pop(self.minor)
        self.add_release(f"{major}.{minor}.{patch_version + 2}")
        self.publish()
        self.assertEqual(self.mutations, [])
        self.published.pop(0)
        with self.assertRaisesRegex(release.ReleaseError, "published stable GitHub release"):
            self.publish()
        self.assertEqual(self.mutations, [])

    def test_existing_aliases_never_move_backward_even_if_github_release_was_removed(self):
        major, minor, patch_version = release.version_tuple(self.version)
        newer = "sha256:" + "4" * 64
        self.tags.update({self.minor: newer, "latest": newer})
        self.indexes[newer] = {**self.indexes[self.digest], "annotations": {
            **self.annotations, "org.opencontainers.image.version": f"{major}.{minor}.{patch_version + 1}",
        }}
        self.publish()
        self.assertEqual(self.mutations, [])
        self.indexes[newer]["annotations"]["org.opencontainers.image.version"] = self.version
        with self.assertRaisesRegex(release.ReleaseError, "different digest for the same version"):
            self.publish()
        self.assertEqual(self.mutations, [])


class ArtifactTests(unittest.TestCase):
    def test_renderer_binds_version_checksum_url_and_both_appdir_links(self):
        source = release.ROOT / "packaging/homebrew/cito.rb"
        template = source.read_text()
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            agents = home / "Library/LaunchAgents"
            agents.mkdir(parents=True)
            legacy = "com.tefx.cito.daemon"
            labels = [legacy, f"{legacy}.{'0' * 64}", f"{legacy}.{'a' * 64}"]
            for label in [*labels, f"{legacy}.custom", f"{legacy}.{'A' * 64}", "com.example.other"]:
                (agents / f"{label}.plist").touch()
            uninstall = cask_data(source, home=home)["uninstall"]
            self.assertEqual(set(uninstall), {"launchctl", "quit", "delete"})
            self.assertEqual(uninstall["launchctl"], labels)
            self.assertEqual(uninstall["delete"], [f"~/Library/LaunchAgents/{label}.plist" for label in labels])
            path = home / "cito.rb"
            for version, checksum in (("1.2.3", "a" * 64), ("2.0.1", "b" * 64)):
                rendered = release.render_cask(template, version, checksum)
                self.assertRegex(rendered, r'(?m)^ +quit: +\[\n(?: +"[^"\n]+",\n){2} +\],$')
                path.write_text(rendered)
                self.assertEqual(release.run(["/usr/bin/ruby", "-c", path]).stdout.strip(), "Syntax OK")
                for appdir in ("/Applications", "/tmp/custom-applications"):
                    data = cask_data(path, appdir, home=home)
                    self.assertEqual(data["version"], version)
                    self.assertEqual(data["sha256"], [checksum])
                    self.assertEqual(data["url"], [f"https://github.com/Tefx/cito/releases/download/v{version}/{release.ARCHIVE}"])
                    self.assertEqual(data["app"], ["Cito.app"])
                    self.assertEqual(data["binaries"], [
                        [f"{appdir}/Cito.app/Contents/MacOS/Cito", "cito"],
                        [f"{appdir}/Cito.app/Contents/MacOS/Cito", "cito-mcp"],
                    ])
                    self.assertEqual(data["uninstall"], uninstall)
                    self.assertEqual(data["zap"], {"trash": "~/.cito"})
                    self.assertEqual(data["depends_on"], {"arch": "arm64", "macos": "ventura"})

    def test_release_cli_preserves_caller_umask(self):
        with tempfile.TemporaryDirectory() as directory:
            for mask, mode in ((0o022, 0o644), (0o077, 0o600)):
                path = Path(directory) / f"cask-{mask}.rb"
                with self.subTest(mask=mask), patch.object(sys, "argv", ["release.py", "render-cask", "--output", str(path), "--sha256", "a" * 64]):
                    previous = os.umask(mask)
                    try:
                        self.assertEqual(release.main(), 0)
                    finally:
                        observed = os.umask(previous)
                    self.assertEqual(observed, mask)
                    self.assertEqual(path.stat().st_mode & 0o777, mode)

    def test_renderer_rejects_bad_checksum_or_ambiguous_template(self):
        template = (release.ROOT / "packaging/homebrew/cito.rb").read_text()
        for checksum in ("a" * 63, "A" * 64, 'a"; exit'):
            with self.subTest(checksum=checksum), self.assertRaises(release.ReleaseError):
                release.render_cask(template, "1.2.3", checksum)
        for broken in (template.replace("__VERSION__", "1.2.3"), template + "__SHA256__"):
            with self.assertRaises(release.ReleaseError):
                release.render_cask(broken, "1.2.3", "a" * 64)

    def test_tap_guard_prevents_downgrade_payload_replacement_and_wrong_version(self):
        def cask(version, checksum):
            return f'version "{version}"\nsha256 "{checksum}"\n'

        desired = cask("0.10.0", "a" * 64)
        self.assertTrue(release.tap_allows_update(cask("0.9.9", "b" * 64), desired, "0.10.0"))
        self.assertFalse(release.tap_allows_update(cask("0.11.0", "b" * 64), desired, "0.10.0"))
        self.assertTrue(release.tap_allows_update(desired, desired, "0.10.0"))
        with self.assertRaisesRegex(release.ReleaseError, "existing tap version"):
            release.tap_allows_update(cask("0.10.0", "b" * 64), desired, "0.10.0")
        with self.assertRaisesRegex(release.ReleaseError, "selected release version"):
            release.tap_allows_update(None, desired, "0.10.1")
        with self.assertRaises(release.ReleaseError):
            release.tap_allows_update(None, 'version "0.10.0"', "0.10.0")

    def test_archive_payload_or_sidecar_filename_change_is_rejected_before_attach(self):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / release.ARCHIVE
            archive.write_bytes(b"original")
            release.write_checksum(archive)
            with patch.object(release, "run") as native:
                archive.write_bytes(b"changed")
                with self.assertRaisesRegex(release.ReleaseError, "checksum"):
                    release.verify_archive(archive)
                sidecar = archive.with_suffix(".dmg.sha256")
                sidecar.write_text(f"{release.archive_digest(archive)}  different.dmg\n")
                with self.assertRaisesRegex(release.ReleaseError, "filename"):
                    release.verify_archive(archive)
                native.assert_not_called()

    def test_checksum_describes_final_archive_bytes_and_filename(self):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / release.ARCHIVE
            archive.write_bytes(b"final signed and stapled archive fixture")
            expected = hashlib.sha256(archive.read_bytes()).hexdigest()
            self.assertEqual(release.write_checksum(archive), expected)
            sidecar = archive.with_suffix(".dmg.sha256")
            self.assertEqual(sidecar.read_text(), f"{expected}  {release.ARCHIVE}\n")
            for separator, ending in [(" ", "\n"), ("\t", "\n"), ("  ", ""), ("  ", "\r\n"), ("  ", "\n\n")]:
                with self.subTest(separator=separator, ending=ending):
                    sidecar.write_bytes(f"{expected}{separator}{release.ARCHIVE}{ending}".encode())
                    with self.assertRaisesRegex(release.ReleaseError, "checksum"):
                        release.verify_checksum(archive, sidecar)
            sidecar.write_bytes(f"{expected.upper()}  {release.ARCHIVE}\n".encode())
            self.assertEqual(release.verify_checksum(archive, sidecar), expected)

    def test_child_failure_does_not_expose_native_diagnostics(self):
        with self.assertRaises(release.ReleaseError) as error:
            release.run([sys.executable, "-c", 'import sys; print("sensitive-fixture", file=sys.stderr); sys.exit(7)'])
        self.assertIn("7", str(error.exception))
        self.assertNotIn("sensitive-fixture", str(error.exception))

    def test_brew_style_failure_reports_bounded_safe_diagnostics_and_restores_tap(self):
        secret = "fixture-token-not-for-logs"
        tap = "acme/test"
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, {"GH_TOKEN": secret}):
            root = Path(directory)
            destination = root / "tap/Casks/cito.rb"
            legacy = root / "tap/Formula/cito.rb"
            for path in (destination, legacy):
                path.parent.mkdir(parents=True)
                path.write_text("original\n")
            cask = root / "cito.rb"
            template = (release.ROOT / "packaging/homebrew/cito.rb").read_text()
            cask.write_text(release.render_cask(template, release.version(), "a" * 64))

            def native(command, *, env, **kwargs):
                self.assertNotIn("GH_TOKEN", env)
                if command[1:] == ["style", "--cask", f"{tap}/cito"]:
                    self.assertEqual(destination.read_bytes(), cask.read_bytes())
                    self.assertFalse(legacy.exists())
                    stderr = (f"{destination}:20:24: C: [Correctable] Cask/ArrayAlphabetization: {secret}\n"
                              f"    source excerpt with {env['HOME']} and {secret}\n")
                    stdout = "1 file inspected, 1 offense detected, 1 offense autocorrectable\n" + stderr
                    stdout += "\n".join(f"{destination}:{line}:1: C: Cask/ArrayAlphabetization: {secret}"
                                        for line in range(30, 130))
                    return subprocess.CompletedProcess(command, 1, stdout, stderr)
                output = {"--prefix": root / "prefix", "--repo": root / "tap"}.get(command[1], "")
                return subprocess.CompletedProcess(command, 0, str(output), "")

            with patch.object(release.subprocess, "run", side_effect=native) as commands:
                with self.assertRaises(release.ReleaseError) as error:
                    release.smoke_cask(cask, tap, release.version())
            message = str(error.exception)
            self.assertIn("brew style --cask failed with exit code 1.", message)
            self.assertIn("Casks/cito.rb:20:24: C: [Correctable] Cask/ArrayAlphabetization", message)
            self.assertEqual(message.count("1 file inspected, 1 offense detected"), 1)
            self.assertEqual(message.count("Cask/ArrayAlphabetization"), 7)
            for private in (secret, str(root), "source excerpt", "Casks/cito.rb:129:1"):
                self.assertNotIn(private, message)
            brew_commands = [call.args[0] for call in commands.call_args_list]
            self.assertNotIn("install", [command[1] for command in brew_commands])
            self.assertEqual(brew_commands[-1], ["brew", "uninstall", "--cask", f"{tap}/cito"])
            self.assertEqual(destination.read_text(), "original\n")
            self.assertEqual(legacy.read_text(), "original\n")

    def test_brew_setup_failure_and_credential_commands_keep_private_details_out(self):
        secret = "fixture-token-not-for-logs"
        failed = subprocess.CompletedProcess([], 2, secret, f"Error: Permission denied: /Users/alice/{secret}")
        with patch.object(release.subprocess, "run", return_value=failed):
            with self.assertRaises(release.ReleaseError) as error:
                release.smoke_cask(Path("unused.rb"), "acme/test", release.version())
            self.assertEqual(str(error.exception), "brew --prefix failed with exit code 2. Permission denied")
            for tool in ("gh", "codesign", "notarytool", "ssh-add"):
                with self.subTest(tool=tool), self.assertRaises(release.ReleaseError) as error:
                    release.run([tool, secret], env={"GH_TOKEN": secret})
                self.assertEqual(str(error.exception), f"{tool} failed with exit code 2.")
        with patch.object(release.subprocess, "run", side_effect=FileNotFoundError(secret)):
            with self.assertRaises(release.ReleaseError) as error:
                release.smoke_cask(Path("unused.rb"), "acme/test", release.version())
            self.assertEqual(str(error.exception), "brew --prefix could not be started.")

    def test_bundle_requires_its_ui_helper_instead_of_a_plugin(self):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / "Cito.app"
            resources = app / "Contents/Resources"
            helper = bundle_fixture(app, "1.2.3", [path.parent.name for path in (release.ROOT / "plugins").glob("*/plugin.json")])
            plugin = resources / "plugins/fixture/bin/channel"
            plugin.parent.mkdir(parents=True)
            plugin.write_bytes(b"executable fixture")
            plugin.chmod(0o755)
            wrong_architecture = False

            def native(command, **kwargs):
                output = "cito v1.2.3\n" if command[-1] == "--version" else "arm64\n"
                if wrong_architecture and command[-1] == plugin:
                    output = "x86_64\n"
                return subprocess.CompletedProcess(command, 0, output, "")

            with patch.object(release, "run", side_effect=native) as commands:
                release.verify_bundle(app, "1.2.3")
                self.assertTrue(any(call.args[0][-1] == helper for call in commands.call_args_list))
                self.assertTrue(any(call.args[0][-1] == plugin for call in commands.call_args_list))
                wrong_architecture = True
                with self.assertRaisesRegex(release.ReleaseError, "arm64"):
                    release.verify_bundle(app, "1.2.3")
            helper.unlink()
            retired = resources / "plugins/human/bin/cito-ui"
            retired.parent.mkdir(parents=True)
            retired.write_bytes(b"retired component fixture")
            with patch.object(release, "run") as commands:
                with self.assertRaisesRegex(release.ReleaseError, "missing a required release component: Contents/Helpers/.*cito-ui"):
                    release.verify_bundle(app, "1.2.3")
                commands.assert_not_called()

    def test_app_and_brew_environment_does_not_inherit_credentials(self):
        with patch.dict(os.environ, {"APPLE_CERTIFICATE_PASSWORD": "fixture", "GH_TOKEN": "fixture", "HOMEBREW_TAP_SSH_KEY": "fixture", "SSH_AUTH_SOCK": "fixture"}):
            env = release.isolated_env(Path("/tmp/isolated-home"))
        self.assertFalse({"APPLE_CERTIFICATE_PASSWORD", "GH_TOKEN", "HOMEBREW_TAP_SSH_KEY", "SSH_AUTH_SOCK"} & env.keys())
        self.assertEqual(env["CITO_UI_HEADLESS"], "1")

    @unittest.skipUnless(sys.platform == "darwin", "Native codesign requires macOS")
    def test_real_adhoc_signing_seals_helpers_before_outer_app(self):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / "Probe.app"
            executable = app / "Contents/MacOS/probe"
            helper = app / "Contents/Helpers/helper"
            executable.parent.mkdir(parents=True)
            helper.parent.mkdir(parents=True)
            with (app / "Contents/Info.plist").open("wb") as stream:
                plistlib.dump({"CFBundleIdentifier": "com.example.signing-probe", "CFBundleExecutable": "probe", "CFBundlePackageType": "APPL", "CFBundleVersion": "1.0.0"}, stream)
            subprocess.run(["/usr/bin/clang", "-x", "c", "-", "-o", executable], input="int main(void) { return 0; }\n", text=True, check=True, capture_output=True)
            shutil.copyfile(executable, helper)
            helper.chmod(0o755)
            order = release.signing_order(app)
            self.assertEqual(order[-1], app)
            self.assertIn(helper, order[:-1])
            release.sign_bundle(app, "-", timestamp=False)
            subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app], check=True, capture_output=True)
            # Cito's real App uses a shell entrypoint with a native helper.
            executable.write_text('#!/bin/sh\nexec "$(dirname "$0")/../Helpers/helper" "$@"\n')
            executable.chmod(0o755)
            release.sign_bundle(app, "-", timestamp=False)
            subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app], check=True, capture_output=True)


def yaml_data(relative):
    result = subprocess.run(
        ["/usr/bin/ruby", "-rjson", "-ryaml", "-e", "puts JSON.generate(YAML.safe_load(File.read(ARGV.fetch(0))))",
         str(release.ROOT / relative)], text=True, capture_output=True, check=True, timeout=10,
    )
    return json.loads(result.stdout)


class WorkflowAndComposeTests(unittest.TestCase):
    def test_pages_deploy_consumes_the_artifact_from_its_own_attempt(self):
        workflow = yaml_data(".github/workflows/pages.yml")
        self.assertEqual(workflow["on"], {"workflow_dispatch": None})
        job = workflow["jobs"]["deploy"]
        self.assertEqual(job["if"], "github.ref == 'refs/heads/main'")
        steps = job["steps"]
        gate, = (step for step in steps if step.get("run") == "python3 packaging/release.py check-pages-release")
        upload, = (step for step in steps if step.get("uses", "").startswith("actions/upload-pages-artifact@"))
        deploy, = (step for step in steps if step.get("uses", "").startswith("actions/deploy-pages@"))
        name = upload["with"]["name"]
        self.assertTrue(name.endswith("-${{ github.run_attempt }}"), name)
        self.assertEqual(deploy["with"]["artifact_name"], name)
        self.assertLess(steps.index(gate), steps.index(upload))
        self.assertLess(steps.index(upload), steps.index(deploy))

    def test_pages_requires_matching_public_assets_and_checksums(self):
        expected = release.check_metadata()
        assets = [{"name": name, "state": "uploaded", "size": 1}
                  for archive in ("Cito-macos-arm64.dmg", "cito-linux-x86_64.tar.gz", "cito-linux-aarch64.tar.gz")
                  for name in (archive, archive + ".sha256")]
        public = {"tag_name": f"v{expected}", "draft": False, "prerelease": False, "assets": assets}
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=release.ROOT, text=True).strip()
        commit = {"type": "commit", "sha": head}
        tag = {"type": "tag", "sha": "a" * 40}
        ref = {"ref": f"refs/tags/v{expected}", "object": commit}
        latest = "repos/acme/service/releases/latest"
        lookup = f"repos/acme/service/git/ref/tags/v{expected}"
        peel = f"repos/acme/service/git/tags/{tag['sha']}"
        responses = {latest: public, lookup: ref, peel: {"object": commit}}

        def api(args):
            command, endpoint = args
            self.assertEqual(command, "api")
            return responses[endpoint]

        env = {"GITHUB_REPOSITORY": "acme/service", "GITHUB_SHA": head}
        with patch.dict(os.environ, env), patch.object(release, "gh", side_effect=api):
            self.assertEqual(release.check_pages_release(), expected)  # Lightweight tag.
            responses[lookup] = {**ref, "object": tag}
            self.assertEqual(release.check_pages_release(), expected)  # Annotated tag.
            other = {"type": "commit", "sha": "b" * 40}
            for endpoint, changed in (
                (lookup, {**ref, "ref": "refs/heads/main"}),
                (lookup, {**ref, "object": other}),
                (lookup, {**ref, "object": {"type": "tree", "sha": head}}),
                (peel, {"object": other}),  # Same metadata, unreleased checkout.
                (peel, None),
            ):
                with self.subTest(response=changed), patch.dict(responses, {endpoint: changed}), self.assertRaises(release.ReleaseError):
                    release.check_pages_release()
            with patch.dict(os.environ, {"GITHUB_SHA": other["sha"]}), self.assertRaises(release.ReleaseError):
                release.check_pages_release()
            for changed in (None, {**public, "tag_name": "v0.0.0"}, {**public, "draft": True},
                            {**public, "prerelease": True}, {**public, "assets": None}):
                with self.subTest(latest=changed), patch.dict(responses, {latest: changed}), self.assertRaises(release.ReleaseError):
                    release.check_pages_release()
            for asset in assets:
                siblings = [row for row in assets if row != asset]
                for invalid in ([], [{**asset, "state": "new"}], [{**asset, "size": 0}]):
                    responses[latest] = {**public, "assets": [*siblings, *invalid]}
                    with self.subTest(missing=asset["name"], invalid=invalid), self.assertRaises(release.ReleaseError):
                        release.check_pages_release()

    def test_release_serializes_tags_without_replacing_pending_runs(self):
        concurrency = yaml_data(".github/workflows/release.yml")["concurrency"]
        self.assertTrue(concurrency["group"].strip())
        self.assertNotIn("${{", concurrency["group"])
        self.assertEqual(concurrency["queue"], "max")
        self.assertIs(concurrency.get("cancel-in-progress", False), False)

    def test_release_joins_exact_commit_macos_and_both_linux_builds_before_publish(self):
        jobs = yaml_data(".github/workflows/release.yml")["jobs"]
        linux = jobs["linux"]["strategy"]["matrix"]["include"]
        self.assertEqual({row["arch"] for row in linux}, {"x86_64", "aarch64"})
        self.assertEqual(set(jobs["release"]["needs"]), {"macos", "linux"})
        for job in ("macos", "linux", "release"):
            with self.subTest(job=job):
                steps = jobs[job]["steps"]
                checkout, = (step for step in steps if step.get("uses", "").startswith("actions/checkout@"))
                self.assertEqual(checkout["with"]["ref"], "${{ needs.macos.outputs.sha }}" if job == "release" else "${{ github.sha }}")
                self.assertEqual(sum("packaging/release.py publish " in step.get("run", "") for step in steps), int(job == "release"))

    def test_tap_preflight_rejects_blank_values_before_publish(self):
        steps = yaml_data(".github/workflows/release.yml")["jobs"]["release"]["steps"]
        publish, = (i for i, step in enumerate(steps) if "packaging/release.py publish " in step.get("run", ""))
        setting = "HOMEBREW_TAP_SSH_KEY"
        preflight, = (step for step in steps[:publish] if setting in step.get("env", {}))
        self.assertNotIn("if", preflight)
        self.assertIs(preflight.get("continue-on-error", False), False)
        self.assertEqual(preflight["env"][setting], "${{ secrets.HOMEBREW_TAP_SSH_KEY }}")
        for key in (None, "", " \t\n\r", "\u00a0", "\nfixture-key\n"):
            with self.subTest(configured=bool(key and key.strip())):
                env = {"PATH": f"{Path(sys.executable).parent}:/usr/bin:/bin"}
                if key is not None:
                    env[setting] = key
                result = subprocess.run(["/bin/bash", "-e", "-c", preflight["run"]], env=env,
                                        text=True, capture_output=True, timeout=10)
                if key and key.strip():
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout + result.stderr, "")
                else:
                    self.assertEqual(result.returncode, 1)
                    self.assertIn(setting, result.stdout + result.stderr)

    def test_container_release_uses_only_linux_artifacts_after_github_publication(self):
        jobs = yaml_data(".github/workflows/release.yml")["jobs"]
        job = jobs["container"]
        self.assertIn("release", job["needs"])
        self.assertEqual(job["permissions"], {"contents": "read", "packages": "write"})
        checkout, = (step for step in job["steps"] if step.get("uses", "").startswith("actions/checkout@"))
        download, = (step for step in job["steps"] if step.get("uses", "").startswith("actions/download-artifact@"))
        login, = (step for step in job["steps"] if step.get("uses", "").startswith("docker/login-action@"))
        publish, = (step for step in job["steps"] if "publish-hub-image" in step.get("run", ""))
        self.assertEqual(checkout["with"]["ref"], "${{ needs.macos.outputs.sha }}")
        self.assertEqual(download["with"], {"pattern": "release-linux-*", "path": "dist", "merge-multiple": True})
        self.assertEqual(login["with"]["password"], "${{ github.token }}")
        self.assertEqual(publish["env"]["SOURCE_SHA"], checkout["with"]["ref"])
        self.assertLess(job["steps"].index(download), job["steps"].index(publish))

    def test_compose_preserves_unset_optional_fields_and_supports_explicit_values(self):
        compose = release.ROOT / "deploy/hub/docker-compose.yml"
        service = yaml_data(compose.relative_to(release.ROOT))["services"]["cito-hub"]
        optional = {
            "CITO_HUB_PUBLIC_URL": "https://hub.example.com", "CITO_OIDC_REQUIRED_ROLE": "member",
            "CITO_OIDC_REDIRECT_PORT": "8765", "CITO_OIDC_MCP_AUDIENCES": "hub-client",
            "CITO_TELEGRAM_INBOUND_MODE": "outbound_only", "CITO_PUSH_ALLOWED_HOSTS": "receiver.example.com",
            "CITO_PUSH_SELF_SERVICE_HOSTS": "receiver.example.com",
        }
        self.assertNotIn("build", service)
        for name in optional:
            self.assertIsNone(service["environment"][name])
        self.assertEqual(service["environment"]["CITO_AUTH_MODE"], "${CITO_AUTH_MODE-none}")
        self.assertEqual(service["volumes"], ["cito-hub-data:/data"])
        docker = shutil.which("docker")
        if not docker or subprocess.run([docker, "compose", "version"], capture_output=True, timeout=10).returncode:
            self.skipTest("Docker Compose is not available for testing interpolation.")
        env = {name: os.environ[name] for name in ("PATH", "HOME") if name in os.environ}

        def configure(env_file):
            result = subprocess.run([docker, "compose", "--env-file", env_file, "-f", compose, "config", "--format", "json"],
                                    env=env, text=True, capture_output=True, check=True, timeout=10)
            return json.loads(result.stdout)["services"]["cito-hub"]

        resolved = configure(compose.with_name(".env.example"))
        self.assertTrue(resolved["image"].startswith(release.HUB_IMAGE + ":v"))
        self.assertEqual(resolved["ports"][0]["published"], "4291")
        for name, value in resolved["environment"].items():
            if name.startswith(("CITO_OIDC_", "CITO_PUSH_", "CITO_TELEGRAM_")) or name in optional:
                self.assertIsNone(value, name)
        with tempfile.TemporaryDirectory() as scratch:
            env_file = Path(scratch) / ".env"
            env_file.write_text("\n".join(f"{name}={value}" for name, value in {
                **optional, "CITO_AUTH_MODE": "oidc", "CITO_HUB_PORT": "14291", "CITO_HUB_IMAGE": "acme/hub:custom",
            }.items()) + "\n")
            resolved = configure(env_file)
        self.assertEqual(resolved["image"], "acme/hub:custom")
        port, = resolved["ports"]
        self.assertEqual((port["host_ip"], port["published"], port["target"]), ("127.0.0.1", "14291", 4291))
        self.assertEqual(resolved["environment"]["CITO_HUB_PORT"], "4291")
        self.assertEqual(resolved["environment"]["CITO_AUTH_MODE"], "oidc")
        self.assertEqual({name: resolved["environment"][name] for name in optional}, optional)


class CandidateTests(unittest.TestCase):
    sha = "a" * 40
    job = {"name": "Check and build arm64 candidate", "status": "completed", "conclusion": "success"}

    @classmethod
    def setUpClass(cls):
        steps = yaml_data(".github/workflows/ci.yml")["jobs"]["check"]["steps"]
        upload, = (step for step in steps if step.get("uses", "").startswith("actions/upload-artifact@"))
        cls.upload = upload["with"]

    def artifact_name(self, attempt):
        return self.upload["name"].replace("${{ github.sha }}", self.sha).replace("${{ github.run_attempt }}", str(attempt))

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.destination = Path(directory.name) / "candidate.zip"
        self.commands = []
        self.pages = [{"workflow_runs": [self.workflow()]}]
        self.view = {"status": "completed", "conclusion": "success", "attempt": 2}
        self.jobs = {1: [{**self.job, "conclusion": "failure"}], 2: [self.job]}
        self.artifacts = {
            self.artifact_name(1): b"earlier attempt",
            self.artifact_name(2): b"verified attempt",
            f"cito-candidate-{self.sha}": b"legacy unscoped artifact",
        }
        self.watch_timeout = False
        for patcher in (
            patch.dict(os.environ, {"GITHUB_REPOSITORY": "acme/service", "GITHUB_OUTPUT": ""}),
            patch.object(release, "run", side_effect=self.command),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def workflow(self, **overrides):
        return {"id": 123, "head_sha": self.sha, "head_branch": "main", "event": "push",
                "status": "completed", "conclusion": "success", "run_attempt": 2, **overrides}

    def command(self, argv, **kwargs):
        self.commands.append(argv)
        if argv[:2] == ["gh", "api"]:
            self.assertEqual(argv[2:], ["--paginate", "--slurp",
                f"repos/acme/service/actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={self.sha}&per_page=100"])
            return subprocess.CompletedProcess(argv, 0, json.dumps(self.pages), "")
        if argv[:3] == ["gh", "run", "watch"]:
            self.assertEqual(argv[3], "123")
            self.assertEqual(kwargs["timeout"], 1200)
            if self.watch_timeout:
                raise subprocess.TimeoutExpired(argv, kwargs["timeout"])
            return subprocess.CompletedProcess(argv, 1, "", "Watch did not confirm a pass")
        if argv[:3] == ["gh", "run", "view"]:
            self.assertEqual(argv[3:6], ["123", "--repo", "acme/service"])
            if argv[6:] == ["--json", "status,conclusion,attempt"]:
                return subprocess.CompletedProcess(argv, 0, json.dumps(self.view), "")
            attempt_flag, attempt, *fields = argv[6:]
            self.assertEqual((attempt_flag, fields), ("--attempt", ["--json", "jobs"]))
            return subprocess.CompletedProcess(argv, 0, json.dumps({"jobs": self.jobs[int(attempt)]}), "")
        if argv[:3] == ["gh", "run", "download"]:
            self.assertEqual(argv[3:6], ["123", "--repo", "acme/service"])
            payload = self.artifacts.get(argv[argv.index("--name") + 1])
            if payload is not None:
                archive = Path(argv[argv.index("--dir") + 1]) / Path(self.upload["path"]).name
                if not archive.exists():
                    archive.write_bytes(payload)
            return subprocess.CompletedProcess(argv, int(payload is None), "", "")
        self.fail(f"Unexpected external command: {argv}")

    def lookup(self):
        with contextlib.redirect_stdout(io.StringIO()) as stdout:
            release.candidate(self.sha, self.destination)
        return stdout.getvalue()

    def test_candidate_requires_exact_main_push_commit(self):
        self.pages = [{"workflow_runs": [
            self.workflow(head_sha="b" * 40), self.workflow(head_branch="feature"), self.workflow(event="pull_request"),
        ]}]
        self.assertEqual(self.lookup(), "reused=false\n")
        self.assertEqual(len(self.commands), 1)

    def test_prior_failed_run_blocks_reuse_or_rebuild(self):
        self.pages.append({"workflow_runs": [self.workflow(id=122, conclusion="failure")]})
        for status, conclusion in (("completed", "success"), ("completed", "cancelled"), ("in_progress", None)):
            with self.subTest(status=status, conclusion=conclusion):
                self.commands.clear()
                self.pages[0] = {"workflow_runs": [self.workflow(status=status, conclusion=conclusion)]}
                with self.assertRaisesRegex(release.ReleaseError, "selected source commit did not pass"):
                    self.lookup()
                self.assertEqual(len(self.commands), 1)

    def test_matching_job_must_have_passed_and_lookalike_names_do_not_count(self):
        lookalike = {**self.job, "name": self.job["name"] + " (optional)"}
        for jobs in ([lookalike], [lookalike, {**self.job, "conclusion": "skipped"}],
                     [{**self.job, "status": "in_progress"}]):
            with self.subTest(jobs=jobs):
                self.commands.clear()
                self.jobs[1] = [self.job]
                self.jobs[2] = jobs
                with self.assertRaisesRegex(release.ReleaseError, "required job"):
                    self.lookup()
                self.assertEqual([argv[2] for argv in self.commands], ["--paginate", "view", "view"])
        self.jobs[2] = [lookalike, self.job]
        self.assertEqual(self.lookup(), "reused=true\n")
        self.assertEqual(self.destination.read_bytes(), b"verified attempt")

    def test_download_uses_revalidated_attempt_even_with_older_local_and_remote_candidates(self):
        self.pages[0]["workflow_runs"] = [self.workflow(run_attempt=1)]
        self.destination.write_bytes(b"stale local candidate")
        self.assertEqual(self.lookup(), "reused=true\n")
        self.assertEqual(self.destination.read_bytes(), b"verified attempt")

    def test_success_without_valid_attempt_cannot_download_or_rebuild(self):
        for attempt in (None, 0, True, "2"):
            with self.subTest(attempt=attempt):
                self.commands.clear()
                self.view["attempt"] = attempt
                with self.assertRaisesRegex(release.ReleaseError, "valid run attempt"):
                    self.lookup()
                self.assertEqual([argv[2] for argv in self.commands], ["--paginate", "view"])

    def test_expired_artifact_and_cancelled_ci_can_rebuild_without_reusing_stale_attempts(self):
        del self.artifacts[self.artifact_name(2)]
        self.assertEqual(self.lookup(), "reused=false\n")
        self.assertFalse(self.destination.exists())
        self.view["conclusion"] = "cancelled"
        self.commands.clear()
        self.assertEqual(self.lookup(), "reused=false\n")
        self.assertEqual([argv[2] for argv in self.commands], ["--paginate", "view"])

    def test_watch_failure_defers_to_authoritative_run_status(self):
        self.pages[0] = {"workflow_runs": [self.workflow(status="in_progress", conclusion=None)]}
        self.view.update(status="in_progress", conclusion=None)
        with self.assertRaisesRegex(release.ReleaseError, "has not completed"):
            self.lookup()
        self.view.update(status="completed", conclusion="failure")
        with self.assertRaisesRegex(release.ReleaseError, "selected source commit did not pass"):
            self.lookup()
        self.view.update(status="completed", conclusion="success")
        self.assertEqual(self.lookup(), "reused=true\n")

    def test_watch_timeout_reports_ci_wait_without_allowing_a_rebuild(self):
        self.pages[0] = {"workflow_runs": [self.workflow(status="queued", conclusion=None)]}
        self.watch_timeout = True
        argv = ["release.py", "candidate", self.sha, str(self.destination)]
        with patch.object(sys, "argv", argv), contextlib.redirect_stderr(io.StringIO()) as stderr, contextlib.redirect_stdout(io.StringIO()) as stdout:
            self.assertEqual(release.main(), 1)
        self.assertIn("Timed out after 20 minutes waiting for CI", stderr.getvalue())
        self.assertEqual(stdout.getvalue(), "")
        self.assertEqual([command[2] for command in self.commands], ["--paginate", "watch"])


if __name__ == "__main__":
    unittest.main()
