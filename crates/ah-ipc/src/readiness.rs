// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event-driven process readiness handshake.
//!
//! When a launcher spawns a background daemon it needs to know *when* the daemon
//! has finished initialising (run its DB migrations, bound its control socket,
//! written its PID file) and is ready to serve. The naive approach — poll for
//! the PID file / try to connect on a timer until a deadline — is fragile: under
//! heavy host load a perfectly healthy daemon's cold start is CPU/IO-starved and
//! can take far longer than any "reasonable" fixed deadline, so the launcher
//! gives up on a daemon that was about to succeed. (This is exactly the failure
//! we saw in the field-load tests: the production `EnsureDaemonOptions` polled
//! for ~5s and bailed.)
//!
//! This module provides the event-driven alternative: the launcher creates a
//! readiness channel *before* spawning, the child signals over it the instant it
//! is ready, and the launcher is woken immediately — no polling, and readiness
//! arrives as fast as the OS can deliver it. A generous backstop timeout only
//! guards the pathological "hung forever" case; the common cases (ready / died)
//! are delivered as events.
//!
//! # Mechanism per OS (chosen for being the most lightweight available)
//!
//! * **Unix (Linux + macOS): an inherited anonymous pipe.** The launcher creates
//!   a `pipe2()`; the read end is `O_CLOEXEC` (kept private to the launcher) and
//!   the write end has `CLOEXEC` cleared so it survives `exec` into the child.
//!   The write-end FD number is handed to the child (we transport it as an
//!   opaque token, conventionally via an environment variable). The child writes
//!   one byte when ready and closes the FD. The launcher does a single blocking
//!   read:
//!     - 1 byte read  -> **Ready**
//!     - 0 bytes (EOF) -> **Died** (the child closed/exited without signalling)
//!     - deadline hit  -> **TimedOut** (hung)
//!   This is the inherited-file-descriptor readiness model used by s6 and Ian
//!   Jackson's "nosh", and the unnamed-pipe scheme `daemon(7)` recommends for
//!   new-style daemons. It needs no parsing (unlike systemd's text protocol) and
//!   distinguishes "ready" from "died" for free via EOF.
//!
//!   Our `spawn_detached` does a single `fork`+`exec`+`setsid()` (not a classic
//!   double-fork), so the daemon is the *direct* child and the inherited write
//!   FD threads straight through. Rust's `std::process::Command` only sets
//!   `CLOEXEC` on the stdio it manages, so a non-`CLOEXEC` FD inherited from the
//!   parent passes through `exec` untouched.
//!
//! * **Windows: a named, manual-reset Event object.** Windows has no `fork`;
//!   the lightweight kernel readiness primitive is an Event. The launcher
//!   `CreateEventW`s a uniquely-named manual-reset event (token = the name), the
//!   child `OpenEventW`s it by name and `SetEvent`s when ready, and the launcher
//!   `WaitForSingleObject`s on it. A name avoids the handle-inheritance plumbing
//!   that `DETACHED_PROCESS` spawns make awkward. Limitation vs. the Unix pipe:
//!   a child that dies *without* signalling cannot be detected as promptly as
//!   pipe EOF — it surfaces as `TimedOut` against the backstop. (A future
//!   refinement can also wait on the child process handle to get prompt
//!   death detection; see `WaitForMultipleObjects`.)
//!
//! # Deliberately NOT used
//!
//! * **systemd `sd_notify(READY=1)`** only works when launched *by* systemd
//!   (`Type=notify`, `$NOTIFY_SOCKET` set), is a no-op off Linux, and its
//!   human-readable text payload has a history of parsing CVEs. A daemon that
//!   *also* wants to integrate with a systemd unit can send `READY=1` in addition
//!   to signalling this channel, but it is not a substitute for self-spawn
//!   readiness.
//!
//! # References
//!
//! * Michael Stapelberg, "Readiness notifications" — the inherited-pipe,
//!   close-to-signal pattern: <https://michael.stapelberg.ch/posts/2020-02-02-readiness-notifications-in-golang/>
//! * Jonathan de Boyne Pollard, "Unix daemon readiness protocol problems" —
//!   why the inherited-FD (s6 / Ian Jackson) model is preferred over parsing-
//!   based protocols: <https://jdebp.uk/FGA/unix-daemon-readiness-protocol-problems.html>
//! * Sander van der Burg, "Writing a well-behaving daemon in C" — pipe-based
//!   readiness in practice: <https://sandervanderburg.blogspot.com/2020/01/writing-well-behaving-daemon-in-c.html>
//! * `systemd.daemon(7)` / `sd_notify(3)` — the systemd notify protocol and its
//!   constraints: <https://man7.org/linux/man-pages/man3/sd_notify.3.html>
//! * Microsoft, "Using Event Objects" + `CreateEventW`/`SetEvent`/
//!   `WaitForSingleObject` — the Windows readiness primitive:
//!   <https://learn.microsoft.com/en-us/windows/win32/sync/using-event-objects>

