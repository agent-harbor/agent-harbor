// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Each test changes process-wide dispositions; nextest runs every test in a
//! process of its own. Each puts back what it changed.

use super::*;
use crate::test_log::{ensure, logged};

/// Set `signal`'s disposition to `handler` (`SIG_IGN`, `SIG_DFL`).
fn set_disposition(signal: libc::c_int, handler: libc::sighandler_t) {
    // SAFETY: plain syscall with a valid disposition.
    unsafe { libc::signal(signal, handler) };
}

fn pending(signal: libc::c_int) -> bool {
    // SAFETY: plain data, filled by the kernel.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigpending(&mut set);
        libc::sigismember(&set, signal) == 1
    }
}

/// A launcher started under `nohup` keeps ignoring `SIGHUP` through a
/// [`TerminationDeferral`]: it is neither recorded (which would make the
/// launcher hurry, or abort a launch that has not started) nor replaced by
/// the deferral's handler, and dropping the deferral leaves it ignored.
/// `SIGTERM`, not ignored, is still recorded, and wakes a waiter.
#[test]
#[serial_test::serial(process_state)]
fn termination_deferral_leaves_an_ignored_signal_ignored() {
    logged(
        "termination_deferral_leaves_an_ignored_signal_ignored",
        |log| {
            set_disposition(libc::SIGHUP, libc::SIG_IGN);
            let deferral = TerminationDeferral::install().map_err(|e| e.to_string())?;
            ensure!(log, !deferral.defers(libc::SIGHUP), "SIGHUP not deferred");
            ensure!(log, deferral.defers(libc::SIGTERM), "SIGTERM deferred");
            ensure!(
                log,
                ignored(libc::SIGHUP).map_err(|e| e.to_string())?,
                "SIGHUP still ignored while deferring"
            );
            // SAFETY: raise(3); SIGHUP is ignored, SIGTERM recorded.
            unsafe { libc::raise(libc::SIGHUP) };
            ensure!(
                log,
                deferral.requested().is_none(),
                "an ignored SIGHUP was recorded: {:?}",
                deferral.requested()
            );
            let watch = deferral.watch();
            let wake = watch.wake_fd().ok_or("no wake-up descriptor")?;
            let mut poll = libc::pollfd {
                fd: wake,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            let ready = unsafe { libc::poll(&mut poll, 1, 0) };
            ensure!(log, ready == 0, "not woken before a request: {ready}");
            // SAFETY: as above.
            unsafe { libc::raise(libc::SIGTERM) };
            ensure!(
                log,
                deferral.requested() == Some(libc::SIGTERM),
                "SIGTERM recorded: {:?}",
                deferral.requested()
            );
            // SAFETY: as above.
            let ready = unsafe { libc::poll(&mut poll, 1, 1000) };
            ensure!(log, ready == 1, "a request wakes the waiter: {ready}");
            drop(deferral);
            ensure!(log, watch.wake_fd().is_none(), "no descriptor once dropped");
            ensure!(
                log,
                ignored(libc::SIGHUP).map_err(|e| e.to_string())?,
                "SIGHUP still ignored after the deferral"
            );
            ensure!(
                log,
                !ignored(libc::SIGTERM).map_err(|e| e.to_string())?,
                "SIGTERM's previous disposition is back"
            );
            set_disposition(libc::SIGHUP, libc::SIG_DFL);
            Ok(())
        },
    );
}

/// The same for the mask: an ignored `SIGHUP` is not blocked — a blocked
/// signal is kept pending even while ignored, and the supervisor would then
/// consume it as a request — so it is never pending, never deferred, and the
/// mask a child is given back is the inherited one.
#[test]
#[serial_test::serial(process_state)]
fn deferred_signals_leave_an_ignored_signal_unblocked() {
    logged(
        "deferred_signals_leave_an_ignored_signal_unblocked",
        |log| {
            set_disposition(libc::SIGHUP, libc::SIG_IGN);
            let signals = DeferredSignals::new().map_err(|e| e.to_string())?;
            ensure!(log, !signals.defers(libc::SIGHUP), "SIGHUP not deferred");
            ensure!(log, signals.defers(libc::SIGTERM), "SIGTERM deferred");
            // SAFETY: plain data, filled by the kernel.
            let blocked = unsafe {
                let mut mask: libc::sigset_t = std::mem::zeroed();
                libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask);
                libc::sigismember(&mask, libc::SIGHUP) == 1
            };
            ensure!(log, !blocked, "SIGHUP not blocked");
            // SAFETY: raise(3) of an ignored signal.
            unsafe { libc::raise(libc::SIGHUP) };
            ensure!(log, !pending(libc::SIGHUP), "an ignored SIGHUP was kept");
            drop(signals);
            ensure!(
                log,
                ignored(libc::SIGHUP).map_err(|e| e.to_string())?,
                "SIGHUP still ignored"
            );
            set_disposition(libc::SIGHUP, libc::SIG_DFL);
            Ok(())
        },
    );
}
