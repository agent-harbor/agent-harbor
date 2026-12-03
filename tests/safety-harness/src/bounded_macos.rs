// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 7 on macOS: every case runs under a wall-clock limit, and its
//! process tree is reaped by walking PPID links.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § Testing, layer 7;
//! `specs/Agent-Anti-Halting.md` § "macOS: Process-Tree Snapshot
//! Termination" is normative for the termination algorithm.
//!
//! # What this is the counterpart of
//!
//! The Linux tier ([`crate::bounded`]) has two boundaries to choose from, a
//! cgroup and `PR_SET_CHILD_SUBREAPER`, and it prefers the cgroup because a
//! double-forking, `setsid()`-ing descendant cannot leave one. macOS has
//! **neither**: no cgroups, no `pidfd`, no Job Object, and no subreaper. So
//! there is no containment *boundary* on this platform at all, and saying
//! otherwise in an evidence log would be the worst outcome available.
//!
//! What macOS does offer is the PPID link, which `setsid()` does not break,
//! and `ah_proc_contain::macos` already implements the termination built on
//! it: walk the links from a root, deepest-first, and signal each process
//! only after re-checking its PID **and start time**, so a recycled PID
//! cannot receive a signal meant for its predecessor. This tier is that
//! walker, rooted at the harness process, with the harness's wall clock and
//! the harness's survivor check around it.
//!
//! Each launch is additionally put in its own process group
//! (`setpgid(0, 0)` before `exec`, in `crate::die_with_the_harness`), which
//! is what `ah_proc_contain::macos` does for the same reason: it keeps a
//! stray group signal off the invoking shell. The group is **not** what
//! reaps a case.
//!
//! # What is weaker here, stated plainly
//!
//! - **Not escape-proof.** A descendant that double-forks between two
//!   observations is unreachable. The tier reports
//!   [`ContainmentTier::ProcessGroupOnly`], whose three predicates
//!   (`supports_atomic_freeze`, `is_escape_proof`,
//!   `requires_pid_enumeration`) are each correct for this walker, and
//!   [`Containment::describe`] says so in the evidence.
//! - **No atomic freeze**, so a case cannot be stopped before it is
//!   enumerated.
//! - **No parent-death signal.** Linux carries `PR_SET_PDEATHSIG` into every
//!   launch, so a `SIGKILL`ed harness cannot leave the workload behind.
//!   macOS has no equivalent, and the `stale` sweep that cleans up after a
//!   killed run is Linux-only too (it reads `/proc`). A harness killed
//!   outright on macOS therefore CAN leave a process and a temporary
//!   directory behind, and that is recorded rather than papered over.
//!
//! # What fails closed
//!
//! - A process table that cannot see the harness's own process
//!   ([`Containment::detect`]): the walker would be blind, so no case may run.
//! - A case opened while another case's processes are still alive, which
//!   would make "every descendant is this case's" untrue. Checked, not
//!   assumed — the same precondition the Linux subreaper tier checks.
//!
//!   This is also the reason a case is **one per process at a time**: the
//!   tier's boundary is "every living descendant of the harness process", so
//!   two harnesses in one process cannot each have a case. `cargo nextest`
//!   runs every test in its own process, which is how this repository runs
//!   its tests, so the constraint is invisible there. Under a thread-parallel
//!   runner (`cargo test` without `--test-threads=1`) the second case is
//!   refused with the message above rather than silently reaping the first
//!   one's tree — a refusal a reader can act on, which is what fail-closed
//!   means here.
//! - An [`BoundedCase::adopt`] whose pid is not among the harness's living
//!   descendants.
//! - A case still holding processes after the kill budget
//!   ([`crate::case::CaseReport::survivors`] non-empty).
//! - A kill refused for lack of permission, which is reported rather than
//!   counted as a successful reap.
//!
//! The wall clock is a watchdog thread, not a check at the end: a case whose
//! own loop is wedged must still have its process tree killed at the limit,
//! so that the test runner reports the layer's verdict rather than its own
//! "time limit exceeded".

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_proc_contain::ContainmentTier;
use ah_proc_contain::macos::tree::{
    ProcessIdentity, ProcessTable, child_pids, identify_now, is_signallable_pid, signal_tree,
    sort_deepest_first, walk_descendants,
};
use nix::sys::signal::Signal;

