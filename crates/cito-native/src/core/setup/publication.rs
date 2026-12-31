use std::{
    fs,
    path::{Path, PathBuf},
};

pub(in crate::core) struct LoginItemUpdate {
    pub(super) path: PathBuf,
    pub(super) changed: bool,
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn publish_login_item(path: &Path, data: Option<&[u8]>) -> Result<(), String> {
    if let Some(bytes) = data {
        crate::support::atomic_write_target(path, bytes, Some(0o644), || Ok(()))
    } else {
        crate::core::update_work::if_present(fs::remove_file(path))
    }
}

// The stable parent inode serializes publication even across different profiles.
pub(crate) struct DestinationLock(fs::File);

pub(crate) fn lock_destination(parent: &Path) -> Result<DestinationLock, String> {
    let dir = fs::File::open(parent).map_err(|e| e.to_string())?;
    dir.try_lock()
        .map_err(|e| format!("Cannot lock {} for publication: {e}", parent.display()))?;
    Ok(DestinationLock(dir))
}

impl Drop for DestinationLock {
    fn drop(&mut self) {
        // Closing alone can leave a concurrent fork holding our lock until exec.
        let _ = self.0.unlock();
    }
}

#[derive(Debug)]
pub(crate) struct Candidate(pub(in crate::core) PathBuf);
impl Drop for Candidate {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    skip: fn(&std::ffi::OsStr, fs::FileType) -> bool,
) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if skip(&name, kind) {
            continue;
        }
        let path = entry.path();
        let target = dst.join(name);
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&path).map_err(|e| e.to_string())?, &target)
                .map_err(|e| e.to_string())?;
        } else if kind.is_dir() {
            copy_dir_recursive(&path, &target, skip)?;
        } else if kind.is_file() {
            fs::copy(&path, &target).map_err(|e| e.to_string())?;
        } else {
            return Err(format!("Not a regular file: {}", path.display()));
        }
    }
    Ok(())
}

/// Publish a validated directory generation without exposing a missing target.
pub(super) fn publish_directory(candidate: &Path, target: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // The leaf itself is the old generation, even if its symlink target is missing.
    let replace = match fs::symlink_metadata(target) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.to_string()),
    };
    publish_directory_generation(candidate, target, replace)
}

// Pin the publication mode at destination selection, not after the copy finishes.
pub(super) fn publish_directory_generation(
    candidate: &Path,
    target: &Path,
    replace: bool,
) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let from =
        std::ffi::CString::new(candidate.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let to = std::ffi::CString::new(target.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: both paths are live NUL-terminated strings on the same filesystem.
    // Exchange preserves the old generation at candidate until cleanup on return.
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renamex_np(
            from.as_ptr(),
            to.as_ptr(),
            if replace {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            },
        )
    };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            if replace {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            },
        )
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let result = -1;
    if result != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}
