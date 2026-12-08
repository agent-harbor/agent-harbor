// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux containment controller of a supervised session (Agent Session
//! Supervision §4 step 6, §9; Task-Resource-Management §8.3 "STONITH the
//! substrate before spawning a replacement").
//!
//! A [`SessionContainer`] is the containment boundary of **one session**.
//! Each [`ProcessContainer::spawn`] starts one *execution* of that session
//! inside it, and a [`SessionContainedProcess`] is that execution. The
//! controller's job is the strong fence: kill the exact process tree of an
//! execution and confirm it gone, and refuse to start the next execution of
//! the session until that confirmation exists.
//!
//! # Two boundaries
//!
//! - **The session cgroup** ([`SessionContainer::with_cgroup`]): a cgroup v2
//!   directory this controller creates under a *delegated* parent (a cgroup
//!   this user may give children, for example a systemd unit with
//!   `Delegate=yes`; <https://systemd.io/CGROUP_DELEGATION/>). The root joins
//!   it between `fork` and `exec`, so everything the session forks is born
//!   inside it, `setsid()` and double forks included. `cgroup.kill` (Linux
//!   5.14) kills every member atomically
//!   (<https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files>).
//!   This cgroup is also the session cgroup whose `memory.events` carries the
//!   OOM evidence of Agent Session Supervision §5: the controller enables the
//!   memory controller for it when the parent allows. A same-user process can
//!   still move itself out by writing another cgroup's `cgroup.procs`; that is
//!   deliberate, not accidental escape, and every member the controller saw is
//!   also remembered by identity and killed and checked on its own.
//! - **The process group** ([`SessionContainer::process_group_only`]): no
//!   cgroup is available. The root starts its own process group, and members
//!   are discovered by walking parent links from the root and from every
//!   member seen before, plus the root's process group. This tier is
//!   [`ContainmentTier::ProcessGroupOnly`]: a descendant that double-forks
//!   *between two observations* is not seen, exactly as on macOS.
//!
//! # Identity and PID reuse
//!
//! Every member is remembered as `(pid, start time)` from `/proc/<pid>/stat`
//! (`proc(5)`, field 22). A signal is delivered through a pidfd opened
//! *before* the start time is compared, so the process checked is the
//! process signalled (`pidfd_send_signal(2)`); without pidfds (kernels before
//! 5.3) the comparison immediately precedes `kill(2)`. A process holding a
//! recycled PID has another start time, so it is never signalled and never
//! counts as a member.
//!
//! The root is this process's child and is **not reaped until the execution is
//! confirmed gone**: an unreaped child keeps its PID, and so its process group
//! number, reserved (`waitid(2)` with `WNOWAIT` reads its status without
//! reaping). That is what makes `killpg(root)` safe for as long as it is used.
//!
//! # What "confirmed gone" means here
//!
//! [`ContainedProcess::wait_empty`] answers `true` only when the root has
//! exited, a complete reading of the boundary (the session cgroup's
//! `cgroup.procs` and `cgroup.events`, or a full `/proc` listing for the
//! process group) shows no member, and every member ever remembered is absent
//! from `/proc` under its identity. A member that has exited but not been
//! reaped by its parent (a zombie) still has a `/proc` entry and so is not
//! yet gone (Agent Session Supervision §3.4 rule 1, operator decision
//! 2026-11-25): waiting for the reap can only delay a replacement, never
//! permit an early one. Only then is the root reaped. A `/proc` this process
//! cannot fully read (a foreign PID namespace's, `hidepid`) never confirms
//! anything.
//!
//! A confirmation names the boundary that proved the execution gone
//! ([`SessionContainedProcess::absence_proof`], §3.4 rule 3). A confirmation
//! of the process-group tier is accepted for a replacement (§3.4 rule 2), but
//! it proves less: a member that double-forked out of the group between two
//! observations was never seen, so it is outside what the confirmation proves
//! absent ([`AbsenceProof::sees_escapees`]).
//!
//! # A root another owner reaps
//!
//! The runner starts its agent through a PTY layer that spawns and reaps the
//! child itself and takes no `pre_exec` hook. Such a root joins the session
//! cgroup on its own, as the first thing it does
//! ([`crate::session_join`]), and the controller takes it over with
//! [`SessionContainer::adopt_spawned_root`] (cgroup tier only). The root is
//! then signalled through a pidfd opened while its identity still matched,
//! its status is the one its owner records
//! ([`SessionContainedProcess::record_root_termination`]), and it counts as
//! ended once that status is known or its identity is gone from `/proc`.
//!
//! # An execution a runner recorded
//!
//! A supervisor that lost its memory knows an execution only from the
//! runner's manifest: the session cgroup, the root's PID and start time, the
//! boot. [`read_recorded_execution`] reads where that execution stands
//! without signalling anything (§4 step 3), and
//! [`SessionContainer::reattach_cgroup`] with
//! [`SessionContainer::adopt_recorded_root`] fences it (§4 step 6): the
//! recorded identity is used as recorded, so a process that reuses the PID
//! is never taken for the root, and a root present outside the session
//! cgroup is refused, since its descendants would be out of the boundary a
//! confirmation reads. The recorded path is checked before anything is
//! signalled through it (it is under the cgroup mount, a plain session name,
//! not a unit, and not this process's cgroup or an ancestor of it).
//!
//! # What dropping does
//!
//! Nothing is killed on drop: a runner must survive the loss of whoever held
//! the handle (§4, §9.2). The session container keeps the execution's state
//! until a later spawn or [`SessionContainer::remove`] confirms it gone; an
//! execution whose root has already exited is reaped when its last reference
//! goes.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::cgroup::freeze::{freeze_cgroup, thaw_cgroup};
use super::pidfd::{PidFd, PidFdError, pidfd_available};
use crate::command_rebuild::rebuild_command;
use crate::error::ContainError;
use crate::id::ContainerId;
use crate::tier::ContainmentTier;
use crate::traits::{ContainedProcess, ProcessContainer};
use crate::walk;

/// How often the confirmation loop re-reads the boundary.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// `SIGKILL` passes [`ContainedProcess::kill`] makes over the members it
/// finds, so that a member forked while the first pass ran is reached too.
const KILL_PASSES: usize = 8;

/// The cgroup v2 mount point.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Which boundary a [`SessionContainer`] uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionContainmentKind {
    /// A session cgroup under a delegated parent.
    Cgroup,
    /// The root's process group plus remembered identities.
    ProcessGroup,
}

/// The boundary whose reading proved an execution gone (Agent Session
/// Supervision §3.4 rule 3, operator decision 2026-11-25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbsenceProof {
    /// The session cgroup was empty (`cgroup.procs` empty and `populated 0`)
    /// and every remembered member was absent.
    SessionCgroup,
    /// No process of a complete `/proc` listing was in the root's process
    /// group or descended from a remembered member, and every remembered
    /// member was absent (tier `ProcessGroupOnly`).
    ProcessGroup,
}

impl AbsenceProof {
    /// Whether this proof covers a member that double-forked out of the tree
    /// between two observations (an escapee). Only the session cgroup does:
    /// a process born in it stays in it whatever it forks. The process-group
    /// proof is still accepted for a replacement (§3.4 rule 2); this says
    /// what it does not cover.
    #[must_use]
    pub fn sees_escapees(self) -> bool {
        matches!(self, Self::SessionCgroup)
    }
}

/// How the root of an execution ended, read with `waitid(WNOWAIT)` so the
/// root stays unreaped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootTermination {
    /// It exited with this status.
    Exited(i32),
    /// It was ended by this signal.
    Signaled {
        /// The signal number.
        signal: i32,
        /// Whether a core was dumped.
        core_dumped: bool,
    },
}

/// A process remembered by PID and start time (clock ticks since boot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Identity {
    pid: i32,
    start: u64,
}

/// One `/proc/<pid>/stat` reading.
#[derive(Debug, Clone, Copy)]
struct ProcEntry {
    pid: i32,
    ppid: i32,
    pgid: i32,
    start: u64,
}

/// What reading one process's `/proc/<pid>/stat` showed.
enum StatRead {
    /// No such process (`ENOENT`/`ESRCH`, or reaped between open and read).
    Gone,
    /// It exists but could not be read (`hidepid`, an LSM, an I/O error).
    Unreadable,
    Entry(ProcEntry),
}

