//! Same-volume installation of a verified macOS bundle. The caller holds the
//! destination lock across staging, publication, and any handoff or rollback.
pub(crate) use super::publication::lock_destination;
use super::publication::{publish_directory_generation, Candidate};
use std::{
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

pub(crate) type Generation = (u64, u64);

pub(crate) fn cask_roots() -> impl Iterator<Item = PathBuf> {
    std::env::var_os("HOMEBREW_PREFIX")
        .map(PathBuf::from)
        .filter(|prefix| prefix.is_absolute())
        .into_iter()
        .chain([PathBuf::from("/opt/homebrew"), PathBuf::from("/usr/local")])
        .map(|prefix| prefix.join("Caskroom/cito"))
}

pub(crate) fn cask_owned(app: &Path, casks: impl IntoIterator<Item = impl AsRef<Path>>) -> bool {
    let canonical = app.canonicalize().ok();
    let app = canonical.as_deref().unwrap_or(app);
    let executable = app.join("Contents/MacOS/Cito");
    casks.into_iter().any(|cask| {
        let cask = cask.as_ref();
        app.starts_with(cask)
            || cask.canonicalize().is_ok_and(|root| app.starts_with(root))
            || fs::read_dir(cask)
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
                            Path::new(path) == executable
                                || Path::new(path)
                                    .canonicalize()
                                    .is_ok_and(|p| p == executable)
                        })
                })
    })
}

/// A filename alone grants no authority to replace or delete an installation.
pub(super) fn managed_target(target: &Path) -> Result<Option<Generation>, String> {
    let app = crate::support::profile_target(target, |_| {})?;
    if cask_owned(&app, cask_roots()) {
        return Err(format!(
            "Homebrew owns {}; use the package manager",
            target.display()
        ));
    }
    let selected = directory_generation(target).map_err(|e| e.to_string())?;
    if selected.is_some() {
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict", "-R"])
                .arg(format!("=identifier \"{}\"", crate::plugins::APP_BUNDLE_ID))
                .arg(target),
        )
        .map_err(|e| {
            format!(
                "Not a verified Cito application at {}: {e}",
                target.display()
            )
        })?;
    }
    Ok(selected)
}

pub(crate) fn identity(path: &Path) -> io::Result<Generation> {
    let meta = fs::symlink_metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

pub(crate) fn directory_generation(target: &Path) -> io::Result<Option<Generation>> {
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

pub(crate) fn admit_bundle_daemon() -> Result<Option<fs::File>, String> {
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| e.to_string())?;
    let Some(app) = crate::plugins::native_app_bundle(&exe) else {
        return Ok(None);
    };
    let fence = fs::File::open(app).map_err(|e| e.to_string())?;
    fence
        .try_lock_shared()
        .map_err(|e| format!("Application handover in progress: {e}"))?;
    // A launch can cross the exchange before opening its bundle directory.
    // The kernel follows the old generation into staging, unlike argv[0].
    if crate::support::process_executable_path(std::process::id()).as_ref() != Some(&exe) {
        return Err("Application changed during daemon startup; launch it again".into());
    }
    Ok(Some(fence))
}

/// A shared bundle is not authority to stop another profile. Report live
/// peers without reading their environment or searching arbitrary state roots.
pub(crate) fn refuse_peer_daemons(app: &Path, requester: Option<u32>) -> Result<(), String> {
    let executable = app.join("Contents/Helpers/cito-native");
    let mut peers = Vec::new();
    for pid in crate::support::all_user_processes()? {
        if Some(pid) == requester
            || pid == std::process::id()
            || crate::support::process_executable_path(pid).as_deref() != Some(&executable)
        {
            continue;
        }
        // An unreadable process still using this executable is not known safe.
        if crate::support::process_command(pid).map_or_else(
            |_| crate::support::process_executable_path(pid).as_deref() == Some(&executable),
            |command| {
                let mut args = command.split_terminator('\0');
                let launcher = args.next().and_then(|arg| Path::new(arg).file_name());
                match args.next() {
                    Some("daemon") => true,
                    None => launcher.is_some_and(|name| name == "Cito"),
                    _ => false,
                }
            },
        ) {
            peers.push(pid);
        }
    }
    peers.sort_unstable();
    if peers.is_empty() {
        Ok(())
    } else {
        Err(format!("Other Cito profiles are using this application (daemon PIDs: {}). Stop those profiles before replacing the shared bundle.",
            peers.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")))
    }
}

fn checked_output(program: &std::ffi::OsStr, output: Output) -> Result<Output, String> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(format!(
            "{}: {} ({})",
            program.to_string_lossy(),
            String::from_utf8_lossy(&output.stderr).trim(),
            output.status
        ))
    }
}

pub(crate) fn checked(command: &mut Command) -> Result<Output, String> {
    let output = command.output().map_err(|e| e.to_string())?;
    checked_output(command.get_program(), output)
}

pub(crate) fn checked_before(
    command: &mut Command,
    deadline: std::time::Instant,
) -> Result<Output, String> {
    let program = command.get_program().to_owned();
    let command = std::mem::replace(command, Command::new(&program));
    let mut command = command;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = crate::support::run_piped_command(
        command,
        None,
        time_left(deadline)?,
        [1 << 20, 1 << 20],
        None,
    )?
    .ok_or("Update handover deadline exceeded")?;
    checked_output(&program, output)
}

pub(crate) fn time_left(deadline: std::time::Instant) -> Result<std::time::Duration, String> {
    deadline
        .checked_duration_since(std::time::Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| "Update handover deadline exceeded".to_owned())
}

pub(crate) enum TrustPolicy<'a> {
    LocalRelocation,
    SignedRelease {
        team_id: &'a str,
        bundle_id: &'a str,
        expected_version: &'a str,
    },
}

