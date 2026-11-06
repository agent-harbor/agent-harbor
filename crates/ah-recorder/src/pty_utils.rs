// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PTY utilities for creating and managing pseudo-terminal pairs.
//!
//! This module provides low-level PTY primitives that can be used independently
//! of command spawning, enabling use cases like:
//!
//! - Creating a PTY pair and sending the slave FD to another process via SCM_RIGHTS
//! - Attaching an existing PTY master to a session socket relay
//! - Testing PTY handling without spawning real processes
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                     PTY Pair Creation                           │
//! │                                                                  │
//! │  create_pty_pair(cols, rows)                                    │
//! │         │                                                        │
//! │         ├──────────────────────┬─────────────────────────────── │
//! │         │                      │                                 │
//! │         v                      v                                 │
//! │  ┌─────────────┐        ┌─────────────┐                        │
//! │  │ PTY Master  │        │ PTY Slave   │                        │
//! │  │ (OwnedFd)   │        │ (OwnedFd)   │                        │
//! │  └─────────────┘        └─────────────┘                        │
//! │         │                      │                                 │
//! │         v                      v                                 │
//! │  PtyMasterHandle         Send via SCM_RIGHTS                   │
//! │  - async read/write      to daemon/child process               │
//! │  - resize (TIOCSWINSZ)                                          │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example Usage
//!
//! ```no_run
//! use ah_recorder::pty_utils::{create_pty_pair, PtyMasterHandle};
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     // Create a PTY pair with 80x24 terminal size
//!     let pair = create_pty_pair(80, 24)?;
//!
//!     // Convert the master FD to an async handle
//!     let mut master = PtyMasterHandle::from_owned_fd(pair.master)?;
//!
//!     // The slave FD can be sent to another process via SCM_RIGHTS
//!     // or used directly in a forked child
//!     let slave_fd = pair.slave;
//!
//!     // Read from the PTY master
//!     let mut buf = [0u8; 1024];
//!     let n = master.read(&mut buf).await?;
//!
//!     // Write to the PTY master
//!     master.write(b"hello\n").await?;
//!
//!     // Resize the terminal
//!     master.resize(120, 40)?;
//!
//!     Ok(())
//! }
//! ```

use anyhow::{Context, Result};
use nix::pty::OpenptyResult;
use std::io;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use sysinfo::ProcessStatus;
#[cfg(not(target_os = "linux"))]
use sysinfo::{Pid as SysPid, System};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tracing::{debug, trace};

/// A validated signal destination for a PTY child.
///
/// PTY implementations normally make the child both a session leader and a
/// process-group leader. Group signalling is useful because it reaches shells
/// and their descendants, but `kill(-pid, signal)` is unsafe unless that
/// ownership invariant has been checked: a child sharing the caller's process
/// group would otherwise signal the test runner or application itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PtySignalTarget {
    /// Signal the child-owned process group.
    ProcessGroup(libc::pid_t),
    /// Signal only the child process because group ownership was not proven.
    Process(libc::pid_t),
}

/// Resolve a PTY child to a signal target without ever selecting the caller's
/// process group or session.
pub fn validated_pty_signal_target(child_pid: u32) -> io::Result<PtySignalTarget> {
    let child_pid = libc::pid_t::try_from(child_pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "PTY child PID exceeds pid_t"))?;
    let caller_pid = unsafe { libc::getpid() };
    if child_pid <= 1 || child_pid == caller_pid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing unsafe PTY child PID {child_pid}"),
        ));
    }

    let child_pgid = unsafe { libc::getpgid(child_pid) };
    if child_pgid == -1 {
        return Err(io::Error::last_os_error());
    }
    let child_sid = unsafe { libc::getsid(child_pid) };
    if child_sid == -1 {
        return Err(io::Error::last_os_error());
    }
    let caller_pgid = unsafe { libc::getpgrp() };
    let caller_sid = unsafe { libc::getsid(0) };
    if caller_sid == -1 {
        return Err(io::Error::last_os_error());
    }

    if child_pgid == child_pid
        && child_sid == child_pid
        && child_pgid != caller_pgid
        && child_sid != caller_sid
    {
        Ok(PtySignalTarget::ProcessGroup(child_pgid))
    } else {
        Ok(PtySignalTarget::Process(child_pid))
    }
}

/// Signal a PTY child using a destination validated by
/// [`validated_pty_signal_target`]. Returns the selected destination for
/// diagnostics and tests.
pub fn signal_pty_process(child_pid: u32, signal: libc::c_int) -> io::Result<PtySignalTarget> {
    let target = validated_pty_signal_target(child_pid)?;
    signal_pty_target(target, signal)?;
    Ok(target)
}

/// Send a private supervisor control signal only to an unreaped PTY leader.
/// The caller must own the child and serialize this operation with reaping;
/// the unreaped child pins the PID through validation and delivery.
pub fn signal_pty_supervisor(child_pid: u32, signal: libc::c_int) -> io::Result<()> {
    match validated_pty_signal_target(child_pid)? {
        PtySignalTarget::ProcessGroup(pid) => {
            signal_pty_target(PtySignalTarget::Process(pid), signal)
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "supervisor is not the PTY session/group leader",
        )),
    }
}

/// Signal a previously validated PTY destination.
///
/// Capturing the destination while the child is alive avoids a teardown race:
/// the process-group leader may exit before the recorder shuts down while its
/// descendants continue to hold the PTY and other session resources. The
/// caller's own process group and session are checked again at signal time so a
/// stale or malformed target can never signal the recorder itself.
pub(crate) fn signal_pty_target(target: PtySignalTarget, signal: libc::c_int) -> io::Result<()> {
    let caller_pid = unsafe { libc::getpid() };
    let caller_pgid = unsafe { libc::getpgrp() };
    let caller_sid = unsafe { libc::getsid(0) };
    if caller_sid == -1 {
        return Err(io::Error::last_os_error());
    }

    let raw_target = match target {
        PtySignalTarget::ProcessGroup(pgid)
            if pgid > 1 && pgid != caller_pgid && pgid != caller_sid =>
        {
            -pgid
        }
        PtySignalTarget::Process(pid) if pid > 1 && pid != caller_pid => pid,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing unsafe PTY signal target {target:?}"),
            ));
        }
    };
    if unsafe { libc::kill(raw_target, signal) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct PtyProcessIdentity {
    pid: libc::pid_t,
    /// The observed process start time, or `None` when the process had already
    /// exited without being reaped when the identity was captured and the
    /// platform can therefore no longer report one.
    ///
    /// `None` is deliberately *not* a wildcard: every comparison is written as
    /// `identity.start_time == Some(observed)`, so an unknown start time can
    /// never match an observed one. An identity captured this way is therefore
    /// never proven current, never counted as a survivor, and never signalled —
    /// which is exactly right for a process that is already dead. The
    /// continuity proof that makes a group scan safe is supplied separately by
    /// [`pid_is_pinned_unreaped_child`], which pins the PID itself.
    start_time: Option<u64>,
    #[cfg(target_os = "linux")]
    pidfd: Result<
        Arc<ah_proc_contain::linux::pidfd::PidFd>,
        ah_proc_contain::linux::pidfd::PidFdError,
    >,
}

impl PtyProcessIdentity {
    fn capture(pid: libc::pid_t, start_time: Option<u64>) -> Self {
        Self {
            pid,
            start_time,
            #[cfg(target_os = "linux")]
            pidfd: ah_proc_contain::linux::pidfd::PidFd::open(pid as u32).map(Arc::new),
        }
    }
}

/// Proof that `pid` is still held by a direct child of this process, whether
/// that child is running or has exited without being reaped.
///
/// [`ResidualPtyProcessGroup`] may only scan by process-group ID while the
/// original leader's PID is provably still allocated, because a numeric pgid
/// becomes reusable the moment its last member disappears. On Linux that proof
/// is the leader's `/proc` entry, which stays readable — with state `Z` — for
/// as long as the zombie exists. Darwin offers neither that nor a working
/// substitute:
///
/// * `getpgid(2)` fails with `ESRCH` for a zombie, because XNU resolves the
///   PID through `proc_ref_locked`, which rejects `p_stat == SZOMB`.
/// * `sysinfo`'s Darwin backend reaches processes through `proc_pidinfo`,
///   which resolves PIDs the same way, so a zombie is not enumerated either.
///
/// Consequently the `include_zombie` argument of
/// [`ResidualPtyProcessGroup::identity_is_current`] cannot ever be satisfied on
/// Darwin, and the group scan is skipped in exactly the window this tracker
/// exists to cover: the session leader has gone but its descendants have not.
/// The same two syscall limitations also reach
/// [`ResidualPtyProcessGroup::capture`], which is called at spawn time and can
/// therefore find the leader already gone: a fixture command such as `true`
/// lives one to three milliseconds, while `System::new_all()` is a full-system
/// scan costing tens of milliseconds. Without the proof below, `capture` loses
/// both the process-group ID (`getpgid` → `ESRCH`) and the leader start time
/// (`sysinfo` does not enumerate the zombie), so the tracker is never built at
/// all and the command can never be released as retired.
///
/// `waitid` with `WNOWAIT` is the portable replacement. It reports on a direct
/// child *without* consuming it, and it succeeds both while the child runs and
/// while it is an unreaped zombie. In both cases the kernel is still holding
/// the PID on this process's behalf, which is precisely the property required:
/// the process-group ID cannot have been recycled. Once the child is reaped
/// the call fails with `ECHILD` and the proof correctly lapses.
///
/// Only the success of the call is inspected, never `si_pid`, because that
/// member is spelled differently on Linux and Darwin; the distinction between
/// "running" and "exited, unreaped" does not matter here — both pin the PID.
#[cfg(any(test, not(target_os = "linux")))]
fn pid_is_pinned_unreaped_child(pid: libc::pid_t) -> bool {
    if pid <= 1 {
        return false;
    }
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a correctly sized, zero-initialised output buffer, and
    // `WNOHANG | WNOWAIT` makes the call non-blocking and non-consuming, so it
    // cannot steal an exit status any other part of the process is waiting for.
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    result == 0
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct LinuxProcessSnapshot {
    pgrp: libc::pid_t,
    start_time: u64,
    state: u8,
}

#[cfg(target_os = "linux")]
fn linux_process_snapshot(pid: libc::pid_t) -> io::Result<LinuxProcessSnapshot> {
    let stat = std::fs::read(format!("/proc/{pid}/stat"))?;
    let close = stat
        .windows(2)
        .rposition(|window| window == b") ")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed /proc stat"))?;
    let fields = std::str::from_utf8(&stat[close + 2..])
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    if fields.len() < 20 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated /proc stat",
        ));
    }
    Ok(LinuxProcessSnapshot {
        state: fields[0].as_bytes()[0],
        pgrp: fields[2]
            .parse()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
        start_time: fields[19]
            .parse()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
    })
}

