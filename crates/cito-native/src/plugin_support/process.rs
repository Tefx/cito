use super::Result;
use serde_json::{json, Value};
#[cfg(not(target_os = "macos"))]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Linux may truncate comm in the middle of a UTF-8 sequence. Only the fields
// after the last ')' are ASCII, and comm itself may contain parentheses.
#[cfg(any(test, not(target_os = "macos")))]
fn stat_field(bytes: &[u8], index: usize) -> Option<&str> {
    let end = bytes.iter().rposition(|&b| b == b')')?;
    std::str::from_utf8(&bytes[end + 1..])
        .ok()?
        .split_ascii_whitespace()
        .nth(index)
}

pub(crate) use super::subprocess::{reclaim_process_group, VerifiedProcess};

#[cfg(target_os = "linux")]
fn linux_start_parts(identity: &str) -> Option<(&str, u64)> {
    let (boot, ticks) = identity.split_once(':')?;
    let ticks = ticks
        .parse::<u64>()
        .ok()
        .filter(|n| n.to_string() == ticks)?;
    (boot.len() == 36
        && boot.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        }))
    .then_some((boot, ticks))
}

pub fn process_start(pid: u32) -> Option<String> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        process_info(pid)
            .ok()
            .map(|info| format!("{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec))
    }
    #[cfg(target_os = "linux")]
    {
        use std::sync::OnceLock;
        static BOOT_ID: OnceLock<String> = OnceLock::new();
        let boot = match BOOT_ID.get() {
            Some(boot) => boot,
            None => {
                let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
                let boot = boot.trim_end();
                linux_start_parts(&format!("{boot}:0"))?;
                BOOT_ID.get_or_init(|| boot.to_owned())
            }
        };
        let bytes = fs::read(format!("/proc/{pid}/stat")).ok()?;
        let ticks: u64 = stat_field(&bytes, 19)?.parse().ok()?;
        Some(format!("{boot}:{ticks}"))
    }
}

/// Compare full invocation identities. Missing or legacy Linux tick-only
/// identities are not proof either of continuity or of replacement.
pub fn same_process_instance(old_pid: u32, old_start: &str, pid: u32, start: &str) -> Option<bool> {
    if [old_pid, pid]
        .iter()
        .any(|pid| *pid == 0 || *pid > i32::MAX as u32)
    {
        return None;
    }
    #[cfg(target_os = "macos")]
    let same_start = process_start_time(old_start)? == process_start_time(start)?;
    #[cfg(target_os = "linux")]
    let same_start = linux_start_parts(old_start)? == linux_start_parts(start)?;
    Some(old_pid == pid && same_start)
}

#[cfg(target_os = "linux")]
pub(crate) fn process_is_zombie(pid: u32) -> bool {
    fs::read(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| matches!(stat_field(&stat, 0), Some("Z" | "X")))
}

/// Verify a captured invocation against the current kernel snapshot.
pub fn process_instance_matches(pid: u32, start: &str) -> bool {
    process_start(pid)
        .is_some_and(|live| same_process_instance(pid, start, pid, &live) == Some(true))
}

#[cfg(target_os = "macos")]
pub fn process_start_time(started_at: &str) -> Option<SystemTime> {
    let (seconds, micros) = started_at.split_once(':')?;
    let micros = micros.parse::<u32>().ok().filter(|n| *n < 1_000_000)?;
    UNIX_EPOCH.checked_add(Duration::new(seconds.parse().ok()?, micros * 1_000))
}

pub fn process_parent(p: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    let parent = process_info(p).ok()?.pbi_ppid;
    #[cfg(not(target_os = "macos"))]
    let parent = stat_field(&fs::read(format!("/proc/{p}/stat")).ok()?, 1)?
        .parse()
        .ok()?;
    (parent > 0 && parent != p).then_some(parent)
}

