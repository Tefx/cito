//! Finder launch only. The source grants cleanup authority, not the destination.
use super::{
    bundle_install::{
        checked, directory_generation, identity, isolated_command, lock_destination, publish_app,
        stage_app, standalone, Generation, TrustPolicy,
    },
    removal::{acquire_daemon_owner, daemon_control_config},
};
use crate::{
    plugins::{
        self, resolve_state_and_config_paths, NativeConfig, RELOCATION_LOCK, RELOCATION_START,
    },
    support::{self, FileLock, VerifiedProcess},
};
use std::{
    env,
    ffi::{CStr, CString, OsStr},
    fs,
    io::{self, Read, Seek},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq)]
enum Origin {
    InstalledOrBypass,
    ReadOnlyOrTranslocatedMount(Option<PathBuf>),
    WritableTransientFolder,
}

fn classify(app: &Path, home: &Path, readonly: bool, mount: &Path, volumes: &Path) -> Origin {
    if app.extension() != Some(OsStr::new("app")) {
        return Origin::InstalledOrBypass;
    }
    if readonly {
        let installer = app == mount.join("Cito.app")
            && mount.parent() == Some(volumes)
            && fs::read_link(mount.join("Applications"))
                .is_ok_and(|link| link.as_os_str() == "/Applications");
        Origin::ReadOnlyOrTranslocatedMount(installer.then(|| mount.to_owned()))
    } else if ["Downloads", "Desktop"].iter().any(|dir| {
        let path = home.join(dir);
        app.starts_with(&path) || path.canonicalize().is_ok_and(|p| app.starts_with(p))
    }) {
        Origin::WritableTransientFolder
    } else {
        Origin::InstalledOrBypass
    }
}