pub use crate::case::CaseReport;
use crate::case::{KILL_BUDGET, TERM_GRACE, WATCHDOG_JOIN_BUDGET, WATCHDOG_TICK};

/// Layer 7's facility on macOS: the PPID-walked process tree below the
/// harness process, and the evidence of what that is and is not.
///
/// # The walk is rooted at the harness's CHILDREN, not at the harness
///
/// [`walk_descendants`] drops any root that is not
/// [`ah_proc_contain::macos::tree::is_signallable_pid`], and the calling
/// process never is — deliberately, so that no sweep can signal itself. A
/// walk rooted at `getpid()` therefore comes back **empty**, which would make
/// every case look contained and every precondition look satisfied. So the
/// roots are taken from
/// [`ah_proc_contain::macos::tree::child_pids`]`(getpid())` each time they
/// are needed, and the walk starts one level down.
///
/// Measured the hard way: the first version of this module kept one
/// `ProcessIdentity` for the harness and rooted every walk at it, and all
/// five of this module's tests failed with "the harness process is no longer
/// the process layer 7 was detected against" — `is_current_now` was false
/// for the harness's own pid, not because the process had gone but because
/// the walker refuses to consider it at all.
pub struct Containment {
    /// The harness process's own pid, for the evidence line only. Never a
    /// walk root; see the type's documentation.
    harness: u32,
}

impl fmt::Debug for Containment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Containment").field("harness", &self.harness).finish()
    }
}

impl Containment {
    /// The strongest boundary this machine offers, or a reason there is none.
    ///
    /// # Errors
    ///
    /// The process table cannot see the harness's own process, so the walker
    /// has no root and no case can be reaped.
    pub fn detect() -> Result<Self, String> {
        let table = ProcessTable::capture();
        let pid = std::process::id();
        // The one thing that must hold for the walker to work at all: the
        // kernel can be asked about this process. `identify` reads its start
        // time, which is what every later identity comparison rests on.
        table.identify(pid, 0).ok_or_else(|| {
            format!(
                "the macOS process table does not list this harness process (pid {pid}), so the \
                 PPID walker cannot be anchored and a case's process tree could not be reaped. \
                 Layer 7 has no other boundary on this platform: macOS offers no cgroup, no \
                 pidfd, no Job Object and no subreaper"
            )
        })?;
        Ok(Self { harness: pid })
    }

    /// The containment tier in force.
    ///
    /// [`ContainmentTier::ProcessGroupOnly`] names the containment
    /// *boundary* macOS makes available, which is the honest answer: no
    /// atomic freeze, not escape-proof, PID enumeration required. The
    /// termination this tier performs is stronger than the name suggests
    /// (see the module docs), and [`Self::describe`] is where the evidence
    /// says which is which.
    pub fn tier(&self) -> ContainmentTier {
        ContainmentTier::ProcessGroupOnly
    }

    /// The directory every case's boundary is created under: none, on a
    /// platform with no boundary objects.
    pub fn base(&self) -> Option<&Path> {
        None
    }

    /// One line for the harness evidence, naming the tier so a log can never
    /// be read as claiming a boundary this platform does not have.
    pub fn describe(&self) -> String {
        format!(
            "layer 7: process-tree containment below pid {} (macOS has no cgroup, pidfd, \
             Job Object or subreaper, so each case's tree is reaped by walking PPID links \
             deepest-first with every process identified by pid AND start time; each launch is \
             put in its own process group. NOT escape-proof: a descendant that double-forks \
             between two observations is unreachable, and the tree cannot be frozen. There is \
             also no parent-death signal here, so a harness killed outright can leave a \
             process behind)\n",
            self.harness
        )
    }

