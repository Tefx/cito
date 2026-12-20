//! Process-wide shutdown and notification pipe shared by the daemon and its workers.
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
pub(super) static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

pub(super) fn start(write_fd: std::os::fd::RawFd) {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    SIGNAL_PIPE.store(write_fd, Ordering::SeqCst);
}

pub(super) extern "C" fn handle_daemon_sig(_: libc::c_int) {
    request_shutdown();
    wake_daemon();
}

pub(super) fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

pub(super) fn wake_daemon() {
    let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: write is async-signal-safe. The daemon keeps this nonblocking
        // descriptor open until workers join and the previous handlers are restored.
        unsafe {
            libc::write(fd, [1u8].as_ptr().cast(), 1);
        }
    }
}

pub(super) fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}