use std::io;
use std::time::Duration;

/// Outcome of waiting for a child to signal readiness.
#[derive(Debug)]
pub enum ReadinessError {
    /// The child closed its end of the channel without signalling ready —
    /// typically it crashed or exited during initialisation. (Unix only; on
    /// Windows a silent death surfaces as [`ReadinessError::TimedOut`].)
    Died,
    /// The backstop deadline elapsed before the child signalled. The child may
    /// still be alive and initialising; the deadline should be set generously so
    /// this only fires on a genuinely hung process.
    TimedOut,
    /// An OS error occurred operating the readiness channel.
    Io(io::Error),
}

impl std::fmt::Display for ReadinessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadinessError::Died => {
                write!(f, "child closed the readiness channel without signalling ready")
            }
            ReadinessError::TimedOut => {
                write!(f, "timed out waiting for the child to signal readiness")
            }
            ReadinessError::Io(e) => write!(f, "readiness channel error: {e}"),
        }
    }
}

impl std::error::Error for ReadinessError {}

#[cfg(unix)]
mod imp {
    use super::ReadinessError;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::time::Duration;

    /// Launcher side: a readiness channel created before spawning the child.
    pub struct ReadinessChannel {
        read: OwnedFd,
        /// The launcher's copy of the write end. Held open until the child is
        /// spawned (so the child inherits it), then dropped by `into_waiter`
        /// so the read end can observe EOF when the child's copy closes.
        write: Option<OwnedFd>,
        token: String,
    }

    impl ReadinessChannel {
        pub fn new() -> io::Result<Self> {
            let mut fds = [0 as RawFd; 2];
            // SAFETY: `fds` is a valid 2-element array; pipe2 fills it.
            let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: pipe2 returned two fresh, owned fds.
            let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
            let write_raw = fds[1];

            // Clear CLOEXEC on the write end so it survives the child's exec.
            // SAFETY: write_raw is a valid fd we own.
            let flags = unsafe { libc::fcntl(write_raw, libc::F_GETFD) };
            if flags < 0 {
                let err = io::Error::last_os_error();
                // SAFETY: write_raw is owned; close it before bailing.
                unsafe { libc::close(write_raw) };
                return Err(err);
            }
            if unsafe { libc::fcntl(write_raw, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
                let err = io::Error::last_os_error();
                unsafe { libc::close(write_raw) };
                return Err(err);
            }
            // SAFETY: write_raw is a valid, owned fd.
            let write = unsafe { OwnedFd::from_raw_fd(write_raw) };
            Ok(Self { read, write: Some(write), token: write_raw.to_string() })
        }

        pub fn token(&self) -> &str {
            &self.token
        }

        pub fn into_waiter(mut self) -> ReadinessWaiter {
            // Drop the launcher's copy of the write end. After this the only
            // remaining writer is the child's inherited copy, so the read end
            // sees EOF exactly when the child closes/exits.
            self.write = None;
            ReadinessWaiter { read: self.read }
        }
    }

    /// Launcher side: blocks until the child signals readiness, dies, or times out.
    pub struct ReadinessWaiter {
        read: OwnedFd,
    }