    /// Open a bounded case named `name`, which may run for at most `limit`.
    ///
    /// # Errors
    ///
    /// The harness still has living descendants, so this case's reap would
    /// take them too (and leaving them would hide a survivor).
    pub fn open(&self, name: &str, limit: Duration) -> Result<BoundedCase, String> {
        let alive = living_descendants_of_harness();
        if !alive.is_empty() {
            return Err(format!(
                "cannot open case `{name}`: this process still has living descendants {:?}, so \
                 reaping the case would reap them too (and leaving them would hide a \
                 survivor). The previous case was not reaped",
                alive.iter().map(|identity| identity.pid).collect::<Vec<_>>()
            ));
        }
        let state = Arc::new(CaseState {
            expired: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            adopted: Mutex::new(Vec::new()),
            permission_denied: AtomicBool::new(false),
        });
        let watchdog = {
            let state = Arc::clone(&state);
            let deadline = Instant::now() + limit;
            std::thread::spawn(move || {
                while !state.finished.load(Ordering::SeqCst) {
                    if Instant::now() >= deadline {
                        state.expired.store(true, Ordering::SeqCst);
                        // The tree is killed here, not reported later: a case
                        // whose own loop is wedged must still stop.
                        state.kill_now();
                        return;
                    }
                    std::thread::sleep(WATCHDOG_TICK);
                }
            })
        };
        Ok(BoundedCase {
            name: name.to_string(),
            limit,
            started: Instant::now(),
            state,
            watchdog: Some(watchdog),
        })
    }
}

/// Everything reachable from `roots` that is still alive, deepest-first.
///
/// Deepest-first is the order [`signal_tree`] requires: killing a parent
/// before its children reparents them to `launchd` and loses the links the
/// rest of the sweep depends on. [`walk_descendants`] already returns that
/// order; the sort is kept because the caller filters the list first.
fn living_from(roots: &[ProcessIdentity]) -> Vec<ProcessIdentity> {
    let mut found = walk_descendants(roots);
    sort_deepest_first(&mut found);
    found
}

/// Every live process below the harness: its children, plus everything
/// reachable from them.
///
/// The children are asked for by pid each time rather than remembered,
/// because the point of the question is to notice processes that appeared
/// since it was last asked. They are the walk's roots because the harness
/// itself cannot be one — see [`Containment`].
fn living_descendants_of_harness() -> Vec<ProcessIdentity> {
    living_from(&harness_children())
}

/// The harness's live children, as identities, with **no process-table
/// scan**.
///
/// This is on the adoption path, which runs microseconds after a spawn, so it
/// has to be cheap: `child_pids` is one syscall and `identify_now` is one
/// kernel read per child. An earlier version captured a `ProcessTable` here
/// instead, and that is a scan of the whole machine — on this host, under
/// load ~150, it took longer than a short launch lived, so the launch had
/// already become a zombie by the time the scan finished, no identity could
/// be built for it, the member list came back empty, and `adopt` failed with
/// "pid N is not one of this process's living descendants ([])". Two tests
/// caught it and a third did not, because whether it fires depends on how
/// fast the launch exits.
fn harness_children() -> Vec<ProcessIdentity> {
    child_pids(std::process::id())
        .into_iter()
        .filter_map(|pid| identify_now(pid, 1))
        .collect()
}

/// Shared between a case and its watchdog.
struct CaseState {
    expired: AtomicBool,
    finished: AtomicBool,
    /// The identities the case adopted, each a root of the walk.
    adopted: Mutex<Vec<ProcessIdentity>>,
    /// Whether a signal was ever refused for lack of permission. A refused
    /// kill must not be reported as a successful reap.
    permission_denied: AtomicBool,
}

impl CaseState {
    /// Every process the case holds: what it adopted, plus everything
    /// reachable from those, plus the harness's live children and their
    /// descendants.
    ///
    /// Both sets of roots, because each catches what the other misses. The
    /// adopted identities keep a descendant that has since daemonized away
    /// from its parent reachable — once a process has been observed it is a
    /// root in its own right. The harness's live children catch a process
    /// the case started without adopting it, which an adopted-only walk
    /// would never see; a case opens with none alive, so anything below the
    /// harness is this case's.
    ///
    /// What neither catches is a descendant that double-forked between two
    /// observations, which is the escape this platform cannot close and
    /// which [`Containment::describe`] records.
    fn members(&self) -> Vec<ProcessIdentity> {
        let mut roots: Vec<ProcessIdentity> = self.adopted.lock().expect("adopted lock").clone();
        for identity in harness_children() {
            if !roots.iter().any(|root| root.pid == identity.pid) {
                roots.push(identity);
            }
        }
        living_from(&roots)
    }

