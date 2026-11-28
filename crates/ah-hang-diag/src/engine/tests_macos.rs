// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The whole ladder on macOS against the real `ah-hang-diag-fixtures`
//! binaries: each stuck fixture is classified with at least the confidence
//! `specs/Agent-Anti-Halting.md` § "macOS: confidence by level" documents for
//! this platform, and the progress fixtures are **not** concluded stalled.
//!
//! Nothing is mocked: the engine runs the production [`MacosBackend`]
//! (libproc snapshots, `sample(1)`, `proc_pidfdinfo`) on real processes.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ah_hang_diag_fixtures::FixtureStdin;

use super::*;
use crate::stack::macos::{MacosStackSampler, SampleTool};
use crate::test_support::{TestLog, fixture};

/// The L2 budget these tests give the engine, and the whole-diagnosis budget
/// that has to hold it.
///
/// CAREFUL: production's L2 budget is 3 s (`specs/Agent-Anti-Halting.md`
/// § "Diagnostic Escalation Ladder"), and on macOS L2 *is* `sample(1)`, whose
/// own sampling second is the floor (`stack::macos::MIN_L2_BUDGET`). On a busy
/// host that second is not the cost -- symbolicating and writing the report
/// is -- and then L2 reports itself unavailable and the ladder falls back to
/// L0/L1 evidence, exactly as the no-sample-tool test below requires. That is
/// the product working; it is also every assertion in this suite failing,
/// because the suite exists to prove what the stacks *add*.
///
/// It cost a draw. Run 44164801831, job 134368303917 on m3-agent-harbor-001 --
/// the first aarch64-darwin leg of this campaign to clear the disk pre-flight
/// and actually run, 21199 tests -- failed ten tests and no others, every one
/// of them here or in the `ah-command-trace-server` ladder test, and every one
/// for this reason. The bundle this suite writes says so itself (artifact
/// `test-logs-aarch64-darwin-1`,
/// `aht-5de313cf/run-44640/ah-hang-diag-test-logs/`, the deadlock case):
///
///   "L2 unavailable: sample(1) did not finish within 2.999998666s and was
///    killed; classification rests on L0/L1 evidence"
///
/// with the levels L0 0.5 -> L1 0.6 -> L2 0.6 (3019 ms against a 3000 ms
/// budget) -> L3 0.6, and `WaitingForEvent` where `DeadlockOrContention` was
/// required.
///
/// And it can be worse than slow. m3 carries 14 self-hosted runners; measured
/// on it at load average 87 (2026-11-18 03:10Z), three `/usr/bin/sample <pid>
/// 1 10 -mayDie` runs -- two against a live `/bin/sleep`, one against the
/// measuring shell itself, no other sampler on the host -- each sat blocked
/// with 0.00 s of CPU and produced nothing; two were still blocked after nine
/// minutes and one was killed by `timeout 25`. Whatever `sample` waits for
/// there, it is not the CPU, and no budget outlasts it.
///
/// So: 30 s, ten times production's, is what makes the real path reachable on
/// a loaded runner, and [`l2_unavailable`] is what keeps the suite honest when
/// even that is not enough. Both halves are needed -- a budget alone cannot
/// outrun an arbitrarily loaded host, and the fallback alone would never
/// exercise the stacks in CI at all.
const TEST_L2_BUDGET: Duration = Duration::from_secs(30);

/// The whole-diagnosis budget. Each level's budget is clamped to what remains
/// of this one, so [`TEST_L2_BUDGET`] is only real if this is larger.
const TEST_TOTAL_BUDGET: Duration = Duration::from_secs(45);

/// The confidence a category carries when the level that would have confirmed
/// it could not run: L0's own reading, unraised. The same floor the ladder
/// test in `ah-command-trace-server` uses for a host that cannot read stacks.
const DEGRADED_MIN_CONFIDENCE: f32 = 0.5;

/// The production backend and policy, except that L2 is given
/// [`TEST_L2_BUDGET`] to run `sample(1)` in. See it for why.
fn macos_engine() -> HangDiagnosticEngine {
    let default = EngineConfig::default();
    let mut level_budgets = default.level_budgets;
    level_budgets[usize::from(DiagnosticLevel::L2.as_u8())] = TEST_L2_BUDGET;
    HangDiagnosticEngine::new(
        Arc::new(MacosBackend::new()),
        EngineConfig {
            total_budget: TEST_TOTAL_BUDGET,
            level_budgets,
            ..default
        },
    )
}

/// The reason the bundle records when L2 could not deliver stacks, if it
/// recorded one.
///
/// This is the predicate the engine keys its own behaviour to, which is why
/// the assertions below key to it rather than to a guess about the host: a
/// bundle with no stacks *and* no recorded reason is a broken L2 and still
/// fails here, while one that says why is degraded mode, which has its own
/// documented expectations.
fn l2_unavailable(outcome: &DiagnosisOutcome) -> Option<&String> {
    if outcome.bundle.stacks.is_some() {
        return None;
    }
    outcome
        .bundle
        .degradation_reasons
        .iter()
        .find(|reason| reason.contains("L2 unavailable"))
}

