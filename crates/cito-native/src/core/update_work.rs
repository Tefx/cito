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
    use core_foundation::{
        array::CFArray,
        base::{CFRange, CFType, TCFType},
        data::CFData,
        dictionary::CFDictionary,
        propertylist::{create_with_data, kCFPropertyListImmutable},
        string::{kCFStringEncodingUTF8, CFString, CFStringGetBytes},
        ConcreteCFType,
    };
    use std::{
        fs, io,
        os::unix::fs::MetadataExt,
        path::Path,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    fn disk_command(mut cmd: Command, deadline: Instant) -> Result<Vec<u8>, String> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("Disk image command timed out")?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out =
            crate::support::run_piped_command(cmd, None, remaining, [4 << 20, 64 << 10], None)?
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

    fn plist_field<T: ConcreteCFType>(record: &CFDictionary, key: &CFString) -> Option<T> {
        let value = record.find(key.as_CFTypeRef())?;
        // SAFETY: an immutable property list dictionary retains its CF values.
        unsafe { CFType::wrap_under_get_rule(*value) }.downcast_into()
    }

    fn plist_records(array: &CFArray) -> impl Iterator<Item = CFDictionary> + '_ {
        array.iter().filter_map(|value| {
            // SAFETY: each immutable plist array retains its CF elements.
            unsafe { CFType::wrap_under_get_rule(*value) }.downcast_into()
        })
    }

    fn plist_path(path: CFString) -> Option<String> {
        // Use a length-delimited conversion: a C-string view could silently
        // truncate a binary plist path containing NUL before canonicalization.
        let len = path.char_len();
        let mut bytes = vec![0; usize::try_from(len).ok()?.checked_mul(3)?];
        let mut used = 0;
        // SAFETY: path and the initialized output buffer are live; the range
        // covers the whole string and at most bytes.len() bytes can be written.
        let converted = unsafe {
            CFStringGetBytes(
                path.as_concrete_TypeRef(),
                CFRange {
                    location: 0,
                    length: len,
                },
                kCFStringEncodingUTF8,
                0,
                0,
                bytes.as_mut_ptr(),
                bytes.len().try_into().ok()?,
                &mut used,
            )
        };
        if converted != len || bytes.get(..used as usize)?.contains(&0) {
            return None;
        }
        bytes.truncate(used as usize);
        String::from_utf8(bytes).ok()
    }

    fn image_owns_mount(
        bytes: &[u8],
        source: &Path,
        target: &Path,
        deadline: Instant,
    ) -> Result<bool, String> {
        let (raw, _) = create_with_data(CFData::from_buffer(bytes), kCFPropertyListImmutable)
            .map_err(|e| format!("Invalid disk image inventory: {e}"))?;
        // SAFETY: create_with_data returns an owned, non-null CF property list.
        let root = unsafe { CFType::wrap_under_create_rule(raw) }
            .downcast_into::<CFDictionary>()
            .ok_or("Invalid disk image inventory")?;
        let [images_key, image_path, system_entities, mount_point] =
            ["images", "image-path", "system-entities", "mount-point"].map(CFString::new);
        let images: CFArray =
            plist_field(&root, &images_key).ok_or("Invalid disk image inventory")?;
        let path_matches = |record: &CFDictionary, key: &CFString, expected: &Path| {
            if Instant::now() >= deadline {
                return Err("Disk image command timed out");
            }
            let path = plist_field::<CFString>(record, key).and_then(plist_path);
            Ok(path.is_some_and(|p| fs::canonicalize(p).is_ok_and(|p| p == expected)))
        };
        for image in plist_records(&images) {
            if !path_matches(&image, &image_path, source)? {
                continue;
            }
            let Some(entities) = plist_field::<CFArray>(&image, &system_entities) else {
                continue;
            };
            for entity in plist_records(&entities) {
                if path_matches(&entity, &mount_point, target)? {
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
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut info = Command::new("/usr/bin/hdiutil");
            info.args(["info", "-plist"]);
            let plist = disk_command(info, deadline)?;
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
            disk_command(detach, deadline)?;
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
            let deadline = Instant::now() + Duration::from_secs(5);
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
                    disk_command(cmd, deadline).unwrap_err(),
                    format!("exit status: 1: {expected}")
                );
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
            let inventory = |images: &str| {
                format!("<plist version=\"1.0\"><dict><key>images</key>{images}</dict></plist>")
            };
            let owns_mount = |images: &str| {
                let deadline = Instant::now() + Duration::from_secs(5);
                image_owns_mount(inventory(images).as_bytes(), ours, target, deadline)
            };
            assert!(!owns_mount("<array/>").unwrap());
            assert_eq!(
                owns_mount("<dict><key>nested</key><array/></dict>").unwrap_err(),
                "Invalid disk image inventory"
            );
            let matching = format!("<array>{}</array>", record(ours, target));
            assert!(owns_mount(&matching).unwrap());
            let numeric_refs = matching
                .replace("&amp;", "&#x26;")
                .replace("&apos;", "&#39;");
            assert!(owns_mount(&numeric_refs).unwrap());
            assert!(owns_mount(&matching.replace("&amp;", "&bogus;")).is_err());
            use core_foundation::propertylist::{create_data, kCFPropertyListBinaryFormat_v1_0};
            let xml = inventory(&matching);
            let (raw, _) = create_with_data(
                CFData::from_buffer(xml.as_bytes()),
                kCFPropertyListImmutable,
            )
            .unwrap();
            // SAFETY: the returned property list is owned and non-null.
            let decoded = unsafe { CFType::wrap_under_create_rule(raw) };
            let binary =
                create_data(decoded.as_CFTypeRef(), kCFPropertyListBinaryFormat_v1_0).unwrap();
            assert!(image_owns_mount(
                binary.bytes(),
                ours,
                target,
                Instant::now() + Duration::from_secs(5)
            )
            .unwrap());
            assert_eq!(plist_path(CFString::new("prefix\0suffix")), None);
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
