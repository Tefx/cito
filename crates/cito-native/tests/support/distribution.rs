use super::support::*;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

#[cfg(target_os = "macos")]
pub(crate) fn bundled_manifests(plugins: &Path) -> Vec<(PathBuf, Value)> {
    let mut manifests: Vec<_> = fs::read_dir(plugins)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter_map(|dir| {
            let file = dir.join("plugin.json");
            file.is_file().then(|| (dir, read_json(file)))
        })
        .collect();
    manifests.sort_by(|(left, _), (right, _)| left.cmp(right));
    assert!(
        !manifests.is_empty(),
        "No bundled plugin manifests in {plugins:?}"
    );
    manifests
}

#[test]
fn cli_diagnostics_round_trip_daemon_identity_and_invite_exports() {
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    use std::os::unix::fs::PermissionsExt;

    let host = Fixture::new(json!({}));
    let issuer = renewable_oidc_issuer(&host);
    let subject = "verified-subject";
    let principal = format!("oidc:{issuer}|{subject}");
    let hub_port = port();
    let endpoint = format!("http://127.0.0.1:{hub_port}");
    let server = host.spawn(
        NATIVE,
        &[
            "hub",
            "--bind",
            "127.0.0.1",
            "--port",
            &hub_port.to_string(),
            "--data-dir",
            host.state.to_str().unwrap(),
            "--auth",
            "oidc",
            "--issuer",
            &issuer,
            "--client-id",
            "client",
        ],
        &[("CITO_OIDC_ADMIN_USERS", subject)],
    );
    wait(|| !host.exited(server) && std::net::TcpStream::connect(("127.0.0.1", hub_port)).is_ok());

    let f = Fixture::new(json!({"default_hub":"work","hubs":{
        "work":{"url":endpoint,"authMode":"oidc","issuer":issuer,"clientId":"client"},
        "personal":{"url":"https://private.example.com","authMode":"token","token":"shared;key","trust":"trusted","enabled":false},
        "studio":{"url":"https://open.example.com","authMode":"none","enabled":false}
    }}));
    let now = cito_native::plugins::now_ms() / 1000;
    let key = EncodingKey::from_rsa_pem(include_bytes!("../hub/fixtures/rsa-private.pem")).unwrap();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("fixture".into());
    let token = encode(
        &header,
        &json!({"iss":issuer,"sub":subject,"aud":"client",
        "iat":now,"exp":now+600,"preferred_username":"alice"}),
        &key,
    )
    .unwrap();
    let cache = f.state.join("oidc-token-work.json");
    fs::write(
        &cache,
        json!({"id_token":token,"issuer":issuer,"client_id":"client","hub_endpoint":endpoint,
        "expires_at":now+600,"verified_user":"alice","verified_principal_id":principal,
        "token_sha256":cito_native::core::identity::hash(&token)})
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o600)).unwrap();
    f.daemon(&[]);
    let work_ready = |scope: &str| {
        f.snapshot()["hubs"].as_array().unwrap().iter().any(|row| {
            row["name"] == "work"
                && row["default_session_scope"] == scope
                && row["status"] == "connected"
                && row["human_state_status"] == "current"
        })
    };
    wait(|| work_ready("self"));
    let run = |args: &[&str]| {
        let (ok, stdout, stderr) = f.command(NATIVE, args, "");
        assert!(ok, "{args:?}: {stdout} {stderr}");
        (stdout, stderr)
    };
    run(&[
        "setup",
        "--hub",
        "work",
        "--default-session-scope",
        "everyone",
    ]);
    // Setup commits the profile before the replacement OIDC slot finishes recovery.
    // Require the new scope so a ready snapshot from before the save cannot pass.
    wait(|| work_ready("workspace"));
    let (stdout, stderr) = run(&["whoami", "--json"]);
    let identity: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(identity, f.action_ok(json!({"op":"whoami","hub":"work"})));
    assert_eq!(identity["is_admin"], true);
    assert_eq!(identity["subject"], subject);
    assert_eq!(identity["principal_id"], principal);
    assert_eq!(identity["human_scope"], "self");
    assert_eq!(identity["default_session_scope"], "workspace");
    assert!(!stdout.contains(&token));
    assert_eq!(identity.as_object().unwrap().len(), 10);
    assert!(stderr.is_empty(), "{stderr}");
    let (other, _) = run(&["whoami", "--hub", "personal"]);
    assert!(other.contains("Hub: personal"));
    assert!(other.contains("Hub administrator: Unknown"));
    assert!(!other.contains("shared;key"));

    let (invite, notice) = run(&["setup", "--print-invite"]);
    assert_eq!(
        invite.trim(),
        format!("cito setup --url {endpoint} --auth oidc")
    );
    assert!(notice.is_empty(), "{notice}");
    let (redacted, notice) = run(&["setup", "--print-invite", "--hub", "personal"]);
    assert_eq!(
        serde_json::from_str::<Value>(&redacted).unwrap(),
        json!({"url":"https://private.example.com","auth_mode":"token"})
    );
    assert!(notice.contains("Redacted invite template"));
    assert!(!notice.contains("shared;key"));
    let (full, notice) = run(&[
        "setup",
        "--print-invite",
        "--hub",
        "personal",
        "--include-token",
    ]);
    assert_eq!(
        serde_json::from_str::<Value>(&full).unwrap(),
        json!({"url":"https://private.example.com","auth_mode":"token","token":"shared;key"})
    );
    assert!(notice.contains("contains a shared access token"));
    assert!(!notice.contains("shared;key"));
    let (open, notice) = run(&["setup", "--print-invite", "--hub", "studio"]);
    assert_eq!(
        open.trim(),
        "cito setup --url https://open.example.com --auth none"
    );
    assert!(notice.contains("private network"));

    f.action_ok(json!({"op":"set_host_hub","enabled":true,"port":0,"bind":"127.0.0.1"}));
    let (shared, _) = run(&["setup", "--print-invite", "--hub", "local", "--json"]);
    let shared: Value = serde_json::from_str(&shared).unwrap();
    let template: Value = serde_json::from_str(shared["invite"].as_str().unwrap()).unwrap();
    assert_eq!(shared["includes_token"], false);
    assert!(shared.get("invite_command").is_none());
    assert_eq!(template["auth_mode"], "token");
    assert!(template.get("token").is_none() && template.get("trust").is_none());
}

#[test]
fn cli_diagnostics_preserve_ambiguous_session_candidates() {
    let _discovery = discovery_serial();
    let f = Fixture::new(json!({}));
    let cwd = fs::canonicalize(&f.dir).unwrap();
    let db = cito_native::database::Database::open(&f.home.join(".codex/state_5.sqlite")).unwrap();
    db.execute(
        "CREATE TABLE threads(id TEXT,cwd TEXT,archived INTEGER,title TEXT,recency_at_ms INTEGER)",
        &[],
    )
    .unwrap();
    db.execute("INSERT INTO threads VALUES('desktop',?1,0,NULL,1720000002000),('editor',?1,0,'Review',1720000001000)", &[json!(cwd)]).unwrap();
    install_provider_command(&f, "codex", json!([CODEX]));
    f.daemon(&[]);
    start_live_codex(&f, "desktop");
    let args = [
        "send",
        "--harness",
        "codex",
        "--to",
        "@self",
        "--message",
        "Do not publish",
    ];
    let native = f.tool_result(
        "cito_send",
        json!({"to":"@self","message":"Do not publish"}),
        json!({"expected_harness":"codex","cwd":cwd,"cli_cmd":"send"}),
    );
    assert_eq!(native["isError"], true, "{native}");
    assert_eq!(
        native["structuredContent"]["error"]["code"], "AMBIGUOUS_CALLER",
        "{native}"
    );
    let run = |args: &[&str]| {
        f.command_builder(NATIVE, args)
            .current_dir(&cwd)
            .output()
            .unwrap()
    };
    let mut machine_args = args.to_vec();
    machine_args.push("--json");
    let machine = run(&machine_args);
    assert_eq!(machine.status.code(), Some(1), "{machine:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&machine.stdout).unwrap(),
        native["structuredContent"]
    );
    let human = run(&args);
    assert_eq!(human.status.code(), Some(1), "{human:?}");
    assert!(human.stdout.is_empty(), "{human:?}");
    let text = String::from_utf8(human.stderr).unwrap();
    assert!(text.contains("--session <session_id>"), "{text}");
    assert!(
        text.contains("  desktop\n") && text.contains("  editor · Review\n"),
        "{text}"
    );
    assert!(f.rows("SELECT 1 FROM local_sent_idempotency").is_empty());
}

