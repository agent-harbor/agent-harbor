// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-tree discovery and identity-checked signalling for macOS.
//!
//! macOS offers no containment boundary: there is no cgroup equivalent, no
//! `pidfd`, and no Job Object. The only durable relationship between a spawned
//! root and the processes it creates is the **PPID link**, so that is what this
//! module walks.
//!
//! Two properties make the walk usable as the basis of a termination
//! primitive:
//!
//! 1. **A `setsid()` call does not break a PPID link.** Leaving the session and
//!    the process group is exactly the evasion that defeats `killpg`; it is not
//!    an evasion of a PPID walk. This is why the container built on this module
//!    does not signal process groups — see [`super`] for the full argument.
//! 2. **Identity is (PID, start time), never PID alone.** Every process this
//!    module records carries the start time observed when it was discovered,
//!    and every signal is preceded by a fresh check that the PID still names a
//!    process with that start time. A PID recycled between discovery and
//!    delivery therefore cannot receive a signal meant for its predecessor.
//!
//! # Known limitation
//!
//! `start_time` is reported by `sysinfo` at **one-second resolution** on macOS
//! (it is seconds since the Unix epoch). Two processes can therefore share an
//! identity if a PID is recycled onto a new process inside the same wall-clock
//! second in which the original was observed. macOS allocates PIDs sequentially
//! up to `kern.maxproc`, so recycling requires the whole PID space to wrap
//! within that second, which no realistic workload achieves. The stronger
//! primitive would be `proc_pidinfo(PROC_PIDTBSDINFO)`, whose `pbi_start_tvsec`
//! /`pbi_start_tvusec` pair is microsecond-resolution; it is deliberately not
//! used here so that this module and `ah_mux_ah::AhPane::kill` agree on exactly
//! what "the same process" means.
//!
//! # Cost
//!
//! Discovery needs the whole process table (a child's parent link is only
//! visible from the child), so [`ProcessTable::capture`] is a full scan.
//! Re-validating one PID before a signal is not, and uses a targeted refresh.
//! Both deliberately request [`ProcessRefreshKind::new()`], which still yields
//! PID, parent PID, start time and status while skipping the CPU, memory, disk
//! and executable-path lookups a `System::new_all()` would perform per process.
//!
//! Even so a full scan reads every process on the host (one `sysctl` per
//! process), so it grows with the machine, and a watchdog that repeated it
//! every tick for every tree it guards held an agent wrapper at a core on a
//! busy host. Only the paths that go on to *signal* need the table. Observing
//! a tree — [`walk_descendants`] — asks the kernel for the children of the
//! processes it already knows (`proc_listchildpids`) and identifies each with
//! `proc_pidinfo`, which costs the size of the tree, not of the machine.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use nix::sys::signal::Signal;
use nix::unistd::Pid;
use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

/// A process recorded together with enough information to recognise it later.
///
/// `depth` is the number of PPID hops from the container root and exists so a
/// tree can be signalled leaves-first: killing a parent before its children
/// would reparent the children to `launchd` and lose the links the rest of the
/// sweep depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    /// The process ID.
    pub pid: u32,
    /// Start time in seconds since the Unix epoch, as reported by `sysinfo`.
    ///
    /// Paired with [`Self::pid`] this distinguishes a process from a later one
    /// that reused its PID. See the module docs for the resolution caveat.
    pub start_time: u64,
    /// Number of PPID hops from the container root (the root itself is `0`).
    pub depth: usize,
}

/// How many full process-table scans [`ProcessTable::capture`] has made in this
/// process. A diagnostic: it lets a test, or a status line, prove that a
/// periodic observer is not rescanning the machine.
static TABLE_SCANS: AtomicU64 = AtomicU64::new(0);

/// The number of full process-table scans this process has made so far.
#[must_use]
pub fn process_table_scans() -> u64 {
    TABLE_SCANS.load(Ordering::Relaxed)
}

/// A point-in-time view of the process table.
///
/// Held explicitly rather than re-captured per lookup so that a tree walk sees
/// one consistent snapshot: a table refreshed in the middle of a walk can
/// report a parent that has already exited and make the walk drop a subtree it
/// had every right to find.
pub struct ProcessTable {
    system: System,
    /// PPID -> child PIDs, built once at capture time.
    ///
    /// Present so that walking `k` roots costs one table scan rather than `k`.
    /// [`ProcessTable::refresh_pid`] deliberately does **not** update it: that
    /// call exists to re-check one process immediately before signalling it,
    /// and rebuilding the index there would make every signal a full scan for
    /// no gain, since the sweep's membership was already decided.
    children_by_parent: HashMap<u32, Vec<u32>>,
}