/// What [`ResidualPtyProcessGroup`] needs to know of one Darwin process.
#[cfg(target_os = "macos")]
struct DarwinProcess {
    /// Seconds since the epoch, as `sysinfo` reports it (`pbi_start_tvsec`),
    /// so identities captured either way compare equal.
    start_time: u64,
    pgid: libc::pid_t,
    zombie: bool,
}

/// One process's BSD info (`proc_pidinfo(PROC_PIDTBSDINFO)`, libproc.h): a
/// single kernel call for one PID. `None` when the process is gone, or a
/// zombie, which Darwin does not describe.
#[cfg(target_os = "macos")]
fn darwin_process(pid: libc::pid_t) -> Option<DarwinProcess> {
    // SAFETY: proc_bsdinfo is plain data, and zeroed is a valid value of it.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is a proc_bsdinfo of exactly `size` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::addr_of_mut!(info).cast(),
            size,
        )
    };
    (written == size).then_some(DarwinProcess {
        start_time: info.pbi_start_tvsec,
        pgid: info.pbi_pgid as libc::pid_t,
        zombie: info.pbi_status == libc::SZOMB,
    })
}

/// The PIDs of process group `pgid` (`proc_listpgrppids`, libproc.h), which
/// answers the number of PIDs it wrote. The buffer grows while it comes back
/// full, so a large group is listed whole.
#[cfg(target_os = "macos")]
fn darwin_process_group_members(pgid: libc::pid_t) -> Vec<libc::pid_t> {
    let mut capacity = 64usize;
    loop {
        let mut pids: Vec<libc::pid_t> = vec![0; capacity];
        let bytes = (capacity * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: the buffer holds `capacity` PIDs, `bytes` bytes.
        let count = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), bytes) };
        let Ok(count) = usize::try_from(count) else {
            return Vec::new();
        };
        if count < capacity || capacity >= 1 << 16 {
            pids.truncate(count.min(capacity));
            pids.retain(|&pid| pid > 0);
            return pids;
        }
        capacity *= 2;
    }
}

/// Stable identities for members observed while a PTY session leader still
/// proves ownership of its process group.
///
/// A numeric process-group ID is reusable after the last member exits. Keeping
/// it past the leader's reap and signalling it later can therefore target an
/// unrelated group. This tracker captures individual identities while the
/// leader is still present, then normal completion only signals those members.
#[derive(Clone, Debug)]
pub(crate) struct ResidualPtyProcessGroup {
    pgid: libc::pid_t,
    leader: PtyProcessIdentity,
    members: Arc<Mutex<Vec<PtyProcessIdentity>>>,
    /// How many times the group was refreshed; tests bound how often the
    /// capture loop scans.
    #[cfg(test)]
    pub(crate) refreshes: Arc<std::sync::atomic::AtomicUsize>,
}