impl TrustPolicy<'_> {
    fn verify(
        self,
        app: &Path,
        checked: impl Fn(&mut Command) -> Result<Output, String>,
    ) -> Result<(), String> {
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(app),
        )?;
        let Self::SignedRelease {
            team_id,
            bundle_id,
            expected_version,
        } = self
        else {
            return Ok(());
        };
        if team_id.len() != 10
            || !team_id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Err("Invalid release Team ID".into());
        }
        if bundle_id.is_empty()
            || !bundle_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err("Invalid release bundle identifier".into());
        }
        let info = checked(
            Command::new("/usr/bin/plutil")
                .args(["-convert", "json", "-o", "-"])
                .arg(app.join("Contents/Info.plist")),
        )?;
        let info: serde_json::Value =
            serde_json::from_slice(&info.stdout).map_err(|e| e.to_string())?;
        if info["CFBundleIdentifier"].as_str() != Some(bundle_id) {
            return Err("Release bundle identifier does not match".into());
        }
        if info["CFBundleShortVersionString"].as_str() != Some(expected_version) {
            return Err("Release bundle version does not match".into());
        }
        // Constrain the outer signer and signed identifier, not the identities of
        // nested helpers. Let Security.framework evaluate the certificate chain.
        let requirement = format!("=anchor apple generic and identifier \"{bundle_id}\" and certificate leaf[subject.OU] = \"{team_id}\"");
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "-R", &requirement])
                .arg(app),
        )?;
        checked(
            Command::new("/usr/sbin/spctl")
                .args(["--assess", "--type", "execute"])
                .arg(app),
        )?;
        Ok(())
    }
}

const STAGING: &str = ".cito-staging";

/// Under the destination lock, reclaim only unpublished stages. After exchange
/// the same directory can hold the user's sole rollback copy.
pub(crate) fn clean_interrupted_stages(parent: &Path) -> Result<(), String> {
    for entry in fs::read_dir(parent).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_prefix(".Cito-")?.strip_suffix(".app"))
            .is_some_and(|s| s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir())
            && fs::symlink_metadata(path.join(STAGING)).is_ok_and(|m| m.is_file())
        {
            fs::remove_dir_all(path).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub(in crate::core) fn private_stage(parent: &Path) -> Result<Candidate, String> {
    let dir = parent.join(format!(".Cito-{}.app", crate::support::try_random_hex(12)?));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| e.to_string())?;
    let stage = Candidate(dir);
    fs::File::create_new(stage.0.join(STAGING)).map_err(|e| e.to_string())?;
    Ok(stage)
}

pub(crate) fn stage_app(
    parent: &Path,
    source: &Path,
    policy: TrustPolicy<'_>,
) -> Result<Candidate, String> {
    stage_app_with(parent, source, policy, checked)
}

pub(crate) fn stage_app_with(
    parent: &Path,
    source: &Path,
    policy: TrustPolicy<'_>,
    checked: impl Fn(&mut Command) -> Result<Output, String>,
) -> Result<Candidate, String> {
    let stage = private_stage(parent)?;
    let app = stage.0.join("Cito.app");
    // Let ditto create the root with its original permissions. Preserve
    // quarantine along with symlinks; never recurse through links to clear it.
    checked(
        Command::new("/usr/bin/ditto")
            .args(["--rsrc", "--extattr", "--acl", "--qtn"])
            .arg(source)
            .arg(&app),
    )?;
    policy.verify(&app, checked)?;
    Ok(stage)
}

