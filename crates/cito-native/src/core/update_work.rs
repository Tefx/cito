//! Update ownership, startup admission and staging cleanup shared with setup and daemon clients.
use crate::support::FileLock;
use std::{fs, io, path::Path};

pub(crate) const LOCK: &str = "update.lock";
pub(crate) const CACHE: &str = "update-check.json";
pub(crate) const WORK: &str = "update-work";
pub(super) const START_VERSION: &str = "start-version";
pub(super) const HANDOVER_ERROR: &str = "handover-error";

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

pub(super) fn if_present(result: io::Result<()>) -> Result<(), String> {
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

#[cfg(target_os = "macos")]
mod mac {
    use std::{
        fs, io,
        os::unix::fs::MetadataExt,
        path::Path,
        process::{Command, Stdio},
        time::Duration,
    };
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

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::core::updater::tests::sandbox;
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
    }
}
