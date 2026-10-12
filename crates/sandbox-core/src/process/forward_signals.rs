// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Termination signals sent to a launcher reach the command it waits for.
//!
//! [`ProcessManager::exec_as_pid1_status`](super::ProcessManager::exec_as_pid1_status)
//! is how a *transparent* launcher runs its command: `ah branch exec`, and an
//! agent launcher that re-runs itself inside a branch view. Callers know only
//! the launcher's PID. A `SIGTERM` from a daemon stopping the session, or a
//! `SIGHUP` from a closed terminal, used to kill the launcher with the default
//! action and leave the command running, orphaned; and whatever the launcher
//! does after its command ends (removing the clone it prepared) never ran.
//!
//! While a [`Forwarding`] guard is alive, `SIGHUP`, `SIGINT` and `SIGTERM`
//! sent to this process are re-sent to the command instead, and the launcher
//! keeps waiting for it. The command therefore stops the way it would have
//! stopped had it been signalled directly, its status is reported, and the
//! launcher's own clean-up runs.
//!
//! A `SIGINT` the **terminal** generated is not re-sent: the kernel delivers
//! it to the whole foreground process group, which the command is in too
//! (this launch keeps the caller's process group), and a second `SIGINT`
//! would turn one Ctrl-C into two — enough for an interactive agent to exit.
//! Such a signal carries `si_code == SI_KERNEL`; one sent with `kill(2)`
//! carries `SI_USER`. See
//! <https://man7.org/linux/man-pages/man2/sigaction.2.html> ("The siginfo_t
//! argument to a SA_SIGINFO handler").

use std::sync::atomic::{AtomicI32, Ordering};

use nix::libc;

/// The signals a launcher passes on.
const FORWARDED: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

/// The command's PID, once known. `0` before (and after) a launch.
static TARGET: AtomicI32 = AtomicI32::new(0);
/// A signal that arrived before the command's PID was known.
static PENDING: AtomicI32 = AtomicI32::new(0);
/// The launcher that installed the handlers.
static LAUNCHER: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // Async-signal-safe only: atomics, getpid, kill, signal, raise.
    // SAFETY: plain syscalls with integer arguments; `info` is the kernel's.
    unsafe {
        if libc::getpid() != LAUNCHER.load(Ordering::SeqCst) {
            // The forked child, between `fork` and its `exec`, still runs
            // this handler (and its copy of TARGET is 0): take the default
            // action, as it would have without one.
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
            return;
        }
        let target = TARGET.load(Ordering::SeqCst);
        if target <= 0 {
            // Still launching: hand it to the command as soon as it exists.
            PENDING.store(signal, Ordering::SeqCst);
            return;
        }
        if signal == libc::SIGINT && !info.is_null() && (*info).si_code == libc::SI_KERNEL {
            return;
        }
        libc::kill(target, signal);
    }
}

/// Re-sends [`FORWARDED`] signals to the command while alive; restores the
/// previous dispositions when dropped.
pub(crate) struct Forwarding {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl Forwarding {
    /// Install the handlers. Done **before** the command is forked, so no
    /// signal between the fork and [`Self::target`] is lost: it is held and
    /// delivered once the command's PID is known.
    pub(crate) fn install() -> std::io::Result<Self> {
        TARGET.store(0, Ordering::SeqCst);
        PENDING.store(0, Ordering::SeqCst);
        LAUNCHER.store(std::process::id() as i32, Ordering::SeqCst);
        let mut previous = Vec::with_capacity(FORWARDED.len());
        for signal in FORWARDED {
            // SAFETY: a zeroed sigaction is a valid starting point; the
            // handler only uses async-signal-safe calls. SA_RESTART keeps the
            // launcher's blocking `waitpid` from failing with EINTR.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = forward as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, &action, &mut old) != 0 {
                    let error = std::io::Error::last_os_error();
                    drop(Self { previous });
                    return Err(error);
                }
                previous.push((signal, old));
            }
        }
        Ok(Self { previous })
    }

    /// The command is `pid`: forward to it from now on, starting with any
    /// signal that arrived while it was being launched.
    pub(crate) fn target(&self, pid: nix::unistd::Pid) {
        TARGET.store(pid.as_raw(), Ordering::SeqCst);
        let pending = PENDING.swap(0, Ordering::SeqCst);
        if pending != 0 {
            // SAFETY: plain syscall on our own child.
            unsafe { libc::kill(pid.as_raw(), pending) };
        }
    }
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        for (signal, old) in &self.previous {
            // SAFETY: restoring the disposition sigaction returned.
            unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
        }
        TARGET.store(0, Ordering::SeqCst);
        // A signal held for a command that never started is dropped, not
        // re-raised: the launch has failed, and the launcher is about to
        // report that and clean up — dying here would skip the clean-up.
        PENDING.store(0, Ordering::SeqCst);
    }
}