impl ResidualPtyProcessGroup {
    pub(crate) fn capture(child_pid: u32) -> io::Result<Option<Self>> {
        let pgid = match validated_pty_signal_target(child_pid) {
            Ok(PtySignalTarget::ProcessGroup(pgid)) => pgid,
            Ok(PtySignalTarget::Process(_)) => return Ok(None),
            // `getpgid(2)` or `getsid(2)` refused the child. On Linux that is
            // a genuine refusal; on Darwin it is also what a leader that
            // exited microseconds ago looks like. See `capture_exited_leader`.
            Err(error) => return Self::capture_exited_leader(child_pid, error),
        };

        #[cfg(target_os = "linux")]
        let leader_start_time = Some(linux_process_snapshot(pgid)?.start_time);
        #[cfg(not(target_os = "linux"))]
        let leader_start_time = match System::new_all().process(SysPid::from_u32(child_pid)) {
            Some(process) => Some(process.start_time()),
            // `getpgid` answered a moment ago, so the leader was alive then
            // and has exited since; Darwin's `proc_pidinfo` stops enumerating
            // it as soon as it becomes a zombie. An unreaped direct child
            // still pins its PID, and therefore its process-group ID, so the
            // tracker stays usable — with an unknown, never-matching leader
            // start time rather than a fabricated one.
            None if pid_is_pinned_unreaped_child(pgid) => None,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "PTY leader disappeared",
                ));
            }
        };
        Ok(Some(Self::from_leader(pgid, leader_start_time)))
    }

    /// Linux answers `getpgid(2)`, `getsid(2)` and `/proc/<pid>/stat` for a
    /// zombie, so a refusal from [`validated_pty_signal_target`] there means
    /// the PID is genuinely gone, malformed, or the caller's own. It must stay
    /// an error instead of being second-guessed.
    #[cfg(target_os = "linux")]
    fn capture_exited_leader(_child_pid: u32, error: io::Error) -> io::Result<Option<Self>> {
        Err(error)
    }

    /// Recover a tracker for a PTY leader that exited before it could be
    /// validated.
    ///
    /// `getpgid(2)` fails with `ESRCH` for a zombie on Darwin (XNU resolves the
    /// PID through `proc_ref_locked`, which rejects `p_stat == SZOMB`), so
    /// [`validated_pty_signal_target`] cannot classify a leader that has just
    /// exited. Without this path a short-lived command loses its tracker
    /// entirely, which is precisely the window in which surviving descendants
    /// need one.
    ///
    /// Two properties are re-established here without `getpgid`:
    ///
    /// * **The process-group ID cannot have been recycled.**
    ///   [`pid_is_pinned_unreaped_child`] proves the kernel is still holding
    ///   `child_pid` on this process's behalf. A process group with numeric ID
    ///   `P` can only come into existence through `setpgid`, which requires
    ///   either the process with PID `P` making itself a leader or an existing
    ///   group `P` in the caller's session — both of which require PID `P` to
    ///   have been allocated. While the PID is pinned it cannot be reallocated,
    ///   so group `P` is still the one this child created, or it does not
    ///   exist at all (in which case the scan below matches nothing).
    /// * **The caller is never selected.** `getsid(child)` is equally
    ///   unavailable, so session-leadership is not proven; instead the half of
    ///   [`validated_pty_signal_target`]'s refusal that protects the caller is
    ///   re-applied directly against the caller's own PID, process group and
    ///   session. PID wraparound is the reason this is checked rather than
    ///   assumed: the caller's group leader may itself have exited and had its
    ///   PID reused by this child.
    ///
    /// The leader's start time is not recoverable, so the identity carries
    /// `None` and can never be proven current — the zombie is never signalled
    /// and never counted as a survivor, while the members discovered by
    /// [`Self::refresh`] each carry their own observed start time.
    ///
    /// What this path deliberately does NOT prove is that the exited child was
    /// a process-group leader at all; `getsid`/`getpgid` are the only way to
    /// establish that and both are unavailable for a zombie. A child that
    /// never left the caller's process group therefore yields a tracker whose
    /// scan matches nothing (its own group ID exists only if it created it),
    /// which is safe — nothing unrelated can be signalled — but reports
    /// `LocalDescendantScope::TrackedOwnedMembers` where the same child,
    /// observed one millisecond earlier, would have been classified
    /// `PtySignalTarget::Process` and left the recorder with
    /// `TrackerUnavailable`. Every PTY backend used here makes the child a
    /// session leader (a PTY slave cannot become a controlling terminal
    /// otherwise), so that difference is not reachable through this crate's
    /// spawn paths; `TrackedOwnedMembers` already documents discovery as best
    /// effort rather than as full-tree evidence.
    #[cfg(not(target_os = "linux"))]
    fn capture_exited_leader(child_pid: u32, error: io::Error) -> io::Result<Option<Self>> {
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
        let Ok(pid) = libc::pid_t::try_from(child_pid) else {
            return Err(error);
        };
        if !pid_is_pinned_unreaped_child(pid) {
            return Err(error);
        }

        // SAFETY: these three take no pointer arguments. `getsid(0)` reports
        // the caller's own session and is the only one that can fail.
        let caller_pid = unsafe { libc::getpid() };
        let caller_pgid = unsafe { libc::getpgrp() };
        let caller_sid = unsafe { libc::getsid(0) };
        if caller_sid == -1 {
            return Err(io::Error::last_os_error());
        }
        if pid <= 1 || pid == caller_pid || pid == caller_pgid || pid == caller_sid {
            return Err(error);
        }

        Ok(Some(Self::from_leader(pid, None)))
    }

    /// Build a tracker around a leader identity and discover its current
    /// group members.
    fn from_leader(pgid: libc::pid_t, leader_start_time: Option<u64>) -> Self {
        let leader = PtyProcessIdentity::capture(pgid, leader_start_time);
        let group = Self {
            pgid,
            leader: leader.clone(),
            members: Arc::new(Mutex::new(vec![leader])),
            #[cfg(test)]
            refreshes: Arc::default(),
        };
        group.refresh();
        group
    }

    /// Add current group members only while the original leader identity is
    /// still present. This is the continuity proof that makes a group scan safe.
    pub(crate) fn refresh(&self) {
        #[cfg(test)]
        self.refreshes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        #[cfg(target_os = "linux")]
        {
            let Ok(leader_snapshot) = linux_process_snapshot(self.leader.pid) else {
                return;
            };
            if self.leader.start_time != Some(leader_snapshot.start_time)
                || leader_snapshot.pgrp != self.pgid
            {
                return;
            }
            let Ok(mut members) = self.members.lock() else {
                return;
            };

            if leader_snapshot.state == b'Z' {
                // A zombie still occupies the original leader PID, so the
                // process-group ID cannot have been reused. Its children have
                // already been reparented, therefore discover surviving group
                // members by pgrp before the direct child is reaped.
                let Ok(proc_entries) = std::fs::read_dir("/proc") else {
                    return;
                };
                for entry in proc_entries.flatten() {
                    let Some(pid) = entry
                        .file_name()
                        .to_str()
                        .and_then(|name| name.parse::<libc::pid_t>().ok())
                    else {
                        continue;
                    };
                    let Ok(snapshot) = linux_process_snapshot(pid) else {
                        continue;
                    };
                    if snapshot.pgrp == self.pgid
                        && !members.iter().any(|member| {
                            member.pid == pid && member.start_time == Some(snapshot.start_time)
                        })
                    {
                        members.push(PtyProcessIdentity::capture(pid, Some(snapshot.start_time)));
                    }
                }
                return;
            }

            let mut pending = vec![self.leader.pid];
            while let Some(parent) = pending.pop() {
                let children =
                    std::fs::read_to_string(format!("/proc/{parent}/task/{parent}/children"))
                        .unwrap_or_default();
                for child in children.split_ascii_whitespace() {
                    let Ok(pid) = child.parse::<libc::pid_t>() else {
                        continue;
                    };
                    pending.push(pid);
                    let Ok(snapshot) = linux_process_snapshot(pid) else {
                        continue;
                    };
                    if snapshot.pgrp != self.pgid
                        || members.iter().any(|member| {
                            member.pid == pid && member.start_time == Some(snapshot.start_time)
                        })
                    {
                        continue;
                    }
                    members.push(PtyProcessIdentity::capture(pid, Some(snapshot.start_time)));
                }
            }
        }

        // Darwin: list this group's members only (`proc_listpgrppids`), never
        // the whole process table. A full `sysinfo` snapshot here, taken on
        // every turn of the capture loop, held recorders at one to two cores on
        // an idle host.
        #[cfg(target_os = "macos")]
        {
            if !self.identity_is_current(&self.leader, true)
                && !pid_is_pinned_unreaped_child(self.leader.pid)
            {
                return;
            }
            let Ok(mut members) = self.members.lock() else {
                return;
            };
            for pid in darwin_process_group_members(self.pgid) {
                let Some(process) = darwin_process(pid) else {
                    continue;
                };
                if process.pgid != self.pgid
                    || members.iter().any(|member| {
                        member.pid == pid && member.start_time == Some(process.start_time)
                    })
                {
                    continue;
                }
                members.push(PtyProcessIdentity::capture(pid, Some(process.start_time)));
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let system = System::new_all();
            // The leader must provably still occupy its PID before a scan by
            // process-group ID is safe. `identity_is_current` proves that
            // while the leader is running; it cannot prove it once the leader
            // exits, because Darwin hides zombies from both `getpgid` and
            // `sysinfo`. `pid_is_pinned_unreaped_child` covers exactly that
            // window, which is the one where descendants outlive the leader
            // and this tracker has to find them.
            if !self.identity_is_current(&self.leader, true)
                && !pid_is_pinned_unreaped_child(self.leader.pid)
            {
                return;
            }

            let Ok(mut members) = self.members.lock() else {
                return;
            };
            for (pid, process) in system.processes() {
                let Ok(raw_pid) = libc::pid_t::try_from(pid.as_u32()) else {
                    continue;
                };
                // SAFETY: getpgid only inspects the positive PID from sysinfo.
                if unsafe { libc::getpgid(raw_pid) } != self.pgid {
                    continue;
                }
                if members.iter().any(|member| {
                    member.pid == raw_pid && member.start_time == Some(process.start_time())
                }) {
                    continue;
                }
                members.push(PtyProcessIdentity::capture(
                    raw_pid,
                    Some(process.start_time()),
                ));
            }
        }
    }

    fn identity_is_current(&self, identity: &PtyProcessIdentity, include_zombie: bool) -> bool {
        if identity.pid <= 1 || identity.pid == unsafe { libc::getpid() } {
            return false;
        }

        #[cfg(target_os = "linux")]
        {
            linux_process_snapshot(identity.pid).is_ok_and(|snapshot| {
                identity.start_time == Some(snapshot.start_time)
                    && snapshot.pgrp == self.pgid
                    && (include_zombie || !matches!(snapshot.state, b'X' | b'Z'))
            })
        }

        #[cfg(target_os = "macos")]
        {
            // This one PID only (`proc_pidinfo`), not a whole-system snapshot.
            // Darwin hides a zombie from it as it does from `sysinfo`.
            darwin_process(identity.pid).is_some_and(|process| {
                identity.start_time == Some(process.start_time)
                    && process.pgid == self.pgid
                    && (include_zombie || !process.zombie)
            })
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let system = System::new_all();
            let Some(process) = system.process(SysPid::from_u32(identity.pid as u32)) else {
                return false;
            };
            if identity.start_time != Some(process.start_time())
                || (!include_zombie
                    && matches!(
                        process.status(),
                        ProcessStatus::Dead | ProcessStatus::Zombie
                    ))
            {
                return false;
            }
            // SAFETY: getpgid only inspects the captured positive PID.
            unsafe { libc::getpgid(identity.pid) == self.pgid }
        }
    }

    fn survivors(&self, identities: &[PtyProcessIdentity]) -> Vec<PtyProcessIdentity> {
        identities
            .iter()
            .filter(|identity| self.identity_is_current(identity, false))
            .cloned()
            .collect()
    }

    fn signal_identity(&self, identity: &PtyProcessIdentity, signal: libc::c_int) {
        if !self.identity_is_current(identity, false) {
            return;
        }

        #[cfg(target_os = "linux")]
        {
            use ah_proc_contain::linux::pidfd::PidFdError;

            match &identity.pidfd {
                Ok(pidfd) => {
                    let _ = pidfd.send_signal(signal);
                    return;
                }
                Err(PidFdError::NotSupported) => {}
                Err(_) => return,
            }
        }

        // Other Unix kernels lack a portable pidfd. Revalidate immediately
        // before the positive-PID signal and never use a retained group ID.
        if self.identity_is_current(identity, false) {
            // SAFETY: the positive PID and process identity were just checked.
            unsafe {
                libc::kill(identity.pid, signal);
            }
        }
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        const TERM_GRACE: Duration = Duration::from_secs(2);
        const KILL_GRACE: Duration = Duration::from_secs(2);
        const POLL_INTERVAL: Duration = Duration::from_millis(10);

        self.refresh();
        let identities = self
            .members
            .lock()
            .map_err(|_| io::Error::other("PTY process identity tracker is poisoned"))?
            .clone();
        let mut survivors = self.survivors(&identities);
        for identity in &survivors {
            self.signal_identity(identity, libc::SIGTERM);
        }

        let term_deadline = Instant::now() + TERM_GRACE;
        while !survivors.is_empty() && Instant::now() < term_deadline {
            std::thread::sleep(POLL_INTERVAL);
            survivors = self.survivors(&survivors);
        }
        for identity in &survivors {
            self.signal_identity(identity, libc::SIGKILL);
        }

        let kill_deadline = Instant::now() + KILL_GRACE;
        while !survivors.is_empty() && Instant::now() < kill_deadline {
            std::thread::sleep(POLL_INTERVAL);
            survivors = self.survivors(&survivors);
        }
        if survivors.is_empty() {
            return Ok(());
        }

        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "PTY processes survived SIGKILL: {:?}",
                survivors.iter().map(|process| process.pid).collect::<Vec<_>>()
            ),
        ))
    }
}

