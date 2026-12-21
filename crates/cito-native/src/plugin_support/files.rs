use super::{env_value, expand, now_ms, random_uuid_v4, state, Result};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Resolve even an absent leaf, retaining links and directories needed by `..`.
pub(crate) fn profile_target(path: &Path, mut preserve: impl FnMut(&Path)) -> Result<PathBuf> {
    use std::path::Component;
    let mut remaining = std::path::absolute(path).map_err(|e| e.to_string())?;
    let mut resolved = PathBuf::new();
    for _ in 0..=40 {
        let mut components = remaining.components();
        let mut next = None;
        while let Some(part) = components.next() {
            if part == Component::ParentDir {
                preserve(&resolved);
                resolved.pop();
                continue;
            }
            resolved.push(part);
            match fs::read_link(&resolved) {
                Ok(link) => {
                    preserve(&resolved);
                    resolved.pop();
                    next = Some(link.join(components.as_path()));
                    break;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                    ) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        match next {
            Some(path) => remaining = path,
            None => return Ok(resolved),
        }
    }
    Err("Too many symlinks in profile path".into())
}

/// Paths that keep a profile addressable when removing its containing runtime tree.
pub fn profile_keep(config: &Path, root: &Path) -> Result<Vec<PathBuf>> {
    let mut keep = Vec::new();
    let target = profile_target(config, |p| keep.push(p.to_owned()))?;
    if target.starts_with(root) {
        let name = target
            .file_name()
            .ok_or("Missing config filename")?
            .to_string_lossy();
        let prefix = format!("{name}.bak.");
        let parent = target.parent().ok_or("Missing config directory")?;
        if parent.try_exists().map_err(|e| e.to_string())? {
            for entry in fs::read_dir(parent).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.file_name().to_string_lossy().starts_with(&prefix) {
                    keep.push(entry.path());
                }
            }
        }
        keep.push(target.with_file_name(format!("{name}.cito.lock")));
        keep.push(target.with_file_name(format!("{name}.lock")));
        keep.push(target);
    }
    Ok(keep)
}

// Descend only into ancestors of a protected path; never follow symlinks.
fn remove_dir_all_with_retry(path: &Path) -> std::io::Result<()> {
    use std::io::ErrorKind;
    let mut retries = 7;
    loop {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty && retries > 0 => {
                retries -= 1;
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(error) => return Err(error),
        }
    }
}

pub fn remove_except(path: &Path, keep: &[PathBuf]) -> std::io::Result<bool> {
    if keep.iter().any(|p| p == path) {
        return Ok(false);
    }
    if !fs::symlink_metadata(path)?.is_dir() {
        fs::remove_file(path)?;
    } else if !keep.iter().any(|p| p.starts_with(path)) {
        // Atomically move the tree aside so a concurrent worker cannot keep
        // repopulating the original path while it is being deleted.
        use std::io::ErrorKind;
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            let name = name.to_string_lossy();
            let tombstone = parent.join(format!(
                ".{name}.removing.{}.{}",
                std::process::id(),
                random_uuid_v4()
            ));
            match fs::rename(path, &tombstone) {
                Ok(()) => remove_dir_all_with_retry(&tombstone)?,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
                Err(_) => remove_dir_all_with_retry(path)?,
            }
        } else {
            remove_dir_all_with_retry(path)?;
        }
    } else {
        let mut removed = false;
        for entry in fs::read_dir(path)? {
            removed |= remove_except(&entry?.path(), keep)?;
        }
        return Ok(removed);
    }
    Ok(true)
}

pub fn remove_setup_runtime(
    req: &Value,
    directory: &str,
    socket_prefix: Option<&str>,
) -> Result<()> {
    if req["op"] != "setup_remove" || req["dry_run"] == true {
        return Ok(());
    }
    let root = publication_target(&state(req))?;
    let config = env_value(req, "CITO_CONFIG_PATH")
        .map(|s| expand(req, &s))
        .unwrap_or_else(|| root.join("config.json"));
    let keep = profile_keep(&config, &root)?;
    let runtime = root.join(directory);
    // Drain wake holders and exclude new ones through the entire tree removal,
    // including locks that did not exist when Disconnect started.
    let cleanup = match lock_runtime(&runtime, false) {
        Ok(_drain) => remove_except(&runtime, &keep).map(|_| ()),
        Err(e) if e.kind() == std::io::ErrorKind::NotADirectory || runtime.is_symlink() => {
            if keep.contains(&runtime) {
                Ok(())
            } else {
                fs::remove_file(&runtime)
            }
        }
        Err(e) => Err(e),
    };
    if let Err(e) = cleanup {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(e.to_string());
        }
    }
    if let Some(prefix) = socket_prefix {
        let entries = match fs::read_dir(root.join("sockets")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_name().to_string_lossy().starts_with(prefix)
                && !keep.contains(&entry.path())
            {
                match fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
    }
    Ok(())
}

fn lock_runtime(path: &Path, shared: bool) -> std::io::Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    if shared {
        dir.try_lock_shared()?;
    } else {
        dir.lock()?;
    }
    let held = dir.metadata()?;
    let current = fs::symlink_metadata(path)?;
    if (held.dev(), held.ino()) != (current.dev(), current.ino()) {
        return Err(std::io::Error::other(
            "Runtime directory changed during lock acquisition",
        ));
    }
    Ok(dir)
}

