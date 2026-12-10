//! Stable release discovery and installation. Call these blocking operations off the daemon loop.
use super::plugins::{parse_semver, CITO_VERSION};
use crate::support::{atomic_write_with_mode, now_ms, FileLock};
use serde_json::{json, Value};
use std::{env, fs, io, path::Path, time::Duration};
use url::Url;

pub(crate) const LOCK: &str = "update.lock";
pub(crate) const CACHE: &str = "update-check.json";
pub(crate) const WORK: &str = "update-work";
const START_VERSION: &str = "start-version";
const HANDOVER_ERROR: &str = "handover-error";
const LATEST: &str = "https://github.com/Tefx/cito/releases/latest";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOwnership {
    Unmanaged,
    HomebrewManaged,
    StandaloneManaged,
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
        InstallOwnership::Unmanaged => UpdateState::Unmanaged,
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

pub(crate) fn try_lock(dir: &Path) -> Result<FileLock, String> {
    FileLock::try_acquire_exclusive(&dir.join(LOCK))?.ok_or_else(|| "Update in progress".into())
}

/// Only the updater takes this directory lock exclusively, from final daemon identity
/// selection through verification. A published replacement may bootstrap while it is held.
pub(super) fn admit_start(dir: &Path, version: &str) -> Result<Option<fs::File>, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let gate = fs::File::open(dir).map_err(|e| e.to_string())?;
    match gate.try_lock_shared() {
        Ok(()) => Ok(Some(gate)),
        Err(fs::TryLockError::WouldBlock) => {
            if fs::read(dir.join(WORK).join(START_VERSION)).is_ok_and(|v| v == version.as_bytes()) {
                Ok(None)
            } else {
                Err("Update handover in progress".into())
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

fn if_present(result: io::Result<()>) -> Result<(), String> {
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

pub(super) fn clear_work(dir: &Path) -> Result<(), String> {
    // Never recurse through a leftover mount if the OS refused to detach it.
    let work = dir.join(WORK);
    if work.is_symlink() {
        return if_present(fs::remove_file(work));
    }
    let mount = work.join("mount");
    let image = work.join("release.dmg");
    let image_cleanup = || {
        #[cfg(target_os = "macos")]
        mac::recover_mount(&mount, &image)?;
        if_present(fs::remove_dir(&mount)).map_err(|e| format!("{}: {e}", mount.display()))?;
        if_present(fs::remove_file(image))
    };
    // Keep a busy mount and its backing image, but finish independent removals.
    image_cleanup()
        .and(if_present(fs::remove_file(work.join(START_VERSION))))
        .and(if_present(fs::remove_file(work.join(HANDOVER_ERROR))))
        .and(if_present(fs::remove_dir(work)))
}

/// Caller holds update.lock across the entire reset. Unlink it only after settling
/// the cache and staging work, even if the OS refused to detach the disk image.
pub(crate) fn purge_locked(dir: &Path) -> Result<(), String> {
    let mut failures = Vec::new();
    let mut settle = |result: Result<(), String>| {
        if let Err(e) = result {
            failures.push(e);
        }
    };
    settle(clear_work(dir));
    match fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(e)
                        if e.file_name()
                            .as_encoded_bytes()
                            .starts_with(b"update-check.json.tmp-") =>
                    {
                        settle(if_present(fs::remove_file(e.path())))
                    }
                    Err(e) => settle(Err(e.to_string())),
                    _ => (),
                }
            }
        }
        Err(e) => settle(Err(e.to_string())),
    }
    settle(if_present(fs::remove_file(dir.join(CACHE))));
    settle(if_present(fs::remove_file(dir.join(LOCK))));
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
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

fn discover(dir: &Path, latest: &Url, now: u64) -> Result<(Release, Duration), String> {
    let path = dir.join(CACHE);
    if path.is_symlink() {
        return Err("Release cache must not be a symlink".into());
    }
    let cache = fs::read(&path)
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
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(10))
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
    if let Some((ownership, _, _)) = mac::running() {
        return ownership;
    }
    InstallOwnership::Unmanaged
}

pub fn check_update(dir: &Path) -> (InstallOwnership, Result<(UpdateState, Duration), String>) {
    let owner = install_ownership();
    let checked = || {
        if owner == InstallOwnership::Unmanaged {
            return Ok((UpdateState::Unmanaged, Duration::ZERO));
        }
        let _lock = try_lock(dir)?;
        let (release, age) = discover(dir, &endpoint()?, now_ms())?;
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
    mut child: std::process::Child,
    verifying: impl FnOnce(),
) -> Result<StagedUpdate, String> {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let input = child.stdin.take().expect("piped update helper stdin");
    let ack = reader.read_line(&mut line).and_then(|_| {
        if line.trim_end() == "verifying" {
            verifying();
            line.clear();
            reader.read_line(&mut line)?;
        }
        Ok(())
    });
    let staged = ack.is_ok() && line.trim_end() == "staged";
    let dir = dir.to_owned();
    let reaper = std::thread::spawn(move || {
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
            Err(take_handover_error(&dir)?.unwrap_or_else(|| {
                if detail.trim_end().is_empty() {
                    format!("Update handover helper exited: {exit}")
                } else {
                    detail.trim_end().to_owned()
                }
            }))
        }
    });
    ack.map_err(|e| e.to_string())?;
    if staged {
        Ok((input, reaper))
    } else {
        Err(format!("Update was not staged: {}", line.trim_end()))
    }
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
            if let Some(error) = take_handover_error(&dir)? {
                Err(error)
            } else if dir
                .join(WORK)
                .join(START_VERSION)
                .try_exists()
                .map_err(|e| e.to_string())?
            {
                Err("Update helper exited before confirming handover".into())
            } else {
                Ok(())
            }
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
            if_present(fs::remove_file(path))?;
            Ok(Some(error))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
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
            bundle_install::{self, checked, TrustPolicy},
            Candidate,
        },
    };
    use sha2::{Digest, Sha256};
    use std::{
        ffi::CString,
        io::{Read, Write},
        os::unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt},
        },
        path::PathBuf,
        process::{Command, Stdio},
    };
    const ASSET: &str = "Cito-macos-arm64.dmg";
    const CAP: u64 = 64 * 1024 * 1024;
    const ID: &str = "one.tefx.cito";
    type Error = Box<dyn std::error::Error>;

    fn disk_command(
        mut cmd: Command,
        input: Option<&[u8]>,
        deadline: std::time::Instant,
    ) -> Result<Vec<u8>, String> {
        let remaining = deadline
            .checked_duration_since(std::time::Instant::now())
            .ok_or("Disk image command timed out")?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out =
            crate::support::run_piped_command(cmd, input, remaining, [4 << 20, 64 << 10], None)?
                .ok_or("Disk image command timed out")?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stderr = stderr.trim();
            if !stderr.is_empty() {
                return Err(format!("{}: {stderr}", out.status));
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stdout = stdout.trim();
            Err(if stdout.is_empty() {
                out.status.to_string()
            } else {
                format!("{}: {stdout}", out.status)
            })
        }
    }

    // plutil has already parsed and serialized the plist. Unwrap only its root value.
    fn plist_root(xml: &[u8]) -> Option<&str> {
        let (_, plist) = std::str::from_utf8(xml).ok()?.split_once("<plist")?;
        let (_, root) = plist.split_once('>')?;
        Some(root.trim_end().strip_suffix("</plist>")?.trim())
    }

    fn plist_string(xml: &[u8]) -> Option<String> {
        let root = plist_root(xml)?;
        if root == "<string/>" {
            return Some(String::new());
        }
        let mut rest = root.strip_prefix("<string>")?.strip_suffix("</string>")?;
        let mut decoded = String::with_capacity(rest.len());
        // Read references from the original text, never from the decoded output.
        while let Some((text, reference)) = rest.split_once('&') {
            decoded.push_str(text);
            let (entity, tail) = reference.split_once(';')?;
            decoded.push(match entity {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "apos" => '\'',
                "quot" => '"',
                _ => {
                    let number = entity.strip_prefix('#')?;
                    let (digits, radix) =
                        number.strip_prefix('x').map_or((number, 10), |n| (n, 16));
                    if !digits.chars().all(|c| c.is_digit(radix)) {
                        return None;
                    }
                    char::from_u32(u32::from_str_radix(digits, radix).ok()?)?
                }
            });
            rest = tail;
        }
        decoded.push_str(rest);
        Some(decoded)
    }

    fn image_owns_mount(
        plist: &[u8],
        source: &Path,
        target: &Path,
        deadline: std::time::Instant,
    ) -> Result<bool, String> {
        // xml1 supports both collections and strings on older macOS versions.
        let extract = |key: &str| {
            let mut cmd = Command::new("/usr/bin/plutil");
            cmd.args(["-extract", key, "xml1", "-o", "-", "-"]);
            disk_command(cmd, Some(plist), deadline)
        };
        let images = extract("images")?;
        if !plist_root(&images)
            .is_some_and(|root| root.starts_with("<array>") || root == "<array/>")
        {
            return Err("Invalid disk image inventory".into());
        }
        let extract_optional = |key: &str| match extract(key) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.contains("No value at that key path") => Ok(None),
            Err(e) => Err(e),
        };
        let path_matches = |key: &str, expected: &Path| -> Result<bool, String> {
            let path = extract_optional(key)?.as_deref().and_then(plist_string);
            Ok(path.is_some_and(|path| {
                fs::canonicalize(Path::new(&path)).is_ok_and(|p| p == expected)
            }))
        };
        // The shared command deadline bounds the scan even for large inventories.
        for i in 0.. {
            let image = format!("images.{i}");
            if extract_optional(&image)?.is_none() {
                break;
            }
            if !path_matches(&format!("{image}.image-path"), source)? {
                continue;
            }
            for j in 0.. {
                let entity = format!("{image}.system-entities.{j}");
                if extract_optional(&entity)?.is_none() {
                    break;
                }
                if path_matches(&format!("{entity}.mount-point"), target)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub(super) fn recover_mount(mount: &Path, image: &Path) -> Result<(), String> {
        let meta = match fs::symlink_metadata(mount) {
            Ok(m) if m.is_dir() => m,
            Ok(_) => {
                return Err(format!(
                    "Not a staging mount directory: {}",
                    mount.display()
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        let parent_dev = fs::metadata(mount.parent().unwrap())
            .map_err(|e| e.to_string())?
            .dev();
        if meta.dev() == parent_dev {
            return Ok(());
        }
        // An active filesystem at the expected path is not necessarily our image.
        let inspect_and_detach = || -> Result<(), String> {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut info = Command::new("/usr/bin/hdiutil");
            info.args(["info", "-plist"]);
            let plist = disk_command(info, None, deadline)?;
            if !fs::symlink_metadata(image).is_ok_and(|m| m.is_file()) {
                return Err("Missing staging disk image".into());
            }
            let source = image.canonicalize().map_err(|e| e.to_string())?;
            let target = mount.canonicalize().map_err(|e| e.to_string())?;
            if !image_owns_mount(&plist, &source, &target, deadline)? {
                return Err("Does not match the staged disk image".into());
            }
            let mut detach = Command::new("/usr/bin/hdiutil");
            detach.arg("detach").arg(mount);
            disk_command(detach, None, deadline)?;
            Ok(())
        };
        let detach = inspect_and_detach();
        match fs::symlink_metadata(mount) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Ok(m) if m.dev() == parent_dev => Ok(()),
            Err(e) => Err(format!("Cannot verify detach of {}: {e}", mount.display())),
            Ok(_) => Err(format!(
                "Still mounted at {}: {}",
                mount.display(),
                detach
                    .err()
                    .unwrap_or_else(|| "detach did not release the mount".into())
            )),
        }
    }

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

    fn ownership(app: &Path, home: &Path, casks: &[&Path], writable: bool) -> InstallOwnership {
        // A Homebrew app artifact is moved to --appdir; its versioned Caskroom
        // symlink (or the installed binary artifact receipt) identifies the destination.
        let owns = |cask: &&Path| {
            if app.starts_with(cask) {
                return true;
            }
            let executable = app.join("Contents/MacOS/Cito");
            fs::read_dir(cask)
                .into_iter()
                .flatten()
                .flatten()
                .any(|version| {
                    version
                        .path()
                        .join("Cito.app")
                        .canonicalize()
                        .is_ok_and(|path| path == app)
                })
                || crate::support::read_json(&cask.join(".metadata/INSTALL_RECEIPT.json"))
                    .ok()
                    .is_some_and(|receipt| {
                        receipt["uninstall_artifacts"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|artifact| artifact["binary"][0].as_str())
                            .any(|path| {
                                Path::new(path)
                                    .canonicalize()
                                    .is_ok_and(|p| p == executable)
                            })
                    })
        };
        if casks.iter().any(owns) {
            return InstallOwnership::HomebrewManaged;
        }
        if app != Path::new("/Applications/Cito.app") && app != home.join("Applications/Cito.app") {
            return InstallOwnership::Unmanaged;
        }
        if !writable {
            InstallOwnership::HomebrewManaged
        } else {
            InstallOwnership::StandaloneManaged
        }
    }

    pub(super) fn running() -> Option<(InstallOwnership, PathBuf, String)> {
        let exe = env::current_exe().ok()?.canonicalize().ok()?;
        let app = exe.ancestors().nth(3)?;
        if exe != app.join("Contents/Helpers/cito-native") || app.file_name()? != "Cito.app" {
            return None;
        }
        let info = checked(
            Command::new("/usr/bin/codesign")
                .args(["--display", "--verbose=4"])
                .arg(app),
        )
        .ok()?;
        let team = team(std::str::from_utf8(&info.stderr).ok()?)?;
        let req = format!("=anchor apple generic and identifier \"{ID}\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team}\"");
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "-R", &req])
                .arg(app),
        )
        .ok()?;
        let parent = CString::new(app.parent()?.as_os_str().as_bytes()).ok()?;
        // SAFETY: parent is a live, NUL-terminated pathname.
        let writable = unsafe { libc::access(parent.as_ptr(), libc::W_OK | libc::X_OK) } == 0;
        let home = PathBuf::from(env::var_os("HOME")?).canonicalize().ok()?;
        Some((
            ownership(
                app,
                &home,
                &[
                    Path::new("/opt/homebrew/Caskroom/cito"),
                    Path::new("/usr/local/Caskroom/cito"),
                ],
                writable,
            ),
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
    ) -> Result<Candidate, Error> {
        let asset = latest.join(&format!("download/v{}/{ASSET}", release.latest_version))?;
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(120))
            .redirects(if latest.scheme() == "https" { 5 } else { 0 })
            .https_only(latest.scheme() == "https")
            .build();
        let mut sidecar = String::new();
        agent
            .get(&format!("{asset}.sha256"))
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
            let response = agent.get(asset.as_str()).call()?;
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
            Ok(bundle_install::stage_app(
                parent,
                &mount.join("Cito.app"),
                TrustPolicy::SignedRelease {
                    team_id: team,
                    bundle_id: ID,
                    expected_version: &release.latest_version,
                },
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
        confirmation: Option<impl io::BufRead>,
    ) -> io::Result<Option<Candidate>> {
        writeln!(io::stdout().lock(), "staged")?;
        if let Some(mut input) = confirmation {
            let mut decision = String::new();
            input.read_line(&mut decision)?;
            if decision != "restart\n" {
                return Ok(None);
            }
        }
        Ok(Some(staged))
    }

    pub(super) fn run(args: &[String]) -> Result<(), String> {
        let (confirm_restart, args) = match args.split_first() {
            Some((flag, rest)) if flag == "--confirm-handover-stdin" => (true, rest),
            _ => (false, args),
        };
        let (version, confirmed) = match args {
            [v] => (v, false),
            [v, c] if c == "--confirm-major" => (v, true),
            _ => return Err("Expected selected update version".into()),
        };
        let run = || -> Result<(), Error> {
            let (dir, _, _) = setup::resolve_state_and_config_paths()?;
            let update = try_lock(&dir)?;
            let (InstallOwnership::StandaloneManaged, app, team) =
                running().ok_or("Unmanaged installation")?
            else {
                return Err("Self-install unavailable".into());
            };
            let parent = app.parent().ok_or("Missing destination parent")?;
            let _destination = bundle_install::lock_destination(parent)?;
            let selected =
                bundle_install::directory_generation(&app)?.ok_or("Missing running bundle")?;
            let latest = endpoint()?;
            let (release, _) = discover(&dir, &latest, now_ms())?;
            let release =
                state(InstallOwnership::StandaloneManaged, release)?.admit(version, confirmed)?;
            let staged = stage(&dir, parent, &latest, &release, &team)?;
            let Some(staged) =
                ready_to_publish(staged, confirm_restart.then(|| io::stdin().lock()))?
            else {
                return Ok(());
            };
            if bundle_install::directory_generation(&app)? != Some(selected)
                || install_ownership() != InstallOwnership::StandaloneManaged
            {
                return Err("Running installation changed while staging".into());
            }
            let config = plugins::load_native_config_only()?;
            let gate = fs::File::open(&dir)?;
            gate.try_lock()
                .map_err(|e| format!("Daemon startup in progress: {e}"))?;
            let work = dir.join(WORK);
            let old = plugins::probe_daemon_health(&config);
            if old.as_ref().is_some_and(|h| {
                h.version.as_deref() != Some(CITO_VERSION)
                    || crate::support::process_executable_path(h.pid as u32).as_deref()
                        != Some(app.join("Contents/Helpers/cito-native").as_path())
            }) {
                return Err("Running daemon does not belong to this release".into());
            }
            if old.is_none() {
                // A foreign or unresponsive listener is not a vacant endpoint.
                std::net::TcpListener::bind(("127.0.0.1", config.daemon_port))?;
            }
            fs::DirBuilder::new().mode(0o700).create(&work)?;
            // The requesting daemon may no longer exist to receive a terminal failure.
            let handover = || -> Result<(), Error> {
                if let Some(old) = &old {
                    plugins::stop_daemon(&config, old)?;
                }
                let handover = publish_and_start(staged, &app, selected, version, &dir, start);
                let (_displaced, mut child) = match handover {
                    Ok(pair) => pair,
                    Err(error) => {
                        if old.is_some()
                            && bundle_install::directory_generation(&app)? == Some(selected)
                        {
                            fs::write(work.join(START_VERSION), CITO_VERSION)?;
                            let _ = start(&app).and_then(|mut c| c.wait());
                        }
                        return Err(error);
                    }
                };
                // Once setup has executed, SQLite migration may have begun. Never downgrade that state.
                if !child.wait()?.success()
                    || !plugins::probe_daemon_health(&config).is_some_and(|h| {
                        h.version.as_deref() == Some(version)
                            && crate::support::process_executable_path(h.pid as u32)
                                == Some(app.join("Contents/Helpers/cito-native"))
                    })
                {
                    return Err("Installed update; new daemon health not confirmed".into());
                }
                verify_runtime(&app, &dir)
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

    fn start(app: &Path) -> io::Result<std::process::Child> {
        bundle_install::standalone(&app.join("Contents/MacOS/Cito"))?
            .args(["setup", "--open-app"])
            .spawn()
    }

    fn publish_and_start(
        staged: Candidate,
        app: &Path,
        selected: bundle_install::Generation,
        version: &str,
        dir: &Path,
        launch: impl FnOnce(&Path) -> io::Result<std::process::Child>,
    ) -> Result<(bundle_install::PublishedApp, std::process::Child), Error> {
        let owner = setup::acquire_daemon_owner(dir)?;
        let published = bundle_install::publish_app(staged, app, Some(selected))?;
        let result = (|| -> Result<_, Error> {
            let out = bundle_install::standalone(&app.join("Contents/MacOS/Cito"))?
                .arg("--version")
                .stdout(Stdio::piped())
                .output()?;
            if !out.status.success()
                || String::from_utf8_lossy(&out.stdout).trim_end() != format!("cito v{version}")
            {
                return Err("Published launcher version mismatch".into());
            }
            fs::write(dir.join(WORK).join(START_VERSION), version)?;
            drop(owner); // The directory fence still admits only the published version.
            match launch(app) {
                Ok(child) => Ok(child),
                Err(error) => {
                    fs::remove_file(dir.join(WORK).join(START_VERSION))?;
                    Err(error.into())
                }
            }
        })();
        match result {
            Ok(child) => Ok((published, child)),
            Err(primary) => {
                published
                    .rollback()
                    .map_err(|e| format!("{primary}; rollback failed: {e}"))?;
                Err(primary)
            }
        }
    }

    fn verify_runtime(app: &Path, dir: &Path) -> Result<(), Error> {
        // Compare against the new signed distribution, not this old helper's version constant.
        let native = app.join("Contents/Helpers/cito-native");
        let roots = plugins::plugin_roots_for_executable(dir, Some(&native));
        let loaded =
            plugins::load_plugins_from_roots(&roots, Some(&dir.join("plugins")), false, |_, _| {
                true
            });
        let staged = plugins::staged_plugins_dir(dir);
        for plugin in loaded.plugins.iter().filter(|p| p.is_builtin) {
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
            if !fs::read_to_string(dir.join("bin").join(name))?
                .lines()
                .any(|line| line == target)
            {
                return Err("Installed CLI shim target mismatch".into());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::super::tests::{sandbox, serve};
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        #[test]
        fn ownership_requires_signed_identity_and_tracks_install_authority() {
            let root = sandbox();
            let home = root.canonicalize().unwrap();
            let app = home.join("Applications/Cito.app");
            let cask = home.join("Caskroom/cito");
            let classify = |p: &Path, w| ownership(p, &home, &[&cask], w);
            assert_eq!(classify(&app, true), InstallOwnership::StandaloneManaged);
            assert_eq!(classify(&app, false), InstallOwnership::HomebrewManaged);
            assert_eq!(
                classify(&root.join("Downloads/Cito.app"), true),
                InstallOwnership::Unmanaged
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
            assert_eq!(install_ownership(), InstallOwnership::Unmanaged);
        }

        #[test]
        fn disk_command_reports_stdout_when_stderr_is_blank() {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            for (stderr, expected) in [(" \n", "stdout detail"), ("stderr detail", "stderr detail")]
            {
                let mut cmd = Command::new("/bin/sh");
                cmd.args([
                    "-c",
                    "printf 'stdout detail\\n'; printf '%s' \"$1\" >&2; exit 1",
                    "sh",
                    stderr,
                ]);
                assert_eq!(
                    disk_command(cmd, None, deadline).unwrap_err(),
                    format!("exit status: 1: {expected}")
                );
            }
        }

        #[test]
        fn plist_string_decodes_references_once_and_preserves_path_whitespace() {
            let decode = |root: &str| {
                plist_string(format!("<plist version=\"1.0\">\n{root}\n</plist>\n").as_bytes())
            };
            assert_eq!(
                decode("<string> &amp;lt;&lt;&gt;&apos;&quot;&#38;&#x1f600; </string>").as_deref(),
                Some(" &lt;<>'\"&😀 ")
            );
            assert_eq!(decode("<string/>").as_deref(), Some(""));
            for root in [
                "<array/>",
                "<string>&bogus;</string>",
                "<string>&#xD800;</string>",
            ] {
                assert_eq!(decode(root), None);
            }
        }

        #[test]
        fn recovery_matches_the_image_and_mount_in_the_same_disk_record() {
            let root = sandbox();
            let paths = ["ours &amp; '<.dmg ", "other.dmg", "ours &lt; '> ", "other"].map(|p| {
                let p = root.join(p);
                fs::create_dir(&p).unwrap();
                p.canonicalize().unwrap()
            });
            let [ours, other, target, foreign] = &paths;
            let escape = |path: &Path| {
                path.to_str()
                    .unwrap()
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('\'', "&apos;")
                    .replace('"', "&quot;")
            };
            let record = |image: &Path, mount: &Path| {
                format!("<dict><key>image-alias</key><data>YQ==</data><key>image-path</key><string>{}</string><key>system-entities</key><array><dict/><dict><key>mount-point</key><data>YQ==</data></dict><dict><key>mount-point</key><string>{}</string></dict></array></dict>", escape(image), escape(mount))
            };
            let owns_mount = |images: &str| {
                let plist = format!(
                    "<plist version=\"1.0\"><dict><key>images</key>{images}</dict></plist>"
                );
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                image_owns_mount(plist.as_bytes(), ours, target, deadline)
            };
            assert!(!owns_mount("<array/>").unwrap());
            assert_eq!(
                owns_mount("<dict><key>nested</key><array/></dict>").unwrap_err(),
                "Invalid disk image inventory"
            );
            assert!(owns_mount(&format!("<array>{}</array>", record(ours, target))).unwrap());
            assert!(owns_mount(&format!(
                "<array><dict/><dict><key>image-path</key><data>YQ==</data></dict><dict><key>image-path</key><string>{}</string></dict>{}</array>",
                escape(ours),
                record(ours, target)
            ))
            .unwrap());
            assert!(!owns_mount(&format!(
                "<array>{}{}</array>",
                record(other, target),
                record(ours, foreign)
            ))
            .unwrap());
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
            let error = stage(&root, &root, &latest, &release, &"A".repeat(10)).unwrap_err();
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
                let error = stage(&root, &root, &latest, &release, &"A".repeat(10)).unwrap_err();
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
            drop(admission);
            fence.try_lock().unwrap();
            fs::create_dir(root.join(WORK)).unwrap();
            assert!(admit_start(&root, CITO_VERSION).is_err());
            assert!(ready_to_publish(stage(), Some(io::empty()))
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
            let staged = ready_to_publish(stage(), Some(&b"restart\n"[..]))
                .unwrap()
                .unwrap();
            let error = publish_and_start(staged, &target, gen, "1.2.3", &root, start).unwrap_err();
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
            let error = publish_and_start(stage(), &target, gen, "1.2.2", &root, |_| {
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
                publish_and_start(stage(), &target, gen, "1.2.2", &root, |app| {
                    assert!(admit_start(&root, "1.2.1").is_err());
                    assert!(admit_start(&root, "1.2.2").unwrap().is_none());
                    let _first_owner = setup::acquire_daemon_owner(&root).unwrap();
                    start(app)
                })
                .unwrap();
            assert!(setup.wait().unwrap().success());
            assert!(admit_start(&root, "1.2.2").unwrap().is_none());
            assert!(admit_start(&root, "1.2.1").is_err());
            drop(fence);
            assert!(admit_start(&root, "1.2.1").unwrap().is_some());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };
    pub(super) fn sandbox() -> crate::core::hub::TestDirectory {
        let dir =
            crate::core::hub::TestDirectory(env::temp_dir().join(crate::plugins::random_uuid_v4()));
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
        fs::write(work.join(START_VERSION), CITO_VERSION).unwrap();
        for message in [Some("Installed runtime plugin generation mismatch"), None] {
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
        let (release, age) = discover(&dir, &latest, 10).unwrap();
        assert_eq!(age, Duration::ZERO);
        let cache = || crate::support::read_json(&dir.join(CACHE)).unwrap();
        assert_eq!(
            cache(),
            json!({"checked_at_ms":10,"latest_version":"1.2.3","release_url":latest.join("tag/v1.2.3").unwrap().as_str(),"etag":"\"release\""})
        );
        assert_eq!(
            discover(&dir, &latest, 10 + DAY_MS - 1).unwrap(),
            (release.clone(), Duration::from_millis(DAY_MS - 1))
        );
        assert_eq!(cache()["checked_at_ms"], 10);
        assert_eq!(
            discover(&dir, &latest, 10 + DAY_MS).unwrap(),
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
