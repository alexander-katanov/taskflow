//! Sleeping until the keyboard or a session has something: `poll(2)` on the terminal and a wake
//! socket that the thread reading a session writes to.

use std::io::{IsTerminal, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// The reading end, owned by the thread that sleeps.
pub struct Wake {
    r: UnixStream,
    w: UnixStream,
    /// asked once: the ioctl can wait for a busy terminal
    stdin_tty: bool,
}

/// Wakes the sleeper; cheap to call for every chunk of output.
pub struct Waker(UnixStream);

impl Waker {
    pub fn wake(&self) {
        // non-blocking: a full buffer means a wake is already pending
        let _ = (&self.0).write(&[1]);
    }
}

impl Wake {
    pub fn new() -> std::io::Result<Wake> {
        let (r, w) = UnixStream::pair()?;
        r.set_nonblocking(true)?;
        w.set_nonblocking(true)?;
        Ok(Wake { r, w, stdin_tty: std::io::stdin().is_terminal() })
    }

    pub fn waker(&self) -> std::io::Result<Waker> {
        Ok(Waker(self.w.try_clone()?))
    }

    /// Forgets the pending wakes. Call before reading what they announced, so that nothing sent
    /// afterwards is missed.
    pub fn clear(&self) {
        let mut buf = [0u8; 256];
        while matches!((&self.r).read(&mut buf), Ok(n) if n > 0) {}
    }

    /// Returns when the terminal has input, after `timeout`, on a signal (a resize), or, with
    /// `output`, when a waker fired. True when the terminal has input.
    pub fn wait(&self, mut timeout: Duration, output: bool) -> bool {
        // crossterm reads stdin when it is a terminal; else it reads /dev/tty: look there often
        let tty: RawFd = if self.stdin_tty { 0 } else { -1 };
        if tty < 0 {
            timeout = timeout.min(Duration::from_millis(15));
        }
        let wake: RawFd = if output { self.r.as_raw_fd() } else { -1 };
        let mut fds = [tty, wake].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        // rounded up, so that a deadline has passed when this returns (a negative fd is skipped)
        let ms = timeout.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        // SAFETY: a valid array and its length
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        n > 0 && fds[0].revents != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_wake_ends_the_wait_until_cleared() {
        let w = Wake::new().unwrap();
        w.waker().unwrap().wake();
        let t = Instant::now();
        w.wait(Duration::from_secs(5), true);
        assert!(t.elapsed() < Duration::from_secs(4));
        w.clear();
        let t = Instant::now();
        w.wait(Duration::from_millis(10), true);
        assert!(t.elapsed() >= Duration::from_millis(10) || std::io::stdin().is_terminal());
    }
}
