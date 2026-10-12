// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ending the process tree a session leaves behind.
//!
//! A command's exit does not end its process tree: a `sleep &` in a shell, an
//! MCP server, a `git gc --auto` that detached itself all outlive the command
//! that started them. A launcher that wants its session to end with its
//! command — so that the session's working copy can be removed, or so that
//! nothing keeps running on behalf of a session that is over — has to find
//! those processes and stop them. This module is that mechanism, for any
//! launcher:
//!
//! 1. [`become_subreaper`] before the session starts: a process orphaned below
//!    the launcher is then re-parented to it instead of `init`, so it stays a
//!    descendant — through `setsid`, double forks and nested namespaces.
//!    See <https://man7.org/linux/man-pages/man2/PR_SET_CHILD_SUBREAPER.2const.html>.
//! 2. An [`OrphanReaper`] while the session runs: as the parent of every
//!    orphan the launcher has to reap them, or they pile up as zombies.
//! 3. A [`TerminationDeferral`] from before the session until the launcher
//!    exits: a second `SIGTERM` during the teardown must not kill the
//!    launcher halfway and leave the processes it is stopping running.
//! 4. [`ProcessTree::stop`] once the command has exited: `SIGTERM` (with
//!    `SIGCONT`, so a stopped process can act on it), a grace period, then
//!    `SIGKILL` — for every descendant the caller's selection takes, including
//!    ones that appear meanwhile.
//!
//! Which descendants belong to the session is the caller's decision, made per
//! process from a [`Descendant`]; [`outside_mount_namespace`] is the selection
//! of a launcher whose session runs in mount namespaces of its own.
//!
//! # Identity
//!
//! The table is read from `/proc`, and every process is signalled through a
//! pidfd opened after it was listed and checked to still be the listed
//! process (same start time), so a PID recycled between the listing and the
//! signal can never reach a stranger
//! (<https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html>). On a
//! kernel without pidfds (before 5.3) the start time is checked immediately
//! before a plain `kill`. This assumes `/proc` is the launcher's own PID
//! namespace's, as it is for any process that did not enter a PID namespace
//! without remounting it.
//!
//! # What a scan cannot see
//!
//! A process that leaves the tree without being orphaned — one that is not a
//! descendant to begin with but joins the session's namespaces (`nsenter`), or
//! holds a namespace through a file descriptor passed to a process outside the
//! tree — is not found. Neither is one the kernel hides (a `hidepid` `/proc`).
//! For the resources such a process keeps alive, the resource reaper remains
//! the backstop.

use std::collections::HashSet;
use std::ffi::OsString;
use std::time::{Duration, Instant};

use crate::linux::pidfd::{PidFd, PidFdError};

mod deferral;
mod proc_table;
mod reaper;
#[cfg(test)]
mod tests;

pub use deferral::{DEFERRED_SIGNALS, DeferralWatch, TerminationDeferral};
pub use reaper::{OrphanReaper, REAP_INTERVAL};

use proc_table::Entry;

/// Make processes orphaned below this one re-parent to it instead of `init`.
///
/// Must happen before the session starts: a process is re-parented when its
/// parent dies, and one re-parented to `init` can no longer be told apart from
/// anybody else's. It lasts for the life of this process.
pub fn become_subreaper() -> std::io::Result<()> {
    // SAFETY: prctl(2) with integer arguments only.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A mount namespace, as `/proc/<pid>/ns/mnt` names it (`mnt:[<inode>]`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MountNamespace(OsString);

impl MountNamespace {
    /// This process's mount namespace.
    pub fn of_this_process() -> std::io::Result<Self> {
        Ok(Self(
            std::fs::read_link("/proc/self/ns/mnt")?.into_os_string(),
        ))
    }
}

/// One living descendant, as a scan found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descendant {
    pid: i32,
    parent: i32,
    process_group: i32,
    start_time: u64,
    /// A thread of the process that has not exited (see
    /// [`proc_table::living_task`]): the process itself, unless its main
    /// thread has exited while others run.
    task: i32,
}

impl Descendant {
    fn from_entry(entry: &Entry, task: i32) -> Self {
        Self {
            pid: entry.pid,
            parent: entry.parent,
            process_group: entry.process_group,
            start_time: entry.start_time,
            task,
        }
    }

    /// The process ID.
    pub fn pid(&self) -> u32 {
        self.pid as u32
    }

    /// The parent's process ID.
    pub fn parent(&self) -> u32 {
        self.parent as u32
    }

    /// The process group ID.
    pub fn process_group(&self) -> u32 {
        self.process_group as u32
    }

    /// The mount namespace the process is in, or `None` when it cannot be
    /// read: the process has exited meanwhile, or this process may not
    /// inspect it (`ptrace` access mode `PTRACE_MODE_READ_FSCREDS`, see
    /// <https://man7.org/linux/man-pages/man7/namespaces.7.html> and
    /// <https://man7.org/linux/man-pages/man2/ptrace.2.html>, "Ptrace access
    /// mode checking").
    pub fn mount_namespace(&self) -> Option<MountNamespace> {
        std::fs::read_link(format!("/proc/{}/task/{}/ns/mnt", self.pid, self.task))
            .ok()
            .map(|link| MountNamespace(link.into_os_string()))
    }
}

