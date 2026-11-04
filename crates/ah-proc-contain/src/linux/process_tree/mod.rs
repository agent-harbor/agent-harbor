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
//! 1. A [`Subreaper`] before the session starts: a process orphaned below the
//!    launcher is then re-parented to it instead of `init`, so it stays a
//!    descendant — through `setsid`, double forks and nested namespaces.
//! 2. An [`OrphanReaper`] while the session runs: as the parent of every
//!    orphan the launcher has to reap them, or they pile up as zombies.
//! 3. A [`TerminationDeferral`] from before the session until the launcher
//!    exits: a second `SIGTERM` during the teardown must not kill the
//!    launcher halfway and leave the processes it is stopping running.
//! 4. [`ProcessTree::stop`] once the command has exited: `SIGTERM` (with
//!    `SIGCONT`, so a stopped process can act on it), a grace period, then
//!    `SIGKILL` — for every descendant the caller's selection takes, including
//!    ones orphaned meanwhile. The schedule is a [`Retirement`], the one the
//!    command supervisor retires its tree with.
//!
//! Which descendants belong to the session is the caller's decision, made per
//! process from a [`Descendant`]; [`outside_mount_namespace`] is the selection
//! of a launcher whose session runs in mount namespaces of its own.
//!
//! # Identity
//!
//! Processes are listed and signalled by [`crate::walk`]: the [`Walker`]
//! reads the table from `/proc`, and every signal passes the [`Guard`] armed
//! at this process (its PID and start time), which pins the target with a
//! pidfd before checking that it is still the listed process (same start
//! time) and still descends from this one, so a PID recycled between the
//! listing and the signal can never reach a stranger
//! (<https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html>). The
//! guard refuses to arm — and nothing is stopped — unless `/proc` is this
//! process's own PID namespace's ([`crate::walk::proc_is_own`]).
//!
//! # What a scan cannot see
//!
//! A process that leaves the tree without being orphaned — one that is not a
//! descendant to begin with but joins the session's namespaces (`nsenter`), or
//! holds a namespace through a file descriptor passed to a process outside the
//! tree — is not found. Neither is one the kernel hides (a `hidepid` `/proc`).
//! For the resources such a process keeps alive, the resource reaper remains
//! the backstop.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use crate::retirement::{Retirement, RetirementState};
use crate::walk::{self, Entry, Guard, Walker};

mod reaper;
#[cfg(test)]
mod tests;

pub use crate::deferral::{DEFERRED_SIGNALS, DeferralWatch, TerminationDeferral};
pub use crate::retirement::Subreaper;
pub use reaper::{OrphanReaper, REAP_INTERVAL};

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
    start_time: u64,
}

impl Descendant {
    fn from_entry(entry: &Entry) -> Self {
        Self {
            pid: entry.pid(),
            parent: entry.ppid(),
            start_time: entry.start(),
        }
    }