/// Parse `/proc/<pid>/stat`. The command name is parenthesised and may hold
/// spaces and parentheses, so fields are counted after the last `)`.
fn parse_stat(text: &str) -> Option<ProcEntry> {
    let (head, tail) = text.rsplit_once(')')?;
    let pid: i32 = head.split_whitespace().next()?.parse().ok()?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    // After the name: state(0) ppid(1) pgrp(2) … starttime is field 22 of
    // the whole line, index 19 here.
    Some(ProcEntry {
        pid,
        ppid: fields.get(1)?.parse().ok()?,
        pgid: fields.get(2)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

fn read_stat(pid: i32) -> StatRead {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) if text.is_empty() => StatRead::Gone,
        Ok(text) => parse_stat(&text).map_or(StatRead::Unreadable, StatRead::Entry),
        Err(error) => match error.raw_os_error() {
            Some(libc::ENOENT) | Some(libc::ESRCH) => StatRead::Gone,
            _ => StatRead::Unreadable,
        },
    }
}

/// Whether `id` still names a process. `None` when that cannot be told.
fn identity_present(id: Identity) -> Option<bool> {
    match read_stat(id.pid) {
        StatRead::Gone => Some(false),
        StatRead::Unreadable => None,
        StatRead::Entry(entry) => Some(entry.start == id.start),
    }
}

/// Every process in `/proc`, or `None` when the listing is not complete.
fn list_processes() -> Option<Vec<ProcEntry>> {
    if walk::proc_restricted() {
        return None;
    }
    let mut entries = Vec::new();
    for dirent in fs::read_dir("/proc").ok()? {
        let dirent = dirent.ok()?;
        let Some(pid) = dirent.file_name().to_str().and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        match read_stat(pid) {
            StatRead::Entry(entry) => entries.push(entry),
            StatRead::Gone => {}
            StatRead::Unreadable => return None,
        }
    }
    Some(entries)
}

/// The outcome of one identity-checked signal.
enum Delivery {
    Sent,
    Gone,
    Denied,
}

/// Send `signal` to `id` only while it is still that process: pin it with a
/// pidfd, then compare the start time, then signal through the pidfd.
fn signal_identity(id: Identity, signal: i32) -> Delivery {
    let me = std::process::id() as i32;
    if id.pid <= 1 || id.pid == me {
        return Delivery::Gone;
    }
    if pidfd_available() {
        let pin = match PidFd::open(id.pid as u32) {
            Ok(pin) => pin,
            Err(PidFdError::PermissionDenied) => return Delivery::Denied,
            Err(_) => return Delivery::Gone,
        };
        if identity_present(id) != Some(true) {
            return Delivery::Gone;
        }
        return match pin.send_signal(signal) {
            Ok(()) => Delivery::Sent,
            Err(PidFdError::PermissionDenied) => Delivery::Denied,
            Err(_) => Delivery::Gone,
        };
    }
    if identity_present(id) != Some(true) {
        return Delivery::Gone;
    }
    // SAFETY: kill(2) on a positive PID other than 1 and this process.
    if unsafe { libc::kill(id.pid, signal) } == 0 {
        Delivery::Sent
    } else if io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
        Delivery::Denied
    } else {
        Delivery::Gone
    }
}

fn lock<'a, T>(mutex: &'a Mutex<T>, what: &str) -> MutexGuard<'a, T> {
    // The guarded data are plain vectors and options with no invariant a
    // panicking holder could break; refusing to kill a tree because another
    // thread panicked would leak it.
    mutex.lock().unwrap_or_else(|poisoned| {
        warn!(what, "recovering a poisoned session-containment lock");
        poisoned.into_inner()
    })
}

/// The boundary of one session, shared by its executions.
#[derive(Debug, Clone)]
enum Boundary {
    Cgroup { dir: PathBuf },
    ProcessGroup,
}

impl Boundary {
    /// The PIDs in the session cgroup, `None` when it cannot be read.
    fn cgroup_pids(dir: &Path) -> Option<Vec<i32>> {
        let text = fs::read_to_string(dir.join("cgroup.procs")).ok()?;
        text.lines().map(|line| line.trim().parse::<i32>().ok()).collect()
    }

    /// `cgroup.events`' `populated` flag; `None` when it cannot be read.
    fn cgroup_populated(dir: &Path) -> Option<bool> {
        let text = fs::read_to_string(dir.join("cgroup.events")).ok()?;
        text.lines().find_map(|line| match line.split_once(' ') {
            Some(("populated", value)) => Some(value.trim() != "0"),
            _ => None,
        })
    }
}

/// What one observation of an execution found.
struct Observation {
    /// Every member present, root included, with remembered ones that could
    /// not be read kept as present.
    members: Vec<Identity>,
    /// Whether the reading was complete enough to prove absence.
    complete: bool,
}

/// One execution: the root this controller spawned and every member seen.
#[derive(Debug)]
struct Execution {
    root: Identity,
    boundary: Boundary,
    /// The root's handle until it is reaped at confirmation.
    child: Mutex<Option<Child>>,
    /// The root's pidfd, when the kernel has them.
    root_pidfd: Option<PidFd>,
    /// Every member ever seen and not yet known to be gone.
    members: Mutex<Vec<Identity>>,
    root_exit: Mutex<Option<RootTermination>>,
    confirmed: AtomicBool,
    /// The root was started and is reaped by another owner in this process
    /// (the runner's PTY layer), not through [`Self::child`]; see
    /// [`SessionContainer::adopt_spawned_root`].
    reaped_elsewhere: bool,
}

impl Execution {
    /// The root's termination, read without reaping it.
    fn root_termination(&self) -> Option<RootTermination> {
        if let Some(done) = *lock(&self.root_exit, "root exit") {
            return Some(done);
        }
        if lock(&self.child, "child").is_none() && !self.reaped_elsewhere {
            // Reaped by confirmation; the status was recorded then.
            return *lock(&self.root_exit, "root exit");
        }
        // SAFETY: zeroed siginfo is a valid out-parameter for waitid(2).
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waitid(2) on our own unreaped child; WNOWAIT leaves it
        // waitable, so the PID stays reserved.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                self.root.pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        // SAFETY: reading the fields waitid filled.
        let (pid, status) = unsafe { (info.si_pid(), info.si_status()) };
        if rc != 0 || pid == 0 {
            // A root reaped by its other owner is no longer waitable here
            // (`ECHILD`); its status is whatever that owner recorded.
            return *lock(&self.root_exit, "root exit");
        }
        let termination = match info.si_code {
            libc::CLD_EXITED => RootTermination::Exited(status),
            libc::CLD_DUMPED => RootTermination::Signaled {
                signal: status,
                core_dumped: true,
            },
            _ => RootTermination::Signaled {
                signal: status,
                core_dumped: false,
            },
        };
        *lock(&self.root_exit, "root exit") = Some(termination);
        Some(termination)
    }

    /// Whether the root has ended: its status is known, or, for a root
    /// another owner reaps, its identity is gone from `/proc` (that owner
    /// reaped it before recording a status). A root whose `/proc` entry
    /// cannot be read has not ended as far as this controller can tell.
    fn root_ended(&self) -> bool {
        self.root_termination().is_some()
            || (self.reaped_elsewhere && identity_present(self.root) == Some(false))
    }

    /// Read the boundary and refresh the remembered members.
    fn observe(&self) -> Observation {
        let mut remembered = lock(&self.members, "members");
        let mut complete = true;
        let mut present: Vec<Identity> = Vec::new();
        for id in remembered.iter() {
            match identity_present(*id) {
                Some(true) => present.push(*id),
                Some(false) => {}
                None => {
                    complete = false;
                    present.push(*id);
                }
            }
        }
        let root_unreaped = lock(&self.child, "child").is_some();
        match &self.boundary {
            Boundary::Cgroup { dir } => match Boundary::cgroup_pids(dir) {
                Some(pids) => {
                    for pid in pids {
                        match read_stat(pid) {
                            StatRead::Entry(entry) => present.push(Identity {
                                pid,
                                start: entry.start,
                            }),
                            StatRead::Gone => {}
                            StatRead::Unreadable => complete = false,
                        }
                    }
                }
                None => complete = false,
            },
            Boundary::ProcessGroup => match list_processes() {
                Some(entries) => {
                    let found = discover(&entries, &present, self.root, root_unreaped);
                    present.extend(found);
                }
                None => complete = false,
            },
        }
        let mut seen = HashSet::new();
        present.retain(|id| seen.insert(*id));
        remembered.clear();
        remembered.extend(present.iter().copied());
        Observation {
            members: present,
            complete,
        }
    }

    /// Members other than the root.
    fn others(&self, observation: &Observation) -> Vec<Identity> {
        observation.members.iter().copied().filter(|id| *id != self.root).collect()
    }