    fn signal_members(&self, signal: Signal) {
        let members = self.members();
        if members.is_empty() {
            return;
        }
        let mut table = ProcessTable::capture();
        if signal_tree(&mut table, &members, signal) {
            self.permission_denied.store(true, Ordering::SeqCst);
        }
    }

    /// Kill everything the case holds, now.
    fn kill_now(&self) {
        self.signal_members(Signal::SIGKILL);
    }

    /// Ask everything the case holds to exit.
    fn reap_now(&self) {
        self.signal_members(Signal::SIGTERM);
    }
}

/// One case's wall clock and reap. Dropping it reaps whatever is left.
pub struct BoundedCase {
    name: String,
    limit: Duration,
    started: Instant,
    state: Arc<CaseState>,
    watchdog: Option<std::thread::JoinHandle<()>>,
}

impl fmt::Debug for BoundedCase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundedCase")
            .field("name", &self.name)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl BoundedCase {
    /// The case's cgroup: none on macOS. Present so a caller can ask the
    /// same question on both platforms.
    pub fn cgroup(&self) -> Option<&Path> {
        None
    }

    /// Whether the wall-clock limit has already fired.
    pub fn timed_out(&self) -> bool {
        self.state.expired.load(Ordering::SeqCst)
    }

    /// How much of the limit is left, if any.
    pub fn remaining(&self) -> Option<Duration> {
        self.limit.checked_sub(self.started.elapsed())
    }

    /// Record `pid` as part of this case's tree, and **verify** that it is
    /// one of the harness's living descendants.
    ///
    /// There is nothing to move on this platform: a case's tree is defined
    /// by its PPID links, and the launch is already a child of the harness.
    /// What the adoption adds is a second root for the walk, so a descendant
    /// that later daemonizes away from the launch is still reached — and the
    /// verification, which is what makes "the case is contained" a
    /// measurement rather than an assumption.
    ///
    /// # Errors
    ///
    /// `pid` is not among the harness's living descendants.
    pub fn adopt(&self, pid: u32) -> Result<(), String> {
        let members = self.state.members();
        if let Some(identity) = members.iter().find(|identity| identity.pid == pid).cloned() {
            self.state.adopted.lock().expect("adopted lock").push(identity);
            return Ok(());
        }
        // Not a member. Three reasons, and only one of them is a failure.
        //
        // `pid 0`, `pid 1` and this process itself are never legitimate case
        // members — `is_signallable_pid` refuses them so that no sweep can
        // ever target the caller, its process group or the machine — so a
        // caller naming one has made a mistake and is told so.
        if !is_signallable_pid(pid) {
            return Err(format!(
                "pid {pid} is the kernel task, launchd or this process itself, which can never \
                 be a case member (`ah_proc_contain::macos::tree::is_signallable_pid`), so the \
                 process-tree tier will not adopt it"
            ));
        }
        // A pid that is **gone** is not a containment failure: a process that
        // has exited cannot escape, and there is nothing left to reap.
        // Adoption runs microseconds after a spawn, and a launch that fails
        // or finishes immediately really can be a zombie by then — every
        // identity function refuses a zombie, by design, so it is absent
        // from the walk.
        if identify_now(pid, 1).is_none() {
            return Ok(());
        }
        // Alive, signallable, and not below this process: the one case that
        // means the case would believe it contained something it could not
        // reap.
        Err(format!(
            "pid {pid} is alive and is not one of this process's living descendants ({:?}), so \
             the process-tree tier cannot reap it with the case",
            members.iter().map(|identity| identity.pid).collect::<Vec<_>>()
        ))
    }

    /// Every pid the case's tree currently holds.
    ///
    /// # Errors
    ///
    /// Never: the walk reports what it can reach. The signature matches the
    /// Linux tier's, where reading a cgroup can fail.
    pub fn members(&self) -> Result<Vec<u32>, String> {
        Ok(self.state.members().iter().map(|identity| identity.pid).collect())
    }

    /// Require that every process in `pids` is part of this case's tree.
    /// Used after a case's tree has had time to fork, so a descendant that
    /// escaped the adoption window is still caught.
    ///
    /// # Errors
    ///
    /// A pid the walk cannot reach from the case's roots.
    pub fn verify_tree_is_contained(&self, pids: &[u32]) -> Result<(), String> {
        let members = self.members()?;
        let escaped: Vec<u32> = pids.iter().copied().filter(|pid| !members.contains(pid)).collect();
        if escaped.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "pid(s) {escaped:?} are not held by the case's boundary (members {members:?})"
            ))
        }
    }

    /// Reap the case: `SIGTERM` the tree, give it [`TERM_GRACE`], then kill
    /// whatever is left and wait out [`KILL_BUDGET`].
    pub fn finish(mut self) -> CaseReport {
        let mut report = self.reap();
        // `reap` may already have put a reason there (a signal refused for
        // lack of permission). A watchdog that would not stop is the louder
        // of the two, because it means a thread of this process is still
        // able to kill a tree after the case is over, so it wins.
        if let Some(stalled) = self.stop_watchdog() {
            report.watchdog = Some(stalled);
        }
        report
    }

    /// Stop the watchdog thread within [`WATCHDOG_JOIN_BUDGET`], returning
    /// the reason if it would not stop.
    ///
    /// `reap` sets `finished` before this is called, so the thread's next
    /// tick returns. The budget is here because an unbounded `join` on a
    /// harness teardown path cannot time out, and a wait that cannot fail
    /// cannot be reported.
    fn stop_watchdog(&mut self) -> Option<String> {
        let watchdog = self.watchdog.take()?;
        ah_proc_contain::join_within(
            watchdog,
            WATCHDOG_JOIN_BUDGET,
            &format!("case `{}`'s layer-7 watchdog thread", self.name),
        )
        .err()
    }

    fn reap(&self) -> CaseReport {
        self.state.finished.store(true, Ordering::SeqCst);
        let adopted = self
            .state
            .adopted
            .lock()
            .expect("adopted lock")
            .iter()
            .map(|identity| identity.pid)
            .collect();
        self.state.reap_now();
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            if self.state.members().is_empty() {
                break;
            }
            std::thread::sleep(WATCHDOG_TICK);
        }
        if !self.state.members().is_empty() {
            self.state.kill_now();
        }
        let deadline = Instant::now() + KILL_BUDGET;
        let mut survivors;
        loop {
            survivors = self.members().unwrap_or_default();
            if survivors.is_empty() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(WATCHDOG_TICK);
        }
        CaseReport {
            name: self.name.clone(),
            elapsed: self.started.elapsed(),
            limit: self.limit,
            timed_out: self.state.expired.load(Ordering::SeqCst),
            survivors,
            adopted,
            // A refused signal is a layer-7 failure of its own: the tree may
            // be alive and this process cannot do anything about it.
            watchdog: self.state.permission_denied.load(Ordering::SeqCst).then(|| {
                format!(
                    "a signal to case `{}`'s process tree was refused for lack of permission, \
                     so the tree cannot be proven reaped",
                    self.name
                )
            }),
        }
    }
}

