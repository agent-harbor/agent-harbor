// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An agent that replaces a launcher re-run inside a branch view dies with the
//! launcher that started the re-run.
//!
//! `ah <agent>` in a branch view is two processes: the launcher its callers
//! know, and a re-run of it inside the view, which `exec`s the agent. The
//! re-run is started with `PR_SET_PDEATHSIG(SIGKILL)` so that a launcher killed
//! outright does not leave the agent running in a clone the resource reaper is
//! about to reclaim. But the parent-death signal is an attribute of a
//! **thread**, not of the process: a new thread starts without it, and the
//! re-run `exec`s the agent from whichever Tokio worker thread is running the
//! launch — after `execve` the process *is* that thread, and the setting is
//! gone (`prctl(2)`: "the parent-death signal setting is cleared … for the
//! child of a fork"; threads are such children).
//! See <https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html>.
//!
//! So the launcher names itself to the re-run ([`DIE_WITH_LAUNCHER_ENV`]), the
//! re-run records it ([`adopt_from_env`]), and every place that replaces the
//! process with the agent re-arms the signal on the exec'ing thread, right
//! before `execve` ([`die_with_launcher_across_exec`]).

// Only Unix adopts a launcher; elsewhere there is nothing to record.
#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};

/// The launcher's PID, handed to its re-run inside a branch view.
pub const DIE_WITH_LAUNCHER_ENV: &str = "AH_INTERNAL_DIE_WITH_LAUNCHER";

/// The launcher this process must die with, once adopted. `0`: none.
#[cfg(unix)]
static LAUNCHER: AtomicI32 = AtomicI32::new(0);

/// Adopt (and remove) [`DIE_WITH_LAUNCHER_ENV`]. Honoured only when the named
/// process is this process's parent — a value inherited by anything else
/// describes somebody else's launcher.
pub fn adopt_from_env() {
    let Some(value) = std::env::var_os(DIE_WITH_LAUNCHER_ENV) else {
        return;
    };
    // Safety: called by the launcher before it spawns the children or reads
    // the environment from other threads.
    unsafe { std::env::remove_var(DIE_WITH_LAUNCHER_ENV) };
    #[cfg(unix)]
    if let Some(pid) = value.to_str().and_then(|v| v.parse::<i32>().ok()) {
        // SAFETY: getppid has no preconditions.
        if pid > 0 && unsafe { libc::getppid() } == pid {
            LAUNCHER.store(pid, Ordering::SeqCst);
        }
    }
    #[cfg(not(unix))]
    let _ = value;
}

/// Make `command`, when it replaces this process (`CommandExt::exec`), die
/// with the adopted launcher. A no-op unless [`adopt_from_env`] adopted one.
#[cfg(target_os = "linux")]
pub fn die_with_launcher_across_exec(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    let launcher = LAUNCHER.load(Ordering::SeqCst);
    if launcher <= 0 {
        return;
    }
    // SAFETY: the hook only makes async-signal-safe syscalls. With
    // `CommandExt::exec` it runs in this process, on the thread that is about
    // to call `execve`.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // The launcher may have died before the signal was armed: then
            // it will never come, so go the way it would have sent us.
            if libc::getppid() != launcher {
                libc::_exit(137);
            }
            Ok(())
        });
    }
}

/// Off Linux there is no parent-death signal and no branch view.
#[cfg(not(target_os = "linux"))]
pub fn die_with_launcher_across_exec(_command: &mut std::process::Command) {}