fn check_generation(path: &Path, expected: Option<Generation>) -> Result<(), String> {
    if directory_generation(path).map_err(|e| e.to_string())? == expected {
        Ok(())
    } else {
        Err(format!(
            "Destination changed during installation: {}",
            path.display()
        ))
    }
}

/// Drop to accept publication and discard the old generation. Rollback restores
/// only the bundle, under the destination lock. Callers own their migration policy.
#[derive(Debug)]
#[must_use]
pub(crate) struct PublishedApp {
    stage: Candidate,
    target: PathBuf,
    displaced: PathBuf,
    original: Option<Generation>,
    installed: Generation,
}

impl PublishedApp {
    fn check_pair(
        &self,
        staged: Option<Generation>,
        live: Option<Generation>,
    ) -> Result<(), String> {
        check_generation(&self.displaced, staged)?;
        check_generation(&self.target, live)
    }

    pub(crate) fn retain(mut self, error: String) -> String {
        // Do not guess which generation to delete or attempt a second swap.
        self.stage.0.clear();
        format!("{error}; staging retained at {}", self.displaced.display())
    }

    pub(super) fn check_current(&self) -> Result<(), String> {
        self.check_pair(self.original, Some(self.installed))
    }

    pub(super) fn create_launch_receipt(&self) -> io::Result<fs::File> {
        fs::File::create_new(self.stage.0.join("launcher-receipt"))
    }

    pub(super) fn commit(self) -> Candidate {
        self.stage
    }

    pub(crate) fn rollback_error(self, error: String) -> String {
        match self.rollback() {
            Ok(()) => error,
            Err(rollback) => format!("{error}; rollback failed: {rollback}"),
        }
    }

    fn finish_publish(self) -> Result<Self, String> {
        match self.check_current() {
            Ok(()) => Ok(self),
            Err(error) => Err(self.retain(error)),
        }
    }

    pub(crate) fn rollback(self) -> Result<(), String> {
        let result = self.check_current().and_then(|()| {
            publish_directory_generation(&self.target, &self.displaced, self.original.is_some())?;
            self.check_pair(Some(self.installed), self.original)
        });
        result.map_err(|error| self.retain(error))
    }
}

pub(crate) fn publish_app(
    stage: Candidate,
    target: &Path,
    selected: Option<Generation>,
) -> Result<PublishedApp, String> {
    let candidate = stage
        .0
        .join(target.file_name().ok_or("Missing application filename")?);
    let installed = directory_generation(&candidate)
        .map_err(|e| e.to_string())?
        .ok_or("Missing staged application")?;
    check_generation(target, selected)?;
    fs::remove_file(stage.0.join(STAGING)).map_err(|e| e.to_string())?;
    publish_directory_generation(&candidate, target, selected.is_some())?;
    PublishedApp {
        stage,
        target: target.to_owned(),
        displaced: candidate,
        original: selected,
        installed,
    }
    .finish_publish()
}

pub(crate) fn isolated_command(program: &Path) -> io::Result<Command> {
    let mut cmd = crate::plugins::stdio_only_command(program)?;
    for key in ["CITO_STATE_DIR", "CITO_CONFIG_PATH"] {
        if let Some(path) = crate::plugins::env_path(key).map_err(io::Error::other)? {
            cmd.env(key, path);
        }
    }
    crate::plugins::LoadedPlugins::preserve_search_paths(&mut cmd)?;
    cmd.current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("CITO_UI_BINARY")
        .env_remove("CITO_BUILTIN_PLUGINS_DIR");
    Ok(cmd)
}