#[cfg(target_os = "macos")]
fn process_info(pid: u32) -> Result<libc::proc_bsdinfo> {
    // SAFETY: proc_pidinfo writes exactly the size of this initialized C structure.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    if unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    } != size
    {
        return Err("Cannot inspect endpoint process".into());
    }
    Ok(info)
}
#[cfg(target_os = "macos")]
fn descriptor_path(pid: u32, fd: i32) -> Option<(PathBuf, libc::mode_t)> {
    // Darwin's vnode_fdinfowithpath is proc_fileinfo followed by vnode_info_path.
    #[repr(C)]
    struct VnodeFdPath {
        open_flags: u32,
        status: u32,
        offset: i64,
        kind: i32,
        guard_flags: u32,
        vnode: libc::vnode_info_path,
    }
    // SAFETY: the initialized repr(C) buffer exactly matches sys/proc_info.h.
    let mut info: VnodeFdPath = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    // PROC_PIDFDVNODEPATHINFO = 2; libc exposes the function but not this flavor.
    if unsafe {
        libc::proc_pidfdinfo(
            pid as i32,
            fd,
            2,
            (&mut info as *mut VnodeFdPath).cast(),
            size,
        )
    } != size
    {
        return None;
    }
    let bytes: Vec<u8> = info
        .vnode
        .vip_path
        .iter()
        .flatten()
        .map(|c| *c as u8)
        .take_while(|c| *c != 0)
        .collect();
    use std::os::unix::ffi::OsStringExt;
    Some((
        std::ffi::OsString::from_vec(bytes).into(),
        info.vnode.vip_vi.vi_stat.vst_mode,
    ))
}
#[cfg(not(target_os = "macos"))]
fn descriptor_path(pid: u32, fd: i32) -> Option<(PathBuf, libc::mode_t)> {
    use std::os::unix::fs::MetadataExt;
    let link = format!("/proc/{pid}/fd/{fd}");
    Some((
        std::fs::read_link(&link).ok()?,
        std::fs::metadata(link).ok()?.mode() as libc::mode_t,
    ))
}
pub fn process_has_tty(pid: u32) -> bool {
    let terminal = |(path, mode): &(PathBuf, libc::mode_t)| {
        let path = path.to_string_lossy();
        *mode & libc::S_IFMT == libc::S_IFCHR
            && (path.starts_with("/dev/tty") || path.starts_with("/dev/pts/"))
    };
    let Some(stdin) = descriptor_path(pid, 0) else {
        return false;
    };
    if terminal(&stdin) {
        return true;
    }
    // Null, pipes and sockets cannot borrow the inherited stdout terminal.
    if stdin.0 == Path::new("/dev/null")
        || !stdin.0.is_absolute()
        || matches!(stdin.1 & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK)
    {
        return false;
    }
    descriptor_path(pid, 1).as_ref().is_some_and(terminal)
}

pub fn same_user_process(pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: geteuid only reads process credentials.
        process_info(pid).is_ok_and(|info| info.pbi_uid == unsafe { libc::geteuid() })
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(format!("/proc/{pid}"))
            .is_ok_and(|meta| meta.uid() == unsafe { libc::geteuid() })
    }
}

// A launcher may scope discovery to its own descendants. Use the same boundary
// for process enumeration and ancestor walks so an enclosing harness cannot leak in.
pub(super) fn discovery_root() -> Option<u32> {
    std::env::var("CITO_PROCESS_DISCOVERY_ROOT_PID")
        .ok()
        .and_then(|s| s.parse().ok())
}

pub(crate) fn process_executable_path(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::CStr, os::unix::ffi::OsStrExt};
        let mut bytes = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: libproc writes at most the supplied capacity into a live buffer.
        if unsafe { libc::proc_pidpath(pid as i32, bytes.as_mut_ptr().cast(), bytes.len() as u32) }
            <= 0
        {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&bytes).ok()?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())))
    }
    #[cfg(not(target_os = "macos"))]
    {
        fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
}

