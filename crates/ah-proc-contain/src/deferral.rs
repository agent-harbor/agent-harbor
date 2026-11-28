// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Termination signals held back while a launcher tears down what its
//! session left behind.
//!
//! A launcher that is stopping its session's processes, or removing what the
//! session used, must not die halfway: a second Ctrl-C or a supervisor's
//! repeated `SIGTERM` would kill it with the default action and leave the
//! processes it was stopping running — re-parented to `init`, out of anybody's
//! reach. Two launchers need this, and they need it differently:
//!
//! - [`DeferredSignals`] **blocks** the signals (a signal mask) on the calling
//!   thread. It is for a *single-threaded* launcher that waits for its
//!   signals synchronously — the command supervisor, which consumes them with
//!   `sigtimedwait` (Linux) or `pselect` (Darwin) between child events, and
//!   reads who sent each one (on Darwin only a best effort: see
//!   [`DeferredSignals::wait_from`]). A mask is per thread: in a process with other
//!   threads, the kernel delivers a process-directed signal to any thread that
//!   does not block it, so the deferral would not hold.
//! - [`TerminationDeferral`] installs a **handler** that only records the
//!   signal. It is for a *multithreaded* launcher (the tokio branch launcher):
//!   a disposition is process-wide, so whichever thread the kernel picks, the
//!   signal is recorded. The launcher asks [`TerminationDeferral::requested`]
//!   and hurries (see `linux::process_tree::ProcessTree::stop`). A handler,
//!   unlike a mask or `SIG_IGN`, is reset to the default by `execve`, so
//!   nothing the launcher starts inherits the deferral; a child forked but not
//!   yet executed takes the default action, as it would have.
//!
//! Both leave a signal that is **already ignored** (`SIG_IGN`) ignored, and
//! never record it. A launcher started under `nohup`, or as a background job
//! of a non-interactive shell (`SIGINT`/`SIGQUIT` ignored), was told to
//! survive that signal: deferring it would turn it into a request to stop, and
//! — for a launcher that ends a launch killed by a signal it received before
//! the session started — abort the launch the caller protected. A blocked
//! signal is never discarded as ignored (the kernel keeps it pending, because
//! the disposition may change before it is unblocked), so the mask is not
//! applied to an ignored one either.
//!
//! See <https://man7.org/linux/man-pages/man2/sigaction.2.html> and
//! <https://man7.org/linux/man-pages/man2/sigprocmask.2.html>.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Duration;

/// Whether `signal`'s disposition is `SIG_IGN` right now.
fn ignored(signal: libc::c_int) -> io::Result<bool> {
    // SAFETY: a zeroed sigaction is valid output space; a null new action
    // only queries.
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(signal, std::ptr::null(), &mut current) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(current.sa_sigaction == libc::SIG_IGN)
    }
}

/// The signals a [`DeferredSignals`] holds back (unless already ignored).
pub const MASKED_SIGNALS: [libc::c_int; 4] =
    [libc::SIGTERM, libc::SIGHUP, libc::SIGUSR1, libc::SIGCHLD];

