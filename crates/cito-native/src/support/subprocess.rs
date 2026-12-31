//! Deadline-aware pipe draining and owned subprocess-group cleanup.
use super::{Duration, File, Result};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Instant;

#[cfg(target_os = "linux")]
fn open_pidfd(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open takes a positive PID and zero flags; a successful
    // result transfers ownership of a new close-on-exec descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful syscall returned a new owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
fn needs_numeric_group_signal(group: bool, error: &io::Error) -> bool {
    group && matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS))
}

/// A process selected by its OS start identity, not just a numeric PID.
pub(crate) struct VerifiedProcess<'a> {
    pid: u32,
    start: &'a str,
    watch: OwnedFd,
    #[cfg(target_os = "linux")]
    pollable: bool,
}

impl<'a> VerifiedProcess<'a> {
    pub(crate) fn open(pid: u32, start: &'a str) -> Result<Self> {
        if pid <= 1 || pid > i32::MAX as u32 || pid == std::process::id() {
            return Err("Cannot signal this process ID".into());
        }
        #[cfg(target_os = "macos")]
        let watch = child_exit_fd(pid)?;
        #[cfg(target_os = "linux")]
        let (watch, pollable) = match open_pidfd(pid) {
            Ok(fd) => (fd, true),
            // pidfd_send_signal also accepts a /proc/<pid> directory descriptor.
            // Do not drop back to a numeric PID if neither kernel path works.
            Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => (
                File::open(format!("/proc/{pid}"))
                    .map_err(|e| e.to_string())?
                    .into(),
                false,
            ),
            Err(e) => return Err(e.to_string()),
        };
        let process = Self {
            pid,
            start,
            watch,
            #[cfg(target_os = "linux")]
            pollable,
        };
        process.check_identity()?;
        Ok(process)
    }

    fn check_identity(&self) -> Result<()> {
        if !super::same_user_process(self.pid)
            || !super::process_instance_matches(self.pid, self.start)
        {
            return Err("Process ownership or start identity changed".into());
        }
        Ok(())
    }

    pub(crate) fn terminate(&self) -> Result<()> {
        self.signal(libc::SIGTERM, false)
    }