    /// An exited (zombie) process, as [`OrphanReaper`] selects it.
    fn exited(pid: i32, stat: &walk::Stat) -> Self {
        Self {
            pid,
            parent: stat.ppid,
            start_time: stat.start,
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

    /// The process group ID now (`0` once the process is gone).
    pub fn process_group(&self) -> u32 {
        // SAFETY: plain syscall.
        u32::try_from(unsafe { libc::getpgid(self.pid) }).unwrap_or(0)
    }

    /// The mount namespace the process is in, or `None` when it cannot be
    /// read: the process has exited meanwhile, or this process may not
    /// inspect it (`ptrace` access mode `PTRACE_MODE_READ_FSCREDS`, see
    /// <https://man7.org/linux/man-pages/man7/namespaces.7.html> and
    /// <https://man7.org/linux/man-pages/man2/ptrace.2.html>, "Ptrace access
    /// mode checking"). A process whose main thread has exited is read
    /// through a thread that runs ([`walk::living_task`]).
    pub fn mount_namespace(&self) -> Option<MountNamespace> {
        let task = walk::living_task(self.pid)?;
        std::fs::read_link(format!("/proc/{}/task/{task}/ns/mnt", self.pid))
            .ok()
            .map(|link| MountNamespace(link.into_os_string()))
    }

    /// The user namespace the process is in — readable, unlike its mount
    /// namespace, after it has exited and until it is reaped: it is part of
    /// its credentials, which a zombie keeps. `None` when it cannot be read
    /// (the process is gone, or may not be inspected).
    pub fn user_namespace(&self) -> Option<UserNamespace> {
        std::fs::read_link(format!("/proc/{}/ns/user", self.pid))
            .ok()
            .map(|link| UserNamespace(link.into_os_string()))
    }
}

/// A user namespace, as `/proc/<pid>/ns/user` names it (`user:[<inode>]`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UserNamespace(OsString);

impl UserNamespace {
    /// This process's user namespace.
    pub fn of_this_process() -> std::io::Result<Self> {
        Ok(Self(
            std::fs::read_link("/proc/self/ns/user")?.into_os_string(),
        ))
    }
}

/// The orphans to reap ([`OrphanReaper`]) of a launcher whose session runs in
/// a user namespace of its own (a path-preserving view, a sandbox): every
/// descendant whose user namespace is readable and is not `own` — exited ones
/// included, unlike [`outside_mount_namespace`].
pub fn outside_user_namespace(own: UserNamespace) -> impl Fn(&Descendant) -> bool + Send + Sync {
    move |descendant| descendant.user_namespace().is_some_and(|namespace| namespace != own)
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
}

impl Default for Escalation {
    fn default() -> Self {
        Self {
            term_grace: Duration::from_secs(5),
            kill_grace: Duration::from_secs(5),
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
    /// The processes not known to have exited when the `SIGKILL` grace ended.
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

/// At most this many members are watched for their exit at once (one
/// pidfd each); the others are seen at the next deadline.
const MAX_WATCHED: usize = 256;

impl ProcessTree {
    /// The descendants of this process.
    pub fn of_this_process() -> Self {
        Self {
            root: std::process::id() as i32,
        }
    }

    /// Every descendant that has not exited, in PID order. One whose main
    /// thread has exited while another runs has not.
    pub fn living_descendants(&self) -> Vec<Descendant> {
        Walker::with_capacity(256)
            .descendants(self.root)
            .iter()
            .map(Descendant::from_entry)
            .collect()
    }

    /// Stop every living descendant `select` takes: `SIGTERM` and `SIGCONT`,
    /// up to [`Escalation::term_grace`] for them to exit, then `SIGKILL` and
    /// up to [`Escalation::kill_grace`]. A process that appears meanwhile is
    /// sent `SIGTERM` once orphaned (one whose parent is still running is
    /// that parent's to stop until the grace ends), and `SIGKILL` with the
    /// rest. Once `hurry` answers — the caller was itself asked to
    /// terminate — the `SIGTERM` grace ends at once.
    ///
    /// Between steps it sleeps until a selected process exits, the deferral
    /// behind `hurry` records a signal, or the schedule's next deadline.
    /// Blocks for up to both grace periods: call it from a thread that may
    /// block. Only this process's descendants are ever signalled, through a
    /// [`Guard`] anchored at it; one that is not (any more) the process the
    /// guard was armed for stops nothing.
    pub fn stop(
        &self,
        select: &dyn Fn(&Descendant) -> bool,
        escalation: &Escalation,
        hurry: Option<&DeferralWatch>,
    ) -> StopReport {
        let mut report = StopReport::default();
        let Some(mut guard) =
            walk::start_time(self.root).and_then(|start| Guard::new(self.root, start))
        else {
            tracing::warn!(
                root = self.root,
                "cannot anchor a process-tree guard here (is /proc this PID namespace's?); \
                 nothing is stopped"
            );
            return report;
        };
        let mut walker = Walker::with_capacity(256);
        let mut retirement = Retirement::new(escalation.term_grace, escalation.kill_grace, true);
        let include = |entry: &Entry| select(&Descendant::from_entry(entry));
        let state = loop {
            if !retirement.hurried() && hurry.is_some_and(|watch| watch.requested().is_some()) {
                retirement.hurry();
            }
            match retirement.step(&mut walker, &mut guard, &include) {
                RetirementState::Pending => {}
                done => break done,
            }
            let wake = hurry.filter(|_| !retirement.hurried()).and_then(DeferralWatch::wake_fd);
            wait_for_exit(&guard, wake, retirement.next_deadline());
        };
        for pid in retirement.terminated() {
            tracing::debug!(pid, "asked a leftover process to terminate");
        }
        report.terminated = retirement.terminated().iter().map(|pid| *pid as u32).collect();
        report.killed = retirement.killed().iter().map(|pid| *pid as u32).collect();
        report.hurried = retirement.hurried();
        if let RetirementState::TimedOut(survivors) = state {
            report.remaining = survivors.into_iter().map(|pid| pid as u32).collect();
        }
        report
    }
}

/// Sleep until one of the guard's living members exits (its pidfd becomes
/// readable), `wake` becomes readable, or `deadline`. A member that has
/// already exited is not watched: it is no news, and its pidfd would wake the
/// poll at once.
fn wait_for_exit(guard: &Guard, wake: Option<libc::c_int>, deadline: Instant) {
    let mut fds: Vec<libc::pollfd> = Vec::with_capacity(MAX_WATCHED + 1);
    if let Some(fd) = wake {
        fds.push(libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    let mut watched = 0usize;
    for (pid, start) in guard.members() {
        if watched >= MAX_WATCHED {
            break;
        }
        // SAFETY: pidfd_open(2) with integer arguments.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, *pid, 0) };
        let Ok(fd) = libc::c_int::try_from(fd) else {
            continue;
        };
        if fd < 0 {
            continue;
        }
        // Checked once pinned: the pidfd is then this member's, or the
        // member has exited and the PID names somebody else.
        //
        // The three "no stat" cases are NOT equivalent here. `read_stat`
        // answers `None` for `Gone`, `Hidden` and `Unknown` alike, and
        // reading the last two as "already exited" is what makes this poll
        // sleep out a whole grace. A member whose state this user may not
        // read -- a `/proc` with `hidepid`, an LSM, a non-dumpable or
        // set-user-ID child -- "may still be a tree member, and one this user
        // can signal" (`walk::Probe::Hidden`), which is exactly the
        // distinction `Walker`'s listing already draws.
        //
        // Declining to watch it is the expensive half of the mistake: a
        // member that is not watched contributes no descriptor, so with
        // `wake` absent `poll` is handed an EMPTY set and returns only at the
        // deadline. `stop` then learns of an exit that already happened one
        // full `term_grace` late, and again one `kill_grace` late, which is
        // the `term_grace + kill_grace` stall seen on a runner whose `/proc`
        // hides processes while every other assertion in the test passes.
        // Watching a pidfd already in hand costs one descriptor and is
        // bounded by the same deadline.
        // One rule, `Probe::exited`, shared with `Guard::members_have_exited`
        // and `Guard::survivors`: a member is watched unless it is KNOWN to
        // have exited. Deciding it here a second time is how this read
        // `Hidden` as "watch it forever" while the completion check read the
        // same `Hidden` as "never done" -- two halves of one answer, each
        // conservative, together a guaranteed `term_grace + kill_grace`.
        let living = !walk::probe(*pid).exited(*pid, *start);
        if !living {
            // SAFETY: the descriptor opened above.
            unsafe { libc::close(fd) };
            continue;
        }
        watched += 1;
        fds.push(libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    let timeout = deadline.saturating_duration_since(Instant::now());
    let timeout =
        libc::c_int::try_from(timeout.as_millis().saturating_add(1)).unwrap_or(libc::c_int::MAX);
    // SAFETY: a valid array of pollfds.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
    for pollfd in fds.iter().skip(usize::from(wake.is_some())) {
        // SAFETY: the pidfds opened above.
        unsafe { libc::close(pollfd.fd) };
    }
}