/// Blocks [`MASKED_SIGNALS`] in the calling thread until explicitly consumed
/// or the guard is dropped; a signal already ignored stays ignored and
/// unblocked (see the [module](self) documentation). Acquire before spawning
/// threads or children, and restore the inherited mask in a child's
/// `pre_exec` hook with [`Self::child_restore_hook`]. On drop, the previous
/// dispositions and mask return, and pending signals are delivered according
/// to them.
///
/// `SIGCHLD` set to `SIG_IGN` also makes the kernel reap children without
/// telling their parent: a caller that waits for its children resets it to
/// `SIG_DFL` *before* acquiring this, so it is deferred like the others.
pub struct DeferredSignals {
    set: libc::sigset_t,
    previous: libc::sigset_t,
    /// Darwin: the handlers [`Self::wait_from`] needs, and what they replaced.
    #[cfg(target_os = "macos")]
    handlers: Vec<(libc::c_int, libc::sigaction)>,
    thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl DeferredSignals {
    /// Defer TERM, HUP, USR1 and CHLD for a dedicated, single-threaded
    /// session launcher — those of them that are not ignored.
    pub fn new() -> io::Result<Self> {
        // SAFETY: sigset_t is plain data, initialized by sigemptyset.
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        let mut previous: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe { libc::sigemptyset(&mut set) };
        for signal in MASKED_SIGNALS {
            if !ignored(signal)? {
                // SAFETY: a valid, initialized set.
                unsafe { libc::sigaddset(&mut set, signal) };
            }
        }
        // SAFETY: valid sets.
        let error = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous) };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        #[allow(unused_mut)]
        let mut deferred = Self {
            set,
            previous,
            #[cfg(target_os = "macos")]
            handlers: Vec::new(),
            thread_bound: std::marker::PhantomData,
        };
        #[cfg(target_os = "macos")]
        deferred.install_mac_handlers()?;
        Ok(deferred)
    }

    /// Whether `signal` is held back (it is one of [`MASKED_SIGNALS`] and was
    /// not ignored).
    pub fn defers(&self, signal: libc::c_int) -> bool {
        // SAFETY: a valid, initialized set.
        unsafe { libc::sigismember(&self.set, signal) == 1 }
    }

    /// Restore the mask saved before deferral on this thread.
    pub fn restore(&self) -> io::Result<()> {
        self.child_restore_hook()()
    }

    /// An owned, async-signal-safe hook for `CommandExt::pre_exec`. Unlike the
    /// thread-bound guard, the copied mask can be moved into a spawn closure.
    pub fn child_restore_hook(
        &self,
    ) -> impl FnMut() -> io::Result<()> + Send + Sync + 'static + use<> {
        let previous = self.previous;
        move || {
            // SAFETY: a valid set; pthread_sigmask is async-signal-safe.
            let error = unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut())
            };
            if error == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(error))
            }
        }
    }

    /// Wait up to `timeout` for a deferred signal that `sender` sent with
    /// `kill(2)`, or a terminal hangup (`SIGHUP` from the kernel). Returns the
    /// signal, or `0` when the wait ended without one — a timeout, a child
    /// event (`SIGCHLD` is consumed here), a signal from anybody else, which is
    /// dropped, or `wake` becoming readable. With `sender` `None`, only a
    /// terminal hangup is returned: every other signal only ends the wait (a
    /// caller that learns its requests through `wake` uses signals as a
    /// doorbell).
    ///
    /// `si_pid` is only the kernel's word for `kill(2)` (`SI_USER`); a queued
    /// signal (`rt_sigqueueinfo`, `SI_QUEUE`) carries whatever its sender
    /// claims, so it never counts as `sender`'s.
    ///
    /// Linux keeps each pending signal's `siginfo_t`, so the sender of a
    /// signal that waited while blocked is still its own. But a standard
    /// signal is pending at most once: one sent while the same signal is
    /// already pending is discarded, with its sender. Linux does not watch
    /// `wake` (`sigtimedwait` takes no descriptors); its writer rings a
    /// deferred signal after writing.
    #[cfg(target_os = "linux")]
    pub fn wait_from(
        &self,
        timeout: Duration,
        sender: Option<libc::pid_t>,
        wake: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> io::Result<i32> {
        let _ = wake;
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as _,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        // SAFETY: plain data, filled by the kernel.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: valid set, info and timeout.
        let signal = unsafe { libc::sigtimedwait(&self.set, &mut info, &timeout) };
        if signal == -1 {
            let error = io::Error::last_os_error();
            return if matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::EINTR)) {
                Ok(0)
            } else {
                Err(error)
            };
        }
        // SAFETY: the kernel filled `info` for this signal.
        let from = unsafe { info.si_pid() };
        Ok(
            if signal != libc::SIGCHLD
                && ((info.si_code == libc::SI_USER && Some(from) == sender)
                    || (signal == libc::SIGHUP && info.si_code == libc::SI_KERNEL))
            {
                signal
            } else {
                0
            },
        )
    }

    /// See the Linux variant, with one difference: Darwin reports no
    /// terminal hangup here. Darwin has no `sigtimedwait`: `pselect`
    /// atomically restores the previous mask while asleep (and watches
    /// `wake`), and the `SA_SIGINFO` handlers installed by [`Self::new`] read
    /// what is delivered meanwhile.
    ///
    /// Darwin does **not** keep a pending signal's sender. A `kill(2)` that
    /// is delivered at once reports its sender; one that was pending — it
    /// arrived while blocked, as the command supervisor's signals are between
    /// its waits, or while the process was stopped — reports `si_pid` 0. The
    /// one exception: a child's exit, stop or continue posted meanwhile sets
    /// the process's `si_pid` to that child, and the next signal delivered
    /// reads it (measured on Darwin 25.5, 2026-11-26). So `sender` is only a
    /// best effort, which drops a stop the parent sent while the signals were
    /// blocked; a parent that can hands its requests over `wake` instead
    /// (`crate::command_supervisor::StopChannel`). For the same reason a
    /// `SIGHUP` with `si_pid` 0 does not tell the kernel's hangup from a
    /// stray `kill(2)`, and the terminal's hangup carries the pid of the
    /// process that closed the terminal anyway: a delivered `SIGHUP` only
    /// rings [`Self::take_hangup_doorbell`], and the caller asks the terminal
    /// whether it hung up.
    #[cfg(target_os = "macos")]
    pub fn wait_from(
        &self,
        timeout: Duration,
        sender: Option<libc::pid_t>,
        wake: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> io::Result<i32> {
        use std::os::fd::AsRawFd;
        // -1 is nobody's si_pid: with no sender, nothing is accepted (a
        // SIGHUP still rings the hangup doorbell).
        MAC_PARENT.store(sender.unwrap_or(-1), Ordering::Relaxed);
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as _,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        // A descriptor `select` cannot hold is not watched: the caller polls
        // it after every wait, which ends within its (short) timeout.
        let wake = wake
            .map(|fd| fd.as_raw_fd())
            .filter(|fd| (0..libc::FD_SETSIZE as libc::c_int).contains(fd));
        // SAFETY: fd_set is plain data, initialized by FD_ZERO.
        let mut readable: libc::fd_set = unsafe { std::mem::zeroed() };
        let readable = wake.map(|fd| {
            // SAFETY: a valid set and a descriptor below FD_SETSIZE.
            unsafe {
                libc::FD_ZERO(&mut readable);
                libc::FD_SET(fd, &mut readable);
            }
            &mut readable as *mut libc::fd_set
        });
        // SAFETY: at most one descriptor set, valid for `wake`; valid
        // timeout and mask.
        let result = unsafe {
            libc::pselect(
                wake.map_or(0, |fd| fd + 1),
                readable.unwrap_or(std::ptr::null_mut()),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &timeout,
                &self.previous,
            )
        };
        if result == -1 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Err(io::Error::last_os_error());
        }
        Ok(MAC_SIGNAL.swap(0, Ordering::Relaxed))
    }

    /// Whether a `SIGHUP` was delivered since the last call, whoever sent it
    /// (see [`Self::wait_from`]): the caller then asks its terminal whether
    /// it hung up. A `SIGHUP` the process inherited ignored (`nohup`) is not
    /// deferred, and never rings.
    #[cfg(target_os = "macos")]
    pub fn take_hangup_doorbell(&self) -> bool {
        MAC_HANGUP.swap(false, Ordering::Relaxed)
    }

    /// Darwin: a handler for every deferred signal, so `pselect` wakes for it
    /// (a `SIGCHLD` with the default action would not interrupt it). An
    /// ignored signal is not deferred, and keeps `SIG_IGN`.
    #[cfg(target_os = "macos")]
    fn install_mac_handlers(&mut self) -> io::Result<()> {
        // A doorbell rung for an earlier deferral in this process is not this
        // one's.
        MAC_HANGUP.store(false, Ordering::Relaxed);
        for signal in MASKED_SIGNALS {
            if !self.defers(signal) {
                continue;
            }
            // SAFETY: zeroed sigactions are valid; the handler is
            // async-signal-safe (atomics only).
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = mac_signal as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO;
                libc::sigemptyset(&mut action.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, &action, &mut old) == -1 {
                    return Err(io::Error::last_os_error());
                }
                self.handlers.push((signal, old));
            }
        }
        Ok(())
    }
}