    fn signal(&self, signal: i32, group: bool) -> Result<()> {
        if group {
            // SAFETY: getpgid only queries the selected PID's process group.
            if unsafe { libc::getpgid(self.pid as i32) } != self.pid as i32 {
                return Err("Wake child no longer leads its process group".into());
            }
        }
        self.check_identity()?;
        #[cfg(target_os = "linux")]
        // SAFETY: the live descriptor refers to the verified generation;
        // null siginfo requests the standard kernel-generated signal info.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.watch.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                if group {
                    libc::PIDFD_SIGNAL_PROCESS_GROUP
                } else {
                    0
                },
            )
        };
        #[cfg(target_os = "macos")]
        let sent = {
            if self.wait_until(Instant::now())? {
                return Err("Process exited before signaling".into());
            }
            let pid = self.pid as i32;
            // SAFETY: the selected same-user generation and, for group signals,
            // its dedicated group were checked against the kernel exit watch.
            unsafe { libc::kill(if group { -pid } else { pid }, signal) }
        };
        if sent == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        #[cfg(target_os = "linux")]
        if needs_numeric_group_signal(group, &error) {
            return self.signal_numeric_group(signal);
        }
        Err(format!("Cannot signal verified process: {error}"))
    }

    #[cfg(target_os = "linux")]
    fn signal_numeric_group(&self, signal: i32) -> Result<()> {
        // Linux < 6.9 supports pidfds but not signaling a group through one.
        // Revalidate both the invocation and group at the numeric syscall boundary.
        let pid = self.pid as i32;
        let settle = |error: io::Error| {
            if error.raw_os_error() == Some(libc::ESRCH)
                && !super::process_instance_matches(self.pid, self.start)
                && process_group_absent(pid)
            {
                Ok(())
            } else {
                Err(format!("Cannot signal verified process group: {error}"))
            }
        };
        self.check_identity()?;
        // SAFETY: getpgid queries the positive, verified process ID.
        let pgid = unsafe { libc::getpgid(pid) };
        if pgid == -1 {
            return settle(io::Error::last_os_error());
        }
        if pgid != pid {
            return Err("Wake child no longer leads its process group".into());
        }
        if self.pollable && self.wait_until(Instant::now())? {
            return settle(io::Error::from_raw_os_error(libc::ESRCH));
        }
        self.check_identity()?;
        // SAFETY: the dedicated group and same-user invocation were checked
        // immediately above. Older kernels cannot combine these checks with kill.
        if unsafe { libc::kill(-pgid, signal) } != 0 {
            return settle(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn wait_until(&self, deadline: Instant) -> Result<bool> {
        #[cfg(target_os = "linux")]
        if !self.pollable {
            while super::alive(self.pid)
                && !super::process_is_zombie(self.pid)
                && super::process_start(self.pid).is_none_or(|start| {
                    super::same_process_instance(self.pid, self.start, self.pid, &start)
                        != Some(false)
                })
            {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(false);
                }
                std::thread::sleep(left.min(Duration::from_millis(20)));
            }
            return Ok(true);
        }
        poll_until(
            &mut [libc::pollfd {
                fd: self.watch.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }],
            Some(deadline),
        )
    }
}

/// At expiry, terminate a verifiably owned orphan group. Missing identity
/// while the group still exists cannot authorize a group signal or safe reuse.
pub(crate) fn reclaim_process_group(pid: u32, start: &str, expired: bool) -> Result<bool> {
    if let Some(actual) = super::process_start(pid) {
        match super::same_process_instance(pid, start, pid, &actual) {
            Some(false) => return Ok(true),
            Some(true) if expired => {
                let process = VerifiedProcess::open(pid, start)?;
                process.signal(libc::SIGKILL, true)?;
                return process.wait_until(Instant::now() + Duration::from_millis(50));
            }
            _ => return Ok(false),
        }
    }
    Ok(!super::alive(pid) && process_group_absent(pid as i32))
}

fn process_group_absent(pgid: i32) -> bool {
    // SAFETY: signal zero only checks whether the group ID is occupied.
    (unsafe { libc::kill(-pgid, 0) }) != 0
        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Observe an owned, unreaped child without releasing its PID before cleanup.
pub fn child_exit_fd(pid: u32) -> Result<std::os::fd::OwnedFd> {
    child_exit_watch(pid)?.ok_or_else(|| std::io::Error::from_raw_os_error(libc::ESRCH).to_string())
}

// For an owned, unreaped child ESRCH at registration means exit won the race.
fn child_exit_watch(pid: u32) -> Result<Option<std::os::fd::OwnedFd>> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: kqueue returns a new descriptor and kevent borrows initialized data.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        let change = libc::kevent {
            ident: pid as _,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        if unsafe { libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(None);
            }
            return Err(error.to_string());
        }
        Ok(Some(owned))
    }
    #[cfg(target_os = "linux")]
    {
        open_pidfd(pid).map(Some).map_err(|e| e.to_string())
    }
}

/// Block for descriptor readiness, preserving the absolute deadline across signals.
pub fn poll_until(fds: &mut [libc::pollfd], deadline: Option<std::time::Instant>) -> Result<bool> {
    loop {
        let timeout = deadline
            .map(|at| {
                at.saturating_duration_since(std::time::Instant::now())
                    .as_millis()
                    .saturating_add(1)
                    .min(i32::MAX as u128) as i32
            })
            .unwrap_or(-1);
        // SAFETY: poll borrows a live initialized slice for the duration of the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
        if n >= 0 {
            return Ok(n > 0);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error.to_string());
        }
        if deadline.is_some_and(|at| at <= std::time::Instant::now()) {
            return Ok(false);
        }
    }
}

pub fn wait_child_exit(child: &std::process::Child, timeout: Duration) -> Result<bool> {
    use std::os::fd::AsRawFd;
    let Some(fd) = child_exit_watch(child.id())? else {
        return Ok(true);
    };
    poll_until(
        &mut [libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }],
        Some(std::time::Instant::now() + timeout),
    )
}

/// Kill remaining members of an owned process_group(0) and reap its leader.
/// Call before any reaping wait, while the child still reserves its PGID.
pub fn teardown_child_group(
    child: &mut std::process::Child,
) -> std::io::Result<std::process::ExitStatus> {
    // SAFETY: callers own the dedicated group and have not reaped its leader.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    child.wait()
}

enum Group {
    Owned,
    Inherited,
}

