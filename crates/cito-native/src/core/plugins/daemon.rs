use super::discovery::{same_path, stable_path};
use super::profile::{state_dir_from_env, NativeConfig};
use super::runtime::stdio_only_command;
use crate::core::http_client::{http_request, HttpDeadline, HTTP_TLS, RPC_BODY_LIMIT};
use crate::core::primitives::{parse_semver, CITO_VERSION};
use crate::support::{self, try_random_hex};
use serde_json::Value;
use std::env;
use std::fs;
#[cfg(test)]
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};

pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

#[cfg(test)]
pub fn read_http_response(stream: &mut impl Read) -> Result<HttpResponse, String> {
    daemon_response(crate::core::http_client::read_response(stream).map_err(|e| e.to_string())?)
}

fn daemon_response(
    response: crate::core::http_client::HttpResponse<impl std::io::Read>,
) -> Result<HttpResponse, String> {
    let status = response.status;
    let body = if status == 202 {
        String::new()
    } else {
        let bytes = response
            .read_body(RPC_BODY_LIMIT)
            .map_err(|e| e.to_string())?;
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok(HttpResponse { status, body })
}

pub const LOOPBACK_AUTH_HEADER: &str = "x-cito-daemon-secret";
pub(super) const LOOPBACK_SECRET_FILE: &str = "daemon.secret";

/// Publish a new generation after binding the listener under daemon.lock.
/// Clients never provision credentials and do not cache them across handover.
pub fn publish_loopback_secret(state_dir: &Path) -> Result<String, String> {
    let path = state_dir.join(LOOPBACK_SECRET_FILE);
    if path.is_symlink() {
        return Err("Daemon secret must not be a symlink".into());
    }
    let secret = try_random_hex(32)?;
    crate::support::atomic_write_with_mode(&path, secret.as_bytes(), Some(0o600))?;
    Ok(secret)
}

/// Absent only for pre-authentication daemon versions. Never follow a secret
/// symlink or send an unchecked file's contents as an HTTP header.
pub fn read_loopback_secret(state_dir: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(state_dir.join(LOOPBACK_SECRET_FILE))
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot open daemon secret: {e}")),
    };
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    // SAFETY: geteuid only reads process credentials.
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
    {
        return Err("Unsafe daemon secret ownership or permissions".into());
    }
    let mut secret = String::new();
    file.take(65)
        .read_to_string(&mut secret)
        .map_err(|_| "Cannot read daemon secret")?;
    if secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid daemon secret".into());
    }
    Ok(Some(secret))
}

fn daemon_request(
    port: u16,
    path: &str,
    post: Option<(&Path, &str)>,
    deadline: HttpDeadline<'_>,
) -> Result<HttpResponse, String> {
    let url =
        url::Url::parse(&format!("http://127.0.0.1:{port}{path}")).map_err(|e| e.to_string())?;
    let mut headers = Vec::new();
    let secret;
    if let Some((state_dir, _)) = post {
        headers.extend([
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ]);
        secret = read_loopback_secret(state_dir)?;
        if let Some(value) = secret.as_deref() {
            headers.push((LOOPBACK_AUTH_HEADER, value));
        }
    }
    let response = http_request(
        &url,
        if post.is_some() { "POST" } else { "GET" },
        &headers,
        post.map(|(_, body)| body.as_bytes()),
        deadline,
        &HTTP_TLS,
    )
    .map_err(|e| e.to_string())?;
    let response = daemon_response(response)?;
    deadline.check().map_err(|e| e.to_string())?;
    Ok(response)
}

pub fn http_post_mcp(port: u16, body: &str, timeout: Duration) -> Result<HttpResponse, String> {
    http_post_json(port, "/mcp", body, timeout)
}

pub fn http_post_json(
    port: u16,
    path: &str,
    body: &str,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    post_json_for(port, &state_dir_from_env()?, path, body, timeout)
}

impl NativeConfig {
    /// Send a request using this profile's own credentials, independent of the
    /// invoking process environment. Port-only callers select the ambient profile.
    pub fn post_json(
        &self,
        path: &str,
        body: &str,
        timeout: Duration,
    ) -> Result<HttpResponse, String> {
        post_json_for(self.daemon_port, &self.state_dir, path, body, timeout)
    }