    fn kill(&self) -> Result<(), ContainError> {
        if self.confirmed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut denied = Vec::new();
        // A failed `cgroup.kill` write is reported, but it never stops the
        // identity kills below: they reach every member the controller has
        // seen, and a kill that gives up on the first failure would leave
        // the tree running.
        let mut cgroup_kill_error: Option<ContainError> = None;
        for pass in 0..KILL_PASSES {
            let observation = self.observe();
            if let Boundary::Cgroup { dir } = &self.boundary {
                let kill_file = dir.join("cgroup.kill");
                if kill_file.exists() {
                    if let Err(error) = fs::write(&kill_file, "1") {
                        warn!(path = %kill_file.display(), %error, "cgroup.kill failed; killing members by identity");
                        cgroup_kill_error.get_or_insert_with(|| {
                            ContainError::IoError(format!(
                                "cannot write {}: {error}",
                                kill_file.display()
                            ))
                        });
                    }
                }
            }
            if !self.root_ended() {
                self.kill_root();
                if matches!(self.boundary, Boundary::ProcessGroup) {
                    // The unreaped root reserves its PID and so its group
                    // number: this reaches only the root's own group. The
                    // guard is held across the signal so a concurrent
                    // confirmation cannot reap the root (and free the group
                    // number for reuse) between the check and the kill. A
                    // root PID of 1 or less is never a group this
                    // controller made (`kill(-1)` would signal every
                    // process this user may signal).
                    let child = lock(&self.child, "child");
                    if child.is_some() && self.root.pid > 1 {
                        // SAFETY: killpg on a group whose leader is our
                        // unreaped child.
                        unsafe { libc::kill(-self.root.pid, libc::SIGKILL) };
                    }
                }
            }
            let others = self.others(&observation);
            for id in &others {
                if let Delivery::Denied = signal_identity(*id, libc::SIGKILL) {
                    denied.push(id.pid);
                }
            }
            if others.is_empty() && pass > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if !denied.is_empty() {
            return Err(ContainError::permission_denied(format!(
                "not permitted to SIGKILL session members {denied:?}"
            )));
        }
        cgroup_kill_error.map_or(Ok(()), Err)
    }

    fn kill_root(&self) {
        if let Some(pin) = &self.root_pidfd {
            let _ = pin.send_signal(libc::SIGKILL);
        } else if let Some(child) = lock(&self.child, "child").as_mut() {
            // An unreaped child cannot suffer PID reuse.
            let _ = child.kill();
        } else if self.reaped_elsewhere {
            // No pidfd and no handle: the root is reached by its identity,
            // like any other member.
            let _ = signal_identity(self.root, libc::SIGKILL);
        }
    }

    /// The boundary that proved this execution gone, once it is confirmed.
    fn absence_proof(&self) -> Option<AbsenceProof> {
        if !self.confirmed.load(Ordering::SeqCst) {
            return None;
        }
        Some(match self.boundary {
            Boundary::Cgroup { .. } => AbsenceProof::SessionCgroup,
            Boundary::ProcessGroup => AbsenceProof::ProcessGroup,
        })
    }

    /// One confirmation attempt; reaps the root when it succeeds.
    fn confirm_gone_now(&self) -> bool {
        if self.confirmed.load(Ordering::SeqCst) {
            return true;
        }
        if !self.root_ended() {
            return false;
        }
        // A root another owner reaps is a member until it is gone from
        // `/proc` (a zombie still is one, as for any other member).
        if self.reaped_elsewhere && identity_present(self.root) != Some(false) {
            return false;
        }
        let observation = self.observe();
        if !observation.complete || !self.others(&observation).is_empty() {
            return false;
        }
        if let Boundary::Cgroup { dir } = &self.boundary {
            match (Boundary::cgroup_pids(dir), Boundary::cgroup_populated(dir)) {
                (Some(pids), Some(false)) if pids.is_empty() => {}
                _ => return false,
            }
        }
        if let Some(mut child) = lock(&self.child, "child").take() {
            if let Err(error) = child.wait() {
                warn!(pid = self.root.pid, %error, "reaping a confirmed session root failed");
            }
        }
        lock(&self.members, "members").clear();
        self.confirmed.store(true, Ordering::SeqCst);
        true
    }
}

impl Drop for Execution {
    /// Reap a root that has already exited; kill nothing.
    fn drop(&mut self) {
        if self.root_termination().is_some() {
            let taken = lock(&self.child, "child").take();
            if let Some(mut child) = taken {
                let _ = child.wait();
            }
        }
    }
}

/// The process-group tier's discovery: the root's group (while its number is
/// reserved by the unreaped root) and the descendants of every present member.
///
/// A child is attributed to a parent only if it is no older than the parent,
/// and the parent is re-checked after the listing: the parent then held its
/// PID throughout, so the child's parent link named it and not a process that
/// recycled the PID.
fn discover(
    entries: &[ProcEntry],
    present: &[Identity],
    root: Identity,
    root_unreaped: bool,
) -> Vec<Identity> {
    let mut children: HashMap<i32, Vec<&ProcEntry>> = HashMap::new();
    for entry in entries {
        children.entry(entry.ppid).or_default().push(entry);
    }
    let mut members: HashSet<Identity> = present.iter().copied().collect();
    let mut found = Vec::new();
    if root_unreaped {
        for entry in entries.iter().filter(|entry| entry.pgid == root.pid) {
            let id = Identity {
                pid: entry.pid,
                start: entry.start,
            };
            if members.insert(id) {
                found.push(id);
            }
        }
    }
    let mut frontier: Vec<Identity> = members.iter().copied().collect();
    let mut parents_used = Vec::new();
    while let Some(parent) = frontier.pop() {
        for child in children.get(&parent.pid).into_iter().flatten() {
            if child.start < parent.start {
                continue;
            }
            let id = Identity {
                pid: child.pid,
                start: child.start,
            };
            if members.insert(id) {
                found.push(id);
                frontier.push(id);
                parents_used.push((parent, id));
            }
        }
    }
    let stale: HashSet<Identity> = parents_used
        .iter()
        .filter(|(parent, _)| identity_present(*parent) != Some(true))
        .map(|(_, child)| *child)
        .collect();
    found.retain(|id| !stale.contains(id));
    found
}

/// The containment boundary of one supervised session; see the
/// [module docs](self).
#[derive(Debug)]
pub struct SessionContainer {
    boundary: Boundary,
    label: String,
    serial: AtomicU64,
    /// The latest execution, kept until it is confirmed gone.
    previous: Mutex<Option<Arc<Execution>>>,
    memory_events: bool,
    kill_available: bool,
    freeze_available: bool,
}

/// A session name usable as a cgroup directory name.
fn valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name != "."
        && name != ".."
        && !name.starts_with("cgroup.")
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.@".contains(&byte))
}

impl SessionContainer {
    /// A session cgroup named `name` under the delegated cgroup `parent`.
    ///
    /// Creates `<parent>/<name>`. An existing directory is accepted only when
    /// it holds no process (a session cgroup whose executions were all
    /// confirmed gone); one that holds processes is refused, because they are
    /// not this container's. The memory controller is enabled for the
    /// session cgroup when the parent offers it and allows enabling it (a
    /// parent with processes of its own cannot: cgroup v2's "no internal
    /// processes" rule); without it the session cgroup has no
    /// `memory.events` and [`Self::memory_events_available`] says so.
    ///
    /// # Errors
    ///
    /// [`ContainError::NotSupported`] for a malformed name or a parent that
    /// is not a cgroup v2 directory, [`ContainError::PermissionDenied`] when
    /// the parent is not delegated to this user,
    /// [`ContainError::NotConfirmedGone`] for an occupied directory, and
    /// [`ContainError::NotSupported`] when `/proc` is not this process's own
    /// PID namespace's (identities could not be checked).
    pub fn with_cgroup(parent: &Path, name: &str) -> Result<Self, ContainError> {
        if !valid_session_name(name) {
            return Err(ContainError::not_supported(format!(
                "session cgroup name {name:?} is not a plain directory name"
            )));
        }
        require_own_proc()?;
        if !parent.join("cgroup.procs").is_file() {
            return Err(ContainError::not_supported(format!(
                "{} is not a cgroup v2 directory",
                parent.display()
            )));
        }
        enable_memory_controller(parent);
        let dir = parent.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match (
                    Boundary::cgroup_pids(&dir),
                    Boundary::cgroup_populated(&dir),
                ) {
                    (Some(pids), Some(false)) if pids.is_empty() => {}
                    (pids, _) => {
                        return Err(ContainError::NotConfirmedGone(format!(
                            "{} already holds processes {:?}",
                            dir.display(),
                            pids.unwrap_or_default()
                        )));
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return Err(ContainError::permission_denied(format!(
                    "cannot create {} (is {} delegated to this user?): {error}",
                    dir.display(),
                    parent.display()
                )));
            }
            Err(error) => {
                return Err(ContainError::IoError(format!(
                    "cannot create {}: {error}",
                    dir.display()
                )));
            }
        }
        let container = Self {
            memory_events: dir.join("memory.events").is_file(),
            kill_available: dir.join("cgroup.kill").exists(),
            freeze_available: dir.join("cgroup.freeze").exists(),
            label: format!("cgroup:{}", dir.display()),
            boundary: Boundary::Cgroup { dir },
            serial: AtomicU64::new(0),
            previous: Mutex::new(None),
        };
        debug!(container = %container.label, memory_events = container.memory_events, "created session cgroup");
        Ok(container)
    }

    /// A session contained by process groups and remembered identities only.
    ///
    /// # Errors
    ///
    /// [`ContainError::NotSupported`] when `/proc` is not this process's own
    /// PID namespace's.
    pub fn process_group_only(name: &str) -> Result<Self, ContainError> {
        require_own_proc()?;
        Ok(Self {
            boundary: Boundary::ProcessGroup,
            label: format!("pgrp:{name}"),
            serial: AtomicU64::new(0),
            previous: Mutex::new(None),
            memory_events: false,
            kill_available: false,
            freeze_available: false,
        })
    }

    /// Which boundary this session uses.
    #[must_use]
    pub fn kind(&self) -> SessionContainmentKind {
        match self.boundary {
            Boundary::Cgroup { .. } => SessionContainmentKind::Cgroup,
            Boundary::ProcessGroup => SessionContainmentKind::ProcessGroup,
        }
    }

    /// The session cgroup, for the cgroup tier.
    #[must_use]
    pub fn cgroup_dir(&self) -> Option<&Path> {
        match &self.boundary {
            Boundary::Cgroup { dir } => Some(dir),
            Boundary::ProcessGroup => None,
        }
    }

    /// Whether the session cgroup has a `memory.events` file (the memory
    /// controller is enabled for it), the precondition of cgroup OOM evidence.
    #[must_use]
    pub fn memory_events_available(&self) -> bool {
        self.memory_events
    }

    /// Freeze every process of the session cgroup, and return only once the
    /// kernel reports the cgroup frozen (`frozen 1` in its `cgroup.events`)
    /// within `timeout` (Agent Session Supervision §4, "Pausing and resuming
    /// a daemon-launched session", operator decision 2026-12-08). Nothing
    /// outside the session cgroup is touched: the freeze is the cgroup v2
    /// `cgroup.freeze` of this one directory, which the kernel applies to its
    /// descendants only
    /// (<https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files>).
    ///
    /// When the kernel does not confirm the freeze in time, the freeze is
    /// undone (`cgroup.freeze` back to `0`) before the error is returned, so
    /// a refused pause leaves the session running rather than half frozen.
    ///
    /// # Errors
    ///
    /// [`ContainError::FreezeNotSupported`] for the process-group tier and a
    /// cgroup without `cgroup.freeze` (a `SIGSTOP` sweep is not a freeze: it
    /// misses what forks meanwhile), [`ContainError::Timeout`] when the kernel
    /// did not report `frozen 1` in time, and the write or read error
    /// otherwise.
    pub fn freeze_session(&self, timeout: Duration) -> Result<(), ContainError> {
        let dir = self.freezable_dir()?;
        match super::cgroup::freeze::freeze_cgroup_with_timeout(dir, timeout) {
            Ok(()) => Ok(()),
            Err(error) => {
                // Undo a freeze the kernel did not confirm; a failure of the
                // undo is logged, the original error is what the caller acts on.
                if let Err(undo) = super::cgroup::freeze::thaw_cgroup_with_timeout(dir, timeout) {
                    warn!(container = %self.label, %error, %undo, "an unconfirmed freeze could not be undone");
                }
                Err(error)
            }
        }
    }