impl Drop for BoundedCase {
    fn drop(&mut self) {
        // `finish` consumed the case in the normal path; this is the panic
        // path, where the tree must still go.
        if !self.state.finished.load(Ordering::SeqCst) {
            let _ = self.reap();
        }
        let stalled = self.stop_watchdog();
        if let Some(reason) = stalled {
            // Fail closed: a watchdog that will not stop is a layer-7
            // failure, and the only way a `Drop` can report one is to make
            // the test fail. Suppressed while already unwinding, where a
            // second panic would abort the process and lose the first
            // failure's message.
            assert!(std::thread::panicking(), "{reason}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sleeping child, started so a case has a tree to reap, bounded so it
    /// cannot outlive the test even if every reap fails.
    fn spawn_sleeper() -> std::process::Child {
        std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a sleeper")
    }

    /// Layer 7 is detected, and the evidence names the tier and its
    /// weaknesses rather than claiming a boundary macOS does not have.
    #[test]
    fn containment_is_detected_and_the_evidence_names_the_tier() {
        let containment = Containment::detect().expect("the process-tree tier");
        assert_eq!(containment.tier(), ContainmentTier::ProcessGroupOnly);
        assert!(containment.base().is_none());
        let evidence = containment.describe();
        assert!(evidence.contains("process-tree containment"), "{evidence}");
        assert!(evidence.contains("NOT escape-proof"), "{evidence}");
        assert!(evidence.contains("no parent-death signal"), "{evidence}");
    }

    /// A case contains the process it adopts, reports it as a member, and
    /// reaps it; the report is then a passing verdict.
    #[test]
    fn a_case_contains_adopts_and_reaps() {
        let containment = Containment::detect().expect("the process-tree tier");
        let case = containment.open("adopt", Duration::from_secs(30)).expect("open a case");
        let mut child = spawn_sleeper();
        let pid = child.id();
        case.adopt(pid).expect("adopt the child");
        assert!(case.members().expect("members").contains(&pid));
        case.verify_tree_is_contained(&[pid]).expect("the child is in the tree");
        let report = case.finish();
        report.verdict().expect("a contained case");
        assert!(report.adopted.contains(&pid), "{report:?}");
        assert!(report.survivors.is_empty(), "{report:?}");
        // The child is gone; `wait` only collects the status the reap left.
        let _ = child.wait();
    }

    /// The wall clock kills the tree and the verdict says so, rather than
    /// leaving the runner to report an unexplained timeout.
    #[test]
    fn the_wall_clock_kills_the_tree() {
        let containment = Containment::detect().expect("the process-tree tier");
        let case = containment.open("clock", Duration::from_millis(200)).expect("open a case");
        let mut child = spawn_sleeper();
        case.adopt(child.id()).expect("adopt the child");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !case.timed_out() && Instant::now() < deadline {
            std::thread::sleep(WATCHDOG_TICK);
        }
        assert!(case.timed_out(), "the watchdog never fired");
        let report = case.finish();
        let error = report.verdict().expect_err("a case that overran its limit");
        assert!(error.contains("wall-clock limit"), "{error}");
        assert!(report.survivors.is_empty(), "{report:?}");
        let _ = child.wait();
    }

    /// A case opened over a live one is refused: its reap would take the
    /// other case's tree, and leaving it would hide a survivor.
    #[test]
    fn a_case_opened_over_a_live_one_is_refused() {
        let containment = Containment::detect().expect("the process-tree tier");
        let first = containment.open("first", Duration::from_secs(30)).expect("open a case");
        let mut child = spawn_sleeper();
        first.adopt(child.id()).expect("adopt the child");
        let error = containment
            .open("second", Duration::from_secs(30))
            .expect_err("a case opened over a live one");
        assert!(error.contains("living descendants"), "{error}");
        first.finish().verdict().expect("the first case reaps cleanly");
        let _ = child.wait();
        containment
            .open("third", Duration::from_secs(30))
            .expect("a case after the reap");
    }

    /// A pid that is not a descendant cannot be adopted, so a case can never
    /// report containment of something it could not reap.
    #[test]
    fn an_uncontained_pid_is_refused() {
        let containment = Containment::detect().expect("the process-tree tier");
        let case = containment.open("stranger", Duration::from_secs(30)).expect("open a case");
        // `launchd` is alive, is not a descendant of this process, and is
        // never signalled by the walker.
        // `launchd` is alive and is not a descendant of this process. It is
        // also one of the three pids the walker refuses outright, so the
        // refusal names that rather than the member list.
        let error = case.adopt(1).expect_err("adopted launchd");
        assert!(error.contains("can never be a case member"), "{error}");
        // And a pid that IS signallable but is not below this process: the
        // harness's own parent, which is alive throughout the test.
        let parent = u32::try_from(unsafe { libc::getppid() }).expect("a parent pid");
        let error = case.adopt(parent).expect_err("adopted a non-descendant");
        assert!(error.contains("living descendants"), "{error}");
        case.finish().verdict().expect("an empty case reaps cleanly");
    }
}
