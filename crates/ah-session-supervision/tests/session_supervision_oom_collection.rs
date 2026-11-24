// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §5 and milestone M4 (deliverable 12): the
//! authoritative OOM evidence of a supervised Linux execution is collected
//! from the session cgroup the containment controller creates, and handed to
//! `classify_termination` with its source.
//!
//! Nothing is mocked. The test runs in a delegated systemd user scope it
//! starts for itself (`ah_proc_contain::contract::linux::isolated`), so it
//! owns a cgroup subtree and kills only processes it started; it fails with
//! the remedy when the host cannot delegate one. In the host's PID namespace,
//! so that the kernel's OOM-kill record names the same pid the supervisor
//! sees. One session cgroup holds three executions in turn, each started only
//! after the previous one is confirmed gone:
//!
//! 1. a shell that grows past the session cgroup's `memory.max` (a limit this
//!    test sets on its own cgroup) and is OOM-killed by the kernel:
//!    `ConfirmedOom` from the cgroup counters (0 to at least 1), and, where
//!    this user can read the kernel log, the kernel record naming its pid;
//! 2. a `sleep` the test kills with `SIGKILL` from outside, with the counters
//!    already non-zero from execution 1: the generic unexpected termination,
//!    counters unchanged from this execution's baseline (an absolute reading
//!    would show an OOM kill here);
//! 3. a shell that exits 137 by itself: the generic unexpected termination,
//!    counters unchanged.
//!
//! Its output goes to its own log file (`contract::TestLog`), named on stderr
//! only when it fails.

#![cfg(target_os = "linux")]

use std::fs;
use std::process::Command;
use std::time::Duration;

use ah_domain_types::RecoveryCause;
use ah_domain_types::session_supervision::{OomEvidenceSource, RecoveryEvidenceClass};
use ah_proc_contain::ContainedProcess;
use ah_proc_contain::contract::TestLog;
use ah_proc_contain::contract::linux::{Isolation, isolated};
use ah_proc_contain::linux::SessionContainer;
use ah_session_supervision::session_oom::{
    KernelLogAccess, SupervisedExecution, launch_session_execution,
};

const NAME: &str = "test_session_supervision_oom_evidence_is_collected_from_the_session_cgroup";

/// The fixture's memory bound on its own session cgroup.
const MEMORY_MAX: &str = "64M";

fn counters(source: &OomEvidenceSource) -> Option<(u64, u64, u64, u64)> {
    match source {
        OomEvidenceSource::CgroupMemoryEvents {
            oom_kill_before,
            oom_kill_after,
            oom_group_kill_before,
            oom_group_kill_after,
            ..
        } => Some((
            *oom_kill_before,
            *oom_kill_after,
            *oom_group_kill_before,
            *oom_group_kill_after,
        )),
        _ => None,
    }
}

fn retire(execution: &SupervisedExecution) {
    let _ = execution.process.kill();
    assert_eq!(
        execution.process.wait_empty(Duration::from_secs(30)),
        Ok(true),
        "the execution rooted at {} was not confirmed gone",
        execution.process.root_pid()
    );
}

/// Execution 2 or 3: generic unexpected termination with unchanged counters.
fn assert_generic(
    log: &mut TestLog,
    what: &str,
    execution: &SupervisedExecution,
    failures: &mut Vec<String>,
) {
    let (evidence, collected) = execution.classify_end();
    let collected = collected.expect("collected evidence");
    let cgroup = collected.sources.iter().find_map(counters);
    log.record(format!(
        "{what}: {:?} cause {:?}, counters {cgroup:?}",
        evidence.class(),
        evidence.recovery_cause()
    ));
    if evidence.recovery_cause() != Some(RecoveryCause::UnexpectedTermination)
        || evidence.class() != RecoveryEvidenceClass::VanishedProcess
        || evidence.oom_source().is_some()
    {
        failures.push(format!(
            "{what}: classified {:?} / {:?}",
            evidence.class(),
            evidence.recovery_cause()
        ));
    }
    match cgroup {
        Some((before, after, group_before, group_after))
            if before == after && group_before == group_after => {}
        other => failures.push(format!("{what}: counters moved or missing: {other:?}")),
    }
    if collected.kernel_log != KernelLogAccess::NotConsulted {
        failures.push(format!(
            "{what}: the kernel log was consulted without a kill: {:?}",
            collected.kernel_log
        ));
    }
}