    /// Thaw the session cgroup, and return only once the kernel reports it
    /// thawed (`frozen 0` in its `cgroup.events`) within `timeout`. Thawing a
    /// cgroup that is not frozen succeeds at once.
    ///
    /// # Errors
    ///
    /// As [`Self::freeze_session`].
    pub fn thaw_session(&self, timeout: Duration) -> Result<(), ContainError> {
        let dir = self.freezable_dir()?;
        super::cgroup::freeze::thaw_cgroup_with_timeout(dir, timeout)
    }

    /// Whether the kernel reports the session cgroup frozen now.
    ///
    /// # Errors
    ///
    /// As [`Self::freeze_session`], without the timeout.
    pub fn session_frozen(&self) -> Result<bool, ContainError> {
        super::cgroup::freeze::is_frozen(self.freezable_dir()?)
    }

    /// The session cgroup, when it can be frozen.
    fn freezable_dir(&self) -> Result<&Path, ContainError> {
        match &self.boundary {
            Boundary::Cgroup { dir } if self.freeze_available => Ok(dir),
            _ => Err(ContainError::FreezeNotSupported),
        }
    }

    /// Confirm the previous execution gone and the boundary empty, or say
    /// what is still present. [`Self::spawn_owned`] checks this itself; a
    /// caller that must take a reading of the boundary that belongs to the
    /// next execution only (the OOM baseline of the session cgroup) calls it
    /// first, so nothing of the previous execution can change that reading.
    ///
    /// # Errors
    ///
    /// [`ContainError::NotConfirmedGone`] while a previous execution or a
    /// stranger is present.
    pub fn require_previous_gone(&self) -> Result<(), ContainError> {
        let previous = lock(&self.previous, "previous").clone();
        if let Some(previous) = previous {
            if !previous.confirm_gone_now() {
                return Err(ContainError::NotConfirmedGone(format!(
                    "execution rooted at pid {} of {} still has members {:?}",
                    previous.root.pid,
                    self.label,
                    lock(&previous.members, "members").iter().map(|id| id.pid).collect::<Vec<_>>()
                )));
            }
        }
        if let Boundary::Cgroup { dir } = &self.boundary {
            match (Boundary::cgroup_pids(dir), Boundary::cgroup_populated(dir)) {
                (Some(pids), Some(false)) if pids.is_empty() => {}
                (pids, _) => {
                    return Err(ContainError::NotConfirmedGone(format!(
                        "{} holds processes {:?}",
                        dir.display(),
                        pids.unwrap_or_default()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Start an execution from an owned command, keeping its stdio and any
    /// other configuration ([`ProcessContainer::spawn`] can only rebuild a
    /// borrowed command; see `command_rebuild`). Refused until the previous
    /// execution of this session is confirmed gone.
    ///
    /// # Errors
    ///
    /// [`ContainError::NotConfirmedGone`] while a previous execution or a
    /// stranger is present, [`ContainError::SpawnFailed`] when the process
    /// cannot be started or cannot join the session cgroup.
    pub fn spawn_owned(&self, mut cmd: Command) -> Result<SessionContainedProcess, ContainError> {
        self.require_previous_gone()?;
        cmd.process_group(0);
        let procs = match &self.boundary {
            Boundary::Cgroup { dir } => {
                let path = dir.join("cgroup.procs");
                Some(
                    fs::OpenOptions::new().write(true).open(&path).map_err(|error| {
                        ContainError::permission_denied(format!(
                            "cannot open {}: {error}",
                            path.display()
                        ))
                    })?,
                )
            }
            Boundary::ProcessGroup => None,
        };
        if let Some(procs) = &procs {
            let fd = procs.as_raw_fd();
            // SAFETY: runs in the forked child before exec and calls only
            // write(2), which is async-signal-safe. Writing "0" moves the
            // writing process (cgroup v2 `cgroup.procs`), so nothing
            // allocates or formats a PID here.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::write(fd, b"0".as_ptr().cast(), 1) == 1 {
                        Ok(())
                    } else {
                        Err(io::Error::last_os_error())
                    }
                });
            }
        }
        let child = cmd.spawn().map_err(|error| {
            ContainError::spawn_failed(format!(
                "cannot start {:?} in {}: {error}",
                cmd.get_program(),
                self.label
            ))
        })?;
        drop(procs);
        let pid = child.id() as i32;
        // The child is unreaped, so its PID and start time are its own even
        // if it has already exited.
        let start = match read_stat(pid) {
            StatRead::Entry(entry) => entry.start,
            _ => {
                return Err(ContainError::spawn_failed(format!(
                    "cannot read the start time of the new root {pid}"
                )));
            }
        };
        let root = Identity { pid, start };
        let execution = Arc::new(Execution {
            root,
            boundary: self.boundary.clone(),
            root_pidfd: if pidfd_available() {
                PidFd::open(pid as u32).ok()
            } else {
                None
            },
            child: Mutex::new(Some(child)),
            members: Mutex::new(vec![root]),
            root_exit: Mutex::new(None),
            confirmed: AtomicBool::new(false),
            reaped_elsewhere: false,
        });
        *lock(&self.previous, "previous") = Some(Arc::clone(&execution));
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let id = ContainerId::new(format!(
            "linux-session:{}:{}@{}#{serial}",
            self.label, root.pid, root.start
        ));
        debug!(container = %id.as_str(), "started a session execution");
        Ok(SessionContainedProcess {
            id,
            execution,
            freeze_available: self.freeze_available,
        })
    }

    /// The `cgroup.procs` file a root started by another spawner writes `0`
    /// to before it executes anything, to be born into the session cgroup
    /// ([`crate::session_join`]). `None` for the process-group tier.
    #[must_use]
    pub fn join_target(&self) -> Option<PathBuf> {
        self.cgroup_dir().map(|dir| dir.join("cgroup.procs"))
    }

    /// Take over, as this session's next execution, a root that another
    /// spawner in this process started and will reap itself (the runner's
    /// PTY layer, which cannot take a `pre_exec` hook). The root joins the
    /// session cgroup itself before it executes anything
    /// ([`Self::join_target`], [`crate::session_join`]);
    /// [`SessionContainedProcess::wait_joined`] says when it has.
    ///
    /// Call [`Self::require_previous_gone`] *before* starting the root: this
    /// checks only that the previous execution was confirmed gone, since the
    /// new root may already be in the session cgroup. Call this at once
    /// after the spawn, while the spawner has not reaped the root, so the
    /// identity read is the root's.
    ///
    /// Only the cgroup tier: the process-group tier relies on the root
    /// staying unreaped until the confirmation (its PID reserves the group
    /// number `killpg` uses), which a root reaped by another owner does not.
    ///
    /// # Errors
    ///
    /// [`ContainError::NotSupported`] for the process-group tier,
    /// [`ContainError::NotConfirmedGone`] when the previous execution was not
    /// confirmed gone, [`ContainError::SpawnFailed`] when the root's identity
    /// cannot be read.
    pub fn adopt_spawned_root(&self, pid: u32) -> Result<SessionContainedProcess, ContainError> {
        if matches!(self.boundary, Boundary::ProcessGroup) {
            return Err(ContainError::not_supported(
                "a root reaped by another owner needs the session cgroup tier",
            ));
        }
        let pid = i32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or_else(|| ContainError::spawn_failed(format!("{pid} is not a root pid")))?;
        if let Some(previous) = lock(&self.previous, "previous").clone() {
            if !previous.confirmed.load(Ordering::SeqCst) {
                return Err(ContainError::NotConfirmedGone(format!(
                    "execution rooted at pid {} of {} was not confirmed gone",
                    previous.root.pid, self.label
                )));
            }
        }
        let start = match read_stat(pid) {
            StatRead::Entry(entry) => entry.start,
            _ => {
                return Err(ContainError::spawn_failed(format!(
                    "cannot read the start time of the adopted root {pid}"
                )));
            }
        };
        let root = Identity { pid, start };
        let execution = Arc::new(Execution {
            root,
            boundary: self.boundary.clone(),
            root_pidfd: if pidfd_available() {
                PidFd::open(pid as u32).ok()
            } else {
                None
            },
            child: Mutex::new(None),
            members: Mutex::new(vec![root]),
            root_exit: Mutex::new(None),
            confirmed: AtomicBool::new(false),
            reaped_elsewhere: true,
        });
        // The pidfd is checked against the identity read above: a pidfd
        // opened after the root was reaped and its PID reused would pin
        // another process.
        if execution.root_pidfd.is_some() && identity_present(root) != Some(true) {
            return Err(ContainError::spawn_failed(format!(
                "the adopted root {pid} ended before it could be pinned"
            )));
        }
        *lock(&self.previous, "previous") = Some(Arc::clone(&execution));
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let id = ContainerId::new(format!(
            "linux-session:{}:{}@{}#{serial}",
            self.label, root.pid, root.start
        ));
        debug!(container = %id.as_str(), "adopted a session execution started elsewhere");
        Ok(SessionContainedProcess {
            id,
            execution,
            freeze_available: self.freeze_available,
        })
    }

    /// The session cgroup at `dir`, which another process created: the
    /// runner of a session whose supervisor lost its memory and knows the
    /// execution only from the runner's manifest (Agent Session Supervision
    /// §4 steps 3 and 6, §9.2). It is for fencing that execution
    /// ([`Self::adopt_recorded_root`]); unlike [`Self::with_cgroup`] it
    /// creates nothing and accepts an occupied cgroup, since its members are
    /// what the fence is for.
    ///
    /// `dir` comes from a file, so it is checked before anything can be
    /// signalled through it: an absolute path under the cgroup v2 mount with
    /// no `.` or `..` component, a plain session name as its last component
    /// (as [`Self::with_cgroup`] requires), a cgroup v2 directory, and
    /// neither this process's own cgroup nor one of its ancestors
    /// (`cgroup.kill` there would kill this process and everything beside
    /// it).
    ///
    /// # Errors
    ///
    /// [`ContainError::ContainerNotFound`] when `dir` does not exist,
    /// [`ContainError::IoError`] when that cannot be told or `dir` cannot be
    /// resolved, [`ContainError::NotSupported`] for a path that fails the
    /// checks above (including one that is not its own canonical form, or
    /// when this process's own cgroup cannot be read to rule it out) or when
    /// `/proc` is not this process's own PID namespace's.
    pub fn reattach_cgroup(dir: &Path) -> Result<Self, ContainError> {
        validate_recorded_cgroup(dir)?;
        require_own_proc()?;
        match dir.try_exists() {
            Ok(true) => {}
            Ok(false) => return Err(ContainError::not_found(dir.display().to_string())),
            Err(error) => {
                return Err(ContainError::IoError(format!(
                    "cannot tell whether {} exists: {error}",
                    dir.display()
                )));
            }
        }
        // cgroupfs has no symlinks, so the recorded path must be its own
        // canonical form: nothing on it may redirect a kill elsewhere.
        match fs::canonicalize(dir) {
            Ok(canonical) if canonical == dir => {}
            Ok(canonical) => {
                return Err(ContainError::not_supported(format!(
                    "{} resolves to {}; a recorded session cgroup is not followed through a link",
                    dir.display(),
                    canonical.display()
                )));
            }
            Err(error) => {
                return Err(ContainError::IoError(format!(
                    "cannot resolve {}: {error}",
                    dir.display()
                )));
            }
        }
        if !dir.join("cgroup.procs").is_file() {
            return Err(ContainError::not_supported(format!(
                "{} is not a cgroup v2 directory",
                dir.display()
            )));
        }
        let container = Self {
            memory_events: dir.join("memory.events").is_file(),
            kill_available: dir.join("cgroup.kill").exists(),
            freeze_available: dir.join("cgroup.freeze").exists(),
            label: format!("cgroup:{}", dir.display()),
            boundary: Boundary::Cgroup {
                dir: dir.to_path_buf(),
            },
            serial: AtomicU64::new(0),
            previous: Mutex::new(None),
        };
        debug!(container = %container.label, "reattached a recorded session cgroup");
        Ok(container)
    }

    /// Take over, for a fence, the execution a runner recorded in its
    /// manifest: its root's PID and start time (`root_start_ticks`, `proc(5)`
    /// field 22). This process neither started nor reaps the root. Use it on
    /// a container from [`Self::reattach_cgroup`]; then
    /// [`ContainedProcess::kill`] and [`ContainedProcess::wait_empty`] stop
    /// and confirm the exact tree as for any other execution.
    ///
    /// The recorded identity is used as recorded, never re-read: a process
    /// that now holds the PID with another start time is not the root, is
    /// never signalled, and the root counts as gone. A root that is present
    /// under its identity must be in the session cgroup; one that is not
    /// (it never joined, or moved out) is refused, because its descendants
    /// are outside the boundary this controller reads and so a confirmation
    /// could not cover them (Agent Session Supervision §12.1: replacement is
    /// blocked when control over the old execution cannot be established).
    ///
    /// # Errors
    ///
    /// [`ContainError::NotSupported`] for the process-group tier and for a
    /// root present outside the session cgroup,
    /// [`ContainError::NotConfirmedGone`] when an execution this container
    /// already holds is not confirmed gone, [`ContainError::IoError`] when
    /// the root's `/proc` entry cannot be read, and
    /// [`ContainError::SpawnFailed`] for a PID that cannot be a root.
    pub fn adopt_recorded_root(
        &self,
        pid: u32,
        root_start_ticks: u64,
    ) -> Result<SessionContainedProcess, ContainError> {
        let Boundary::Cgroup { dir } = &self.boundary else {
            return Err(ContainError::not_supported(
                "a recorded execution is fenced through its session cgroup",
            ));
        };
        let me = std::process::id() as i32;
        let pid = i32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 1 && *pid != me)
            .ok_or_else(|| ContainError::spawn_failed(format!("{pid} is not a root pid")))?;
        if let Some(previous) = lock(&self.previous, "previous").clone() {
            if !previous.confirmed.load(Ordering::SeqCst) {
                return Err(ContainError::NotConfirmedGone(format!(
                    "execution rooted at pid {} of {} was not confirmed gone",
                    previous.root.pid, self.label
                )));
            }
        }
        let root = Identity {
            pid,
            start: root_start_ticks,
        };
        // Pin first, then compare, so the process checked is the process a
        // later signal reaches (as `signal_identity` does).
        let pin = if pidfd_available() {
            PidFd::open(pid as u32).ok()
        } else {
            None
        };
        let root_pidfd = match recorded_root_in(dir, root) {
            RecordedRoot::InSessionCgroup => pin,
            RecordedRoot::Gone => None,
            RecordedRoot::OutsideSessionCgroup => {
                return Err(ContainError::not_supported(format!(
                    "the recorded root {pid} is running outside {}; its tree is out of this \
                     boundary's reach",
                    dir.display()
                )));
            }
            RecordedRoot::Unreadable => {
                return Err(ContainError::IoError(format!(
                    "cannot read /proc/{pid} to tell whether it is the recorded root"
                )));
            }
        };
        let execution = Arc::new(Execution {
            root,
            boundary: self.boundary.clone(),
            root_pidfd,
            child: Mutex::new(None),
            members: Mutex::new(vec![root]),
            root_exit: Mutex::new(None),
            confirmed: AtomicBool::new(false),
            reaped_elsewhere: true,
        });
        *lock(&self.previous, "previous") = Some(Arc::clone(&execution));
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let id = ContainerId::new(format!(
            "linux-session:{}:{}@{}#{serial}",
            self.label, root.pid, root.start
        ));
        debug!(container = %id.as_str(), "adopted a recorded session execution for a fence");
        Ok(SessionContainedProcess {
            id,
            execution,
            freeze_available: self.freeze_available,
        })
    }

    /// Remove the session cgroup once the last execution is confirmed gone.
    /// The process-group tier has nothing to remove.
    ///
    /// # Errors
    ///
    /// [`ContainError::NotConfirmedGone`] while an execution is present, or
    /// the `rmdir` error.
    pub fn remove(&self) -> Result<(), ContainError> {
        self.require_previous_gone()?;
        if let Boundary::Cgroup { dir } = &self.boundary {
            match fs::remove_dir(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(ContainError::IoError(format!(
                        "cannot remove {}: {error}",
                        dir.display()
                    )));
                }
            }
        }
        Ok(())
    }
}

/// What [`remove_recorded_cgroup_if_empty`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedCgroupRemoval {
    /// The cgroup held no process and was removed.
    Removed,
    /// There was no cgroup at the path.
    Absent,
}

