//! Finder launch only. The source grants cleanup authority, not the destination.
use super::{
    acquire_daemon_owner, daemon_control_config, publish_directory_generation,
    resolve_state_and_config_paths, Candidate, RELOCATION_LOCK,
};
use crate::{plugins, support::FileLock};
use std::{
    env,
    ffi::{CStr, CString, OsStr},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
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
    } else if ["Downloads", "Desktop"]
        .iter()
        .any(|dir| app.starts_with(home.join(dir)))
    {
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

fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

type Generation = (u64, u64);

fn directory_generation(target: &Path) -> io::Result<Option<Generation>> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_dir() => Ok(Some((meta.dev(), meta.ino()))),
        Ok(_) => Err(io::Error::other(format!(
            "Not an application directory: {}",
            target.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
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

// Each Applications directory has one Cito destination. Lock its stable inode,
// not the replaceable app or a lock file under one particular user's profile.
fn lock_destination(parent: &Path) -> Result<fs::File, String> {
    let dir = fs::File::open(parent).map_err(|e| e.to_string())?;
    dir.try_lock()
        .map_err(|e| format!("Cannot lock {} for installation: {e}", parent.display()))?;
    Ok(dir)
}

fn publish_app(
    stage: Candidate,
    target: &Path,
    selected: Option<Generation>,
) -> Result<(), String> {
    let candidate = stage.0.join("Cito.app");
    if directory_generation(target).map_err(|e| e.to_string())? != selected {
        return Err(format!(
            "Destination changed during installation: {}",
            target.display()
        ));
    }
    publish_directory_generation(&candidate, target, selected.is_some())?;
    if let Some(expected) = selected {
        finish_exchange(stage, expected)?;
    }
    Ok(())
}

fn finish_exchange(mut stage: Candidate, expected: Generation) -> Result<(), String> {
    let displaced = stage.0.join("Cito.app");
    if identity(&displaced).ok() != Some(expected) {
        // Another writer won between the precheck and SWAP. A second swap could
        // clobber yet another arrival. Leave the displaced object in private staging.
        let retained = std::mem::take(&mut stage.0);
        return Err(format!(
            "Destination changed at publication; displaced item retained at {}",
            retained.join("Cito.app").display()
        ));
    }
    Ok(())
}

fn writable(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn checked(command: &mut Command) -> Result<(), String> {
    let output = command.output().map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{}: {} ({})",
            command.get_program().to_string_lossy(),
            String::from_utf8_lossy(&output.stderr).trim(),
            output.status
        ))
    }
}

// Finder or a shell can pass non-CLOEXEC descriptors. Mark inherited descriptors
// close-on-exec in the child, without closing Rust's private exec-error pipe.
fn standalone(program: &Path) -> io::Result<Command> {
    let mut inherited = Vec::new();
    for entry in fs::read_dir("/dev/fd")? {
        if let Some(fd) = entry?
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|fd| *fd > 2)
        {
            inherited.push(fd);
        }
    }
    let mut cmd = Command::new(program);
    cmd.current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("CITO_UI_BINARY")
        .env_remove("CITO_BUILTIN_PLUGINS_DIR");
    // SAFETY: fcntl and setsid are async-signal-safe; the list was built before fork.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            for &fd in &inherited {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() != Some(libc::EBADF) {
                        return Err(err);
                    }
                }
            }
            Ok(())
        });
    }
    Ok(cmd)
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
    if env::var("CITO_DISABLE_UI").as_deref() == Ok("1")
        || env::var("CITO_UI_HEADLESS").as_deref() == Ok("1")
    {
        return Ok(false);
    }
    let exe = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| e.to_string())?;
    let Some(app) = exe.ancestors().nth(3).filter(|p| {
        p.extension() == Some(OsStr::new("app")) && exe == p.join("Contents/Helpers/cito-native")
    }) else {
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
        let (target, selected) = destination(system, &home, writable).map_err(|e| e.to_string())?;
        let parent = target
            .parent()
            .unwrap()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let target = parent.join("Cito.app");
        if parent.starts_with(&app) || app.starts_with(&target) {
            return Err("Source and destination overlap".into());
        }
        let destination_lock = lock_destination(&parent)?;
        let path = parent.join(format!(".Cito-{}", plugins::try_random_hex(12)?));
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| e.to_string())?;
        // ditto preserves an existing destination directory's mode. Keep the
        // stage private, but let ditto create the app root with its original metadata.
        let stage = Candidate(path);
        let candidate = stage.0.join("Cito.app");
        checked(
            Command::new("/usr/bin/ditto")
                .args(["--rsrc", "--extattr", "--acl", "--qtn"])
                .arg(&app)
                .arg(&candidate),
        )?;
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&candidate),
        )?;
        let config = daemon_control_config(&state, &config_path, &home, None)?;
        if let Some(daemon) = plugins::probe_daemon_health(&config) {
            plugins::stop_daemon(&config, &daemon)?;
        }
        {
            let _owner = acquire_daemon_owner(&state)?;
            publish_app(stage, &target, selected)?;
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
        let _ = alert("installed", INSTALLED);
        return Err(INSTALLED.into());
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

const INSTALLED: &str = "Installed in Applications — please open Cito from Applications";

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn sandbox() -> Candidate {
        let path = env::temp_dir().join(format!("cito-relocation-{}", plugins::random_hex(8)));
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
        for errno in [libc::EPERM, libc::EACCES] {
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

    #[test]
    fn occupied_destination_is_fenced_before_and_after_exchange() {
        let dir = sandbox();
        let parent = &dir.0;
        let alias = parent.join("alias");
        symlink(parent, &alias).unwrap();
        let _lock = lock_destination(parent).unwrap();
        assert!(lock_destination(&alias).is_err());
        let target = parent.join("Cito.app");
        fs::create_dir(&target).unwrap();
        let (_, selected) = destination(parent, parent, writable).unwrap();
        fs::rename(&target, parent.join("original")).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("replacement"), "preserve").unwrap();
        let stage = || {
            let path = parent.join("private-stage");
            fs::create_dir_all(path.join("Cito.app")).unwrap();
            Candidate(path)
        };
        assert!(publish_app(stage(), &target, selected)
            .unwrap_err()
            .contains("Destination changed"));
        assert!(target.join("replacement").exists());
        // Model the kernel exchanging that unexpected occupant after the precheck.
        let stage = stage();
        let displaced = stage.0.join("Cito.app");
        publish_directory_generation(&displaced, &target, true).unwrap();
        let conflict = finish_exchange(stage, selected.unwrap()).unwrap_err();
        assert!(conflict.contains(displaced.to_str().unwrap()));
        assert_eq!(
            fs::read_to_string(displaced.join("replacement")).unwrap(),
            "preserve"
        );
    }
}