impl Drop for DeferredSignals {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        for (signal, old) in &self.handlers {
            // SAFETY: restoring what sigaction returned.
            unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
        }
        let _ = self.restore();
    }
}

/// `SI_USER` in Darwin's `<sys/signal.h>` (not in `libc` for Apple targets).
#[cfg(target_os = "macos")]
const MAC_SI_USER: i32 = 0x10001;
#[cfg(target_os = "macos")]
static MAC_PARENT: AtomicI32 = AtomicI32::new(0);
#[cfg(target_os = "macos")]
static MAC_SIGNAL: AtomicI32 = AtomicI32::new(0);
/// A `SIGHUP` was delivered (see [`DeferredSignals::take_hangup_doorbell`]).
#[cfg(target_os = "macos")]
static MAC_HANGUP: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
extern "C" fn mac_signal(signal: i32, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // SAFETY: the kernel's siginfo for this delivery.
    let info = unsafe { &*info };
    // Darwin has no sigqueue: every si_pid is the kernel's. Still accept only
    // what kill(2) reports (si_code 0 or SI_USER), never a queued code. A
    // signal that was pending reads si_pid 0, or a child's pid (see
    // `DeferredSignals::wait_from`). Any SIGHUP rings the hangup doorbell:
    // only the terminal can say whether it was a hangup.
    if signal == libc::SIGHUP {
        MAC_HANGUP.store(true, Ordering::Relaxed);
    }
    if signal != libc::SIGCHLD
        && matches!(info.si_code, 0 | MAC_SI_USER)
        && info.si_pid == MAC_PARENT.load(Ordering::Relaxed)
    {
        if signal == libc::SIGUSR1 {
            MAC_SIGNAL.store(signal, Ordering::Relaxed);
        } else {
            let _ = MAC_SIGNAL.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// The signals a [`TerminationDeferral`] records (unless already ignored).
pub const DEFERRED_SIGNALS: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

/// The first deferred signal since the deferral was installed; `0` for none.
static REQUESTED: AtomicI32 = AtomicI32::new(0);
/// The process that installed the deferral.
static INSTALLER: AtomicI32 = AtomicI32::new(0);
/// Whether a deferral is installed (there is at most one).
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The write end of the wake-up pipe while a deferral is installed; `-1`
/// otherwise.
static WAKE_WRITE: AtomicI32 = AtomicI32::new(-1);
/// The wake-up pipe (read end, write end), made by the first deferral and
/// kept for the life of the process: a handler on another thread may still
/// be writing to it when a deferral is dropped, so it is never closed (and so
/// its descriptor number never reused).
static WAKE: std::sync::OnceLock<Option<(libc::c_int, libc::c_int)>> = std::sync::OnceLock::new();

extern "C" fn record(signal: libc::c_int) {
    // Async-signal-safe only: atomics, getpid, signal, raise, write.
    // SAFETY: plain syscalls with integer arguments.
    unsafe {
        if libc::getpid() != INSTALLER.load(Ordering::SeqCst) {
            // A child forked from the launcher that has not executed yet still
            // runs this handler: take the default action, as it would have.
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
            return;
        }
    }
    let _ = REQUESTED.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
    let wake = WAKE_WRITE.load(Ordering::SeqCst);
    if wake >= 0 {
        // SAFETY: write(2) of one byte to a non-blocking pipe; a full pipe
        // already wakes its reader.
        let errno = io::Error::last_os_error().raw_os_error();
        unsafe { libc::write(wake, [1u8].as_ptr().cast(), 1) };
        restore_errno(errno);
    }
}

/// Put back the `errno` a handler found, so the code it interrupted does
/// not see the handler's.
fn restore_errno(errno: Option<i32>) {
    let Some(errno) = errno else {
        return;
    };
    // SAFETY: the calling thread's errno location.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = errno;
        }
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = errno;
        }
    }
}

