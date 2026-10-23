// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signal handling for the relay and its keeper.
//!
//! Two concerns:
//!
//! * **The command starts with the signal state the agent gave it.** A
//!   `posix_spawn` attribute (`POSIX_SPAWN_SETSIGMASK`,
//!   `POSIX_SPAWN_SETSIGDEF`) or an inherited `SIG_IGN` set the relay's state
//!   at its start; [`SignalState::capture`] records the mask and every ignored
//!   signal before the relay installs a handler, and
//!   [`SignalState::restore`] reinstates exactly that in the command's child
//!   process before it executes (`exec` resets handled signals to their
//!   default and keeps ignored ones ignored,
//!   <https://pubs.opengroup.org/onlinepubs/9799919799/functions/exec.html>).
//! * **Signals become events.** A handler only writes the signal's number to
//!   a non-blocking self-pipe ([`SignalPipe`]), which the relay's and the
//!   keeper's `poll(2)` loops read; nothing else runs in signal context.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};

/// The signals a relay passes on to the command's process group: those a
/// harness or a terminal sends to stop or notify a command (a harness's group
/// or tree signal reaches the relay; the command, in a session of its own,
/// would otherwise not see it).
pub const FORWARDED: [libc::c_int; 8] = [
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGTERM,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGALRM,
    libc::SIGCONT,
];

/// The highest signal number to restore (the realtime signals on Linux).
#[cfg(any(target_os = "linux", target_os = "android"))]
const MAX_SIGNAL: libc::c_int = 64;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const MAX_SIGNAL: libc::c_int = 31;

/// The signal mask and the ignored signals a process started with.
#[derive(Clone, Copy)]
pub struct SignalState {
    mask: libc::sigset_t,
    /// Bit `n` set: signal `n` was ignored (`SIG_IGN`).
    ignored: u128,
}

impl std::fmt::Debug for SignalState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalState")
            .field("ignored", &format_args!("{:#x}", self.ignored))
            .finish()
    }
}

/// The signal state this process was **started** with, captured before
/// anything in this process could change it (see [`SignalState::inherited`]).
static INHERITED: OnceLock<SignalState> = OnceLock::new();

/// Record the inherited signal state in a global constructor.
///
/// This must run before the Rust runtime's own start-up: `std::rt::init` sets
/// `SIGPIPE` to `SIG_IGN` before it calls `main`
/// (<https://doc.rust-lang.org/std/io/struct.Error.html>; the `unix_sigpipe`
/// feature exists precisely because of it), so a capture taken in `main`
/// would record an ignored `SIGPIPE` the agent never set and the relay would
/// then hand that to every command — breaking `… | head`, `yes | head -1` and
/// every other pipeline that relies on a writer dying when its reader goes
/// away. An `.init_array` / `__mod_init_func` constructor runs during image
/// initialisation, before the C runtime calls `main`, so it sees exactly what
/// the agent's `execve` left.
#[ctor::ctor]
fn capture_inherited_signal_state() {
    let _ = INHERITED.set(SignalState::capture_now());
}

impl SignalState {
    /// The signal mask and ignored signals this process **inherited** from
    /// whoever started it, captured before the Rust runtime touched them.
    ///
    /// This is what a command must be given: `execve` keeps the mask and the
    /// ignored dispositions, so anything this process changed in between
    /// would otherwise leak into it.
    #[must_use]
    pub fn inherited() -> Self {
        // The constructor always runs in a process that links this crate; the
        // fallback keeps the function total rather than panicking.
        *INHERITED.get_or_init(Self::capture_now)
    }

