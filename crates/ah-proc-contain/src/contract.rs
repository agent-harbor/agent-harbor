// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared process-tree fence contract suite of Agent Session Supervision
//! §4 step 6 and Task-Resource-Management §8.3: a containment controller
//! stops the exact stale execution tree and confirms it gone before a
//! replacement starts, and unrelated processes and processes that reuse a
//! member's PID survive.
//!
//! The suite is test support, compiled on every platform so that milestone
//! M4 runs it on Linux, M4m on macOS and M4w on Windows with the same cases
//! and assertions (`test_session_supervision_process_tree_fence_platform_contract`
//! and its `_macos` / `_windows` siblings). What differs per platform is a
//! [`ContractHost`]: how to start a tree whose members report themselves, how
//! to read a process's birth identity, and how to force a PID to be reused.
//! The Linux host is [`linux::LinuxHost`]; the macOS and Windows hosts are
//! those milestones' work. An execution in a VM or container is fenced
//! through the substrate's control plane instead; [`substrate`] holds its
//! cases, reported in the same [`ContractReport`].
//!
//! The suite starts only its own processes, and every process it signals
//! itself is a [`Child`] it spawned; everything else is signalled by the
//! container under test. On Linux run it inside an isolation that owns its
//! processes ([`linux::isolated`]: a delegated systemd scope and a PID
//! namespace), never against the host's processes.
//!
//! # Cases
//!
//! 1. **Exact tree stop.** A root with a child, a grandchild and a member
//!    that left the root's process group and session (`setsid`) is observed;
//!    the container is not empty before the kill and is confirmed gone after
//!    it; every member is then absent under its birth identity; an unrelated
//!    process survives; a replacement starts only after the confirmation.
//! 2. **The root's exit does not confirm.** Once the root exits by itself, a
//!    surviving member keeps the container non-empty, deterministically.
//! 3. **PID reuse.** A member that exited and whose PID now names an
//!    unrelated process: the container neither lists nor kills that process,
//!    and is confirmed gone with it still running.
//! 4. **Replacement refused while the old tree lives** (containers whose
//!    executions share one boundary, such as a session container): a spawn
//!    before the confirmation is refused.
//! 5. **Immediate escape** (escape-proof tiers only, see
//!    [`ContainmentTier::is_escape_proof`]): a member that double-forks out
//!    of the root's tree before anything observes it is still stopped. A tier
//!    that is not escape-proof declares this limitation and is not asked to
//!    meet it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::traits::{ContainedProcess, ProcessContainer};

/// How long a case waits for members to report, and for a confirmation.
const PATIENCE: Duration = Duration::from_secs(15);

/// What a platform supplies to the suite.
pub trait ContractHost {
    /// A tree whose root appends `root <pid>` to `report`, starts a `child`
    /// that starts a `grandchild`, and a `detached` member that leaves the
    /// root's process group and session but stays its child; each member
    /// appends `<role> <pid>` once running and then waits until killed. The
    /// root waits until `release` exists, then exits 0.
    fn tree(&self, report: &Path, release: &Path) -> Command;

    /// A root that appends `root <pid>`, starts one `member` that appends
    /// `member <pid>`, waits until `release` exists and exits; the root reaps
    /// it, appends `reaped`, and waits until killed.
    fn reuse_tree(&self, report: &Path, release: &Path) -> Command;

    /// A root that appends `root <pid>` and starts an `escaper` that leaves
    /// the root's tree at once (double fork into a new session), appends
    /// `escaper <pid>` and waits until killed; the root then waits until
    /// killed.
    fn escaping_tree(&self, report: &Path) -> Command;

    /// An unrelated long-running process, started by the suite itself.
    fn spawn_unrelated(&self) -> std::io::Result<Child>;

    /// The birth identity of `pid` (start or creation time), `None` when no
    /// such process exists.
    fn identity(&self, pid: u32) -> Option<u64>;

    /// The birth identity of `pid` only while it runs: `None` once it has
    /// exited, even while its parent has not reaped it. Survival is checked
    /// with this, so a killed child of the suite's that is still a zombie does
    /// not pass for a survivor.
    fn running(&self, pid: u32) -> Option<u64>;

    /// An unrelated process forced to receive `pid`, or why that is not
    /// possible here.
    fn spawn_unrelated_with_pid(&self, pid: u32) -> Result<Child, String>;
}

