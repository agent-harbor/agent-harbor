// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event-driven wait for the PTY capture thread (`specs/ah-agent-record.md`
//! PTYE-AREQ1): block until the PTY has output, the child exits, or somebody
//! wakes the thread, instead of waking on a timer to look.
//!
//! * macOS: one `kqueue` holding `EVFILT_READ` on the PTY master,
//!   `EVFILT_PROC`/`NOTE_EXIT` on the child and an `EVFILT_USER` wake-up.
//!   <https://developer.apple.com/library/archive/documentation/Darwin/Conceptual/FSEvents_ProgGuide/KernelQueues/KernelQueues.html>
//!   <https://man.freebsd.org/cgi/man.cgi?query=kqueue&sektion=2>
//! * Linux: `poll(2)` on the master, a `pidfd` of the child and an `eventfd`.
//!   <https://man7.org/linux/man-pages/man2/pidfd_open.2.html>
//!   <https://man7.org/linux/man-pages/man2/eventfd.2.html>
//! * Other targets: [`PtyWaiter::new`] fails with `Unsupported` and the capture
//!   loop keeps its timed path.
//!
//! Registering the exit filter is not atomic with the child's life: a child
//! that is already gone makes the registration fail with `ESRCH` (macOS) or
//! leaves the pidfd readable at once (Linux). Both are reported as an exit on
//! the first [`PtyWaiter::wait`], so the loop falls through to its immediate
//! `try_wait` instead of waiting for an event that already happened.

#![cfg(unix)]

use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::sync::Arc;
use std::time::Duration;

/// What ended a [`PtyWaiter::wait`]. All `false` means the timeout elapsed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Wakeup {
    /// The PTY master has output to read, or has hung up.
    pub readable: bool,
    /// The slave side has hung up. Reads then report end-of-stream, or, on a
    /// host that reports a hang-up without it, keep failing with `EAGAIN`.
    pub hangup: bool,
    /// The watched child exited (it may not be reaped yet).
    pub child_exited: bool,
    /// A [`PtyWaker`] fired.
    pub woken: bool,
}