#[test]
fn website_contracts_match_runtime_and_published_references() {
    let mut f = Fixture::new(json!({}));
    f.daemon(&[]);
    let schemas = f.mcp("tools/list", json!({}));
    f.env
        .insert("CITO_MCP_TOOLS_JSON".into(), schemas.to_string());
    let support = root().join("crates/cito-native/tests/support");
    let clipboard = support.join("site-clipboard.mjs");
    let ui = support.join("site-ui.test.mjs");
    let (ok, out, err) = f.command(
        "node",
        &["--test", clipboard.to_str().unwrap(), ui.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
}
#[cfg(target_os = "macos")]
#[test]
fn release_linker_stages_production_binaries_but_never_libtest_harnesses() {
    let mut f = Fixture::new(json!({}));
    let package = f.dir.join("package");
    let bin = package.join("bin");
    let release = package.join("target/release");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(release.join("deps")).unwrap();
    let linker = bin.join("cito-linker");
    fs::copy(root().join("bin/cito-linker"), &linker).unwrap();
    let source = package.join("main.c");
    fs::write(
        &source,
        "#include <stdio.h>\nint main(void) { puts(\"production\"); return 0; }\n",
    )
    .unwrap();
    let object = package.join("main.o");
    let archive = package.join("libtest-fixture.rlib");
    for (program, args) in [
        (
            "/usr/bin/cc",
            vec![
                "-c",
                source.to_str().unwrap(),
                "-o",
                object.to_str().unwrap(),
            ],
        ),
        (
            "/usr/bin/ar",
            vec!["-crs", archive.to_str().unwrap(), object.to_str().unwrap()],
        ),
    ] {
        let (ok, out, err) = f.command(program, &args, "");
        assert!(ok, "{out}\n{err}");
    }
    let linked = release.join("deps/cito_native-fixture");
    let staged = bin.join("cito-native-darwin-arm64");
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[
            source.to_str().unwrap(),
            archive.to_str().unwrap(),
            "-o",
            linked.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(linked.is_file());
    assert!(
        !staged.exists(),
        "libtest invocation staged a production executable"
    );

    // An older canonical release must never replace the newly linked executable.
    let canonical = release.join("cito-native");
    fs::write(&canonical, "stale canonical release").unwrap();
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[source.to_str().unwrap(), "-o", linked.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(err.is_empty(), "re-signing emitted linker stderr: {err}");
    let (ok, out, err) = f.command(
        "/usr/bin/codesign",
        &["--display", "--verbose=4", linked.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(err.contains("Signature=adhoc"), "{err}");
    assert_eq!(
        f.command(staged.to_str().unwrap(), &[], ""),
        (true, "production\n".into(), String::new())
    );
    assert!(
        f.command(
            "/usr/bin/codesign",
            &["--verify", staged.to_str().unwrap()],
            ""
        )
        .0
    );
    fs::copy(&linked, &canonical).unwrap();
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[source.to_str().unwrap(), "-o", linked.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert!(err.is_empty(), "re-signing emitted linker stderr: {err}");
    assert_eq!(
        f.command(staged.to_str().unwrap(), &[], "").1,
        "production\n"
    );
    let production = fs::read(&staged).unwrap();
    fs::write(&source, "int main(void) { return 7; }\n").unwrap();
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[
            source.to_str().unwrap(),
            archive.to_str().unwrap(),
            "-o",
            linked.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
    assert_eq!(
        fs::read(&staged).unwrap(),
        production,
        "libtest invocation overwrote staged production binary"
    );

    // Fat LTO absorbs libtest into an object, so its archive is absent from linker arguments.
    let rustc = std::path::Path::new(env!("CARGO")).with_file_name("rustc");
    let rust_source = package.join("harness.rs");
    fs::write(
        &rust_source,
        "#[test] fn passes() { assert_eq!(2 + 2, 4); }\n",
    )
    .unwrap();
    let (ok, out, err) = f.command(
        rustc.to_str().unwrap(),
        &[
            "--test",
            "-C",
            "lto=true",
            "-C",
            "opt-level=z",
            "-C",
            "strip=symbols",
            "-C",
            &format!("linker={}", linker.display()),
            rust_source.to_str().unwrap(),
            "-o",
            linked.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out}\n{err}");
    let (ok, out, err) = f.command(linked.to_str().unwrap(), &["--list"], "");
    assert!(ok, "{out}\n{err}");
    assert!(out.contains("passes: test"));
    assert_eq!(
        fs::read(&staged).unwrap(),
        production,
        "LTO test harness overwrote staged production binary"
    );

    // Contaminate only the staged copy so the real signer rejects it after a successful link.
    let tools = f.dir.join("tools");
    script(
        &tools.join("cp"),
        "#!/bin/sh\nset -eu\n/bin/cp \"$@\"\n/usr/bin/xattr -w com.apple.ResourceFork fixture \"$2\"\n",
    );
    f.env.insert(
        "PATH".into(),
        format!("{}:{}", tools.display(), f.env["PATH"]),
    );
    let (ok, out, err) = f.command(
        linker.to_str().unwrap(),
        &[source.to_str().unwrap(), "-o", linked.to_str().unwrap()],
        "",
    );
    assert!(!ok, "signing failure was swallowed: {out}\n{err}");
    assert!(
        err.contains("resource fork, Finder information, or similar detritus not allowed"),
        "signing diagnostic was swallowed: {err}"
    );
    assert_eq!(
        fs::read(&staged).unwrap(),
        production,
        "failed signing replaced the staged production binary"
    );
    assert!(fs::read_dir(&bin).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains(".tmp.")));
}
#[cfg(target_os = "macos")]
#[test]
fn debug_ui_build_reuses_fresh_output_and_release_always_rebuilds() {
    use std::{
        path::Path,
        time::{Duration, UNIX_EPOCH},
    };
    let mut f = Fixture::new(json!({}));
    let manifest = f.dir.join("crates/native");
    let src = f.dir.join("src/macos");
    let bin = f.dir.join("bin");
    let out_dir = f.dir.join("out");
    for dir in [&manifest, &src, &bin, &out_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    let build = manifest.join("build.rs");
    fs::copy(root().join("crates/cito-native/build.rs"), &build).unwrap();
    let runner = f.dir.join("build-script");
    let rustc = Path::new(env!("CARGO")).with_file_name("rustc");
    let (ok, out, err) = f.command(
        rustc.to_str().unwrap(),
        &[
            "--edition=2021",
            build.to_str().unwrap(),
            "-o",
            runner.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    let main = src.join("main.swift");
    let peer = src.join("Peer.swift");
    let ui = bin.join("cito-ui-darwin-arm64");
    fs::write(&main, "print(message)\n").unwrap();
    fs::write(&peer, "let message = \"rebuilt\"\n").unwrap();
    let private = out_dir.join("cito-ui");
    let stamp = |path: &Path, secs| {
        fs::File::open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap()
    };
    f.env.insert("TARGET".into(), "aarch64-apple-darwin".into());
    f.env
        .insert("CARGO_MANIFEST_DIR".into(), manifest.display().to_string());
    f.env
        .insert("OUT_DIR".into(), out_dir.display().to_string());
    for (profile, newer, rebuild) in [
        ("debug", None, false),
        ("debug", Some(&peer), true),
        ("debug", Some(&build), true),
        ("release", None, true),
    ] {
        f.env.insert("PROFILE".into(), profile.into());
        fs::write(&ui, "existing").unwrap();
        stamp(&ui, 100);
        fs::write(&private, "fresh private output").unwrap();
        // Put the controlled stamps beyond the fixture directory's creation time.
        let fresh = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 60;
        for path in [&main, &peer, &build, &private] {
            stamp(path, fresh);
        }
        if let Some(path) = newer {
            stamp(path, fresh + 1);
        }
        let (ok, out, err) = f.command(runner.to_str().unwrap(), &[], "");
        assert!(ok, "{out} {err}");
        if profile != "release" {
            assert!(out.contains(&format!(
                "cargo:rustc-env=CITO_TEST_BUILT_UI={}",
                private.display()
            )));
        }
        if rebuild {
            let rebuilt = if profile == "release" { &ui } else { &private };
            assert_eq!(
                f.command(rebuilt.to_str().unwrap(), &[], ""),
                (true, "rebuilt\n".into(), String::new())
            );
        } else {
            assert_eq!(fs::read(&private).unwrap(), b"fresh private output");
            assert_eq!(
                private.metadata().unwrap().modified().unwrap(),
                UNIX_EPOCH + Duration::from_secs(fresh)
            );
        }
        if profile != "release" {
            assert_eq!(fs::read(&ui).unwrap(), b"existing");
            assert_eq!(
                fs::metadata(&ui).unwrap().modified().unwrap(),
                UNIX_EPOCH + Duration::from_secs(100)
            );
        }
    }
}
fn release_python(f: &Fixture) -> &'static str {
    use cito_native::support::wait_child_exit;
    use std::time::Duration;

    const CANDIDATES: [&str; 5] = [
        "python3",
        "python3.11",
        "/opt/homebrew/bin/python3.11",
        "/opt/homebrew/bin/python3",
        "/usr/local/bin/python3",
    ];
    for candidate in CANDIDATES {
        let Ok(mut child) = f
            .command_builder(
                candidate,
                &[
                    "-I",
                    "-S",
                    "-c",
                    "import sys; sys.exit(sys.version_info < (3, 11))",
                ],
            )
            .spawn()
        else {
            continue;
        };
        if !wait_child_exit(&child, Duration::from_millis(150)).unwrap_or(false) {
            let _ = child.kill();
            child.wait().expect("Cannot reap Python version probe");
        } else if child.wait().is_ok_and(|status| status.success()) {
            return candidate;
        }
    }
    panic!("packaging/release.py requires Python 3.11 or newer; checked {CANDIDATES:?}");
}

#[test]
fn distribution_versions_native_manifests_and_cask() {
    let f = Fixture::new(json!({}));
    let r = root();
    let producer = r.join("packaging/release.py");
    let producer = producer.to_str().unwrap();
    let python = release_python(&f);
    let (ok, out, err) = f.command(python, &[producer, "check"], "");
    assert!(ok, "{out} {err}");
    assert_eq!(out.trim(), env!("CARGO_PKG_VERSION"));
    let cask = f.dir.join("cito.rb");
    let checksum = "a".repeat(64);
    let (ok, out, err) = f.command(
        python,
        &[
            producer,
            "render-cask",
            "--sha256",
            &checksum,
            "--output",
            cask.to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    assert!(
        f.command("/usr/bin/ruby", &["-c", cask.to_str().unwrap()], "")
            .0
    );
    let v: Value = read_json(r.join("plugins/pi/package.json"));
    assert_eq!(v["private"], true);
    assert_eq!(v["type"], "module");
    assert_eq!(v["pi"]["extensions"], json!(["./cito-bridge.ts"]));
    assert!(v.get("dependencies").is_none());
    assert!(v.get("devDependencies").is_none());
}

#[test]
fn setup_publishes_private_config_and_cleans_only_owned_sidecars() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let mut f = Fixture::new(json!({}));
    let external = f.dir.join("profile.json");
    fs::rename(&f.config, &external).unwrap();
    f.config = external;
    f.env
        .insert("CITO_CONFIG_PATH".into(), f.config.display().to_string());
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o644)).unwrap();
    let backup = f
        .config
        .with_extension("json.bak.00000000-0000-4000-8000-000000000001");
    let ambiguous = f.config.with_extension("json.tmp-01-2-3");
    let linked = f.config.with_extension("json.tmp-1-2-3");
    fs::write(&backup, b"stale backup").unwrap();
    fs::write(&ambiguous, b"unowned").unwrap();
    symlink(&ambiguous, &linked).unwrap();
    let setup = |dry| {
        let mut args = vec!["setup", "--host-name", "desktop", "--json"];
        if dry {
            args.push("--dry-run");
        }
        let (ok, out, err) = f.command(NATIVE, &args, "");
        assert!(ok, "{out} {err}");
    };
    setup(true);
    assert_eq!(mode(&f.config), 0o644);
    assert!(backup.exists());
    setup(false);
    assert_eq!(read_json(&f.config)["host_name"], "desktop");
    assert_eq!(mode(&f.config), 0o600);
    let generated: Vec<_> = fs::read_dir(&f.dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            *path != backup
                && path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("profile.json.bak.")
        })
        .collect();
    assert_eq!(generated.len(), 1);
    assert_eq!(mode(&generated[0]), 0o600);
    assert!(backup.exists());
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--uninstall", "--purge-data", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    assert!(!f.config.exists());
    assert!(!backup.exists() && !generated[0].exists());
    assert_eq!(fs::read(&ambiguous).unwrap(), b"unowned");
    assert_eq!(fs::read_link(&linked).unwrap(), ambiguous);
}

#[cfg(target_os = "macos")]
#[test]
fn distribution_signed_ui() {
    let f = Fixture::new(json!({}));
    let ui = root().join("bin/cito-ui-darwin-arm64");
    let bytes = fs::read(&ui).unwrap();
    assert_eq!(&bytes[..4], &[0xcf, 0xfa, 0xed, 0xfe]);
    assert_eq!(&bytes[4..8], &[12, 0, 0, 1]);
    assert!(
        f.command("/usr/bin/codesign", &["--verify", ui.to_str().unwrap()], "")
            .0
    );
}
#[test]
fn repository_wrappers_dispatch_relocatably_and_test_runner_isolates_environment() {
    let mut f = Fixture::new(json!({}));
    let bin = f.dir.join("wrappers/bin");
    fs::create_dir_all(&bin).unwrap();
    let source = root().join("bin");
    fs::copy(source.join("cito"), bin.join("cito")).unwrap();
    for name in ["cito-daemon", "cito-hub", "cito-mcp"] {
        let target = fs::read_link(source.join(name)).unwrap();
        assert_eq!(target, std::path::Path::new("cito"));
        std::os::unix::fs::symlink(target, bin.join(name)).unwrap();
    }
    script(
        &bin.join("cito-native-darwin-arm64"),
        "#!/bin/sh\nprintf '%s\\n' \"$CITO_BUILTIN_PLUGINS_DIR\" \"$CITO_ENDPOINT_PID\" \"$@\"\n",
    );
    f.env.remove("CITO_BUILTIN_PLUGINS_DIR");
    f.env.remove("CITO_ENDPOINT_PID");
    for (alias, target, args, expected) in [
        (None, "cito", vec!["--version"], vec!["--version"]),
        (None, "cito-daemon", vec![], vec!["daemon"]),
        (
            None,
            "cito-daemon",
            vec!["argument"],
            vec!["daemon", "argument"],
        ),
        (None, "cito-hub", vec![], vec!["hub"]),
        (None, "cito-hub", vec!["argument"], vec!["hub", "argument"]),
        (None, "cito-mcp", vec![], vec!["mcp-stdio"]),
        (None, "cito-mcp", vec!["--version"], vec!["--version"]),
        (
            Some("cito-hub"),
            "cito-daemon",
            vec!["argument"],
            vec!["daemon", "argument"],
        ),
        (Some("cito-hub"), "cito", vec![], vec![]),
        (Some("my-cito"), "cito-mcp", vec![], vec!["mcp-stdio"]),
        (
            Some("my-cito"),
            "cito-mcp",
            vec!["--version"],
            vec!["--version"],
        ),
        (
            Some("my-cito"),
            "cito",
            vec!["--version"],
            vec!["--version"],
        ),
    ] {
        let launcher = bin.join(target);
        let entry = alias.map_or_else(
            || launcher.clone(),
            |name| {
                let link = f.dir.join(name);
                std::os::unix::fs::symlink(&launcher, &link).unwrap();
                link
            },
        );
        let (ok, out, err) = f.command(entry.to_str().unwrap(), &args, "");
        assert!(ok, "{alias:?} -> {target}, {args:?}: {err}");
        let lines = out.lines().collect::<Vec<_>>();
        assert_eq!(
            lines[0],
            bin.canonicalize()
                .unwrap()
                .join("../plugins")
                .to_str()
                .unwrap()
        );
        assert!(lines[1].parse::<u32>().unwrap() > 0);
        assert_eq!(
            &lines[2..],
            expected.as_slice(),
            "{alias:?} -> {target}, {args:?}"
        );
        if alias.is_some() {
            fs::remove_file(entry).unwrap();
        }
    }
    fs::remove_file(bin.join("cito-native-darwin-arm64")).unwrap();
    let (ok, _, err) = f.command(bin.join("cito").to_str().unwrap(), &[], "");
    assert!(!ok && err.contains("native binary is missing"));
    f.env
        .insert("CITO_WRAPPER_SENTINEL".into(), "must-not-leak".into());
    let (ok, out, err) = f.command(
        root().join("bin/cito-test-runner").to_str().unwrap(),
        &["/usr/bin/env"],
        "",
    );
    assert!(ok, "{err}");
    let env = out
        .lines()
        .filter_map(|l| l.split_once('='))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(env["RUST_TEST_THREADS"], "6");
    assert!(!env.contains_key("CITO_WRAPPER_SENTINEL"));
    assert!(
        !std::path::Path::new(env["HOME"]).exists(),
        "Runner removes its isolated sandbox"
    );
    assert_eq!(env["CITO_UI_HEADLESS"], "1");
}
#[cfg(target_os = "macos")]
#[test]
fn relocatable_signed_app_and_installed_shims_work_without_node() {
    let _desktop = desktop_serial();
    let _lock = desktop_process_lock();
    fn bundle_bytes(path: &Path) -> u64 {
        let metadata = fs::symlink_metadata(path).unwrap();
        if metadata.is_dir() {
            fs::read_dir(path)
                .unwrap()
                .map(|entry| bundle_bytes(&entry.unwrap().path()))
                .sum()
        } else {
            metadata.len()
        }
    }
    let check_receipt = |out: &str, expected: &Path| {
        let receipt: Value = serde_json::from_str(out).unwrap();
        assert_eq!(receipt["appPath"], json!(expected));
        // Include signed resources and count symlinks as links, not duplicate files.
        let bytes = bundle_bytes(expected);
        assert!(bytes > 100_000);
        assert_eq!(receipt["bytes"], bytes);
    };
    let mut f = Fixture::new(json!({}));
    f.env
        .insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    f.env.remove("CITO_UI_HEADLESS");
    // Assemble the bundle from this checkout's build, not the previously
    // staged repository companion. Keep the staging directory in the fixture.
    let package = f.dir.join("package/bin");
    fs::create_dir_all(&package).unwrap();
    let native = package.join("cito-native");
    fs::copy(NATIVE, &native).unwrap();
    fs::copy(super::ui::built_ui(), package.join("cito-ui-darwin-arm64")).unwrap();
    fs::copy(
        root().join("bin/AppIcon.icns"),
        package.join("AppIcon.icns"),
    )
    .unwrap();
    let caller = f.provider("delivered_unconfirmed");
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--enable", "claude", "--no-login-item", "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    f.env.insert("CITO_DISABLE_UI".into(), "0".into());
    let old_daemon = f.spawn(native.to_str().unwrap(), &["daemon"], &[]);
    wait(|| {
        assert!(!f.exited(old_daemon), "{}", f.output(old_daemon, true));
        try_http(f.port, "/health", None).is_ok_and(|(status, health)| {
            status == 200
                && health["pid"] == f.pid(old_daemon)
                && health["stateDir"] == json!(f.state)
        })
    });
    let (ok, out, err) = f.command(
        native.to_str().unwrap(),
        &[
            "setup",
            "--build-app",
            f.dir.join("Apps").to_str().unwrap(),
            "--json",
        ],
        "",
    );
    assert!(ok, "{out} {err}");
    let original = f.dir.join("Apps/Cito.app");
    check_receipt(&out, &original);
    assert!(f.exited(old_daemon));
    let check_generation = |f: &Fixture, app: &std::path::Path, old_pid: u32| {
        let (status, health) = http(f.port, "/health", None);
        assert_eq!(status, 200, "{health}");
        assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(health["stateDir"], json!(f.state));
        let pid = u32::try_from(health["pid"].as_u64().unwrap()).unwrap();
        assert_ne!(pid, old_pid);
        let helpers = app.join("Contents/Helpers").canonicalize().unwrap();
        let (ok, path, err) = f.command("/bin/ps", &["-p", &pid.to_string(), "-o", "comm="], "");
        assert!(ok, "{err}");
        assert_eq!(
            std::fs::canonicalize(path.trim()).unwrap(),
            helpers.join("cito-native")
        );
        wait(|| {
            let (_, children, _) = f.command(
                "/usr/bin/pgrep",
                &["-P", &pid.to_string(), "-x", "cito-ui"],
                "",
            );
            children.lines().any(|child| {
                let (_, path, _) = f.command("/bin/ps", &["-p", child, "-o", "comm="], "");
                std::fs::canonicalize(path.trim())
                    .is_ok_and(|path| path == helpers.join("Cito.app/Contents/MacOS/cito-ui"))
            })
        });
        pid
    };
    let original_pid = check_generation(&f, &original, f.pid(old_daemon));
    f.tool(
        "cito_send",
        json!({"hub":"local","to":"@self","message":"Review before upgrade"}),
        caller,
    );
    wait(|| f.snapshot()["activity_unread_count"] == 1);
    let client = f.spawn(
        original
            .join("Contents/Helpers/cito-native")
            .to_str()
            .unwrap(),
        &["mcp-stdio"],
        &[],
    );
    f.send(
        client,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    );
    wait(|| {
        f.frames(client)
            .iter()
            .any(|r| r["id"] == 1 && r["result"].is_object())
    });
    let moved = f.dir.join("Relocated/Cito.app");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(original, &moved).unwrap();
    f.env.remove("CITO_BUILTIN_PLUGINS_DIR");
    let app = moved.as_path();
    // The relocated bundle owns the plugin source. A package-only resource
    // must survive; retired destination files outside that source must not.
    let bundled = app.join("Contents/Resources/plugins/pi/packaged-only");
    fs::write(&bundled, "relocated source").unwrap();
    let obsolete = app.join("Contents/Resources/obsolete");
    fs::write(&obsolete, "retired bundle file").unwrap();
    // Seal this fixture generation after adding its package-specific resources.
    let (ok, out, err) = f.command(
        "/usr/bin/codesign",
        &["--force", "--sign", "-", app.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out} {err}");
    let obsolete_plugin = f.state.join("runtime/plugins/pi/obsolete");
    fs::write(&obsolete_plugin, "retired staged file").unwrap();
    let rebuild = |app: &Path, old_pid| {
        let (ok, out, err) = f.command(
            app.join("Contents/Helpers/cito-native").to_str().unwrap(),
            &["setup", "--build-app", app.to_str().unwrap(), "--json"],
            "",
        );
        assert!(ok, "In-place app rebuild failed: {out} {err}");
        check_receipt(&out, app);
        wait(|| !cito_native::support::alive(old_pid));
        check_generation(&f, app, old_pid)
    };
    let moved_pid = rebuild(app, original_pid);
    let snapshot = f.snapshot();
    assert_eq!(snapshot["activity_unread_count"], 1);
    assert_eq!(snapshot["composer_reconcile_only"], true);
    assert_eq!(snapshot["activity_bulk"]["version"], 1);
    assert!(snapshot["activity_bulk"]["mark_read_snapshot"].is_string());
    // A legacy companion can still use its old bulk request, without a protected token.
    f.action_ok(json!({"op":"ack_signals","hub":"local","ack_all":true}));
    let snapshot = f.snapshot();
    assert_eq!(snapshot["activity_unread_count"], 0);
    assert_eq!(snapshot["activity_total"], 1);
    assert!(snapshot["activity_bulk"]["mark_read_snapshot"].is_null());
    f.send(
        client,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    );
    wait(|| {
        f.frames(client)
            .iter()
            .any(|r| r["id"] == 2 && r["result"]["tools"].is_array())
    });
    f.eof(client);
    wait(|| f.exited(client));
    let launcher = app.join("Contents/MacOS/Cito");
    for args in [&[][..], &["-psn_0_123"][..]] {
        let (ok, out, err) = f.command(launcher.to_str().unwrap(), args, "");
        assert!(ok, "App reopen failed: {out} {err}");
        assert_eq!(http(f.port, "/health", None).1["pid"], moved_pid);
    }
    assert!(!obsolete.exists());
    assert!(!obsolete_plugin.exists());
    assert_eq!(fs::read(&bundled).unwrap(), b"relocated source");
    assert_eq!(
        fs::read(f.state.join("runtime/plugins/pi/packaged-only")).unwrap(),
        b"relocated source"
    );
    assert!(!fs::read_dir(app.parent().unwrap())
        .unwrap()
        .any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".Cito-")));
    // Keep stdin open until the relocated helper processes its main-run-loop frames.
    let ui = app.join("Contents/Helpers/Cito.app/Contents");
    let (ok, plist, err) = f.command(
        "/usr/bin/plutil",
        &[
            "-convert",
            "json",
            "-o",
            "-",
            ui.join("Info.plist").to_str().unwrap(),
        ],
        "",
    );
    assert!(ok, "{err}");
    let plist: Value = serde_json::from_str(&plist).unwrap();
    assert_eq!(plist["CFBundleName"], "Cito");
    assert_eq!(plist["CFBundleDisplayName"], "Cito");
    assert_eq!(plist["CFBundleExecutable"], "cito-ui");
    assert_eq!(plist["CFBundlePackageType"], "APPL");
    assert_eq!(
        plist["CFBundleShortVersionString"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(plist["CFBundleIconFile"], "AppIcon");
    assert_eq!(
        fs::read(ui.join("Resources/AppIcon.icns")).unwrap(),
        fs::read(app.join("Contents/Resources/AppIcon.icns")).unwrap()
    );
    let binary = ui.join("MacOS/cito-ui");
    let bytes = fs::read(&binary).unwrap();
    for excluded in [
        "HeadlessOracle",
        "CITO_UI_HEADLESS",
        "CITO_UI_RECEIPT_TIMEOUT",
        "CITO_UI_TEST_COMMANDS_FD",
    ] {
        assert!(
            !bytes
                .windows(excluded.len())
                .any(|w| w == excluded.as_bytes()),
            "{excluded}"
        );
    }
    let helper = f.spawn(binary.to_str().unwrap(), &["--daemon-stdio"], &[]);
    // Use the daemon snapshot with the update fields of a standalone offer.
    let mut state = snapshot;
    assert_eq!(state["op"], "state");
    state["update"]["install_ownership"] = json!("standalone_managed");
    state["update"]["progress"] = json!("staged");
    for request in ["before", "after"] {
        state["update"]["restart_request"] = json!(request);
        f.send(helper, state.clone());
        wait(|| {
            assert!(!f.exited(helper), "{}", f.output(helper, true));
            f.frames_for(helper, "confirm_staged_restart").any(|frame| {
                frame["request_id"] == request
                    && frame["restart_request"] == request
                    && frame["confirm"] == true
            })
        });
    }
    assert!(!f.exited(helper), "{}", f.output(helper, true));
    f.eof(helper);
    assert!(f
        .wait_for_exit(helper, std::time::Duration::from_secs(5))
        .success());
    assert_eq!(f.frames_for(helper, "quit").count(), 0);
    let diagnostics = f.output(helper, true);
    assert!(
        !diagnostics.contains("Invalid daemon frame"),
        "{diagnostics}"
    );
    for (source, manifest) in bundled_manifests(&root().join("plugins")) {
        for plugins in [
            app.join("Contents/Resources/plugins"),
            f.state.join("runtime/plugins"),
        ] {
            let dest = plugins.join(source.file_name().unwrap());
            assert_eq!(
                fs::read(dest.join("plugin.json")).unwrap(),
                fs::read(source.join("plugin.json")).unwrap()
            );
            let icon = source.join("icon.png");
            if icon.is_file() {
                assert_eq!(
                    fs::read(dest.join("icon.png")).unwrap(),
                    fs::read(icon).unwrap()
                );
            } else {
                assert!(!dest.join("icon.png").exists());
            }
            let command = dest.join(manifest["command"][0].as_str().unwrap());
            let (ok, out, err) = f.command(
                "/usr/bin/codesign",
                &["--verify", "--strict", command.to_str().unwrap()],
                "",
            );
            assert!(ok, "{command:?}: {out} {err}");
        }
    }
    let cask_bin = f.dir.join("cask-bin");
    fs::create_dir_all(&cask_bin).unwrap();
    for name in ["cito", "cito-mcp"] {
        std::os::unix::fs::symlink(app.join("Contents/MacOS/Cito"), cask_bin.join(name)).unwrap();
    }
    for path in [
        app.join("Contents/MacOS/Cito"),
        f.state.join("bin/cito"),
        cask_bin.join("cito"),
        cask_bin.join("cito-mcp"),
    ] {
        let (ok, out, err) = f.command(path.to_str().unwrap(), &["--version"], "");
        assert!(ok, "{err}");
        assert_eq!(out, format!("cito v{}\n", env!("CARGO_PKG_VERSION")));
    }
    // A relative hop must retain the original command name for MCP dispatch.
    let relative = cask_bin.join("relative-target");
    std::os::unix::fs::symlink(app.join("Contents/MacOS/Cito"), &relative).unwrap();
    let initialize = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"cask-symlink\",\"version\":\"1.0\"}}}\n";
    let (ok, out, err) = f.command(cask_bin.join("cito-mcp").to_str().unwrap(), &[], initialize);
    assert!(ok, "{out} {err}");
    let response: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(response["id"], 1);
    assert_eq!(
        response["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    fs::remove_file(cask_bin.join("cito-mcp")).unwrap();
    std::os::unix::fs::symlink("relative-target", cask_bin.join("cito-mcp")).unwrap();
    let (ok, out, err) = f.command(cask_bin.join("cito-mcp").to_str().unwrap(), &[], initialize);
    assert!(ok, "{out} {err}");
    let response: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(
        response["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert!(
        f.command(
            "/usr/bin/codesign",
            &["--verify", "--deep", "--strict", app.to_str().unwrap()],
            ""
        )
        .0
    );
    assert_eq!(
        fs::read(app.join("Contents/Resources/AppIcon.icns")).unwrap(),
        fs::read(root().join("bin/AppIcon.icns")).unwrap()
    );
    let settings: Value = read_json(f.home.join(".claude/settings.json"));
    let command = settings["hooks"]["Stop"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    let hook = f.state.join("runtime/plugins/claude/bin/cito-claude-hook");
    assert!(command.ends_with(hook.to_str().unwrap()), "{command}");
    let script = format!("unset CITO_STATE_DIR CITO_CONFIG_PATH; {command}");
    let (ok, out, err) = f.command(
        "/bin/sh",
        &["-c", &script],
        "{\"hook_event_name\":\"Stop\"}\n",
    );
    assert!(ok, "{err}");
    assert_eq!(out, "{}\n");
    let personal = app.with_file_name("Personal.app");
    fs::rename(app, &personal).unwrap();
    let personal_pid = rebuild(&personal, moved_pid);
    // Bundle handover launched this daemon outside the fixture's child list.
    // Wait for it to finish shutting down before teardown removes its home.
    f.action_ok(json!({"op":"quit"}));
    wait(|| unsafe { libc::kill(personal_pid as libc::pid_t, 0) } == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH));
}
#[cfg(target_os = "macos")]
#[test]
fn bundle_build_preserves_homebrew_and_restores_displaced_app_on_shim_failure() {
    use std::os::unix::fs::{symlink, MetadataExt};
    let mut f = Fixture::new(json!({}));
    let app = f.dir.join("Applications/Cito.app");
    let args = ["setup", "--build-app", app.to_str().unwrap(), "--json"];
    let (ok, out, err) = f.command(NATIVE, &args, "");
    assert!(ok, "{out} {err}");
    let original = app.metadata().unwrap().ino();
    let prefix = f.dir.join("package-manager");
    let cellar = f.dir.join("package-store");
    let cask = cellar.join("cito/1.2.3");
    fs::create_dir(&prefix).unwrap();
    fs::create_dir_all(&cask).unwrap();
    symlink(&cellar, prefix.join("Caskroom")).unwrap();
    symlink(&app, cask.join("Cito.app")).unwrap();
    f.env
        .insert("HOMEBREW_PREFIX".into(), prefix.display().to_string());
    let (ok, out, err) = f.command(NATIVE, &args, "");
    assert!(!ok && err.contains("Homebrew owns"), "{out} {err}");
    assert_eq!(app.metadata().unwrap().ino(), original);
    f.env.remove("HOMEBREW_PREFIX");

    let bin = f.state.join("bin");
    fs::rename(&bin, f.state.join("saved-shims")).unwrap();
    fs::write(&bin, "do not replace").unwrap();
    let (ok, out, err) = f.command(NATIVE, &args, "");
    assert!(!ok && err.contains("CLI shim update failed"), "{out} {err}");
    assert_eq!(app.metadata().unwrap().ino(), original);
    assert_eq!(fs::read_to_string(&bin).unwrap(), "do not replace");
    assert_eq!(fs::read_dir(app.parent().unwrap()).unwrap().count(), 1);
}

// The fixture owns only the consent decision and the system Applications root.
// The source launcher, filesystem, signer, process handoff and daemon are real.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "invoked by the relocation fixture in its own profile"]
fn relocation_consent_worker() {
    use std::os::fd::AsRawFd;
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let source = home.join("Downloads/Cito.app");
    let descriptor = fs::File::open(source.join("Contents/Info.plist")).unwrap();
    // Model a Finder launcher that did not set close-on-exec on a source file.
    assert_eq!(
        unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
    std::env::set_current_dir(&source).unwrap();
    let mut expected = String::new();
    std::io::stdin().read_line(&mut expected).unwrap();
    let alerts = std::cell::RefCell::new(Vec::new());
    let expected = expected.trim();
    let result = cito_native::setup::handle_bundle_launch(
        &source,
        &home.join("Applications"),
        |mode, detail, _| {
            if expected == "health" && mode == "error" {
                assert!(
                    detail.contains("Installed daemon health could not be confirmed"),
                    "{detail}"
                );
            }
            if expected == "launcher" && mode == "error" {
                assert!(detail.contains("Installed launcher failed"), "{detail}");
            }
            if mode == "error" && matches!(expected, "health" | "launcher") {
                eprintln!("{detail}");
            }
            if let Some(pid) = expected.strip_prefix("peer ").filter(|_| mode == "error") {
                assert!(
                    detail.contains("Other Cito profiles") && detail.contains(pid),
                    "{detail}"
                );
            }
            assert_ne!(
                expected, "contended",
                "Contended launch attempted a modal {mode} alert"
            );
            alerts.borrow_mut().push(mode.to_owned());
            match mode {
                "writable" => Ok("move".into()),
                "error" => Ok("quit".into()),
                other => panic!("Unexpected alert: {other}"),
            }
        },
    );
    match expected {
        expected if expected.starts_with("peer ") || matches!(expected, "health" | "launcher") => {
            assert_eq!(alerts.into_inner(), ["writable", "error"]);
            assert!(result.is_err(), "{result:?}");
        }
        "contended" => {
            assert!(alerts.into_inner().is_empty());
            assert_eq!(result, Ok(true));
        }
        "success" => {
            assert_eq!(alerts.into_inner(), ["writable"]);
            assert_eq!(result, Ok(true));
        }
        notice => {
            assert_eq!(alerts.into_inner(), ["writable", notice]);
            assert!(result.is_err(), "{result:?}");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn finder_setup_relocation_hands_off_only_to_the_installed_bundle() {
    use std::os::unix::fs::MetadataExt;
    let _desktop = desktop_serial();
    let _desktop_process = desktop_process_lock();
    let mut f = Fixture::new(json!({}));
    let source = f.home.join("Downloads/Cito.app");
    let installed = f.home.join("Applications/Cito.app");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--build-app", source.to_str().unwrap(), "--json"],
        "",
    );
    assert!(ok, "{out} {err}");
    let source = source.canonicalize().unwrap();
    let inherited_ino = fs::metadata(source.join("Contents/Info.plist"))
        .unwrap()
        .ino();
    let launcher = source.join("Contents/MacOS/Cito");
    f.env.insert("CITO_DISABLE_UI".into(), "0".into());
    for (key, path) in [
        ("CITO_UI_BINARY", "Contents/Helpers/cito-ui"),
        ("CITO_BUILTIN_PLUGINS_DIR", "Contents/Resources/plugins"),
    ] {
        f.env
            .insert(key.into(), source.join(path).display().to_string());
    }
    let consent = |f: &Fixture, expect: &str| {
        let (ok, out, err) = f.command(
            std::env::current_exe().unwrap().to_str().unwrap(),
            &[
                "--ignored",
                "--exact",
                "distribution::relocation_consent_worker",
                "--nocapture",
            ],
            expect,
        );
        assert!(ok, "{out} {err}");
        assert!(fs::read_dir(installed.parent().unwrap())
            .unwrap()
            .all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".Cito-")));
    };
    // A second Finder launch must signal the existing owner without opening
    // a modal, publishing shims or starting a daemon. The injected alert
    // fails immediately if the real relocation handler tries to open one.
    let shim = f.state.join("bin/cito-mcp");
    fs::remove_file(&shim).unwrap();
    let lock_path = f.state.join("runtime/relocate.lock");
    let prompt = cito_native::support::FileLock::acquire(&lock_path).unwrap();
    let lock = lock_path.metadata().unwrap();
    let topic = format!(
        "user.uid.{}.cito.relocation.{}.{}",
        lock.uid(),
        lock.dev(),
        lock.ino()
    );
    // Register before the Finder launch. Setting state on the same token gives
    // the test a readiness barrier without displaying an AppKit window.
    let observer = f.spawn(
        "/usr/bin/notifyutil",
        &["-1", &topic, "-s", &topic, "1"],
        &[],
    );
    wait(|| {
        f.command("/usr/bin/notifyutil", &["-g", &topic], "")
            .1
            .trim()
            == format!("{topic} 1")
    });
    consent(&f, "contended\n");
    assert!(!shim.exists());
    assert!(!installed.exists());
    wait(|| f.exited(observer) && f.output(observer, false).lines().any(|line| line == topic));
    assert!(std::net::TcpStream::connect(("127.0.0.1", f.port)).is_err());
    drop(prompt);
    // A previous Open Without Moving may have left a source daemon. The normal
    // headless entry starts that real daemon without displaying an AppKit window.
    f.env.insert("CITO_UI_HEADLESS".into(), "1".into());
    let (ok, out, err) = f.command(launcher.to_str().unwrap(), &[], "");
    assert!(ok, "{out} {err}");
    // Bad signed resources must not stop the source daemon or publish a candidate.
    let initial_pid = http(f.port, "/health", None).1["pid"].clone();
    let icon = source.join("Contents/Resources/AppIcon.icns");
    let original = fs::read(&icon).unwrap();
    fs::write(&icon, "damaged").unwrap();
    consent(&f, "error\n");
    assert_eq!(http(f.port, "/health", None).1["pid"], initial_pid);
    assert!(!installed.exists());
    fs::write(&icon, original).unwrap();
    // This profile fails admission in the installed launcher after publication.
    let user = f
        .env
        .insert("CITO_USER".into(), "invalid user".into())
        .unwrap();
    consent(&f, "error\n");
    assert!(source.is_dir() && !installed.exists());
    // Repeat with a displaced, verified bundle. It must retain the same inode
    // both when a second profile is live and when the replacement fails.
    let (ok, out, err) = f.command(
        "/usr/bin/ditto",
        &[source.to_str().unwrap(), installed.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out} {err}");
    let original_installed = installed.metadata().unwrap().ino();
    let peer = Fixture::new(json!({}));
    let peer_daemon = peer.spawn(
        installed
            .join("Contents/Helpers/cito-native")
            .to_str()
            .unwrap(),
        &["daemon"],
        &[],
    );
    wait(|| {
        assert!(
            !peer.exited(peer_daemon),
            "{}",
            peer.output(peer_daemon, true)
        );
        try_http(peer.port, "/health", None)
            .is_ok_and(|(_, health)| health["pid"] == peer.pid(peer_daemon))
    });
    consent(&f, &format!("peer {}\n", peer.pid(peer_daemon)));
    assert_eq!(
        http(peer.port, "/health", None).1["pid"],
        peer.pid(peer_daemon)
    );
    assert_eq!(installed.metadata().unwrap().ino(), original_installed);
    peer.action_ok(json!({"op":"quit"}));
    assert!(peer
        .wait_for_exit(peer_daemon, std::time::Duration::from_secs(5))
        .success());
    consent(&f, "error\n");
    assert_eq!(installed.metadata().unwrap().ino(), original_installed);
    assert!(source.is_dir());
    f.env.insert("CITO_USER".into(), user);
    // A launcher that exits successfully without producing a healthy daemon
    // is a separate post-publish failure and must restore the same bundle.
    let launcher_bytes = fs::read(&launcher).unwrap();
    for (bytes, fail) in [
        (&b"#!/bin/sh\nexit 0\n"[..], true),
        (launcher_bytes.as_slice(), false),
    ] {
        fs::write(&launcher, bytes).unwrap();
        let (ok, out, err) = f.command(
            "/usr/bin/codesign",
            &["--force", "--sign", "-", source.to_str().unwrap()],
            "",
        );
        assert!(ok, "{out} {err}");
        if fail {
            consent(&f, "health\n");
            assert_eq!(installed.metadata().unwrap().ino(), original_installed);
            assert!(source.is_dir());
        }
    }
    let (ok, out, err) = f.command(launcher.to_str().unwrap(), &[], "");
    assert!(ok, "{out} {err}");
    let old_pid = http(f.port, "/health", None).1["pid"].clone();
    assert!(fs::read_to_string(f.state.join("bin/cito-mcp"))
        .unwrap()
        .contains(source.to_str().unwrap()));
    // The detached launcher starts at /, but both user search variables
    // must retain their original meaning from the Finder worker's cwd.
    for (root, id) in [
        ("path plugins", "local-path"),
        ("dir plugins", "local-dir"),
        ("extra", "local-extra"),
    ] {
        let dir = source.parent().unwrap().join(root).join(id);
        fs::create_dir_all(&dir).unwrap();
        script(&dir.join("inspect"), "#!/bin/sh\nprintf '%s\\n' '{\"ok\":true,\"installed\":true,\"configured\":false,\"paths\":[]}'\n");
        fs::write(
            dir.join("plugin.json"),
            json!({"id":id,"kind":"agent-harness","displayName":id,"command":["./inspect"]})
                .to_string(),
        )
        .unwrap();
    }
    f.env.insert(
        "CITO_PLUGIN_PATH".into(),
        " ../path plugins : : ~/Downloads/extra ".into(),
    );
    f.env
        .insert("CITO_PLUGIN_DIR".into(), "../dir plugins".into());
    consent(&f, "success\n");
    let installed = installed.canonicalize().unwrap();
    let snapshot = f.snapshot();
    let apps = snapshot["settings"]["apps"].as_array().unwrap();
    for id in ["local-path", "local-dir", "local-extra"] {
        assert!(apps.iter().any(|app| app["id"] == id), "{id}: {apps:?}");
    }
    assert!(!source.exists());
    let shim = f.state.join("bin/cito-mcp");
    let body = fs::read_to_string(&shim).unwrap();
    assert!(
        !body.contains(source.to_str().unwrap())
            && body.contains(
                installed
                    .join("Contents/Helpers/cito-native")
                    .to_str()
                    .unwrap()
            ),
        "{body}"
    );
    assert!(f.command(shim.to_str().unwrap(), &["--version"], "").0);
    let health = http(f.port, "/health", None).1;
    assert_eq!(health["stateDir"], json!(f.state));
    assert_ne!(old_pid, health["pid"]);
    let pid = health["pid"].to_string();
    let (ok, children, err) = f.command("/usr/bin/pgrep", &["-P", &pid, "-x", "cito-ui"], "");
    assert!(ok, "{err}");
    for (pid, exe) in [
        (&pid[..], "Contents/Helpers/cito-native"),
        (
            children.trim(),
            "Contents/Helpers/Cito.app/Contents/MacOS/cito-ui",
        ),
    ] {
        let (ok, actual, err) = f.command("/bin/ps", &["-p", pid, "-o", "comm="], "");
        assert!(ok, "{err}");
        assert_eq!(Path::new(actual.trim()), installed.join(exe));
        let (ok, files, err) = f.command("/usr/sbin/lsof", &["-nP", "-p", pid, "-Ffin"], "");
        assert!(
            ok && files.contains(installed.to_str().unwrap()),
            "{files} {err}"
        );
        assert!(
            !files.contains(source.to_str().unwrap())
                && !files
                    .lines()
                    .any(|line| line == format!("i{inherited_ino}")),
            "{files}"
        );
    }
    assert_eq!(
        f.daemon_client()
            .http("/control", &json!({"op":"reopen_ui"})),
        (200, json!({"ok":true}))
    );
}

#[cfg(target_os = "macos")]
#[test]
fn finder_relocation_settles_failed_live_replacement_before_restoring_bundle() {
    use cito_native::support::{process_instance_matches, FileLock};
    use std::os::unix::fs::MetadataExt;
    let _desktop = desktop_serial();
    let _desktop_process = desktop_process_lock();
    let mut f = Fixture::new(json!({}));
    f.env.insert("CITO_DISABLE_UI".into(), "0".into());
    let source = f.home.join("Downloads/Cito.app");
    let installed = f.home.join("Applications/Cito.app");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    let (ok, out, err) = f.command(
        NATIVE,
        &["setup", "--build-app", source.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out} {err}");
    let launcher = source.join("Contents/MacOS/Cito");
    fs::rename(&launcher, source.join("Contents/Resources/Cito-real")).unwrap();
    // Run the real installed launcher end-to-end, then control only its exit
    // status and the observation window before it returns to Finder relocation.
    script(
        &launcher,
        r#"#!/bin/sh
set -eu
wait_for_file() {
    for i in $(/usr/bin/seq 400); do
        if [ -f "$1" ]; then return; fi
        /bin/sleep 0.025
    done
    exit 99
}
: > "$HOME/published"
wait_for_file "$HOME/start"
"${0%/*}/../Resources/Cito-real" "$@"
: > "$HOME/admitted"
wait_for_file "$HOME/finish"
exit "$(/bin/cat "$HOME/finish")"
"#,
    );
    let (ok, out, err) = f.command(
        "/usr/bin/codesign",
        &["--force", "--sign", "-", source.to_str().unwrap()],
        "",
    );
    assert!(ok, "{out} {err}");
    for (failure, present, concurrent) in [
        ("health", true, false),
        ("launcher", false, false),
        ("launcher", true, true),
    ] {
        if present {
            let (ok, out, err) = f.command(
                "/usr/bin/ditto",
                &[source.to_str().unwrap(), installed.to_str().unwrap()],
                "",
            );
            assert!(ok, "{out} {err}");
        }
        let inode = || installed.metadata().ok().map(|meta| meta.ino());
        let original = inode();
        let worker = f.spawn(
            std::env::current_exe().unwrap().to_str().unwrap(),
            &[
                "--ignored",
                "--exact",
                "distribution::relocation_consent_worker",
                "--nocapture",
            ],
            &[],
        );
        f.send_raw(worker, format!("{failure}\n").as_bytes());
        let published = f.home.join("published");
        let start_gate = f.home.join("start");
        let admitted = f.home.join("admitted");
        let finish = f.home.join("finish");
        let concurrent = concurrent.then(|| {
            wait(|| {
                assert!(!f.exited(worker), "{}", f.output(worker, true));
                published.exists()
            });
            assert_ne!(inode(), original);
            // Exactly the same profile and published executable, but not a
            // daemon spawned by this relocation. The installed launcher reuses it.
            let peer = f.spawn(
                installed
                    .join("Contents/Helpers/cito-native")
                    .to_str()
                    .unwrap(),
                &["daemon"],
                &[],
            );
            wait(|| {
                assert!(!f.exited(peer), "{}", f.output(peer, true));
                try_http(f.port, "/health", None)
                    .is_ok_and(|(_, health)| health["pid"] == f.pid(peer))
            });
            peer
        });
        fs::File::create(&start_gate).unwrap();
        wait(|| {
            assert!(!f.exited(worker), "{}", f.output(worker, true));
            admitted.exists()
        });
        let (status, health) = http(f.port, "/health", None);
        assert_eq!(status, 200);
        assert_eq!(health["stateDir"], json!(f.state));
        assert_ne!(inode(), original);
        let pid = u32::try_from(health["pid"].as_u64().unwrap()).unwrap();
        let start = health["startIdentity"].as_str().unwrap();
        let owner = f.state.join("daemon.lock");
        assert!(FileLock::try_acquire_exclusive(&owner).unwrap().is_none());
        assert_eq!(f.rows("SELECT pid FROM daemon_owner"), [json!({"pid":pid})]);
        let db = f.db("state.sqlite");
        db.execute(
            "CREATE TABLE IF NOT EXISTS fixture_writes (writer INTEGER PRIMARY KEY)",
            &[],
        )
        .unwrap();
        db.execute("INSERT INTO fixture_writes VALUES (?)", &[json!(pid)])
            .unwrap();
        drop(db);
        if failure == "health" {
            assert!(process_instance_matches(pid, start));
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGSTOP) }, 0);
            let elapsed = std::time::Instant::now();
            // Publish the gate atomically so the waiting launcher sees a full code.
            cito_native::support::atomic_write(&finish, b"0").unwrap();
            let unavailable = ureq::AgentBuilder::new()
                .timeout(std::time::Duration::from_millis(100))
                .build()
                .get(&format!("http://127.0.0.1:{}/health", f.port))
                .call()
                .is_err();
            // Keep the process stopped across the final health probe (500 ms).
            // Resume within the graceful shutdown bound, even on the failing baseline.
            std::thread::sleep(
                std::time::Duration::from_millis(1250).saturating_sub(elapsed.elapsed()),
            );
            assert!(process_instance_matches(pid, start));
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGCONT) }, 0);
            assert!(unavailable);
        } else {
            cito_native::support::atomic_write(&finish, b"41").unwrap();
        }
        let status = f.wait_for_exit(worker, std::time::Duration::from_secs(10));
        let diagnostic = f.output(worker, true);
        assert!(status.success(), "{diagnostic}");
        let stages: Vec<_> = fs::read_dir(installed.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".Cito-")
            })
            .collect();
        assert!(source.is_dir());
        assert_eq!(f.rows("PRAGMA user_version"), [json!({"user_version":8})]);
        assert_eq!(
            f.db("state.sqlite")
                .query(
                    "SELECT writer FROM fixture_writes WHERE writer=?",
                    &[json!(pid)]
                )
                .unwrap(),
            [json!({"writer":pid})]
        );
        if let Some(peer) = concurrent {
            assert!(
                diagnostic.contains("Other Cito profiles") && diagnostic.contains(&pid.to_string()),
                "{diagnostic}"
            );
            assert_eq!(http(f.port, "/health", None).1, health);
            assert_ne!(inode(), original);
            assert_eq!(stages.len(), 1);
            assert_eq!(
                Some(stages[0].join("Cito.app").metadata().unwrap().ino()),
                original
            );
            eprintln!("Concurrent owner {pid} still healthy; original inode {original:?} retained");
            f.action_ok(json!({"op":"quit"}));
            assert!(f
                .wait_for_exit(peer, std::time::Duration::from_secs(5))
                .success());
        } else {
            assert_eq!(inode(), original, "{failure}: {diagnostic}");
            assert!(
                !process_instance_matches(pid, start),
                "{failure}: {diagnostic}"
            );
            assert!(stages.is_empty(), "{stages:?}");
            eprintln!("{failure}: replacement {pid} settled; restored inode {original:?} (None means vacancy)");
        }
        assert!(FileLock::try_acquire_exclusive(&owner).unwrap().is_some());
        for marker in [published, start_gate, admitted, finish] {
            fs::remove_file(marker).unwrap();
        }
        if present {
            fs::remove_dir_all(&installed).unwrap();
        }
    }
}

#[test]
fn website_diagram_is_accessible_and_png_assets_decode() {
    #[cfg(target_os = "macos")]
    let f = Fixture::new(json!({}));
    let site = root().join("site");
    let architecture = fs::read_to_string(site.join("docs/architecture.html")).unwrap();
    assert!(architecture.contains("src=\"../assets/art/architecture-topology.svg\""));
    let diagram = fs::read_to_string(site.join("assets/art/architecture-topology.svg")).unwrap();
    for attribute in [
        "viewBox=\"0 0 960 420\"",
        "width=\"960\"",
        "height=\"420\"",
        "aria-labelledby=\"title desc\"",
    ] {
        assert!(
            diagram.contains(attribute),
            "Missing SVG image contract: {attribute}"
        );
    }
    assert!(architecture
        .contains("href=\"../assets/art/architecture-topology.svg\">Open full diagram&nbsp;↗</a>"));
    for (path, width, height) in [
        ("apple-touch-icon.png", 180, 180),
        ("assets/og-card.png", 1200, 630),
        ("assets/screenshots/menu-dark.png", 772, 668),
        ("assets/screenshots/directory-dark.png", 1520, 1084),
        ("assets/screenshots/activity-dark.png", 1680, 1244),
        ("assets/screenshots/settings-apps-dark.png", 1600, 1264),
        ("assets/screenshots/settings-channels-dark.png", 1600, 1264),
        ("assets/screenshots/settings-hubs-dark.png", 1600, 1264),
    ] {
        let bytes = fs::read(site.join(path)).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), width);
        assert_eq!(
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
            height
        );
        if path == "assets/og-card.png" {
            assert_eq!(bytes[25], 6, "Social card must be RGBA");
        }
        // Decode the pixel payload, not just the PNG metadata, through the native codec.
        #[cfg(target_os = "macos")]
        {
            let decoded = f.dir.join("decoded.bmp");
            let (ok, out, err) = f.command(
                "/usr/bin/sips",
                &[
                    "-s",
                    "format",
                    "bmp",
                    site.join(path).to_str().unwrap(),
                    "--out",
                    decoded.to_str().unwrap(),
                ],
                "",
            );
            assert!(ok, "{path}: {out}\n{err}");
            let bitmap = fs::read(&decoded).unwrap();
            assert_eq!(&bitmap[..2], b"BM", "{path}");
            assert_eq!(
                u32::from_le_bytes(bitmap[18..22].try_into().unwrap()),
                width
            );
            assert_eq!(
                i32::from_le_bytes(bitmap[22..26].try_into().unwrap()).unsigned_abs(),
                height
            );
            assert!(bitmap.len() >= (width * height * 3) as usize, "{path}");
            fs::remove_file(decoded).unwrap();
        }
    }
    assert!(site.join(".nojekyll").exists());
    assert!(!site.join("CNAME").exists());
}
fn luminance(hex: &str) -> f64 {
    let channels: Vec<_> = (0..6)
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f64 / 255.)
        .map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
        .collect();
    0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]
}
#[test]
fn brand_svg_self_backing_and_foreground_contrast_on_both_readme_themes() {
    let f = Fixture::new(json!({}));
    let r = root();
    for path in [
        "site/assets/brand/cito-mark.svg",
        "site/assets/brand/cito-logo-dark.svg",
        "site/assets/brand/cito-logo-light.svg",
        "site/favicon.svg",
    ] {
        let svg = fs::read_to_string(r.join(path)).unwrap();
        let (ok, out, err) = f.command(
            "python3",
            &[
                "-c",
                r#"
import sys, xml.etree.ElementTree as ET
svg = ET.parse(sys.stdin).getroot()
for tag, attr in [('rect', 'fill'), ('circle', 'fill'), ('path', 'stroke')]:
    for element in svg.iter('{http://www.w3.org/2000/svg}' + tag):
        print(element.attrib[attr])
"#,
            ],
            &svg,
        );
        assert!(ok, "{path}: {err}");
        let colors: Vec<_> = out
            .lines()
            .map(|color| {
                let hex = color.strip_prefix('#').unwrap();
                assert_eq!(hex.len(), 6, "{path}: {color}");
                luminance(hex)
            })
            .collect();
        assert_eq!(
            colors.len(),
            4,
            "{path}: expected backing, dot and two arcs"
        );
        let backing = colors[0];
        for &fg in &colors[1..] {
            assert!(
                (fg.max(backing) + 0.05) / (fg.min(backing) + 0.05) > 4.5,
                "{path}: {out}"
            );
        }
        assert!(svg.contains("cx=\"8\" cy=\"9\" r=\"1.65\""));
        assert!(svg.contains("M 12.09 5.32 A 5.50 5.50 0 1 0 12.09 12.68"));
    }
}
