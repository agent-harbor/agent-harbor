// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §4 step 6 and Task-Resource-Management §8.3:
//! the shared process-tree fence contract suite
//! (`ah_proc_contain::contract`), run on Linux against both boundaries of
//! the session containment controller (`ah_proc_contain::linux::session`):
//! the session cgroup under a delegated parent, and the process group with
//! pidfd-pinned identities. Milestones M4m and M4w run the same suite on
//! macOS and Windows.
//!
//! No mock: the trees are real `sh` processes, the cgroup is a real cgroup
//! v2 directory, and PID reuse is forced through the kernel's own
//! `ns_last_pid`. The test runs isolated (`contract::linux::isolated`): in a
//! delegated systemd user scope and a new user and PID namespace, so every
//! process it can see or signal is its own. It fails with the remedy when
//! the host cannot provide that isolation. Its output goes to its own log
//! file (`contract::TestLog`), named on stderr only when it fails.

#![cfg(target_os = "linux")]

use ah_proc_contain::ProcessContainer;
use ah_proc_contain::contract::linux::{Isolation, LinuxHost, isolated};
use ah_proc_contain::contract::{Boundaries, ContractReport, TestLog, run};
use ah_proc_contain::linux::SessionContainer;
use std::sync::atomic::{AtomicU32, Ordering};

const NAME: &str = "test_session_supervision_process_tree_fence_platform_contract";

fn summarize(boundary: &str, report: &ContractReport) -> String {
    format!(
        "{boundary}: {} checks, {} failures, not applicable: {:?}",
        report.checks,
        report.failures.len(),
        report.not_applicable
    )
}

#[test]
fn test_session_supervision_process_tree_fence_platform_contract() {
    let Some(env) = isolated(NAME, Isolation::DelegatedScopeAndPidNamespace) else {
        return;
    };
    let mut log = TestLog::new(NAME).expect("test log");
    let host = LinuxHost::new().unwrap_or_else(|missing| panic!("contract host: {missing}"));
    let work = tempfile::tempdir().expect("scratch directory");
    let serial = AtomicU32::new(0);

    let cgroup_factory = || -> Box<dyn ProcessContainer> {
        let name = format!("ah-contract-{}", serial.fetch_add(1, Ordering::Relaxed));
        Box::new(
            SessionContainer::with_cgroup(&env.delegated_root, &name)
                .unwrap_or_else(|error| panic!("session cgroup {name}: {error}")),
        )
    };
    let cgroup = run(
        &cgroup_factory,
        &host,
        &work.path().join("cgroup"),
        Boundaries::SharedPerContainer,
    );

    let group_factory = || -> Box<dyn ProcessContainer> {
        let name = format!("contract-{}", serial.fetch_add(1, Ordering::Relaxed));
        Box::new(
            SessionContainer::process_group_only(&name)
                .unwrap_or_else(|error| panic!("process-group session {name}: {error}")),
        )
    };
    let group = run(
        &group_factory,
        &host,
        &work.path().join("pgrp"),
        Boundaries::SharedPerContainer,
    );

    log.record(summarize("session cgroup", &cgroup));
    log.record(summarize("process group", &group));
    for failure in cgroup.failures.iter().chain(&group.failures) {
        log.record(format!("failure: {failure}"));
    }
    // Vacuity guards: every case made its checks, and the escape-proof case
    // ran for the cgroup tier and was declared out of reach for the
    // process-group tier only.
    assert!(
        cgroup.checks >= 30 && group.checks >= 25,
        "too few checks ran"
    );
    assert!(
        cgroup.not_applicable.is_empty(),
        "the session cgroup skipped a case: {:?}",
        cgroup.not_applicable
    );
    assert_eq!(group.not_applicable.len(), 1, "{:?}", group.not_applicable);
    let failures: Vec<_> = cgroup
        .failures
        .iter()
        .map(|failure| format!("session cgroup: {failure}"))
        .chain(group.failures.iter().map(|failure| format!("process group: {failure}")))
        .collect();
    assert!(
        failures.is_empty(),
        "contract failures:\n{}",
        failures.join("\n")
    );
}