/// While alive, [`DEFERRED_SIGNALS`] sent to this process are recorded
/// instead of taking their action — except one that was ignored when it was
/// installed, which stays ignored (see the [module](self) documentation);
/// dropping it restores the previous dispositions. There is at most one per
/// process.
///
/// Handlers nest: a handler installed later (`sandbox_core`'s signal
/// forwarding while the command runs) saves this one and puts it back when it
/// is removed, so a deferral installed before the session covers the time
/// after it with no gap.
#[derive(Debug)]
pub struct TerminationDeferral {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl TerminationDeferral {
    /// Install the deferral. Fails if one is already installed, or if a
    /// disposition cannot be changed (the ones already changed are restored).
    pub fn install() -> io::Result<Self> {
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "termination signals are already deferred in this process",
            ));
        }
        REQUESTED.store(0, Ordering::SeqCst);
        INSTALLER.store(std::process::id() as i32, Ordering::SeqCst);
        let mut deferral = Self {
            previous: Vec::with_capacity(DEFERRED_SIGNALS.len()),
        };
        let wake = *WAKE.get_or_init(wake_pipe);
        if let Some((read, write)) = wake {
            // Left over from an earlier deferral.
            let mut buffer = [0u8; 64];
            // SAFETY: reads from the non-blocking pipe this module owns.
            while unsafe { libc::read(read, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
            WAKE_WRITE.store(write, Ordering::SeqCst);
        }
        for signal in DEFERRED_SIGNALS {
            // SAFETY: a zeroed sigaction is a valid starting point, and the
            // handler is async-signal-safe. SA_RESTART keeps the blocking
            // calls of whoever is interrupted from failing with EINTR.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut old) != 0 {
                    // `deferral` is dropped here, restoring what was changed.
                    return Err(io::Error::last_os_error());
                }
                if old.sa_sigaction == libc::SIG_IGN {
                    continue;
                }
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = record as *const () as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(signal, &action, &mut old) != 0 {
                    return Err(io::Error::last_os_error());
                }
                deferral.previous.push((signal, old));
            }
        }
        Ok(deferral)
    }

    /// The first termination signal received since the deferral was
    /// installed, if any.
    pub fn requested(&self) -> Option<libc::c_int> {
        requested()
    }

    /// Whether `signal` is deferred: one of [`DEFERRED_SIGNALS`] that was not
    /// ignored when the deferral was installed.
    pub fn defers(&self, signal: libc::c_int) -> bool {
        self.previous.iter().any(|(deferred, _)| *deferred == signal)
    }

    /// A handle that answers [`Self::requested`] from another thread.
    pub fn watch(&self) -> DeferralWatch {
        DeferralWatch(())
    }
}