pub fn process_cwd(pid: u32) -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        // SAFETY: the C structure is writable and path bytes are bounded by its fixed array.
        if unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut libc::proc_vnodepathinfo).cast(),
                size,
            )
        } != size
        {
            return Err("Cannot inspect endpoint working directory".into());
        }
        let bytes = info
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .map(|b| *b as u8)
            .take_while(|b| *b != 0)
            .collect::<Vec<_>>();
        String::from_utf8(bytes).map_err(|_| "Invalid endpoint working directory".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .map_err(|_| "Cannot inspect endpoint working directory")?
            .into_os_string()
            .into_string()
            .map_err(|_| "Invalid endpoint working directory".into())
    }
}
pub fn process_command(pid: u32) -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
        let mut bytes = vec![0u8; 1024 * 1024];
        let mut size = bytes.len();
        // SAFETY: sysctl borrows the initialized MIB and bounded writable byte buffer.
        if unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as _,
                bytes.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        } != 0
            || size < 4
        {
            return Err("Cannot inspect endpoint command".into());
        }
        bytes.truncate(size);
        let argc = i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).max(0) as usize;
        let args = &bytes[4..];
        let executable_end = args
            .iter()
            .position(|b| *b == 0)
            .ok_or("Invalid endpoint command")?;
        let args = &args[executable_end..];
        let start = args.iter().position(|b| *b != 0).unwrap_or(args.len());
        Ok(args[start..]
            .split(|b| *b == 0)
            .take(argc)
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join("\0")
            + "\0")
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|_| "Cannot inspect endpoint command".into())
    }
}
/// Read only the requested launch variables; never expose the environment.
#[cfg(target_os = "linux")]
pub(crate) fn process_launch_vars<const N: usize>(
    pid: u32,
    names: [&str; N],
) -> Result<[Option<String>; N]> {
    let bytes = fs::read(format!("/proc/{pid}/environ"))
        .map_err(|_| "Cannot inspect daemon launch environment")?;
    let mut values = std::array::from_fn(|_| None);
    for entry in bytes.split(|b| *b == 0) {
        for (name, value) in names.iter().zip(&mut values) {
            if let Some(raw) = entry
                .strip_prefix(name.as_bytes())
                .and_then(|s| s.strip_prefix(b"="))
            {
                *value = Some(
                    std::str::from_utf8(raw)
                        .map_err(|_| "Invalid daemon launch environment")?
                        .to_owned(),
                );
            }
        }
    }
    Ok(values)
}

/// Enumerate same-user processes without launching one subprocess per endpoint.
pub(crate) fn all_user_processes() -> Result<Vec<u32>> {
    #[cfg(target_os = "macos")]
    let pids = {
        // SAFETY: proc_listpids first reports capacity, then fills our bounded PID array.
        // libproc's PROC_ALL_PIDS is defined by sys/proc_info.h, absent from libc.
        const PROC_ALL_PIDS: u32 = 1;
        let bytes = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0) };
        if bytes <= 0 {
            return Err("Cannot enumerate endpoint processes".into());
        }
        let mut pids = vec![0u32; bytes as usize / 4 + 128];
        let count = unsafe {
            libc::proc_listpids(
                PROC_ALL_PIDS,
                0,
                pids.as_mut_ptr().cast(),
                (pids.len() * 4) as i32,
            )
        };
        if count < 0 {
            return Err("Cannot enumerate endpoint processes".into());
        }
        pids.truncate(count as usize / 4);
        let uid = unsafe { libc::geteuid() };
        pids.retain(|pid| *pid > 0 && process_info(*pid).is_ok_and(|info| info.pbi_uid == uid));
        pids
    };
    #[cfg(not(target_os = "macos"))]
    let pids: Vec<u32> = {
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::geteuid() };
        std::fs::read_dir("/proc")
            .map_err(|_| "Cannot enumerate endpoint processes")?
            .flatten()
            .filter(|entry| entry.metadata().is_ok_and(|m| m.uid() == uid))
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect()
    };
    Ok(pids)
}