#[test]
fn test_session_supervision_oom_evidence_is_collected_from_the_session_cgroup() {
    let Some(env) = isolated(NAME, Isolation::DelegatedScope) else {
        return;
    };
    let mut log = TestLog::new(NAME).expect("test log");
    let session = SessionContainer::with_cgroup(&env.delegated_root, "ah-oom-session")
        .unwrap_or_else(|error| panic!("session cgroup: {error}"));
    let dir = session.cgroup_dir().expect("cgroup tier").to_path_buf();
    assert!(
        session.memory_events_available(),
        "the session cgroup {} has no memory.events: the memory controller is not delegated \
         to this user (remedy: a systemd user manager with the memory controller enabled)",
        dir.display()
    );
    fs::write(dir.join("memory.max"), MEMORY_MAX).expect("memory.max");
    if dir.join("memory.swap.max").exists() {
        fs::write(dir.join("memory.swap.max"), "0").expect("memory.swap.max");
    }
    let mut failures = Vec::new();

    // 1. A real kernel OOM kill of the execution's root.
    let mut grow = Command::new("sh");
    grow.args([
        "-c",
        r#"x=$(head -c 1000000000 /dev/zero | tr '\0' a); echo "${#x}""#,
    ]);
    let oom = launch_session_execution(&session, grow).expect("launch 1");
    assert!(
        oom.oom.is_ok(),
        "no OOM baseline: {:?}",
        oom.oom.as_ref().err()
    );
    let ended = oom.process.wait_root(Duration::from_secs(120));
    let (evidence, collected) = oom.classify_end();
    let collected = collected.expect("collected evidence");
    log.record(format!(
        "OOM: root {} ended {ended:?}; {:?} source {:?}; kernel log {:?}",
        oom.process.root_pid(),
        evidence.class(),
        evidence.oom_source(),
        collected.kernel_log
    ));
    if evidence.recovery_cause() != Some(RecoveryCause::ConfirmedOom) {
        failures.push(format!(
            "OOM: classified {:?} / {:?}",
            evidence.class(),
            evidence.recovery_cause()
        ));
    }
    match evidence.oom_source().and_then(counters) {
        Some((0, after, _, _)) if after >= 1 => {}
        other => failures.push(format!(
            "OOM: the recorded source is not the counters 0 -> n: {other:?}"
        )),
    }
    let names_root = collected.sources.iter().any(|source| {
        matches!(source, OomEvidenceSource::KernelOomKill { victim_pid, .. } if *victim_pid == oom.process.root_pid())
    });
    match &collected.kernel_log {
        KernelLogAccess::DevKmsg | KernelLogAccess::Journal => {
            if !names_root {
                failures.push(format!(
                    "OOM: the kernel log was readable ({:?}) but no record names root {}",
                    collected.kernel_log,
                    oom.process.root_pid()
                ));
            }
        }
        KernelLogAccess::Unavailable { reason } => {
            log.record(format!(
                "OOM: the kernel record is not readable without privileges here: {reason}"
            ));
        }
        KernelLogAccess::NotConsulted => {
            failures.push("OOM: the kernel log was not consulted".into())
        }
    }
    retire(&oom);

    // 2. SIGKILL from outside, with a non-zero baseline.
    let mut sleep = Command::new("sleep");
    sleep.arg("300");
    let killed = launch_session_execution(&session, sleep).expect("launch 2");
    std::thread::sleep(Duration::from_millis(200));
    // SAFETY: the root is this test's execution and stays unreaped (its PID
    // reserved) until the container confirms it gone.
    unsafe { libc::kill(killed.process.root_pid() as i32, libc::SIGKILL) };
    assert!(
        killed.process.wait_root(Duration::from_secs(30)).is_some(),
        "the killed root did not end"
    );
    let baseline = killed.oom.as_ref().map(|c| c.watch().baseline().oom_kill);
    if baseline.map_or(true, |kills| kills == 0) {
        failures.push(format!(
            "SIGKILL: the baseline should hold execution 1's kill: {baseline:?}"
        ));
    }
    assert_generic(&mut log, "SIGKILL from outside", &killed, &mut failures);
    retire(&killed);

    // 3. Exit 137 by itself.
    let mut exit = Command::new("sh");
    exit.args(["-c", "exit 137"]);
    let exited = launch_session_execution(&session, exit).expect("launch 3");
    assert!(
        exited.process.wait_root(Duration::from_secs(30)).is_some(),
        "exit 137 did not end"
    );
    assert_generic(&mut log, "exit 137", &exited, &mut failures);
    retire(&exited);

    session.remove().expect("remove the session cgroup");
    for failure in &failures {
        log.record(format!("failure: {failure}"));
    }
    assert!(
        failures.is_empty(),
        "OOM collection failures:\n{}",
        failures.join("\n")
    );
}