    /// Record this process's signal mask and ignored signals **as they are
    /// now** — [`Self::inherited`] is what a caller handing state to a command
    /// wants.
    #[must_use]
    pub fn capture_now() -> Self {
        // SAFETY: an all-zero sigset_t is a valid output buffer; querying the
        // mask and each disposition changes nothing.
        unsafe {
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut mask);
            libc::sigprocmask(libc::SIG_BLOCK, std::ptr::null(), &mut mask);
            let mut ignored = 0u128;
            for signal in 1..=MAX_SIGNAL {
                let mut action: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut action) == 0
                    && action.sa_sigaction == libc::SIG_IGN
                {
                    ignored |= 1 << signal;
                }
            }
            Self { mask, ignored }
        }
    }

    /// Whether `signal` was ignored.
    #[must_use]
    pub fn is_ignored(&self, signal: libc::c_int) -> bool {
        (1..=MAX_SIGNAL).contains(&signal) && self.ignored & (1 << signal) != 0
    }

    /// Reinstate the captured state: every signal ignored or defaulted as it
    /// was, then the mask. Async-signal-safe (only `sigaction` and
    /// `sigprocmask`), for a forked child about to execute the command.
    ///
    /// # Safety
    ///
    /// Changes the calling process's signal dispositions; meant for a child
    /// between `fork` and `exec`.
    pub unsafe fn restore(&self) {
        for signal in 1..=MAX_SIGNAL {
            if signal == libc::SIGKILL || signal == libc::SIGSTOP {
                continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = if self.ignored & (1 << signal) != 0 {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            };
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
        libc::sigprocmask(libc::SIG_SETMASK, &self.mask, std::ptr::null_mut());
    }
}

/// The write end of the process's [`SignalPipe`] (-1 before one exists).
static SIGNAL_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

/// The handler: write the signal's number to the self-pipe. A full pipe drops
/// the byte (the loop is already awake); `errno` is preserved.
extern "C" fn on_signal(signal: libc::c_int) {
    let fd = SIGNAL_PIPE_WRITE.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    // SAFETY: errno access and write(2) are async-signal-safe.
    unsafe {
        let saved = *errno_location();
        let byte = signal as u8;
        libc::write(fd, (&byte as *const u8).cast(), 1);
        *errno_location() = saved;
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn errno_location() -> *mut libc::c_int {
    libc::__errno_location()
}
#[cfg(not(any(target_os = "linux", target_os = "android")))]
unsafe fn errno_location() -> *mut libc::c_int {
    libc::__error()
}

/// The self-pipe signals are delivered through.
#[derive(Debug)]
pub struct SignalPipe {
    read: OwnedFd,
    _write: OwnedFd,
}

impl SignalPipe {
    /// Create the pipe and route `signals` to it (replacing any earlier
    /// routing in this process). `SIGPIPE` is ignored: a peer that is gone is
    /// an `EPIPE`.
    ///
    /// # Errors
    ///
    /// The pipe's or `sigaction`'s error.
    pub fn install(signals: &[libc::c_int]) -> io::Result<Self> {
        let (read, write) = crate::stdio::pipe()?;
        crate::stdio::set_nonblocking(read.as_raw_fd())?;
        crate::stdio::set_nonblocking(write.as_raw_fd())?;
        SIGNAL_PIPE_WRITE.store(write.as_raw_fd(), Ordering::Relaxed);
        // SAFETY: installing a handler that only writes to the self-pipe, and
        // ignoring SIGPIPE.
        unsafe {
            for &signal in signals {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let mut ignore: libc::sigaction = std::mem::zeroed();
            ignore.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut ignore.sa_mask);
            libc::sigaction(libc::SIGPIPE, &ignore, std::ptr::null_mut());
            // Every signal the loop handles is deliverable.
            let mut unblock: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut unblock);
            for &signal in signals {
                libc::sigaddset(&mut unblock, signal);
            }
            libc::sigprocmask(libc::SIG_UNBLOCK, &unblock, std::ptr::null_mut());
        }
        Ok(Self {
            read,
            _write: write,
        })
    }

    /// The descriptor to poll.
    #[must_use]
    pub fn fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }

    /// The signals delivered since the last call, in order.
    #[must_use]
    pub fn drain(&self) -> Vec<libc::c_int> {
        let mut signals = Vec::new();
        let mut buffer = [0u8; 64];
        loop {
            // SAFETY: reading into a stack buffer from a non-blocking pipe.
            let read = unsafe {
                libc::read(
                    self.read.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            if read <= 0 {
                break;
            }
            signals.extend(buffer[..read as usize].iter().map(|&byte| libc::c_int::from(byte)));
        }
        signals
    }
}

/// Exit the way a process whose wait status is `wait_status` did: with its
/// exit code, or killed by the same signal (its default action restored and
/// unblocked, core dumps off so a mirrored crash leaves no second core), or —
/// a signal whose default action is not fatal — with `128 + signal`.
pub fn exit_like(wait_status: libc::c_int) -> ! {
    if libc::WIFEXITED(wait_status) {
        // SAFETY: _exit has no preconditions.
        unsafe { libc::_exit(libc::WEXITSTATUS(wait_status)) }
    }
    if libc::WIFSIGNALED(wait_status) {
        let signal = libc::WTERMSIG(wait_status);
        // SAFETY: restoring the default action and raising it on ourselves.
        unsafe {
            let no_core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            libc::setrlimit(libc::RLIMIT_CORE, &no_core);
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
            let mut unblock: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut unblock);
            libc::sigaddset(&mut unblock, signal);
            libc::sigprocmask(libc::SIG_UNBLOCK, &unblock, std::ptr::null_mut());
            libc::kill(libc::getpid(), signal);
            libc::_exit(128 + signal)
        }
    }
    // SAFETY: _exit has no preconditions.
    unsafe { libc::_exit(1) }
}