pub fn run_command_with_timeout(
    command: std::process::Command,
    timeout: Duration,
) -> Result<Option<std::process::Output>> {
    // A wrapper may run the plugin below the group leader. Only inherit a
    // group managed by the launching host, never just any terminal group.
    // SAFETY: getpgrp only reads the current process group.
    let pgid = unsafe { libc::getpgrp() } as u32;
    let group = if std::env::var("CITO_PLUGIN_GROUP_OWNER")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .is_some_and(|owner| super::process_parent(pgid) == Some(owner))
    {
        Group::Inherited
    } else {
        Group::Owned
    };
    run(command, None, timeout, [usize::MAX; 2], None, group)
}

/// Drain input/output concurrently under one deadline. Progress checks retain their
/// caller-owned fencing semantics; ordinary subprocess callers need no timer ticks.
pub fn run_piped_command(
    command: std::process::Command,
    input: Option<&[u8]>,
    timeout: Duration,
    limits: [usize; 2],
    progress: Option<&mut dyn FnMut(Duration, u32) -> Result<()>>,
) -> Result<Option<std::process::Output>> {
    run(command, input, timeout, limits, progress, Group::Owned)
}

fn run(
    mut command: std::process::Command,
    input: Option<&[u8]>,
    timeout: Duration,
    limits: [usize; 2],
    mut progress: Option<&mut dyn FnMut(Duration, u32) -> Result<()>>,
    group: Group,
) -> Result<Option<std::process::Output>> {
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let started = std::time::Instant::now();
    let deadline = started + timeout;
    if matches!(group, Group::Owned) {
        command.process_group(0);
    }
    // Command::spawn also rejects interior NULs in the executable or any argument.
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let result = (|| -> Result<Option<[Vec<u8>; 2]>> {
        let mut stdin = child.stdin.take();
        if input.is_none() {
            stdin.take();
        }
        if input.is_some() && stdin.is_none() {
            return Err("Missing subprocess stdin".into());
        }
        let input = input.unwrap_or_default();
        let mut written = 0;
        let mut pipes = [
            child.stdout.take().map(|p| File::from(OwnedFd::from(p))),
            child.stderr.take().map(|p| File::from(OwnedFd::from(p))),
        ];
        for fd in stdin
            .iter()
            .map(AsRawFd::as_raw_fd)
            .chain(pipes.iter().flatten().map(AsRawFd::as_raw_fd))
        {
            // SAFETY: these owned pipes remain live through the drain.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
            }
        }
        let mut exited = child_exit_watch(child.id())?;
        let kill_descendants = || {
            if matches!(group, Group::Owned) {
                // SAFETY: the unreaped child reserves its owned process-group ID.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
            }
        };
        if exited.is_none() {
            kill_descendants();
        }
        let mut output = [Vec::new(), Vec::new()];
        loop {
            if std::time::Instant::now() >= deadline {
                return Ok(None);
            }
            if let Some(progress) = progress.as_mut() {
                progress(started.elapsed(), child.id())?;
                if std::time::Instant::now() >= deadline {
                    return Ok(None);
                }
            }
            if let Some(pipe) = stdin.as_mut() {
                if written < input.len() {
                    match pipe.write(&input[written..]) {
                        Ok(0) => return Err("Child closed stdin before input completed".into()),
                        Ok(n) => written += n,
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                            ) => {}
                        Err(e) => return Err(e.to_string()),
                    }
                }
                if written == input.len() {
                    stdin.take();
                }
            }
            for ((pipe, buffer), limit) in pipes.iter_mut().zip(&mut output).zip(limits) {
                if let Some(reader) = pipe {
                    let mut bytes = [0u8; 8192];
                    // Read one chunk per stream so a busy writer cannot starve the
                    // deadline, input writes, peer stream, or progress callback.
                    match reader.read(&mut bytes) {
                        Ok(0) => *pipe = None,
                        Ok(n) => {
                            if n > limit.saturating_sub(buffer.len()) {
                                return Err("Output exceeds limit".into());
                            }
                            buffer.extend_from_slice(&bytes[..n]);
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                            ) => {}
                        Err(e) => return Err(e.to_string()),
                    }
                }
            }
            if exited.is_none() {
                if written != input.len() {
                    return Err("Child exited before input completed".into());
                }
                if pipes.iter().all(Option::is_none) {
                    return Ok(Some(output));
                }
            }
            let mut fds = [
                libc::pollfd {
                    fd: stdin.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                    events: libc::POLLOUT,
                    revents: 0,
                },
                libc::pollfd {
                    fd: pipes[0].as_ref().map_or(-1, AsRawFd::as_raw_fd),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: pipes[1].as_ref().map_or(-1, AsRawFd::as_raw_fd),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: exited.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let wake_at = if progress.is_some() {
                deadline.min(std::time::Instant::now() + Duration::from_millis(250))
            } else {
                deadline
            };
            poll_until(&mut fds, Some(wake_at))?;
            if fds[3].revents != 0 {
                exited = None;
                kill_descendants();
            }
        }
    })();
    let status = match group {
        Group::Owned => {
            if !matches!(result, Ok(Some(_))) {
                // SAFETY: the child remains unreaped until wait, reserving the group ID.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGTERM);
                }
                let _ = wait_child_exit(&child, Duration::from_millis(50));
            }
            teardown_child_group(&mut child)
        }
        Group::Inherited => {
            let _ = child.kill();
            child.wait()
        }
    }
    .map_err(|e| e.to_string());
    let Some([stdout, stderr]) = result? else {
        return Ok(None);
    };
    Ok(Some(std::process::Output {
        status: status?,
        stdout,
        stderr,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[cfg(target_os = "linux")]
    #[test]
    fn numeric_fallback_is_only_for_unsupported_pidfd_group_signals() {
        for (errno, unsupported) in [
            (libc::EINVAL, true),
            (libc::ENOSYS, true),
            (libc::ESRCH, false),
            (libc::EPERM, false),
            (libc::EBADF, false),
        ] {
            let error = io::Error::from_raw_os_error(errno);
            assert_eq!(needs_numeric_group_signal(true, &error), unsupported);
            assert!(!needs_numeric_group_signal(false, &error));
        }
    }

    #[test]
    fn nested_helper_shares_the_cancelable_plugin_group() {
        if std::env::var_os("TEST_GROUP_LEADER").is_some() {
            let mut helper = Command::new("/bin/sh");
            helper
                .args(["-c", "exec /bin/ps -o pgid= -p $$"])
                .stdout(Stdio::piped());
            let output = run_command_with_timeout(helper, Duration::from_secs(2))
                .unwrap()
                .unwrap();
            assert!(output.status.success());
            std::fs::write("helper.pgid", output.stdout).unwrap();
            return;
        }
        use serde_json::json;
        let root = std::env::temp_dir().join(crate::support::random_uuid_v4());
        let dir = root.join("sample");
        std::fs::create_dir_all(&dir).unwrap();
        let script = r#"read -r request
            TEST_GROUP_LEADER=1 "$1" --exact "$2" >&2 || exit 1
            printf '{"leader":%s}\n' "$$""#;
        let manifest = json!({"id":"sample", "displayName":"Sample", "command":["/bin/sh", "-c", script, "sample", std::env::current_exe().unwrap(), "support::subprocess::tests::nested_helper_shares_the_cancelable_plugin_group"]});
        std::fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
        let plugin = crate::plugins::parse_manifest_dir(&dir, false).unwrap();
        let reply = crate::plugins::plugin_request(&plugin, &json!({"op":"probe"}));
        let pgid = std::fs::read_to_string(dir.join("helper.pgid"));
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(reply.unwrap()["leader"].to_string(), pgid.unwrap().trim());
    }

    #[test]
    fn early_success_cannot_hide_short_stdin_or_invalid_argv() {
        let mut early = Command::new("/usr/bin/true");
        early.stdin(Stdio::piped());
        let input = vec![0; 4 << 20];
        assert!(
            run_piped_command(early, Some(&input), Duration::from_secs(2), [0; 2], None).is_err()
        );
        let mut complete = Command::new("/usr/bin/wc");
        complete
            .arg("-c")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let output = run_piped_command(
            complete,
            Some(&input),
            Duration::from_secs(2),
            [64; 2],
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            input.len().to_string()
        );
        let mut invalid = Command::new("/usr/bin/true");
        invalid.arg("before\0after");
        assert!(run_command_with_timeout(invalid, Duration::from_secs(1)).is_err());
    }
}
