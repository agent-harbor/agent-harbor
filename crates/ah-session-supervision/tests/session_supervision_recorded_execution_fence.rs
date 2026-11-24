// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §4 steps 3 and 6, §9.2 and milestone M4
//! (deliverables 5 and 7): a supervisor that lost its memory tells the
//! execution a runner recorded, and fences it, from the record alone
//! (`ExecutionContainmentRecord::inspect` and `::fence`).
//!
//! Real processes in a real cgroup v2 session cgroup. The test re-executes
//! itself in a delegated systemd user scope and a new user and PID namespace
//! (`ah_proc_contain::contract::linux::isolated`), whose PID 1 reaps orphans
//! as `init` does, so it signals only its own processes and can force a PID
//! to be reused; it fails with the remedy when the host cannot provide that.
//!
//! The runner is a shell, not `ah agent record`: a stand-in, justified
//! because what is under test is the supervisor's reading of the record and
//! its fence, and the real runner's writing of that record (the same
//! `ExecutionContainmentRecord`) is covered by
//! `test_session_supervision_runner_session_cgroup_collects_oom_evidence`.
//! Like the real runner, the shell starts the agent as a child that joins the
//! session cgroup (writing `0` to its `cgroup.procs`) before it executes the
//! agent, and the test then SIGKILLs the shell: the runner is lost and its
//! agent is reparented to PID 1. The record is built from what the runner
//! would have written (session cgroup, root PID and start time, boot id).
//!
//! Cases:
//!
//! 1. **Another boot.** A running execution recorded with another boot id is
//!    `OtherBoot`, and its fence signals nothing: the agent still runs.
//! 2. **Lost runner, running agent.** `Running` with the root and its child
//!    as members; the fence kills and confirms them gone; an unrelated process
//!    survives; afterwards the record reads `Gone`.
//! 3. **Root ended, leftover child.** `RootEnded` with the child; the fence
//!    confirms it gone.
//! 4. **PID reuse.** The root ended and an unrelated process outside the
//!    session cgroup now holds its PID: the record reads `Gone`, not a
//!    running root; the fence confirms without signalling and the reuser
//!    survives.
//! 5. **Outside containment.** A root that never joined the session cgroup
//!    reads `OutsideContainment`; the fence is refused and the root runs on.
//! 6. **A recorded path that is this process's own cgroup** is
//!    `Unverifiable`, and its fence is refused before anything is signalled.
//!
//! Output goes to the test's own log (`contract::TestLog`), named on stderr
//! only when it fails.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_proc_contain::contract::linux::{Isolation, LinuxHost, isolated};
use ah_proc_contain::contract::{ContractHost as _, TestLog};
use ah_proc_contain::linux::SessionContainer;
use ah_session_supervision::recorded_execution::{
    FenceOutcome, FenceRefusal, RecordedExecutionState,
};
use ah_session_supervision::session_oom::ExecutionContainmentRecord;

const NAME: &str = "test_session_supervision_recorded_execution_is_validated_and_fenced";

const PATIENCE: Duration = Duration::from_secs(15);

/// An agent root that starts a child and waits until killed.
const AGENT_WITH_CHILD: &str = r#"echo "agent $$" >> "$REPORT"
sh -c 'echo "child $$" >> "$REPORT"; exec sleep 3600' &
exec sleep 3600"#;

/// An agent root that starts a child, waits for it to report, and exits.
const AGENT_LEAVING_CHILD: &str = r#"echo "agent $$" >> "$REPORT"
sh -c 'echo "child $$" >> "$REPORT"; exec sleep 3600' &
while ! grep -q '^child ' "$REPORT"; do sleep 0.05; done
exit 0"#;

/// An agent root that exits at once.
const AGENT_EXITING: &str = r#"echo "agent $$" >> "$REPORT"
exit 0"#;

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("boot id")
        .trim()
        .to_string()
}

/// `proc(5)` state and start time of `pid`.
fn stat(pid: u32) -> Option<(String, u64)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, tail) = text.rsplit_once(')')?;
    let mut fields = tail.split_whitespace();
    let state = fields.next()?.to_string();
    Some((state, fields.nth(18)?.parse().ok()?))
}

fn running(pid: u32) -> bool {
    stat(pid).is_some_and(|(state, _)| state != "Z" && state != "X")
}