/// A PTY pair consisting of master and slave file descriptors.
///
/// The master side is typically kept by the controlling process (e.g., terminal
/// emulator, session recorder) while the slave side is attached to a child
/// process's stdin/stdout/stderr.
pub struct PtyPair {
    /// The master side of the PTY. Read from this to get output from the slave,
    /// write to this to send input to the slave.
    pub master: OwnedFd,
    /// The slave side of the PTY. This should be attached to a process's
    /// stdin/stdout/stderr (typically via dup2 after fork).
    pub slave: OwnedFd,
}

impl std::fmt::Debug for PtyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyPair")
            .field("master_fd", &self.master.as_raw_fd())
            .field("slave_fd", &self.slave.as_raw_fd())
            .finish()
    }
}

/// Create a new PTY pair with the specified terminal size.
///
/// This creates a pseudo-terminal pair using the system's PTY implementation.
/// The returned `PtyPair` contains both the master and slave file descriptors.
///
/// # Arguments
///
/// * `cols` - Number of columns (width) for the terminal
/// * `rows` - Number of rows (height) for the terminal
///
/// # Returns
///
/// A `PtyPair` containing the master and slave file descriptors.
///
/// # Errors
///
/// Returns an error if PTY creation fails (e.g., out of PTY devices).
pub fn create_pty_pair(cols: u16, rows: u16) -> Result<PtyPair> {
    crate::validate_terminal_dimensions(cols, rows)?;
    // Create the PTY pair using nix
    let OpenptyResult { master, slave } =
        nix::pty::openpty(None, None).context("Failed to create PTY pair via openpty")?;

    debug!(
        master_fd = master.as_raw_fd(),
        slave_fd = slave.as_raw_fd(),
        cols,
        rows,
        "Created PTY pair"
    );

    // Set the initial window size on the master
    let winsize = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    // SAFETY: We're passing a valid fd and a properly initialized winsize struct
    let ret = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &winsize) };
    if ret != 0 {
        let err = io::Error::last_os_error();
        debug!(error = %err, "Failed to set initial PTY window size (non-fatal)");
        // Non-fatal: continue even if resize fails
    }

    Ok(PtyPair { master, slave })
}

/// An async-capable handle to a PTY master.
///
/// This wraps a PTY master file descriptor and provides async read/write
/// operations via tokio, as well as terminal control operations like resize.
///
/// # Thread Safety
///
/// The handle itself is `Send` but not `Sync`. For concurrent access from
/// multiple tasks, wrap in an `Arc<Mutex<_>>` or use `split()` to get
/// separate read and write halves.
pub struct PtyMasterHandle {
    /// The underlying async file for read/write operations
    inner: tokio::fs::File,
    /// Raw fd kept for ioctl operations (resize, etc.)
    raw_fd: RawFd,
}

impl std::fmt::Debug for PtyMasterHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyMasterHandle").field("fd", &self.raw_fd).finish()
    }
}

impl PtyMasterHandle {
    /// Create a `PtyMasterHandle` from an owned file descriptor.
    ///
    /// This takes ownership of the provided file descriptor and sets it to
    /// non-blocking mode for async I/O.
    ///
    /// # Arguments
    ///
    /// * `fd` - An owned file descriptor for the PTY master
    ///
    /// # Returns
    ///
    /// A new `PtyMasterHandle` ready for async operations.
    ///
    /// # Errors
    ///
    /// Returns an error if setting non-blocking mode fails.
    pub fn from_owned_fd(fd: OwnedFd) -> Result<Self> {
        let raw_fd = fd.as_raw_fd();

        // Set non-blocking mode for async I/O
        // SAFETY: We own the fd and are setting valid flags
        let flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFL) };
        if flags == -1 {
            return Err(io::Error::last_os_error())
                .context("Failed to get file flags for PTY master");
        }

        let ret = unsafe { libc::fcntl(raw_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        if ret == -1 {
            return Err(io::Error::last_os_error())
                .context("Failed to set non-blocking mode on PTY master");
        }

        // Convert to std::fs::File, then to tokio::fs::File
        // SAFETY: We own the fd
        let std_file = unsafe { std::fs::File::from_raw_fd(fd.into_raw_fd()) };
        let inner = tokio::fs::File::from_std(std_file);

        debug!(fd = raw_fd, "Created PtyMasterHandle");

        Ok(Self { inner, raw_fd })
    }

    /// Create a `PtyMasterHandle` from a raw file descriptor.
    ///
    /// # Safety
    ///
    /// The caller must ensure that:
    /// - The fd is a valid, open file descriptor
    /// - The fd refers to a PTY master
    /// - Ownership of the fd is being transferred (it will be closed when
    ///   the handle is dropped)
    pub unsafe fn from_raw_fd(fd: RawFd) -> Result<Self> {
        Self::from_owned_fd(OwnedFd::from_raw_fd(fd))
    }

    /// Read data from the PTY master.
    ///
    /// This reads output from any process attached to the PTY slave.
    /// Returns the number of bytes read, or 0 on EOF.
    pub async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf).await?;
        trace!(bytes = n, "Read from PTY master");
        Ok(n)
    }

    /// Write data to the PTY master.
    ///
    /// This sends input to any process attached to the PTY slave.
    pub async fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf).await?;
        trace!(bytes = n, "Wrote to PTY master");
        Ok(n)
    }

    /// Write all data to the PTY master.
    ///
    /// This ensures all bytes are written before returning.
    pub async fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.inner.write_all(buf).await?;
        trace!(bytes = buf.len(), "Wrote all to PTY master");
        Ok(())
    }

    /// Flush the PTY master write buffer.
    pub async fn flush(&mut self) -> io::Result<()> {
        self.inner.flush().await
    }

    /// Resize the terminal.
    ///
    /// This sends a TIOCSWINSZ ioctl to update the terminal size, which
    /// will cause a SIGWINCH signal to be sent to the foreground process
    /// group of the slave.
    ///
    /// # Arguments
    ///
    /// * `cols` - New number of columns (width)
    /// * `rows` - New number of rows (height)
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        crate::validate_terminal_dimensions(cols, rows)?;
        let winsize = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        // SAFETY: We have a valid fd and properly initialized winsize
        let ret = unsafe { libc::ioctl(self.raw_fd, libc::TIOCSWINSZ, &winsize) };
        if ret != 0 {
            return Err(io::Error::last_os_error()).context("Failed to resize PTY");
        }

        debug!(cols, rows, "Resized PTY");
        Ok(())
    }

    /// Get the current terminal size.
    ///
    /// # Returns
    ///
    /// A tuple of (cols, rows) representing the current terminal size.
    pub fn get_size(&self) -> Result<(u16, u16)> {
        let mut winsize = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        // SAFETY: We have a valid fd and properly initialized winsize
        let ret = unsafe { libc::ioctl(self.raw_fd, libc::TIOCGWINSZ, &mut winsize) };
        if ret != 0 {
            return Err(io::Error::last_os_error()).context("Failed to get PTY size");
        }

        Ok((winsize.ws_col, winsize.ws_row))
    }

    /// Get the raw file descriptor.
    ///
    /// This is useful for operations that need the raw fd, such as
    /// passing to ioctl or other system calls.
    pub fn as_raw_fd(&self) -> RawFd {
        self.raw_fd
    }

    /// Split the handle into separate read and write halves.
    ///
    /// This allows concurrent reading and writing from different tasks.
    /// Note that both halves share the same underlying fd, so resize
    /// operations can be done through either.
    pub fn split(self) -> (PtyMasterReader, PtyMasterWriter) {
        let (reader, writer) = tokio::io::split(self.inner);
        (
            PtyMasterReader {
                inner: reader,
                raw_fd: self.raw_fd,
            },
            PtyMasterWriter {
                inner: writer,
                raw_fd: self.raw_fd,
            },
        )
    }
}