pub(crate) fn standalone(program: &Path) -> io::Result<Command> {
    let mut cmd = isolated_command(program)?;
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{
        fs::{symlink, PermissionsExt},
        io::AsRawFd,
    };

    fn sandbox() -> Candidate {
        let path = std::env::temp_dir().join(crate::support::random_uuid_v4());
        fs::create_dir(&path).unwrap();
        Candidate(path)
    }

    fn staged(parent: &Path) -> Candidate {
        let stage = private_stage(parent).unwrap();
        fs::create_dir(stage.0.join("Cito.app")).unwrap();
        stage
    }

    #[test]
    fn stage_copies_signed_bundle_privately_and_drops_only_the_copy() {
        let root = sandbox();
        let source = root.0.join("Source.app");
        let contents = source.join("Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::create_dir(contents.join("Resources")).unwrap();
        fs::write(contents.join("MacOS/Example"), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(
            contents.join("MacOS/Example"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::write(
            contents.join("Info.plist"),
            r#"<?xml version="1.0"?><plist version="1.0"><dict>
        <key>CFBundleIdentifier</key><string>org.example.app</string>
        <key>CFBundleExecutable</key><string>Example</string>
        <key>CFBundleShortVersionString</key><string>1.2.3</string>
        <key>CFBundlePackageType</key><string>APPL</string></dict></plist>"#,
        )
        .unwrap();
        fs::write(contents.join("Resources/data"), "sealed").unwrap();
        symlink("data", contents.join("Resources/alias")).unwrap();
        checked(
            Command::new("/usr/bin/codesign")
                .args(["--sign", "-", "--timestamp=none"])
                .arg(&source),
        )
        .unwrap();
        checked(
            Command::new("/usr/bin/xattr")
                .args(["-w", "com.apple.quarantine", "0081;00000000;Fixture;"])
                .arg(&source),
        )
        .unwrap();
        let stage = stage_app(&root.0, &source, TrustPolicy::LocalRelocation).unwrap();
        let app = stage.0.join("Cito.app");
        assert_eq!(stage.0.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            app.metadata().unwrap().mode() & 0o777,
            source.metadata().unwrap().mode() & 0o777
        );
        assert_eq!(
            fs::read_link(app.join("Contents/Resources/alias")).unwrap(),
            Path::new("data")
        );
        // ditto may normalize the attribution fields, but not the quarantine flags.
        let quarantine = checked(
            Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(&app),
        )
        .unwrap();
        assert!(quarantine.stdout.starts_with(b"0081;"));
        let stage_dir = stage.0.clone();
        drop(stage);
        assert!(!stage_dir.exists());
        assert!(source.exists());

        // Ad-hoc is valid for relocation but not for a release, even when the
        // bundle ID and short version match. No keychain or notary is needed.
        let team = "A".repeat(10);
        for (team_id, bundle_id, version, diagnostic) in [
            (
                "not set",
                "org.example.app",
                "1.2.3",
                "Invalid release Team ID",
            ),
            (
                &team,
                "org.example.other",
                "1.2.3",
                "identifier does not match",
            ),
            (&team, "org.example.app", "1.2.30", "version does not match"),
            (&team, "org.example.app", "1.2.3", "code failed to satisfy"),
        ] {
            let error = stage_app(
                &root.0,
                &source,
                TrustPolicy::SignedRelease {
                    team_id,
                    bundle_id,
                    expected_version: version,
                },
            )
            .unwrap_err();
            assert!(error.contains(diagnostic), "{error}");
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        }
        fs::write(contents.join("Resources/data"), "tampered").unwrap();
        assert!(stage_app(&root.0, &source, TrustPolicy::LocalRelocation).is_err());
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn apple_signature_and_matching_bundle_are_not_a_release_team_pin() {
        // This stock app satisfies the Apple anchor, signed identifier and
        // plist checks. The team requirement alone must reject it in codesign.
        let app = Path::new("/System/Applications/Utilities/Terminal.app");
        let info = checked(
            Command::new("/usr/bin/plutil")
                .args(["-convert", "json", "-o", "-"])
                .arg(app.join("Contents/Info.plist")),
        )
        .unwrap();
        let info: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
        let error = TrustPolicy::SignedRelease {
            team_id: &"X".repeat(10),
            bundle_id: info["CFBundleIdentifier"].as_str().unwrap(),
            expected_version: info["CFBundleShortVersionString"].as_str().unwrap(),
        }
        .verify(app, checked)
        .unwrap_err();
        assert!(error.contains("code failed to satisfy"), "{error}");
    }

    #[test]
    fn publication_is_fenced_before_and_after_exchange() {
        let dir = sandbox();
        let parent = &dir.0;
        let alias = parent.join("alias");
        symlink(parent, &alias).unwrap();
        let _lock = lock_destination(parent).unwrap();
        assert!(lock_destination(&alias).is_err());
        let target = parent.join("Cito.app");
        fs::create_dir(&target).unwrap();
        let original = directory_generation(&target).unwrap();
        fs::rename(&target, parent.join("original")).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("replacement"), "preserve").unwrap();
        assert!(publish_app(staged(parent), &target, original)
            .unwrap_err()
            .contains("Destination changed"));
        assert!(target.join("replacement").exists());
        // Model an unexpected occupant winning after the precheck and before SWAP.
        let stage = staged(parent);
        let displaced = stage.0.join("Cito.app");
        let installed = identity(&displaced).unwrap();
        publish_directory_generation(&displaced, &target, true).unwrap();
        let error = PublishedApp {
            stage,
            target,
            displaced: displaced.clone(),
            original,
            installed,
        }
        .finish_publish()
        .unwrap_err();
        assert!(error.contains(displaced.to_str().unwrap()));
        assert_eq!(
            fs::read(displaced.join("replacement")).unwrap(),
            b"preserve"
        );
    }

    #[test]
    fn rollback_restores_original_inode_or_vacancy() {
        let dir = sandbox();
        let target = dir.0.join("Cito.app");
        for occupied in [false, true] {
            if occupied {
                fs::create_dir(&target).unwrap();
            }
            let original = directory_generation(&target).unwrap();
            let stage = staged(&dir.0);
            let stage_dir = stage.0.clone();
            let installed = identity(&stage_dir.join("Cito.app")).unwrap();
            let published = publish_app(stage, &target, original).unwrap();
            assert_eq!(identity(&target).unwrap(), installed);
            published.rollback().unwrap();
            assert_eq!(directory_generation(&target).unwrap(), original);
            assert!(!stage_dir.exists());
        }
    }

    #[test]
    fn rollback_refuses_to_clobber_a_new_arrival_and_retains_backup() {
        let dir = sandbox();
        let target = dir.0.join("Cito.app");
        fs::create_dir(&target).unwrap();
        let original = identity(&target).unwrap();
        let stage = staged(&dir.0);
        let backup = stage.0.join("Cito.app");
        let published = publish_app(stage, &target, Some(original)).unwrap();
        fs::rename(&target, dir.0.join("moved")).unwrap();
        fs::create_dir(&target).unwrap();
        let replacement = identity(&target).unwrap();
        assert!(published
            .rollback()
            .unwrap_err()
            .contains(backup.to_str().unwrap()));
        assert_eq!(identity(&target).unwrap(), replacement);
        assert_eq!(identity(&backup).unwrap(), original);
    }

    #[test]
    fn interrupted_stage_cleanup_keeps_the_rollback_copy_and_unknown_apps() {
        let dir = sandbox();
        let incomplete = staged(&dir.0);
        let backup = staged(&dir.0);
        fs::remove_file(backup.0.join(STAGING)).unwrap();
        let unrelated = dir.0.join(".Cito-personal.app");
        fs::create_dir(&unrelated).unwrap();
        clean_interrupted_stages(&dir.0).unwrap();
        assert!(!incomplete.0.exists());
        assert!(backup.0.join("Cito.app").exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn standalone_resolves_relative_profile_before_detaching() {
        let test="core::setup::bundle_install::tests::standalone_resolves_relative_profile_before_detaching";
        if std::env::var_os("CITO_TEST_DETACH").is_some() {
            let cwd = std::env::current_dir().unwrap();
            let output = standalone(Path::new("/bin/sh"))
                .unwrap()
                .args([
                    "-c",
                    r#"printf '%s\n%s' "$CITO_STATE_DIR" "$CITO_CONFIG_PATH""#,
                ])
                .stdout(Stdio::piped())
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{}/state\n{}/config.json", cwd.display(), cwd.display())
            );
            return;
        }
        let root = sandbox();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test])
            .current_dir(&root.0)
            .env("CITO_TEST_DETACH", "1")
            .env("CITO_STATE_DIR", "state")
            .env("CITO_CONFIG_PATH", "config.json")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn standalone_strips_source_overrides_and_inherited_descriptors() {
        let mut cmd = standalone(Path::new("/bin/sh")).unwrap();
        for key in ["CITO_UI_BINARY", "CITO_BUILTIN_PLUGINS_DIR"] {
            assert!(cmd.get_envs().any(|(k, v)| k == key && v.is_none()));
        }
        let file = fs::File::open("/").unwrap();
        let fd = file.as_raw_fd();
        // SAFETY: file keeps the descriptor live until the child exits.
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
        assert!(cmd.args(["-c", r#"test "$(pwd)" = / && test ! -e "/dev/fd/$1" && test -z "${CITO_UI_BINARY+x}${CITO_BUILTIN_PLUGINS_DIR+x}""#, "test", &fd.to_string()]).status().unwrap().success());
    }
}