/// What the suite found.
#[derive(Debug, Default)]
pub struct ContractReport {
    /// Assertions made.
    pub checks: usize,
    /// Failed assertions, in order.
    pub failures: Vec<String>,
    /// Cases that did not apply, with the container's declared reason.
    pub not_applicable: Vec<String>,
}

impl ContractReport {
    fn check(&mut self, ok: bool, what: impl FnOnce() -> String) {
        self.checks += 1;
        if !ok {
            self.failures.push(what());
        }
    }
}

/// The members a tree reported, by role.
fn read_report(path: &Path) -> Vec<(String, u32)> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (role, pid) = line.split_once(' ')?;
            Some((role.to_string(), pid.trim().parse().ok()?))
        })
        .collect()
}

fn report_has(path: &Path, word: &str) -> bool {
    fs::read_to_string(path).unwrap_or_default().lines().any(|line| line == word)
}

/// Wait until every role in `roles` has reported; their pids and identities.
fn await_roles(
    host: &dyn ContractHost,
    report: &Path,
    roles: &[&str],
) -> Option<Vec<(String, u32, u64)>> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let lines = read_report(report);
        let found: Vec<_> = roles
            .iter()
            .filter_map(|role| lines.iter().find(|(r, _)| r == role))
            .filter_map(|(role, pid)| Some((role.clone(), *pid, host.identity(*pid)?)))
            .collect();
        if found.len() == roles.len() {
            return Some(found);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Kill and confirm, for cleanup after a failed case; never asserts.
fn retire(contained: &dyn ContainedProcess) {
    let _ = contained.kill();
    let _ = contained.wait_empty(PATIENCE);
}

fn stop_child(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// How the containers under test relate their executions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundaries {
    /// Every spawn of one container is an execution of the same boundary (a
    /// session container): a spawn while the previous execution is not
    /// confirmed gone must be refused (case 4).
    SharedPerContainer,
    /// Every spawn gets a boundary of its own; case 4 does not apply.
    PerSpawn,
}

/// Run every case against containers `factory` makes, writing scratch files
/// under `work` (which must exist and be private to this run).
pub fn run(
    factory: &dyn Fn() -> Box<dyn ProcessContainer>,
    host: &dyn ContractHost,
    work: &Path,
    boundaries: Boundaries,
) -> ContractReport {
    let mut report = ContractReport::default();
    exact_tree_stop(factory, host, &work.join("exact"), boundaries, &mut report);
    root_exit_does_not_confirm(factory, host, &work.join("root-exit"), &mut report);
    pid_reuse(factory, host, &work.join("reuse"), &mut report);
    immediate_escape(factory, host, &work.join("escape"), &mut report);
    report
}

fn case_paths(dir: &Path) -> (PathBuf, PathBuf) {
    let _ = fs::create_dir_all(dir);
    (dir.join("report"), dir.join("release"))
}

fn exact_tree_stop(
    factory: &dyn Fn() -> Box<dyn ProcessContainer>,
    host: &dyn ContractHost,
    dir: &Path,
    boundaries: Boundaries,
    report: &mut ContractReport,
) {
    let (log, release) = case_paths(dir);
    let container = factory();
    let contained = match container.spawn(&host.tree(&log, &release)) {
        Ok(contained) => contained,
        Err(error) => {
            report.check(false, || format!("exact tree: spawn failed: {error}"));
            return;
        }
    };
    let roles = ["root", "child", "grandchild", "detached"];
    let Some(members) = await_roles(host, &log, &roles) else {
        report.check(false, || {
            format!(
                "exact tree: members did not all report: {:?}",
                read_report(&log)
            )
        });
        retire(contained.as_ref());
        return;
    };
    let listed = contained.list_pids().unwrap_or_default();
    for (role, pid, _) in &members {
        report.check(listed.contains(pid), || {
            format!("exact tree: {role} {pid} is not listed as a member: {listed:?}")
        });
    }
    report.check(contained.wait_empty(Duration::ZERO) == Ok(false), || {
        "exact tree: a live tree was confirmed gone before any kill".into()
    });
    // Case 4: a replacement while the old tree lives is refused when the
    // container's executions share one boundary.
    let early = container.spawn(&host.tree(&dir.join("early-report"), &dir.join("early-release")));
    match (boundaries, early) {
        (Boundaries::SharedPerContainer, Err(_)) => report.check(true, String::new),
        (Boundaries::SharedPerContainer, Ok(early)) => {
            report.check(false, || {
                "replacement: a spawn was accepted while the previous execution lives".into()
            });
            retire(early.as_ref());
        }
        (Boundaries::PerSpawn, early) => {
            report.not_applicable.push(
                "replacement refusal: this container gives each spawn its own boundary".into(),
            );
            if let Ok(early) = early {
                retire(early.as_ref());
            }
        }
    }
    let unrelated = host.spawn_unrelated();
    let unrelated_identity = unrelated
        .as_ref()
        .ok()
        .and_then(|child| Some((child.id(), host.identity(child.id())?)));
    report.check(unrelated_identity.is_some(), || {
        "exact tree: the unrelated process did not start".into()
    });
    report.check(contained.kill().is_ok(), || {
        "exact tree: kill failed".into()
    });
    let gone = contained.wait_empty(PATIENCE);
    report.check(gone == Ok(true), || {
        format!("exact tree: not confirmed gone after kill: {gone:?}")
    });
    for (role, pid, identity) in &members {
        report.check(host.identity(*pid) != Some(*identity), || {
            format!("exact tree: {role} {pid} still runs after the confirmation")
        });
    }
    if let Some((pid, identity)) = unrelated_identity {
        report.check(host.running(pid) == Some(identity), || {
            format!("exact tree: the unrelated process {pid} did not survive")
        });
    }
    if let Ok(child) = unrelated {
        stop_child(child);
    }
    // After the confirmation the replacement starts.
    let (log2, release2) = case_paths(&dir.join("replacement"));
    match container.spawn(&host.tree(&log2, &release2)) {
        Ok(replacement) => {
            report.check(true, String::new);
            retire(replacement.as_ref());
        }
        Err(error) => report.check(false, || {
            format!("exact tree: the replacement was refused after confirmation: {error}")
        }),
    }
}

fn root_exit_does_not_confirm(
    factory: &dyn Fn() -> Box<dyn ProcessContainer>,
    host: &dyn ContractHost,
    dir: &Path,
    report: &mut ContractReport,
) {
    let (log, release) = case_paths(dir);
    let container = factory();
    let contained = match container.spawn(&host.tree(&log, &release)) {
        Ok(contained) => contained,
        Err(error) => {
            report.check(false, || format!("root exit: spawn failed: {error}"));
            return;
        }
    };
    let Some(members) = await_roles(host, &log, &["root", "child", "grandchild", "detached"])
    else {
        report.check(false, || "root exit: members did not all report".into());
        retire(contained.as_ref());
        return;
    };
    let _ = contained.list_pids();
    let _ = fs::write(&release, b"");
    // The root is the container's child and stays unreaped, so its identity
    // persists; give it time to exit.
    std::thread::sleep(Duration::from_millis(500));
    let confirmed = contained.wait_empty(Duration::from_millis(500));
    report.check(confirmed == Ok(false), || {
        format!("root exit: confirmed gone while members still run: {confirmed:?}")
    });
    let detached = members.iter().find(|(role, _, _)| role == "detached").map(|m| m.1);
    let listed = contained.list_pids().unwrap_or_default();
    report.check(detached.is_some_and(|pid| listed.contains(&pid)), || {
        format!("root exit: the detached member is no longer listed: {listed:?}")
    });
    report.check(contained.kill().is_ok(), || "root exit: kill failed".into());
    let gone = contained.wait_empty(PATIENCE);
    report.check(gone == Ok(true), || {
        format!("root exit: not confirmed gone: {gone:?}")
    });
    for (role, pid, identity) in &members {
        report.check(host.identity(*pid) != Some(*identity), || {
            format!("root exit: {role} {pid} still runs after the confirmation")
        });
    }
}

fn pid_reuse(
    factory: &dyn Fn() -> Box<dyn ProcessContainer>,
    host: &dyn ContractHost,
    dir: &Path,
    report: &mut ContractReport,
) {
    let (log, release) = case_paths(dir);
    let container = factory();
    let contained = match container.spawn(&host.reuse_tree(&log, &release)) {
        Ok(contained) => contained,
        Err(error) => {
            report.check(false, || format!("pid reuse: spawn failed: {error}"));
            return;
        }
    };
    let Some(members) = await_roles(host, &log, &["root", "member"]) else {
        report.check(false, || "pid reuse: members did not report".into());
        retire(contained.as_ref());
        return;
    };
    let member = members[1].1;
    let listed = contained.list_pids().unwrap_or_default();
    report.check(listed.contains(&member), || {
        format!("pid reuse: member {member} was not observed: {listed:?}")
    });
    let _ = fs::write(&release, b"");
    let deadline = Instant::now() + PATIENCE;
    while !report_has(&log, "reaped") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    report.check(report_has(&log, "reaped"), || {
        "pid reuse: the member was not reaped".into()
    });
    let reuser = host.spawn_unrelated_with_pid(member);
    match &reuser {
        Ok(child) => report.check(child.id() == member, || {
            format!(
                "pid reuse: the unrelated process got {} not {member}",
                child.id()
            )
        }),
        Err(reason) => report.check(false, || {
            format!("pid reuse: cannot reuse {member}: {reason}")
        }),
    }
    let reuser_identity = reuser.as_ref().ok().and_then(|child| host.identity(child.id()));
    let listed = contained.list_pids().unwrap_or_default();
    report.check(!listed.contains(&member), || {
        format!("pid reuse: the process reusing {member} is listed as a member: {listed:?}")
    });
    report.check(contained.kill().is_ok(), || "pid reuse: kill failed".into());
    let gone = contained.wait_empty(PATIENCE);
    report.check(gone == Ok(true), || {
        format!("pid reuse: not confirmed gone: {gone:?}")
    });
    if let Some(identity) = reuser_identity {
        report.check(host.running(member) == Some(identity), || {
            format!("pid reuse: the process reusing {member} did not survive")
        });
    }
    if let Ok(child) = reuser {
        stop_child(child);
    }
}

fn immediate_escape(
    factory: &dyn Fn() -> Box<dyn ProcessContainer>,
    host: &dyn ContractHost,
    dir: &Path,
    report: &mut ContractReport,
) {
    let container = factory();
    if !container.tier().is_escape_proof() {
        report.not_applicable.push(format!(
            "immediate escape: tier {:?} is not escape-proof (a member that double-forks \
             before an observation is outside its reach, as its documentation states)",
            container.tier()
        ));
        return;
    }
    let (log, _) = case_paths(dir);
    let contained = match container.spawn(&host.escaping_tree(&log)) {
        Ok(contained) => contained,
        Err(error) => {
            report.check(false, || format!("immediate escape: spawn failed: {error}"));
            return;
        }
    };
    let Some(members) = await_roles(host, &log, &["root", "escaper"]) else {
        report.check(false, || "immediate escape: members did not report".into());
        retire(contained.as_ref());
        return;
    };
    report.check(contained.kill().is_ok(), || {
        "immediate escape: kill failed".into()
    });
    let gone = contained.wait_empty(PATIENCE);
    report.check(gone == Ok(true), || {
        format!("immediate escape: not confirmed gone: {gone:?}")
    });
    for (role, pid, identity) in &members {
        report.check(host.identity(*pid) != Some(*identity), || {
            format!("immediate escape: {role} {pid} still runs after the confirmation")
        });
    }
}

/// The per-test log file of the repository's test guideline (`AGENTS.md`,
/// "Test writing guidelines"): a test that uses the suite writes its full
/// output here and nothing to the terminal; when it fails, dropping the log
/// names the file and its size on stderr, so the output can be opened without
/// flooding the console.
///
/// The file is `<temp>/ah-test-logs/<name>-<pid>-<nanos>.log`, unique per
/// run. Only the isolated body of a test (`linux::isolated`) creates one: the
/// enclosing stages report the body's failure, and the body's own message
/// names the log.
#[derive(Debug)]
pub struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    /// Create the log of the test `name`.
    ///
    /// # Errors
    ///
    /// The directory or the file cannot be created.
    pub fn new(name: &str) -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join("ah-test-logs");
        fs::create_dir_all(&dir)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        let file = fs::File::create(&path)?;
        Ok(Self { path, file })
    }

    /// Append one line. A failed write is reported once on stderr and
    /// otherwise ignored: losing a log line must not change a test's outcome.
    pub fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        if let Err(error) = writeln!(self.file, "{}", line.as_ref()) {
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log {}: write failed: {error}",
                self.path.display()
            );
        }
    }

    /// The log's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        use std::io::Write as _;
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map_or(0, |metadata| metadata.len());
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

#[cfg(target_os = "linux")]
pub mod linux;
pub mod substrate;
