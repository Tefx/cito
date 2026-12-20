use super::Result;
use std::time::Duration;

#[derive(Default)]
pub struct RetryBackoff {
    failures: u32,
}
impl RetryBackoff {
    pub fn reset(&mut self) {
        self.failures = 0;
    }
    pub fn failed(&mut self) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let base = 250u64.saturating_mul(1u64 << self.failures.saturating_sub(1).min(7));
        let mut random = [0u8; 2];
        let _ = getrandom::getrandom(&mut random);
        Duration::from_millis(
            (base + u16::from_ne_bytes(random) as u64 % (base / 4 + 1)).min(30_000),
        )
    }
}

/// Coalescing nonblocking wake pipe. Ownership keeps descriptors valid during poll.
pub struct WakePipe {
    read: std::os::unix::net::UnixStream,
    write: std::os::unix::net::UnixStream,
}
impl WakePipe {
    pub fn new() -> Result<Self> {
        let (read, write) = std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
        read.set_nonblocking(true).map_err(|e| e.to_string())?;
        write.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(Self { read, write })
    }
    pub fn read_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.read.as_raw_fd()
    }
    pub fn write_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.write.as_raw_fd()
    }
    pub fn notify(&self) {
        // SAFETY: the owned stream remains valid; a full pipe already represents a wakeup.
        unsafe {
            libc::write(self.write_fd(), [1u8].as_ptr().cast(), 1);
        }
    }
    pub fn drain(&self) {
        let mut bytes = [0u8; 256];
        // SAFETY: read borrows a writable live buffer and never blocks.
        while unsafe { libc::read(self.read_fd(), bytes.as_mut_ptr().cast(), bytes.len()) } > 0 {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::poll_until;
    use super::*;

    #[test]
    fn retry_backoff_is_bounded_and_reset_restores_the_initial_interval() {
        let mut backoff = RetryBackoff::default();
        let first = backoff.failed();
        assert!((Duration::from_millis(250)..=Duration::from_millis(312)).contains(&first));
        let second = backoff.failed();
        assert!(second >= Duration::from_millis(500));
        for _ in 0..100 {
            assert!(backoff.failed() <= Duration::from_secs(30));
        }
        backoff.reset();
        assert!(backoff.failed() < Duration::from_millis(500));
    }

    #[test]
    fn wake_pipe_blocks_until_notification_and_coalesces_without_losing_readiness() -> Result<()> {
        use std::time::Instant;
        let wake = WakePipe::new()?;
        let poll = |deadline| {
            let mut fds = [libc::pollfd {
                fd: wake.read_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            Ok::<_, String>(
                poll_until(&mut fds, Some(deadline))? && fds[0].revents & libc::POLLIN != 0,
            )
        };
        assert!(!poll(Instant::now() + Duration::from_millis(5))?);
        std::thread::scope(|scope| -> Result<()> {
            let (ready, wait) = std::sync::mpsc::channel();
            let waiter = scope.spawn(move || {
                ready.send(()).map_err(|e| e.to_string())?;
                poll(Instant::now() + Duration::from_secs(2))
            });
            wait.recv_timeout(Duration::from_secs(2))
                .map_err(|e| e.to_string())?;
            for _ in 0..10 {
                wake.notify();
            }
            assert!(waiter.join().map_err(|_| "Wake waiter panicked")??);
            Ok(())
        })?;
        wake.drain();
        assert!(!poll(Instant::now())?);
        Ok(())
    }
}