/// A non-blocking, close-on-exec pipe; `None` if one cannot be made (the
/// deferral still records, and a waiter falls back to its deadline).
fn wake_pipe() -> Option<(libc::c_int, libc::c_int)> {
    let mut fds = [0; 2];
    // SAFETY: pipe(2) into a valid array; fcntl on the new descriptors.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return None;
        }
        for fd in fds {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    Some((fds[0], fds[1]))
}

/// See [`TerminationDeferral::watch`]. It answers `None` once the deferral
/// is dropped.
#[derive(Debug, Clone)]
pub struct DeferralWatch(());

impl DeferralWatch {
    /// The first termination signal received since the deferral was
    /// installed, if any.
    pub fn requested(&self) -> Option<libc::c_int> {
        requested()
    }

    /// A descriptor that becomes readable when a deferred signal arrives (for
    /// `poll`; never read it, and stop polling it once [`Self::requested`]
    /// answers: it stays readable). `None` once the deferral is dropped.
    pub fn wake_fd(&self) -> Option<libc::c_int> {
        if !ACTIVE.load(Ordering::SeqCst) {
            return None;
        }
        WAKE.get().copied().flatten().map(|(read, _)| read)
    }
}

fn requested() -> Option<libc::c_int> {
    if !ACTIVE.load(Ordering::SeqCst) {
        return None;
    }
    match REQUESTED.load(Ordering::SeqCst) {
        0 => None,
        signal => Some(signal),
    }
}

impl Drop for TerminationDeferral {
    fn drop(&mut self) {
        for (signal, old) in &self.previous {
            // SAFETY: restoring the disposition sigaction returned.
            unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
        }
        WAKE_WRITE.store(-1, Ordering::SeqCst);
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests;