// Unlink only while holding the lock. Waiters retry if the path no longer names
// their locked inode, so cleanup cannot split concurrent read/modify/write owners.
pub struct FileLock {
    _file: File,
    _runtime: Option<File>,
}

enum LockMode<'a> {
    Exclusive(Option<&'a mut dyn FnMut() -> Result<()>>),
    TryExclusive,
    Shared,
}

impl FileLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        Self::acquire_exclusive(path, None)
    }

    pub(crate) fn acquire_interruptible(
        path: &Path,
        wait: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Self> {
        Self::acquire_exclusive(path, Some(wait))
    }

    pub fn try_acquire_exclusive(path: &Path) -> Result<Option<Self>> {
        Self::acquire_inner(path, LockMode::TryExclusive)
    }

    /// Acquire a shared lock without waiting for an exclusive holder.
    pub fn try_acquire_shared(path: &Path) -> Result<Option<Self>> {
        Self::acquire_inner(path, LockMode::Shared)
    }

    fn acquire_exclusive(
        path: &Path,
        wait: Option<&mut dyn FnMut() -> Result<()>>,
    ) -> Result<Self> {
        Self::acquire_inner(path, LockMode::Exclusive(wait))?.ok_or_else(|| "Lock is busy".into())
    }

    fn acquire_inner(path: &Path, mut mode: LockMode<'_>) -> Result<Option<Self>> {
        use std::io::ErrorKind::{Interrupted, NotFound, WouldBlock};
        let flags = match &mode {
            LockMode::Exclusive(None) => libc::LOCK_EX,
            LockMode::Exclusive(Some(_)) | LockMode::TryExclusive => libc::LOCK_EX | libc::LOCK_NB,
            LockMode::Shared => libc::LOCK_SH | libc::LOCK_NB,
        };
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let runtime = if path.file_name().is_some_and(|name| {
            name == "wake.lock" || name.as_encoded_bytes().ends_with(b".wake.lock")
        }) {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            match lock_runtime(parent, true) {
                Ok(dir) => Some(dir),
                Err(e)
                    if e.kind() == WouldBlock
                        && matches!(mode, LockMode::Shared | LockMode::TryExclusive) =>
                {
                    return Ok(None)
                }
                Err(e) => return Err(e.to_string()),
            }
        } else {
            None
        };
        loop {
            let f = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .map_err(|e| format!("Cannot lock {}: {e}", path.display()))?;
            let held = f.metadata().map_err(|e| e.to_string())?;
            if !held.is_file() {
                return Err("Lock is not a regular file".into());
            }
            // SAFETY: flock borrows this live descriptor; closing it releases the lock.
            if unsafe { libc::flock(f.as_raw_fd(), flags) } != 0 {
                let error = std::io::Error::last_os_error();
                match (&mut mode, error.kind()) {
                    (LockMode::Exclusive(Some(wait)), Interrupted | WouldBlock) => wait()?,
                    (LockMode::Shared | LockMode::TryExclusive, WouldBlock) => return Ok(None),
                    (_, Interrupted) => {}
                    _ => return Err(error.to_string()),
                }
                continue;
            }
            match fs::symlink_metadata(path) {
                Ok(m) if m.is_file() && m.dev() == held.dev() && m.ino() == held.ino() => {
                    return Ok(Some(Self {
                        _file: f,
                        _runtime: runtime,
                    }));
                }
                Ok(m) if m.file_type().is_symlink() => return Err("Lock path is a symlink".into()),
                Ok(_) => {}
                Err(e) if e.kind() == NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
            if let LockMode::Exclusive(Some(wait)) = &mut mode {
                wait()?;
            }
        }
    }
}

pub(crate) fn owned_sidecar(suffix: &str) -> bool {
    if let Some(uuid) = suffix.strip_prefix(".bak.") {
        return uuid.len() == 36
            && uuid.as_bytes()[14] == b'4'
            && matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b')
            && uuid.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
                }
            });
    }
    let Some(tmp) = suffix.strip_prefix(".tmp-") else {
        return false;
    };
    let mut parts = tmp.split('-');
    (0..3).all(|_| {
        parts
            .next()
            .is_some_and(|v| v.parse::<u64>().is_ok_and(|n| n.to_string() == v))
    }) && parts.next().is_none()
}

