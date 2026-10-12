// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Termination signals recorded instead of acted on, while a launcher tears
//! down what its session left behind.
//!
//! A launcher that is stopping its session's processes, or removing what the
//! session used, must not die halfway: a second Ctrl-C or a supervisor's
//! repeated `SIGTERM` would kill it with the default action and leave the
//! processes it was stopping running — re-parented to `init`, out of anybody's
//! reach. While a [`TerminationDeferral`] is installed `SIGHUP`, `SIGINT` and
//! `SIGTERM` are only recorded; the caller asks [`TerminationDeferral::requested`]
//! and hurries (see [`super::ProcessTree::stop`]).
//!
//! Handlers nest: a handler installed later (`sandbox_core`'s signal
//! forwarding while the command runs) saves this one and puts it back when it
//! is removed, so a deferral installed before the session covers the time
//! after it with no gap. A handler, unlike `SIG_IGN`, is reset to the default
//! by `execve`, so nothing the launcher starts inherits the deferral; a child
//! forked but not yet executed takes the default action, as it would have.
//! See <https://man7.org/linux/man-pages/man2/sigaction.2.html>.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// The signals a deferral records.
pub const DEFERRED_SIGNALS: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

/// The first deferred signal since the deferral was installed; `0` for none.
static REQUESTED: AtomicI32 = AtomicI32::new(0);
/// The process that installed the deferral.
static INSTALLER: AtomicI32 = AtomicI32::new(0);
/// Whether a deferral is installed (there is at most one).
static ACTIVE: AtomicBool = AtomicBool::new(false);

extern "C" fn record(signal: libc::c_int) {
    // Async-signal-safe only: atomics, getpid, signal, raise.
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
}

/// While alive, [`DEFERRED_SIGNALS`] sent to this process are recorded
/// instead of taking their action; dropping it restores the previous
/// dispositions. There is at most one per process.
#[derive(Debug)]
pub struct TerminationDeferral {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl TerminationDeferral {
    /// Install the deferral. Fails if one is already installed, or if a
    /// disposition cannot be changed (the ones already changed are restored).
    pub fn install() -> std::io::Result<Self> {
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "termination signals are already deferred in this process",
            ));
        }
        REQUESTED.store(0, Ordering::SeqCst);
        INSTALLER.store(std::process::id() as i32, Ordering::SeqCst);
        let mut deferral = Self {
            previous: Vec::with_capacity(DEFERRED_SIGNALS.len()),
        };
        for signal in DEFERRED_SIGNALS {
            // SAFETY: a zeroed sigaction is a valid starting point, and the
            // handler is async-signal-safe. SA_RESTART keeps the blocking
            // calls of whoever is interrupted from failing with EINTR.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = record as *const () as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, &action, &mut old) != 0 {
                    // `deferral` is dropped here, restoring what was changed.
                    return Err(std::io::Error::last_os_error());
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

    /// A handle that answers [`Self::requested`] from another thread.
    pub fn watch(&self) -> DeferralWatch {
        DeferralWatch(())
    }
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
        ACTIVE.store(false, Ordering::SeqCst);
    }
}
