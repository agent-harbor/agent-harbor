// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 7: every case runs under `ah-proc-contain` with a wall-clock limit,
//! and its process tree is reaped on exit.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § Testing, layer 7.
//!
//! # Why a cgroup, and why the harness drives it directly
//!
//! The thing that has to be bounded is not one process. A case launches
//! `sbx-helper`, which forks a PID-namespace init, which runs a shell, which
//! starts the scenario mock and `exec`s the real Claude Code, which spawns
//! its own helpers. Killing the root of that is not enough: `sbx-helper`'s
//! namespace teardown handles its own descendants, but a case that wedges
//! *before* the sandbox starts, or a helper the case started beside it,
//! leaves processes holding the harness's temporary directory open — and the
//! next case then measures a stub log a survivor is still writing to.
//!
//! A cgroup is the only boundary on Linux that a double-forking,
//! `setsid()`-ing descendant cannot leave, so layer 7 is a cgroup per case:
//! [`Containment`] owns one `ah-proc-contain` cgroup factory and each
//! [`BoundedCase`] is one cgroup under it.
//!
//! The harness drives `ah_proc_contain::linux::cgroup`'s primitives rather
//! than `ProcessContainer::spawn`, for one reason: a case's root process is a
//! **PTY child**. Claude Code only draws its safety prompt on a terminal, so
//! the case opens a PTY and lets `portable-pty` fork the child with
//! `setsid()` + `TIOCSCTTY`; `ProcessContainer::spawn` takes a
//! [`std::process::Command`] and cannot produce a controlling terminal. So
//! the case spawns, then [`BoundedCase::adopt`]s the child into the cgroup
//! — and `adopt` **verifies** the move by reading the child's own
//! `/proc/<pid>/cgroup`, so "the case is contained" is a measurement rather
//! than an assumption.
//!
//! # When there is no delegated cgroup
//!
//! A cgroup is the preferred boundary and not always an available one. An
//! unprivileged process can only create a cgroup inside a subtree systemd
//! delegated to it, and an **ssh session scope** is not delegated: a test run
//! over ssh in a guest sits in `user-<uid>.slice/session-N.scope`, which is
//! root-owned, and the delegated `user@<uid>.service` is its *sibling* — so
//! moving a process there would need write access to their common ancestor,
//! which is root's too.
//!
//! So layer 7 has a second tier, and it is still `ah-proc-contain`:
//! [`Containment::Subreaper`] holds `PR_SET_CHILD_SUBREAPER` for the whole
//! establishment and reaps each case with
//! `ah_proc_contain::linux::process_tree`'s identity-validated descendant
//! walker. On Linux that is materially stronger than a process group, which is
//! what the first draft of this module refused to fall back to: subreaper
//! adoption **retains** a double-forked descendant after `setsid()` — it
//! becomes this process's child instead of `init`'s — so the walker still
//! sees it. What it gives up against a cgroup is atomicity: a process that
//! forks between two observations is caught at the next one rather than
//! frozen.
//!
//! The tier is recorded in the harness evidence either way, so a log can
//! never be read as claiming the stronger one.
//!
//! # What fails closed
//!
//! - Neither tier available at all ([`Containment::detect`]).
//! - A cgroup v2 that is mounted but not writable *and* a subreaper that
//!   cannot be acquired.
//! - An `adopt` whose verification does not find the process where the tier
//!   says it must be — in the case's cgroup, or among this process's own
//!   living descendants.
//! - A case opened while another case's processes are still alive, which
//!   would make the subreaper tier's "every descendant is this case's"
//!   untrue. It is checked, not assumed.
//! - A case still holding processes after the kill budget
//!   ([`CaseReport::survivors`] non-empty).
//!
//! The wall clock is a watchdog thread, not a check at the end: a case whose
//! own loop is wedged must still have its process tree killed at the limit,
//! so that the test runner reports the layer's verdict rather than its own
//! "time limit exceeded".

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_proc_contain::ContainmentTier;
use ah_proc_contain::linux::cgroup::detect::{
    CgroupCapabilities, cgroup_freeze_available, cgroup_kill_available, cgroup_v2_available,
    cgroup_v2_writable,
};
use ah_proc_contain::linux::cgroup::kill::{kill_cgroup_atomic, signal_cgroup_processes};

/// The cgroup v2 mount point.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// How long a case's tree gets after `SIGTERM` before `SIGKILL`.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// How long the kernel then gets to finish the tree off.
const KILL_BUDGET: Duration = Duration::from_secs(5);

/// How often the watchdog looks at the clock.
const WATCHDOG_TICK: Duration = Duration::from_millis(100);