pub fn user_processes() -> Result<Vec<u32>> {
    let mut pids = all_user_processes()?;
    if let Some(root) = discovery_root() {
        let parents: std::collections::HashMap<_, _> = pids
            .iter()
            .filter_map(|&p| Some((p, process_parent(p)?)))
            .collect();
        pids.retain(|p| {
            let mut next = parents.get(p);
            for _ in 0..16 {
                let Some(parent) = next else { break };
                if *parent == root {
                    return true;
                }
                next = parents.get(parent);
            }
            false
        });
    }
    Ok(pids)
}
pub fn process_identity(pid: u32) -> Result<Value> {
    // The command detects a PID reused by another application; start time also binds
    // a cache entry to one invocation when the replacement runs the same application.
    let started_at = process_start(pid).ok_or("Cannot inspect endpoint process")?;
    let command = process_command(pid)?;
    if !process_instance_matches(pid, &started_at) {
        return Err("Endpoint process changed during inspection".into());
    }
    Ok(json!({"command":command,"started_at":started_at}))
}

pub fn alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal 0 checks existence without changing the process.
    unsafe {
        libc::kill(pid as i32, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(test)]
mod tests {
    use super::super::str_at;
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn process_start_time_converts_microseconds_without_overflow() {
        assert_eq!(process_start_time("0:0"), Some(UNIX_EPOCH));
        assert_eq!(
            process_start_time("1:999999"),
            UNIX_EPOCH.checked_add(Duration::new(1, 999_999_000))
        );
        for invalid in [
            "1",
            "1:2:3",
            "1:-1",
            "1:1000000",
            "1:4294967295",
            "18446744073709551615:1",
        ] {
            assert_eq!(process_start_time(invalid), None, "{invalid}");
        }
        let started = process_start(std::process::id()).unwrap();
        assert!(process_start_time(&started).is_some_and(|start| start <= SystemTime::now()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_live_identity_round_trips_boot_id_and_start_ticks() {
        let pid = std::process::id();
        let identity = process_start(pid).unwrap();
        let (boot, ticks) = linux_start_parts(&identity).unwrap();
        assert_eq!(
            boot,
            fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .unwrap()
                .trim_end()
        );
        let stat = fs::read(format!("/proc/{pid}/stat")).unwrap();
        assert_eq!(ticks.to_string(), stat_field(&stat, 19).unwrap());
        assert_eq!(
            same_process_instance(pid, &identity, pid, &identity),
            Some(true)
        );
        assert_eq!(
            same_process_instance(pid, &ticks.to_string(), pid, &identity),
            None
        );
        assert_eq!(
            same_process_instance(
                pid,
                &format!("00000000-0000-0000-0000-000000000000:{ticks}"),
                pid,
                &identity
            ),
            Some(false)
        );
    }

    #[test]
    fn linux_stat_ignores_truncated_utf8_and_parentheses_in_comm() {
        let stat =
            b"22 (worker) \xe2\x82) S 37 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 12345 23";
        assert_eq!(stat_field(stat, 1), Some("37"));
        assert_eq!(stat_field(stat, 19), Some("12345"));
        assert_eq!(stat_field(b"22 (worker", 1), None);
    }

    #[test]
    fn alive_rejects_process_group_and_out_of_range_ids() {
        assert!(!alive(0));
        assert!(!alive(u32::MAX));
        assert!(alive(std::process::id()));
    }

    #[test]
    fn native_process_queries_preserve_invocation_parent_and_cwd() -> Result<()> {
        let pid = std::process::id();
        let identity = process_identity(pid)?;
        assert_eq!(
            process_start(pid).as_deref(),
            identity["started_at"].as_str()
        );
        assert_eq!(process_identity(pid)?, identity);
        // SAFETY: getppid has no pointer or ownership requirements.
        assert_eq!(process_parent(pid), Some(unsafe { libc::getppid() } as u32));
        assert_eq!(
            std::fs::canonicalize(process_cwd(pid)?).map_err(|e| e.to_string())?,
            std::env::current_dir().map_err(|e| e.to_string())?
        );
        assert!(user_processes()?.contains(&pid));
        assert!(!str_at(&identity, "command").unwrap_or("").is_empty());
        assert!(process_identity(u32::MAX).is_err());
        Ok(())
    }
}
