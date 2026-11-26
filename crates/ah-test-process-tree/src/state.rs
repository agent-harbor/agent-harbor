// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a process a test is watching has terminated.
//!
//! # Why this is not a `ps` call
//!
//! The question "is that pid still running?" looks like a one-line shell out
//! to `ps -o stat= -p <pid>`, and several tests wrote it that way. Every one
//! of them was wrong on NixOS, where **`/bin` holds only `sh`**: there is no
//! `/bin/ps`, the spawn fails with `ENOENT`, and the usual
//! `.unwrap_or_default()` turns that failure into an empty state string —
//! which the same expression reads as "no such process". A live, healthy
//! process is then reported terminated.
//!
//! That is not a cosmetic failure, because the mistake is not symmetric:
//!
//! * A test asserting a process **keeps running** fails although it does.
//! * A test asserting a process **was terminated** passes without checking
//!   anything, which is worse — it cannot fail, so it protects nothing.
//!
//! The rule this module exists to enforce is the one
//! [`ah_proc_contain::walk::Probe::exited`] already states: *no information
//! is never taken for an exit*. A probe that could not run says nothing about
//! the process, so it must not be read as death.
//!
//! So the state is read through [`ah_proc_contain::walk::probe`] — the same
//! identity-aware reader the production containment code uses
//! (`/proc/<pid>/stat` on Linux, `proc_pidinfo`/`sysctl` on macOS). It runs no
//! subprocess, needs nothing on `PATH`, and distinguishes a pid that is gone
//! from one whose state this user may not read.

use ah_proc_contain::walk::{self, Probe};

/// Whether `pid` has terminated: gone from the process table, or a zombie
/// (exited, with only its status left for a parent to reap).
///
/// A process whose state cannot be read is **not** reported terminated: it
/// exists as far as anything here can tell. See the module docs for why that
/// asymmetry is the whole point.
///
/// This answers about a pid, not an identity. A caller holding a process's
/// start time should prefer [`ah_proc_contain::walk::Probe::exited`], which
/// also catches a pid the kernel has since reused for a younger process.
#[must_use]
pub fn pid_terminated(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        // No process can have a pid this large: nothing is there to run.
        return true;
    };
    match walk::probe(raw) {
        Probe::Live(stat) => stat.zombie,
        Probe::Gone => true,
        // Hidden by a `hidepid` mount or a MAC policy, or unreadable for want
        // of a descriptor: the process is still there as far as we know.
        Probe::Hidden | Probe::Unknown => false,
    }
}

/// The inverse of [`pid_terminated`], for call sites that read better that
/// way.
#[must_use]
pub fn pid_running(pid: u32) -> bool {
    !pid_terminated(pid)
}

/// A `ps` that exists, for the **diagnostic** listings a test writes to its
/// log when an assertion is about to fail (`ps -o pid,ppid,stat,wchan,command
/// …`).
///
/// `/bin/ps` on macOS and the BSDs, whose `ps` takes flags a `procps` `ps`
/// does not; otherwise whichever `ps` is on `PATH`, because NixOS has none in
/// `/bin`. Never use this to decide whether a process is alive — that is
/// [`pid_terminated`], which needs no subprocess at all.
#[must_use]
pub fn ps_program() -> &'static str {
    if std::path::Path::new("/bin/ps").is_file() {
        "/bin/ps"
    } else {
        "ps"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `Command::output` is disallowed in this workspace (clippy
    // `disallowed_methods`, #681): it can deadlock on a child that fills a
    // pipe while the parent waits for the exit.
    use ah_process_output::ReliableOutput;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// Poll `done` until it holds, or `timeout` passes.
    fn poll_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        done()
    }

    /// The regression this module was written for: a command that is plainly
    /// running is not reported terminated.
    ///
    /// The implementations this replaces shelled out to `/bin/ps` and read its
    /// failure as "no such process", so this assertion failed on any host
    /// without that path — every NixOS host, where `/bin` holds only `sh`.
    /// Four takeover tests failed on exactly this, each one claiming a
    /// detached command had died when it was sitting in `read(2)`.
    #[test]
    fn a_running_child_is_not_reported_terminated() {
        let mut child = Command::new("sleep").arg("30").spawn().expect("spawn a long-lived child");
        let pid = child.id();
        assert!(
            !pid_terminated(pid),
            "a sleeping child is running, whatever is or is not in /bin \
             (/bin/ps present: {})",
            std::path::Path::new("/bin/ps").is_file()
        );
        assert!(pid_running(pid), "and pid_running agrees");
        let _ = child.kill();
        let _ = child.wait();
    }

    /// An exited child nobody reaped is a zombie, which counts as terminated:
    /// it will never run again.
    #[test]
    fn an_exited_but_unreaped_child_is_terminated() {
        // `std::process::Child` does not reap on drop, so the child stays a
        // zombie of this process until it is waited for below.
        let mut child = Command::new("true").spawn().expect("spawn a child that exits");
        let pid = child.id();
        assert!(
            poll_until(Duration::from_secs(10), || pid_terminated(pid)),
            "an exited child counts as terminated once it has exited"
        );
        let _ = child.wait();
    }

    /// Once reaped, the pid is gone outright rather than a zombie.
    #[test]
    fn a_reaped_child_is_terminated() {
        let mut child = Command::new("true").spawn().expect("spawn a child that exits");
        let pid = child.id();
        let _ = child.wait();
        assert!(pid_terminated(pid), "a reaped child is gone");
    }

    /// This process is running, and is the one case every host agrees on.
    #[test]
    fn this_process_is_not_terminated() {
        assert!(!pid_terminated(std::process::id()));
    }

    /// A pid no process can hold is terminated rather than a panic.
    #[test]
    fn a_pid_too_large_to_exist_is_terminated() {
        assert!(pid_terminated(u32::MAX));
    }

    /// The diagnostic `ps` is one that exists, so a failing test's log is not
    /// blank on a host without `/bin/ps`.
    #[test]
    fn the_diagnostic_ps_is_a_program_that_exists() {
        let ps = ps_program();
        let listing = Command::new(ps)
            .args(["-o", "pid=", "-p", &std::process::id().to_string()])
            .reliable_output()
            .unwrap_or_else(|error| panic!("{ps} runs: {error}"));
        assert_eq!(
            String::from_utf8_lossy(&listing.stdout).trim(),
            std::process::id().to_string(),
            "{ps} lists this process"
        );
    }
}