/// The PID reported on the line `<role> <pid>` of `report`, waited for.
fn reported(report: &Path, role: &str) -> u32 {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let found = fs::read_to_string(report).ok().and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix(role)
                    .and_then(|rest| rest.strip_prefix(' '))
                    .and_then(|pid| pid.trim().parse().ok())
            })
        });
        if let Some(pid) = found {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "{role} never reported in {}",
            report.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A lost runner: a shell that starts `agent` as a child that joins
/// `session` first (unless `join` is false), then is SIGKILLed once the
/// agent reported. Returns the agent root's PID and start time.
fn lost_runner(report: &Path, session: &Path, agent: &str, join: bool) -> (u32, u64) {
    let join_line = if join {
        r#"echo 0 > "$JOIN" || exit 1; "#
    } else {
        ""
    };
    let script = format!(
        r#"( {join_line}exec sh -c "$AGENT" ) &
exec sleep 3600"#
    );
    let mut runner: Child = Command::new("sh")
        .arg("-c")
        .arg(script)
        .env("REPORT", report)
        .env("JOIN", session.join("cgroup.procs"))
        .env("AGENT", agent)
        .stdin(Stdio::null())
        .spawn()
        .expect("start the runner");
    let root = reported(report, "agent");
    let start = stat(root).map(|(_, start)| start).expect("the root's start time");
    runner.kill().expect("SIGKILL the runner");
    runner.wait().expect("reap the runner");
    (root, start)
}

fn record(session: &Path, root: u32, start: u64) -> ExecutionContainmentRecord {
    ExecutionContainmentRecord {
        cgroup: session.to_path_buf(),
        root_pid: root,
        root_start_ticks: start,
        boot_id: boot_id(),
        oom_baseline: None,
        oom_baseline_unavailable: Some("not taken by this test".into()),
    }
}

struct Case {
    dir: tempfile::TempDir,
    parent: PathBuf,
    session: SessionContainer,
}

impl Case {
    fn new(root: &Path, name: &str) -> Self {
        let parent = root.join(format!("ah-runner-{name}"));
        fs::create_dir(&parent).expect("the runner's subtree");
        let session = SessionContainer::with_cgroup(&parent, "session").expect("session cgroup");
        Self {
            dir: tempfile::tempdir().expect("tempdir"),
            parent,
            session,
        }
    }

    fn session_dir(&self) -> PathBuf {
        self.session.cgroup_dir().expect("cgroup tier").to_path_buf()
    }

    fn report(&self) -> PathBuf {
        self.dir.path().join("report")
    }

    fn remove(self) {
        self.session.remove().expect("remove the session cgroup");
        fs::remove_dir(&self.parent).expect("remove the runner's subtree");
    }
}

#[test]
fn test_session_supervision_recorded_execution_is_validated_and_fenced() {
    let Some(env) = isolated(NAME, Isolation::DelegatedScopeAndPidNamespace) else {
        return;
    };
    let mut log = TestLog::new(NAME).expect("test log");
    let host = LinuxHost::new().expect("host programs");

    // 1 and 2: one running execution of a lost runner.
    let case = Case::new(&env.delegated_root, "running");
    let session = case.session_dir();
    let (root, start) = lost_runner(&case.report(), &session, AGENT_WITH_CHILD, true);
    let child = reported(&case.report(), "child");
    let mut unrelated = host.spawn_unrelated().expect("unrelated process");
    let recorded = record(&session, root, start);
    log.record(format!(
        "running: root {root}@{start}, child {child}, in {}",
        session.display()
    ));

    let other_boot = ExecutionContainmentRecord {
        boot_id: "00000000-0000-0000-0000-000000000000".into(),
        ..recorded.clone()
    };
    let state = other_boot.inspect();
    log.record(format!("other boot: {state:?}"));
    assert!(
        matches!(state, RecordedExecutionState::OtherBoot { .. }),
        "other boot: read as {state:?}"
    );
    assert_eq!(other_boot.fence(PATIENCE), Ok(FenceOutcome::OtherBoot));
    assert!(
        running(root) && running(child),
        "other boot: the fence signalled the execution"
    );

    let state = recorded.inspect();
    log.record(format!("running: {state:?}"));
    match &state {
        RecordedExecutionState::Running { members } => {
            assert!(
                members.contains(&root) && members.contains(&child),
                "running: members {members:?} lack {root} or {child}"
            );
        }
        other => panic!("running: read as {other:?}"),
    }
    let fenced = recorded.fence(PATIENCE);
    log.record(format!("running: fence {fenced:?}"));
    assert_eq!(fenced, Ok(FenceOutcome::ConfirmedGone { signalled: true }));
    assert!(
        !running(root) && !running(child),
        "running: a member survived the fence"
    );
    assert!(
        host.running(unrelated.id()).is_some(),
        "running: the unrelated process {} did not survive",
        unrelated.id()
    );
    assert_eq!(recorded.inspect(), RecordedExecutionState::Gone);
    case.remove();

    // 3: the root ended and left a child in the session cgroup.
    let case = Case::new(&env.delegated_root, "leftover");
    let session = case.session_dir();
    let (root, start) = lost_runner(&case.report(), &session, AGENT_LEAVING_CHILD, true);
    let child = reported(&case.report(), "child");
    wait_until("the root is reaped", || stat(root).is_none());
    let recorded = record(&session, root, start);
    let state = recorded.inspect();
    log.record(format!("leftover: root {root}, child {child}: {state:?}"));
    assert_eq!(
        state,
        RecordedExecutionState::RootEnded {
            members: vec![child]
        }
    );
    assert_eq!(
        recorded.fence(PATIENCE),
        Ok(FenceOutcome::ConfirmedGone { signalled: true })
    );
    assert!(!running(child), "leftover: the child survived the fence");
    case.remove();

    // 4: the root's PID is reused by an unrelated process.
    let case = Case::new(&env.delegated_root, "reuse");
    let session = case.session_dir();
    let (root, start) = lost_runner(&case.report(), &session, AGENT_EXITING, true);
    wait_until("the root is reaped", || stat(root).is_none());
    let mut reuser = host.spawn_unrelated_with_pid(root).expect("reuse the root's pid");
    let reuser_start = stat(root).map(|(_, start)| start);
    log.record(format!(
        "reuse: root {root}@{start}, reuser started at {reuser_start:?}"
    ));
    assert_ne!(
        reuser_start,
        Some(start),
        "reuse: the reuser has the root's start time"
    );
    let recorded = record(&session, root, start);
    let state = recorded.inspect();
    log.record(format!("reuse: {state:?}"));
    assert_eq!(
        state,
        RecordedExecutionState::Gone,
        "reuse: the reuser was taken for the root"
    );
    assert_eq!(
        recorded.fence(PATIENCE),
        Ok(FenceOutcome::ConfirmedGone { signalled: false })
    );
    assert!(
        running(root),
        "reuse: the process reusing {root} did not survive the fence"
    );
    case.remove();

    // 5: a root that never joined the session cgroup.
    let case = Case::new(&env.delegated_root, "outside");
    let session = case.session_dir();
    let (root, start) = lost_runner(&case.report(), &session, AGENT_WITH_CHILD, false);
    let child = reported(&case.report(), "child");
    let recorded = record(&session, root, start);
    let state = recorded.inspect();
    log.record(format!("outside: root {root}: {state:?}"));
    assert_eq!(state, RecordedExecutionState::OutsideContainment);
    let fenced = recorded.fence(PATIENCE);
    log.record(format!("outside: fence {fenced:?}"));
    assert!(
        matches!(fenced, Err(FenceRefusal::OutsideContainment(_))),
        "outside: fence {fenced:?}"
    );
    assert!(
        running(root) && running(child),
        "outside: the refused fence signalled"
    );
    // Only the test's own namespace holds these; it retires them itself.
    for pid in [child, root] {
        // SAFETY: kill(2) on a process this test started, in its own PID
        // namespace; neither is PID 1 nor this process.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
    wait_until("the outside tree is gone", || {
        !running(root) && !running(child)
    });
    case.remove();

    // 6: a recorded path that holds this process.
    let own = ah_proc_contain::linux::own_cgroup_dir().expect("own cgroup");
    let recorded = ExecutionContainmentRecord {
        cgroup: own.clone(),
        root_pid: unrelated.id(),
        root_start_ticks: stat(unrelated.id()).map(|(_, start)| start).expect("start"),
        ..record(&own, 0, 0)
    };
    let state = recorded.inspect();
    log.record(format!("own cgroup {}: {state:?}", own.display()));
    assert!(
        matches!(state, RecordedExecutionState::Unverifiable { .. }),
        "own cgroup: read as {state:?}"
    );
    let fenced = recorded.fence(PATIENCE);
    assert!(
        matches!(fenced, Err(FenceRefusal::Unverifiable(_))),
        "own cgroup: fence {fenced:?}"
    );
    assert!(
        host.running(unrelated.id()).is_some(),
        "own cgroup: the fence signalled"
    );

    unrelated.kill().expect("kill the unrelated process");
    unrelated.wait().expect("reap the unrelated process");
    reuser.kill().expect("kill the reuser");
    reuser.wait().expect("reap the reuser");
    log.record("all cases passed");
}