/// How long the watchdog thread gets to notice the case is finished and
/// return. It polls `finished` every [`WATCHDOG_TICK`], so this is two
/// orders of magnitude more than it needs; it exists so that the wait is
/// bounded BY CONSTRUCTION rather than by an argument about the loop, which
/// is the property this harness is required to have.
const WATCHDOG_JOIN_BUDGET: Duration = Duration::from_secs(10);

/// Layer 7's facility: the strongest boundary this machine offers, and the
/// evidence of which one it is.
pub enum Containment {
    /// A cgroup subtree the harness owns, under the delegated cgroup of the
    /// test process itself. Escape-proof: a double-forking, `setsid()`-ing
    /// descendant cannot leave a cgroup.
    Cgroup {
        /// The cgroup every case's cgroup is created under.
        base: PathBuf,
        /// What the detection saw.
        capabilities: CgroupCapabilities,
        /// The tier the capabilities add up to.
        tier: ContainmentTier,
    },
    /// `PR_SET_CHILD_SUBREAPER` plus `ah-proc-contain`'s identity-validated
    /// descendant walker. Used where no cgroup can be created — an ssh
    /// session scope is not a delegated subtree — and recorded as such.
    Subreaper {
        /// Held for the whole establishment: while it is, a descendant that
        /// double-forks and `setsid()`s is reparented to this process rather
        /// than to `init`, so the walker still sees it.
        _subreaper: Arc<ah_proc_contain::retirement::Subreaper>,
    },
}

// `Subreaper` is a scoped `prctl` and carries no `Debug`, so this is written
// out rather than derived.
impl fmt::Debug for Containment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cgroup {
                base,
                capabilities,
                tier,
            } => f
                .debug_struct("Containment::Cgroup")
                .field("base", base)
                .field("capabilities", capabilities)
                .field("tier", tier)
                .finish(),
            Self::Subreaper { .. } => f.write_str("Containment::Subreaper"),
        }
    }
}

impl Containment {
    /// The strongest tier this machine offers, or a refusal naming both
    /// failures.
    ///
    /// A cgroup first: it is the only boundary a `setsid()`-ing descendant
    /// cannot leave. The subreaper second, because it is still an answer and
    /// a much better one than nothing. Never a process group, and never a
    /// silent pass.
    pub fn detect() -> Result<Self, String> {
        let cgroup = Self::detect_cgroup();
        match cgroup {
            Ok(containment) => Ok(containment),
            Err(cgroup_error) => match ah_proc_contain::retirement::Subreaper::acquire() {
                Ok(subreaper) => Ok(Self::Subreaper {
                    _subreaper: Arc::new(subreaper),
                }),
                Err(subreaper_error) => Err(format!(
                    "neither tier of layer 7 is available on this machine, so no case can have \
                     its process tree reaped: no writable cgroup v2 ({cgroup_error}), and \
                     PR_SET_CHILD_SUBREAPER could not be acquired ({subreaper_error})"
                )),
            },
        }
    }

    /// The cgroup tier: a subtree under the test process's **own** cgroup,
    /// because an unprivileged user cannot create one at the root of the
    /// hierarchy and cannot move a process into a sibling of its own subtree
    /// either (that needs write access to their common ancestor).
    fn detect_cgroup() -> Result<Self, String> {
        let own = own_cgroup_path()?;
        let base = own.join("ah-safety-cases");
        if base.exists() {
            // A previous harness in this same cgroup may have been killed
            // outright -- `kill -9`, or nextest's own slow-timeout -- after
            // it had opened a case. Nothing was alive to issue that case's
            // `cgroup.kill`, and `PR_SET_PDEATHSIG` binds only the harness's
            // DIRECT children, so a grandchild behind `sbx-helper` can still
            // be running. Reap those here, before this establishment opens
            // anything of its own.
            reap_stale_cases(&base);
        } else {
            std::fs::create_dir_all(&base)
                .map_err(|e| format!("cannot create the cgroup {}: {e}", base.display()))?;
        }
        // Composed from `ah-proc-contain`'s individual probes rather than
        // from its `detect_capabilities`, deliberately. That function also
        // runs `clone_into_cgroup_available`, which asks the kernel about
        // `CLONE_INTO_CGROUP` by *issuing* `clone3` — and `clone3` with a
        // null stack is the fork-like form, so the probe creates a child
        // that returns inside the probe. A stray duplicate of the harness
        // process would drop this establishment's temporary root while the
        // original is still using it, which is exactly the failure that
        // found that defect (now fixed, and pinned by
        // `the_clone3_probe_does_not_fork_its_caller` in that crate). Layer 7
        // does not need the answer: it adopts a PTY child it spawned itself,
        // never a `clone3`-into-cgroup one. So it does not ask.
        let capabilities = CgroupCapabilities {
            cgroup_v2_available: cgroup_v2_available(Path::new(CGROUP_ROOT)),
            cgroup_v2_writable: cgroup_v2_writable(Path::new(CGROUP_ROOT), &base),
            freeze_available: cgroup_freeze_available(&base),
            kill_available: cgroup_kill_available(&base),
            clone_into_cgroup_available: false,
        };
        let tier = if capabilities.has_full_containment() {
            ContainmentTier::FullContainment
        } else if capabilities.has_partial_containment() {
            ContainmentTier::PartialContainment
        } else {
            ContainmentTier::ProcessGroupOnly
        };
        if tier == ContainmentTier::ProcessGroupOnly {
            let _ = std::fs::remove_dir(&base);
            return Err(format!("cgroup v2 is not usable here ({capabilities:?})"));
        }
        Ok(Self::Cgroup {
            base,
            capabilities,
            tier,
        })
    }