impl AsRawFd for PtyMasterHandle {
    fn as_raw_fd(&self) -> RawFd {
        self.raw_fd
    }
}

impl AsFd for PtyMasterHandle {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: self.raw_fd is valid for the lifetime of self
        unsafe { BorrowedFd::borrow_raw(self.raw_fd) }
    }
}

/// The read half of a split `PtyMasterHandle`.
pub struct PtyMasterReader {
    inner: tokio::io::ReadHalf<tokio::fs::File>,
    raw_fd: RawFd,
}

impl PtyMasterReader {
    /// Read data from the PTY master.
    pub async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).await
    }

    /// Get the raw file descriptor.
    pub fn as_raw_fd(&self) -> RawFd {
        self.raw_fd
    }

    /// Resize the terminal (can be done from either half).
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        crate::validate_terminal_dimensions(cols, rows)?;
        let winsize = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        let ret = unsafe { libc::ioctl(self.raw_fd, libc::TIOCSWINSZ, &winsize) };
        if ret != 0 {
            return Err(io::Error::last_os_error()).context("Failed to resize PTY");
        }
        Ok(())
    }
}

impl AsyncRead for PtyMasterReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

/// The write half of a split `PtyMasterHandle`.
pub struct PtyMasterWriter {
    inner: tokio::io::WriteHalf<tokio::fs::File>,
    raw_fd: RawFd,
}

impl PtyMasterWriter {
    /// Write data to the PTY master.
    pub async fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf).await
    }

    /// Write all data to the PTY master.
    pub async fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.inner.write_all(buf).await
    }

    /// Flush the write buffer.
    pub async fn flush(&mut self) -> io::Result<()> {
        self.inner.flush().await
    }

    /// Get the raw file descriptor.
    pub fn as_raw_fd(&self) -> RawFd {
        self.raw_fd
    }

    /// Resize the terminal (can be done from either half).
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        crate::validate_terminal_dimensions(cols, rows)?;
        let winsize = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        let ret = unsafe { libc::ioctl(self.raw_fd, libc::TIOCSWINSZ, &winsize) };
        if ret != 0 {
            return Err(io::Error::last_os_error()).context("Failed to resize PTY");
        }
        Ok(())
    }
}

impl AsyncWrite for PtyMasterWriter {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Duplicate a file descriptor.
///
/// This is useful for creating copies of the PTY slave fd to attach to
/// stdin, stdout, and stderr of a child process.
pub fn dup_fd<Fd: AsFd>(fd: Fd) -> io::Result<OwnedFd> {
    let new_fd = nix::unistd::dup(fd).map_err(|e| io::Error::from_raw_os_error(e as i32))?;
    Ok(new_fd)
}

/// Duplicate a raw file descriptor.
///
/// # Safety
///
/// The caller must ensure the fd is valid.
pub unsafe fn dup_raw_fd(fd: RawFd) -> io::Result<OwnedFd> {
    let borrowed = BorrowedFd::borrow_raw(fd);
    dup_fd(borrowed)
}

/// Set up a file descriptor as a controlling terminal for the current process.
///
/// This should be called in a child process after fork, before exec, to
/// establish the PTY slave as the controlling terminal.
///
/// # Safety
///
/// This function performs unsafe operations and should only be called
/// in a child process after fork.
pub unsafe fn setup_controlling_terminal(slave_fd: RawFd) -> io::Result<()> {
    // Create a new session (detach from parent's controlling terminal)
    if libc::setsid() == -1 {
        return Err(io::Error::last_os_error());
    }

    // Set the slave as the controlling terminal
    // TIOCSCTTY with arg 0 means "don't steal if already owned"
    // Note: We use `as _` because ioctl request type differs between glibc and musl
    if libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) == -1 {
        return Err(io::Error::last_os_error());
    }

    // Duplicate slave to stdin/stdout/stderr
    if libc::dup2(slave_fd, libc::STDIN_FILENO) == -1 {
        return Err(io::Error::last_os_error());
    }
    if libc::dup2(slave_fd, libc::STDOUT_FILENO) == -1 {
        return Err(io::Error::last_os_error());
    }
    if libc::dup2(slave_fd, libc::STDERR_FILENO) == -1 {
        return Err(io::Error::last_os_error());
    }

    // Close the original slave fd if it's not one of the standard fds
    if slave_fd > libc::STDERR_FILENO {
        libc::close(slave_fd);
    }

    Ok(())
}

// ============================================================================
// SCM_RIGHTS helpers for file descriptor transfer over Unix sockets
// ============================================================================

/// Maximum number of file descriptors that can be sent in a single message.
///
/// This is a conservative limit that works across platforms. The actual
/// kernel limit may be higher (typically SCM_MAX_FD or similar).
pub const MAX_FDS_PER_MESSAGE: usize = 16;

/// Send file descriptors over a Unix socket using SCM_RIGHTS.
///
/// This allows passing file descriptors between processes over a Unix domain
/// socket. The receiving process will get new file descriptors that refer to
/// the same underlying kernel objects (files, sockets, PTYs, etc.).
///
/// # Arguments
///
/// * `socket` - The Unix socket to send over (must be a Unix domain socket)
/// * `fds` - Slice of file descriptors to send (max 16)
/// * `data` - Optional data bytes to send alongside the FDs (can be empty)
///
/// # Returns
///
/// The number of data bytes sent.
///
/// # Errors
///
/// Returns an error if:
/// - Too many file descriptors are provided
/// - The socket operation fails
///
/// # Example
///
/// ```no_run
/// use std::os::unix::net::UnixStream;
/// use ah_recorder::pty_utils::{create_pty_pair, send_fds};
///
/// let (sock_a, sock_b) = UnixStream::pair().unwrap();
/// let pty = create_pty_pair(80, 24).unwrap();
///
/// // Send the slave FD to another process
/// send_fds(&sock_a, &[pty.slave.as_raw_fd()], b"pty_slave").unwrap();
/// ```
pub fn send_fds<S: AsRawFd>(socket: &S, fds: &[RawFd], data: &[u8]) -> io::Result<usize> {
    use std::mem;

    if fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "At least one file descriptor must be provided",
        ));
    }

    if fds.len() > MAX_FDS_PER_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Too many file descriptors ({} > {})",
                fds.len(),
                MAX_FDS_PER_MESSAGE
            ),
        ));
    }

    // We need to send at least one byte of data for the ancillary data to be delivered
    let send_data = if data.is_empty() { &[0u8] } else { data };

    // Calculate the space needed for the control message
    // CMSG_SPACE rounds up to alignment
    let fds_size = mem::size_of_val(fds);
    let cmsg_space = unsafe { libc::CMSG_SPACE(fds_size as u32) };

    // Allocate control message buffer with proper alignment
    let mut cmsg_buf = vec![0u8; cmsg_space as usize];

    // Set up the iovec for the data
    let mut iov = libc::iovec {
        iov_base: send_data.as_ptr() as *mut libc::c_void,
        iov_len: send_data.len(),
    };

    // Set up the message header
    // Note: We use mem::zeroed() because musl's msghdr has private padding fields
    // that cannot be set with struct literal syntax.
    // msg_controllen type varies by platform (u32 on macOS/musl, usize on glibc)
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_name = std::ptr::null_mut();
    msg.msg_namelen = 0;
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cmsg_space as _;
    msg.msg_flags = 0;

    // Fill in the control message header
    // SAFETY: We've allocated enough space and properly initialized the buffer
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("Failed to get CMSG_FIRSTHDR"));
        }

        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        // cmsg_len type varies by platform
        (*cmsg).cmsg_len = libc::CMSG_LEN(fds_size as u32) as _;

        // Copy the file descriptors into the control message data area
        let cmsg_data = libc::CMSG_DATA(cmsg);
        std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, cmsg_data, fds_size);

        // Update the control message length to the actual used size
        msg.msg_controllen = libc::CMSG_SPACE(fds_size as u32) as _;
    }

    // Send the message
    let sock_fd = socket.as_raw_fd();
    let ret = unsafe { libc::sendmsg(sock_fd, &msg, 0) };

    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    debug!(
        fd_count = fds.len(),
        data_len = send_data.len(),
        bytes_sent = ret,
        "Sent file descriptors via SCM_RIGHTS"
    );

    Ok(ret as usize)
}