    pub fn post_mcp_cancellable(
        &self,
        body: &str,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<HttpResponse, String> {
        daemon_request(
            self.daemon_port,
            "/mcp",
            Some((&self.state_dir, body)),
            HttpDeadline {
                cancelled: Some(cancelled),
                ..HttpDeadline::uncancelled(Instant::now() + timeout)
            },
        )
    }
}

fn post_json_for(
    port: u16,
    state_dir: &Path,
    path: &str,
    body: &str,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    daemon_request(
        port,
        path,
        Some((state_dir, body)),
        HttpDeadline::uncancelled(Instant::now() + timeout),
    )
}

#[derive(Debug)]
pub struct DaemonHealth {
    pub pid: i32,
    pub version: Option<String>,
    start: Option<String>,
}

const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

pub fn probe_daemon_health(config: &NativeConfig) -> Option<DaemonHealth> {
    probe_daemon_health_until(config, Instant::now() + HEALTH_PROBE_TIMEOUT)
}

fn probe_daemon_health_until(config: &NativeConfig, deadline: Instant) -> Option<DaemonHealth> {
    let resp = daemon_request(
        config.daemon_port,
        "/health",
        None,
        HttpDeadline::uncancelled(deadline),
    )
    .ok()?;
    if resp.status != 200 {
        return None;
    }
    let val: Value = serde_json::from_str(&resp.body).ok()?;
    daemon_health_from_json(config, &val)
}

pub(super) fn daemon_health_from_json(config: &NativeConfig, val: &Value) -> Option<DaemonHealth> {
    let obj = val.as_object()?;
    if obj.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let state_dir = obj.get("stateDir").and_then(|v| v.as_str())?;
    if !same_path(Path::new(state_dir), &config.state_dir) {
        return None;
    }
    let pid = obj.get("pid").and_then(|v| v.as_i64())?;
    if pid <= 1 || pid > i32::MAX as i64 || pid == std::process::id() as i64 {
        return None;
    }
    let version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .map(String::from);
    Some(DaemonHealth {
        pid: pid as i32,
        version,
        start: match obj.get("startIdentity") {
            Some(value) => Some(value.as_str()?.to_owned()),
            None => support::process_start(pid as u32),
        },
    })
}

pub(in crate::core) const APP_BUNDLE_ID: &str = "one.tefx.cito";

// The bundle name is user-selected and survives an in-place exchange under staging.
#[cfg(target_os = "macos")]
pub(in crate::core) fn native_app_bundle(executable: &Path) -> Option<&Path> {
    executable.ancestors().nth(3).filter(|app| {
        app.extension().is_some_and(|ext| ext == "app")
            && executable.ends_with("Contents/Helpers/cito-native")
    })
}

/// A matching health response alone cannot authorize signaling an arbitrary PID.
pub fn verify_daemon_process(pid: i32) -> Result<(), String> {
    let pid = pid as u32;
    let started = support::process_start(pid).ok_or(INVALID_DAEMON_PROCESS)?;
    verify_daemon_instance(pid, &started, None)
}

const INVALID_DAEMON_PROCESS: &str = "Cannot verify daemon process ownership and executable";

pub(in crate::core) fn verify_daemon_instance(
    pid: u32,
    started: &str,
    _config: Option<&NativeConfig>,
) -> Result<(), String> {
    let invalid = INVALID_DAEMON_PROCESS;
    // Detached daemons need not descend from the caller's discovery root.
    if pid <= 1 || pid == std::process::id() || !support::same_user_process(pid) {
        return Err(invalid.into());
    }
    let executable = crate::support::process_executable_path(pid).ok_or(invalid)?;
    // Compare kernel paths on both sides: argv[0] and current_exe can retain aliases.
    // For another installation (including the displaced app), verify the signed
    // bundle identity and its nested helper seal. Local builds are ad-hoc signed.
    if crate::support::process_executable_path(std::process::id()).as_ref() != Some(&executable) {
        #[cfg(target_os = "macos")]
        {
            let app = native_app_bundle(&executable).ok_or(invalid)?;
            let verified = Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict", "-R"])
                .arg(format!("=identifier \"{APP_BUNDLE_ID}\""))
                .arg(app)
                .stderr(Stdio::null())
                .status();
            if !verified.is_ok_and(|status| status.success()) {
                return Err(invalid.into());
            }
        }
        #[cfg(target_os = "linux")]
        {
            if !executable
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    matches!(
                        name.strip_suffix(" (deleted)").unwrap_or(name),
                        "cito" | "cito-native"
                    )
                })
            {
                return Err(invalid.into());
            }
            if let Some(config) = _config {
                verify_linux_launch_profile(pid, &config.state_dir)?;
            }
        }
    }
    let command = crate::support::process_command(pid)?;
    let mut args = command.split_terminator('\0');
    let launcher = args.next().map(Path::new).and_then(Path::file_name);
    let daemon = match args.next() {
        Some("daemon") => true,
        None => launcher.is_some_and(|name| name == "Cito"),
        _ => false,
    };
    if !daemon
        || support::process_executable_path(pid).as_ref() != Some(&executable)
        || !support::process_instance_matches(pid, started)
    {
        return Err(invalid.into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_linux_launch_profile(pid: u32, state_dir: &Path) -> Result<(), String> {
    // An alternate Linux executable has no bundle seal. Also check its launch
    // profile independently of the JSON field; resolve paths in its context.
    let [profile, home] = support::process_launch_vars(pid, ["CITO_STATE_DIR", "HOME"])?;
    let profile = profile.as_deref().unwrap_or("~/.cito");
    let path = if profile == "~" || profile.starts_with("~/") {
        let home = home
            .as_deref()
            .filter(|home| Path::new(home).is_absolute())
            .ok_or("Cannot verify daemon home directory")?;
        support::expand_home_path(profile, Path::new(home))
    } else if profile.is_empty() {
        return Err("Cannot verify daemon state directory".into());
    } else if Path::new(profile).is_absolute() {
        profile.into()
    } else {
        Path::new(&support::process_cwd(pid)?).join(profile)
    };
    let canonical = fs::canonicalize(path).ok();
    if canonical.is_none() || canonical != fs::canonicalize(state_dir).ok() {
        return Err("Cannot verify daemon state directory".into());
    }
    Ok(())
}

pub fn stop_daemon(config: &NativeConfig, health: &DaemonHealth) -> Result<(), String> {
    let current = probe_daemon_health(config).ok_or("Daemon identity could not be revalidated")?;
    let started = health.start.as_deref().ok_or(INVALID_DAEMON_PROCESS)?;
    if current.version != health.version
        || current.start.as_deref().is_none_or(|actual| {
            support::same_process_instance(health.pid as u32, started, current.pid as u32, actual)
                != Some(true)
        })
    {
        return Err("Daemon identity changed before shutdown".into());
    }
    let process = support::VerifiedProcess::open(health.pid as u32, started)?;
    verify_daemon_instance(current.pid as u32, started, Some(config))?;
    process.terminate()?;
    if !process.wait_until(Instant::now() + Duration::from_secs(5))? {
        return Err("Daemon did not stop within 5000ms".into());
    }
    // Only the Child owner reaps. A health response does not convey waitpid ownership.
    Ok(())
}

fn compatible(config: &NativeConfig, health: Option<&DaemonHealth>) -> Result<bool, String> {
    let Some(health) =
        health.filter(|h| daemon_version_satisfies(h.version.as_deref(), CITO_VERSION))
    else {
        return Ok(false);
    };
    let started = health.start.as_deref().ok_or(INVALID_DAEMON_PROCESS)?;
    verify_daemon_instance(health.pid as u32, started, Some(config))?;
    Ok(true)
}

pub fn daemon_version_satisfies(running: Option<&str>, required: &str) -> bool {
    running == Some(required)
        || running
            .and_then(parse_semver)
            .zip(parse_semver(required))
            .is_some_and(|(have, need)| have[0] == need[0] && have >= need)
}

pub(in crate::core) enum DaemonAdmission {
    Reuse,
    Start(Option<fs::File>),
}

/// A compatible daemon may serve during staging. Every destructive handover or
/// cold start instead holds startup admission through its spawn / owner acquisition.
pub(in crate::core) fn handover_stale_daemon(
    config: &NativeConfig,
) -> Result<DaemonAdmission, String> {
    #[cfg(target_os = "macos")]
    let relocation = matches!(
        env::var(RELOCATION_START).as_deref(),
        Ok("launcher" | RELOCATION_DAEMON)
    );
    admit_daemon(
        config,
        probe_daemon_health(config),
        #[cfg(target_os = "macos")]
        relocation,
    )
}

fn admit_daemon(
    config: &NativeConfig,
    existing: Option<DaemonHealth>,
    #[cfg(target_os = "macos")] relocation: bool,
) -> Result<DaemonAdmission, String> {
    if compatible(config, existing.as_ref())? {
        return Ok(DaemonAdmission::Reuse);
    }
    #[cfg(target_os = "macos")]
    if relocation && existing.is_some() {
        return Err("Another daemon started during application relocation".into());
    }
    let gate = crate::core::update_work::admit_start(&config.state_dir, CITO_VERSION)?;
    if let Some(existing) = existing {
        if let Err(error) = stop_daemon(config, &existing) {
            // A peer can complete the handover between either health probe and SIGTERM.
            // Never signal a replacement. An empty endpoint follows the cold-start path;
            // the daemon owner lock still arbitrates who gets to start.
            let replacement = probe_daemon_health(config);
            if compatible(config, replacement.as_ref())? {
                return Ok(DaemonAdmission::Reuse);
            }
            return if replacement.is_some() {
                Err(error)
            } else {
                Ok(DaemonAdmission::Start(gate))
            };
        }
    }
    Ok(DaemonAdmission::Start(gate))
}

#[cfg(target_os = "macos")]
pub(in crate::core) const RELOCATION_START: &str = "CITO_RELOCATION_START";
#[cfg(target_os = "macos")]
pub(super) const RELOCATION_DAEMON: &str = "daemon";

pub fn ensure_daemon(config: &NativeConfig) -> Result<(), String> {
    ensure_daemon_reporting(config, |_| Ok(()))
}

pub(in crate::core) fn ensure_daemon_reporting(
    config: &NativeConfig,
    mut spawned: impl FnMut(u32) -> Result<(), String>,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let relocation_launcher = env::var(RELOCATION_START).as_deref() == Ok("launcher");
    let mut retry = crate::support::RetryBackoff::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child: Option<std::process::Child> = None;
    let result = (|| {
        while Instant::now() < deadline {
            let probe = probe_daemon_health_until(
                config,
                deadline.min(Instant::now() + HEALTH_PROBE_TIMEOUT),
            );
            if let Some(running) = child.as_mut() {
                if running.try_wait().map_err(|e| e.to_string())?.is_some() {
                    child = None;
                }
            }
            if child.is_none() {
                // An owner can be starting, shutting down, or doing offline maintenance.
                // Wait for health or lock release instead of repeatedly spawning losers.
                let DaemonAdmission::Start(gate) = admit_daemon(
                    config,
                    probe,
                    #[cfg(target_os = "macos")]
                    relocation_launcher,
                )?
                else {
                    return Ok(());
                };
                if let Some(owner) = crate::support::FileLock::try_acquire_exclusive(
                    &config.state_dir.join("daemon.lock"),
                )? {
                    drop(owner);
                    let running = spawn_daemon(config)?;
                    let pid = running.id();
                    child = Some(running);
                    spawned(pid)?;
                }
                drop(gate);
            } else if compatible(config, probe.as_ref())? {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(
                retry.failed().min(
                    (remaining / 2)
                        .max(Duration::from_millis(10))
                        .min(remaining),
                ),
            );
        }
        Err(format!(
            "Daemon did not become healthy on 127.0.0.1:{} for {} within 5000ms",
            config.daemon_port,
            config.state_dir.display()
        ))
    })();
    if let Some(mut child) = child {
        if result.is_ok() {
            // Reserve the waiter before transferring responsibility for the live child.
            let (handoff, receiver) = std::sync::mpsc::channel::<std::process::Child>();
            if std::thread::Builder::new()
                .name("daemon-reaper".into())
                .spawn(move || {
                    if let Ok(mut child) = receiver.recv() {
                        let _ = child.wait();
                    }
                })
                .is_ok()
            {
                match handoff.send(child) {
                    Ok(()) => return Ok(()),
                    Err(e) => child = e.0,
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        result?;
        return Err("Daemon waiter is unavailable".into());
    }
    result
}

fn spawn_daemon(config: &NativeConfig) -> Result<std::process::Child, String> {
    // CLI startup and version handover work independently of any login manager.
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = stdio_only_command(&stable_path(&exe)).map_err(|e| e.to_string())?;
    cmd.arg("daemon")
        .env("CITO_STATE_DIR", &config.state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "macos")]
    {
        cmd.env_remove(RELOCATION_START);
        if env::var(RELOCATION_START).as_deref() == Ok("launcher") {
            // This marker can only deny takeover, and survives launcher exit.
            cmd.env(RELOCATION_START, RELOCATION_DAEMON);
        }
    }
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
        .map_err(|e| format!("Failed to spawn daemon: {e}"))
}