impl ProcessTable {
    /// Capture the full process table.
    #[must_use]
    pub fn capture() -> Self {
        TABLE_SCANS.fetch_add(1, Ordering::Relaxed);
        let mut system = System::new();
        // macOS: sysinfo reads the process table through libproc, not /proc, and
        // this walk is the tree observer's own (RA-M6 leaves macOS as it is).
        #[allow(clippy::disallowed_methods)]
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::new());

        let mut children_by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, process) in system.processes() {
            let Some(parent) = process.parent() else {
                continue;
            };
            // PID 0 and PID 1 are the kernel task and `launchd`. A link that
            // claims either as a child is nonsense, and following it would let
            // a later sweep target the whole machine.
            let child = pid.as_u32();
            if !is_signallable_pid(child) {
                continue;
            }
            children_by_parent.entry(parent.as_u32()).or_default().push(child);
        }
        for children in children_by_parent.values_mut() {
            children.sort_unstable();
            children.dedup();
        }

        Self {
            system,
            children_by_parent,
        }
    }

    /// Refresh only `pid`, dropping it from the table if it has since exited.
    ///
    /// Used immediately before signal delivery, where the question is about one
    /// process and a full rescan would be both slow and no more accurate.
    pub fn refresh_pid(&mut self, pid: u32) {
        // macOS: sysinfo reads the process table through libproc, not /proc, and
        // this walk is the tree observer's own (RA-M6 leaves macOS as it is).
        #[allow(clippy::disallowed_methods)]
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[SysPid::from_u32(pid)]),
            true,
            ProcessRefreshKind::new(),
        );
    }

    /// Look up the start time of `pid`, if it names a live, non-zombie process.
    ///
    /// A zombie is reported as absent: it holds a PID but cannot run code and
    /// cannot receive a signal, so treating it as a live container member would
    /// make [`crate::ContainedProcess::wait_empty`] hang forever on a child
    /// whose parent simply has not reaped it yet.
    #[must_use]
    pub fn start_time_of(&self, pid: u32) -> Option<u64> {
        let process = self.system.process(SysPid::from_u32(pid))?;
        if process.status() == ProcessStatus::Zombie {
            return None;
        }
        Some(process.start_time())
    }

    /// Whether `identity` still names the exact process it was captured from.
    #[must_use]
    pub fn is_current(&self, identity: &ProcessIdentity) -> bool {
        if !is_signallable_pid(identity.pid) {
            return false;
        }
        self.start_time_of(identity.pid) == Some(identity.start_time)
    }

    /// Build a [`ProcessIdentity`] for `pid` at `depth`, if it is live.
    #[must_use]
    pub fn identify(&self, pid: u32, depth: usize) -> Option<ProcessIdentity> {
        Some(ProcessIdentity {
            pid,
            start_time: self.start_time_of(pid)?,
            depth,
        })
    }

    /// Collect `root` and every descendant reachable from it by PPID links.
    ///
    /// The result is ordered **deepest-first**, which is the order
    /// [`signal_tree`] must use. Returns an empty vector when `root` is no
    /// longer the process it was captured from, since in that case every link
    /// that could be followed would belong to some unrelated process.
    #[must_use]
    pub fn descendants_of(&self, root: &ProcessIdentity) -> Vec<ProcessIdentity> {
        self.descendants_of_all(std::slice::from_ref(root))
    }

    /// Collect every root in `roots` plus everything reachable from any of them.
    ///
    /// Taking several roots at once is what lets a container keep tracking a
    /// helper that daemonized away from the root: once the helper has been
    /// observed, it becomes a root of the next walk in its own right, so
    /// processes it creates *after* being reparented are still discovered. A
    /// root that is no longer the process it was captured from contributes
    /// nothing, since every link below it would belong to something unrelated.
    ///
    /// The result is ordered **deepest-first**, which is the order
    /// [`signal_tree`] must use, and contains no duplicates.
    #[must_use]
    pub fn descendants_of_all(&self, roots: &[ProcessIdentity]) -> Vec<ProcessIdentity> {
        let mut identities: Vec<ProcessIdentity> = Vec::new();
        let mut seen: HashMap<u32, usize> = HashMap::new();
        let mut frontier: Vec<(u32, usize)> = Vec::new();

        for root in roots {
            if !self.is_current(root) || seen.contains_key(&root.pid) {
                continue;
            }
            seen.insert(root.pid, root.depth);
            frontier.push((root.pid, root.depth));
            identities.push(root.clone());
        }

        while let Some((pid, depth)) = frontier.pop() {
            let Some(children) = self.children_by_parent.get(&pid) else {
                continue;
            };
            for &child in children {
                // A cycle is impossible in a well-formed table, but a table
                // assembled from a racing kernel is not guaranteed well-formed
                // and an unguarded walk would not terminate.
                if seen.contains_key(&child) {
                    continue;
                }
                let Some(identity) = self.identify(child, depth + 1) else {
                    continue;
                };
                seen.insert(child, depth + 1);
                frontier.push((child, depth + 1));
                identities.push(identity);
            }
        }

        sort_deepest_first(&mut identities);
        identities
    }
}