/// The selection of a launcher whose session runs in mount namespaces of its
/// own (a path-preserving view, a sandbox): every descendant whose mount
/// namespace is readable and is not `own`.
///
/// A descendant whose namespace cannot be read is **not** selected. Same-uid
/// processes are readable unless they are non-dumpable (`PR_SET_DUMPABLE` 0,
/// as `ssh-agent` sets) and their memory belongs to a user namespace in which
/// this process has no `CAP_SYS_PTRACE`. A session's processes were executed
/// inside the user namespace the launcher created for it, in which the
/// launcher, as its owner, has every capability — so they stay readable even
/// when non-dumpable. A non-dumpable process that is unreadable is therefore
/// one that runs in the launcher's own user namespace: a helper of the
/// launcher's, never part of the session.
pub fn outside_mount_namespace(own: MountNamespace) -> impl Fn(&Descendant) -> bool + Send + Sync {
    move |descendant| descendant.mount_namespace().is_some_and(|namespace| namespace != own)
}

/// How [`ProcessTree::stop`] escalates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Escalation {
    /// How long the processes get to exit after `SIGTERM`.
    pub term_grace: Duration,
    /// How long the kernel gets to finish them after `SIGKILL`.
    pub kill_grace: Duration,
    /// How often the tree is listed again meanwhile.
    pub poll_interval: Duration,
}

impl Default for Escalation {
    fn default() -> Self {
        Self {
            term_grace: Duration::from_secs(5),
            kill_grace: Duration::from_secs(5),
            poll_interval: Duration::from_millis(50),
        }
    }
}

/// What [`ProcessTree::stop`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StopReport {
    /// The processes sent `SIGTERM` (and `SIGCONT`).
    pub terminated: Vec<u32>,
    /// The processes still running when the `SIGTERM` grace ended, sent
    /// `SIGKILL`.
    pub killed: Vec<u32>,
    /// The processes still running after the `SIGKILL` grace.
    pub remaining: Vec<u32>,
    /// Whether the `SIGTERM` grace was cut short because the caller was asked
    /// to hurry.
    pub hurried: bool,
}

/// The descendants of one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessTree {
    root: i32,
}

impl ProcessTree {
    /// The descendants of this process.
    pub fn of_this_process() -> Self {
        Self {
            root: std::process::id() as i32,
        }
    }

    /// Every descendant that has not exited, parents before their children.
    pub fn living_descendants(&self) -> Vec<Descendant> {
        proc_table::descendants(self.root, &proc_table::process_table())
            .iter()
            .filter_map(|entry| {
                let task = proc_table::living_task(entry)?;
                Some(Descendant::from_entry(entry, task))
            })
            .collect()
    }

    /// Stop every living descendant `select` takes: `SIGTERM` and `SIGCONT`,
    /// up to [`Escalation::term_grace`] for them to exit, then `SIGKILL` and
    /// up to [`Escalation::kill_grace`]. The tree is listed again every
    /// [`Escalation::poll_interval`], so a process that appears meanwhile is
    /// signalled too. Once `hurry` answers true — the caller was itself asked
    /// to terminate — the `SIGTERM` grace ends at once.
    ///
    /// Blocks for up to both grace periods: call it from a thread that may
    /// block.
    pub fn stop(
        &self,
        select: &dyn Fn(&Descendant) -> bool,
        escalation: &Escalation,
        hurry: &dyn Fn() -> bool,
    ) -> StopReport {
        let mut report = StopReport::default();
        let selected = || -> Vec<Descendant> {
            self.living_descendants().into_iter().filter(|d| select(d)).collect()
        };
        for (signal, grace) in [
            (libc::SIGTERM, escalation.term_grace),
            (libc::SIGKILL, escalation.kill_grace),
        ] {
            let deadline = Instant::now() + grace;
            let mut signalled: HashSet<(i32, u64)> = HashSet::new();
            loop {
                let left = selected();
                if left.is_empty() {
                    return report;
                }
                for descendant in &left {
                    if !signalled.insert((descendant.pid, descendant.start_time)) {
                        continue;
                    }
                    if !signal_pinned(descendant, signal) {
                        continue;
                    }
                    if signal == libc::SIGTERM {
                        // A stopped process (a background job that read the
                        // terminal, a Ctrl-Z'd one) acts on SIGTERM only once
                        // continued, as systemd's stop does.
                        signal_pinned(descendant, libc::SIGCONT);
                        report.terminated.push(descendant.pid());
                    } else {
                        report.killed.push(descendant.pid());
                    }
                    tracing::debug!(pid = descendant.pid, signal, "stopping a leftover process");
                }
                if signal == libc::SIGTERM && hurry() {
                    report.hurried = true;
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(escalation.poll_interval);
            }
        }
        report.remaining = selected().iter().map(Descendant::pid).collect();
        report
    }
}

/// Send `signal` to `descendant` — the process the scan listed, never one that
/// has taken over its PID since. Whether it was sent.
fn signal_pinned(descendant: &Descendant, signal: libc::c_int) -> bool {
    let is_listed_process = || {
        proc_table::read_entry(descendant.pid)
            .is_some_and(|now| now.start_time == descendant.start_time)
    };
    match PidFd::open(descendant.pid as u32) {
        // Checked after the pidfd is open: from then on the PID cannot name
        // another process while the pidfd's process is unreaped, and if it
        // has been reaped, the signal through the pidfd goes nowhere.
        Ok(pidfd) => is_listed_process() && pidfd.send_signal(signal).is_ok(),
        Err(PidFdError::NotSupported) => {
            // SAFETY: plain kill(2) on a process re-identified just before.
            is_listed_process() && unsafe { libc::kill(descendant.pid, signal) } == 0
        }
        Err(_) => false,
    }
}