fn origin(app: &Path, home: &Path) -> io::Result<Origin> {
    let path = CString::new(app.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: statfs initializes the entire result, including the terminated mount name, on success.
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    let mount = unsafe { CStr::from_ptr(stat.f_mntonname.as_ptr()) };
    Ok(classify(
        app,
        home,
        stat.f_flags & libc::MNT_RDONLY as u32 != 0,
        Path::new(OsStr::from_bytes(mount.to_bytes())),
        Path::new("/Volumes"),
    ))
}

fn destination(
    system: &Path,
    home: &Path,
    writable: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<(PathBuf, Option<Generation>)> {
    let target = system.join("Cito.app");
    if let Some(id) = directory_generation(&target)? {
        return Ok((target, Some(id)));
    }
    match writable(system) {
        Ok(()) => Ok((target, None)),
        Err(e) if matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => {
            let apps = home.join("Applications");
            fs::create_dir_all(&apps)?;
            let target = apps.join("Cito.app");
            let selected = directory_generation(&target)?;
            Ok((target, selected))
        }
        Err(e) => Err(e),
    }
}

fn writable(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn unmount_after_exit(mount: &Path, id: (u64, u64)) {
    // Only the system shell and diskutil survive the source process; neither uses
    // its cwd, binary, or descriptors. A busy or replaced mount stays in place.
    if let Ok(mut child) = standalone(Path::new("/bin/sh")) {
        const AFTER_EXIT: &str = r#"
            remaining=30
            while kill -0 "$1" 2>/dev/null; do
                [ "$remaining" -gt 0 ] || exit 0
                remaining=$((remaining - 1)); /bin/sleep 1
            done
            [ "$(/usr/bin/stat -f '%d:%i' "$2")" = "$3" ] || exit 0
            [ "$(/usr/bin/readlink "$2/Applications")" = /Applications ] || exit 0
            exec /usr/sbin/diskutil unmount "$2"
        "#;
        let _ = child
            .args(["-c", AFTER_EXIT, "cito-unmount"])
            .arg(std::process::id().to_string())
            .arg(mount)
            .arg(format!("{}:{}", id.0, id.1))
            .spawn();
    }
}

pub(super) fn intercept() -> Result<bool, String> {
    if env::var("CITO_DISABLE_UI").as_deref() == Ok("1") {
        return Ok(false);
    }
    #[cfg(any(test, debug_assertions))]
    if env::var("CITO_UI_HEADLESS").as_deref() == Ok("1") {
        return Ok(false);
    }
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| e.to_string())?;
    let Some(app) = plugins::native_app_bundle(&exe) else {
        return Ok(false);
    };
    handle_bundle_launch(app, Path::new("/Applications"), |mode, detail, topic| {
        let output = Command::new(app.join("Contents/Helpers/cito-ui"))
            .args(["--relocation-alert", mode, detail, topic])
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!("Cito installation alert failed: {}", output.status));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    })
}

struct LaunchReceipt {
    pid: u32,
    start: String,
    profile: Generation,
}

impl LaunchReceipt {
    fn read(mut file: fs::File) -> Result<Option<Self>, String> {
        file.rewind().map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(4097)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 4096 || (!bytes.is_empty() && !bytes.ends_with(b"\n")) {
            return Err("Invalid installed launcher receipt".into());
        }
        // A retry can replace a child that was already reaped by the launcher.
        bytes
            .strip_suffix(b"\n")
            .and_then(|lines| lines.rsplit(|b| *b == b'\n').next())
            .map(|line| {
                serde_json::from_slice(line).map(|(pid, start, profile)| Self {
                    pid,
                    start,
                    profile,
                })
            })
            .transpose()
            .map_err(|e| e.to_string())
    }

    fn live(&self) -> bool {
        support::process_instance_matches(self.pid, &self.start)
    }

    fn settle(&self, config: &NativeConfig, executable: &Path) -> Result<(), String> {
        let process = VerifiedProcess::open(self.pid, &self.start)?;
        plugins::verify_daemon_instance(self.pid, &self.start, Some(config))?;
        if support::process_executable_path(self.pid).as_deref() != Some(executable) {
            return Err("Installed daemon executable changed before rollback".into());
        }
        if let Err(error) = process.terminate() {
            if !process.wait_until(Instant::now())? {
                return Err(error);
            }
        }
        if !process.wait_until(Instant::now() + Duration::from_secs(5))? {
            return Err("Installed daemon did not settle before rollback".into());
        }
        Ok(())
    }
}

pub(super) fn ensure_installed_daemon(config: &NativeConfig) -> Result<(), String> {
    if env::var(RELOCATION_START).as_deref() != Ok("launcher") {
        return plugins::ensure_daemon(config);
    }
    plugins::ensure_daemon_reporting(config, |pid| {
        let start = support::process_start(pid).ok_or("Cannot identify launched daemon")?;
        let profile = identity(&config.state_dir).map_err(|e| e.to_string())?;
        let receipt = serde_json::to_string(&(pid, start, profile)).map_err(|e| e.to_string())?;
        crate::core::cli::write_stdout(format_args!("{receipt}\n"))
    })
}

/// Handle a desktop launch using the caller's system Applications directory and
/// one-shot UI. A false result continues the ordinary in-place launch.
pub fn handle_bundle_launch(
    app: &Path,
    system: &Path,
    alert: impl Fn(&str, &str, &str) -> Result<String, String>,
) -> Result<bool, String> {
    let (state, config_path, home) = resolve_state_and_config_paths()?;
    let home = home.canonicalize().map_err(|e| e.to_string())?;
    let app = app.canonicalize().map_err(|e| e.to_string())?;
    let origin = origin(&app, &home).map_err(|e| e.to_string())?;
    let mode = match origin {
        Origin::InstalledOrBypass => return Ok(false),
        Origin::WritableTransientFolder => "writable",
        Origin::ReadOnlyOrTranslocatedMount(_) => "readonly",
    };
    super::staging::check_staging_paths(&state)?;
    let path = state.join(RELOCATION_LOCK);
    let lock = FileLock::try_acquire_exclusive(&path)?;
    let (dev, ino) = identity(&path).map_err(|e| e.to_string())?;
    // The lock inode scopes this attention hint across bundle copies and profile aliases.
    let topic = format!("user.uid.{}.cito.relocation.{dev}.{ino}", unsafe {
        libc::getuid()
    });
    let Some(_lock) = lock else {
        checked(Command::new("/usr/bin/notifyutil").args(["-p", &topic]))?;
        return Ok(true);
    };
    let alert = |mode: &str, detail: &str| alert(mode, detail, &topic);
    let id = identity(&app).map_err(|e| e.to_string())?;
    let mount = match &origin {
        Origin::ReadOnlyOrTranslocatedMount(Some(m)) => identity(m).ok().map(|id| (m, id)),
        _ => None,
    };
    match alert(mode, "")?.as_str() {
        "quit" => return Ok(true),
        "open_here" if origin == Origin::WritableTransientFolder => return Ok(false),
        "move" => (),
        _ => return Err("Invalid response from the installation alert".into()),
    }
    let install = || -> Result<_, String> {
        if identity(&app).ok() != Some(id) {
            return Err("The original application changed before installation".into());
        }
        let (target, selected) = destination(system, &home, writable).map_err(destination_error)?;
        let parent = target
            .parent()
            .unwrap()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let target = parent.join("Cito.app");
        if parent.starts_with(&app) || app.starts_with(&target) {
            return Err("Source and destination overlap".into());
        }
        // An existing system installation cannot fall back to the user's Applications folder.
        writable(&parent).map_err(destination_error)?;
        let destination_lock = lock_destination(&parent)?;
        super::bundle_install::managed_target(&app)?;
        if super::bundle_install::managed_target(&target)? != selected {
            return Err("Application destination changed before staging".into());
        }
        super::bundle_install::clean_interrupted_stages(&parent)?;
        let stage = stage_app(&parent, &app, TrustPolicy::LocalRelocation)?;
        let config = daemon_control_config(&state, &config_path, &home, None)?;
        let update = crate::core::update_work::try_lock(&state)?;
        let old = plugins::probe_daemon_health(&config);
        let outgoing = selected.map(|_| lock_destination(&target)).transpose()?;
        if outgoing.is_some() {
            super::bundle_install::refuse_peer_daemons(
                &target,
                old.as_ref().map(|d| d.pid as u32),
            )?;
        }
        if let Some(daemon) = old {
            plugins::stop_daemon(&config, &daemon)?;
        }
        let _owner = acquire_daemon_owner(&state)?;
        let profile = identity(&state).map_err(|e| e.to_string())?;
        let published = publish_app(stage, &target, selected)?;
        Ok((
            target,
            config,
            profile,
            published,
            destination_lock,
            outgoing,
            update,
        ))
    };
    let (target, config, profile, published, _destination_lock, _outgoing, _update) = install()
        .inspect_err(|detail| {
            let _ = alert("error", detail);
        })?;
    let check_profile = || {
        if identity(&state).ok() == Some(profile) {
            Ok(())
        } else {
            Err("Profile changed during application installation".to_owned())
        }
    };
    let executable = target.join("Contents/Helpers/cito-native");
    let mut receipt_file = None;
    let launched = (|| -> Result<(), String> {
        published.check_current()?;
        check_profile()?;
        let receipt = published
            .create_launch_receipt()
            .map_err(|e| e.to_string())?;
        let mut cmd =
            isolated_command(&target.join("Contents/MacOS/Cito")).map_err(|e| e.to_string())?;
        cmd.args(["setup", "--open-app"])
            .env(RELOCATION_START, "launcher")
            .stdout(receipt.try_clone().map_err(|e| e.to_string())?);
        receipt_file = Some(receipt);
        let output = support::run_piped_command(cmd, None, Duration::from_secs(15), [0; 2], None)
            .map_err(|e| format!("Cannot run installed launcher: {e}"))?
            .ok_or("Installed launcher timed out")?;
        if !output.status.success() {
            return Err(format!("Installed launcher failed: {}", output.status));
        }
        Ok(())
    })();
    let receipt = receipt_file.map_or(Ok(None), LaunchReceipt::read);
    let verified = launched.and_then(|()| {
        published.check_current()?;
        check_profile()?;
        if receipt
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .is_some_and(|child| {
                child.profile == profile
                    && plugins::probe_daemon_health(&config)
                        .is_some_and(|d| d.pid as u32 == child.pid)
                    && support::process_executable_path(child.pid).as_deref() == Some(&executable)
                    && child.live()
            })
        {
            Ok(())
        } else {
            Err("Installed daemon health could not be confirmed".into())
        }
    });
    if let Err(error) = verified {
        // The launcher's spawn receipt, not HTTP, grants rollback stop authority.
        // Reused or concurrently started daemons did not come from this launcher.
        let rollback_gate = (|| {
            let bundle = lock_destination(&target)?;
            published.check_current()?;
            check_profile()?;
            let owned = receipt?.filter(LaunchReceipt::live);
            if let Some(child) = owned.as_ref() {
                if child.profile != profile {
                    return Err("Installed launcher used a different profile".into());
                }
            }
            super::bundle_install::refuse_peer_daemons(&target, owned.as_ref().map(|d| d.pid))?;
            if let Some(child) = owned {
                // The process can finish independently while we inspect it.
                if let Err(error) = child.settle(&config, &executable) {
                    if child.live() {
                        return Err(error);
                    }
                }
            }
            let owner = acquire_daemon_owner(&state)?;
            check_profile()?;
            super::bundle_install::refuse_peer_daemons(&target, None)?;
            // Restore only the executable bundle. Never replay a profile preimage.
            Ok((bundle, owner))
        })();
        let detail = match rollback_gate {
            Ok(_locks) => published.rollback_error(error),
            Err(blocked) => published.retain(format!("{error}; rollback blocked: {blocked}")),
        };
        let _ = alert("error", &detail);
        return Err(detail);
    }
    drop(published);
    if origin == Origin::WritableTransientFolder && identity(&app).ok() == Some(id) {
        if let Err(error) = fs::remove_dir_all(&app) {
            eprintln!("Installed Cito; could not remove the original: {error}");
        }
    } else if let Some((path, id)) = mount {
        unmount_after_exit(path, id);
    }
    Ok(true)
}

fn destination_error(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::PermissionDenied {
        format!("Drag Cito to Applications in Finder to authenticate. {error}")
    } else {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::super::publication::{publish_directory_generation, Candidate};
    use super::*;
    use std::os::unix::fs::symlink;

    fn sandbox() -> Candidate {
        let path =
            env::temp_dir().join(format!("cito-relocation-{}", crate::support::random_hex(8)));
        fs::create_dir(&path).unwrap();
        Candidate(path.canonicalize().unwrap())
    }

    #[test]
    fn mount_origin_grants_only_installer_root_ejection() {
        let dir = sandbox();
        let home = &dir.0;
        let volumes = home.join("Volumes");
        let mount = volumes.join("Installer");
        fs::create_dir_all(&mount).unwrap();
        let classify = |app: &Path, mounted: &Path| classify(app, home, true, mounted, &volumes);
        let app = mount.join("Cito.app");
        let readonly = Origin::ReadOnlyOrTranslocatedMount(None);
        assert_eq!(classify(&app, &mount), readonly);
        symlink("/Applications/Other", mount.join("Applications")).unwrap();
        assert_eq!(classify(&app, &mount), readonly);
        fs::remove_file(mount.join("Applications")).unwrap();
        symlink("/Applications", mount.join("Applications")).unwrap();
        assert_eq!(
            classify(&app, &mount),
            Origin::ReadOnlyOrTranslocatedMount(Some(mount.clone()))
        );
        assert_eq!(classify(&mount.join("nested/Cito.app"), &mount), readonly);
        assert_eq!(classify(&app, &volumes), readonly);
        assert_eq!(
            classify(&mount.join("AppTranslocation/id/d/Cito.app"), &mount),
            readonly
        );
        assert_eq!(classify(&home.join("Downloads/Cito.app"), home), readonly);
        assert_eq!(
            classify(&mount.join("cito-native"), &mount),
            Origin::InstalledOrBypass
        );
        assert_eq!(
            origin(
                Path::new("/System/Applications/Utilities/Terminal.app"),
                home
            )
            .unwrap(),
            readonly
        );
    }

    #[test]
    fn writable_origin_respects_component_boundaries() {
        let dir = sandbox();
        for (location, expected) in [
            ("Downloads/nested", true),
            ("Desktop", true),
            ("Downloads.old", false),
            ("Desktop2", false),
            ("Applications", false),
            ("dev", false),
        ] {
            let app = dir.0.join(location).join("Cito.app");
            fs::create_dir_all(&app).unwrap();
            assert_eq!(
                origin(&app, &dir.0).unwrap(),
                if expected {
                    Origin::WritableTransientFolder
                } else {
                    Origin::InstalledOrBypass
                }
            );
        }
        let home = dir.0.join("user");
        fs::create_dir(&home).unwrap();
        symlink(dir.0.join("Downloads"), home.join("Downloads")).unwrap();
        assert_eq!(
            origin(&dir.0.join("Downloads/nested/Cito.app"), &home).unwrap(),
            Origin::WritableTransientFolder
        );
        assert_eq!(
            classify(
                Path::new("/Applications/Cito.app"),
                &dir.0,
                false,
                Path::new("/"),
                Path::new("/Volumes")
            ),
            Origin::InstalledOrBypass
        );
    }

    #[test]
    fn destination_permission_and_publication_races() {
        let dir = sandbox();
        let system = dir.0.join("system");
        fs::create_dir(&system).unwrap();
        let target = system.join("Cito.app");
        let user = dir.0.join("Applications/Cito.app");
        assert!(
            !destination_error(io::Error::from_raw_os_error(libc::EROFS)).contains("authenticate")
        );
        for errno in [libc::EPERM, libc::EACCES] {
            assert!(destination_error(io::Error::from_raw_os_error(errno)).contains("authenticate"));
            assert_eq!(
                destination(&system, &dir.0, |_| Err(io::Error::from_raw_os_error(
                    errno
                )))
                .unwrap(),
                (user.clone(), None)
            );
        }
        assert!(
            destination(&system, &dir.0, |_| Err(io::Error::from_raw_os_error(
                libc::EROFS
            )))
            .is_err()
        );
        let (_, vacant) = destination(&system, &dir.0, writable).unwrap();
        assert!(vacant.is_none());
        fs::create_dir(&target).unwrap();
        assert_eq!(
            destination(&system, &dir.0, |_| panic!(
                "existing app must not fall back"
            ))
            .unwrap(),
            (target.clone(), Some(identity(&target).unwrap()))
        );
        let stage = system.join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("new"), "new").unwrap();
        assert!(publish_directory_generation(&stage, &target, vacant.is_some()).is_err());
        assert!(!target.join("new").exists());
        fs::write(target.join("old"), "old").unwrap();
        publish_directory_generation(&stage, &target, true).unwrap();
        assert!(target.join("new").exists() && stage.join("old").exists());
    }
}