/// The start time of `pid` (`proc_pidinfo`, `pbi_start_tvsec`: the value
/// `sysinfo` reports) if it names a live, non-zombie process. One syscall for
/// one process; see the module docs.
fn live_start_time(pid: u32) -> Option<u64> {
    live_start_and_parent(pid).map(|(start_time, _)| start_time)
}

/// [`live_start_time`] with the parent PID the kernel reports for `pid`.
fn live_start_and_parent(pid: u32) -> Option<(u64, u32)> {
    let raw = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: proc_bsdinfo is plain data, and zeroed is a valid value of it.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is a proc_bsdinfo of exactly `size` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            raw,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::addr_of_mut!(info).cast(),
            size,
        )
    };
    (written == size && info.pbi_status != libc::SZOMB)
        .then_some((info.pbi_start_tvsec, info.pbi_ppid))
}

/// The direct children of `pid` (`proc_listchildpids`, libproc.h), which
/// answers the number of PIDs it wrote. The buffer grows while it comes back
/// full, so a wide parent is listed whole.
///
/// Public because a caller sometimes has to start a walk at **its own**
/// children rather than at a process it spawned. [`walk_descendants`] and
/// [`ProcessTable::descendants_of_all`] both drop a root that is not
/// [`is_signallable_pid`], and the calling process never is — deliberately,
/// so no sweep can signal itself — so a walk cannot be rooted at `getpid()`.
/// Asking for its children and rooting the walk at those is the way to
/// enumerate "everything below me", which is what
/// `ah_safety_harness::bounded_macos` needs in order to refuse a case opened
/// while another case's processes are still alive.
#[must_use]
pub fn child_pids(pid: u32) -> Vec<u32> {
    let Ok(raw) = libc::pid_t::try_from(pid) else {
        return Vec::new();
    };
    let mut capacity = 16usize;
    loop {
        let mut pids: Vec<libc::pid_t> = vec![0; capacity];
        let bytes = (capacity * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: the buffer holds `capacity` PIDs, `bytes` bytes.
        let count = unsafe { libc::proc_listchildpids(raw, pids.as_mut_ptr().cast(), bytes) };
        let Ok(count) = usize::try_from(count) else {
            return Vec::new();
        };
        if count < capacity || capacity >= 1 << 16 {
            pids.truncate(count.min(capacity));
            return pids.into_iter().filter_map(|pid| u32::try_from(pid).ok()).collect();
        }
        capacity *= 2;
    }
}

/// Whether `identity` still names the exact process it was captured from,
/// asked of the kernel about that one process rather than of a table.
#[must_use]
pub fn is_current_now(identity: &ProcessIdentity) -> bool {
    is_signallable_pid(identity.pid) && live_start_time(identity.pid) == Some(identity.start_time)
}

/// [`ProcessTable::identify`] without the table: build an identity for `pid`
/// at `depth` from **one** kernel read, or `None` when it is not a live,
/// signallable process (a zombie included).
///
/// The table's `identify` is the right tool when a caller is already holding
/// a snapshot, and the wrong one on a hot path: [`ProcessTable::capture`]
/// scans the whole machine, which on a busy host takes long enough that a
/// process the caller is asking about can exit while the scan runs. A
/// container adopting a child it has just spawned is exactly that path —
/// measured on an m4 under load ~150, where the scan outlived short launches
/// and the adoption then found nothing to adopt.
///
/// It is also the companion the live-walk family was missing:
/// [`is_current_now`] and [`walk_descendants`] read the kernel directly, and
/// an identity for them to start from had to come from a snapshot.
#[must_use]
pub fn identify_now(pid: u32, depth: usize) -> Option<ProcessIdentity> {
    if !is_signallable_pid(pid) {
        return None;
    }
    Some(ProcessIdentity {
        pid,
        start_time: live_start_time(pid)?,
        depth,
    })
}

/// [`ProcessTable::descendants_of_all`] without the table: every root in
/// `roots` that is still the process it was captured as, plus everything
/// reachable from them by PPID links, deepest-first and without duplicates.
///
/// Asks the kernel for the children of each process found, so the cost is the
/// size of the tree (a few syscalls per member), not of the machine. The
/// result is a walk of live links as they are read, not one snapshot, which
/// is the right trade for an observer that only ever adds to what it knows;
/// anything about to be *signalled* is re-checked against its identity first
/// ([`signal_identity`]).
#[must_use]
pub fn walk_descendants(roots: &[ProcessIdentity]) -> Vec<ProcessIdentity> {
    let mut identities: Vec<ProcessIdentity> = Vec::new();
    let mut seen: HashMap<u32, usize> = HashMap::new();
    let mut frontier: Vec<(u32, u64, usize)> = Vec::new();

    for root in roots {
        if !is_current_now(root) || seen.contains_key(&root.pid) {
            continue;
        }
        seen.insert(root.pid, root.depth);
        frontier.push((root.pid, root.start_time, root.depth));
        identities.push(root.clone());
    }

    while let Some((pid, start_time, depth)) = frontier.pop() {
        let children = child_pids(pid);
        // A parent that died and whose PID was reused while it was listed
        // would hand us a stranger's children.
        if live_start_time(pid) != Some(start_time) {
            continue;
        }
        for child in children {
            // The same guards as the table walk: PID 0 and 1 are never
            // members, and a revisited PID would loop a racing kernel's view.
            if !is_signallable_pid(child) || seen.contains_key(&child) {
                continue;
            }
            // A child whose PID was reused since it was listed is no longer
            // this parent's.
            let Some((start_time, parent)) = live_start_and_parent(child) else {
                continue;
            };
            if parent != pid {
                continue;
            }
            seen.insert(child, depth + 1);
            frontier.push((child, start_time, depth + 1));
            identities.push(ProcessIdentity {
                pid: child,
                start_time,
                depth: depth + 1,
            });
        }
    }

    sort_deepest_first(&mut identities);
    identities
}

/// Order identities so that leaves are signalled before their parents.
///
/// Ties are broken by PID purely to make the order deterministic, which is what
/// lets tests assert on it.
pub fn sort_deepest_first(identities: &mut [ProcessIdentity]) {
    identities
        .sort_by(|left, right| right.depth.cmp(&left.depth).then_with(|| left.pid.cmp(&right.pid)));
}

/// Whether `pid` may ever be the target of a signal from this process.
///
/// Excludes the kernel task (0), `launchd` (1) and the calling process itself.
/// Signalling PID 0 would mean "every process in my process group" and
/// signalling PID 1 would mean "the machine", so both must be rejected before
/// any `kill(2)` call rather than being relied upon to fail.
#[must_use]
pub fn is_signallable_pid(pid: u32) -> bool {
    pid > 1 && pid != std::process::id()
}

/// Outcome of attempting to deliver one signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalOutcome {
    /// The signal was delivered.
    Delivered,
    /// The target was already gone, or was never a legal target. Not an error:
    /// a process that exited before the sweep reached it is the desired state.
    Absent,
    /// The signal could not be delivered because the caller lacks permission.
    PermissionDenied,
}