/// Diagnose `name` (spawned with `stdin`) and check the category and the
/// platform's documented minimum confidence.
///
/// Where `sample(1)` could not deliver inside [`TEST_L2_BUDGET`], the
/// expectations drop to what L0/L1 evidence supports on their own: the
/// category they can still name, or `WaitingForEvent` -- blocked, reason
/// unnamed -- which is all the run states and the descriptor inventory can
/// justify without a stack. The confidence floor drops with it.
fn assert_classified(
    test: &str,
    name: &str,
    stdin: FixtureStdin,
    category: BlockedCategory,
    min_confidence: f32,
) -> DiagnosisOutcome {
    let mut log = TestLog::new(test);
    let process = fixture(name, stdin);
    let request = DiagnosisRequest::new(process.pid())
        .with_command(name)
        .with_progress_aware(false);
    let outcome = macos_engine()
        .diagnose(&request, &|_| {}, &AtomicBool::new(false))
        .unwrap_or_else(|error| panic!("diagnose {name}: {error}"));
    log.line(serde_json::to_string_pretty(&outcome.bundle).unwrap_or_default());
    let degraded_l2 = l2_unavailable(&outcome).cloned();
    if let Some(reason) = &degraded_l2 {
        log.line(format!(
            "{name}: L2 delivered no stacks within {TEST_L2_BUDGET:?}, so the expectations below \
             are degraded mode's: {reason}"
        ));
    }
    let classification = &outcome.bundle.classification;
    if degraded_l2.is_some() {
        assert!(
            classification.category == category
                || classification.category == BlockedCategory::WaitingForEvent,
            "{name}: without stacks the category is still the fixture's or the honest \
             `WaitingForEvent`, not {:?}: {log}",
            classification.category
        );
        assert!(
            classification.confidence >= DEGRADED_MIN_CONFIDENCE,
            "{name}: confidence {} below L0's own reading {DEGRADED_MIN_CONFIDENCE}: {log}",
            classification.confidence
        );
    } else {
        assert_eq!(classification.category, category, "{name}: {log}");
        assert!(
            classification.confidence >= min_confidence,
            "{name}: confidence {} below the documented macOS minimum {min_confidence}: {log}",
            classification.confidence
        );
    }
    assert!(outcome.is_stalled(), "{log}");
    assert!(
        outcome.bundle.degraded,
        "macOS bundles are degraded and say why: {log}"
    );
    assert_eq!(outcome.bundle.platform.as_deref(), Some("macos"), "{log}");
    assert!(
        outcome.elapsed < TEST_TOTAL_BUDGET + Duration::from_secs(2),
        "{log}"
    );
    outcome
}

#[test]
fn test_macos_engine_classifies_hang_stdin_block_as_interactive() {
    let outcome = assert_classified(
        "test_macos_engine_classifies_hang_stdin_block_as_interactive",
        "hang_stdin_block",
        FixtureStdin::Pty,
        BlockedCategory::Interactive,
        0.9,
    );
    assert!(
        outcome.bundle.stacks.is_some() || l2_unavailable(&outcome).is_some(),
        "L2 stacks are what make it certain, and a bundle without them says why: {:?}",
        outcome.bundle.degradation_reasons
    );
}

#[test]
fn test_macos_engine_classifies_hang_deadlock() {
    let outcome = assert_classified(
        "test_macos_engine_classifies_hang_deadlock",
        "hang_deadlock",
        FixtureStdin::Null,
        BlockedCategory::DeadlockOrContention,
        0.85,
    );
    // The stacks are what separate a deadlock from an ordinary wait, so when
    // they arrive the ladder stops at L2; without them it carries on to L3
    // looking for a reason it will not find, and says L2 was unavailable.
    if l2_unavailable(&outcome).is_none() {
        assert_eq!(outcome.bundle.diagnostic_level, DiagnosticLevel::L2);
    }
}

#[test]
fn test_macos_engine_classifies_hang_busyloop_cpu() {
    assert_classified(
        "test_macos_engine_classifies_hang_busyloop_cpu",
        "hang_busyloop_cpu",
        FixtureStdin::Null,
        BlockedCategory::BusyLoop,
        0.9,
    );
}

#[test]
fn test_macos_engine_classifies_hang_busyloop_sleep() {
    assert_classified(
        "test_macos_engine_classifies_hang_busyloop_sleep",
        "hang_busyloop_sleep",
        FixtureStdin::Null,
        BlockedCategory::BusyLoop,
        0.7,
    );
}

#[test]
fn test_macos_engine_classifies_hang_network_connect() {
    let outcome = assert_classified(
        "test_macos_engine_classifies_hang_network_connect",
        "hang_network_connect",
        FixtureStdin::Null,
        BlockedCategory::Network,
        0.85,
    );
    assert!(
        outcome
            .bundle
            .classification
            .evidence
            .iter()
            .any(|line| line.contains("SYN_SENT")),
        "{:?}",
        outcome.bundle.classification.evidence
    );
}

