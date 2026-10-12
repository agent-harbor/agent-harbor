// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A dedicated supervisor for a command whose stdio is inherited (including a
//! controlling PTY). Unlike a process group, Linux subreaper adoption retains
//! double-forked descendants after `setsid()`. This process owns only this
//! command: never turn a multi-session daemon into its subreaper.
//!
//! macOS uses the same identity-validated descendant walker, remembering
//! members before signalling their parents. It has no subreaper: a process
//! that double-forks between observations can escape discovery. This is the
//! documented snapshot-containment limitation, not evidence of full isolation.

use crate::walk::{Guard, Walker, start_time};
use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

/// Private re-exec mode, handled before the application's runtime starts.
pub const ARGUMENT: &str = "__ah-supervise-command-tree";

static TERMINATION: AtomicI32 = AtomicI32::new(0);

extern "C" fn terminate(signal: libc::c_int) {
    if signal == libc::SIGUSR1 {
        TERMINATION.store(signal, Ordering::Relaxed);
        return;
    }
    // Keep the first request; repeated TERM must not extend the grace period.
    let _ = TERMINATION.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
}

/// Run the dedicated command supervisor when requested by a recorded launch.
/// Call first in `main`, before starting threads or allocating other children.
/// Ordinary invocations return `None` without changing process state. A private
/// invocation returns its command's exit code after retirement; the caller must
/// exit with that code instead of starting the application's ordinary runtime.
pub fn run_if_requested() -> io::Result<Option<i32>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(ARGUMENT)) {
        return Ok(None);
    }
    supervise(args.collect()).map(Some)
}

fn supervise(args: Vec<OsString>) -> io::Result<i32> {
    let (program, arguments) = args
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing supervised command"))?;
    // The existing guard validates /proc's PID namespace, ancestry and process
    // identities; its Linux signals use pidfds where available. Refuse launch
    // if that ownership proof cannot be established.
    let pid = unsafe { libc::getpid() };
    let started = start_time(pid).ok_or_else(|| io::Error::other("cannot identify supervisor"))?;
    let mut guard = Guard::unarmed();
    if !guard.arm(pid, started) {
        return Err(io::Error::other("cannot validate supervisor containment"));
    }
    let mut walker = Walker::with_capacity(64);
    #[cfg(target_os = "linux")]
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // The supervisor shares the PTY's foreground group with the command. An
    // interactive Ctrl-C belongs to the command, not to the supervisor's
    // lifetime. Restore those dispositions in the child before exec.
    unsafe {
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGUSR1] {
            if libc::signal(signal, terminate as *const () as libc::sighandler_t) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
        for signal in [libc::SIGINT, libc::SIGQUIT] {
            if libc::signal(signal, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let mut command = Command::new(program);
    command.args(arguments);
    unsafe {
        command.pre_exec(|| {
            for signal in [libc::SIGINT, libc::SIGQUIT] {
                if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let root = command.spawn()?.id() as libc::pid_t;
    let mut root_status = None;
    let mut shutdown = None;
    loop {
        let signal = TERMINATION.load(Ordering::Relaxed);
        if cfg!(not(target_os = "linux")) || signal != 0 || root_status.is_some() {
            walker.remember(&mut guard);
        }
        if shutdown.is_none() && (signal != 0 || root_status.is_some()) {
            shutdown = Some(Instant::now());
            guard.signal_members(if signal == 0 || signal == libc::SIGUSR1 {
                libc::SIGTERM
            } else {
                signal
            });
        }
        if signal == libc::SIGUSR1
            || shutdown.is_some_and(|at: Instant| at.elapsed() >= Duration::from_secs(2))
        {
            walker.kill_tree(&mut guard);
            guard.signal_members(libc::SIGKILL);
            // Adopted children can be invisible to a restricted /proc. The
            // kernel parent relationship, not a process-table guess, authorizes
            // this fallback. Repeating it catches newly orphaned descendants.
            #[cfg(target_os = "linux")]
            walker.kill_children(&guard, libc::SIGKILL);
        }
        let empty = loop {
            let mut status = 0;
            let reaped = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if reaped > 0 {
                if reaped == root {
                    root_status = Some(status);
                }
                continue;
            }
            let error = io::Error::last_os_error();
            if reaped == -1 && error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if reaped == -1 && error.raw_os_error() != Some(libc::ECHILD) {
                return Err(error);
            }
            break reaped == -1;
        };
        #[cfg(target_os = "linux")]
        let retired = empty;
        #[cfg(not(target_os = "linux"))]
        let retired = empty && walker.verify_dead(&guard);
        if retired {
            let status = root_status.ok_or_else(|| io::Error::other("lost command exit status"))?;
            return Ok(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                128 + libc::WTERMSIG(status)
            });
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