/// Deliver `signal` to `identity`, but only if it is still the same process.
///
/// The liveness check is redone against `table` immediately before the
/// `kill(2)` call, so a snapshot taken earlier in the sweep can never be
/// applied to a process that has since taken over the PID.
pub fn signal_identity(
    table: &mut ProcessTable,
    identity: &ProcessIdentity,
    signal: Signal,
) -> SignalOutcome {
    if !is_signallable_pid(identity.pid) {
        return SignalOutcome::Absent;
    }
    table.refresh_pid(identity.pid);
    if !table.is_current(identity) {
        return SignalOutcome::Absent;
    }

    // `pid` is positive and validated above, so this can never be read by the
    // kernel as a process-group or broadcast target.
    let Ok(raw) = i32::try_from(identity.pid) else {
        return SignalOutcome::Absent;
    };
    match nix::sys::signal::kill(Pid::from_raw(raw), signal) {
        Ok(()) => SignalOutcome::Delivered,
        Err(nix::errno::Errno::ESRCH) => SignalOutcome::Absent,
        Err(nix::errno::Errno::EPERM) => SignalOutcome::PermissionDenied,
        Err(_) => SignalOutcome::Absent,
    }
}

/// Deliver `signal` to every identity, deepest-first.
///
/// `identities` must already be ordered deepest-first (see
/// [`sort_deepest_first`]); this function does not reorder, because callers
/// pass slices they have already filtered and reordering here would silently
/// undo that.
///
/// Returns `true` if any delivery was refused for lack of permission, which the
/// caller must surface rather than reporting a successful kill.
pub fn signal_tree(
    table: &mut ProcessTable,
    identities: &[ProcessIdentity],
    signal: Signal,
) -> bool {
    let mut permission_denied = false;
    for identity in identities {
        if signal_identity(table, identity, signal) == SignalOutcome::PermissionDenied {
            permission_denied = true;
        }
    }
    permission_denied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(process_state)]
    fn pid_zero_and_one_and_self_are_never_signallable() {
        assert!(
            !is_signallable_pid(0),
            "PID 0 means the caller's process group"
        );
        assert!(!is_signallable_pid(1), "PID 1 is launchd");
        assert!(
            !is_signallable_pid(std::process::id()),
            "must not signal self"
        );
        assert!(is_signallable_pid(std::process::id() + 1_000_000));
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn the_current_process_is_visible_in_a_captured_table() {
        let table = ProcessTable::capture();
        let me = std::process::id();
        assert!(
            table.start_time_of(me).is_some(),
            "the capturing process must appear in its own process table"
        );
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn identity_does_not_match_a_different_start_time() {
        let table = ProcessTable::capture();
        let me = std::process::id();
        let Some(start_time) = table.start_time_of(me) else {
            panic!("self must be present in the process table");
        };
        let real = ProcessIdentity {
            pid: me,
            start_time,
            depth: 0,
        };
        // `is_current` filters the caller's own PID, so compare through
        // `start_time_of` to exercise the start-time comparison itself.
        assert_eq!(table.start_time_of(real.pid), Some(real.start_time));
        assert_ne!(
            table.start_time_of(real.pid),
            Some(real.start_time.wrapping_add(1)),
            "a mismatched start time must not be accepted as the same process"
        );
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn sorting_puts_the_deepest_processes_first() {
        let mut identities = vec![
            ProcessIdentity {
                pid: 10,
                start_time: 0,
                depth: 0,
            },
            ProcessIdentity {
                pid: 30,
                start_time: 0,
                depth: 2,
            },
            ProcessIdentity {
                pid: 20,
                start_time: 0,
                depth: 1,
            },
            ProcessIdentity {
                pid: 25,
                start_time: 0,
                depth: 2,
            },
        ];
        sort_deepest_first(&mut identities);
        let order: Vec<(usize, u32)> =
            identities.iter().map(|identity| (identity.depth, identity.pid)).collect();
        assert_eq!(order, vec![(2, 25), (2, 30), (1, 20), (0, 10)]);
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn a_stale_identity_is_never_signalled() {
        let mut table = ProcessTable::capture();
        let me = std::process::id();
        let Some(start_time) = table.start_time_of(me) else {
            panic!("self must be present in the process table");
        };
        // Same PID, wrong start time: this is precisely the PID-reuse case, and
        // it must be rejected even though the PID is live.
        let stale = ProcessIdentity {
            pid: me,
            start_time: start_time.wrapping_add(7),
            depth: 0,
        };
        assert_eq!(
            signal_identity(&mut table, &stale, Signal::SIGTERM),
            SignalOutcome::Absent
        );
        // And the caller's own live identity is refused as well, so a sweep can
        // never terminate the process running it.
        let live = ProcessIdentity {
            pid: me,
            start_time,
            depth: 0,
        };
        assert_eq!(
            signal_identity(&mut table, &live, Signal::SIGTERM),
            SignalOutcome::Absent
        );
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn descendants_of_a_dead_root_are_empty() {
        let table = ProcessTable::capture();
        // A PID that is live but whose recorded start time is wrong stands in
        // for a root that exited and had its PID reused.
        let Some(start_time) = table.start_time_of(std::process::id()) else {
            panic!("self must be present in the process table");
        };
        let stale = ProcessIdentity {
            pid: std::process::id(),
            start_time: start_time.wrapping_add(11),
            depth: 0,
        };
        assert!(table.descendants_of(&stale).is_empty());
    }
}