    impl ReadinessWaiter {
        pub fn wait(self, timeout: Duration) -> Result<(), ReadinessError> {
            let fd = self.read.as_raw_fd();
            let mut remaining_ms = timeout.as_millis();
            loop {
                let chunk = remaining_ms.min(i32::MAX as u128) as i32;
                let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: single valid pollfd.
                let rc = unsafe { libc::poll(&mut pfd, 1, chunk) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue; // EINTR: retry
                    }
                    return Err(ReadinessError::Io(err));
                }
                if rc == 0 {
                    // poll timed out for this chunk
                    remaining_ms = remaining_ms.saturating_sub(chunk as u128);
                    if remaining_ms == 0 {
                        return Err(ReadinessError::TimedOut);
                    }
                    continue;
                }
                // Readable: read one byte.
                let mut buf = [0u8; 1];
                // SAFETY: buf is a valid 1-byte buffer.
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), 1) };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(ReadinessError::Io(err));
                }
                if n == 0 {
                    return Err(ReadinessError::Died); // EOF without a ready byte
                }
                return Ok(()); // got the ready byte
            }
        }
    }

    /// Child side: opens the inherited write end and signals readiness.
    pub struct ReadinessNotifier {
        write: OwnedFd,
    }

    impl ReadinessNotifier {
        pub fn from_token(token: &str) -> io::Result<Self> {
            let raw: RawFd = token
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid readiness token"))?;
            // SAFETY: the fd was inherited from the launcher; we take ownership
            // and close it on drop / after signalling.
            Ok(Self { write: unsafe { OwnedFd::from_raw_fd(raw) } })
        }

        pub fn notify_ready(self) -> io::Result<()> {
            let byte = [1u8; 1];
            // SAFETY: valid fd + 1-byte buffer.
            let n = unsafe { libc::write(self.write.as_raw_fd(), byte.as_ptr().cast(), 1) };
            if n != 1 {
                return Err(io::Error::last_os_error());
            }
            Ok(()) // `write` (OwnedFd) is dropped here, closing the fd.
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::ReadinessError;
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FALSE, HANDLE, TRUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcessId, OpenEventW, SetEvent, WaitForSingleObject,
        EVENT_MODIFY_STATE,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn unique_event_name() -> String {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        // SAFETY: GetCurrentProcessId is always safe.
        let pid = unsafe { GetCurrentProcessId() };
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        // `Local\` namespace: visible to processes in the same session, which a
        // self-spawned child always is.
        format!("Local\\ah-ipc-readiness-{pid}-{n}")
    }

    pub struct ReadinessChannel {
        handle: HANDLE,
        token: String,
    }

    impl ReadinessChannel {
        pub fn new() -> io::Result<Self> {
            let name = unique_event_name();
            let wide = to_wide(&name);
            // Manual-reset (TRUE) so the signal latches; initially non-signaled
            // (FALSE). Named so the child can OpenEventW it without handle
            // inheritance.
            // SAFETY: null security attrs; valid wide, NUL-terminated name.
            let handle = unsafe { CreateEventW(std::ptr::null(), TRUE, FALSE, wide.as_ptr()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle, token: name })
        }

        pub fn token(&self) -> &str {
            &self.token
        }

        pub fn into_waiter(self) -> ReadinessWaiter {
            let handle = self.handle;
            // Don't run our Drop (which would CloseHandle); the waiter owns it now.
            std::mem::forget(self);
            ReadinessWaiter { handle }
        }
    }

    impl Drop for ReadinessChannel {
        fn drop(&mut self) {
            // SAFETY: handle came from CreateEventW and is not yet closed.
            unsafe { CloseHandle(self.handle) };
        }
    }

    pub struct ReadinessWaiter {
        handle: HANDLE,
    }

    impl ReadinessWaiter {
        pub fn wait(self, timeout: Duration) -> Result<(), ReadinessError> {
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            // SAFETY: handle is a valid event handle.
            let r = unsafe { WaitForSingleObject(self.handle, ms) };
            if r == WAIT_OBJECT_0 {
                Ok(())
            } else if r == WAIT_TIMEOUT {
                // Note: a child that died without SetEvent also surfaces here.
                Err(ReadinessError::TimedOut)
            } else {
                Err(ReadinessError::Io(io::Error::last_os_error()))
            }
        }
    }

    impl Drop for ReadinessWaiter {
        fn drop(&mut self) {
            // SAFETY: handle is a valid, still-open event handle.
            unsafe { CloseHandle(self.handle) };
        }
    }

    pub struct ReadinessNotifier {
        handle: HANDLE,
    }

    impl ReadinessNotifier {
        pub fn from_token(token: &str) -> io::Result<Self> {
            let wide = to_wide(token);
            // SAFETY: valid wide NUL-terminated name.
            let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, FALSE, wide.as_ptr()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }

        pub fn notify_ready(self) -> io::Result<()> {
            // SAFETY: handle is a valid event handle opened with EVENT_MODIFY_STATE.
            let ok = unsafe { SetEvent(self.handle) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for ReadinessNotifier {
        fn drop(&mut self) {
            // SAFETY: handle is a valid, still-open event handle.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// Launcher side: a readiness channel created **before** spawning the child.
///
/// Usage:
/// 1. `let ch = ReadinessChannel::new()?;`
/// 2. Pass `ch.token()` to the child (e.g. as an environment variable) and spawn it.
/// 3. `let waiter = ch.into_waiter();` — call this **after** spawning so the child
///    inherits the (Unix) write FD first; it drops the launcher's writer copy.
/// 4. `waiter.wait(generous_timeout)?;`
pub struct ReadinessChannel(imp::ReadinessChannel);

/// Launcher side: blocks until the child signals readiness, dies, or times out.
pub struct ReadinessWaiter(imp::ReadinessWaiter);

/// Child side: opens the channel from the token and signals readiness exactly once.
pub struct ReadinessNotifier(imp::ReadinessNotifier);

impl ReadinessChannel {
    /// Create a readiness channel. Call before spawning the child.
    pub fn new() -> io::Result<Self> {
        Ok(Self(imp::ReadinessChannel::new()?))
    }

    /// Opaque token to hand to the child (transport it however you like, e.g. an
    /// environment variable). The child reconstructs a [`ReadinessNotifier`] from it.
    pub fn token(&self) -> &str {
        self.0.token()
    }

    /// Convert into a waiter. Call **after** the child has been spawned.
    pub fn into_waiter(self) -> ReadinessWaiter {
        ReadinessWaiter(self.0.into_waiter())
    }
}

impl ReadinessWaiter {
    /// Block until the child signals readiness ([`Ok`]), closes its end without
    /// signalling ([`ReadinessError::Died`]), or `timeout` elapses
    /// ([`ReadinessError::TimedOut`]). `timeout` is a backstop for a hung child —
    /// set it generously; readiness and death are delivered as events long before
    /// it would fire.
    pub fn wait(self, timeout: Duration) -> Result<(), ReadinessError> {
        self.0.wait(timeout)
    }
}

impl ReadinessNotifier {
    /// Child side: reconstruct the notifier from the launcher's token. Returns an
    /// error if the token is malformed or the channel can't be opened.
    pub fn from_token(token: &str) -> io::Result<Self> {
        Ok(Self(imp::ReadinessNotifier::from_token(token)?))
    }

    /// Signal that this process is ready. Call once, after the process has fully
    /// initialised. Consumes `self`; dropping a notifier **without** calling this
    /// is what the launcher observes as [`ReadinessError::Died`] (Unix).
    pub fn notify_ready(self) -> io::Result<()> {
        self.0.notify_ready()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn token_is_present() {
        let ch = ReadinessChannel::new().expect("channel");
        assert!(!ch.token().is_empty());
        assert!(ch.token().parse::<i32>().is_ok(), "unix token is the write fd number");
    }

    #[test]
    fn ready_signal_is_received_across_fork() {
        let ch = ReadinessChannel::new().expect("channel");
        let token = ch.token().to_string();
        // SAFETY: single-threaded test; child only uses async-signal-safe calls
        // (write/close via notify_ready, _exit) and never returns into the harness.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            // Child: signal ready, then hard-exit.
            let notifier = ReadinessNotifier::from_token(&token).expect("notifier");
            let _ = notifier.notify_ready();
            unsafe { libc::_exit(0) };
        }
        // Parent: drop our write copy, then wait. Must observe Ready.
        let waiter = ch.into_waiter();
        let res = waiter.wait(Duration::from_secs(10));
        // SAFETY: reap the child.
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(res.is_ok(), "expected Ready, got {res:?}");
    }

    #[test]
    fn death_without_signal_is_detected() {
        let ch = ReadinessChannel::new().expect("channel");
        let token = ch.token().to_string();
        // SAFETY: see above; child exits without signalling.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            // Open and then immediately drop the notifier without signalling
            // (closes the inherited write fd), then exit.
            let _notifier = ReadinessNotifier::from_token(&token).expect("notifier");
            drop(_notifier);
            unsafe { libc::_exit(0) };
        }
        let waiter = ch.into_waiter();
        let res = waiter.wait(Duration::from_secs(10));
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            matches!(res, Err(ReadinessError::Died)),
            "expected Died, got {res:?}"
        );
    }

    #[test]
    fn timeout_when_child_neither_signals_nor_exits() {
        let ch = ReadinessChannel::new().expect("channel");
        let token = ch.token().to_string();
        // SAFETY: single-threaded test; the child holds its inherited write fd
        // open (a "hung" daemon) without signalling, then hard-exits.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let _notifier = ReadinessNotifier::from_token(&token).expect("notifier");
            // Stay alive (keeping the write fd open) past the parent's wait.
            unsafe { libc::sleep(2) };
            unsafe { libc::_exit(0) };
        }
        // Parent: dropping our write copy still leaves the child's copy open, so
        // the read sees neither a ready byte nor EOF -> TimedOut.
        let waiter = ch.into_waiter();
        let res = waiter.wait(Duration::from_millis(150));
        // SAFETY: stop and reap the child so it doesn't linger.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
        }
        assert!(matches!(res, Err(ReadinessError::TimedOut)), "expected TimedOut, got {res:?}");
    }
}