/// Whether the cgroup a runner recorded holds any process, in it or in a
/// cgroup below it (`cgroup.procs` and `cgroup.events`' `populated`). `dir`
/// comes from a file and is checked as [`SessionContainer::reattach_cgroup`]
/// checks it; `Ok(None)` when there is no cgroup at `dir`.
///
/// # Errors
///
/// [`ContainError::NotSupported`] for a path that fails the checks,
/// [`ContainError::IoError`] when the cgroup cannot be read: its occupancy is
/// then unknown, never taken as empty.
pub fn recorded_cgroup_holds_processes(dir: &Path) -> Result<Option<bool>, ContainError> {
    validate_recorded_cgroup(dir)?;
    match dir.try_exists() {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(error) => {
            return Err(ContainError::IoError(format!(
                "cannot tell whether {} exists: {error}",
                dir.display()
            )));
        }
    }
    match (Boundary::cgroup_pids(dir), Boundary::cgroup_populated(dir)) {
        (Some(pids), Some(populated)) => Ok(Some(populated || !pids.is_empty())),
        _ => Err(ContainError::IoError(format!(
            "cannot read the occupancy of {}",
            dir.display()
        ))),
    }
}

/// Remove the cgroup a runner recorded, only when it holds no process (Agent
/// Session Supervision §3.4 rule 4: rehydration removes the empty cgroups of
/// an execution it classified as ended). `dir` is checked as
/// [`SessionContainer::reattach_cgroup`] checks it, including that it is its
/// own canonical form, so nothing removed is reached through a link, a unit,
/// a slice, or this process's own cgroup or an ancestor of it.
///
/// The emptiness read here is advisory: the kernel's `rmdir(2)` of a cgroup
/// is the decision, and it refuses (`EBUSY`) a cgroup that has a process or
/// a child cgroup at that moment, so a process that joins between the read
/// and the removal keeps the cgroup.
///
/// # Errors
///
/// [`ContainError::NotConfirmedGone`] when the cgroup holds a process or a
/// child cgroup, [`ContainError::NotSupported`] for a path that fails the
/// checks, [`ContainError::IoError`] when it cannot be read or removed.
pub fn remove_recorded_cgroup_if_empty(dir: &Path) -> Result<RecordedCgroupRemoval, ContainError> {
    if recorded_cgroup_holds_processes(dir)?.is_none() {
        return Ok(RecordedCgroupRemoval::Absent);
    }
    match fs::canonicalize(dir) {
        Ok(canonical) if canonical == dir => {}
        Ok(canonical) => {
            return Err(ContainError::not_supported(format!(
                "{} resolves to {}; a recorded cgroup is not followed through a link",
                dir.display(),
                canonical.display()
            )));
        }
        Err(error) => {
            return Err(ContainError::IoError(format!(
                "cannot resolve {}: {error}",
                dir.display()
            )));
        }
    }
    if recorded_cgroup_holds_processes(dir)? == Some(true) {
        return Err(ContainError::NotConfirmedGone(format!(
            "{} holds processes",
            dir.display()
        )));
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(RecordedCgroupRemoval::Removed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(RecordedCgroupRemoval::Absent),
        Err(error) if error.raw_os_error() == Some(libc::EBUSY) => {
            Err(ContainError::NotConfirmedGone(format!(
                "{} is in use (a process or a child cgroup): {error}",
                dir.display()
            )))
        }
        Err(error) => Err(ContainError::IoError(format!(
            "cannot remove {}: {error}",
            dir.display()
        ))),
    }
}

/// Where a recorded root is now, read by its recorded identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedRoot {
    /// The process with the recorded PID and start time is a member of the
    /// session cgroup.
    InSessionCgroup,
    /// It is present under its identity but not in the session cgroup.
    OutsideSessionCgroup,
    /// No process has the recorded identity (none has the PID, or the one
    /// that has it has another start time).
    Gone,
    /// Its `/proc` entry cannot be read, so it cannot be told.
    Unreadable,
}

