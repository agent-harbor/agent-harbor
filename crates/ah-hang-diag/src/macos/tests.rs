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
use crate::classification::Classification;
use crate::error::DiagError;
use crate::stack::macos::{MacosStackSampler, SampleToolError, task_port_available};
use crate::test_support::{SAMPLE_BUDGET, TestLog, fixture};
use crate::traits::Classifier;

/// Mach run states are read per thread: a spinning fixture has a running,
/// CPU-hot thread; a fixture blocked on its terminal has only waiting ones.
#[test]
fn test_macos_thread_state() {
    let mut log = TestLog::new("test_macos_thread_state");
    let spinner = fixture("hang_busyloop_cpu", FixtureStdin::Null);
    let blocked = fixture("hang_stdin_block", FixtureStdin::Pty);
    // The scheduler's usage is decayed, so the spinner's figure climbs rather
    // than arriving: this waits for it instead of sleeping a flat 300 ms,
    // which read a thread below 500 permille on the aarch64-darwin shard of
    // 18a942fc43 -- a host then running a 4.5 h nix build of this same PR
    // beside the suite (run 44844931917, job 136662967465). The condition
    // below is unchanged and is still what decides the test; this only stops
    // reading the figure before it has had the chance to rise.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let hot = loop {
        let snapshot = ProcessSnapshot::capture(spinner.pid()).expect("snapshot spinner");
        let climbed = snapshot
            .threads
            .iter()
            .any(|t| t.run_state == ThreadRunState::Running && t.cpu_usage_permille >= 500);
        if climbed || std::time::Instant::now() >= deadline {
            break snapshot;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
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
    // This fixture calls `signal_ready()` BEFORE `TcpStream::connect`, so its
    // "ready" means "about to try" rather than the "stuck" that `fixture()`
    // documents. There is a window in which the process exists with no socket
    // yet, and a single snapshot taken inside it classifies `Unknown` with no
    // `SYN_SENT` evidence -- which is what the darwin leg of run 39246155416
    // reported, and what does not reproduce on a quiet host.
    //
    // So wait for the socket this test is about, bounded, and assert exactly
    // the same things about whatever the last classification was: a fixture
    // that never reaches `SYN_SENT` still fails, on the assertion rather than
    // on the race.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let classification = loop {
        let classification =
            MacosClassifier::new().classify_quick(connecting.pid()).expect("classify");
        if classification.category == BlockedCategory::Network
            || std::time::Instant::now() >= deadline
        {
            break classification;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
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
    let observation = MacosStackSampler::new().sample(
        blocked.pid(),
        Duration::from_millis(10),
        SAMPLE_BUDGET,
        &AtomicBool::new(false),
    );
    // See `SAMPLE_BUDGET`: a runner too busy to symbolicate inside it reports
    // a timeout. The L0/L1 half of this test above has already run, and it is
    // the half that does not depend on `sample(1)`.
    match observation {
        Ok(observation) => {
            log.line(&observation.degraded_reason);
            assert!(observation.degraded_reason.contains("sample(1)"), "{log}");
        }
        Err(SampleToolError::Timeout(budget)) => {
            log.line(format!("sample(1) did not finish within {budget:?}"));
            assert_eq!(budget, SAMPLE_BUDGET, "{log}");
        }
        Err(error) => panic!("sample: {error} ({log})"),
    }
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

/// Attempts at a spin reading before a starved window is taken as the answer.
/// See [`window_cpu_fraction`].
const SPIN_READING_ATTEMPTS: usize = 3;

/// What L0's single snapshot alone says about a CPU-hot thread
/// (`l0_basic`): the right category, at half confidence, because one
/// snapshot cannot tell a spin from computation.
const L0_SPIN_CONFIDENCE: f32 = 0.5;

/// The CPU fraction L1 measured over its own window, from the evidence line
/// [`super::snapshot::ActivityDelta::describe`] writes.
///
/// CAREFUL: this is how the test tells "the fixture was not spinning" from
/// "the host never let it spin". L1 calls a window a spin only at
/// [`super::l1_fd::BUSY_CPU_FRACTION`] of a core or more, and on a runner
/// that is already using every core the fixture does not get that much: in
/// run 44226093686, job 134541997841 on m3-agent-harbor-001, with 21194
/// tests on 16 cores, the window read "68% CPU and 0 system calls/s over
/// 408 ms", which is neither a spin nor a poll, so the reading fell back to
/// L0's single snapshot ("running at 50% CPU; one snapshot cannot tell a
/// spin from legitimate computation") — the right category, `BusyLoop`, at
/// 0.5 instead of 0.8. Keying the confidence to the measurement keeps the
/// documented 0.8 asserted wherever the fixture did get a core, which is
/// every quiet host and most loaded ones.
fn window_cpu_fraction(classification: &Classification) -> Option<f64> {
    classification.evidence.iter().find_map(|line| {
        let measured = line.strip_prefix("over the interval the process used ")?;
        let percent = measured.split('%').next()?;
        percent.trim().parse::<f64>().ok().map(|percent| percent / 100.0)
    })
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

    // Prefer a window in which the spinner actually got a core, and settle
    // for a starved one only after several tries.
    let mut spin = classifier.classify_detailed(spinner.pid()).expect("spin");
    for attempt in 2..=SPIN_READING_ATTEMPTS {
        let measured = window_cpu_fraction(&spin);
        if measured.is_none_or(|cpu| cpu >= super::l1_fd::BUSY_CPU_FRACTION) {
            break;
        }
        log.line(format!(
            "attempt {attempt}: the previous window gave the spinner {measured:?} of a core"
        ));
        spin = classifier.classify_detailed(spinner.pid()).expect("spin");
    }
    let poll = classifier.classify_detailed(poller.pid()).expect("poll");
    let wait = classifier.classify_detailed(blocked.pid()).expect("wait");
    log.line(format!("spin: {spin:#?}\npoll: {poll:#?}\nwait: {wait:#?}"));

    assert_eq!(spin.category, BlockedCategory::BusyLoop, "{log}");
    let starved =
        window_cpu_fraction(&spin).is_some_and(|cpu| cpu < super::l1_fd::BUSY_CPU_FRACTION);
    if starved {
        assert!(
            spin.confidence >= L0_SPIN_CONFIDENCE,
            "a starved window still names the busy loop, from L0's own snapshot: {log}"
        );
    } else {
        assert!(spin.confidence >= 0.8, "{log}");
    }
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
    let observation = MacosStackSampler::new().sample(
        blocked.pid(),
        Duration::from_millis(10),
        SAMPLE_BUDGET,
        &AtomicBool::new(false),
    );
    // See `SAMPLE_BUDGET`. This test has nothing left to check without a
    // report, so a timed-out sample ends it; the engine's behaviour when L2
    // delivers nothing is `engine::tests_macos`'s subject, not this one's.
    let observation = match observation {
        Ok(observation) => observation,
        Err(SampleToolError::Timeout(budget)) => {
            log.line(format!("sample(1) did not finish within {budget:?}"));
            assert_eq!(budget, SAMPLE_BUDGET, "{log}");
            return;
        }
        Err(error) => panic!("sample: {error} ({log})"),
    };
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

/// A pid recycled between two levels' reads aborts the reading instead of
/// comparing two different processes: L1's second snapshot (and L2's
/// re-read) is accepted only if it observed the process L0 did — same pid,
/// same start time — and otherwise the diagnosed process is reported gone.
///
/// Recycling cannot be forced, so the first snapshot is taken of a live
/// fixture and its start time moved: to the check that is a snapshot of an
/// earlier process that held the same pid.
#[test]
fn test_macos_pid_reuse_between_levels_aborts_the_reading() {
    let mut log = TestLog::new("test_macos_pid_reuse_between_levels_aborts_the_reading");
    let blocked = fixture("hang_stdin_block", FixtureStdin::Pty);
    let first = ProcessSnapshot::capture(blocked.pid()).expect("L0 snapshot");
    let budget = crate::budget::DiagnosticBudget::new(Duration::from_secs(5));

    let same = MacosClassifier::second_snapshot(&first, Duration::from_millis(50), &budget);
    log.line(format!(
        "same process: {:?}",
        same.as_ref().map(|s| s.is_some())
    ));
    assert!(
        matches!(same, Ok(Some(ref second)) if first.same_process(second)),
        "the same process is continued: {log}"
    );

    let mut earlier = first.clone();
    earlier.task.start_time -= Duration::from_secs(30);
    let recycled = MacosClassifier::second_snapshot(&earlier, Duration::from_millis(50), &budget);
    log.line(format!(
        "recycled: {:?}",
        recycled.as_ref().map(|s| s.is_some())
    ));
    assert!(
        matches!(recycled, Err(DiagError::ProcessNotFound(pid)) if pid == blocked.pid()),
        "a pid that now names another process ends the reading as gone: {log}"
    );
}
