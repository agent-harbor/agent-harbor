// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS classifier tests (anti-halting status M12 and M16) against the
//! real `ah-hang-diag-fixtures` binaries.
//!
//! The whole-ladder classification of every fixture is in
//! `engine::tests_macos`; these pin the per-level building blocks: what one
//! snapshot shows, what two snapshots add, and what `sample(1)` adds.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ah_hang_diag_fixtures::FixtureStdin;
use ah_proc_inspect::macos::libproc::ThreadRunState;

use super::snapshot::ProcessSnapshot;
use super::{MACOS_DEGRADED_NOTE, MacosClassifier};
use crate::category::BlockedCategory;
use crate::error::DiagError;
use crate::stack::macos::{MacosStackSampler, task_port_available};
use crate::test_support::{TestLog, fixture};
use crate::traits::Classifier;

/// Mach run states are read per thread: a spinning fixture has a running,
/// CPU-hot thread; a fixture blocked on its terminal has only waiting ones.
#[test]
fn test_macos_thread_state() {
    let mut log = TestLog::new("test_macos_thread_state");
    let spinner = fixture("hang_busyloop_cpu", FixtureStdin::Null);
    let blocked = fixture("hang_stdin_block", FixtureStdin::Pty);
    // The scheduler's usage is decayed; give the spinner a moment to climb.
    std::thread::sleep(Duration::from_millis(300));

    let hot = ProcessSnapshot::capture(spinner.pid()).expect("snapshot spinner");
    let idle = ProcessSnapshot::capture(blocked.pid()).expect("snapshot blocked");
    log.line(format!(
        "spinner: {:#?}\nblocked: {:#?}",
        hot.threads, idle.threads
    ));
    assert!(
        hot.threads
            .iter()
            .any(|t| t.run_state == ThreadRunState::Running && t.cpu_usage_permille >= 500),
        "the spinner has a running, hot thread: {log}"
    );
    assert!(
        idle.all_threads_blocked(),
        "every thread of the blocked fixture waits: {log}"
    );
    assert!(idle.stdin_is_tty(), "its stdin is the pty: {log}");
    assert!(
        idle.task.controlling_tty.is_some() && idle.terminal_foreground(),
        "{log}"
    );
}

/// A connect the peer never answers is visible in one snapshot as a TCP
/// socket in `SYN_SENT`, and is classified as a network hang at L0.
#[test]
fn test_macos_socket_connecting() {
    let mut log = TestLog::new("test_macos_socket_connecting");
    let connecting = fixture("hang_network_connect", FixtureStdin::Null);
    let classification = MacosClassifier::new().classify_quick(connecting.pid()).expect("classify");
    log.line(format!("{classification:#?}"));
    assert_eq!(classification.category, BlockedCategory::Network, "{log}");
    assert!(classification.confidence >= 0.85, "{log}");
    assert!(
        classification.evidence.iter().any(|line| line.contains("SYN_SENT")),
        "{log}"
    );
}

/// Every macOS classification says it is degraded and why, and the stack
/// fallback marks its observation degraded too.
#[test]
fn test_macos_degraded_flag() {
    let mut log = TestLog::new("test_macos_degraded_flag");
    let blocked = fixture("hang_stdin_block", FixtureStdin::Pty);
    let quick = MacosClassifier::new().classify_quick(blocked.pid()).expect("L0");
    let detailed = MacosClassifier::new().classify_detailed(blocked.pid()).expect("L1");
    log.line(format!("L0: {quick:#?}\nL1: {detailed:#?}"));
    for classification in [&quick, &detailed] {
        assert!(
            classification.evidence.iter().any(|line| line == MACOS_DEGRADED_NOTE),
            "{log}"
        );
    }
    let observation = MacosStackSampler::new()
        .sample(
            blocked.pid(),
            Duration::from_millis(10),
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .expect("sample");
    log.line(&observation.degraded_reason);
    assert!(observation.degraded_reason.contains("sample(1)"), "{log}");
}

/// Without the debugger entitlement nothing needs `task_for_pid`: another
/// user's process is refused gracefully, and the task port of our own
/// fixture is (correctly) unavailable.
#[test]
fn test_macos_no_entitlement() {
    let mut log = TestLog::new("test_macos_no_entitlement");
    // SAFETY: plain getter.
    assert_ne!(unsafe { libc::geteuid() }, 0, "must not run as root");
    let refused = MacosClassifier::new().classify_quick(1);
    log.line(format!("{refused:?}"));
    assert!(
        matches!(refused, Err(DiagError::PermissionDenied(_))),
        "{log}"
    );
    let blocked = fixture("hang_stdin_block", FixtureStdin::Pty);
    assert!(!task_port_available(blocked.pid()), "{log}");
    // ...and still the fixture is classified without it.
    let classification = MacosClassifier::new().classify_detailed(blocked.pid()).expect("L1");
    assert_eq!(
        classification.category,
        BlockedCategory::Interactive,
        "{log}"
    );
}

/// L1's two snapshots separate a user-space spin, a polling loop and a
/// quiescent wait — the cases one snapshot cannot tell apart.
#[test]
fn test_macos_l1_separates_spinning_polling_and_quiescent() {
    let mut log = TestLog::new("test_macos_l1_separates_spinning_polling_and_quiescent");
    let classifier = MacosClassifier::new();
    let spinner = fixture("hang_busyloop_cpu", FixtureStdin::Null);
    let poller = fixture("hang_busyloop_sleep", FixtureStdin::Null);
    let blocked = fixture("hang_stdin_block", FixtureStdin::Pty);

    let spin = classifier.classify_detailed(spinner.pid()).expect("spin");
    let poll = classifier.classify_detailed(poller.pid()).expect("poll");
    let wait = classifier.classify_detailed(blocked.pid()).expect("wait");
    log.line(format!("spin: {spin:#?}\npoll: {poll:#?}\nwait: {wait:#?}"));

    assert_eq!(spin.category, BlockedCategory::BusyLoop, "{log}");
    assert!(spin.confidence >= 0.8, "{log}");
    assert_eq!(poll.category, BlockedCategory::BusyLoop, "{log}");
    assert!(
        (0.55..0.7).contains(&poll.confidence),
        "polling alone is a modest reading: {log}"
    );
    assert_eq!(wait.category, BlockedCategory::Interactive, "{log}");
    assert!(
        (0.65..0.8).contains(&wait.confidence),
        "a terminal wait without stacks is honestly uncertain: {log}"
    );
}

/// `sample(1)` is used when the task port is unavailable, and its report
/// shows the blocked thread's innermost frame.
#[test]
fn test_sample_tool_fallback() {
    let mut log = TestLog::new("test_sample_tool_fallback");
    let blocked = fixture("hang_stdin_block", FixtureStdin::Pty);
    let observation = MacosStackSampler::new()
        .sample(
            blocked.pid(),
            Duration::from_millis(10),
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .expect("sample");
    log.line(format!("{:#?}", observation.report));
    assert!(!observation.entitled, "{log}");
    let main = observation.report.threads.first().expect("a thread");
    assert!(main.samples > 10, "{log}");
    assert_eq!(
        main.dominant().and_then(|path| path.leaf()).map(|frame| frame.symbol.as_str()),
        Some("read"),
        "the main thread is blocked in read(): {log}"
    );
}