/// What one reading of a recorded execution found
/// ([`read_recorded_execution`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedExecutionReading {
    /// The recorded root.
    pub root: RecordedRoot,
    /// Whether the session cgroup still exists. A cgroup v2 directory cannot
    /// be removed while it holds a process, so a missing one holds none.
    pub cgroup_exists: bool,
    /// The PIDs in the session cgroup's `cgroup.procs`; `None` when it
    /// exists but cannot be read.
    pub members: Option<Vec<u32>>,
    /// The session cgroup's `populated` flag (descendant cgroups included);
    /// `None` when it exists but cannot be read.
    pub populated: Option<bool>,
}

/// Read, without signalling anything, the execution a runner recorded: its
/// root by its recorded identity and the session cgroup `dir` (Agent Session
/// Supervision §4 step 3, "validate process start time, boot identity …
/// containment"). The boot is the caller's to compare: start times count
/// from the boot.
///
/// # Errors
///
/// [`ContainError::NotSupported`] for a `dir` [`SessionContainer::reattach_cgroup`]
/// would refuse, or a `/proc` of another PID namespace;
/// [`ContainError::IoError`] when whether `dir` exists cannot be told.
pub fn read_recorded_execution(
    dir: &Path,
    root_pid: u32,
    root_start_ticks: u64,
) -> Result<RecordedExecutionReading, ContainError> {
    validate_recorded_cgroup(dir)?;
    require_own_proc()?;
    let root = match i32::try_from(root_pid) {
        Ok(pid) if pid > 1 => recorded_root_in(
            dir,
            Identity {
                pid,
                start: root_start_ticks,
            },
        ),
        _ => RecordedRoot::Gone,
    };
    // Only a definite "not found" reads as removed; a cgroup that cannot be
    // stat'ed is not assumed empty.
    let cgroup_exists = dir.try_exists().map_err(|error| {
        ContainError::IoError(format!(
            "cannot tell whether {} exists: {error}",
            dir.display()
        ))
    })?;
    let (members, populated) = if cgroup_exists {
        (
            Boundary::cgroup_pids(dir)
                .map(|pids| pids.into_iter().filter_map(|pid| u32::try_from(pid).ok()).collect()),
            Boundary::cgroup_populated(dir),
        )
    } else {
        (Some(Vec::new()), Some(false))
    };
    Ok(RecordedExecutionReading {
        root,
        cgroup_exists,
        members,
        populated,
    })
}

/// Where the process with identity `root` is, against the session cgroup
/// `dir`. The membership is read between two identity checks, so the
/// reading is the root's.
fn recorded_root_in(dir: &Path, root: Identity) -> RecordedRoot {
    match identity_present(root) {
        Some(false) => return RecordedRoot::Gone,
        None => return RecordedRoot::Unreadable,
        Some(true) => {}
    }
    let Some(wanted) = cgroup_relative_path(dir) else {
        return RecordedRoot::OutsideSessionCgroup;
    };
    let inside = match fs::read_to_string(format!("/proc/{}/cgroup", root.pid)) {
        Ok(text) => text.lines().any(|line| line.strip_prefix("0::") == Some(&wanted)),
        Err(error) => match error.raw_os_error() {
            Some(libc::ENOENT) | Some(libc::ESRCH) => return RecordedRoot::Gone,
            _ => return RecordedRoot::Unreadable,
        },
    };
    match identity_present(root) {
        Some(true) if inside => RecordedRoot::InSessionCgroup,
        Some(true) => RecordedRoot::OutsideSessionCgroup,
        Some(false) => RecordedRoot::Gone,
        None => RecordedRoot::Unreadable,
    }
}

/// The checks [`SessionContainer::reattach_cgroup`] makes of a recorded
/// session cgroup path before anything is read or signalled through it.
fn validate_recorded_cgroup(dir: &Path) -> Result<(), ContainError> {
    use std::path::Component;
    let refuse = |why: &str| {
        Err(ContainError::not_supported(format!(
            "{} is not a recorded session cgroup: {why}",
            dir.display()
        )))
    };
    let Ok(relative) = dir.strip_prefix(CGROUP_ROOT) else {
        return refuse("not under the cgroup v2 mount");
    };
    if !dir.is_absolute() || relative.components().any(|c| !matches!(c, Component::Normal(_))) {
        return refuse("not a normalized absolute path");
    }
    let name_ok = dir.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
        // A session cgroup is never a systemd unit or slice: `cgroup.kill`
        // on one would reach a whole service.
        valid_session_name(name)
            && ![".service", ".scope", ".slice"].iter().any(|unit| name.ends_with(unit))
    });
    if !name_ok {
        return refuse("its last component is not a plain session name");
    }
    // Fail closed: when this process's own cgroup cannot be read, nothing
    // shows that `dir` does not contain it.
    let Some(own) = super::cgroup::own_cgroup_dir() else {
        return refuse("this process's own cgroup cannot be read to rule it out");
    };
    if own.starts_with(dir) {
        return refuse("it is this process's own cgroup or one of its ancestors");
    }
    Ok(())
}

/// Refuse when `/proc` describes another PID namespace (`walk::proc_is_own`):
/// identities read there would not name the processes signalled.
fn require_own_proc() -> Result<(), ContainError> {
    if walk::proc_is_own() {
        Ok(())
    } else {
        Err(ContainError::not_supported(
            "/proc is not this process's PID namespace's; identities cannot be checked",
        ))
    }
}

/// Enable the memory controller for `parent`'s children when it offers one
/// and the write is allowed. Best effort: a refusal only means the session
/// cgroup has no `memory.events`.
fn enable_memory_controller(parent: &Path) {
    let offers = fs::read_to_string(parent.join("cgroup.controllers"))
        .is_ok_and(|text| text.split_whitespace().any(|name| name == "memory"));
    let enabled = fs::read_to_string(parent.join("cgroup.subtree_control"))
        .is_ok_and(|text| text.split_whitespace().any(|name| name == "memory"));
    if offers && !enabled {
        if let Err(error) = fs::write(parent.join("cgroup.subtree_control"), "+memory") {
            debug!(parent = %parent.display(), %error, "cannot enable the memory controller");
        }
    }
}

impl ProcessContainer for SessionContainer {
    /// Rebuilds `cmd` (program, arguments, cwd, environment changes; stdio
    /// is inherited) and calls [`SessionContainer::spawn_owned`].
    fn spawn(&self, cmd: &Command) -> Result<Box<dyn ContainedProcess>, ContainError> {
        Ok(Box::new(self.spawn_owned(rebuild_command(cmd))?))
    }

    fn tier(&self) -> ContainmentTier {
        match self.boundary {
            Boundary::Cgroup { .. } if self.kill_available && self.freeze_available => {
                ContainmentTier::FullContainment
            }
            Boundary::Cgroup { .. } => ContainmentTier::PartialContainment,
            Boundary::ProcessGroup => ContainmentTier::ProcessGroupOnly,
        }
    }
}

/// One execution of a session; see the [module docs](super::session).
#[derive(Debug)]
pub struct SessionContainedProcess {
    id: ContainerId,
    execution: Arc<Execution>,
    freeze_available: bool,
}

impl SessionContainedProcess {
    /// The root's PID.
    #[must_use]
    pub fn root_pid(&self) -> u32 {
        self.execution.root.pid as u32
    }

    /// The root's start time in clock ticks since boot (`proc(5)` field 22),
    /// its birth identity.
    #[must_use]
    pub fn root_start_time(&self) -> u64 {
        self.execution.root.start
    }

    /// The session cgroup of the cgroup tier.
    #[must_use]
    pub fn cgroup_dir(&self) -> Option<&Path> {
        match &self.execution.boundary {
            Boundary::Cgroup { dir } => Some(dir),
            Boundary::ProcessGroup => None,
        }
    }

