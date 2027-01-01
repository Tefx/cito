//! Stable release discovery and installation. Call these blocking operations off the daemon loop.
use super::primitives::{parse_semver, CITO_VERSION};
#[cfg(target_os = "macos")]
use super::update_work::clear_work;
#[cfg(test)]
use super::update_work::{admit_start, purge_locked, LOCK};
use super::update_work::{if_present, try_lock, CACHE, HANDOVER_ERROR, START_VERSION, WORK};
use crate::support::{atomic_write_with_mode, now_ms};
use serde_json::{json, Value};
use std::{env, fs, io, path::Path, time::Duration};
use url::Url;

const LATEST: &str = "https://github.com/Tefx/cito/releases/latest";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOwnership {
    Unmanaged(UnmanagedReason),
    HomebrewManaged,
    StandaloneManaged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnmanagedReason {
    UnsignedOrDevBuild,
    #[cfg(any(target_os = "macos", test))]
    OutsideApplications,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateState {
    Unmanaged,
    Current(Release),
    HomebrewAvailable(Release),
    Available(Release),
    ConfirmationRequired(Release),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub latest_version: String,
    pub release_url: String,
}

fn stable(version: &str) -> Result<[(usize, &str); 3], String> {
    parse_semver(version)
        .filter(|_| !version.contains(['-', '+']))
        .ok_or_else(|| "Expected a stable release version".into())
}

fn state(ownership: InstallOwnership, release: Release) -> Result<UpdateState, String> {
    let remote = stable(&release.latest_version)?;
    let local = parse_semver(CITO_VERSION).ok_or("Invalid installed version")?;
    Ok(match ownership {
        InstallOwnership::Unmanaged(_) => UpdateState::Unmanaged,
        _ if remote <= local => UpdateState::Current(release),
        InstallOwnership::HomebrewManaged => UpdateState::HomebrewAvailable(release),
        _ if remote[0] > local[0] => UpdateState::ConfirmationRequired(release),
        InstallOwnership::StandaloneManaged => UpdateState::Available(release),
    })
}

#[cfg(any(target_os = "macos", test))]
impl UpdateState {
    fn admit(self, selected: &str, confirm_major: bool) -> Result<Release, String> {
        let release = match self {
            Self::Available(r) => r,
            Self::ConfirmationRequired(r) if confirm_major => r,
            Self::ConfirmationRequired(_) => {
                return Err("Major update requires confirmation".into())
            }
            Self::HomebrewAvailable(_) | Self::Unmanaged => {
                return Err("Self-install unavailable".into())
            }
            Self::Current(_) => return Err("Release is not newer".into()),
        };
        if release.latest_version != selected {
            return Err("Selected release changed; check again".into());
        }
        Ok(release)
    }
}

fn endpoint() -> Result<Url, String> {
    let raw = env::var("CITO_UPDATE_URL").unwrap_or_else(|_| LATEST.to_owned());
    let url = Url::parse(&raw).map_err(|e| e.to_string())?;
    let loopback = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    if raw != LATEST
        && !(loopback
            && url.scheme() == "http"
            && url.username().is_empty()
            && url.password().is_none()
            && url.path().ends_with("/releases/latest")
            && url.query().is_none()
            && url.fragment().is_none())
    {
        return Err("Update override must be a loopback releases/latest URL".into());
    }
    Ok(url)
}

fn tagged(latest: &Url, location: &str) -> Result<Release, String> {
    let url = latest.join(location).map_err(|e| e.to_string())?;
    let version = url
        .path()
        .rsplit('/')
        .next()
        .and_then(|t| t.strip_prefix('v'))
        .ok_or("Expected release tag redirect")?;
    stable(version)?;
    if latest
        .join(&format!("tag/v{version}"))
        .map_err(|e| e.to_string())?
        != url
    {
        return Err("Unexpected release redirect".into());
    }
    Ok(Release {
        latest_version: version.into(),
        release_url: url.into(),
    })
}

fn discover(
    dir: &Path,
    latest: &Url,
    now: u64,
    deadline: std::time::Instant,
) -> Result<(Release, Duration), String> {
    let path = dir.join(CACHE);
    if path.is_symlink() {
        return Err("Release cache must not be a symlink".into());
    }
    let cache = crate::support::read_regular(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let saved = cache.as_ref().and_then(|v| {
        let release = tagged(latest, v["release_url"].as_str()?).ok()?;
        (v["latest_version"].as_str()? == release.latest_version).then_some((
            release,
            v["checked_at_ms"].as_u64()?,
            v["etag"].as_str(),
        ))
    });
    if let Some((release, at, _)) = saved
        .as_ref()
        .filter(|(_, at, _)| now.checked_sub(*at).is_some_and(|age| age < DAY_MS))
    {
        return Ok((release.clone(), Duration::from_millis(now - at)));
    }
    // Read the Location, not the unbounded HTML release page. No API token or quota.
    let remaining = deadline
        .checked_duration_since(std::time::Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or("Update handover deadline exceeded")?;
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(remaining.min(Duration::from_secs(10)))
        .build();
    let mut req = agent.head(latest.as_str());
    if let Some(etag) = saved.as_ref().and_then(|s| s.2) {
        req = req.set("If-None-Match", etag);
    }
    let response = req.call().map_err(|e| e.to_string())?;
    let (release, etag) = match response.status() {
        301 | 302 | 303 | 307 | 308 => (
            tagged(
                latest,
                response
                    .header("Location")
                    .ok_or("Missing release redirect")?,
            )?,
            response.header("ETag"),
        ),
        304 => {
            let (release, _, etag) = saved.ok_or("Unexpected release cache response")?;
            (release, response.header("ETag").or(etag))
        }
        _ => return Err("Expected latest release redirect".into()),
    };
    let bytes = serde_json::to_vec(&json!({"checked_at_ms":now,"latest_version":release.latest_version,"release_url":release.release_url,"etag":etag})).map_err(|e|e.to_string())?;
    atomic_write_with_mode(&path, &bytes, Some(0o600))?;
    Ok((release, Duration::ZERO))
}

pub fn install_ownership() -> InstallOwnership {
    #[cfg(target_os = "macos")]
    if let Some((ownership, _, _)) =
        mac::running(std::time::Instant::now() + Duration::from_secs(10))
    {
        return ownership;
    }
    InstallOwnership::Unmanaged(UnmanagedReason::UnsignedOrDevBuild)
}

pub fn check_update(dir: &Path) -> (InstallOwnership, Result<(UpdateState, Duration), String>) {
    let owner = install_ownership();
    let checked = || {
        if matches!(owner, InstallOwnership::Unmanaged(_)) {
            return Ok((UpdateState::Unmanaged, Duration::ZERO));
        }
        let _lock = try_lock(dir)?;
        let (release, age) = discover(
            dir,
            &endpoint()?,
            now_ms(),
            std::time::Instant::now() + Duration::from_secs(10),
        )?;
        Ok((state(owner, release)?, age))
    };
    (owner, checked())
}

pub type Handover = std::thread::JoinHandle<Result<(), String>>;
pub type StagedUpdate = (std::process::ChildStdin, Handover);

/// Stage and validate a selected release. Success acknowledges handover, not restart completion.
/// The detached helper owns the same locks from admission through publication and verification.
pub fn install_update(
    dir: &Path,
    version: &str,
    confirm_major: bool,
    verifying: impl FnOnce(),
) -> (InstallOwnership, Result<StagedUpdate, String>) {
    let owner = install_ownership();
    if owner != InstallOwnership::StandaloneManaged {
        return (owner, Err("This installation cannot replace itself".into()));
    }
    #[cfg(target_os = "macos")]
    let result = mac::launch(dir, version, confirm_major, verifying);
    #[cfg(not(target_os = "macos"))]
    let result = {
        let _ = (dir, version, confirm_major, verifying);
        Err("Self-update requires macOS".into())
    };
    (owner, result)
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn track_staged(
    dir: &Path,
    child: std::process::Child,
    verifying: impl FnOnce(),
) -> Result<StagedUpdate, String> {
    track_staged_with(dir, child, verifying, |reap| {
        std::thread::Builder::new()
            .name("update-helper-reaper".into())
            .spawn(reap)
    })
}

#[cfg(any(target_os = "macos", test))]
fn track_staged_with(
    dir: &Path,
    mut child: std::process::Child,
    verifying: impl FnOnce(),
    spawn: impl FnOnce(Box<dyn FnOnce() -> Result<(), String> + Send>) -> io::Result<Handover>,
) -> Result<StagedUpdate, String> {
    use std::{
        io::{BufRead, BufReader},
        sync::{Arc, Mutex},
    };
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let input = child.stdin.take().expect("piped update helper stdin");
    // Before acknowledgement the detached helper owns the entire download and
    // verification process group (including hdiutil). After restart approval
    // it must instead outlive this daemon to complete the handover.
    let ack = (|| {
        read_stage_line(
            &mut reader,
            &mut line,
            crate::core::signals::shutdown_requested,
            None,
        )?;
        if line.trim_end() == "verifying" {
            verifying();
            line.clear();
            read_stage_line(
                &mut reader,
                &mut line,
                crate::core::signals::shutdown_requested,
                None,
            )?;
        }
        Ok::<(), String>(())
    })();
    let approval = match ack {
        Ok(()) if line.trim_end() == "staged" => Ok(input),
        Ok(()) => {
            drop(input);
            Err(format!("Update was not staged: {}", line.trim_end()))
        }
        Err(error) => {
            // Close approval instead of killing the staging supervisor: it
            // must reap its timed commands and detach any mounted image.
            drop(input);
            Err(error)
        }
    };
    let staged = approval.is_ok();
    let dir = dir.to_owned();
    // Builder::spawn drops its closure on failure. Keep access to the child
    // until a reaper actually starts, so that path can still reap it.
    let pending = Arc::new(Mutex::new(Some(child)));
    let worker = pending.clone();
    let reaper = spawn(Box::new(move || {
        let mut child = worker.lock().unwrap().take().unwrap();
        // After staging, startup admission can still fail before the helper has
        // created its handover-error file. Preserve that final stdout diagnostic.
        let mut detail = String::new();
        if staged {
            let _ = reader.read_line(&mut detail);
        }
        let exit = child.wait().map_err(|e| e.to_string())?;
        if exit.success() || !staged {
            Ok(())
        } else {
            // During shutdown this daemon can no longer report the result.
            // Leave the receipt for the next ordinary startup in that case.
            let recorded = if crate::core::signals::shutdown_requested() {
                None
            } else {
                take_handover_error(&dir)?
            };
            Err(recorded.unwrap_or_else(|| {
                if detail.trim_end().is_empty() {
                    format!("Update handover helper exited: {exit}")
                } else {
                    detail.trim_end().to_owned()
                }
            }))
        }
    }));
    let reaper = match reaper {
        Ok(reaper) => reaper,
        Err(error) => {
            drop(approval);
            let mut child = pending.lock().unwrap().take().unwrap();
            // Give the helper a bounded chance to discard its private candidate on EOF.
            let _ = crate::support::wait_child_exit(&child, Duration::from_secs(2));
            let _ = crate::support::teardown_child_group(&mut child);
            return Err(format!("Cannot start update helper reaper: {error}"));
        }
    };
    approval.map(|input| (input, reaper))
}

#[cfg(any(target_os = "macos", test))]
fn read_stage_line(
    reader: &mut std::io::BufReader<impl std::io::Read + std::os::fd::AsRawFd>,
    line: &mut String,
    cancelled: impl Fn() -> bool,
    deadline: Option<std::time::Instant>,
) -> Result<(), String> {
    use std::{io::BufRead, time::Instant};
    let mut fd = [libc::pollfd {
        fd: reader.get_ref().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    let mut bytes = Vec::new();
    loop {
        if cancelled() {
            return Err("Update cancelled during shutdown".into());
        }
        let now = Instant::now();
        if deadline.is_some_and(|at| now >= at) {
            return Err("Update handover deadline exceeded".into());
        }
        let next = now + Duration::from_millis(50);
        if reader.buffer().is_empty()
            && !crate::support::poll_until(&mut fd, Some(deadline.map_or(next, |at| at.min(next))))?
        {
            continue;
        }
        let buf = reader.fill_buf().map_err(|e| e.to_string())?;
        if buf.is_empty() {
            break;
        }
        let len = buf
            .iter()
            .position(|b| *b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        bytes.extend_from_slice(&buf[..len]);
        reader.consume(len);
        if bytes.ends_with(b"\n") {
            break;
        }
    }
    *line = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    Ok(())
}

/// A replacement daemon has no Child for the outgoing helper. Its start permit
/// stays behind the exclusive startup fence until verification or rollback settles.
pub(super) fn observe_handover(dir: &Path) -> Result<Handover, String> {
    let gate = fs::File::open(dir).map_err(|e| e.to_string())?;
    let dir = dir.to_owned();
    std::thread::Builder::new()
        .name("handover-receipt".into())
        .spawn(move || {
            gate.lock_shared().map_err(|e| e.to_string())?;
            let result = take_handover_error(&dir)?.map_or(Ok(()), Err);
            crate::core::signals::wake_daemon();
            result
        })
        .map_err(|e| e.to_string())
}

pub(super) fn take_handover_error(dir: &Path) -> Result<Option<String>, String> {
    let work = dir.join(WORK);
    let path = work.join(HANDOVER_ERROR);
    if work.is_symlink() || path.is_symlink() {
        return Err("Invalid handover error path".into());
    }
    match fs::read_to_string(&path) {
        Ok(error) => {
            if_present(fs::remove_file(work.join(START_VERSION)))?;
            if_present(fs::remove_file(path))?;
            Ok(Some(error))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Older helpers first recorded an intent after exchanging the app.
            match fs::remove_file(work.join(START_VERSION)) {
                Ok(()) => Ok(Some(
                    "Update helper exited before confirming handover".into(),
                )),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(target_os = "macos")]
pub fn apply_staged_update(args: &[String]) -> Result<(), String> {
    mac::run(args)
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use crate::{
        plugins,
        setup::{
            self,
            bundle_install::{self, checked_before, time_left, TrustPolicy},
            Candidate,
        },
    };
    use sha2::{Digest, Sha256};
    use std::{
        ffi::CString,
        io::{Read, Write},
        os::unix::{ffi::OsStrExt, fs::DirBuilderExt},
        path::PathBuf,
        process::{Child, Command, Stdio},
        time::Instant,
    };
    const UPDATE_BUDGET: Duration = Duration::from_secs(600);
    const ASSET: &str = "Cito-macos-arm64.dmg";
    const CAP: u64 = 64 * 1024 * 1024;
    const ID: &str = "one.tefx.cito";
    type Error = Box<dyn std::error::Error>;

    fn team(display: &str) -> Option<&str> {
        if !display.lines().any(|s| s == format!("Identifier={ID}"))
            || !display
                .lines()
                .any(|s| s.starts_with("Authority=Developer ID Application: "))
        {
            return None;
        }
        display
            .lines()
            .find_map(|s| s.strip_prefix("TeamIdentifier="))
            .filter(|t| {
                t.len() == 10
                    && t.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            })
    }

    fn ownership(
        app: &Path,
        home: &Path,
        casks: impl IntoIterator<Item = impl AsRef<Path>>,
        writable: bool,
    ) -> InstallOwnership {
        if bundle_install::cask_owned(app, casks) {
            return InstallOwnership::HomebrewManaged;
        }
        if app != Path::new("/Applications/Cito.app") && app != home.join("Applications/Cito.app") {
            return InstallOwnership::Unmanaged(UnmanagedReason::OutsideApplications);
        }
        if !writable {
            InstallOwnership::HomebrewManaged
        } else {
            InstallOwnership::StandaloneManaged
        }
    }

    pub(super) fn running(deadline: Instant) -> Option<(InstallOwnership, PathBuf, String)> {
        let exe = env::current_exe().ok()?.canonicalize().ok()?;
        let app = exe.ancestors().nth(3)?;
        if exe != app.join("Contents/Helpers/cito-native") || app.file_name()? != "Cito.app" {
            return None;
        }
        // Only a verified release bundle reaches location and ownership classification.
        let info = checked_before(
            Command::new("/usr/bin/codesign")
                .args(["--display", "--verbose=4"])
                .arg(app),
            deadline,
        )
        .ok()?;
        let team = team(std::str::from_utf8(&info.stderr).ok()?)?;
        let req = format!("=anchor apple generic and identifier \"{ID}\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team}\"");
        checked_before(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "-R", &req])
                .arg(app),
            deadline,
        )
        .ok()?;
        let parent = CString::new(app.parent()?.as_os_str().as_bytes()).ok()?;
        // SAFETY: parent is a live, NUL-terminated pathname.
        let writable = unsafe { libc::access(parent.as_ptr(), libc::W_OK | libc::X_OK) } == 0;
        let home = PathBuf::from(env::var_os("HOME")?).canonicalize().ok()?;
        Some((
            ownership(app, &home, bundle_install::cask_roots(), writable),
            app.to_owned(),
            team.into(),
        ))
    }

    fn download(reader: impl Read, mut writer: impl Write, expected: &str) -> Result<(), Error> {
        let mut reader = reader.take(CAP + 1);
        let mut hash = Sha256::new();
        let mut total = 0;
        let mut buf = [0; 32768];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > CAP {
                return Err("DMG exceeds 64 MiB".into());
            }
            writer.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
        }
        if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
            return Err("DMG checksum mismatch".into());
        }
        Ok(())
    }

    fn stage(
        dir: &Path,
        parent: &Path,
        latest: &Url,
        release: &Release,
        team: &str,
        deadline: Instant,
    ) -> Result<Candidate, Error> {
        let asset = latest.join(&format!("download/v{}/{ASSET}", release.latest_version))?;
        let agent = ureq::AgentBuilder::new()
            .redirects(if latest.scheme() == "https" { 5 } else { 0 })
            .https_only(latest.scheme() == "https")
            .build();
        let mut sidecar = String::new();
        agent
            .get(&format!("{asset}.sha256"))
            .timeout(time_left(deadline)?.min(Duration::from_secs(120)))
            .call()?
            .into_reader()
            .take(1025)
            .read_to_string(&mut sidecar)?;
        let hash = sidecar
            .strip_suffix(&format!("  {ASSET}\n"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("Invalid release checksum sidecar")?;
        clear_work(dir)?;
        let work = dir.join(WORK);
        fs::DirBuilder::new().mode(0o700).create(&work)?;
        let image = work.join("release.dmg");
        let mount = work.join("mount");
        let result = (|| -> Result<Candidate, Error> {
            let response = agent
                .get(asset.as_str())
                .timeout(time_left(deadline)?.min(Duration::from_secs(120)))
                .call()?;
            if response
                .header("Content-Length")
                .and_then(|n| n.parse::<u64>().ok())
                .is_some_and(|n| n > CAP)
            {
                return Err("DMG exceeds 64 MiB".into());
            }
            download(response.into_reader(), fs::File::create_new(&image)?, hash)?;
            writeln!(io::stdout().lock(), "verifying")?;
            let req =
                format!("=anchor apple generic and certificate leaf[subject.OU] = \"{team}\"");
            let checked = |cmd: &mut Command| checked_before(cmd, deadline);
            checked(
                Command::new("/usr/bin/codesign")
                    .args(["--verify", "--strict", "-R", &req])
                    .arg(&image),
            )?;
            fs::create_dir(&mount)?;
            checked(
                Command::new("/usr/bin/hdiutil")
                    .args([
                        "attach",
                        "-readonly",
                        "-nobrowse",
                        "-noautoopen",
                        "-mountpoint",
                    ])
                    .arg(&mount)
                    .arg(&image),
            )?;
            bundle_install::directory_generation(&mount.join("Cito.app"))?
                .ok_or("DMG is missing Cito.app")?;
            Ok(bundle_install::stage_app_with(
                parent,
                &mount.join("Cito.app"),
                TrustPolicy::SignedRelease {
                    team_id: team,
                    bundle_id: ID,
                    expected_version: &release.latest_version,
                },
                checked,
            )?)
        })();
        let cleanup = clear_work(dir);
        match (result, cleanup) {
            (Err(stage), Err(cleanup)) => Err(format!("{stage}; {cleanup}").into()),
            (stage, Ok(())) => stage,
            (Ok(_), Err(cleanup)) => Err(cleanup.into()),
        }
    }

    pub(super) fn launch(
        dir: &Path,
        version: &str,
        confirm: bool,
        verifying: impl FnOnce(),
    ) -> Result<StagedUpdate, String> {
        stable(version)?;
        let mut cmd = bundle_install::standalone(&env::current_exe().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        cmd.args(["--apply-staged-update", "--confirm-handover-stdin", version]);
        if confirm {
            cmd.arg("--confirm-major");
        }
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        track_staged(dir, child, verifying)
    }

    /// Keep the candidate private until the requesting daemon authorizes restart.
    /// EOF (including daemon exit or UI cancellation) drops it without touching the live app.
    fn ready_to_publish(
        staged: Candidate,
        confirmation: impl Read + std::os::fd::AsRawFd,
        deadline: Instant,
    ) -> Result<Option<Candidate>, Error> {
        time_left(deadline)?;
        writeln!(io::stdout().lock(), "staged")?;
        let mut decision = String::new();
        read_stage_line(
            &mut io::BufReader::new(confirmation),
            &mut decision,
            || false,
            Some(deadline),
        )?;
        Ok((decision == "restart\n").then_some(staged))
    }

    fn journal(dir: &Path, staged: &Candidate, app: &Path, version: &str) -> Result<(), String> {
        let work = dir.join(WORK);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&work)
            .map_err(|e| e.to_string())?;
        crate::support::fsync_dir(dir).map_err(|e| e.to_string())?;
        // The receipt doubles as the write-ahead journal: until the helper
        // commits or records a specific failure, this is the terminal report.
        let intent = format!("Update to {version} was interrupted before confirming handover of {}. If the bundle was exchanged, the previous application may be at {}.", app.display(), staged.0.join("Cito.app").display());
        atomic_write_with_mode(&work.join(HANDOVER_ERROR), intent.as_bytes(), Some(0o600))
    }

    pub(super) fn run(args: &[String]) -> Result<(), String> {
        let args = args
            .strip_prefix(&[String::from("--confirm-handover-stdin")])
            .ok_or("Update requires daemon restart approval")?;
        let (version, confirmed) = match args {
            [v] => (v, false),
            [v, c] if c == "--confirm-major" => (v, true),
            _ => return Err("Expected selected update version".into()),
        };
        let deadline = Instant::now() + UPDATE_BUDGET;
        let run = || -> Result<(), Error> {
            let (dir, _, _) = setup::resolve_state_and_config_paths()?;
            let update = try_lock(&dir)?;
            let (InstallOwnership::StandaloneManaged, app, team) =
                running(deadline).ok_or("Unmanaged installation")?
            else {
                return Err("Self-install unavailable".into());
            };
            let parent = app.parent().ok_or("Missing destination parent")?;
            let _destination = bundle_install::lock_destination(parent)?;
            let selected =
                bundle_install::directory_generation(&app)?.ok_or("Missing running bundle")?;
            let requester = crate::support::process_parent(std::process::id())
                .ok_or("Missing requesting daemon")?;
            let started =
                crate::support::process_start(requester).ok_or("Missing requesting daemon")?;
            let executable = app.join("Contents/Helpers/cito-native");
            let generation = bundle_install::identity(&executable)?;
            if crate::support::process_executable_path(requester).as_ref() != Some(&executable) {
                return Err("Unexpected update requester".into());
            }
            plugins::verify_daemon_process(requester as i32)?;
            bundle_install::clean_interrupted_stages(parent)?;
            let latest = endpoint()?;
            let (release, _) = discover(&dir, &latest, now_ms(), deadline)?;
            let release =
                state(InstallOwnership::StandaloneManaged, release)?.admit(version, confirmed)?;
            let staged = stage(&dir, parent, &latest, &release, &team, deadline)?;
            let candidate = staged.0.join("Cito.app");
            let staged_exe = candidate.join("Contents/Helpers/cito-native");
            let installed_generation = bundle_install::identity(&staged_exe)?;
            let Some(staged) = ready_to_publish(staged, io::stdin().lock(), deadline)? else {
                return Ok(());
            };
            if bundle_install::directory_generation(&app)? != Some(selected)
                || bundle_install::identity(&executable)? != generation
                || bundle_install::identity(&staged_exe)? != installed_generation
                || !matches!(running(deadline), Some((InstallOwnership::StandaloneManaged, ref path, ref signer)) if path == &app && signer == &team)
            {
                return Err("Running installation changed while staging".into());
            }
            let config = plugins::load_native_config_only()?;
            let gate = fs::File::open(&dir)?;
            gate.try_lock()
                .map_err(|e| format!("Daemon startup in progress: {e}"))?;
            let _outgoing = bundle_install::lock_destination(&app)?;
            let _incoming = bundle_install::lock_destination(&candidate)?;
            bundle_install::refuse_peer_daemons(&app, Some(requester))?;
            let work = dir.join(WORK);
            let old = matching_daemon(&config, &executable, CITO_VERSION, generation, deadline)?;
            if old.pid as u32 != requester
                || crate::support::process_start(requester).as_ref() != Some(&started)
            {
                return Err("Restart approval belongs to a different daemon".into());
            }
            journal(&dir, &staged, &app, version)?;
            // The requesting daemon may no longer exist to receive a terminal failure.
            let handover = || -> Result<(), Error> {
                // stop_daemon owns a bounded 500ms health probe and 5s shutdown wait.
                if time_left(deadline)? < Duration::from_secs(6) {
                    return Err(
                        "Insufficient time to stop the daemon before the update handover deadline"
                            .into(),
                    );
                }
                plugins::stop_daemon(&config, &old)?;
                let handover =
                    publish_and_start(staged, &app, selected, version, &dir, deadline, start);
                let (displaced, child) = match handover {
                    Ok(pair) => pair,
                    Err(error) => {
                        let recover = || -> Result<(), Error> {
                            let recovery_deadline =
                                restart_original(&app, &dir, (selected, generation), deadline)?;
                            matching_daemon(
                                &config,
                                &executable,
                                CITO_VERSION,
                                generation,
                                recovery_deadline,
                            )?;
                            Ok(())
                        };
                        if let Err(recovery) = recover() {
                            return Err(
                                format!("{error}; old daemon recovery failed: {recovery}").into()
                            );
                        }
                        return Err(error);
                    }
                };
                // Once setup has executed, SQLite migration may have begun. Never downgrade that state.
                let verified = (|| -> Result<(), Error> {
                    wait_launcher(child, deadline)?;
                    matching_daemon(
                        &config,
                        &executable,
                        version,
                        installed_generation,
                        deadline,
                    )?;
                    verify_runtime(&app, &dir, deadline)
                })();
                if let Err(error) = verified {
                    return Err(displaced
                        .retain(format!("Installed update; verification failed: {error}"))
                        .into());
                }
                Ok(())
            };
            let settled = handover().and_then(|()| Ok(clear_work(&dir)?));
            if let Err(error) = &settled {
                if let Err(record) = atomic_write_with_mode(
                    &work.join(HANDOVER_ERROR),
                    error.to_string().as_bytes(),
                    Some(0o600),
                ) {
                    return Err(
                        format!("{error}; could not record handover error: {record}").into(),
                    );
                }
            }
            drop(update);
            drop(gate);
            settled
        };
        run().map_err(|e| e.to_string())
    }

    fn restart_original(
        app: &Path,
        dir: &Path,
        (bundle, executable): (bundle_install::Generation, bundle_install::Generation),
        deadline: Instant,
    ) -> Result<Instant, Error> {
        if bundle_install::directory_generation(app)? != Some(bundle)
            || bundle_install::identity(&app.join("Contents/Helpers/cito-native"))? != executable
        {
            return Err("Original installation not restored".into());
        }
        // The candidate may have consumed the entire handover budget before
        // rolling back. Give the restored installation time to start and attest.
        let recovery_deadline = deadline.max(Instant::now() + Duration::from_secs(15));
        atomic_write_with_mode(
            &dir.join(WORK).join(START_VERSION),
            CITO_VERSION.as_bytes(),
            Some(0o600),
        )?;
        wait_launcher(start(app)?, recovery_deadline)?;
        Ok(recovery_deadline)
    }

    fn matching_daemon(
        config: &plugins::NativeConfig,
        exe: &Path,
        version: &str,
        generation: bundle_install::Generation,
        deadline: Instant,
    ) -> Result<plugins::DaemonHealth, Error> {
        // The canonical health probe has a 500ms upper bound.
        if time_left(deadline)? < Duration::from_millis(500) {
            return Err(
                "Insufficient time to check daemon health before the update handover deadline"
                    .into(),
            );
        }
        let health = plugins::probe_daemon_health(config).ok_or("Daemon did not become healthy")?;
        if health.version.as_deref() != Some(version)
            || crate::support::process_executable_path(health.pid as u32).as_deref() != Some(exe)
            || !crate::support::same_user_process(health.pid as u32)
            || bundle_install::identity(exe)? != generation
        {
            return Err("Running daemon does not belong to this release".into());
        }
        // The signed candidate was verified before exchange; the health
        // endpoint and kernel executable bind the new process to that generation.
        time_left(deadline)?;
        Ok(health)
    }

    fn start(app: &Path) -> io::Result<std::process::Child> {
        bundle_install::standalone(&app.join("Contents/MacOS/Cito"))?
            .args(["setup", "--open-app"])
            .spawn()
    }

    fn wait_launcher(mut child: Child, deadline: Instant) -> Result<(), Error> {
        match time_left(deadline)
            .and_then(|remaining| crate::support::wait_child_exit(&child, remaining))
        {
            Ok(true) => {
                let status = child.wait()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(format!("Application launcher failed: {status}").into())
                }
            }
            result => {
                let primary = result.err().unwrap_or_else(|| {
                    "Update handover deadline exceeded while waiting for the launcher".into()
                });
                crate::support::teardown_child_group(&mut child)
                    .map_err(|e| format!("{primary}; launcher cleanup failed: {e}"))?;
                Err(primary.into())
            }
        }
    }

    fn publish_and_start(
        staged: Candidate,
        app: &Path,
        selected: bundle_install::Generation,
        version: &str,
        dir: &Path,
        deadline: Instant,
        launch: impl FnOnce(&Path) -> io::Result<Child>,
    ) -> Result<(bundle_install::PublishedApp, std::process::Child), Error> {
        time_left(deadline)?;
        let owner = setup::acquire_daemon_owner(dir)?;
        let published = bundle_install::publish_app(staged, app, Some(selected))?;
        let result = (|| -> Result<_, Error> {
            let out = checked_before(
                bundle_install::isolated_command(&app.join("Contents/MacOS/Cito"))?
                    .arg("--version"),
                deadline,
            )?;
            if String::from_utf8_lossy(&out.stdout).trim_end() != format!("cito v{version}") {
                return Err("Published launcher version mismatch".into());
            }
            time_left(deadline)?;
            atomic_write_with_mode(
                &dir.join(WORK).join(START_VERSION),
                version.as_bytes(),
                Some(0o600),
            )?;
            time_left(deadline)?;
            drop(owner); // The directory fence still admits only the published version.
            Ok(launch(app)?)
        })();
        match result {
            Ok(child) => Ok((published, child)),
            Err(primary) => {
                let primary = match if_present(fs::remove_file(dir.join(WORK).join(START_VERSION)))
                {
                    Ok(()) => primary.to_string(),
                    Err(cleanup) => {
                        format!("{primary}; could not revoke launcher permit: {cleanup}")
                    }
                };
                Err(published.rollback_error(primary).into())
            }
        }
    }

    fn verify_runtime(app: &Path, dir: &Path, deadline: Instant) -> Result<(), Error> {
        // Compare against the new signed distribution, not this old helper's version constant.
        let native = app.join("Contents/Helpers/cito-native");
        let roots = plugins::plugin_roots_for_executable(dir, Some(&native));
        let loaded =
            plugins::load_plugins_from_roots(&roots, Some(&dir.join("plugins")), false, |_| true);
        let staged = plugins::staged_plugins_dir(dir);
        for plugin in loaded.plugins.iter().filter(|p| p.is_builtin) {
            time_left(deadline)?;
            let source = app.join("Contents/Resources/plugins").join(&plugin.id);
            if !setup::contains_plugin_files(&source, &staged.join(&plugin.id), true) {
                return Err("Installed runtime plugin generation mismatch".into());
            }
        }
        let target = format!(
            "exec {} \"$@\"",
            crate::support::shell_quote(&native.to_string_lossy())
        );
        for name in ["cito", "cito-mcp"] {
            time_left(deadline)?;
            if !fs::read_to_string(dir.join("bin").join(name))?
                .lines()
                .any(|line| line == target)
            {
                return Err("Installed CLI shim target mismatch".into());
            }
        }
        time_left(deadline)?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::super::tests::{sandbox, serve};
        use super::*;
        use bundle_install::checked;
        use std::os::unix::{fs::PermissionsExt, net::UnixStream};

        fn deadline() -> Instant {
            Instant::now() + Duration::from_secs(15)
        }

        fn approval(input: &[u8]) -> UnixStream {
            let (reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all(input).unwrap();
            reader
        }

        #[test]
        #[ignore = "invoked with a sandbox profile by the journal recovery test"]
        fn journal_recovery_worker() {
            let mut mode = String::new();
            io::stdin().read_line(&mut mode).unwrap();
            match mode.as_str() {
                "publish\n" => {
                    let (root, _, _) = plugins::resolve_state_and_config_paths().unwrap();
                    let app = root.join("Cito.app");
                    let stage = bundle_install::private_stage(&root).unwrap();
                    fs::create_dir(stage.0.join("Cito.app")).unwrap();
                    let fence = fs::File::open(&root).unwrap();
                    fence.try_lock().unwrap();
                    journal(&root, &stage, &app, "1.2.3").unwrap();
                    let _displaced = bundle_install::publish_app(
                        stage,
                        &app,
                        Some(bundle_install::identity(&app).unwrap()),
                    )
                    .unwrap();
                    // No destructors, terminal receipt, or version-specific permit.
                    std::process::exit(17);
                }
                "daemon\n" => {
                    let (config, plugins) = plugins::load_native_config().unwrap();
                    crate::daemon::run_daemon(&config, &plugins);
                }
                _ => panic!("Journal worker requires a fixture mode"),
            }
        }

        #[test]
        fn pre_exchange_journal_survives_publisher_exit_and_is_reported_on_cold_start() {
            let root = sandbox();
            let app = root.join("Cito.app");
            fs::create_dir(&app).unwrap();
            fs::write(app.join("original"), b"keep").unwrap();
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let worker = |mode: &[u8]| {
                let mut child = Command::new(env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "core::updater::mac::tests::journal_recovery_worker",
                    ])
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("HOME", &*root)
                    .env("CITO_STATE_DIR", &*root)
                    .env("CITO_USER", "alice")
                    .env("CITO_DISABLE_UI", "1")
                    .env("CITO_DAEMON_PORT", port.to_string())
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                child.stdin.take().unwrap().write_all(mode).unwrap();
                child
            };
            let publisher = worker(b"publish\n").wait().unwrap();
            assert_eq!(publisher.code(), Some(17));
            assert!(!app.join("original").exists());
            assert!(!root.join(WORK).join(START_VERSION).exists());
            let mut daemon = worker(b"daemon\n");
            let state = (|| {
                let url = format!("http://127.0.0.1:{port}/ui");
                let deadline = deadline();
                while Instant::now() < deadline {
                    if let Ok(Some(secret)) = plugins::read_loopback_secret(&root) {
                        if let Ok(response) = ureq::post(&url)
                            .timeout(Duration::from_millis(200))
                            .set(plugins::LOOPBACK_AUTH_HEADER, &secret)
                            .set("Content-Type", "application/json")
                            .send_string(r#"{"op":"get_snapshot"}"#)
                        {
                            return Some(serde_json::from_reader::<_, Value>(
                                response.into_reader(),
                            ));
                        }
                    }
                    if daemon.try_wait().unwrap().is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                None
            })();
            let _ = daemon.kill();
            daemon.wait().unwrap();
            let state = state
                .expect("daemon snapshot after interrupted publication")
                .unwrap();
            assert_eq!(state["update"]["progress"], "failed", "{state}");
            let error = state["update"]["error"].as_str().unwrap();
            assert!(error.contains("Update to 1.2.3 was interrupted"), "{error}");
            assert!(!root.join(WORK).join(HANDOVER_ERROR).exists());
            assert!(fs::read_dir(&*root)
                .unwrap()
                .flatten()
                .any(|e| e.path().join("Cito.app/original").is_file()));
        }

        #[test]
        fn approval_preflight_and_launcher_share_one_deadline() {
            let root = sandbox();
            let target = root.join("Cito.app");
            fs::create_dir(&target).unwrap();
            fs::create_dir(root.join(WORK)).unwrap();
            let original = bundle_install::identity(&target).unwrap();
            let staged = bundle_install::private_stage(&root).unwrap();
            let program = staged.0.join("Cito.app/Contents/MacOS/Cito");
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            fs::write(&program, "#!/bin/sh\nif [ \"$1\" = --version ]; then /bin/sleep 0.5; echo 'cito v1.2.3'; else exec /bin/sleep 60; fi\n").unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            let (reader, mut writer) = UnixStream::pair().unwrap();
            let started = Instant::now();
            let deadline = started + Duration::from_secs(3);
            let writer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(650));
                writer.write_all(b"restart\n").unwrap();
            });
            let staged = ready_to_publish(staged, reader, deadline).unwrap().unwrap();
            writer.join().unwrap();
            let (_displaced, child) =
                publish_and_start(staged, &target, original, "1.2.3", &root, deadline, start)
                    .unwrap();
            let error = wait_launcher(child, deadline).unwrap_err();
            assert!(error.to_string().contains("deadline exceeded"), "{error}");
            assert!(
                started.elapsed() < Duration::from_millis(3900),
                "{} ms elapsed",
                started.elapsed().as_millis()
            );
        }

        #[test]
        fn version_probe_timeout_restores_and_restarts_original_launcher() {
            let root = sandbox();
            let app = root.join("Cito.app");
            fs::create_dir(root.join(WORK)).unwrap();
            let launcher = |app: &Path, script| {
                let program = app.join("Contents/MacOS/Cito");
                fs::create_dir_all(program.parent().unwrap()).unwrap();
                fs::write(&program, script).unwrap();
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
                program
            };
            let original = launcher(
                &app,
                "#!/bin/sh\ntest \"$*\" = 'setup --open-app' || exit 1\necho restored > \"$0.restarted\"\n",
            );
            let executable = app.join("Contents/Helpers/cito-native");
            fs::create_dir(executable.parent().unwrap()).unwrap();
            fs::write(&executable, "original daemon").unwrap();
            let bundle_id = bundle_install::identity(&app).unwrap();
            let exe_id = bundle_install::identity(&executable).unwrap();
            let staged = bundle_install::private_stage(&root).unwrap();
            let probe_marker = root.join("probed-version");
            launcher(
                &staged.0.join("Cito.app"),
                &format!(
                    "#!/bin/sh\ntest \"$1\" = --version || exit 1\necho started > {}\nexec /bin/sleep 60\n",
                    crate::support::shell_quote(&probe_marker.to_string_lossy())
                ),
            );
            let expired = Instant::now() + Duration::from_millis(500);
            let error = publish_and_start(staged, &app, bundle_id, "1.2.3", &root, expired, |_| {
                panic!("Unverified launcher must not run setup")
            })
            .unwrap_err();
            assert!(probe_marker.exists());
            assert!(error.to_string().contains("deadline exceeded"), "{error}");
            assert!(Instant::now() >= expired);
            assert_eq!(bundle_install::identity(&app).unwrap(), bundle_id);
            assert_eq!(bundle_install::identity(&executable).unwrap(), exe_id);
            assert!(!root.join(WORK).join(START_VERSION).exists());
            restart_original(&app, &root, (bundle_id, exe_id), expired).unwrap();
            assert_eq!(
                fs::read_to_string(original.with_extension("restarted")).unwrap(),
                "restored\n"
            );
            assert_eq!(
                fs::read_to_string(root.join(WORK).join(START_VERSION)).unwrap(),
                CITO_VERSION
            );
        }

        #[test]
        fn ownership_requires_signed_identity_and_tracks_install_authority() {
            let root = sandbox();
            let home = root.canonicalize().unwrap();
            let app = home.join("Applications/Cito.app");
            let cask = home.join("Caskroom/cito");
            let classify = |p: &Path, w| ownership(p, &home, [&cask], w);
            assert_eq!(classify(&app, true), InstallOwnership::StandaloneManaged);
            assert_eq!(classify(&app, false), InstallOwnership::HomebrewManaged);
            assert_eq!(
                classify(&root.join("Downloads/Cito.app"), true),
                InstallOwnership::Unmanaged(UnmanagedReason::OutsideApplications)
            );
            fs::create_dir_all(cask.join(".metadata")).unwrap();
            let custom = home.join("Custom Apps/Cito.app");
            fs::create_dir_all(&app).unwrap();
            fs::create_dir_all(custom.join("Contents/MacOS")).unwrap();
            fs::write(custom.join("Contents/MacOS/Cito"), b"").unwrap();
            fs::create_dir(cask.join("1.2.3")).unwrap();
            let link = cask.join("1.2.3/Cito.app");
            std::os::unix::fs::symlink(&custom, &link).unwrap();
            assert_eq!(classify(&custom, true), InstallOwnership::HomebrewManaged);
            assert_eq!(classify(&app, true), InstallOwnership::StandaloneManaged);
            fs::remove_file(link).unwrap();
            fs::write(cask.join(".metadata/INSTALL_RECEIPT.json"), serde_json::json!({"uninstall_artifacts":[{"binary":[custom.join("Contents/MacOS/Cito"), {"target":"cito"}]}]}).to_string()).unwrap();
            assert_eq!(classify(&custom, true), InstallOwnership::HomebrewManaged);
            assert_eq!(classify(&app, true), InstallOwnership::StandaloneManaged);
            assert_eq!(
                classify(&cask.join("1.2.3/Cito.app"), true),
                InstallOwnership::HomebrewManaged
            );
            let id = "A".repeat(10);
            let display = format!(
                "Identifier={ID}\nAuthority=Developer ID Application: Example\nTeamIdentifier={id}"
            );
            assert_eq!(team(&display), Some(id.as_str()));
            for invalid in [
                display.replace(ID, "org.example.app"),
                display.replace(&id, "not set"),
                display.replace(
                    "Authority=Developer ID Application: Example",
                    "Signature=adhoc",
                ),
                String::new(),
            ] {
                assert_eq!(team(&invalid), None);
            }
        }

        #[test]
        fn download_stops_at_first_excess_byte_without_trusting_length() {
            let mut input = io::repeat(42).take(CAP + 1000);
            let error = download(&mut input, io::sink(), "").unwrap_err();
            assert!(error.to_string().contains("64 MiB"));
            assert_eq!(input.limit(), 999);
        }

        #[test]
        fn checksum_and_outer_signature_fail_before_attach_or_publication() {
            let root = sandbox();
            let dmg = b"not a signed dmg";
            let digest = format!("{:x}", Sha256::digest(dmg));
            let invalid = format!("{digest}  {ASSET}");
            let (latest, server) = serve(vec![(
                format!("GET /releases/download/v1.2.3/{ASSET}.sha256"),
                format!(
                    "200 OK\r\nContent-Length: {}\r\n\r\n{invalid}",
                    invalid.len()
                ),
            )]);
            let release = tagged(&latest, "tag/v1.2.3").unwrap();
            let error =
                stage(&root, &root, &latest, &release, &"A".repeat(10), deadline()).unwrap_err();
            assert!(
                error.to_string().contains("Invalid release checksum"),
                "{error}"
            );
            server.join().unwrap();
            for (hash, message) in [
                ("0".repeat(64), "checksum mismatch"),
                (digest.to_uppercase(), "codesign:"),
            ] {
                let body = format!("{hash}  {ASSET}\n");
                let (latest, server) = serve(vec![
                    (
                        format!("GET /releases/download/v1.2.3/{ASSET}.sha256"),
                        format!("200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
                    ),
                    (
                        format!("GET /releases/download/v1.2.3/{ASSET}"),
                        format!(
                            "200 OK\r\nContent-Length: {}\r\n\r\n{}",
                            dmg.len(),
                            std::str::from_utf8(dmg).unwrap()
                        ),
                    ),
                ]);
                let release = tagged(&latest, "tag/v1.2.3").unwrap();
                let error = stage(&root, &root, &latest, &release, &"A".repeat(10), deadline())
                    .unwrap_err();
                assert!(error.to_string().contains(message), "{error}");
                assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
                server.join().unwrap();
            }
        }

        #[test]
        fn rejected_signed_candidate_preserves_original_bundle_and_preflight_rolls_back() {
            let root = sandbox();
            let source = root.join("Candidate.app");
            let contents = source.join("Contents");
            fs::create_dir_all(contents.join("MacOS")).unwrap();
            let program = contents.join("MacOS/Cito");
            fs::write(&program, "#!/bin/sh\necho 'cito v1.2.2'\n").unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(contents.join("Info.plist"), format!("<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{ID}</string><key>CFBundleShortVersionString</key><string>1.2.3</string><key>CFBundleExecutable</key><string>Cito</string><key>CFBundlePackageType</key><string>APPL</string></dict></plist>")).unwrap();
            checked(
                Command::new("/usr/bin/codesign")
                    .args(["--sign", "-", "--timestamp=none"])
                    .arg(&source),
            )
            .unwrap();
            for (version, error) in [
                ("1.2.4", "version does not match"),
                ("1.2.3", "code failed to satisfy"),
            ] {
                let rejected = bundle_install::stage_app(
                    &root,
                    &source,
                    TrustPolicy::SignedRelease {
                        team_id: &"A".repeat(10),
                        bundle_id: ID,
                        expected_version: version,
                    },
                )
                .unwrap_err();
                assert!(rejected.contains(error), "{rejected}");
            }
            // Local relocation admits this fixture, but Gatekeeper does not. No host identity or keychain needed.
            assert!(checked(
                Command::new("/usr/sbin/spctl")
                    .args(["--assess", "--type", "execute"])
                    .arg(&source)
            )
            .is_err());
            let target = root.join("Cito.app");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("original"), "kept").unwrap();
            let gen = bundle_install::directory_generation(&target)
                .unwrap()
                .unwrap();
            let stage =
                || bundle_install::stage_app(&root, &source, TrustPolicy::LocalRelocation).unwrap();
            let admission = admit_start(&root, CITO_VERSION).unwrap();
            let fence = fs::File::open(&*root).unwrap();
            assert!(matches!(
                fence.try_lock(),
                Err(fs::TryLockError::WouldBlock)
            ));
            if let Some(gate) = admission {
                gate.unlock().unwrap();
            }
            fence.try_lock().unwrap();
            fs::create_dir(root.join(WORK)).unwrap();
            assert!(admit_start(&root, CITO_VERSION).is_err());
            assert!(ready_to_publish(stage(), approval(b""), deadline())
                .unwrap()
                .is_none());
            assert!(!fs::read_dir(&root).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".Cito-")));
            assert_eq!(
                bundle_install::directory_generation(&target).unwrap(),
                Some(gen)
            );
            let staged = ready_to_publish(stage(), approval(b"restart\n"), deadline())
                .unwrap()
                .unwrap();
            let error = publish_and_start(staged, &target, gen, "1.2.3", &root, deadline(), start)
                .unwrap_err();
            assert!(error.to_string().contains("version mismatch"), "{error}");
            assert_eq!(
                bundle_install::directory_generation(&target).unwrap(),
                Some(gen)
            );
            assert_eq!(fs::read(target.join("original")).unwrap(), b"kept");
            assert!(!fs::read_dir(&root).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".Cito-")));
            assert!(admit_start(&root, "1.2.2").is_err());
            let error =
                publish_and_start(stage(), &target, gen, "1.2.2", &root, deadline(), |_| {
                    Err(io::Error::other("launcher unavailable"))
                })
                .unwrap_err();
            assert!(error.to_string().contains("launcher unavailable"));
            assert!(admit_start(&root, "1.2.2").is_err());
            assert_eq!(
                bundle_install::directory_generation(&target).unwrap(),
                Some(gen)
            );
            // Force first startup before the publishing helper resumes from launch.
            let (_displaced, mut setup) =
                publish_and_start(stage(), &target, gen, "1.2.2", &root, deadline(), |app| {
                    assert!(admit_start(&root, "1.2.1").is_err());
                    assert!(admit_start(&root, "1.2.2").unwrap().is_none());
                    let _first_owner = setup::acquire_daemon_owner(&root).unwrap();
                    start(app)
                })
                .unwrap();
            assert!(setup.wait().unwrap().success());
            assert!(admit_start(&root, "1.2.2").unwrap().is_none());
            assert!(admit_start(&root, "1.2.1").is_err());
            fence.unlock().unwrap();
            drop(fence);
            assert!(admit_start(&root, "1.2.1").unwrap().is_some());
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };
    pub(in crate::core) fn sandbox() -> crate::core::hub::TestDirectory {
        let dir =
            crate::core::hub::TestDirectory(env::temp_dir().join(crate::support::random_uuid_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }
    pub(super) fn serve(
        responses: Vec<(String, String)>,
    ) -> (Url, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/releases/latest",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let handle = thread::spawn(move || {
            responses
                .into_iter()
                .map(|(request, response)| {
                    let (mut sock, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(&sock);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    assert_eq!(line.trim_end(), format!("{request} HTTP/1.1"));
                    let mut headers = String::new();
                    while {
                        line.clear();
                        reader.read_line(&mut line).unwrap() > 0 && line != "\r\n"
                    } {
                        headers.push_str(&line);
                    }
                    write!(sock, "HTTP/1.1 {response}").unwrap();
                    headers
                })
                .collect()
        });
        (url, handle)
    }
    #[test]
    fn replacement_observes_failure_written_after_start_or_interrupted_verification() {
        let dir = sandbox();
        let work = dir.join(WORK);
        fs::create_dir(&work).unwrap();
        for message in [Some("Installed runtime plugin generation mismatch"), None] {
            fs::write(work.join(START_VERSION), CITO_VERSION).unwrap();
            let gate = fs::File::open(&*dir).unwrap();
            gate.try_lock().unwrap();
            assert!(admit_start(&dir, CITO_VERSION).unwrap().is_none());
            let watcher = observe_handover(&dir).unwrap();
            assert!(!watcher.is_finished());
            if let Some(error) = message {
                fs::write(work.join(HANDOVER_ERROR), error).unwrap();
            }
            drop(gate);
            let error = watcher.join().unwrap().unwrap_err();
            assert!(
                error.contains(message.unwrap_or("before confirming")),
                "{error}"
            );
            assert!(!work.join(HANDOVER_ERROR).exists());
        }
    }

    #[test]
    fn update_reaper_spawn_failure_terminates_and_reaps_the_helper() {
        use std::{
            os::unix::process::CommandExt,
            process::{Command, Stdio},
        };
        let dir = sandbox();
        let child = Command::new("/bin/sh")
            .args([
                "-c",
                "echo verifying; echo staged; read -r decision; exec /bin/sleep 60",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        let mut verifying = false;
        let error = track_staged_with(
            &dir,
            child,
            || verifying = true,
            |_reap| Err(io::Error::other("thread quota exhausted")),
        )
        .unwrap_err();
        assert!(verifying);
        assert_eq!(
            error,
            "Cannot start update helper reaper: thread quota exhausted"
        );
        // ECHILD distinguishes actual reaping from an exited, owned zombie.
        assert_eq!(
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn cancelled_stage_interrupts_a_partial_progress_line() {
        use std::{
            io::BufReader,
            os::unix::process::CommandExt,
            process::{Command, Stdio},
        };
        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf partial; read decision"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let deadline = std::time::Instant::now() + Duration::from_millis(100);
        let result = read_stage_line(
            &mut reader,
            &mut String::new(),
            || std::time::Instant::now() >= deadline,
            None,
        );
        crate::support::teardown_child_group(&mut child).unwrap();
        assert!(result.unwrap_err().contains("cancelled"));
    }

    #[test]
    fn incomplete_work_cleanup_keeps_unknown_contents_but_settles_the_cache() {
        let dir = sandbox();
        let _lock = try_lock(&dir).unwrap();
        let mount = dir.join(WORK).join("mount");
        fs::create_dir_all(&mount).unwrap();
        fs::write(mount.join("keep"), "not our files").unwrap();
        fs::write(dir.join(WORK).join(HANDOVER_ERROR), "old failure").unwrap();
        for name in [CACHE, "update-check.json.tmp-1"] {
            fs::write(dir.join(name), []).unwrap();
        }
        let error = purge_locked(&dir).unwrap_err();
        assert!(error.contains(mount.to_str().unwrap()), "{error}");
        assert!(mount.join("keep").exists());
        assert!(!dir.join(WORK).join(HANDOVER_ERROR).exists());
        for name in [LOCK, CACHE, "update-check.json.tmp-1"] {
            assert!(!dir.join(name).exists());
        }
    }

    #[test]
    fn redirected_release_round_trip_and_conditional_check_at_24_hours() {
        let dir = sandbox();
        let (latest,server)=serve(vec![("HEAD /releases/latest".into(),"302 Found\r\nLocation: /releases/tag/v1.2.3\r\nETag: \"release\"\r\nContent-Length: 0\r\n\r\n".into()),("HEAD /releases/latest".into(),"304 Not Modified\r\n\r\n".into())]);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let (release, age) = discover(&dir, &latest, 10, deadline).unwrap();
        assert_eq!(age, Duration::ZERO);
        let cache = || crate::support::read_json(&dir.join(CACHE)).unwrap();
        assert_eq!(
            cache(),
            json!({"checked_at_ms":10,"latest_version":"1.2.3","release_url":latest.join("tag/v1.2.3").unwrap().as_str(),"etag":"\"release\""})
        );
        assert_eq!(
            discover(&dir, &latest, 10 + DAY_MS - 1, deadline).unwrap(),
            (release.clone(), Duration::from_millis(DAY_MS - 1))
        );
        assert_eq!(cache()["checked_at_ms"], 10);
        assert_eq!(
            discover(&dir, &latest, 10 + DAY_MS, deadline).unwrap(),
            (release, Duration::ZERO)
        );
        assert_eq!(cache()["checked_at_ms"], 10 + DAY_MS);
        let requests = server.join().unwrap();
        assert!(requests[1]
            .to_ascii_lowercase()
            .contains("if-none-match: \"release\""));
        assert!(tagged(&latest, "https://example.org/releases/tag/v1.2.3").is_err());
        assert!(tagged(&latest, "tag/v1.2.3-rc.1").is_err());
    }
    #[test]
    fn dev_executable_is_unmanaged_before_release_discovery() {
        let dir = sandbox().join("absent");
        let (owner, result) = check_update(&dir);
        assert_eq!(
            owner,
            InstallOwnership::Unmanaged(UnmanagedReason::UnsignedOrDevBuild)
        );
        assert_eq!(result.unwrap(), (UpdateState::Unmanaged, Duration::ZERO));
        assert!(!dir.exists());
    }

    #[test]
    fn major_update_needs_confirmation_but_homebrew_never_self_installs() {
        let latest = Url::parse(LATEST).unwrap();
        let next = |v: &str| tagged(&latest, &format!("tag/v{v}")).unwrap();
        let major = parse_semver(CITO_VERSION).unwrap()[0]
            .1
            .parse::<u64>()
            .unwrap();
        let same = next(&format!("{major}.999999.0"));
        let available = |r: Release| state(InstallOwnership::StandaloneManaged, r).unwrap();
        assert!(available(same.clone())
            .admit(&same.latest_version, false)
            .is_ok());
        assert!(available(same.clone()).admit("0.0.0", true).is_err());
        let jump = next(&format!("{}.0.0", major + 1));
        assert!(available(jump.clone())
            .admit(&jump.latest_version, false)
            .is_err());
        assert!(available(jump.clone())
            .admit(&jump.latest_version, true)
            .is_ok());
        assert!(state(InstallOwnership::HomebrewManaged, jump.clone())
            .unwrap()
            .admit(&jump.latest_version, true)
            .is_err());
        assert!(matches!(
            state(InstallOwnership::StandaloneManaged, next(CITO_VERSION)).unwrap(),
            UpdateState::Current(_)
        ));
        assert!(matches!(
            state(InstallOwnership::StandaloneManaged, same).unwrap(),
            UpdateState::Available(_)
        ));
        assert!(matches!(
            state(InstallOwnership::StandaloneManaged, jump.clone()).unwrap(),
            UpdateState::ConfirmationRequired(_)
        ));
        assert!(matches!(
            state(InstallOwnership::HomebrewManaged, jump).unwrap(),
            UpdateState::HomebrewAvailable(_)
        ));
    }
}