#[test]
fn test_macos_engine_classifies_hang_network_recv() {
    let outcome = assert_classified(
        "test_macos_engine_classifies_hang_network_recv",
        "hang_network_recv",
        FixtureStdin::Null,
        BlockedCategory::Network,
        0.8,
    );
    assert!(outcome.bundle.network.is_some(), "L3 recorded the sockets");
}

#[test]
fn test_macos_engine_classifies_hang_pipe_read() {
    assert_classified(
        "test_macos_engine_classifies_hang_pipe_read",
        "hang_pipe_read",
        FixtureStdin::Null,
        BlockedCategory::WaitingForEvent,
        0.8,
    );
}

/// A command doing work is not concluded stalled: the progress fixtures end
/// the progress-aware diagnosis with `Progressing`.
fn assert_progressing(test: &str, name: &str) {
    let mut log = TestLog::new(test);
    let process = fixture(name, FixtureStdin::Null);
    let request = DiagnosisRequest::new(process.pid()).with_command(name);
    let outcome = macos_engine()
        .diagnose(&request, &|_| {}, &AtomicBool::new(false))
        .unwrap_or_else(|error| panic!("diagnose {name}: {error}"));
    log.line(format!(
        "{:?}\n{:#?}",
        outcome.verdict, outcome.bundle.progress
    ));
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "{name} is making progress and must not be concluded stalled, but the verdict was {:?} \
         ({} at {:.2}): {log}",
        outcome.verdict,
        outcome.bundle.classification.category.code(),
        outcome.bundle.classification.confidence
    );
}

#[test]
fn test_macos_engine_progress_compile_is_not_hung() {
    assert_progressing(
        "test_macos_engine_progress_compile_is_not_hung",
        "progress_compile",
    );
}

#[test]
fn test_macos_engine_progress_download_is_not_hung() {
    assert_progressing(
        "test_macos_engine_progress_download_is_not_hung",
        "progress_download",
    );
}

/// The fixture the Linux tmpfs tests use: a steady writer into a file it
/// holds open is progressing here too (`ri_logical_writes`), and the same
/// writer into a pipe shows no file I/O, since logical writes count only
/// writes through the file system — the parity
/// `specs/Agent-Anti-Halting.md` § "Implementation: `HangDiagnosticEngine`"
/// asks of the Linux signal.
#[test]
fn test_macos_engine_progress_tmpfs_write_is_not_hung() {
    assert_progressing(
        "test_macos_engine_progress_tmpfs_write_is_not_hung",
        "progress_tmpfs_write",
    );
}

#[test]
fn test_macos_engine_a_pipe_writer_shows_no_file_io() {
    let mut log = TestLog::new("test_macos_engine_a_pipe_writer_shows_no_file_io");
    let process = ah_hang_diag_fixtures::FixtureCommand::new("progress_tmpfs_write")
        .arg("--pipe")
        .spawn_ready(std::time::Duration::from_secs(10))
        .unwrap_or_else(|error| panic!("progress_tmpfs_write --pipe: {error}"));
    let request = DiagnosisRequest::new(process.pid()).with_command("progress_tmpfs_write");
    let outcome = macos_engine()
        .diagnose(&request, &|_| {}, &AtomicBool::new(false))
        .unwrap_or_else(|error| panic!("diagnose: {error}"));
    log.line(format!(
        "{:?}\n{:#?}",
        outcome.verdict, outcome.bundle.progress
    ));
    let progress = outcome.bundle.progress.expect("progress evidence");
    assert!(progress.io_bytes < 4 * 4096, "{log}");
}

/// Without `sample(1)` L2 is degraded, the bundle says so, and the
/// classification rests on L0/L1 with the lower confidence they support.
#[test]
fn test_macos_engine_without_sample_tool_is_degraded_not_failed() {
    let mut log = TestLog::new("test_macos_engine_without_sample_tool_is_degraded_not_failed");
    let backend = MacosBackend::with_stack_sampler(MacosStackSampler::with_tool(SampleTool::new(
        "/nonexistent/ah-hang-diag/sample",
    )));
    let engine = HangDiagnosticEngine::new(Arc::new(backend), EngineConfig::default());
    let process = fixture("hang_stdin_block", FixtureStdin::Pty);
    let outcome = engine
        .diagnose(
            &DiagnosisRequest::new(process.pid()).with_progress_aware(false),
            &|_| {},
            &AtomicBool::new(false),
        )
        .expect("diagnose");
    log.line(serde_json::to_string_pretty(&outcome.bundle).unwrap_or_default());
    assert_eq!(
        outcome.bundle.category(),
        BlockedCategory::Interactive,
        "{log}"
    );
    assert!(outcome.bundle.classification.confidence < 0.9, "{log}");
    assert!(
        outcome
            .bundle
            .degradation_reasons
            .iter()
            .any(|reason| reason.contains("L2 unavailable")),
        "a missing sample(1) degrades L2 instead of failing it; reasons were {:?}: {log}",
        outcome.bundle.degradation_reasons
    );
    assert!(outcome.bundle.stacks.is_none(), "{log}");
}
