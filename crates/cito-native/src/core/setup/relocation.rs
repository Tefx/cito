//! Finder launch only. The source grants cleanup authority, not the destination.
use super::{
    bundle_install::{
        checked, directory_generation, identity, lock_destination, publish_app, stage_app,
        standalone, Generation, TrustPolicy,
    },
    removal::{acquire_daemon_owner, daemon_control_config},
};
use crate::{
    plugins::{self, resolve_state_and_config_paths, RELOCATION_LOCK},
    support::FileLock,
};
use std::{
    env,
    ffi::{CStr, CString, OsStr},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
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
        if let Some(daemon) = plugins::probe_daemon_health(&config) {
            plugins::stop_daemon(&config, &daemon)?;
        }
        {
            let _owner = acquire_daemon_owner(&state)?;
            drop(publish_app(stage, &target, selected)?);
        }
        Ok((target, config, destination_lock))
    };
    let (target, config, _destination_lock) = install().inspect_err(|detail| {
        let _ = alert("error", detail);
    })?;
    let launched = standalone(&target.join("Contents/MacOS/Cito"))
        .and_then(|mut cmd| cmd.args(["setup", "--open-app"]).status());
    if !launched.is_ok_and(|status| status.success())
        || !plugins::probe_daemon_health(&config)
            .and_then(|h| crate::support::process_executable_path(h.pid as u32))
            .is_some_and(|path| {
                target
                    .join("Contents/Helpers/cito-native")
                    .canonicalize()
                    .is_ok_and(|installed| installed == path)
            })
    {
        let detail = installed_notice(&target);
        let _ = alert("installed", &detail);
        return Err(detail);
    }
    if origin == Origin::WritableTransientFolder && identity(&app).ok() == Some(id) {
        if let Err(error) = fs::remove_dir_all(&app) {
            eprintln!("Installed Cito; could not remove the original: {error}");
        }
    } else if let Some((path, id)) = mount {
        unmount_after_exit(path, id);
    }
    Ok(true)
}

fn installed_notice(target: &Path) -> String {
    format!(
        "Cito is installed at {}. Open it there to finish setup.",
        target.display()
    )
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
        for selected in [&target, &user] {
            assert!(installed_notice(selected).contains(selected.to_str().unwrap()));
        }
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
