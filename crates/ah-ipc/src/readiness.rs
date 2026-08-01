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
//!   read: one byte read means **Ready**, zero bytes (EOF) means **Died** (the
//!   child closed/exited without signalling), and a deadline hit means
//!   **TimedOut** (hung). This is the inherited-file-descriptor readiness model
//!   used by s6 and Ian Jackson's "nosh", and the unnamed-pipe scheme
//!   `daemon(7)` recommends for new-style daemons. It needs no parsing (unlike
//!   systemd's text protocol) and distinguishes "ready" from "died" for free via
//!   EOF.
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
                write!(
                    f,
                    "child closed the readiness channel without signalling ready"
                )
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
            // SAFETY: `fds` is a valid 2-element array; pipe(2)/pipe2(2) fills it.
            // pipe2 is Linux-only; on macOS / BSDs we use pipe(2) and set
            // FD_CLOEXEC on the read end via fcntl after the fact.
            #[cfg(target_os = "linux")]
            let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
            #[cfg(not(target_os = "linux"))]
            let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            // On non-Linux, set FD_CLOEXEC on the read end so it isn't
            // inherited by the child across exec().
            #[cfg(not(target_os = "linux"))]
            {
                let read_raw = fds[0];
                let read_flags = unsafe { libc::fcntl(read_raw, libc::F_GETFD) };
                if read_flags < 0 {
                    let err = io::Error::last_os_error();
                    unsafe { libc::close(fds[0]) };
                    unsafe { libc::close(fds[1]) };
                    return Err(err);
                }
                if unsafe { libc::fcntl(read_raw, libc::F_SETFD, read_flags | libc::FD_CLOEXEC) }
                    < 0
                {
                    let err = io::Error::last_os_error();
                    unsafe { libc::close(fds[0]) };
                    unsafe { libc::close(fds[1]) };
                    return Err(err);
                }
            }
            // SAFETY: pipe(2)/pipe2(2) returned two fresh, owned fds.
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
            Ok(Self {
                read,
                write: Some(write),
                token: write_raw.to_string(),
            })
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
        /// No-op on Unix: the readiness pipe already delivers child death as
        /// EOF, so there is nothing extra to observe. Present so callers can
        /// arm death detection unconditionally.
        pub fn watch_child(&mut self, _child: &std::process::Child) -> io::Result<()> {
            Ok(())
        }

        pub fn wait(&mut self, timeout: Duration) -> Result<(), ReadinessError> {
            let fd = self.read.as_raw_fd();
            let mut remaining_ms = timeout.as_millis();
            loop {
                let chunk = remaining_ms.min(i32::MAX as u128) as i32;
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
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

        pub fn probe(&self, timeout: Duration) -> super::ReadyProbe {
            use super::ReadyProbe;
            let fd = self.read.as_raw_fd();
            let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: single valid pollfd.
            let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    return ReadyProbe::Pending; // EINTR: caller re-probes
                }
                return ReadyProbe::Io(err);
            }
            if rc == 0 {
                return ReadyProbe::Pending; // timeout elapsed for this probe
            }
            let mut buf = [0u8; 1];
            // SAFETY: buf is a valid 1-byte buffer.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), 1) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    return ReadyProbe::Pending;
                }
                return ReadyProbe::Io(err);
            }
            if n == 0 {
                return ReadyProbe::Died; // EOF without a ready byte
            }
            ReadyProbe::Ready
        }
    }

    /// Child side: opens the inherited write end and signals readiness.
    pub struct ReadinessNotifier {
        write: OwnedFd,
    }

    impl ReadinessNotifier {
        pub fn from_token(token: &str) -> io::Result<Self> {
            let raw: RawFd = token.parse().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid readiness token")
            })?;
            // SAFETY: the fd was inherited from the launcher; we take ownership
            // and close it on drop / after signalling.
            let write = unsafe { OwnedFd::from_raw_fd(raw) };
            // Set CLOEXEC on the inherited write end *now*, so any helper
            // processes this daemon execs during its own initialisation do NOT
            // inherit it. Otherwise such a descendant would keep the pipe's
            // write end open after the daemon itself died, defeating the
            // launcher's EOF-based death detection (it would hang until the
            // backstop timeout instead of observing `Died` promptly). After we
            // signal, `notify_ready` closes this fd anyway; the CLOEXEC guards
            // only the init window before the ready byte is written.
            // SAFETY: `raw` is the fd we just took ownership of.
            let flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { libc::fcntl(raw, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { write })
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
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, FALSE, HANDLE, TRUE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, GetCurrentProcessId, OpenEventW,
        SetEvent, WaitForMultipleObjects, WaitForSingleObject,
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
            Ok(Self {
                handle,
                token: name,
            })
        }

        pub fn token(&self) -> &str {
            &self.token
        }

        pub fn into_waiter(self) -> ReadinessWaiter {
            let handle = self.handle;
            // Don't run our Drop (which would CloseHandle); the waiter owns it now.
            std::mem::forget(self);
            ReadinessWaiter {
                handle,
                process: None,
            }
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
        /// Our own duplicate of the spawned child's process handle, when the
        /// launcher armed death detection via [`Self::watch_child`].
        ///
        /// A process handle becomes signaled when the process exits, so waiting
        /// on it alongside the readiness event turns "the child died without
        /// signalling" from an unobservable non-event (which could only ever be
        /// inferred from the absence of a signal, i.e. from the timeout firing)
        /// into a first-class wakeup. Windows has no equivalent of the Unix
        /// pipe's EOF-on-last-writer-close, which is why this has to be an
        /// explicit second wait object.
        ///
        /// We duplicate rather than borrow so the waiter's lifetime is
        /// independent of the `Child`: dropping the `Child` closes ITS handle
        /// and, with no handle left open, frees the PID for reuse — after
        /// which any PID-based re-open could wait on an unrelated process.
        process: Option<HANDLE>,
    }

    // SAFETY: a Windows event HANDLE is a kernel object reference valid from any
    // thread in the process; moving it across threads (e.g. into a blocking task)
    // and waiting on it there is sound. The handles are owned solely by this
    // struct and closed exactly once on drop.
    unsafe impl Send for ReadinessWaiter {}

    impl ReadinessWaiter {
        /// Arm child-death detection by taking our own duplicate of `child`'s
        /// process handle. See [`Self::process`] for why a duplicate.
        pub fn watch_child(&mut self, child: &std::process::Child) -> io::Result<()> {
            use std::os::windows::io::AsRawHandle;

            let source = child.as_raw_handle() as HANDLE;
            let mut duplicate: HANDLE = std::ptr::null_mut();
            // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for
            // both the source and target process arguments; `source` is a live
            // process handle owned by `child`, which outlives this call;
            // `duplicate` is a valid out-pointer.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    source,
                    GetCurrentProcess(),
                    &mut duplicate,
                    0,
                    FALSE,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(previous) = self.process.replace(duplicate) {
                // SAFETY: `previous` came from an earlier successful
                // DuplicateHandle here and has not been closed.
                unsafe { CloseHandle(previous) };
            }
            Ok(())
        }

        /// Wait on the readiness event and — when armed — the child process
        /// handle, whichever signals first.
        ///
        /// Ordering matters: `WaitForMultipleObjects` with `bWaitAll = FALSE`
        /// returns the LOWEST signaled index, so putting the event first means
        /// a child that signalled readiness and then exited is still reported
        /// `Ready`, never `Died`.
        fn wait_any(&self, ms: u32) -> Result<(), ReadinessError> {
            let Some(process) = self.process else {
                // SAFETY: handle is a valid event handle.
                let r = unsafe { WaitForSingleObject(self.handle, ms) };
                return if r == WAIT_OBJECT_0 {
                    Ok(())
                } else if r == WAIT_TIMEOUT {
                    Err(ReadinessError::TimedOut)
                } else {
                    Err(ReadinessError::Io(io::Error::last_os_error()))
                };
            };

            let handles = [self.handle, process];
            // SAFETY: both handles are valid waitable kernel objects and the
            // slice length matches the count argument.
            let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, ms) };
            if r == WAIT_OBJECT_0 {
                Ok(())
            } else if r == WAIT_OBJECT_0 + 1 {
                Err(ReadinessError::Died)
            } else if r == WAIT_TIMEOUT {
                Err(ReadinessError::TimedOut)
            } else {
                Err(ReadinessError::Io(io::Error::last_os_error()))
            }
        }

        pub fn wait(&mut self, timeout: Duration) -> Result<(), ReadinessError> {
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            self.wait_any(ms)
        }

        pub fn probe(&self, timeout: Duration) -> super::ReadyProbe {
            use super::ReadyProbe;
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            match self.wait_any(ms) {
                Ok(()) => ReadyProbe::Ready,
                // Only reachable once `watch_child` has armed the process
                // handle; without it a silent death is indistinguishable from
                // "not yet" and still surfaces as `Pending`.
                Err(ReadinessError::Died) => ReadyProbe::Died,
                Err(ReadinessError::TimedOut) => ReadyProbe::Pending,
                Err(ReadinessError::Io(err)) => ReadyProbe::Io(err),
            }
        }
    }

    impl Drop for ReadinessWaiter {
        fn drop(&mut self) {
            // SAFETY: handle is a valid, still-open event handle.
            unsafe { CloseHandle(self.handle) };
            if let Some(process) = self.process.take() {
                // SAFETY: our own duplicate, not yet closed.
                unsafe { CloseHandle(process) };
            }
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
/// 3. `let mut waiter = ch.into_waiter();` — call this **after** spawning so the child
///    inherits the (Unix) write FD first; it drops the launcher's writer copy.
/// 4. `waiter.watch_child(&child)?;` — so a child that dies without signalling
///    is reported as such on every platform rather than only on Unix.
/// 5. `waiter.wait(generous_timeout)?;`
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
    /// Also treat the spawned child's exit as a wakeup, so a child that dies
    /// without signalling is reported as [`ReadinessError::Died`] the moment it
    /// dies instead of being inferred from the backstop timeout.
    ///
    /// Call once, after spawning. On Unix this is a no-op — the readiness pipe
    /// already delivers death as EOF — so it costs nothing to call
    /// unconditionally, which is how callers should treat it. On Windows it is
    /// the *only* way death is observable: the backend waits on an event object
    /// that a dying child never signals, and Windows has no EOF-on-close
    /// equivalent to infer it from.
    ///
    /// Skipping it on Windows is not a small loss of fidelity, it is a
    /// pathological cost: every failed spawn then burns the caller's entire
    /// backstop. That is what made each `ah agent record` invocation on Windows
    /// pay the full daemon-discovery budget back when `run_unified_server` was
    /// `#[cfg(unix)]` and the Windows daemon exited immediately — the launcher
    /// had no way to notice. The daemon runs on Windows now, but this stays
    /// load-bearing: a daemon can still fail to start for other reasons (a
    /// corrupt database, an endpoint already owned by another process), and
    /// those must surface as an event rather than as a multi-minute stall.
    ///
    /// The waiter keeps its own duplicate of the process handle, so the caller
    /// is free to drop the [`std::process::Child`] immediately after this
    /// returns.
    pub fn watch_child(&mut self, child: &std::process::Child) -> io::Result<()> {
        self.0.watch_child(child)
    }

    /// Block until the child signals readiness ([`Ok`]), dies without
    /// signalling ([`ReadinessError::Died`]), or `timeout` elapses
    /// ([`ReadinessError::TimedOut`]). `timeout` is a backstop for a hung child —
    /// set it generously; readiness and death are delivered as events long before
    /// it would fire.
    ///
    /// **Death detection requires [`Self::watch_child`] on Windows.** Unix
    /// reports [`ReadinessError::Died`] unconditionally, from the pipe's EOF.
    /// Windows reports it only when the process handle has been armed; without
    /// that, a dead child is indistinguishable from a hung one and surfaces as
    /// [`ReadinessError::TimedOut`] once the whole `timeout` has elapsed.
    ///
    /// Takes `&mut self` rather than `self` so a caller that must bound how
    /// long it stays blocked can call this repeatedly in slices, treating
    /// [`ReadinessError::TimedOut`] as "not yet" and re-checking its own
    /// deadline in between. Slicing does not lose an event: both backends wait
    /// on a level-triggered object, so a readiness signal (or, on Unix, an EOF)
    /// that arrives during a gap between slices is observed by the next call.
    /// The type is still single-use by construction — [`ReadinessChannel`]
    /// hands out exactly one waiter.
    pub fn wait(&mut self, timeout: Duration) -> Result<(), ReadinessError> {
        self.0.wait(timeout)
    }

    /// Non-consuming readiness probe: wait up to `timeout` for the child to
    /// signal, then report what was observed. Unlike [`wait`](Self::wait) this
    /// borrows `&self`, so it can be called repeatedly inside a loop that *also*
    /// watches another signal (e.g. PID-file takeover plus
    /// [`std::process::Child::try_wait`]).
    ///
    /// This is the right primitive for the **upgrade hand-off**: the coordinator
    /// cannot block purely on the event, because a *downgrade/rollback* successor
    /// may be an older binary that predates readiness signalling and will never
    /// send the byte — blocking would kill a perfectly healthy successor at the
    /// backstop. Folding a short `probe` into the existing takeover poll loop
    /// gives an event-driven wake when the successor *does* signal, while the
    /// PID-file/child checks still cover the old-binary and crash cases.
    ///
    /// On **Windows** the event alone cannot observe death, so unless
    /// [`Self::watch_child`] armed the process handle a crashed child surfaces
    /// as [`ReadyProbe::Pending`] here and the loop's `try_wait` is what
    /// detects it.
    pub fn probe(&self, timeout: Duration) -> ReadyProbe {
        self.0.probe(timeout)
    }
}

/// Outcome of a single non-consuming [`ReadinessWaiter::probe`].
#[derive(Debug)]
pub enum ReadyProbe {
    /// The child signalled readiness.
    Ready,
    /// The child exited without signalling — observed as EOF on Unix, and on
    /// Windows as the process handle becoming signaled once
    /// [`ReadinessWaiter::watch_child`] has armed it. Without that arming,
    /// Windows reports [`ReadyProbe::Pending`] instead.
    Died,
    /// Neither outcome occurred within this probe's `timeout`; call again.
    Pending,
    /// An OS error occurred operating the channel.
    Io(io::Error),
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
        assert!(
            ch.token().parse::<i32>().is_ok(),
            "unix token is the write fd number"
        );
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
        let mut waiter = ch.into_waiter();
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
        let mut waiter = ch.into_waiter();
        let res = waiter.wait(Duration::from_secs(10));
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            matches!(res, Err(ReadinessError::Died)),
            "expected Died, got {res:?}"
        );
    }

    #[test]
    fn probe_reports_pending_then_ready_across_fork() {
        let ch = ReadinessChannel::new().expect("channel");
        let token = ch.token().to_string();
        // SAFETY: single-threaded test; child uses only async-signal-safe calls.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let notifier = ReadinessNotifier::from_token(&token).expect("notifier");
            // Hold off briefly so the parent observes at least one `Pending`.
            unsafe { libc::usleep(200_000) };
            let _ = notifier.notify_ready();
            unsafe { libc::_exit(0) };
        }
        let mut waiter = ch.into_waiter();
        // First probe with a short budget should not yet see the signal.
        assert!(
            matches!(waiter.probe(Duration::from_millis(10)), ReadyProbe::Pending),
            "expected Pending before the child signals"
        );
        // Loop until Ready (or a generous overall cap), as the hand-off does.
        let mut saw_ready = false;
        for _ in 0..200 {
            match waiter.probe(Duration::from_millis(50)) {
                ReadyProbe::Ready => {
                    saw_ready = true;
                    break;
                }
                ReadyProbe::Pending => continue,
                other => panic!("unexpected probe outcome: {other:?}"),
            }
        }
        let mut status = 0;
        // SAFETY: reap the child.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            saw_ready,
            "expected probe to observe Ready after the child signalled"
        );
    }

    #[test]
    fn notifier_sets_cloexec_on_inherited_fd() {
        // Guarantees that a daemon reconstructing the notifier marks the
        // inherited write fd CLOEXEC, so helper processes it execs during init
        // cannot keep the readiness pipe's write end open past the daemon's own
        // death (which would defeat the launcher's EOF death detection).
        let ch = ReadinessChannel::new().expect("channel");
        let token = ch.token().to_string();
        let raw: libc::c_int = token.parse().expect("unix token is the write fd");
        // SAFETY: single-threaded test; child only uses async-signal-safe libc
        // calls and never returns into the harness.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let _notifier = ReadinessNotifier::from_token(&token).expect("notifier");
            // SAFETY: `raw` is the fd from_token took ownership of and set CLOEXEC on.
            let flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
            let cloexec_set = flags >= 0 && (flags & libc::FD_CLOEXEC) != 0;
            unsafe { libc::_exit(if cloexec_set { 0 } else { 1 }) };
        }
        // Parent: drop our writer copy and reap the child; assert it saw CLOEXEC.
        let _waiter = ch.into_waiter();
        let mut status = 0;
        // SAFETY: reap the child.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        let exited_zero = libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0;
        assert!(
            exited_zero,
            "expected child to observe FD_CLOEXEC set on the inherited write fd"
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
        let mut waiter = ch.into_waiter();
        let res = waiter.wait(Duration::from_millis(150));
        // SAFETY: stop and reap the child so it doesn't linger.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
        }
        assert!(
            matches!(res, Err(ReadinessError::TimedOut)),
            "expected TimedOut, got {res:?}"
        );
    }
}