fn clean_sidecars(path: &Path) {
    let Some(parent) = path.parent() else { return };
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_prefix(name))
                .is_some_and(owned_sidecar)
                && entry.file_type().is_ok_and(|t| t.is_file())
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}
pub fn publication_target(path: &Path) -> Result<PathBuf> {
    match path.canonicalize() {
        Ok(target) => return Ok(target),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let parent = absolute.parent().ok_or("Missing publication parent")?;
    let parent = parent.canonicalize().unwrap_or_else(|_| parent.to_owned());
    match fs::read_link(&absolute) {
        Ok(link) => {
            let target = parent.join(link);
            if target.is_symlink() {
                return Err("Cannot publish through multiple dangling symlinks".into());
            }
            Ok(target)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(parent.join(absolute.file_name().ok_or("Missing publication filename")?))
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_with_mode(path, bytes, None)
}

/// Publish with an explicit final mode, or preserve the target mode when absent.
pub fn atomic_write_with_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    atomic_write_checked(path, bytes, mode, || Ok(()))
}

/// Login publication rechecks its deadline after staging and before the rename.
pub fn atomic_write_checked(
    path: &Path,
    bytes: &[u8],
    mode: Option<u32>,
    before_rename: impl FnOnce() -> Result<()>,
) -> Result<()> {
    atomic_write_target(&publication_target(path)?, bytes, mode, before_rename)
}

/// The caller already resolved and locked this publication target. Do not follow a new leaf link.
pub(crate) fn atomic_write_target(
    path: &Path,
    bytes: &[u8],
    mode: Option<u32>,
    before_rename: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut tmp_name = path.as_os_str().to_os_string();
    static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    tmp_name.push(format!(
        ".tmp-{}-{}-{}",
        std::process::id(),
        now_ms(),
        NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp_name);
    let permissions = mode
        .map(fs::Permissions::from_mode)
        .or_else(|| fs::symlink_metadata(path).ok().map(|m| m.permissions()))
        .unwrap_or_else(|| fs::Permissions::from_mode(0o600));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let r = (|| {
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.set_permissions(permissions).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
        before_rename()?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    if r.is_err() {
        let _ = fs::remove_file(tmp);
    }
    r?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|e| {
            format!(
                "Published {}, but could not sync parent directory: {e}",
                path.display()
            )
        })
}
/// Validate the open descriptor, not a pathname which can be replaced before open.
pub(crate) fn read_regular(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Not a regular file: {}", path.display()),
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn read_optional(path: &Path) -> Result<Option<String>> {
    match read_regular(path).and_then(|b| {
        String::from_utf8(b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
pub fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match read_regular(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
pub fn read_json(path: &Path) -> Result<Value> {
    let Some(s) = read_optional(path)? else {
        return Ok(json!({}));
    };
    let v: Value =
        serde_json::from_str(&s).map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?;
    if !v.is_object() {
        return Err(format!("Expected JSON object in {}", path.display()));
    }
    Ok(v)
}
/// Match a bare Cito command or, where legacy paths are accepted, its exact suffix.
/// The caller decides whether and how to compare the entry with its configured shim.
pub fn is_cito_mcp_command(command: &str, allow_legacy_paths: bool) -> bool {
    command == "cito-mcp" || (allow_legacy_paths && command.ends_with("/cito-mcp"))
}

const MCP_CONFLICT: &str = "Conflicting MCP command; pass --force to replace";
pub fn check_mcp_command(req: &Value, command: Option<&str>, expected: &str) -> Result<()> {
    if req["op"] != "setup_remove"
        && req["force"] != true
        && command.is_some_and(|c| c != expected && !is_cito_mcp_command(c, true))
    {
        return Err(MCP_CONFLICT.into());
    }
    Ok(())
}
pub fn mutate(
    req: &Value,
    id: &str,
    path: &Path,
    transform: impl FnOnce(Option<&str>) -> Result<Option<String>>,
) -> Result<Value> {
    mutate_with_mode(req, id, path, None, transform)
}
pub fn mutate_with_mode(
    req: &Value,
    id: &str,
    path: &Path,
    mode: Option<u32>,
    transform: impl FnOnce(Option<&str>) -> Result<Option<String>>,
) -> Result<Value> {
    mutate_target(req, id, &publication_target(path)?, mode, transform)
}

/// The outer config lock, when present, is held on this exact target.
pub(crate) fn mutate_target(
    req: &Value,
    id: &str,
    path: &Path,
    mode: Option<u32>,
    transform: impl FnOnce(Option<&str>) -> Result<Option<String>>,
) -> Result<Value> {
    let dry = req["dry_run"] == true;
    let remove = req["op"] == "setup_remove";
    if remove && !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(
            json!({"target":id,"path":path,"status":"unchanged","backupPath":null,"detail":"Configuration checked"}),
        );
    }
    let lock_path = {
        let mut s = path.as_os_str().to_os_string();
        s.push(".cito.lock");
        PathBuf::from(s)
    };
    let old = {
        let _lock = if dry {
            None
        } else {
            Some(FileLock::acquire(&lock_path)?)
        };
        if path.is_symlink() {
            return Err("Publication target changed before mutation".into());
        }
        let old = read_optional(path)?;
        let next = match transform(old.as_deref()) {
            Err(error) if error == MCP_CONFLICT => {
                return Ok(
                    json!({"target":id,"path":path,"status":"conflict","backupPath":null,"detail":error}),
                )
            }
            result => result?,
        };
        let content_changed = next != old;
        let changed = content_changed
            || (next.is_some()
                && mode.is_some_and(|m| {
                    fs::symlink_metadata(path).is_ok_and(|p| p.mode() & 0o7777 != m)
                }));
        if !dry && path.is_symlink() {
            return Err("Publication target changed during mutation".into());
        }
        let status = if !changed {
            "unchanged"
        } else if old.is_none() && next.is_some() {
            "created"
        } else {
            "updated"
        };
        let mut backup = None;
        if changed && !dry {
            if !remove && content_changed {
                if let Some(ref content) = old {
                    let mut backup_name = path.as_os_str().to_os_string();
                    backup_name.push(format!(".bak.{}", random_uuid_v4()));
                    let p = PathBuf::from(backup_name);
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&p)
                        .map_err(|e| e.to_string())?;
                    file.write_all(content.as_bytes())
                        .map_err(|e| e.to_string())?;
                    file.sync_all().map_err(|e| e.to_string())?;
                    backup = Some(p);
                }
            }
            match next {
                Some(ref s) => atomic_write_target(path, s.as_bytes(), mode, || Ok(()))?,
                None => {
                    if path.exists() {
                        fs::remove_file(path).map_err(|e| e.to_string())?
                    }
                }
            }
        }
        if !dry && (remove || old.is_none() && !changed) {
            if remove {
                clean_sidecars(path);
            }
            let _ = fs::remove_file(&lock_path);
        }
        (status, backup)
    };
    Ok(
        json!({"target":id,"path":path,"status":old.0,"backupPath":old.1,"detail":if dry{"Planned configuration update"}else{"Configuration checked"}}),
    )
}
/// Remove an obsolete entry, not the target it might point to.
pub fn remove_legacy_file(req: &Value, id: &str, path: &Path) -> Result<Value> {
    let dry = req["dry_run"] == true;
    let result = if dry {
        fs::symlink_metadata(path).and_then(|entry| {
            if entry.is_dir() {
                Err(std::io::Error::from(std::io::ErrorKind::IsADirectory))
            } else {
                Ok(())
            }
        })
    } else {
        fs::remove_file(path)
    };
    let status = match result {
        Ok(()) => "updated",
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "unchanged",
        Err(error) => return Err(error.to_string()),
    };
    Ok(
        json!({"target":id,"path":path,"status":status,"backupPath":null,"detail":if dry{"Planned configuration update"}else{"Configuration checked"}}),
    )
}

pub fn json_mutate(
    req: &Value,
    id: &str,
    path: &Path,
    transform: impl FnOnce(&mut Value) -> Result<()>,
) -> Result<Value> {
    mutate(req, id, path, |old| {
        let mut v = match old {
            Some(s) => serde_json::from_str::<Value>(s)
                .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?,
            None => json!({}),
        };
        if !v.is_object() {
            return Err("Expected JSON object".into());
        }
        let original = v.clone();
        transform(&mut v)?;
        if v == original {
            return Ok(old.map(str::to_string));
        }
        Ok(Some(format!(
            "{}\n",
            serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn optional_byte_reads_distinguish_absence_from_binary_data_and_errors() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        fs::create_dir(&root).unwrap();
        let path = root.join("bytes");
        let missing = read_optional_bytes(&path);
        fs::write(&path, [0xff, 0x00]).unwrap();
        let bytes = read_optional_bytes(&path);
        let invalid = read_optional_bytes(&root);
        fs::remove_dir_all(root).unwrap();
        assert_eq!(missing, Ok(None));
        assert_eq!(bytes, Ok(Some(vec![0xff, 0x00])));
        assert!(invalid.is_err());
    }

    #[test]
    fn publication_reports_parent_sync_failure_after_rename() {
        let dir = std::env::temp_dir().join(random_uuid_v4());
        let path = dir.join("settings");
        let result = atomic_write_checked(&path, b"published", None, || {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).map_err(|e| e.to_string())
        });
        let readable = File::open(&dir).is_ok();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"published");
        fs::remove_dir_all(dir).unwrap();
        if readable {
            result.unwrap(); // Privileged runners can still sync this directory.
        } else {
            assert!(result.unwrap_err().contains("sync parent directory"));
        }
    }

    #[test]
    fn disconnect_drains_wake_before_removing_its_runtime() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        let req = json!({"op":"setup_remove","state_dir":root});
        let path = root.join("activity/sample/session.wake.lock");
        let guard = FileLock::acquire(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(()).unwrap();
            remove_setup_runtime(&req, "activity/sample", None).unwrap();
            tx.send(()).unwrap();
        });
        rx.recv().unwrap();
        let blocked = rx.recv_timeout(Duration::from_millis(100)).is_err();
        let held = path.exists();
        drop(guard);
        worker.join().unwrap();
        assert!(blocked && held);
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn atomic_publication_preserves_link_and_target_mode() {
        let root = std::env::temp_dir().join(format!(
            "cito-publication-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let target = root.join("new/settings");
        let link = root.join("link");
        std::os::unix::fs::symlink("new/settings", &link).unwrap();
        atomic_write(&link, b"created").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"created");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        atomic_write(&link, b"updated").unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        atomic_write_with_mode(&link, b"private", Some(0o600)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"private");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        std::os::unix::fs::symlink("cycle", root.join("cycle")).unwrap();
        assert!(atomic_write(&root.join("cycle"), b"bad").is_err());
        std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
        std::os::unix::fs::symlink("dangling", root.join("chain")).unwrap();
        assert!(atomic_write(&root.join("chain"), b"bad").is_err());
        assert!(root.join("dangling").is_symlink());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mutation_preserves_symlink_target_mode_and_absent_file_cleanliness() {
        let root = std::env::temp_dir().join(format!(
            "cito-mutate-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("settings");
        let link = root.join("alias");
        fs::write(&target, "original").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mutation = mutate(&json!({"op":"setup_apply"}), "fixture", &link, |old| {
            assert_eq!(old, Some("original"));
            Ok(Some("updated".into()))
        })
        .unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "updated");
        let backup = PathBuf::from(mutation["backupPath"].as_str().unwrap());
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&backup).unwrap(), "original");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        mutate(&json!({"op":"setup_remove"}), "fixture", &link, |_| {
            Ok(None)
        })
        .unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!target.exists());
        assert!(!root.join("settings.cito.lock").exists());
        let missing = root.join("missing/parent/settings");
        mutate(&json!({"op":"setup_remove"}), "fixture", &missing, |_| {
            Ok(None)
        })
        .unwrap();
        assert!(!root.join("missing").exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let dangling = root.join("dangling");
        std::os::unix::fs::symlink("new/parent/settings", &dangling).unwrap();
        mutate(&json!({"op":"setup_apply"}), "fixture", &dangling, |old| {
            assert_eq!(old, None);
            Ok(Some("created through link".into()))
        })
        .unwrap();
        assert!(fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_to_string(root.join("new/parent/settings")).unwrap(),
            "created through link"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mode_repair_and_cleanup_respect_target_and_sidecar_ownership() {
        let root = std::env::temp_dir().join(random_uuid_v4());
        fs::create_dir(&root).unwrap();
        let path = root.join("settings");
        fs::write(&path, "same").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        for dry in [true, false] {
            let result = mutate_with_mode(
                &json!({"dry_run":dry}),
                "sample",
                &path,
                Some(0o600),
                |old| Ok(old.map(str::to_string)),
            )
            .unwrap();
            assert_eq!(result["status"], "updated");
            assert_eq!(
                fs::metadata(&path).unwrap().mode() & 0o777,
                if dry { 0o644 } else { 0o600 }
            );
        }
        for suffix in [".tmp-1-2-3", ".tmp-personal", ".bak.manual"] {
            fs::write(root.join(format!("settings{suffix}")), "keep").unwrap();
        }
        mutate(&json!({"op":"setup_remove"}), "sample", &path, |_| Ok(None)).unwrap();
        assert!(!root.join("settings.tmp-1-2-3").exists());
        assert!(root.join("settings.tmp-personal").exists());
        let manual = root.join("settings.bak.manual");
        assert!(mutate(&json!({}), "sample", &path, |_| {
            std::os::unix::fs::symlink(&manual, &path).unwrap();
            Ok(Some("other".into()))
        })
        .is_err());
        assert!(
            mutate_target(&json!({}), "sample", &path, Some(0o600), |_| Ok(Some(
                "other".into()
            )))
            .is_err()
        );
        assert_eq!(fs::read_to_string(manual).unwrap(), "keep");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remove_sidecar_and_absent_file_creation_share_one_mutation_owner() {
        let root =
            std::env::temp_dir().join(format!("cito-lock-{}-{}", std::process::id(), now_ms()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("settings");
        fs::write(&path, "0").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(12));
        let workers: Vec<_> = (0..12)
            .map(|_| {
                let (path, barrier) = (path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..8 {
                        mutate(&json!({"op":"setup_remove"}), "fixture", &path, |old| {
                            let n: usize = old.unwrap_or("0").parse().unwrap();
                            std::thread::sleep(Duration::from_millis(1));
                            Ok(Some((n + 1).to_string()))
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "96");
        assert!(!root.join("settings.cito.lock").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_file_locks_coexist_and_exclude_writers_until_both_drop() {
        let root = std::env::temp_dir().join(format!("cito-shared-lock-{}", random_uuid_v4()));
        fs::create_dir(&root).unwrap();
        let path = root.join("wake.lock");
        let first = FileLock::try_acquire_shared(&path).unwrap().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let second = FileLock::try_acquire_shared(&path).unwrap().unwrap();
        let try_exclusive = || {
            FileLock::acquire_interruptible(&path, &mut || Err("Exclusive lock contended".into()))
        };
        assert!(matches!(try_exclusive(), Err(error) if error == "Exclusive lock contended"));
        drop(first);
        assert!(matches!(try_exclusive(), Err(error) if error == "Exclusive lock contended"));
        drop(second);

        let exclusive = try_exclusive().unwrap();
        assert!(FileLock::try_acquire_shared(&path).unwrap().is_none());
        drop(exclusive);
        assert!(FileLock::try_acquire_shared(&path).unwrap().is_some());

        let link = root.join("link.lock");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(FileLock::try_acquire_shared(&link).is_err());
        assert!(FileLock::try_acquire_shared(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remove_except_atomically_removes_unprotected_tree_and_preserves_kept_paths() {
        let root = std::env::temp_dir().join(format!("cito-remove-except-{}", random_uuid_v4()));
        let keep_dir = root.join("keep");
        let kept_file = keep_dir.join("config.json");
        let drop_sub = keep_dir.join("stale");
        let drop_tree = root.join("runtime");
        fs::create_dir_all(&drop_sub).unwrap();
        fs::create_dir_all(drop_tree.join("nested")).unwrap();
        fs::write(&kept_file, "{}").unwrap();
        fs::write(drop_sub.join("old.txt"), "old").unwrap();
        fs::write(drop_tree.join("nested/item.txt"), "x").unwrap();

        assert!(remove_except(&drop_tree, std::slice::from_ref(&kept_file)).unwrap());
        assert!(!drop_tree.exists());
        assert!(remove_except(&keep_dir, std::slice::from_ref(&kept_file)).unwrap());
        assert!(kept_file.exists());
        assert!(!drop_sub.exists());
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["keep"]);
        fs::remove_dir_all(root).unwrap();
    }
}