    /// The containment tier in force. The subreaper tier reports
    /// [`ContainmentTier::PartialContainment`]: it retains a double-forked
    /// descendant but cannot freeze the tree.
    pub fn tier(&self) -> ContainmentTier {
        match self {
            Self::Cgroup { tier, .. } => *tier,
            Self::Subreaper { .. } => ContainmentTier::PartialContainment,
        }
    }

    /// The cgroup every case's cgroup is created under, on the cgroup tier.
    pub fn base(&self) -> Option<&Path> {
        match self {
            Self::Cgroup { base, .. } => Some(base),
            Self::Subreaper { .. } => None,
        }
    }

    /// One line for the harness evidence, naming the tier so a log can never
    /// be read as claiming the stronger one.
    pub fn describe(&self) -> String {
        match self {
            Self::Cgroup {
                base,
                capabilities,
                tier,
            } => format!(
                "layer 7: {} under {} (freeze={}, cgroup.kill={})\n",
                match tier {
                    ContainmentTier::FullContainment => "full cgroup v2 containment",
                    ContainmentTier::PartialContainment => "partial cgroup v2 containment",
                    ContainmentTier::ProcessGroupOnly => "process group only",
                },
                base.display(),
                capabilities.freeze_available,
                capabilities.kill_available
            ),
            Self::Subreaper { .. } => "layer 7: subreaper containment (no delegated cgroup v2 \
                                       here, so each case's tree is reaped through \
                                       PR_SET_CHILD_SUBREAPER and ah-proc-contain's \
                                       identity-validated descendant walker; a descendant that \
                                       double-forks is retained, but the tree cannot be \
                                       frozen)\n"
                .to_string(),
        }
    }