/// Receive file descriptors from a Unix socket using SCM_RIGHTS.
///
/// This receives file descriptors that were sent by another process via
/// `send_fds`. The returned file descriptors are owned by the calling process
/// and must be closed when no longer needed.
///
/// # Arguments
///
/// * `socket` - The Unix socket to receive from
/// * `max_fds` - Maximum number of FDs to receive (up to MAX_FDS_PER_MESSAGE)
/// * `data_buf` - Buffer to receive accompanying data (should be at least 1 byte)
///
/// # Returns
///
/// A tuple of (received_fds, data_len) where:
/// - `received_fds` is a Vec of owned file descriptors
/// - `data_len` is the number of data bytes received
///
/// # Errors
///
/// Returns an error if the socket operation fails.
///
/// # Example
///
/// ```no_run
/// use std::os::unix::net::UnixStream;
/// use ah_recorder::pty_utils::recv_fds;
///
/// let (sock_a, sock_b) = UnixStream::pair().unwrap();
///
/// // In the receiving process:
/// let mut data_buf = [0u8; 64];
/// let (fds, data_len) = recv_fds(&sock_b, 1, &mut data_buf).unwrap();
/// ```
pub fn recv_fds<S: AsRawFd>(
    socket: &S,
    max_fds: usize,
    data_buf: &mut [u8],
) -> io::Result<(Vec<OwnedFd>, usize)> {
    use std::mem;

    let max_fds = max_fds.min(MAX_FDS_PER_MESSAGE);

    // Ensure we have at least one byte buffer for receiving
    if data_buf.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Data buffer must have at least one byte",
        ));
    }

    // Calculate the space needed for the control message
    let fds_size = max_fds * mem::size_of::<RawFd>();
    let cmsg_space = unsafe { libc::CMSG_SPACE(fds_size as u32) };

    // Allocate control message buffer
    let mut cmsg_buf = vec![0u8; cmsg_space as usize];

    // Set up the iovec for receiving data
    let mut iov = libc::iovec {
        iov_base: data_buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: data_buf.len(),
    };

    // Set up the message header
    // Note: We use mem::zeroed() because musl's msghdr has private padding fields
    // that cannot be set with struct literal syntax.
    // msg_controllen type varies by platform (u32 on macOS/musl, usize on glibc)
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_name = std::ptr::null_mut();
    msg.msg_namelen = 0;
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cmsg_space as _;
    msg.msg_flags = 0;

    // Receive the message
    let sock_fd = socket.as_raw_fd();
    let ret = unsafe { libc::recvmsg(sock_fd, &mut msg, 0) };

    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    let data_len = ret as usize;

    // Extract file descriptors from the control message
    let mut received_fds = Vec::new();

    // SAFETY: We properly initialized the msg structure
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let cmsg_data = libc::CMSG_DATA(cmsg);
                // cmsg_len type varies by platform, cast to usize for arithmetic
                let cmsg_len_base = libc::CMSG_LEN(0) as usize;
                let fd_data_len = ((*cmsg).cmsg_len as usize).saturating_sub(cmsg_len_base);
                let num_fds = fd_data_len / mem::size_of::<RawFd>();

                for i in 0..num_fds {
                    let fd_ptr = (cmsg_data as *const RawFd).add(i);
                    let fd = *fd_ptr;
                    if fd >= 0 {
                        // Take ownership of the received fd
                        received_fds.push(OwnedFd::from_raw_fd(fd));
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }

    debug!(
        fd_count = received_fds.len(),
        data_len, "Received file descriptors via SCM_RIGHTS"
    );

    Ok((received_fds, data_len))
}

/// Send a PTY slave file descriptor to another process.
///
/// This is a convenience wrapper around `send_fds` specifically for PTY transfer.
/// It sends the slave FD along with the terminal size information encoded in the
/// data payload.
///
/// # Arguments
///
/// * `socket` - The Unix socket to send over
/// * `slave_fd` - The PTY slave file descriptor
/// * `cols` - Current terminal width
/// * `rows` - Current terminal height
///
/// # Wire Format
///
/// The data payload is encoded as: `cols:rows` (e.g., "80:24")
pub fn send_pty_slave<S: AsRawFd>(
    socket: &S,
    slave_fd: &impl AsFd,
    cols: u16,
    rows: u16,
) -> io::Result<()> {
    crate::validate_terminal_dimensions(cols, rows)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let data = format!("{}:{}", cols, rows);
    send_fds(socket, &[slave_fd.as_fd().as_raw_fd()], data.as_bytes())?;
    Ok(())
}

/// Receive a PTY slave file descriptor from another process.
///
/// This is a convenience wrapper around `recv_fds` specifically for PTY transfer.
/// It expects the sender to have used `send_pty_slave` to send the FD with size info.
///
/// # Arguments
///
/// * `socket` - The Unix socket to receive from
///
/// # Returns
///
/// A tuple of (slave_fd, cols, rows) containing:
/// - The received PTY slave as an OwnedFd
/// - The terminal width
/// - The terminal height
pub fn recv_pty_slave<S: AsRawFd>(socket: &S) -> io::Result<(OwnedFd, u16, u16)> {
    let mut data_buf = [0u8; 32];
    let (fds, data_len) = recv_fds(socket, 1, &mut data_buf)?;

    if fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "No file descriptor received",
        ));
    }

    // Parse the size data
    let size_str = std::str::from_utf8(&data_buf[..data_len])
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let (cols, rows) = parse_size_str(size_str)?;
    crate::validate_terminal_dimensions(cols, rows)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

    // Take the first fd (there should be exactly one)
    let mut fds = fds;
    let slave_fd = fds.remove(0);

    Ok((slave_fd, cols, rows))
}