    /// How the root ended, once it has; the root stays unreaped until the
    /// execution is confirmed gone.
    #[must_use]
    pub fn root_termination(&self) -> Option<RootTermination> {
        self.execution.root_termination()
    }

    /// Wait up to `timeout` for the root to end.
    #[must_use]
    pub fn wait_root(&self, timeout: Duration) -> Option<RootTermination> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(done) = self.root_termination() {
                return Some(done);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Record how the root ended, as its other owner observed it, for a root
    /// taken over by [`SessionContainer::adopt_spawned_root`]. A status this
    /// controller read itself is kept.
    pub fn record_root_termination(&self, termination: RootTermination) {
        let mut recorded = lock(&self.execution.root_exit, "root exit");
        if recorded.is_none() {
            *recorded = Some(termination);
        }
    }

    /// Wait up to `timeout` for the root to be a member of the session
    /// cgroup (`/proc/<pid>/cgroup` names it). `Ok(false)` when the root
    /// ended, or the time ran out, without that being seen. Always `Ok(true)`
    /// for a root this container spawned itself: it joined before `exec`.
    ///
    /// # Errors
    ///
    /// [`ContainError::NotSupported`] for the process-group tier.
    pub fn wait_joined(&self, timeout: Duration) -> Result<bool, ContainError> {
        let Boundary::Cgroup { dir } = &self.execution.boundary else {
            return Err(ContainError::not_supported(
                "the process-group tier has no cgroup to join",
            ));
        };
        if !self.execution.reaped_elsewhere {
            return Ok(true);
        }
        let Some(wanted) = cgroup_relative_path(dir) else {
            return Ok(false);
        };
        let root = self.execution.root;
        let deadline = Instant::now() + timeout;
        loop {
            if identity_present(root) != Some(true) {
                return Ok(false);
            }
            let joined =
                fs::read_to_string(format!("/proc/{}/cgroup", root.pid)).is_ok_and(|text| {
                    text.lines().any(|line| line.strip_prefix("0::") == Some(&wanted))
                });
            if joined {
                // Re-check the identity: the reading must be the root's.
                return Ok(identity_present(root) == Some(true));
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Whether [`ContainedProcess::wait_empty`] has confirmed this execution
    /// gone.
    #[must_use]
    pub fn confirmed_gone(&self) -> bool {
        self.execution.confirmed.load(Ordering::SeqCst)
    }

    /// The boundary that proved this execution gone; `None` until
    /// [`ContainedProcess::wait_empty`] has confirmed it (module docs, "What
    /// 'confirmed gone' means here").
    #[must_use]
    pub fn absence_proof(&self) -> Option<AbsenceProof> {
        self.execution.absence_proof()
    }
}

impl ContainedProcess for SessionContainedProcess {
    fn id(&self) -> ContainerId {
        self.id.clone()
    }

    /// Every member present now. Observing also remembers new members, so a
    /// descendant seen once stays reachable after it leaves the root's tree.
    fn list_pids(&self) -> Result<Vec<u32>, ContainError> {
        Ok(self.execution.observe().members.iter().map(|id| id.pid as u32).collect())
    }

    /// The cgroup freezer (`cgroup.freeze`, Linux 5.2) in the cgroup tier;
    /// [`ContainError::FreezeNotSupported`] otherwise, for the reason the
    /// macOS container gives: a `SIGSTOP` sweep cannot freeze atomically.
    fn freeze(&self) -> Result<(), ContainError> {
        match &self.execution.boundary {
            Boundary::Cgroup { dir } if self.freeze_available => freeze_cgroup(dir),
            _ => Err(ContainError::FreezeNotSupported),
        }
    }

    fn thaw(&self) -> Result<(), ContainError> {
        match &self.execution.boundary {
            Boundary::Cgroup { dir } if self.freeze_available => thaw_cgroup(dir),
            _ => Err(ContainError::FreezeNotSupported),
        }
    }

    /// `SIGKILL` the execution: `cgroup.kill` in the cgroup tier, the
    /// root's process group otherwise, and every remembered member by
    /// identity in both. Nothing is frozen first. Returns once the signals
    /// are delivered; [`ContainedProcess::wait_empty`] confirms.
    fn kill(&self) -> Result<(), ContainError> {
        self.execution.kill()
    }

    /// `true` once the exact tree is confirmed gone (module docs, "What
    /// 'confirmed gone' means here"); the root is reaped then.
    fn wait_empty(&self, timeout: Duration) -> Result<bool, ContainError> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.execution.confirm_gone_now() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

/// The relative cgroup v2 path of `dir` (`/user.slice/…`), as the kernel
/// names cgroups in its log (`task_memcg=`), or `None` outside the mount.
#[must_use]
pub fn cgroup_relative_path(dir: &Path) -> Option<String> {
    let relative = dir.strip_prefix(CGROUP_ROOT).ok()?;
    Some(format!("/{}", relative.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command name with spaces and a closing parenthesis must not shift
    /// the fields `parse_stat` reads.
    #[test]
    fn stat_fields_are_counted_after_the_last_parenthesis() {
        let line =
            "4242 (we ird) name) S 7 4242 4242 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 0 0";
        let entry = parse_stat(line).expect("parses");
        assert_eq!(
            (entry.pid, entry.ppid, entry.pgid, entry.start),
            (4242, 7, 4242, 987654)
        );
        assert!(parse_stat("garbage").is_none());
    }

    #[test]
    fn session_names_are_plain_directory_names() {
        assert!(valid_session_name("ah-session-1.e2"));
        for bad in ["", ".", "..", "a/b", "cgroup.procs", "a b"] {
            assert!(!valid_session_name(bad), "{bad:?}");
        }
    }

    /// A recorded session cgroup path comes from a file, so nothing is read
    /// or signalled through one that is not under the cgroup mount, not
    /// normalized, names a unit or a slice, or contains this process.
    #[test]
    fn a_recorded_session_cgroup_path_is_checked_before_use() {
        let base = "/sys/fs/cgroup/user.slice/user-1.slice/user@1.service/app.slice";
        assert!(
            validate_recorded_cgroup(Path::new(&format!("{base}/ah-runner-s-1/session"))).is_ok()
        );
        for bad in [
            "/tmp/session".to_string(),
            "relative/session".to_string(),
            "/sys/fs/cgroup".to_string(),
            format!("{base}/ah-runner-s-1/../session"),
            format!("{base}/ah-daemon.service"),
            format!("{base}/run-x.scope"),
            "/sys/fs/cgroup/user.slice".to_string(),
            format!("{base}/ah-runner-s-1/cgroup.procs"),
        ] {
            assert!(
                validate_recorded_cgroup(Path::new(&bad)).is_err(),
                "{bad} accepted"
            );
        }
        if let Some(own) = super::super::cgroup::own_cgroup_dir() {
            // This process's own cgroup and its ancestors are refused even
            // when their names would pass.
            let mut current = Some(own.as_path());
            while let Some(dir) = current {
                if dir == Path::new(CGROUP_ROOT) {
                    break;
                }
                assert!(
                    validate_recorded_cgroup(dir).is_err(),
                    "{} contains this process and was accepted",
                    dir.display()
                );
                current = dir.parent();
            }
        }
    }

    /// The libtest name of [`kill_falls_through_when_cgroup_kill_fails`],
    /// which re-executes itself isolated.
    const FALL_THROUGH: &str = "linux::session::tests::kill_falls_through_when_cgroup_kill_fails";

    /// P1 review (a): a failed `cgroup.kill` write is reported, and the
    /// identity kills still run. The boundary is a scratch directory whose
    /// `cgroup.kill` is a directory (the write fails with `EISDIR`) and
    /// whose `cgroup.procs` lists a member; no cgroup is involved, and the
    /// processes are this test's own children, in a delegated scope and a
    /// PID namespace of their own (`contract::linux::isolated`).
    #[test]
    fn kill_falls_through_when_cgroup_kill_fails() {
        use crate::contract::TestLog;
        use crate::contract::linux::{Isolation, isolated};
        if isolated(FALL_THROUGH, Isolation::DelegatedScopeAndPidNamespace).is_none() {
            return;
        }
        let mut log = TestLog::new("kill_falls_through_when_cgroup_kill_fails").expect("log");
        let scratch = tempfile::tempdir().expect("scratch");
        fs::create_dir(scratch.path().join("cgroup.kill")).expect("cgroup.kill as a directory");
        let root = Command::new("sleep").arg("600").spawn().expect("root");
        let mut member = Command::new("sleep").arg("600").spawn().expect("member");
        fs::write(
            scratch.path().join("cgroup.procs"),
            format!("{}\n", member.id()),
        )
        .expect("cgroup.procs");
        let root_pid = root.id() as i32;
        let start = match read_stat(root_pid) {
            StatRead::Entry(entry) => entry.start,
            _ => panic!("cannot read the root's start time"),
        };
        let identity = Identity {
            pid: root_pid,
            start,
        };
        let execution = Execution {
            root: identity,
            boundary: Boundary::Cgroup {
                dir: scratch.path().to_path_buf(),
            },
            child: Mutex::new(Some(root)),
            root_pidfd: PidFd::open(root_pid as u32).ok(),
            members: Mutex::new(vec![identity]),
            root_exit: Mutex::new(None),
            confirmed: AtomicBool::new(false),
            reaped_elsewhere: false,
        };
        let result = execution.kill();
        log.record(format!("kill: {result:?}"));
        assert!(
            matches!(&result, Err(ContainError::IoError(message)) if message.contains("cgroup.kill")),
            "the failed cgroup.kill write is not reported: {result:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while execution.root_termination().is_none() && Instant::now() < deadline {
            std::thread::sleep(POLL_INTERVAL);
        }
        let root_end = execution.root_termination();
        log.record(format!("root: {root_end:?}"));
        assert_eq!(
            root_end,
            Some(RootTermination::Signaled {
                signal: libc::SIGKILL,
                core_dumped: false
            }),
            "the root was not killed after cgroup.kill failed"
        );
        let member_end = member.wait().expect("member wait");
        log.record(format!("member: {member_end:?}"));
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&member_end),
            Some(libc::SIGKILL),
            "the member was not killed by identity after cgroup.kill failed"
        );
    }

    /// The libtest name of [`an_adopted_root_is_fenced_and_confirmed`].
    const ADOPTED: &str = "linux::session::tests::an_adopted_root_is_fenced_and_confirmed";

    /// A root another owner in this process spawns and reaps (as the
    /// runner's PTY layer does) joins the session cgroup itself, is adopted,
    /// counts as present until it is reaped, is killed with its descendants
    /// by the controller, and the execution is confirmed gone only once it is
    /// reaped and the cgroup is empty; a replacement is refused before that.
    /// Real processes in a real session cgroup, isolated as the contract
    /// suite is.
    #[test]
    fn an_adopted_root_is_fenced_and_confirmed() {
        use crate::contract::TestLog;
        use crate::contract::linux::{Isolation, isolated};
        let Some(env) = isolated(ADOPTED, Isolation::DelegatedScopeAndPidNamespace) else {
            return;
        };
        let mut log = TestLog::new("an_adopted_root_is_fenced_and_confirmed").expect("log");
        let session =
            SessionContainer::with_cgroup(&env.delegated_root, "adopted").expect("session cgroup");
        assert!(
            SessionContainer::process_group_only("adopted-pg")
                .expect("pg")
                .adopt_spawned_root(4242)
                .is_err(),
            "the process-group tier must refuse a root it cannot keep unreaped"
        );
        session.require_previous_gone().expect("empty before the launch");
        let procs = session.join_target().expect("join target");
        let report = tempfile::NamedTempFile::new().expect("report");
        // The root joins the cgroup first, as `session_join` does, then
        // starts a descendant and waits.
        let mut root = Command::new("sh")
            .arg("-c")
            .arg(r#"printf 0 > "$1"; sleep 600 & echo "$!" > "$2"; wait"#)
            .arg("sh")
            .arg(&procs)
            .arg(report.path())
            .spawn()
            .expect("root");
        let adopted = session.adopt_spawned_root(root.id()).expect("adopt");
        let joined = adopted.wait_joined(Duration::from_secs(10));
        log.record(format!("joined: {joined:?}"));
        assert_eq!(joined, Ok(true), "the root did not join the session cgroup");
        let deadline = Instant::now() + Duration::from_secs(10);
        while fs::read_to_string(report.path()).unwrap_or_default().trim().is_empty() {
            assert!(Instant::now() < deadline, "the descendant never started");
            std::thread::sleep(POLL_INTERVAL);
        }
        assert!(
            matches!(
                session.require_previous_gone(),
                Err(ContainError::NotConfirmedGone(_))
            ),
            "a replacement was allowed while the adopted execution lives"
        );
        assert_eq!(adopted.wait_empty(Duration::from_millis(100)), Ok(false));
        adopted.kill().expect("kill");
        // The owner observed the exit (the PTY layer reads it before it
        // reaps), but has not reaped the root yet: a zombie root is still a
        // member, and nothing is confirmed.
        adopted.record_root_termination(RootTermination::Signaled {
            signal: libc::SIGKILL,
            core_dumped: false,
        });
        let zombie_deadline = Instant::now() + Duration::from_secs(10);
        while !fs::read_to_string(format!("/proc/{}/stat", root.id())).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, tail)| tail.trim_start().starts_with('Z'))
        }) {
            assert!(Instant::now() < zombie_deadline, "the root did not end");
            std::thread::sleep(POLL_INTERVAL);
        }
        let before_reap = adopted.wait_empty(Duration::from_millis(200));
        log.record(format!("confirmed before the reap: {before_reap:?}"));
        assert_eq!(
            before_reap,
            Ok(false),
            "an unreaped adopted root was taken for gone"
        );
        // Reaped by its owner, as the PTY layer reaps the runner's agent.
        let status = root.wait().expect("reap the root");
        log.record(format!("root status: {status:?}"));
        let confirmed = adopted.wait_empty(Duration::from_secs(10));
        log.record(format!("confirmed: {confirmed:?}"));
        assert_eq!(
            confirmed,
            Ok(true),
            "the adopted execution was not confirmed gone"
        );
        session.require_previous_gone().expect("a replacement may start now");
        session.remove().expect("remove the session cgroup");
    }

    /// The libtest name of [`a_session_is_frozen_and_thawed_whole`], which
    /// re-executes itself isolated.
    const FROZEN: &str = "linux::session::tests::a_session_is_frozen_and_thawed_whole";

    /// Agent Session Supervision §4, "Pausing and resuming a daemon-launched
    /// session" (operator decision 2026-12-08): freezing a session cgroup,
    /// reattached from its recorded path as a supervisor that did not start
    /// it does, returns once the kernel reports `frozen 1`, and then neither
    /// the root nor the helper it started makes progress; thawing returns
    /// once the kernel reports `frozen 0`, and both go on. The process-group
    /// tier has nothing to freeze and refuses. Real processes in a real
    /// session cgroup, isolated as the contract suite is (this test's own
    /// process is outside the session cgroup, so it is never frozen).
    #[test]
    fn a_session_is_frozen_and_thawed_whole() {
        use crate::contract::TestLog;
        use crate::contract::linux::{Isolation, isolated};
        let Some(env) = isolated(FROZEN, Isolation::DelegatedScopeAndPidNamespace) else {
            return;
        };
        let mut log = TestLog::new("a_session_is_frozen_and_thawed_whole").expect("log");
        assert!(
            matches!(
                SessionContainer::process_group_only("frozen-pg")
                    .expect("pg")
                    .freeze_session(Duration::from_secs(1)),
                Err(ContainError::FreezeNotSupported)
            ),
            "the process-group tier must refuse a freeze it cannot make"
        );
        let session =
            SessionContainer::with_cgroup(&env.delegated_root, "frozen").expect("session cgroup");
        let dir = session.cgroup_dir().expect("cgroup tier").to_path_buf();
        let procs = session.join_target().expect("join target");
        let ticks = tempfile::NamedTempFile::new().expect("ticks");
        let helper = tempfile::NamedTempFile::new().expect("helper ticks");
        // The root joins the session cgroup, starts a helper that ticks on
        // its own, and ticks itself.
        let mut root = Command::new("sh")
            .arg("-c")
            .arg(
                r#"printf 0 > "$1"
                   ( while :; do printf h >> "$3"; sleep 0.05; done ) &
                   while :; do printf t >> "$2"; sleep 0.05; done"#,
            )
            .arg("sh")
            .arg(&procs)
            .arg(ticks.path())
            .arg(helper.path())
            .spawn()
            .expect("root");
        let adopted = session.adopt_spawned_root(root.id()).expect("adopt");
        assert_eq!(
            adopted.wait_joined(Duration::from_secs(10)),
            Ok(true),
            "the root did not join the session cgroup"
        );
        let size =
            |file: &tempfile::NamedTempFile| fs::metadata(file.path()).map_or(0, |m| m.len());
        let deadline = Instant::now() + Duration::from_secs(10);
        while size(&ticks) < 3 || size(&helper) < 3 {
            assert!(
                Instant::now() < deadline,
                "the root or its helper never ticked"
            );
            std::thread::sleep(POLL_INTERVAL);
        }

        let reattached = SessionContainer::reattach_cgroup(&dir).expect("reattach");
        reattached.freeze_session(Duration::from_secs(10)).expect("freeze");
        let events = fs::read_to_string(dir.join("cgroup.events")).unwrap_or_default();
        log.record(format!("events after the freeze: {events:?}"));
        assert!(
            events.lines().any(|line| line.trim() == "frozen 1"),
            "the freeze returned before the kernel reported the cgroup frozen: {events:?}"
        );
        assert_eq!(reattached.session_frozen(), Ok(true));
        let frozen_at = (size(&ticks), size(&helper));
        std::thread::sleep(Duration::from_millis(600));
        let still = (size(&ticks), size(&helper));
        log.record(format!("frozen at {frozen_at:?}, 600 ms later {still:?}"));
        assert_eq!(still, frozen_at, "a frozen session made progress");

        reattached.thaw_session(Duration::from_secs(10)).expect("thaw");
        assert_eq!(reattached.session_frozen(), Ok(false));
        let deadline = Instant::now() + Duration::from_secs(10);
        while size(&ticks) <= still.0 + 2 || size(&helper) <= still.1 + 2 {
            assert!(
                Instant::now() < deadline,
                "the thawed session did not go on"
            );
            std::thread::sleep(POLL_INTERVAL);
        }
        // Thawing a session that is not frozen is a no-op.
        reattached.thaw_session(Duration::from_secs(1)).expect("thaw again");

        adopted.kill().expect("kill");
        let status = root.wait().expect("reap the root");
        log.record(format!("root status: {status:?}"));
        assert_eq!(adopted.wait_empty(Duration::from_secs(10)), Ok(true));
        session.remove().expect("remove the session cgroup");
    }

    #[test]
    fn cgroup_paths_are_named_as_the_kernel_log_names_them() {
        assert_eq!(
            cgroup_relative_path(Path::new("/sys/fs/cgroup/user.slice/x")),
            Some("/user.slice/x".to_string())
        );
        assert_eq!(cgroup_relative_path(Path::new("/tmp/x")), None);
    }
}