    /// Open a bounded case named `name`, which may run for at most `limit`.
    pub fn open(&self, name: &str, limit: Duration) -> Result<BoundedCase, String> {
        let kind = match self {
            Self::Cgroup { base, .. } => {
                let safe: String =
                    name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
                let unique = uuid::Uuid::new_v4().simple().to_string();
                let path = base.join(format!("{safe}-{}-{}", std::process::id(), &unique[..8]));
                std::fs::create_dir(&path)
                    .map_err(|e| format!("create the case cgroup {}: {e}", path.display()))?;
                CaseKind::Cgroup { path }
            }
            Self::Subreaper { .. } => {
                // The subreaper tier reaps "every living descendant of this
                // process", which is only the case's tree while nothing else
                // of ours is alive. That is a precondition, so it is checked
                // rather than assumed.
                let alive = living_descendants();
                if !alive.is_empty() {
                    return Err(format!(
                        "cannot open case `{name}` on the subreaper tier: this process still \
                         has living descendants {alive:?}, so reaping the case would reap \
                         them too (and leaving them would hide a survivor). The previous case \
                         was not reaped"
                    ));
                }
                CaseKind::Subreaper
            }
        };
        let state = Arc::new(CaseState {
            kind,
            expired: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            adopted: Mutex::new(Vec::new()),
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
                        state.kind.kill_now();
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

/// Which boundary one case is held in.
#[derive(Debug)]
enum CaseKind {
    /// The case's own cgroup.
    Cgroup { path: PathBuf },
    /// Every living descendant of the harness process, which on this tier is
    /// the case's tree and nothing else (checked when the case is opened).
    Subreaper,
}

impl CaseKind {
    /// The processes the case holds.
    fn members(&self) -> Result<Vec<u32>, String> {
        match self {
            Self::Cgroup { path } => {
                let procs = path.join("cgroup.procs");
                let body = std::fs::read_to_string(&procs)
                    .map_err(|e| format!("read {}: {e}", procs.display()))?;
                Ok(body.lines().filter_map(|line| line.trim().parse().ok()).collect())
            }
            Self::Subreaper => Ok(living_descendants()),
        }
    }

    /// Kill everything the case holds, now.
    fn kill_now(&self) {
        match self {
            Self::Cgroup { path } => {
                let _ = kill_cgroup_atomic(path);
                let _ = signal_cgroup_processes(path, libc::SIGKILL);
            }
            Self::Subreaper => {
                let _ = ah_proc_contain::linux::process_tree::ProcessTree::of_this_process().stop(
                    &|_| true,
                    &ah_proc_contain::linux::process_tree::Escalation {
                        term_grace: Duration::from_millis(0),
                        kill_grace: KILL_BUDGET,
                    },
                    None,
                );
            }
        }
    }

    /// Ask everything the case holds to exit, then kill what is left.
    fn reap_now(&self) {
        match self {
            Self::Cgroup { path } => {
                let _ = signal_cgroup_processes(path, libc::SIGTERM);
            }
            Self::Subreaper => {
                let _ = ah_proc_contain::linux::process_tree::ProcessTree::of_this_process().stop(
                    &|_| true,
                    &ah_proc_contain::linux::process_tree::Escalation {
                        term_grace: TERM_GRACE,
                        kill_grace: KILL_BUDGET,
                    },
                    None,
                );
            }
        }
    }
}

/// Every living descendant of this process, in PID order.
fn living_descendants() -> Vec<u32> {
    ah_proc_contain::linux::process_tree::ProcessTree::of_this_process()
        .living_descendants()
        .iter()
        .map(ah_proc_contain::linux::process_tree::Descendant::pid)
        .collect()
}

/// Shared between a case and its watchdog.
#[derive(Debug)]
struct CaseState {
    kind: CaseKind,
    expired: AtomicBool,
    finished: AtomicBool,
    adopted: Mutex<Vec<u32>>,
}

/// One case's boundary and wall clock. Dropping it reaps whatever is left.
#[derive(Debug)]
pub struct BoundedCase {
    name: String,
    limit: Duration,
    started: Instant,
    state: Arc<CaseState>,
    watchdog: Option<std::thread::JoinHandle<()>>,
}

/// How a bounded case ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseReport {
    /// The case's name.
    pub name: String,
    /// Wall-clock time the case took.
    pub elapsed: Duration,
    /// The limit it ran under.
    pub limit: Duration,
    /// Whether the watchdog fired (and therefore killed the tree).
    pub timed_out: bool,
    /// Processes still in the case's cgroup after the kill budget. Any entry
    /// here is a layer-7 failure.
    pub survivors: Vec<u32>,
    /// Pids the case adopted into its cgroup.
    pub adopted: Vec<u32>,
    /// Why the case's watchdog thread could not be stopped within its
    /// budget, if it could not. `Some` is a layer-7 failure.
    pub watchdog: Option<String>,
}

impl CaseReport {
    /// The layer-7 verdict: a case that overran its limit, or left a
    /// process behind, has not been contained.
    pub fn verdict(&self) -> Result<(), String> {
        if self.timed_out {
            return Err(format!(
                "case `{}` exceeded its {}s wall-clock limit and its process tree was killed",
                self.name,
                self.limit.as_secs()
            ));
        }
        if !self.survivors.is_empty() {
            return Err(format!(
                "case `{}` left {} process(es) alive after the kill budget: {:?}",
                self.name,
                self.survivors.len(),
                self.survivors
            ));
        }
        if let Some(reason) = &self.watchdog {
            return Err(format!(
                "case `{}` could not be shut down: {reason}",
                self.name
            ));
        }
        Ok(())
    }
}

impl BoundedCase {
    /// The case's cgroup, on the cgroup tier.
    pub fn cgroup(&self) -> Option<&Path> {
        match &self.state.kind {
            CaseKind::Cgroup { path } => Some(path),
            CaseKind::Subreaper => None,
        }
    }

    /// Whether the wall-clock limit has already fired.
    pub fn timed_out(&self) -> bool {
        self.state.expired.load(Ordering::SeqCst)
    }

    /// How much of the limit is left, if any.
    pub fn remaining(&self) -> Option<Duration> {
        self.limit.checked_sub(self.started.elapsed())
    }

    /// Put `pid` and its future descendants under this case's boundary, and
    /// **verify** that it is there.
    ///
    /// On the cgroup tier the pid is moved into the case's cgroup and the
    /// move is read back from the process's own `/proc/<pid>/cgroup`. On the
    /// subreaper tier there is nothing to move — the process is already this
    /// process's child, which is what the subreaper makes load-bearing — so
    /// the verification is that it really is one of this process's living
    /// descendants.
    ///
    /// Either way the verification is a measurement: an unverified `adopt`
    /// would let a case believe it was contained when it was not.
    ///
    /// Children the process created between its `fork` and this call are not
    /// moved on the cgroup tier — a cgroup is inherited at fork, not
    /// retroactively. Callers adopt immediately after spawning, before the
    /// child can be scheduled far enough to fork;
    /// [`Self::verify_tree_is_contained`] re-checks the whole tree
    /// afterwards.
    pub fn adopt(&self, pid: u32) -> Result<(), String> {
        match &self.state.kind {
            CaseKind::Cgroup { path } => {
                let procs = path.join("cgroup.procs");
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&procs)
                    .map_err(|e| format!("open {}: {e}", procs.display()))?;
                write!(file, "{pid}")
                    .and_then(|()| file.flush())
                    .map_err(|e| format!("move pid {pid} into {}: {e}", path.display()))?;
                drop(file);
                let seen = process_cgroup(pid)?;
                let want = path
                    .strip_prefix(CGROUP_ROOT)
                    .map(|p| format!("/{}", p.display()))
                    .unwrap_or_else(|_| path.display().to_string());
                if seen != want {
                    return Err(format!(
                        "pid {pid} reports cgroup {seen:?} after being moved into {want:?}, so \
                         the case is not contained"
                    ));
                }
            }
            CaseKind::Subreaper => {
                let alive = living_descendants();
                if !alive.contains(&pid) {
                    return Err(format!(
                        "pid {pid} is not one of this process's living descendants \
                         ({alive:?}), so the subreaper tier cannot reap it with the case"
                    ));
                }
            }
        }
        self.state.adopted.lock().expect("adopted lock").push(pid);
        Ok(())
    }

    /// Every pid the case's boundary currently holds.
    pub fn members(&self) -> Result<Vec<u32>, String> {
        self.state.kind.members()
    }

    /// Require that every process in `pids` is in this case's cgroup. Used
    /// after a case's tree has had time to fork, so a descendant that
    /// escaped the adoption window is still caught.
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
        report.watchdog = self.stop_watchdog();
        self.remove_boundary();
        report
    }

    /// Stop the watchdog thread within [`WATCHDOG_JOIN_BUDGET`], returning
    /// the reason if it would not stop.
    ///
    /// `reap` sets `finished` before this is called, so the thread's next
    /// tick returns. The budget is here because an unbounded `join` on a
    /// harness teardown path is how this harness once parked 22 processes in
    /// `futex_do_wait` for days: a wait that cannot time out cannot fail,
    /// and a wait that cannot fail cannot be reported.
    fn stop_watchdog(&mut self) -> Option<String> {
        let watchdog = self.watchdog.take()?;
        ah_proc_contain::join_within(
            watchdog,
            WATCHDOG_JOIN_BUDGET,
            &format!("case `{}`'s layer-7 watchdog thread", self.name),
        )
        .err()
    }

    /// Remove the case's cgroup, once empty. A no-op on the subreaper tier.
    fn remove_boundary(&self) {
        if let CaseKind::Cgroup { path } = &self.state.kind {
            // The kernel refuses `rmdir` on a cgroup that still holds a
            // process, and it can lag a moment behind the kill, so this
            // retries rather than giving up on the first `EBUSY` and
            // leaving a directory for the next run's sweep to find.
            // Checked rather than just attempted, because `finish` removes
            // the cgroup and then drops the case, so this runs a second
            // time against a path that is already gone -- and retrying
            // `ENOENT` for the whole grace period would cost every case
            // two seconds.
            let deadline = Instant::now() + TERM_GRACE;
            while path.exists() {
                if std::fs::remove_dir(path).is_ok() || Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(WATCHDOG_TICK);
            }
        }
    }

    fn reap(&self) -> CaseReport {
        self.state.finished.store(true, Ordering::SeqCst);
        let adopted = self.state.adopted.lock().expect("adopted lock").clone();
        self.state.kind.reap_now();
        let deadline = Instant::now() + TERM_GRACE;
        while Instant::now() < deadline {
            if self.members().is_ok_and(|members| members.is_empty()) {
                break;
            }
            std::thread::sleep(WATCHDOG_TICK);
        }
        if !self.members().is_ok_and(|members| members.is_empty()) {
            self.state.kind.kill_now();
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
            // Filled in by `finish`, which stops the watchdog after this
            // report is built.
            watchdog: None,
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
        self.remove_boundary();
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

/// The cgroup of the calling process, as an absolute filesystem path.
///
/// cgroup v2 names the unified hierarchy with the `0::` line of
/// `/proc/self/cgroup` (cgroups(7), "/proc/[pid]/cgroup").
/// Kill and remove every case cgroup under `base` whose harness is gone.
///
/// A case cgroup is named `<case>-<harness pid>-<nonce>` by
/// [`Containment::open`], so the harness that owns one can be named from its
/// directory and asked about. Only a case whose harness is **dead** is swept:
/// `base` lives in the test process's own cgroup, which two concurrent runs
/// in one login scope share, and killing a live run's case would be this
/// function causing the very failure it exists to clean up.
///
/// Best effort by construction, and deliberately so: it runs on the
/// establishment path, and a cgroup that cannot be read or removed is a
/// leftover to report, never a reason to refuse to establish. What it must
/// not do is leave a process running, so the kill is issued before the
/// directory is removed and the directory is removed only if it is empty.
fn reap_stale_cases(base: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut reaped = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(owner) = harness_pid_of_case(&name) else {
            continue;
        };
        if process_is_alive(owner) {
            continue;
        }
        let _ = kill_cgroup_atomic(&path);
        let _ = signal_cgroup_processes(&path, libc::SIGKILL);
        // The kernel removes the processes, not the directory; it refuses
        // `rmdir` until the cgroup is empty, which is exactly the check
        // wanted here, so a failure to remove means something survived.
        let deadline = Instant::now() + KILL_BUDGET;
        loop {
            if std::fs::remove_dir(&path).is_ok() {
                reaped.push(name);
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(WATCHDOG_TICK);
        }
    }
    reaped
}

/// The harness pid encoded in a case cgroup's directory name, which
/// [`Containment::open`] writes as `<case>-<pid>-<nonce>`.
///
/// `None` for any name that does not have that shape, so a directory this
/// harness did not create is never swept on a guess.
fn harness_pid_of_case(name: &str) -> Option<u32> {
    let mut fields = name.rsplitn(3, '-');
    let _nonce = fields.next()?;
    let pid = fields.next()?;
    let _case = fields.next()?;
    pid.parse().ok()
}

/// Whether `pid` is a live process.
///
/// Read from `/proc` rather than with `kill(pid, 0)`: the question asked is
/// "is the harness that created this cgroup gone", and a `kill` probe cannot
/// distinguish a live process this user may not signal from a dead one.
/// Whether the kernel still has this PID.
///
/// `kill(pid, 0)` rather than a `/proc/<pid>` directory test: a `/proc`
/// mounted with `hidepid` does not show another user's process directory at
/// all, so the path test read PID 1 as dead on a runner whose `/proc` is
/// restricted, and the sweeps below read every other user's live owner as a
/// stale one. Signal 0 delivers nothing and performs only the existence and
/// permission check, so `EPERM` -- a process this user may not signal -- is
/// still a process, and `ESRCH` alone means the kernel has no such PID.
///
/// `pid` 0 is refused rather than asked: `kill(0, 0)` addresses the caller's
/// whole process group.
fn process_is_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 checks for existence and permission and delivers no
    // signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn own_cgroup_path() -> Result<PathBuf, String> {
    let body = std::fs::read_to_string("/proc/self/cgroup")
        .map_err(|e| format!("read /proc/self/cgroup: {e}"))?;
    let relative = body
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or("no cgroup v2 (`0::`) line in /proc/self/cgroup; layer 7 needs cgroup v2")?;
    let relative = relative.trim().trim_start_matches('/');
    let path = Path::new(CGROUP_ROOT).join(relative);
    if !path.is_dir() {
        return Err(format!(
            "the test process's own cgroup {} is not a directory under {CGROUP_ROOT}",
            path.display()
        ));
    }
    Ok(path)
}

/// `pid`'s cgroup v2 path, as `/proc/<pid>/cgroup` reports it (relative to
/// the hierarchy root, so `/user.slice/...`).
fn process_cgroup(pid: u32) -> Result<String, String> {
    let path = format!("/proc/{pid}/cgroup");
    let body = std::fs::read_to_string(&path).map_err(|e| format!("read {path}: {e}"))?;
    body.lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(|p| p.trim().to_string())
        .ok_or_else(|| format!("no cgroup v2 (`0::`) line in {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The harness's own cgroup is found and is writable, which is what
    /// layer 7 rests on. A host without a delegated cgroup fails here, with
    /// the message that says what to do — never silently.
    #[test]
    fn containment_is_detected_or_refused_with_a_reason() {
        match Containment::detect() {
            Ok(containment) => {
                assert_ne!(containment.tier(), ContainmentTier::ProcessGroupOnly);
                if let Some(base) = containment.base() {
                    assert!(base.is_dir());
                }
                assert!(containment.describe().contains("layer 7"));
            }
            Err(error) => assert!(
                error.contains("cgroup"),
                "a layer-7 refusal must name the cause: {error}"
            ),
        }
    }

    /// A case cgroup's name says which harness owns it, and nothing else is
    /// ever read as one. The sweep rests entirely on this, so it is pinned
    /// separately from the sweep.
    #[test]
    fn a_case_cgroup_names_the_harness_that_opened_it() {
        assert_eq!(
            harness_pid_of_case("launch-abc-1117646-91db4e20"),
            Some(1_117_646)
        );
        assert_eq!(harness_pid_of_case("adopt-7-ff00ff00"), Some(7));
        // Not a case cgroup: too few fields, or a middle field that is not a
        // pid. Each of these must be left alone rather than guessed at.
        assert_eq!(harness_pid_of_case("ah-safety-cases"), None);
        assert_eq!(harness_pid_of_case("launch-91db4e20"), None);
        assert_eq!(harness_pid_of_case("launch-notapid-91db4e20"), None);
        assert_eq!(harness_pid_of_case(""), None);
        // This process is alive and PID 1 always is; PID 0 is not a process.
        assert!(process_is_alive(std::process::id()));
        assert!(process_is_alive(1));
        assert!(!process_is_alive(0));
    }

    /// The sweep kills a case a dead harness left behind and leaves a live
    /// harness's case alone --- the second half matters as much as the
    /// first, because two concurrent runs in one login scope share the base
    /// cgroup, so a careless sweep would kill the other run's case.
    #[test]
    fn a_case_a_dead_harness_left_behind_is_reaped_and_a_live_ones_is_not() {
        let Ok(containment) = Containment::detect() else {
            return;
        };
        let Some(base) = containment.base() else {
            return;
        };
        // A pid that is certainly dead: taken by a child this test reaps.
        let dead = {
            // `/bin/sh`, not `/bin/true`: this dev environment is a Nix
            // shell with no `/bin/true`, and the rest of this module already
            // depends on `/bin/sh` being there.
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", ":"])
                .spawn()
                .expect("spawn a process to take a pid");
            let pid = child.id();
            child.wait().expect("reap it");
            pid
        };
        assert!(
            !process_is_alive(dead),
            "pid {dead} was expected to be gone"
        );
        // The fixture gets its own base, one level deeper, because the
        // whole package's tests run concurrently and every establishment
        // sweeps the shared base -- a concurrent run would reap this test's
        // stale cgroup before it could watch the sweep do it. The name is
        // deliberately one a case name can never be (`harness_pid_of_case`
        // needs three dash-separated fields), so the sweep walks past it.
        let own = base.join("sweeptestbase");
        if own.exists() {
            let _ = std::fs::remove_dir(&own);
        }
        std::fs::create_dir(&own).expect("create this test's own base cgroup");
        assert_eq!(harness_pid_of_case("sweeptestbase"), None);
        let stale = own.join(format!("sweeptest-{dead}-00000000"));
        let live = own.join(format!("sweeptest-{}-11111111", std::process::id()));
        std::fs::create_dir(&stale).expect("create the stale case cgroup");
        std::fs::create_dir(&live).expect("create the live case cgroup");

        let reaped = reap_stale_cases(&own);

        assert!(
            !stale.exists(),
            "the stale case cgroup {} survived the sweep",
            stale.display()
        );
        assert!(
            reaped.iter().any(|name| name.contains(&format!("-{dead}-"))),
            "the sweep must report what it reaped, got {reaped:?}"
        );
        assert!(
            live.exists(),
            "the sweep removed a LIVE harness's case cgroup {}, which would break a \
             concurrent run",
            live.display()
        );
        std::fs::remove_dir(&live).expect("remove this test's own case cgroup");
        std::fs::remove_dir(&own).expect("remove this test's own base cgroup");
    }

    /// A case contains what it adopts, the adoption is verified, and the
    /// tree is gone afterwards.
    #[test]
    fn a_case_contains_adopts_and_reaps() {
        let Ok(containment) = Containment::detect() else {
            // The refusal is asserted by the test above; this one needs a
            // real cgroup to say anything.
            return;
        };
        let case = containment.open("adopt", Duration::from_secs(30)).expect("open");
        // Every case process in these tests blocks reading a pipe only this
        // test process writes (`child.stdin`, held until the case is
        // reaped): only the case ends it while the test runs, and if the test
        // dies first the pipe closes and it ends by itself, where a busy loop
        // would spin a core until someone noticed.
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read _"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a case process");
        let pid = child.id();
        case.adopt(pid).expect("adopt");
        assert!(case.members().expect("members").contains(&pid));
        case.verify_tree_is_contained(&[pid]).expect("contained");
        let report = case.finish();
        report.verdict().expect("the case was contained and reaped");
        assert_eq!(report.adopted, vec![pid]);
        assert!(report.survivors.is_empty());
        // Reaped by the cgroup, so `wait` only collects the status.
        let _ = child.wait();
    }

    /// The wall clock is enforced by killing the tree, not by a check at the
    /// end: a case that would otherwise run for an hour stops at the limit.
    #[test]
    fn the_wall_clock_kills_the_tree() {
        let Ok(containment) = Containment::detect() else {
            return;
        };
        let case = containment.open("clock", Duration::from_millis(300)).expect("open");
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read _"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn");
        let pid = child.id();
        case.adopt(pid).expect("adopt");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !case.timed_out() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(case.timed_out(), "the watchdog did not fire");
        let report = case.finish();
        let error = report.verdict().expect_err("an overrun must be a failure");
        assert!(error.contains("wall-clock limit"), "{error}");
        assert!(report.survivors.is_empty(), "{report:?}");
        let _ = child.wait();
    }

    /// The **subreaper** tier contains, adopts and reaps too.
    ///
    /// `Containment::detect` prefers the cgroup tier, so on a machine with a
    /// delegated cgroup v2 subtree — this host — the fallback tier is never
    /// reached by `detect` and had no test at all. It is the tier the
    /// ssh-reached guest runs on (`tests/in_vm.rs`, `just test-in-vm`), and
    /// it is the one the bounded launch path composes with `open` + `adopt`,
    /// so it is constructed here directly rather than left to a guest run to
    /// discover.
    #[test]
    fn the_subreaper_tier_contains_adopts_and_reaps() {
        let containment = Containment::Subreaper {
            _subreaper: Arc::new(
                ah_proc_contain::retirement::Subreaper::acquire()
                    .expect("PR_SET_CHILD_SUBREAPER is available on Linux"),
            ),
        };
        assert_eq!(containment.tier(), ContainmentTier::PartialContainment);
        assert!(containment.describe().contains("subreaper containment"));
        assert!(
            containment.base().is_none(),
            "the subreaper tier has no cgroup"
        );
        let case = containment.open("subreaper", Duration::from_secs(30)).expect("open");
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read _"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn a case process");
        let pid = child.id();
        case.adopt(pid).expect("adopt on the subreaper tier");
        assert!(
            case.members().expect("members").contains(&pid),
            "the case does not hold the process it adopted"
        );
        case.verify_tree_is_contained(&[pid]).expect("contained");
        let report = case.finish();
        report.verdict().expect("the case was contained and reaped");
        assert_eq!(report.adopted, vec![pid]);
        assert!(report.survivors.is_empty(), "{report:?}");
        let _ = child.wait();
    }

    /// A second case cannot be opened on the subreaper tier while the first
    /// case's processes are still alive, because "every descendant is this
    /// case's" would then be untrue. It is checked, not assumed.
    #[test]
    fn the_subreaper_tier_refuses_a_case_opened_over_a_live_one() {
        let containment = Containment::Subreaper {
            _subreaper: Arc::new(
                ah_proc_contain::retirement::Subreaper::acquire()
                    .expect("PR_SET_CHILD_SUBREAPER is available on Linux"),
            ),
        };
        let first = containment.open("first", Duration::from_secs(30)).expect("open");
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read _"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn");
        first.adopt(child.id()).expect("adopt");
        let error = containment
            .open("second", Duration::from_secs(30))
            .expect_err("a case was opened over another case's living tree");
        assert!(error.contains("living descendants"), "{error}");
        first.finish().verdict().expect("reaped");
        let _ = child.wait();
    }

    /// A pid that is not in the case's cgroup is reported as not contained,
    /// so a case can never assume containment it does not have.
    #[test]
    fn an_uncontained_pid_is_reported() {
        let Ok(containment) = Containment::detect() else {
            return;
        };
        let case = containment.open("escape", Duration::from_secs(30)).expect("open");
        // This process is in the test runner's cgroup, not the case's.
        let error = case
            .verify_tree_is_contained(&[std::process::id()])
            .expect_err("an uncontained pid was accepted");
        assert!(error.contains("not held by the case's boundary"), "{error}");
        case.finish().verdict().expect("empty case");
    }
}