/// Parse a size string in "cols:rows" format.
fn parse_size_str(s: &str) -> io::Result<(u16, u16)> {
    let parts: Vec<&str> = s.trim_matches('\0').split(':').collect();
    if parts.len() != 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid size format: expected 'cols:rows', got '{}'", s),
        ));
    }

    let cols: u16 = parts[0].parse().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid cols value: {}", e),
        )
    })?;

    let rows: u16 = parts[1].parse().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid rows value: {}", e),
        )
    })?;

    Ok((cols, rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Test basic PTY pair creation
    #[test]
    fn test_create_pty_pair() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        assert!(pair.master.as_raw_fd() >= 0);
        assert!(pair.slave.as_raw_fd() >= 0);
        assert_ne!(pair.master.as_raw_fd(), pair.slave.as_raw_fd());
    }

    /// Test PTY pair creation with various sizes
    #[test]
    fn test_create_pty_pair_various_sizes() {
        for (cols, rows) in [(80, 24), (120, 40), (200, 60), (40, 10)] {
            let pair = create_pty_pair(cols, rows).expect("Failed to create PTY pair");
            assert!(pair.master.as_raw_fd() >= 0);
            assert!(pair.slave.as_raw_fd() >= 0);
        }
    }

    /// Test PtyMasterHandle creation from owned fd
    #[tokio::test]
    async fn test_pty_master_handle_creation() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let handle = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");
        assert!(handle.as_raw_fd() >= 0);
    }

    /// Test PTY resize operation
    #[tokio::test]
    async fn test_pty_resize() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let handle = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        // Resize to new dimensions
        handle.resize(120, 40).expect("Failed to resize");

        // Verify the new size
        let (cols, rows) = handle.get_size().expect("Failed to get size");
        assert_eq!(cols, 120);
        assert_eq!(rows, 40);
    }

    /// Test PTY read/write by writing directly to slave from a thread
    #[tokio::test]
    async fn test_pty_read_write_basic() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");

        // Convert slave to std file for write in another thread
        let slave_dup = dup_fd(&pair.slave).expect("Failed to dup slave");
        drop(pair.slave);

        // Spawn a thread that writes to the slave side
        let write_thread = std::thread::spawn(move || {
            use std::io::Write;
            // SAFETY: We own this duplicated fd
            let mut slave_file = unsafe { std::fs::File::from_raw_fd(slave_dup.into_raw_fd()) };
            std::thread::sleep(Duration::from_millis(50));
            slave_file.write_all(b"hello from slave\n").expect("Failed to write");
            slave_file.flush().expect("Failed to flush");
        });

        let mut handle =
            PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        // Read from master with retry for EAGAIN (non-blocking fd)
        let mut buf = [0u8; 64];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut total_read = 0;

        while tokio::time::Instant::now() < deadline {
            match handle.read(&mut buf[total_read..]).await {
                Ok(0) => break, // EOF
                Ok(n) => {
                    total_read += n;
                    let output = String::from_utf8_lossy(&buf[..total_read]);
                    if output.contains("hello") {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    // Data not ready yet, wait a bit
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => panic!("Read error: {}", e),
            }
        }

        assert!(total_read > 0, "No data read from PTY");
        let output = String::from_utf8_lossy(&buf[..total_read]);
        assert!(
            output.contains("hello"),
            "Expected 'hello' in output, got: {}",
            output
        );

        write_thread.join().expect("Write thread panicked");
    }

    /// Test PTY bidirectional communication
    #[tokio::test]
    async fn test_pty_bidirectional() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");

        let slave_dup = dup_fd(&pair.slave).expect("Failed to dup slave");
        drop(pair.slave);

        let mut handle =
            PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        // Write from master to slave
        handle.write_all(b"master says hi\n").await.expect("Failed to write");

        // Read from slave side in a thread
        let read_thread = std::thread::spawn(move || {
            use std::io::Read;
            let mut slave_file = unsafe { std::fs::File::from_raw_fd(slave_dup.into_raw_fd()) };
            let mut buf = [0u8; 64];
            let n = slave_file.read(&mut buf).expect("Failed to read");
            String::from_utf8_lossy(&buf[..n]).to_string()
        });

        let result = read_thread.join().expect("Read thread panicked");
        assert!(
            result.contains("master"),
            "Expected 'master' in output, got: {}",
            result
        );
    }

    /// Test PTY split into read/write halves
    #[tokio::test]
    async fn test_pty_split() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");

        let slave_dup = dup_fd(&pair.slave).expect("Failed to dup slave");
        drop(pair.slave);

        let handle = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");
        let (mut reader, mut writer) = handle.split();

        // Spawn a thread that reads from slave and writes back
        let echo_thread = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut slave_file = unsafe { std::fs::File::from_raw_fd(slave_dup.into_raw_fd()) };
            let mut buf = [0u8; 64];
            // Read what master writes
            let n = slave_file.read(&mut buf).expect("Failed to read");
            // Echo it back
            slave_file.write_all(&buf[..n]).expect("Failed to write");
            slave_file.flush().expect("Failed to flush");
        });

        // Write from writer half
        writer.write_all(b"split test\n").await.expect("Failed to write");
        writer.flush().await.expect("Failed to flush");

        // Give the echo thread time to process
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Read the echo from reader half
        let mut buf = [0u8; 64];
        let result = tokio::time::timeout(Duration::from_secs(2), reader.read(&mut buf)).await;

        match result {
            Ok(Ok(n)) if n > 0 => {
                let output = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    output.contains("split"),
                    "Expected 'split' in output, got: {}",
                    output
                );
            }
            Ok(Ok(_)) => panic!("Read returned 0 bytes"),
            Ok(Err(e)) => panic!("Read error: {}", e),
            Err(_) => panic!("Read timed out"),
        }

        echo_thread.join().expect("Echo thread panicked");
    }

    /// Test dup_fd
    #[test]
    fn test_dup_fd() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let original_fd = pair.slave.as_raw_fd();
        let duped = dup_fd(&pair.slave).expect("Failed to dup fd");
        assert!(duped.as_raw_fd() >= 0);
        assert_ne!(duped.as_raw_fd(), original_fd);
    }

    /// Test resize from split halves
    #[tokio::test]
    async fn test_resize_from_split_halves() {
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let handle = PtyMasterHandle::from_owned_fd(pair.master).expect("Failed to create handle");

        let (reader, writer) = handle.split();

        // Resize from reader half
        reader.resize(100, 30).expect("Failed to resize from reader");

        // Resize from writer half
        writer.resize(120, 40).expect("Failed to resize from writer");
    }

    // ========================================================================
    // SCM_RIGHTS tests
    // ========================================================================

    /// Test basic SCM_RIGHTS fd transfer over Unix socket pair
    #[test]
    fn test_scm_rights_basic() {
        use std::os::unix::net::UnixStream;

        // Create a Unix socket pair
        let (sock_a, sock_b) = UnixStream::pair().expect("Failed to create socket pair");

        // Create a PTY to send
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");
        let original_slave_fd = pair.slave.as_raw_fd();

        // Send the slave fd over the socket
        let sent =
            send_fds(&sock_a, &[original_slave_fd], b"test_data").expect("Failed to send fds");
        assert!(sent > 0);

        // Receive the fd on the other end
        let mut data_buf = [0u8; 32];
        let (fds, data_len) = recv_fds(&sock_b, 1, &mut data_buf).expect("Failed to receive fds");

        // Verify we received one fd
        assert_eq!(fds.len(), 1, "Expected exactly one fd");

        // The received fd should be different from the original (it's a new fd in this process)
        let received_fd = fds[0].as_raw_fd();
        // Note: In the same process, the fds might be the same or different depending on
        // available fd numbers, but the important thing is that both are valid
        assert!(received_fd >= 0);

        // Verify the data was received
        let data_str = std::str::from_utf8(&data_buf[..data_len]).expect("Invalid UTF-8");
        assert_eq!(data_str, "test_data");
    }

    /// Test SCM_RIGHTS with multiple fds
    #[test]
    fn test_scm_rights_multiple_fds() {
        use std::os::unix::net::UnixStream;

        let (sock_a, sock_b) = UnixStream::pair().expect("Failed to create socket pair");

        // Create two PTY pairs
        let pair1 = create_pty_pair(80, 24).expect("Failed to create PTY pair 1");
        let pair2 = create_pty_pair(120, 40).expect("Failed to create PTY pair 2");

        // Send both slave fds
        let fds_to_send = [pair1.slave.as_raw_fd(), pair2.slave.as_raw_fd()];
        send_fds(&sock_a, &fds_to_send, b"two_fds").expect("Failed to send fds");

        // Receive on the other end
        let mut data_buf = [0u8; 32];
        let (fds, _data_len) = recv_fds(&sock_b, 2, &mut data_buf).expect("Failed to receive fds");

        assert_eq!(fds.len(), 2, "Expected exactly two fds");
        assert!(fds[0].as_raw_fd() >= 0);
        assert!(fds[1].as_raw_fd() >= 0);
    }

    /// Test SCM_RIGHTS error case: no fds provided
    #[test]
    fn test_scm_rights_no_fds_error() {
        use std::os::unix::net::UnixStream;

        let (sock_a, _sock_b) = UnixStream::pair().expect("Failed to create socket pair");

        let result = send_fds(&sock_a, &[], b"no_fds");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    /// Test SCM_RIGHTS error case: too many fds
    #[test]
    fn test_scm_rights_too_many_fds_error() {
        use std::os::unix::net::UnixStream;

        let (sock_a, _sock_b) = UnixStream::pair().expect("Failed to create socket pair");

        // Create more fds than allowed. Ordinary `/dev/null` descriptors are
        // enough here because this test exercises `send_fds` input validation,
        // not PTY creation. Using PTYs made the test depend on host PTY
        // availability and could fail with ENXIO before reaching the limit
        // check this test is meant to cover.
        let files: Vec<_> = (0..MAX_FDS_PER_MESSAGE + 1)
            .map(|_| std::fs::File::open("/dev/null").expect("Failed to open /dev/null"))
            .collect();

        let fds: Vec<_> = files.iter().map(|file| file.as_raw_fd()).collect();

        let result = send_fds(&sock_a, &fds, b"too_many");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    /// Test the PTY-specific convenience functions
    #[test]
    fn test_send_recv_pty_slave() {
        use std::os::unix::net::UnixStream;

        let (sock_a, sock_b) = UnixStream::pair().expect("Failed to create socket pair");

        // Create a PTY
        let pair = create_pty_pair(100, 30).expect("Failed to create PTY pair");

        // Send using the PTY-specific function
        send_pty_slave(&sock_a, &pair.slave, 100, 30).expect("Failed to send PTY slave");

        // Receive using the PTY-specific function
        let (slave_fd, cols, rows) = recv_pty_slave(&sock_b).expect("Failed to receive PTY slave");

        // Verify the received fd is valid
        assert!(slave_fd.as_raw_fd() >= 0);

        // Verify the size was correctly transmitted
        assert_eq!(cols, 100);
        assert_eq!(rows, 30);
    }

    /// Test that received PTY fd is actually functional
    #[test]
    fn test_scm_rights_fd_functional() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        let (sock_a, sock_b) = UnixStream::pair().expect("Failed to create socket pair");

        // Create a PTY
        let pair = create_pty_pair(80, 24).expect("Failed to create PTY pair");

        // Send the slave fd
        send_pty_slave(&sock_a, &pair.slave, 80, 24).expect("Failed to send PTY slave");

        // Take ownership of master (consume the OwnedFd)
        let master_fd = pair.master;
        // Drop original slave so we're testing the received one
        drop(pair.slave);

        // Receive the slave fd
        let (slave_fd, _, _) = recv_pty_slave(&sock_b).expect("Failed to receive PTY slave");

        // Write to master using the OwnedFd
        // SAFETY: We properly consume the OwnedFd here
        let mut master_file = unsafe { std::fs::File::from_raw_fd(master_fd.into_raw_fd()) };
        master_file.write_all(b"test message\n").expect("Failed to write to master");

        // Read from the received slave fd
        // SAFETY: We received this fd via SCM_RIGHTS
        let mut slave_file = unsafe { std::fs::File::from_raw_fd(slave_fd.into_raw_fd()) };
        let mut buf = [0u8; 64];
        let n = slave_file.read(&mut buf).expect("Failed to read from slave");

        let received = String::from_utf8_lossy(&buf[..n]);
        assert!(
            received.contains("test message"),
            "Expected 'test message' in '{}' (n={})",
            received,
            n
        );
    }

    /// The portable leader-pin proof must survive the child's exit and lapse
    /// only once the child is reaped.
    ///
    /// The middle state — exited but unreaped — is the one
    /// `ResidualPtyProcessGroup::refresh` depends on, and the one Darwin can
    /// express through neither `getpgid` nor `sysinfo`. The fixture's exit is
    /// observed through EOF on its piped stdout, which the kernel delivers
    /// when the last write end closes at process exit, so the assertion below
    /// runs inside the zombie window deterministically rather than after a
    /// hopeful sleep.
    #[test]
    fn an_exited_but_unreaped_child_still_pins_its_pid() {
        use std::io::Read as _;

        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn PID-pin fixture");
        let pid = child.id() as libc::pid_t;
        let mut stdout = child.stdout.take().expect("PID-pin fixture stdout");
        let mut drained = Vec::new();
        stdout
            .read_to_end(&mut drained)
            .expect("await PID-pin fixture exit through EOF");
        drop(stdout);

        assert!(
            pid_is_pinned_unreaped_child(pid),
            "an exited but unreaped direct child must still pin PID {pid}"
        );

        child.wait().expect("reap PID-pin fixture");
        assert!(
            !pid_is_pinned_unreaped_child(pid),
            "a reaped child must stop pinning PID {pid}"
        );
    }

    /// The proof must never claim a PID this process does not own as a child,
    /// because that is what would let a recycled process-group ID be signalled.
    #[test]
    fn a_pid_that_is_not_our_child_is_never_pinned() {
        // SAFETY: `getpid` takes no arguments and cannot fail.
        let own_pid = unsafe { libc::getpid() };
        assert!(
            !pid_is_pinned_unreaped_child(own_pid),
            "this process is not its own child"
        );
        assert!(!pid_is_pinned_unreaped_child(1), "init is never our child");
        assert!(
            !pid_is_pinned_unreaped_child(0),
            "PID 0 is not a signalable child"
        );
    }

    /// Spawn a direct child that owns its own session and process group, the
    /// ownership a PTY backend establishes and the only shape
    /// [`validated_pty_signal_target`] classifies as a group owner.
    fn spawn_session_leader(script: &str) -> std::process::Child {
        use std::os::unix::process::CommandExt as _;

        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", script])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        // SAFETY: `setsid` is async-signal-safe and runs in the freshly forked
        // child, which cannot already be a process-group leader.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.spawn().expect("spawn session-leader fixture")
    }

    /// The platform's own view of a process start time — the exact value
    /// [`ResidualPtyProcessGroup::identity_is_current`] compares against.
    fn observed_start_time(pid: libc::pid_t) -> Option<u64> {
        #[cfg(target_os = "linux")]
        {
            linux_process_snapshot(pid).ok().map(|snapshot| snapshot.start_time)
        }

        #[cfg(not(target_os = "linux"))]
        {
            System::new_all()
                .process(SysPid::from_u32(pid as u32))
                .map(|process| process.start_time())
        }
    }

    /// A command that exits before `capture` runs must still yield a tracker.
    ///
    /// `ResidualPtyProcessGroup::capture` is called at spawn time and a short
    /// fixture command (`true`, `sh -c "exit 0"`) outlives it by one to three
    /// milliseconds, while the non-Linux leader lookup is a full-system scan.
    /// Losing the tracker there degrades the recorder's `LocalDescendantScope`
    /// to `TrackerUnavailable`, which makes ACP `terminal/release` refuse every
    /// short-lived command. The exit is observed through EOF on the child's
    /// piped stdout — delivered when the last write end closes at process exit
    /// — so this runs inside the unreaped window deterministically rather than
    /// after a hopeful sleep.
    #[test]
    fn test_capture_of_a_just_exited_session_leader_still_yields_a_tracker() {
        use std::io::Read as _;

        let mut child = spawn_session_leader("exit 0");
        let pid = child.id();
        let mut stdout = child.stdout.take().expect("session-leader fixture stdout");
        let mut drained = Vec::new();
        stdout
            .read_to_end(&mut drained)
            .expect("await session-leader fixture exit through EOF");
        drop(stdout);

        let captured = ResidualPtyProcessGroup::capture(pid)
            .expect("a pinned, unreaped leader must not fail capture")
            .expect("a session-leading child must yield a process-group tracker");
        assert_eq!(
            captured.pgid, pid as libc::pid_t,
            "the tracker must scan the exited leader's own process group"
        );
        captured.terminate().expect("residual group retirement");

        child.wait().expect("reap session-leader fixture");
    }

    /// The unknown start time a zombie leader is captured with must never act
    /// as a wildcard. "Cannot be proven current" is the only safe reading,
    /// because that comparison is what stops a recycled process-group ID or a
    /// recycled PID from being signalled.
    #[test]
    fn test_an_unknown_start_time_never_proves_an_identity_current() {
        let mut child = spawn_session_leader("exec cat");
        let pid = child.id() as libc::pid_t;

        // The child is alive, so its start time IS observable. Wait for the
        // kernel to publish the post-`setsid` process group first, otherwise
        // the pgid comparison inside `identity_is_current` races the fixture.
        let deadline = Instant::now() + Duration::from_secs(10);
        let observed = loop {
            // SAFETY: `getpgid` only inspects the fixture's positive PID.
            if unsafe { libc::getpgid(pid) } == pid {
                if let Some(start_time) = observed_start_time(pid) {
                    break start_time;
                }
            }
            assert!(
                Instant::now() < deadline,
                "session-leader fixture never became observable"
            );
            std::thread::sleep(Duration::from_millis(10));
        };

        let group = ResidualPtyProcessGroup::from_leader(pid, None);
        assert!(
            !group.identity_is_current(&group.leader, true),
            "an unknown start time must never match an observed one"
        );
        let known = PtyProcessIdentity::capture(pid, Some(observed));
        assert!(
            group.identity_is_current(&known, true),
            "the same live leader with its observed start time must be current"
        );

        let _ = child.kill();
        child.wait().expect("reap session-leader fixture");
    }

    /// The exited-leader recovery is a narrow exception, not a bypass: any
    /// refusal that is not `ESRCH` stands, a PID this process does not hold as
    /// an unreaped child is never recovered, and the caller is never selected.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn test_an_exited_leader_is_recovered_only_for_a_pinned_esrch_child() {
        use std::io::Read as _;

        let esrch = || io::Error::from_raw_os_error(libc::ESRCH);

        // A reaped child no longer pins its PID, so its process-group ID could
        // have been recycled and the refusal has to stand.
        let mut reaped = spawn_session_leader("exit 0");
        let reaped_pid = reaped.id();
        let mut stdout = reaped.stdout.take().expect("session-leader fixture stdout");
        let mut drained = Vec::new();
        stdout.read_to_end(&mut drained).expect("await fixture exit through EOF");
        drop(stdout);
        reaped.wait().expect("reap session-leader fixture");
        assert!(
            ResidualPtyProcessGroup::capture_exited_leader(reaped_pid, esrch()).is_err(),
            "a reaped child no longer pins its process-group ID"
        );

        // A refusal that is not `ESRCH` is never second-guessed, even for a
        // live child that would otherwise qualify.
        let mut live = spawn_session_leader("exec cat");
        assert!(
            ResidualPtyProcessGroup::capture_exited_leader(
                live.id(),
                io::Error::from_raw_os_error(libc::EPERM),
            )
            .is_err(),
            "only an ESRCH refusal describes a just-exited leader"
        );
        let _ = live.kill();
        live.wait().expect("reap live session-leader fixture");

        // SAFETY: `getpid` takes no arguments and cannot fail.
        let own_pid = unsafe { libc::getpid() } as u32;
        assert!(
            ResidualPtyProcessGroup::capture_exited_leader(own_pid, esrch()).is_err(),
            "this process is never its own child"
        );
    }

    /// Test parse_size_str helper function
    #[test]
    fn test_parse_size_str() {
        // Valid cases
        assert_eq!(parse_size_str("80:24").unwrap(), (80, 24));
        assert_eq!(parse_size_str("120:40").unwrap(), (120, 40));
        assert_eq!(parse_size_str("1:1").unwrap(), (1, 1));

        // With null bytes (as might come from socket recv)
        assert_eq!(parse_size_str("80:24\0\0\0").unwrap(), (80, 24));

        // Invalid cases
        assert!(parse_size_str("80").is_err()); // Missing rows
        assert!(parse_size_str("80:24:extra").is_err()); // Too many parts
        assert!(parse_size_str("abc:24").is_err()); // Non-numeric cols
        assert!(parse_size_str("80:xyz").is_err()); // Non-numeric rows
        assert!(parse_size_str("").is_err()); // Empty string
    }
}