/// Wakes a blocked [`PtyWaiter`] from another thread. Cheap to clone; a wake-up
/// sent while the waiter is not blocked is kept for its next wait.
#[derive(Clone, Debug)]
pub(crate) struct PtyWaker {
    fd: Arc<OwnedFd>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use imp::PtyWaiter;

#[cfg(all(test, target_os = "linux"))]
pub(crate) use imp::fail_pidfd_open_on_this_thread;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) use unsupported::PtyWaiter;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod unsupported {
    use super::*;

    /// Placeholder for targets without a child-exit notification.
    pub(crate) struct PtyWaiter;

    impl PtyWaiter {
        pub(crate) fn new(_master: RawFd, _child: Option<u32>) -> io::Result<Self> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        pub(crate) fn waker(&self) -> PtyWaker {
            unreachable!("PtyWaiter::new never succeeds here")
        }
        pub(crate) fn wait(&mut self, _timeout: Option<Duration>) -> Wakeup {
            unreachable!("PtyWaiter::new never succeeds here")
        }
        pub(crate) fn stop_watching_child(&mut self) {}
        pub(crate) fn stop_watching_output(&mut self) {}
        pub(crate) fn watching_child(&self) -> bool {
            false
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd};

    /// `EVFILT_USER` identifier of the wake-up. Any value is fine: the filter
    /// is private to this queue.
    const WAKE_IDENT: libc::uintptr_t = 1;

    pub(crate) struct PtyWaiter {
        kq: Arc<OwnedFd>,
        /// The master descriptor registered for output, until unwatched.
        master: Option<RawFd>,
        /// The child exit is still to be reported (or never will be).
        child_watched: bool,
        /// Registration failed with `ESRCH`: the exit already happened.
        exit_pending: bool,
    }

    fn event(ident: libc::uintptr_t, filter: i16, flags: u16, fflags: u32) -> libc::kevent {
        libc::kevent {
            ident,
            filter,
            flags,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        }
    }

    /// Apply one change; the queue reports a rejected change as `-1`/errno.
    fn submit(kq: RawFd, change: libc::kevent) -> io::Result<()> {
        // SAFETY: `change` is a valid one-element changelist and no event list
        // is requested, so kevent only reads it.
        let result =
            unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    impl PtyWaiter {
        pub(crate) fn new(master: RawFd, child: Option<u32>) -> io::Result<Self> {
            // SAFETY: kqueue takes no arguments; the descriptor it returns is
            // owned exactly once by the `OwnedFd` below.
            let raw = unsafe { libc::kqueue() };
            if raw == -1 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `raw` was just returned by kqueue and is owned once.
            let kq = unsafe { OwnedFd::from_raw_fd(raw) };
            // SAFETY: plain flag update on the descriptor owned above.
            unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) };

            // EV_CLEAR: edge-like. The capture loop reads until `WouldBlock`
            // before it waits, so no readable state is lost.
            submit(
                raw,
                event(
                    master as libc::uintptr_t,
                    libc::EVFILT_READ,
                    libc::EV_ADD | libc::EV_CLEAR,
                    0,
                ),
            )?;
            submit(
                raw,
                event(
                    WAKE_IDENT,
                    libc::EVFILT_USER,
                    libc::EV_ADD | libc::EV_CLEAR,
                    libc::NOTE_FFNOP,
                ),
            )?;

            let mut exit_pending = false;
            let mut child_watched = false;
            if let Some(pid) = child {
                match submit(
                    raw,
                    event(
                        pid as libc::uintptr_t,
                        libc::EVFILT_PROC,
                        libc::EV_ADD | libc::EV_ONESHOT,
                        libc::NOTE_EXIT,
                    ),
                ) {
                    Ok(()) => child_watched = true,
                    // Already gone (reaped): the exit is the first thing to report.
                    Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                        exit_pending = true;
                        child_watched = true;
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(Self {
                kq: Arc::new(kq),
                master: Some(master),
                child_watched,
                exit_pending,
            })
        }

        pub(crate) fn waker(&self) -> PtyWaker {
            PtyWaker {
                fd: Arc::clone(&self.kq),
            }
        }

        /// The exit was handled; stop reporting it.
        pub(crate) fn stop_watching_child(&mut self) {
            self.child_watched = false;
            self.exit_pending = false;
        }

        /// Whether a child exit is still to be reported.
        pub(crate) fn watching_child(&self) -> bool {
            self.child_watched
        }

        /// Stop reporting the master: after its hang-up it would be readable
        /// for good and every wait would return at once.
        pub(crate) fn stop_watching_output(&mut self) {
            if let Some(master) = self.master.take() {
                let _ = submit(
                    self.kq.as_raw_fd(),
                    event(
                        master as libc::uintptr_t,
                        libc::EVFILT_READ,
                        libc::EV_DELETE,
                        0,
                    ),
                );
            }
        }

        /// Block until an event, or until `timeout` (`None`: no limit).
        pub(crate) fn wait(&mut self, timeout: Option<Duration>) -> Wakeup {
            if self.exit_pending && self.child_watched {
                self.exit_pending = false;
                self.child_watched = false;
                return Wakeup {
                    child_exited: true,
                    ..Wakeup::default()
                };
            }
            let spec = timeout.map(|timeout| libc::timespec {
                tv_sec: timeout.as_secs().min(i64::MAX as u64) as libc::time_t,
                tv_nsec: timeout.subsec_nanos() as libc::c_long,
            });
            let mut events = [event(0, 0, 0, 0); 4];
            loop {
                // SAFETY: `events` is a valid output array of the length given;
                // `spec` is null or points at a timespec that outlives the call.
                let count = unsafe {
                    libc::kevent(
                        self.kq.as_raw_fd(),
                        std::ptr::null(),
                        0,
                        events.as_mut_ptr(),
                        events.len() as libc::c_int,
                        spec.as_ref().map_or(std::ptr::null(), |spec| spec as *const _),
                    )
                };
                if count < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    // Treat an unexpected failure as a wake-up so the loop
                    // re-checks everything; sleep first so a permanent
                    // failure cannot become a spin.
                    std::thread::sleep(Duration::from_millis(10));
                    return Wakeup {
                        woken: true,
                        ..Wakeup::default()
                    };
                }
                let mut wakeup = Wakeup::default();
                for event in &events[..count as usize] {
                    match event.filter {
                        libc::EVFILT_READ => {
                            wakeup.readable = true;
                            wakeup.hangup |= event.flags & libc::EV_EOF != 0;
                        }
                        libc::EVFILT_PROC if event.fflags & libc::NOTE_EXIT != 0 => {
                            wakeup.child_exited = true;
                            self.child_watched = false;
                        }
                        libc::EVFILT_USER => wakeup.woken = true,
                        _ => {}
                    }
                }
                return wakeup;
            }
        }
    }

    impl PtyWaker {
        pub(crate) fn wake(&self) {
            // https://man.freebsd.org/cgi/man.cgi?query=kqueue&sektion=2 (NOTE_TRIGGER)
            let _ = submit(
                self.fd.as_raw_fd(),
                event(WAKE_IDENT, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER),
            );
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::time::Instant;

    pub(crate) struct PtyWaiter {
        /// The master descriptor polled for output, until unwatched.
        master: Option<RawFd>,
        pub(super) wake: Arc<OwnedFd>,
        pub(super) pidfd: Option<OwnedFd>,
        exit_pending: bool,
    }

    #[cfg(test)]
    thread_local! {
        /// Test-only: the errno the next `pidfd_open` on this thread fails
        /// with, standing in for kernels without it (ENOSYS, < 5.3) and
        /// seccomp profiles that deny it (EPERM), which a test host cannot
        /// otherwise produce.
        static PIDFD_OPEN_ERRNO: std::cell::Cell<Option<i32>> =
            const { std::cell::Cell::new(None) };
    }

    /// Test-only: make `pidfd_open` on this thread fail with `errno` (or
    /// behave normally again with `None`).
    #[cfg(test)]
    pub(crate) fn fail_pidfd_open_on_this_thread(errno: Option<i32>) {
        PIDFD_OPEN_ERRNO.with(|cell| cell.set(errno));
    }

    /// `pidfd_open(pid, 0)`; the descriptor is close-on-exec.
    /// <https://man7.org/linux/man-pages/man2/pidfd_open.2.html>
    fn pidfd_open(pid: u32) -> io::Result<OwnedFd> {
        #[cfg(test)]
        if let Some(errno) = PIDFD_OPEN_ERRNO.with(std::cell::Cell::get) {
            return Err(io::Error::from_raw_os_error(errno));
        }
        // SAFETY: pidfd_open(pid, 0) takes plain integers.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a non-negative result is a new descriptor, owned once.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }

    impl PtyWaiter {
        pub(crate) fn new(master: RawFd, child: Option<u32>) -> io::Result<Self> {
            // SAFETY: eventfd takes plain integers; the descriptor is owned once.
            let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            if raw == -1 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `raw` was just returned by eventfd and is owned once.
            let wake = Arc::new(unsafe { OwnedFd::from_raw_fd(raw) });
            let mut pidfd = None;
            let mut exit_pending = false;
            if let Some(pid) = child {
                match pidfd_open(pid) {
                    Ok(fd) => pidfd = Some(fd),
                    // Already reaped: the exit is the first thing to report.
                    Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                        exit_pending = true;
                    }
                    // ENOSYS (kernel < 5.3), EPERM (seccomp), EMFILE...: the
                    // caller keeps the timed path. `wake` is closed on return.
                    Err(error) => return Err(error),
                }
            }
            Ok(Self {
                master: Some(master),
                wake,
                pidfd,
                exit_pending,
            })
        }

        pub(crate) fn waker(&self) -> PtyWaker {
            PtyWaker {
                fd: Arc::clone(&self.wake),
            }
        }

        pub(crate) fn watching_child(&self) -> bool {
            self.pidfd.is_some() || self.exit_pending
        }

        pub(crate) fn stop_watching_output(&mut self) {
            self.master = None;
        }

        pub(crate) fn stop_watching_child(&mut self) {
            // A pidfd stays readable after the exit; leaving it in the set
            // would make every poll return at once.
            self.pidfd = None;
            self.exit_pending = false;
        }

        pub(crate) fn wait(&mut self, timeout: Option<Duration>) -> Wakeup {
            if self.exit_pending {
                self.exit_pending = false;
                self.pidfd = None;
                return Wakeup {
                    child_exited: true,
                    ..Wakeup::default()
                };
            }
            let mut fds = [
                libc::pollfd {
                    fd: self.master.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    // A negative descriptor is ignored by poll.
                    fd: self.pidfd.as_ref().map_or(-1, |fd| fd.as_raw_fd()),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // A signal interrupts poll(2) with EINTR and poll is never
            // restarted with the time left
            // (https://man7.org/linux/man-pages/man7/signal.7.html,
            // "Interruption of system calls"), so the deadline is kept here
            // and each retry waits only for what remains of it. An unbounded
            // wait (or one too long to represent) stays unbounded.
            let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
            loop {
                // Round up so a deadline never wakes early and spins.
                let millis = deadline.map_or(-1, |deadline| {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let ms = left.as_nanos().div_ceil(1_000_000);
                    ms.min(libc::c_int::MAX as u128) as libc::c_int
                });
                // SAFETY: `fds` is a valid array of three entries.
                // https://man7.org/linux/man-pages/man2/poll.2.html
                let ready =
                    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
                if ready < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    return Wakeup {
                        woken: true,
                        ..Wakeup::default()
                    };
                }
                let mut wakeup = Wakeup::default();
                let master = fds[0].revents;
                if master != 0 {
                    wakeup.readable = true;
                    wakeup.hangup = master & libc::POLLIN == 0;
                }
                if fds[1].revents & libc::POLLIN != 0 {
                    let mut counter = 0u64;
                    // SAFETY: reads at most 8 bytes into a u64 from the eventfd.
                    unsafe {
                        libc::read(self.wake.as_raw_fd(), (&mut counter as *mut u64).cast(), 8)
                    };
                    wakeup.woken = true;
                }
                if fds[2].revents & libc::POLLIN != 0 {
                    wakeup.child_exited = true;
                    self.pidfd = None;
                }
                return wakeup;
            }
        }
    }

    impl PtyWaker {
        pub(crate) fn wake(&self) {
            let one = 1u64;
            // SAFETY: writes the 8 bytes an eventfd takes; a full counter
            // (EAGAIN) already means a wake-up is pending.
            unsafe { libc::write(self.fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl PtyWaker {
    #[allow(dead_code)]
    pub(crate) fn wake(&self) {}
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::Instant;

    /// A PTY master with its slave kept by the test so that a child (or the
    /// test) controls when it closes. Returns (master, slave).
    fn pty() -> (std::fs::File, std::fs::File) {
        use std::os::fd::FromRawFd;
        let (mut master, mut slave) = (0, 0);
        // SAFETY: openpty writes two descriptors, owned once below.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
        // SAFETY: both descriptors were just returned by openpty.
        let (master, slave) = unsafe {
            (
                std::fs::File::from_raw_fd(master),
                std::fs::File::from_raw_fd(slave),
            )
        };
        // SAFETY: plain flag update on the descriptor owned above.
        unsafe {
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        (master, slave)
    }

    fn sleeper(seconds: &str) -> std::process::Child {
        Command::new("sleep")
            .arg(seconds)
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn sleep")
    }

    /// A blocked wait with nothing happening returns only at its timeout.
    #[test]
    fn an_idle_wait_returns_only_at_its_timeout() {
        let (master, _slave) = pty();
        let mut child = sleeper("30");
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), Some(child.id())).expect("waiter");
        let started = Instant::now();
        let wakeup = waiter.wait(Some(Duration::from_millis(300)));
        assert_eq!(wakeup, Wakeup::default());
        assert!(started.elapsed() >= Duration::from_millis(290));
        child.kill().expect("kill");
        child.wait().expect("reap");
    }

    /// Output on the master wakes the wait, and so does the slave closing.
    #[test]
    fn the_master_reports_output_and_the_slaves_close() {
        let (mut master, slave) = pty();
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), None).expect("waiter");
        let mut slave = slave;
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            slave.write_all(b"hello").expect("write");
            thread::sleep(Duration::from_millis(100));
            drop(slave);
        });
        let wakeup = waiter.wait(Some(Duration::from_secs(5)));
        assert!(wakeup.readable && !wakeup.child_exited, "{wakeup:?}");
        let mut buf = [0u8; 16];
        assert_eq!(master.read(&mut buf).expect("read"), 5);
        let wakeup = waiter.wait(Some(Duration::from_secs(5)));
        assert!(
            wakeup.readable && wakeup.hangup,
            "slave close not reported: {wakeup:?}"
        );
        writer.join().expect("writer");
    }

    /// The child's exit wakes a wait that has no timeout.
    #[test]
    fn a_child_exit_wakes_an_unbounded_wait() {
        let (master, _slave) = pty();
        let mut child = Command::new("sh").args(["-c", "sleep 0.3"]).spawn().expect("spawn");
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), Some(child.id())).expect("waiter");
        let started = Instant::now();
        let wakeup = waiter.wait(None);
        assert!(wakeup.child_exited, "{wakeup:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        child.wait().expect("reap");
    }

    /// A child that exited (not yet reaped) before registration is reported at once.
    #[test]
    fn an_already_exited_child_is_reported_at_once() {
        let (master, _slave) = pty();
        let mut child = Command::new("true").spawn().expect("spawn");
        thread::sleep(Duration::from_millis(300));
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), Some(child.id())).expect("waiter");
        let started = Instant::now();
        let wakeup = waiter.wait(None);
        assert!(wakeup.child_exited, "{wakeup:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
        child.wait().expect("reap");
    }

    /// A child already reaped before registration (ESRCH on macOS) is reported
    /// as exited rather than waited for.
    #[test]
    fn a_reaped_child_is_reported_at_once() {
        let (master, _slave) = pty();
        let mut child = Command::new("true").spawn().expect("spawn");
        let pid = child.id();
        child.wait().expect("reap");
        match PtyWaiter::new(master.as_raw_fd(), Some(pid)) {
            Ok(mut waiter) => {
                let started = Instant::now();
                let wakeup = waiter.wait(Some(Duration::from_secs(5)));
                assert!(wakeup.child_exited, "{wakeup:?}");
                assert!(started.elapsed() < Duration::from_secs(1));
            }
            // Linux: pidfd_open of a reaped pid is ESRCH and handled as above,
            // so an error here is a failure to register for another reason.
            Err(error) => panic!("registering a reaped child failed: {error}"),
        }
    }

    /// A waker wakes a blocked wait from another thread, and a wake sent
    /// before the wait is kept for it.
    #[test]
    fn a_waker_wakes_the_wait_even_when_it_fired_first() {
        let (master, _slave) = pty();
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), None).expect("waiter");
        let waker = waiter.waker();
        let early = waker.clone();
        early.wake();
        assert!(waiter.wait(Some(Duration::from_secs(5))).woken);
        // Consumed: the next wait times out.
        assert_eq!(
            waiter.wait(Some(Duration::from_millis(100))),
            Wakeup::default()
        );
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            waker.wake();
        });
        let started = Instant::now();
        assert!(waiter.wait(None).woken);
        assert!(started.elapsed() < Duration::from_secs(5));
        thread.join().expect("waker thread");
    }

    // ---- Linux-specific behaviour (PTYE-AREQ2) ----------------------------
    //
    // The tests below pin what the Linux backend (poll(2), pidfd, eventfd)
    // must do that the macOS kqueue tests above cannot show. Nothing is
    // mocked except, in the `pidfd_open` failure tests, the result of that one
    // syscall: kernels before 5.3 (ENOSYS) and seccomp profiles that deny it
    // (EPERM) cannot be produced on a development host any other way.

    /// Install a no-op handler for `SIGUSR1` without `SA_RESTART`, so a
    /// signal delivered to a thread blocked in poll(2) interrupts it (EINTR),
    /// as the recorder's own SIGWINCH/SIGCHLD handlers can.
    #[cfg(target_os = "linux")]
    fn interrupting_sigusr1() {
        extern "C" fn ignore(_: libc::c_int) {}
        // SAFETY: a zeroed sigaction with a valid handler and empty mask is a
        // well-formed argument; the handler is async-signal-safe (does nothing).
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = ignore as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_flags = 0;
            assert_eq!(
                libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut()),
                0
            );
        }
    }

    /// Run `wait` on a new thread while the test interrupts it with signals
    /// every `every` for `for_how_long`; returns the wakeup and how long the
    /// wait took.
    #[cfg(target_os = "linux")]
    fn wait_under_signals(
        mut waiter: PtyWaiter,
        timeout: Option<Duration>,
        every: Duration,
        for_how_long: Duration,
        then: impl FnOnce(),
    ) -> (Wakeup, Duration) {
        interrupting_sigusr1();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiting = thread::spawn(move || {
            // SAFETY: pthread_self has no preconditions.
            tx.send(unsafe { libc::pthread_self() } as usize).expect("send the thread id");
            let started = Instant::now();
            let wakeup = waiter.wait(timeout);
            (wakeup, started.elapsed())
        });
        let target = rx.recv().expect("the waiting thread's id") as libc::pthread_t;
        let started = Instant::now();
        let mut sent = 0;
        while started.elapsed() < for_how_long && !waiting.is_finished() {
            // SAFETY: `target` is a live thread of this process until joined.
            unsafe { libc::pthread_kill(target, libc::SIGUSR1) };
            sent += 1;
            thread::sleep(every);
        }
        assert!(sent > 3, "too few signals sent ({sent}) to exercise EINTR");
        then();
        waiting.join().expect("the waiting thread")
    }

    /// Signals interrupting poll(2) neither end a bounded wait early nor
    /// stretch it: the deadline is kept across EINTR, not restarted.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_signal_storm_neither_ends_nor_stretches_a_bounded_wait() {
        let (master, _slave) = pty();
        let mut child = sleeper("30");
        let waiter = PtyWaiter::new(master.as_raw_fd(), Some(child.id())).expect("waiter");
        let timeout = Duration::from_millis(400);
        let (wakeup, took) = wait_under_signals(
            waiter,
            Some(timeout),
            Duration::from_millis(20),
            Duration::from_millis(1500),
            || {},
        );
        child.kill().expect("kill");
        child.wait().expect("reap");
        assert_eq!(
            wakeup,
            Wakeup::default(),
            "a signal was reported as an event"
        );
        assert!(
            took >= Duration::from_millis(390),
            "ended early after {took:?}"
        );
        // Restarting the full timeout on every EINTR keeps the wait going for
        // as long as the signals do (1.5 s here), plus the timeout.
        assert!(
            took < Duration::from_millis(1000),
            "a {timeout:?} wait took {took:?} under a signal storm"
        );
    }

    /// An unbounded wait interrupted by signals keeps waiting, and ends on the
    /// event that follows.
    #[cfg(target_os = "linux")]
    #[test]
    fn signals_do_not_end_an_unbounded_wait() {
        let (master, _slave) = pty();
        let waiter = PtyWaiter::new(master.as_raw_fd(), None).expect("waiter");
        let waker = waiter.waker();
        let (wakeup, took) = wait_under_signals(
            waiter,
            None,
            Duration::from_millis(20),
            Duration::from_millis(400),
            move || waker.wake(),
        );
        assert!(
            wakeup.woken && !wakeup.readable && !wakeup.child_exited,
            "{wakeup:?}"
        );
        assert!(
            took >= Duration::from_millis(390),
            "ended by a signal after {took:?}"
        );
    }

    /// Linux reports the slave's close as POLLIN|POLLHUP while output is still
    /// buffered: that output is readable (not a hang-up yet), and only once it
    /// was read does the master report a bare hang-up and reads fail with EIO.
    #[cfg(target_os = "linux")]
    #[test]
    fn output_buffered_at_the_slaves_close_is_read_before_the_hangup() {
        let (mut master, mut slave) = pty();
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), None).expect("waiter");
        slave.write_all(b"last").expect("write");
        drop(slave);
        let wakeup = waiter.wait(Some(Duration::from_secs(5)));
        assert!(wakeup.readable && !wakeup.hangup, "{wakeup:?}");
        let mut buf = [0u8; 16];
        assert_eq!(master.read(&mut buf).expect("read the buffered bytes"), 4);
        assert_eq!(&buf[..4], b"last");
        let wakeup = waiter.wait(Some(Duration::from_secs(5)));
        assert!(wakeup.readable && wakeup.hangup, "{wakeup:?}");
        let error = master.read(&mut buf).expect_err("the master hung up");
        assert_eq!(error.raw_os_error(), Some(libc::EIO), "{error}");
        // Once output is unwatched, the hang-up no longer ends a wait.
        waiter.stop_watching_output();
        assert_eq!(
            waiter.wait(Some(Duration::from_millis(100))),
            Wakeup::default()
        );
    }

    /// A child reaped by somebody else (another thread, a SIGCHLD reaper)
    /// after registration is still reported: the pidfd stays readable.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_exit_reaped_by_somebody_else_is_still_reported() {
        let (master, _slave) = pty();
        let mut child = Command::new("true").spawn().expect("spawn");
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), Some(child.id())).expect("waiter");
        child.wait().expect("reap");
        let started = Instant::now();
        let wakeup = waiter.wait(Some(Duration::from_secs(5)));
        assert!(wakeup.child_exited, "{wakeup:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
        // Reported once: the pidfd is dropped, so the next wait is quiet.
        assert!(!waiter.watching_child());
        assert_eq!(
            waiter.wait(Some(Duration::from_millis(100))),
            Wakeup::default()
        );
    }

    /// Wakes racing the waiter are never lost: every wake sent at an arbitrary
    /// moment around a wait ends that wait or the next one. And each is
    /// consumed: once the wakes stop, a wait is quiet again (an eventfd left
    /// undrained would end every later wait at once, a spin).
    #[cfg(target_os = "linux")]
    #[test]
    fn wakes_racing_the_wait_are_never_lost() {
        let (master, _slave) = pty();
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), None).expect("waiter");
        let waker = waiter.waker();
        let (go, ready) = std::sync::mpsc::channel::<()>();
        let waking = thread::spawn(move || {
            for _ in ready {
                waker.wake();
            }
        });
        for round in 0..2000 {
            go.send(()).expect("ask for a wake");
            let wakeup = waiter.wait(Some(Duration::from_secs(5)));
            assert!(wakeup.woken, "round {round}: wake lost ({wakeup:?})");
        }
        drop(go);
        waking.join().expect("waker thread");
        // A wake sent after the last round's wait began is still pending:
        // consume it, then the waiter must be quiet.
        let _ = waiter.wait(Some(Duration::from_millis(50)));
        assert_eq!(
            waiter.wait(Some(Duration::from_millis(100))),
            Wakeup::default(),
            "the wake-up counter was not drained"
        );
    }

    /// The descriptors a waiter opens are close-on-exec (no agent inherits
    /// them) and closed when it is dropped, including when registration fails,
    /// and the pidfd is closed as soon as it reported the exit.
    ///
    /// The exact descriptor counts rely on nextest running each test in a
    /// process of its own (the `just test-rust-*` recipes do); under plain
    /// `cargo test` other tests' threads open descriptors meanwhile.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_waiters_descriptors_are_close_on_exec_and_released() {
        let (master, _slave) = pty();
        let mut child = sleeper("30");
        let open_fds = || std::fs::read_dir("/proc/self/fd").expect("/proc/self/fd").count();
        let before = open_fds();
        let waiter = PtyWaiter::new(master.as_raw_fd(), Some(child.id())).expect("waiter");
        let pidfd = waiter.pidfd.as_ref().expect("a pidfd").as_raw_fd();
        let wake = waiter.wake.as_raw_fd();
        for fd in [pidfd, wake] {
            // SAFETY: F_GETFD on a descriptor this test owns through `waiter`.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(
                flags >= 0 && flags & libc::FD_CLOEXEC != 0,
                "fd {fd} lacks FD_CLOEXEC"
            );
        }
        assert_eq!(open_fds(), before + 2);
        let waker = waiter.waker();
        drop(waiter);
        // The waker keeps the eventfd alive; the pidfd is gone.
        assert_eq!(open_fds(), before + 1);
        drop(waker);
        assert_eq!(open_fds(), before);
        for errno in [libc::ENOSYS, libc::EPERM, libc::EMFILE] {
            fail_pidfd_open_on_this_thread(Some(errno));
            let result = PtyWaiter::new(master.as_raw_fd(), Some(child.id()));
            fail_pidfd_open_on_this_thread(None);
            let error = result.err().expect("a failed pidfd_open fails registration");
            assert_eq!(error.raw_os_error(), Some(errno));
            assert_eq!(
                open_fds(),
                before,
                "a failed registration leaked (errno {errno})"
            );
        }
        child.kill().expect("kill");
        // The exit is reported through the pidfd, which closes right then.
        let mut waiter = PtyWaiter::new(master.as_raw_fd(), Some(child.id())).expect("waiter");
        assert_eq!(open_fds(), before + 2);
        assert!(waiter.wait(Some(Duration::from_secs(5))).child_exited);
        assert_eq!(
            open_fds(),
            before + 1,
            "the pidfd outlived the exit it reported"
        );
        drop(waiter);
        assert_eq!(open_fds(), before);
        child.wait().expect("reap");
    }
}
