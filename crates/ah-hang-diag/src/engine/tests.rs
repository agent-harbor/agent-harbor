// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ladder itself, over the scripted [`MockBackend`]: escalation order,
//! early stopping, budget enforcement, degraded marking, focus selection,
//! progress verdicts, progress events and runtime-probe safety.
//!
//! `allowed_mocks`: the backend is scripted so that what is under test — the
//! engine's control flow and budgets — is deterministic; the platform
//! backends are exercised against real stuck processes in
//! `engine::tests_macos` and `macos::tests`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_proc_inspect::ProcessInfo;

use super::*;
use crate::progress::{MockSampler, ProgressSample};
use crate::runtime::{DiagnosticType, ProbeError, RuntimeDiagnostic, RuntimeProbe};
use crate::test_support::TestLog;

const ROOT: u32 = 4100;
const CHILD: u32 = 4101;

fn finding(category: BlockedCategory, confidence: f32) -> LevelFindings {
    LevelFindings::classified(
        Classification::new(category, confidence)
            .with_evidence(format!("{} at {confidence}", category.code())),
    )
}

fn build_engine(
    backend: MockBackend,
    config: EngineConfig,
) -> (HangDiagnosticEngine, Arc<MockBackend>) {
    let backend = Arc::new(backend);
    let engine = HangDiagnosticEngine::new(backend.clone(), config);
    (engine, backend)
}

/// `[anti_halting] interactive_patterns` add to the built-in prompts the
/// engine reads a command's output for; an invalid one is skipped.
#[test]
fn test_configured_interactive_patterns_are_prompts() {
    let config = EngineConfig {
        interactive_patterns: vec![
            "Deploy to production\\?".to_string(),
            "(unclosed".to_string(),
        ],
        ..EngineConfig::default()
    };
    let engine = HangDiagnosticEngine::new(Arc::new(MockBackend::new()), config);
    assert!(engine.prompts.matches("Deploy to production? "));
    assert!(
        engine.prompts.matches("Continue? [y/n]"),
        "the built-in prompts stay"
    );
    let plain = HangDiagnosticEngine::new(Arc::new(MockBackend::new()), EngineConfig::default());
    assert!(!plain.prompts.matches("Deploy to production? "));
}

/// Run a diagnosis, collecting the progress events.
fn run(
    engine: &HangDiagnosticEngine,
    request: &DiagnosisRequest,
) -> (Result<DiagnosisOutcome, DiagError>, Vec<DiagnosisProgress>) {
    let events = Mutex::new(Vec::new());
    let result = engine.diagnose(
        request,
        &|event| events.lock().unwrap_or_else(|p| p.into_inner()).push(event),
        &AtomicBool::new(false),
    );
    (
        result,
        events.into_inner().unwrap_or_else(|p| p.into_inner()),
    )
}

/// With no level confident enough, the ladder runs L0, L1, L2 and L3 in
/// order on the focus process and records each level in the bundle.
#[test]
fn test_engine_escalates_l0_through_l3_in_order() {
    let mut log = TestLog::new("test_engine_escalates_l0_through_l3_in_order");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "cmd")
        .with_level(
            ROOT,
            DiagnosticLevel::L0,
            finding(BlockedCategory::Unknown, 0.3),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::WaitingForEvent, 0.5),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            finding(BlockedCategory::WaitingForEvent, 0.6),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L3,
            finding(BlockedCategory::Network, 0.85),
            Duration::ZERO,
        );
    let (engine, backend) = build_engine(backend, EngineConfig::default());
    let (outcome, events) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let outcome = outcome.expect("diagnosis");
    log.line(format!("{:#?}\n{events:#?}", outcome.bundle));

    let levels = backend.calls();
    assert_eq!(
        levels,
        vec![
            (ROOT, DiagnosticLevel::L0),
            (ROOT, DiagnosticLevel::L1),
            (ROOT, DiagnosticLevel::L2),
            (ROOT, DiagnosticLevel::L3)
        ],
        "{log}"
    );
    assert!(outcome.is_stalled(), "{log}");
    assert_eq!(
        outcome.bundle.diagnostic_level,
        DiagnosticLevel::L3,
        "{log}"
    );
    assert_eq!(outcome.bundle.category(), BlockedCategory::Network, "{log}");
    assert_eq!(outcome.bundle.levels.len(), 4, "{log}");
    assert!(
        outcome.bundle.levels.iter().all(|record| record.outcome == "completed"),
        "{log}"
    );
    assert_eq!(outcome.bundle.platform.as_deref(), Some("mock"), "{log}");
    assert!(!outcome.bundle.recommended_actions.is_empty(), "{log}");
}

/// Escalation stops at the first level that reaches the early-stop
/// confidence; the levels not run are recorded as skipped, not degraded.
#[test]
fn test_engine_stops_early_at_sufficient_confidence() {
    let mut log = TestLog::new("test_engine_stops_early_at_sufficient_confidence");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "cmd")
        .with_level(
            ROOT,
            DiagnosticLevel::L0,
            finding(BlockedCategory::Network, 0.85),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::Network, 0.92),
            Duration::ZERO,
        );
    let (engine, backend) = build_engine(backend, EngineConfig::default());
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let outcome = outcome.expect("diagnosis");
    log.line(format!("{:#?}", outcome.bundle));

    assert_eq!(
        backend.calls(),
        vec![(ROOT, DiagnosticLevel::L0), (ROOT, DiagnosticLevel::L1)],
        "{log}"
    );
    assert_eq!(
        outcome.bundle.diagnostic_level,
        DiagnosticLevel::L1,
        "{log}"
    );
    assert!(
        (outcome.bundle.classification.confidence - 0.92).abs() < 1e-6,
        "{log}"
    );
    let skipped: Vec<_> = outcome
        .bundle
        .levels
        .iter()
        .filter(|record| record.outcome.starts_with("skipped"))
        .map(|record| record.level)
        .collect();
    assert_eq!(
        skipped,
        vec![DiagnosticLevel::L2, DiagnosticLevel::L3],
        "{log}"
    );
    assert!(
        !outcome.bundle.degraded,
        "early stopping is not degradation: {log}"
    );
}

/// A **confident `Unknown`** is never a reason to stop: it is the state the
/// next level exists to resolve.
///
/// This pins `should_stop`'s own category check, and nothing else. The
/// level that produces the `Unknown` here is L0, so neither of the other
/// two guards that protect the same property can stand in for it:
/// `merge_classifications`'s clause only fires for an `Unknown` arriving
/// *over* a named reading (L0 has no prior), and L1's
/// `aggregate_thread_classifications` is a Linux backend detail this
/// scripted backend does not go through. The request is deliberately not
/// progress-aware, because a progress-aware one would not stop at L0 for
/// the entirely different reason that it has taken only one progress sample
/// (`test_a_progress_aware_ladder_always_reaches_l1`) — which would mask
/// this.
#[test]
fn test_a_confident_unknown_does_not_stop_the_ladder() {
    let mut log = TestLog::new("test_a_confident_unknown_does_not_stop_the_ladder");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "cmd")
        .with_level(
            ROOT,
            DiagnosticLevel::L0,
            // Above `early_stop_confidence`, and about nothing.
            finding(BlockedCategory::Unknown, 0.99),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::Network, 0.95),
            Duration::ZERO,
        );
    let (engine, backend) = build_engine(backend, EngineConfig::default());
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let outcome = outcome.expect("diagnosis");
    log.line(format!("{:#?}", outcome.bundle));

    assert!(
        backend.calls().contains(&(ROOT, DiagnosticLevel::L1)),
        "a 99% `Unknown` at L0 must not end the ladder: {:?} {log}",
        backend.calls()
    );
    assert_eq!(
        outcome.bundle.classification.category,
        BlockedCategory::Network,
        "the level that could name it is what the ladder concluded: {log}"
    );
}

/// A **progress-aware** diagnosis never ends at L0, however sure L0 is.
///
/// Progress is a rate and L0 takes only the first of the two samples one
/// needs, so a ladder that stopped there would conclude a command stalled
/// without ever having asked whether it was working. L1 is where the second
/// sample is taken, which is why the engine's own table calls it the level
/// "a progressing command ends at". This pins the `!request.progress_aware`
/// argument `diagnose` passes `should_stop_on` after L0; the companion
/// `test_engine_stops_early_at_sufficient_confidence` pins that a request
/// that is *not* progress-aware still stops as soon as it is sure.
#[test]
fn test_a_progress_aware_ladder_always_reaches_l1() {
    let mut log = TestLog::new("test_a_progress_aware_ladder_always_reaches_l1");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "sleep")
        .with_level(
            ROOT,
            DiagnosticLevel::L0,
            // What `sleep 600`'s `wchan` alone reads as on Linux.
            finding(BlockedCategory::WaitingForEvent, 0.95),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::WaitingForEvent, 0.95),
            Duration::ZERO,
        );
    // The default sampler reports a standing-still command, so the verdict
    // is `Stalled` either way: what differs is *where* the ladder stopped.
    let (engine, backend) = build_engine(backend, EngineConfig::default());
    let (outcome, events) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    log.line(format!("{events:?}\n{:#?}", outcome.bundle));

    assert_eq!(
        backend.calls(),
        vec![(ROOT, DiagnosticLevel::L0), (ROOT, DiagnosticLevel::L1)],
        "a progress-aware ladder takes its second progress sample before concluding, and \
         then stops at L1 on L1's own confidence: {log}"
    );
    assert!(outcome.is_stalled(), "{log}");
}

/// The incident's hard cap holds even when a platform level overruns: each
/// level's budget is clamped to what remains, the levels the budget no
/// longer covers are skipped, and the bundle says the budget ran out.
#[test]
fn test_engine_enforces_the_total_budget() {
    let mut log = TestLog::new("test_engine_enforces_the_total_budget");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "cmd")
        .with_level(
            ROOT,
            DiagnosticLevel::L0,
            finding(BlockedCategory::Unknown, 0.3),
            Duration::ZERO,
        )
        // L1 ignores its budget and takes 700 ms of an 600 ms total.
        .with_overrunning_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::Unknown, 0.4),
            Duration::from_millis(700),
        );
    let config = EngineConfig::default().with_total_budget(Duration::from_millis(600));
    let (engine, backend) = build_engine(backend, config);
    let started = Instant::now();
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let elapsed = started.elapsed();
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "elapsed {elapsed:?}\nbudgets {:#?}\n{:#?}",
        backend.budgets(),
        outcome.bundle
    ));

    assert_eq!(
        backend.calls(),
        vec![(ROOT, DiagnosticLevel::L0), (ROOT, DiagnosticLevel::L1)],
        "no level starts once the total budget is gone: {log}"
    );
    assert!(elapsed < Duration::from_millis(1_500), "{log}");
    for (_, level, budget) in backend.budgets() {
        assert!(
            budget <= Duration::from_millis(600),
            "{level} got {budget:?}: {log}"
        );
    }
    assert!(outcome.bundle.degraded, "{log}");
    assert!(
        outcome
            .bundle
            .degradation_reasons
            .iter()
            .any(|reason| reason.contains("diagnosis budget ran out")),
        "{log}"
    );
    assert!(
        outcome.bundle.levels.iter().any(|record| record.level == DiagnosticLevel::L2
            && record.outcome.contains("budget is exhausted")),
        "{log}"
    );
}

/// A level budget larger than what remains of the total is clamped.
#[test]
fn test_engine_level_budgets_are_clamped_to_the_total() {
    let mut log = TestLog::new("test_engine_level_budgets_are_clamped_to_the_total");
    let backend = MockBackend::new().with_process(ROOT, 1, "cmd").with_level(
        ROOT,
        DiagnosticLevel::L0,
        finding(BlockedCategory::Unknown, 0.3),
        Duration::from_millis(50),
    );
    let config = EngineConfig::default().with_total_budget(Duration::from_millis(400));
    let (engine, backend) = build_engine(backend, config);
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let _ = outcome.expect("diagnosis");
    let budgets = backend.budgets();
    log.line(format!("{budgets:#?}"));
    let l2 = budgets.iter().find(|(_, level, _)| *level == DiagnosticLevel::L2).map(|b| b.2);
    let l3 = budgets.iter().find(|(_, level, _)| *level == DiagnosticLevel::L3).map(|b| b.2);
    // L2's own budget is 3 s and L3's 10 s; both get at most the 400 ms total.
    assert!(l2.is_some_and(|b| b <= Duration::from_millis(400)), "{log}");
    assert!(l3.is_none_or(|b| b <= Duration::from_millis(400)), "{log}");
}

/// The platform's standing limitations and every level's degradation reasons
/// end up in the bundle, which is marked degraded.
#[test]
fn test_engine_marks_degraded_evidence() {
    let mut log = TestLog::new("test_engine_marks_degraded_evidence");
    let mut l2 = finding(BlockedCategory::DeadlockOrContention, 0.6);
    l2.degraded.push("L2 unavailable: stack sampler refused".to_string());
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "cmd")
        .with_limitation("platform: no wait channels")
        .with_level(ROOT, DiagnosticLevel::L2, l2, Duration::ZERO);
    let (engine, _) = build_engine(backend, EngineConfig::default());
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let bundle = outcome.expect("diagnosis").bundle;
    log.line(format!("{bundle:#?}"));
    assert!(bundle.degraded, "{log}");
    for reason in [
        "platform: no wait channels",
        "L2 unavailable: stack sampler refused",
    ] {
        assert!(
            bundle.degradation_reasons.iter().any(|r| r == reason),
            "{reason}: {log}"
        );
    }
}

/// The hang is located in the tree: a parent that only waits for its child
/// is not the focus; the child's reading is, and the bundle names it.
#[test]
fn test_engine_focuses_on_the_stuck_child() {
    let mut log = TestLog::new("test_engine_focuses_on_the_stuck_child");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "bash")
        .with_process(CHILD, ROOT, "cat")
        .with_level(
            ROOT,
            DiagnosticLevel::L0,
            finding(BlockedCategory::Interactive, 0.6),
            Duration::ZERO,
        )
        .with_level(
            CHILD,
            DiagnosticLevel::L0,
            finding(BlockedCategory::Interactive, 0.6),
            Duration::ZERO,
        )
        .with_level(
            CHILD,
            DiagnosticLevel::L1,
            finding(BlockedCategory::Interactive, 0.95),
            Duration::ZERO,
        );
    let (engine, backend) = build_engine(backend, EngineConfig::default());
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let bundle = outcome.expect("diagnosis").bundle;
    log.line(format!("{:#?}\n{bundle:#?}", backend.calls()));
    assert_eq!(bundle.pid, ROOT, "{log}");
    assert_eq!(bundle.focus_pid, Some(CHILD), "{log}");
    assert_eq!(bundle.process_tree.len(), 2, "{log}");
    assert!(
        backend.calls().contains(&(CHILD, DiagnosticLevel::L1)),
        "L1 runs on the focus: {log}"
    );
    assert!(
        !backend.calls().contains(&(ROOT, DiagnosticLevel::L1)),
        "{log}"
    );
}

/// A progress-aware diagnosis of a command doing I/O ends with
/// `Progressing` after L1 instead of a classification; the same command
/// diagnosed without progress awareness runs the full ladder.
#[test]
fn test_engine_reports_progressing_instead_of_concluding() {
    let mut log = TestLog::new("test_engine_reports_progressing_instead_of_concluding");
    let growing = MockSampler::cycling(
        (1..=8)
            .map(|step| {
                ProgressSample::builder()
                    .io_bytes(step * 400_000)
                    .syscall_count(Some(step * 1_000))
                    .build()
            })
            .collect(),
    );
    let (engine, backend) = build_engine(
        MockBackend::new().with_process(ROOT, 1, "cc").with_progress_sampler(growing),
        EngineConfig::default(),
    );
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "{:?}\n{:#?}",
        outcome.verdict, outcome.bundle.progress
    ));
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "{log}"
    );
    assert_eq!(
        backend.calls(),
        vec![(ROOT, DiagnosticLevel::L0), (ROOT, DiagnosticLevel::L1)],
        "{log}"
    );
    let progress = outcome.bundle.progress.expect("progress evidence");
    assert!(progress.io_bytes > 0 && progress.score > 0.1, "{log}");

    let quiet = MockSampler::constant(ProgressSample::builder().io_bytes(7).build());
    let (engine, backend) = build_engine(
        MockBackend::new().with_process(ROOT, 1, "cc").with_progress_sampler(quiet),
        EngineConfig::default(),
    );
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    log.line(format!("quiet: {:?}", outcome.verdict));
    assert!(outcome.is_stalled(), "{log}");
    assert_eq!(backend.calls().len(), 4, "{log}");
}

/// A tree doing file I/O and system calls at a steady rate.
fn growing_sampler() -> MockSampler {
    MockSampler::cycling(
        (1..=8)
            .map(|step| {
                ProgressSample::builder()
                    .io_bytes(step * 400_000)
                    .syscall_count(Some(step * 1_000))
                    .build()
            })
            .collect(),
    )
}

/// A full-ladder request (`DiagnosisRequest::full_ladder`, what the monitor
/// asks once a command's deadline extensions are used up) does not stop at
/// the first level that sees progress: the ladder runs to its end for the
/// bundle's classification, and the verdict is still `Progressing`, because
/// a working command is never concluded stalled (`AAH-AREQ3`). A quiet
/// command under the same request is `Stalled` after the same levels.
#[test]
fn test_a_full_ladder_runs_every_level_and_still_reports_progress() {
    let mut log = TestLog::new("test_a_full_ladder_runs_every_level_and_still_reports_progress");
    let every_level = vec![
        (ROOT, DiagnosticLevel::L0),
        (ROOT, DiagnosticLevel::L1),
        (ROOT, DiagnosticLevel::L2),
        (ROOT, DiagnosticLevel::L3),
    ];

    let (engine, backend) = build_engine(
        MockBackend::new()
            .with_process(ROOT, 1, "cc")
            .with_progress_sampler(growing_sampler()),
        EngineConfig::default(),
    );
    let (outcome, events) = run(&engine, &DiagnosisRequest::new(ROOT).with_full_ladder(true));
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "working: {:?}\n{:#?}\n{events:#?}",
        outcome.verdict, outcome.bundle
    ));
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "a working command is progressing after the full ladder too: {log}"
    );
    assert_eq!(
        backend.calls(),
        every_level,
        "progress did not stop the ladder: {log}"
    );
    assert!(
        outcome
            .bundle
            .levels
            .iter()
            .any(|level| level.level == DiagnosticLevel::L3 && level.outcome == "completed"),
        "the bundle is the full ladder's: {log}"
    );
    let progress = outcome.bundle.progress.clone().expect("progress evidence");
    assert!(progress.io_bytes > 0, "{log}");

    let quiet = MockSampler::constant(ProgressSample::builder().io_bytes(7).build());
    let (engine, backend) = build_engine(
        MockBackend::new().with_process(ROOT, 1, "cc").with_progress_sampler(quiet),
        EngineConfig::default(),
    );
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT).with_full_ladder(true));
    let outcome = outcome.expect("diagnosis");
    log.line(format!("quiet: {:?}", outcome.verdict));
    assert!(outcome.is_stalled(), "{log}");
    assert_eq!(backend.calls(), every_level, "{log}");
}

/// A full-ladder request is progress-aware at L0 as a stopping one is: a
/// confident wait reading there does not end the ladder before L1 has taken
/// the second progress sample, so a working command reading as waiting at
/// one instant is not concluded on it. Without progress awareness the
/// request asks for no progress verdict at all, and `full_ladder` changes
/// nothing.
#[test]
fn test_a_full_ladder_asks_the_progress_question_before_stopping() {
    let mut log = TestLog::new("test_a_full_ladder_asks_the_progress_question_before_stopping");
    let confident_wait = || {
        MockBackend::new()
            .with_process(ROOT, 1, "make")
            .with_progress_sampler(growing_sampler())
            .with_level(
                ROOT,
                DiagnosticLevel::L0,
                finding(BlockedCategory::WaitingForEvent, 0.95),
                Duration::ZERO,
            )
    };

    let (engine, backend) = build_engine(confident_wait(), EngineConfig::default());
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT).with_full_ladder(true));
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "full ladder: {:?} {:?}",
        outcome.verdict,
        backend.calls()
    ));
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "{log}"
    );
    assert!(
        backend.calls().contains(&(ROOT, DiagnosticLevel::L1)),
        "L0's confident wait did not end the ladder before the progress sample: {log}"
    );

    let (engine, backend) = build_engine(confident_wait(), EngineConfig::default());
    let request = DiagnosisRequest::new(ROOT).with_progress_aware(false).with_full_ladder(true);
    let (outcome, _) = run(&engine, &request);
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "not progress-aware: {:?} {:?}",
        outcome.verdict,
        backend.calls()
    ));
    assert!(outcome.is_stalled(), "{log}");
    assert_eq!(backend.calls(), vec![(ROOT, DiagnosticLevel::L0)], "{log}");
}

/// A command that writes one 4 KiB chunk every 50 ms and does nothing in
/// between, read off the wall clock: what `progress_download` does, and what
/// any command whose work comes in bursts looks like to a sampler.
struct PeriodicWriter {
    origin: Instant,
}

impl PeriodicWriter {
    const CHUNK: u64 = 4096;
    const PERIOD: Duration = Duration::from_millis(50);

    fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl crate::progress::ProgressSampler for PeriodicWriter {
    fn sample(&self, _pid: u32) -> Result<ProgressSample, crate::progress::SamplerError> {
        let chunks = self.origin.elapsed().as_millis() / Self::PERIOD.as_millis();
        Ok(ProgressSample::builder()
            .io_bytes(Self::CHUNK * u64::try_from(chunks).unwrap_or(u64::MAX))
            .build())
    }
}

/// The progress verdict is taken over a window long enough for a command
/// that works in bursts to show it. L1's mock reading returns at once, as
/// Linux's does (one `/proc` read): without the window the engine compared
/// two samples microseconds apart, saw no growth between two of the
/// writer's chunks, and concluded a stall for a command writing 80 KiB/s
/// (issue 2026-11-04, ~8 runs in 10 on a Linux aarch64 builder).
#[test]
fn test_a_command_working_in_bursts_is_judged_over_the_progress_window() {
    let mut log =
        TestLog::new("test_a_command_working_in_bursts_is_judged_over_the_progress_window");
    let (engine, backend) = build_engine(
        MockBackend::new()
            .with_process(ROOT, 1, "curl")
            .with_progress_sampler(PeriodicWriter::new()),
        EngineConfig::default(),
    );
    let started = Instant::now();
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "{:?} after {:?}\n{:#?}\n{:?}",
        outcome.verdict,
        started.elapsed(),
        outcome.bundle.progress,
        outcome.bundle.degradation_reasons
    ));
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "{log}"
    );
    assert_eq!(
        backend.calls(),
        vec![(ROOT, DiagnosticLevel::L0), (ROOT, DiagnosticLevel::L1)],
        "a progressing command still ends at L1: {log}"
    );
    let progress = outcome.bundle.progress.expect("progress evidence");
    assert!(
        progress.window_ms >= u64::try_from(DEFAULT_PROGRESS_WINDOW.as_millis()).unwrap_or(0),
        "the verdict was taken over the whole window: {log}"
    );
    assert!(progress.io_bytes >= PeriodicWriter::CHUNK, "{log}");
    assert!(
        !outcome.bundle.degradation_reasons.iter().any(|r| r.contains("short of")),
        "{log}"
    );
}

/// A window the L1 budget cannot fit is cut to the budget, and the bundle
/// says the observation was short rather than passing off a verdict on a
/// sliver as one on the full window.
#[test]
fn test_a_progress_window_cut_short_by_the_budget_is_recorded() {
    let mut log = TestLog::new("test_a_progress_window_cut_short_by_the_budget_is_recorded");
    let quiet = MockSampler::constant(ProgressSample::builder().io_bytes(7).build());
    let config = EngineConfig::default()
        .with_level_budget(DiagnosticLevel::L1, Duration::from_millis(60))
        .with_progress_window(Duration::from_secs(5));
    let (engine, _) = build_engine(
        MockBackend::new().with_process(ROOT, 1, "cc").with_progress_sampler(quiet),
        config,
    );
    let started = Instant::now();
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    let elapsed = started.elapsed();
    log.line(format!(
        "{:?} after {elapsed:?}: {:?}",
        outcome.verdict, outcome.bundle.degradation_reasons
    ));
    assert!(outcome.is_stalled(), "{log}");
    assert!(
        elapsed < Duration::from_secs(4),
        "the window is clamped to L1's budget: {log}"
    );
    assert!(
        outcome
            .bundle
            .degradation_reasons
            .iter()
            .any(|reason| reason.contains("short of the 5000 ms window")),
        "{log}"
    );
}

/// A confident L1 reading does not end a progress-aware diagnosis whose
/// window was cut short: like L0's, it has not yet asked whether the
/// command is working. The ladder goes on to L2, whose sample is the one that
/// shows the command writing, instead of concluding a stall on a sliver.
#[test]
fn test_a_cut_short_window_does_not_stop_the_ladder_on_confidence() {
    let mut log = TestLog::new("test_a_cut_short_window_does_not_stop_the_ladder_on_confidence");
    // L0's and L1's samples see nothing; L2's sees the command's writes.
    let late_writer = MockSampler::cycling(vec![
        ProgressSample::builder().io_bytes(7).syscall_count(Some(10)).build(),
        ProgressSample::builder().io_bytes(7).syscall_count(Some(10)).build(),
        ProgressSample::builder()
            .io_bytes(4_000_007)
            .syscall_count(Some(10_010))
            .build(),
    ]);
    let config = EngineConfig::default()
        .with_level_budget(DiagnosticLevel::L1, Duration::from_millis(60))
        .with_progress_window(Duration::from_secs(5));
    let (engine, backend) = build_engine(
        MockBackend::new()
            .with_process(ROOT, 1, "curl")
            .with_progress_sampler(late_writer)
            .with_level(
                ROOT,
                DiagnosticLevel::L1,
                finding(BlockedCategory::WaitingForEvent, 0.95),
                Duration::ZERO,
            ),
        config,
    );
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "{:?}\n{:?}\n{:?}",
        outcome.verdict,
        backend.calls(),
        outcome.bundle.degradation_reasons
    ));
    assert!(
        backend.calls().contains(&(ROOT, DiagnosticLevel::L2)),
        "a confident L1 on a cut-short window escalates: {log}"
    );
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "{log}"
    );
}

/// A command tree whose work is done by short-lived children: every read of
/// the tree after L0's shows a new child (the one L0 saw has exited), and
/// only the children write. The root itself does nothing.
struct ChurningTree {
    tree_reads: AtomicU64,
}

impl ChurningTree {
    fn process(pid: u32) -> ProcessInfo {
        let mut info = ProcessInfo::new(pid);
        info.ppid = if pid == ROOT { 1 } else { ROOT };
        info.cmdline = vec![if pid == ROOT { "make" } else { "cc" }.to_string()];
        info
    }
}

impl ah_proc_inspect::ProcessInspector for ChurningTree {
    fn get_process_info(&self, pid: u32) -> Result<ProcessInfo, ah_proc_inspect::InspectError> {
        Ok(Self::process(pid))
    }
    fn enumerate_threads(
        &self,
        _pid: u32,
    ) -> Result<Vec<ah_proc_inspect::ThreadInfo>, ah_proc_inspect::InspectError> {
        Ok(Vec::new())
    }
    fn enumerate_fds(
        &self,
        _pid: u32,
    ) -> Result<Vec<ah_proc_inspect::FdInfo>, ah_proc_inspect::InspectError> {
        Ok(Vec::new())
    }
    fn get_process_tree(
        &self,
        root: u32,
    ) -> Result<Vec<ProcessInfo>, ah_proc_inspect::InspectError> {
        let read = u32::try_from(self.tree_reads.fetch_add(1, Ordering::SeqCst)).unwrap_or(0);
        Ok(vec![Self::process(root), Self::process(CHILD + read)])
    }
}

/// The root makes no progress; each child has written 4 MB by the time it
/// is sampled; a child seen before has exited (no sample).
struct ChildrenWrite {
    sampled: Mutex<std::collections::HashSet<u32>>,
}

impl crate::progress::ProgressSampler for ChildrenWrite {
    fn sample(&self, pid: u32) -> Result<ProgressSample, crate::progress::SamplerError> {
        if pid == ROOT {
            return Ok(ProgressSample::builder().syscall_count(Some(10)).build());
        }
        let mut sampled = self.sampled.lock().unwrap_or_else(|p| p.into_inner());
        if !sampled.insert(pid) {
            return Err(crate::progress::SamplerError::ProcessNotFound(pid));
        }
        Ok(ProgressSample::builder().io_bytes(4_000_000).syscall_count(Some(1_000)).build())
    }
}

struct QuietSession;

impl LevelSession for QuietSession {
    fn level0(
        &mut self,
        _: u32,
        _: &crate::budget::DiagnosticBudget,
    ) -> Result<LevelFindings, DiagError> {
        Ok(LevelFindings::default())
    }
    fn level1(
        &mut self,
        _: u32,
        _: &crate::budget::DiagnosticBudget,
    ) -> Result<LevelFindings, DiagError> {
        Ok(LevelFindings::default())
    }
    fn level2(
        &mut self,
        _: u32,
        _: &StackPlan,
        _: &crate::budget::DiagnosticBudget,
        _: &AtomicBool,
    ) -> Result<LevelFindings, DiagError> {
        Ok(LevelFindings::default())
    }
    fn level3(
        &mut self,
        _: u32,
        _: &crate::budget::DiagnosticBudget,
    ) -> Result<LevelFindings, DiagError> {
        Ok(LevelFindings::default())
    }
}

struct ChurningBackend {
    inspector: ChurningTree,
    sampler: ChildrenWrite,
}

impl DiagnosticBackend for ChurningBackend {
    fn platform(&self) -> &'static str {
        "churning-test"
    }
    fn inspector(&self) -> &dyn ah_proc_inspect::ProcessInspector {
        &self.inspector
    }
    fn progress_sampler(&self) -> &dyn crate::progress::ProgressSampler {
        &self.sampler
    }
    fn session(&self) -> Box<dyn LevelSession> {
        Box::new(QuietSession)
    }
}

/// Progress is measured on the tree as it is at each sample, not as L0 saw
/// it: a build whose compilers each live shorter than a level, so that the
/// children L0 sampled are all gone by L1, is still found progressing
/// through the children that replaced them.
#[test]
fn test_engine_progress_follows_short_lived_children() {
    let mut log = TestLog::new("test_engine_progress_follows_short_lived_children");
    let backend = ChurningBackend {
        inspector: ChurningTree {
            tree_reads: AtomicU64::new(0),
        },
        sampler: ChildrenWrite {
            sampled: Mutex::new(std::collections::HashSet::new()),
        },
    };
    let engine = HangDiagnosticEngine::new(Arc::new(backend), EngineConfig::default());
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "{:?}\n{:#?}",
        outcome.verdict, outcome.bundle.progress
    ));
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "the replacement children's writes are the tree's progress: {log}"
    );
    let progress = outcome.bundle.progress.expect("progress evidence");
    assert!(progress.io_bytes >= 4_000_000, "{log}");
}

/// Output the caller counts is progress too.
#[test]
fn test_engine_counts_command_output_as_progress() {
    let mut log = TestLog::new("test_engine_counts_command_output_as_progress");
    let output = Arc::new(AtomicU64::new(0));
    let writer = output.clone();
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "build")
        // L1 takes 100 ms, during which the command prints 50 KB.
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            LevelFindings::default(),
            Duration::from_millis(100),
        );
    let (engine, _) = build_engine(backend, EngineConfig::default());
    let feeder = std::thread::spawn(move || {
        for _ in 0..10 {
            writer.fetch_add(5_000, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(8));
        }
    });
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_output_bytes(output),
    );
    let _ = feeder.join();
    let outcome = outcome.expect("diagnosis");
    log.line(format!(
        "{:?}\n{:#?}",
        outcome.verdict, outcome.bundle.progress
    ));
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "{log}"
    );
}

/// Progress events are M7 escalation steps — started/completed per level,
/// in order — and never a conclusion.
#[test]
fn test_engine_progress_events_are_escalation_steps() {
    let mut log = TestLog::new("test_engine_progress_events_are_escalation_steps");
    let backend = MockBackend::new().with_process(ROOT, 1, "cmd").with_level(
        ROOT,
        DiagnosticLevel::L2,
        finding(BlockedCategory::DeadlockOrContention, 0.95),
        Duration::ZERO,
    );
    let (engine, _) = build_engine(backend, EngineConfig::default());
    let (outcome, events) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let _ = outcome.expect("diagnosis");
    log.line(format!("{events:#?}"));
    let steps: Vec<_> = events
        .iter()
        .map(|event| {
            (
                event.level(),
                matches!(event, DiagnosisProgress::LevelStarted { .. }),
            )
        })
        .collect();
    assert_eq!(
        steps,
        vec![
            (DiagnosticLevel::L0, true),
            (DiagnosticLevel::L0, false),
            (DiagnosticLevel::L1, true),
            (DiagnosticLevel::L1, false),
            (DiagnosticLevel::L2, true),
            (DiagnosticLevel::L2, false),
        ],
        "{log}"
    );
    assert!(
        events.iter().all(|event| !event.ladder_event().is_conclusion()),
        "{log}"
    );
    assert!(
        matches!(
            events.last(),
            Some(DiagnosisProgress::LevelCompleted { classification, .. }) if classification.category == BlockedCategory::DeadlockOrContention
        ),
        "{log}"
    );
}

/// A command that does not exist has no stall to conclude.
#[test]
fn test_engine_missing_process_is_not_found() {
    let (engine, _) = build_engine(MockBackend::new(), EngineConfig::default());
    let (outcome, events) = run(&engine, &DiagnosisRequest::new(ROOT));
    assert!(
        matches!(outcome, Err(DiagError::ProcessNotFound(ROOT))),
        "{outcome:?}"
    );
    assert!(events.is_empty());
}

/// The command exiting mid-ladder is not a stall either.
#[test]
fn test_engine_command_exiting_mid_ladder_is_not_found() {
    let backend = MockBackend::new().with_process(ROOT, 1, "cmd").with_level_error(
        ROOT,
        DiagnosticLevel::L1,
        DiagError::ProcessNotFound(ROOT),
    );
    // The command's own pid vanishing at a level is fatal even though it was
    // there when the diagnosis started.
    let (engine, _) = build_engine(backend, EngineConfig::default());
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    assert!(
        matches!(outcome, Err(DiagError::ProcessNotFound(ROOT))),
        "{outcome:?}"
    );
}

/// Cancellation stops the ladder between levels.
#[test]
fn test_engine_cancel_stops_between_levels() {
    let backend = MockBackend::new().with_process(ROOT, 1, "cmd");
    let (engine, backend) = build_engine(backend, EngineConfig::default());
    let cancel = AtomicBool::new(true);
    let outcome = engine
        .diagnose(
            &DiagnosisRequest::new(ROOT).with_progress_aware(false),
            &|_| {},
            &cancel,
        )
        .expect("diagnosis");
    assert_eq!(backend.calls(), vec![(ROOT, DiagnosticLevel::L0)]);
    assert!(
        outcome
            .bundle
            .levels
            .iter()
            .any(|record| record.outcome == "skipped: cancelled")
    );
}

/// A probe that records whether it was run.
struct RecordingProbe {
    name: &'static str,
    safe: bool,
    captured: Arc<AtomicBool>,
}

impl RuntimeProbe for RecordingProbe {
    fn name(&self) -> &str {
        self.name
    }
    fn detect(&self, process: &ProcessInfo) -> bool {
        process.cmdline.first().is_some_and(|arg| arg == "runtime")
    }
    fn capture(&self, pid: u32, _timeout: Duration) -> Result<RuntimeDiagnostic, ProbeError> {
        self.captured.store(true, Ordering::SeqCst);
        Ok(RuntimeDiagnostic::new(
            self.name,
            pid,
            DiagnosticType::ThreadDump,
            "thread dump: token=abc",
        ))
    }
    fn capture_is_safe(&self, _process: &ProcessInfo) -> bool {
        self.safe
    }
}

/// Runtime probes run at L2 only when applicable **and** non-destructive;
/// their output is attached to the bundle.
#[test]
fn test_engine_runs_only_safe_runtime_probes() {
    let mut log = TestLog::new("test_engine_runs_only_safe_runtime_probes");
    let safe = Arc::new(AtomicBool::new(false));
    let unsafe_ran = Arc::new(AtomicBool::new(false));
    let mut registry = crate::runtime::RuntimeProbeRegistry::new();
    registry.register(Box::new(RecordingProbe {
        name: "safe",
        safe: true,
        captured: safe.clone(),
    }));
    registry.register(Box::new(RecordingProbe {
        name: "signal",
        safe: false,
        captured: unsafe_ran.clone(),
    }));
    let backend = MockBackend::new().with_process(ROOT, 1, "runtime");
    let (engine, _) = build_engine(backend, EngineConfig::default());
    let engine = engine.with_probes(registry);
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT).with_progress_aware(false),
    );
    let bundle = outcome.expect("diagnosis").bundle;
    log.line(format!("{:#?}", bundle.runtime_diagnostics));
    assert!(safe.load(Ordering::SeqCst), "{log}");
    assert!(
        !unsafe_ran.load(Ordering::SeqCst),
        "a destructive probe never runs unattended: {log}"
    );
    assert_eq!(bundle.runtime_diagnostics.len(), 1, "{log}");
    assert_eq!(bundle.runtime_diagnostics[0].runtime, "safe", "{log}");
}

/// A prompt in the command's last output corroborates an interactive
/// reading, and the bundle carries the output sample.
#[test]
fn test_engine_prompt_in_output_raises_interactive_confidence() {
    let mut log = TestLog::new("test_engine_prompt_in_output_raises_interactive_confidence");
    let backend = MockBackend::new().with_process(ROOT, 1, "npm").with_level(
        ROOT,
        DiagnosticLevel::L0,
        finding(BlockedCategory::Interactive, 0.6),
        Duration::ZERO,
    );
    let (engine, _) = build_engine(
        backend,
        EngineConfig::default().with_max_level(DiagnosticLevel::L0),
    );
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT)
            .with_progress_aware(false)
            .with_recent_output("Resolving packages...\nOk to proceed? (y/n) "),
    );
    let bundle = outcome.expect("diagnosis").bundle;
    log.line(format!("{bundle:#?}"));
    assert!(
        (bundle.classification.confidence - 0.65).abs() < 1e-6,
        "{log}"
    );
    assert!(
        bundle.classification.evidence.iter().any(|line| line.contains("prompt")),
        "{log}"
    );
    assert!(bundle.output_sample.is_some(), "{log}");
    assert!(
        bundle.levels.iter().any(|r| r.outcome.contains("configured maximum level")),
        "{log}"
    );
}

/// While the command's output is unknown (a process of its tree stopped
/// reporting), the prompt in the output seen before corroborates nothing:
/// it may no longer be the last thing printed. The bundle says why.
#[test]
fn test_engine_prompt_in_unknown_output_corroborates_nothing() {
    let mut log = TestLog::new("test_engine_prompt_in_unknown_output_corroborates_nothing");
    let backend = MockBackend::new().with_process(ROOT, 1, "npm").with_level(
        ROOT,
        DiagnosticLevel::L0,
        finding(BlockedCategory::Interactive, 0.6),
        Duration::ZERO,
    );
    let (engine, _) = build_engine(
        backend,
        EngineConfig::default().with_max_level(DiagnosticLevel::L0),
    );
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT)
            .with_progress_aware(false)
            .with_recent_output("Resolving packages...\nOk to proceed? (y/n) ")
            .with_output_unknown(Arc::new(AtomicBool::new(true))),
    );
    let bundle = outcome.expect("diagnosis").bundle;
    log.line(format!("{bundle:#?}"));
    assert!(
        (bundle.classification.confidence - 0.6).abs() < 1e-6,
        "{log}"
    );
    assert!(
        !bundle.classification.evidence.iter().any(|line| line.contains("prompt")),
        "{log}"
    );
    assert!(
        bundle.degraded
            && bundle
                .degradation_reasons
                .iter()
                .any(|reason| reason.starts_with("output unknown")),
        "{log}"
    );
}

/// The state may begin after the last progress sample: here L0 raises the
/// flag once its sample is taken. No sample saw it, and the prompt still
/// corroborates nothing.
#[test]
fn test_engine_output_unknown_since_the_last_sample_corroborates_nothing() {
    let mut log =
        TestLog::new("test_engine_output_unknown_since_the_last_sample_corroborates_nothing");
    let diagnose = |flag: Arc<AtomicBool>, raised: &Arc<AtomicBool>| {
        let backend = MockBackend::new()
            .with_process(ROOT, 1, "npm")
            .with_level(
                ROOT,
                DiagnosticLevel::L0,
                finding(BlockedCategory::Interactive, 0.6),
                Duration::ZERO,
            )
            .with_flag_raised_at(ROOT, DiagnosticLevel::L0, Arc::clone(raised));
        let (engine, _) = build_engine(
            backend,
            EngineConfig::default().with_max_level(DiagnosticLevel::L0),
        );
        let (outcome, _) = run(
            &engine,
            &DiagnosisRequest::new(ROOT)
                .with_progress_aware(false)
                .with_recent_output("Ok to proceed? (y/n) ")
                .with_output_unknown(flag),
        );
        outcome.expect("diagnosis").bundle
    };
    let says_prompt = |bundle: &HangEvidenceBundle| {
        bundle.classification.evidence.iter().any(|line| line.contains("prompt"))
    };

    // Raised while L0 runs: the request says unknown, no sample does.
    let flag = Arc::new(AtomicBool::new(false));
    let bundle = diagnose(Arc::clone(&flag), &flag);
    log.line(format!("{bundle:#?}"));
    assert!(flag.load(Ordering::Relaxed), "L0 raised the flag: {log}");
    assert!(!says_prompt(&bundle), "{log}");
    assert!(
        (bundle.classification.confidence - 0.6).abs() < 1e-6,
        "{log}"
    );

    // The control: another flag is raised, the output stays known, and the
    // same prompt corroborates.
    let bundle = diagnose(
        Arc::new(AtomicBool::new(false)),
        &Arc::new(AtomicBool::new(false)),
    );
    log.line(format!("{bundle:#?}"));
    assert!(says_prompt(&bundle), "{log}");
}

/// Clears the caller's unknown-output flag at the tree's second progress
/// sample: the state ends while the ladder runs.
struct UnknownUntilSecondSample {
    calls: AtomicU64,
    flag: Arc<AtomicBool>,
}

impl crate::progress::ProgressSampler for UnknownUntilSecondSample {
    fn sample(&self, _: u32) -> Result<ProgressSample, crate::progress::SamplerError> {
        if self.calls.fetch_add(1, Ordering::Relaxed) == 1 {
            self.flag.store(false, Ordering::Relaxed);
        }
        Ok(ProgressSample::builder().syscall_count(Some(10)).build())
    }
}

/// The progress evidence, the degradation and the prompt rule give one
/// answer about the output: unknown at a sample of the diagnosis or at its
/// end. Here the state ends between the L0 and the L1 sample: both still
/// say so, and the prompt printed before (the request's output, taken at
/// the start) corroborates nothing at L1.
#[test]
fn test_engine_output_unknown_for_part_of_the_diagnosis_is_one_answer() {
    let mut log =
        TestLog::new("test_engine_output_unknown_for_part_of_the_diagnosis_is_one_answer");
    let flag = Arc::new(AtomicBool::new(true));
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "ssh")
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::Interactive, 0.6),
            Duration::ZERO,
        )
        .with_progress_sampler(UnknownUntilSecondSample {
            calls: AtomicU64::new(0),
            flag: Arc::clone(&flag),
        });
    let (engine, _) = build_engine(
        backend,
        EngineConfig::default().with_max_level(DiagnosticLevel::L1),
    );
    let (outcome, _) = run(
        &engine,
        &DiagnosisRequest::new(ROOT)
            .with_recent_output("Password: ")
            .with_output_unknown(Arc::clone(&flag)),
    );
    let bundle = outcome.expect("diagnosis").bundle;
    log.line(format!("{bundle:#?}"));
    assert!(
        !flag.load(Ordering::Relaxed),
        "the state ended during the diagnosis: {log}"
    );
    assert!(
        (bundle.classification.confidence - 0.6).abs() < 1e-6
            && !bundle.classification.evidence.iter().any(|line| line.contains("prompt")),
        "the prompt from before corroborates nothing: {log}"
    );
    assert!(
        bundle.progress.as_ref().is_some_and(|progress| progress.output_unknown),
        "{log}"
    );
    assert!(
        bundle.degraded
            && bundle
                .degradation_reasons
                .iter()
                .any(|reason| reason.starts_with("output unknown")),
        "{log}"
    );
}

/// A command tree that uses `cpu_fraction` of one core and makes
/// `syscalls_per_second`, read off the wall clock so that what the engine
/// measures over its progress window does not depend on how long the levels
/// take.
struct CpuUser {
    origin: Instant,
    cpu_fraction: f64,
    syscalls_per_second: u64,
}

impl CpuUser {
    fn new(cpu_fraction: f64, syscalls_per_second: u64) -> Self {
        Self {
            origin: Instant::now(),
            cpu_fraction,
            syscalls_per_second,
        }
    }
}

impl crate::progress::ProgressSampler for CpuUser {
    fn sample(&self, _pid: u32) -> Result<ProgressSample, crate::progress::SamplerError> {
        let elapsed = self.origin.elapsed();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cpu_us = (elapsed.as_micros() as f64 * self.cpu_fraction) as u64;
        let syscalls = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            * self.syscalls_per_second
            / 1000;
        Ok(ProgressSample::builder()
            .cpu_time_us(cpu_us)
            .syscall_count(Some(syscalls))
            .build())
    }
}

/// L2's findings with `threads` stack summaries: `(dominant share,
/// similarity)` each, over five samples.
fn stacks_finding(
    category: BlockedCategory,
    confidence: f32,
    threads: &[(f32, f32)],
) -> LevelFindings {
    LevelFindings {
        stacks: Some(crate::evidence::StackEvidence {
            source: "scripted".to_string(),
            pid: ROOT,
            threads: threads
                .iter()
                .enumerate()
                .map(
                    |(index, (dominant_share, similarity))| crate::evidence::ThreadStackSummary {
                        thread_id: 1 + index as u64,
                        samples: 5,
                        dominant_share: *dominant_share,
                        similarity: *similarity,
                        top_frames: vec!["fixture!spin".to_string()],
                    },
                )
                .collect(),
        }),
        ..finding(category, confidence)
    }
}

/// L2's findings when stack sampling could not run (`sample(1)` timed out):
/// the earlier reading, carried, and the degradation.
fn unsampled_finding(category: BlockedCategory, confidence: f32) -> LevelFindings {
    LevelFindings {
        degraded: vec![
            "L2 unavailable: sample(1) did not finish within 2.999999958s and was killed"
                .to_string(),
        ],
        ..finding(category, confidence)
    }
}

/// A diagnosis of `backend`'s ROOT, progress-aware over a 200 ms window.
fn diagnose_cpu_user(
    log: &mut TestLog,
    backend: MockBackend,
) -> (DiagnosisOutcome, Arc<MockBackend>) {
    let (engine, backend) = build_engine(
        backend,
        EngineConfig::default().with_progress_window(Duration::from_millis(200)),
    );
    let (outcome, _) = run(&engine, &DiagnosisRequest::new(ROOT));
    let outcome = outcome.expect("diagnosis");
    log.line(format!("{:#?}", outcome.bundle.classification));
    log.line(format!("{:?}", outcome.bundle.progress));
    (outcome, backend)
}

/// Evidence bundle 6141108e (m4, 2026-12-10): the session's own `ah agent
/// monitor` on macOS, polling its database at 0% CPU (4 ms over 3437 ms,
/// 748 system calls). L1 read the polling as `BusyLoop` (60%), `sample(1)`
/// timed out at L2, and the reading stood: a "CPU-bound infinite loop" for a
/// process that used no CPU. A busy loop uses all the CPU (the operator's
/// ruling, 2026-12-10), so this one waits.
#[test]
fn test_a_polling_wait_at_no_cpu_is_not_a_busy_loop_bundle_6141108e() {
    let mut log = TestLog::new("test_a_polling_wait_at_no_cpu_is_not_a_busy_loop_bundle_6141108e");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "ah")
        .with_progress_sampler(CpuUser::new(0.0012, 218))
        .with_level(
            ROOT,
            DiagnosticLevel::L0,
            finding(BlockedCategory::DeadlockOrContention, 0.45),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::BusyLoop, 0.6),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            unsampled_finding(BlockedCategory::BusyLoop, 0.6),
            Duration::ZERO,
        );
    let (outcome, _) = diagnose_cpu_user(&mut log, backend);
    assert!(outcome.is_stalled(), "{log}");
    assert_eq!(
        outcome.bundle.classification.category,
        BlockedCategory::WaitingForEvent,
        "{log}"
    );
}

/// How L2 saw the stacks in a recorded bundle.
#[derive(Clone, Copy, Debug)]
enum RecordedL2 {
    /// `sample(1)` ran and L2's stack classifier named a busy loop.
    Sampled,
    /// L2 could not sample ("L2 unavailable: sample(1) did not finish …" or
    /// "… the report contains no call graph"); the reading was only carried.
    Unsampled,
    /// No L2 stacks and no reason recorded.
    NoStacks,
}

/// One recorded `BusyLoop` verdict: the bundle, the command tree's progress
/// window (CPU ms, window ms, system calls), L1's and L2's confidence, how L2
/// saw the stacks, and what the 2026-12-10 busy-loop definition makes of it.
struct RecordedBusyLoop {
    bundle: &'static str,
    cpu_ms: u64,
    window_ms: u64,
    syscalls: u64,
    l1: f32,
    l2: f32,
    stacks: RecordedL2,
    expected: BlockedCategory,
}

/// Every `BusyLoop` verdict in a set of recorded diagnosis bundles from a
/// false-positive report (2026-12-11), replayed through today's ladder.
///
/// The bundles: one session's of 2026-12-11 (`ah` 0.6.22–0.6.26) and a set
/// of 2026-12-18 (recorders as old as 0.6.17). Every one of them predates
/// ec5d056272 (`specs/Agent-Anti-Halting.md` § "What a busy loop is"). The
/// numbers are the bundles' own (`progress`, `levels`, `degradation_reasons`);
/// the bundles themselves are not committed, since their command strings are
/// a user's.
///
/// All but seven used under 2% of a core: idle notification channels,
/// `tail -F | grep` watches, `ssh` polls. They wait. The seven are one
/// `grep -E '….{0,400}…'` (pid 58674) that ran a single pathological regex at
/// 70–100% of a core with no I/O from 02:47 to 06:17: with its stacks sampled
/// at a busy loop's CPU it stays a busy loop, the ruling's true positive; the
/// one window where it used 70% while making system calls stays undecided.
///
/// The rule's other branches (a full core without sampled stacks, a starved
/// spinner's demand) have no recorded bundle; the scripted tests below cover
/// them (`test_steady_stacks_that_l2_did_not_name_a_busy_loop_leave_it_undecided`,
/// `test_a_starved_spinner_is_a_busy_loop_by_its_demand`).
#[test]
fn test_recorded_busy_loop_verdicts_replay_under_the_busy_loop_definition() {
    use BlockedCategory::{BusyLoop, Unknown, WaitingForEvent};
    use RecordedL2::{NoStacks, Sampled, Unsampled};
    let recorded =
        |bundle, cpu_ms, window_ms, syscalls, l1, l2, stacks, expected| RecordedBusyLoop {
            bundle,
            cpu_ms,
            window_ms,
            syscalls,
            l1,
            l2,
            stacks,
            expected,
        };
    let bundles = [
        // 2026-12-11, one session's `ah agent notifications`.
        recorded("1deaa1f6", 4, 3118, 647, 0.6, 0.6, Sampled, WaitingForEvent),
        recorded(
            "1f83216b",
            5,
            3424,
            583,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "2c53025b",
            0,
            3428,
            26,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "849a4db0",
            8,
            3443,
            774,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "9647ef74",
            6,
            3442,
            753,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "99de23cd",
            5,
            3436,
            803,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded("ceba2438", 3, 1980, 463, 0.6, 0.6, Sampled, WaitingForEvent),
        recorded(
            "dbbc0cb1",
            5,
            3443,
            675,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "e20a818e",
            5,
            3426,
            745,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "e8b412dc",
            5,
            3442,
            854,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        // 2026-12-18, watches and commands.
        recorded(
            "07aca5fe",
            6,
            3535,
            957,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "0be66b2c",
            52,
            3042,
            12783,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "1022b14d",
            13,
            1368,
            2277,
            0.6,
            0.6,
            NoStacks,
            WaitingForEvent,
        ),
        recorded(
            "2420669f",
            33,
            3494,
            5735,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "3b3a70d9",
            22,
            2174,
            2638,
            0.6,
            0.6,
            NoStacks,
            WaitingForEvent,
        ),
        recorded(
            "4401541c",
            7,
            2116,
            2237,
            0.6,
            0.6,
            Sampled,
            WaitingForEvent,
        ),
        recorded(
            "44d150f4",
            3,
            3424,
            500,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "57ee1b0a",
            3,
            3450,
            464,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "6fc02ff0",
            15,
            3423,
            2322,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "7bb795da",
            13,
            3445,
            2293,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "7c9df4e9",
            6,
            3430,
            1021,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "ab90d4d3",
            3,
            3550,
            490,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "bad6f763",
            3,
            3429,
            531,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "db036157",
            4,
            1611,
            636,
            0.6,
            0.75,
            Sampled,
            WaitingForEvent,
        ),
        recorded(
            "e1346c38",
            27,
            3434,
            4707,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "e33b282a",
            7,
            3460,
            515,
            0.6,
            0.6,
            Unsampled,
            WaitingForEvent,
        ),
        recorded(
            "e70f8f2f",
            10,
            2069,
            2240,
            0.6,
            0.6,
            Sampled,
            WaitingForEvent,
        ),
        // The pathological regex: a true busy loop.
        recorded("0fef7ff1", 1573, 1580, 6, 0.8, 0.99, Sampled, BusyLoop),
        recorded("3e5bf8a7", 1550, 1581, 7, 0.8, 0.99, Sampled, BusyLoop),
        recorded("4d589c66", 1540, 1684, 15, 0.8, 0.99, Sampled, BusyLoop),
        recorded("75475660", 1639, 1665, 19, 0.8, 0.99, Sampled, BusyLoop),
        recorded("e40f6cb1", 1531, 1599, 5, 0.8, 0.99, Sampled, BusyLoop),
        recorded("0b742833", 1414, 1656, 3, 0.5, 0.94, Sampled, BusyLoop),
        // 70% of a core while making system calls: not a full core.
        recorded("5fe38aef", 1351, 1941, 8, 0.8, 0.99, Sampled, Unknown),
    ];
    let mut log =
        TestLog::new("test_recorded_busy_loop_verdicts_replay_under_the_busy_loop_definition");
    let mut mismatches = Vec::new();
    for bundle in &bundles {
        #[allow(clippy::cast_precision_loss)]
        let cpu = bundle.cpu_ms as f64 / bundle.window_ms as f64;
        // The rule asks only whether the window saw no system call at all
        // (`settle_busy_loop`: a thread that never blocked). The replay's
        // window is 200 ms, in which a bundle's own rate (5fe38aef: 8 calls
        // over 1941 ms) can round to none, so a bundle that made calls makes
        // at least one per 50 ms here.
        let per_second = if bundle.syscalls == 0 {
            0
        } else {
            (bundle.syscalls * 1000).div_ceil(bundle.window_ms).max(20)
        };
        let l2 = match bundle.stacks {
            Sampled => stacks_finding(BusyLoop, bundle.l2, &[(1.0, 1.0)]),
            Unsampled => unsampled_finding(BusyLoop, bundle.l2),
            NoStacks => finding(BusyLoop, bundle.l2),
        };
        let backend = MockBackend::new()
            .with_process(ROOT, 1, "zsh")
            .with_progress_sampler(CpuUser::new(cpu, per_second))
            .with_level(
                ROOT,
                DiagnosticLevel::L1,
                finding(BusyLoop, bundle.l1),
                Duration::ZERO,
            )
            .with_level(ROOT, DiagnosticLevel::L2, l2, Duration::ZERO);
        log.line(format!(
            "bundle {} ({:.1}% of a core):",
            bundle.bundle,
            cpu * 100.0
        ));
        let (outcome, _) = diagnose_cpu_user(&mut log, backend);
        let classification = &outcome.bundle.classification;
        if !outcome.is_stalled() || classification.category != bundle.expected {
            mismatches.push(format!(
                "{}: expected {:?}, got {:?} at {} (stalled: {})",
                bundle.bundle,
                bundle.expected,
                classification.category,
                classification.confidence,
                outcome.is_stalled()
            ));
        }
        if classification.category != BusyLoop {
            assert!(
                classification.evidence.iter().any(|line| line.contains("is set aside")),
                "{}: a reading set aside says why: {log}",
                bundle.bundle
            );
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}\n{log}");
}

/// A sleep-poll loop (`hang_busyloop_sleep`) at no CPU waits, even when
/// L2's stacks show the same sleep call in every sample.
#[test]
fn test_a_zero_cpu_poller_with_a_steady_stack_is_not_a_busy_loop() {
    let mut log = TestLog::new("test_a_zero_cpu_poller_with_a_steady_stack_is_not_a_busy_loop");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "poller")
        .with_progress_sampler(CpuUser::new(0.01, 900))
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::BusyLoop, 0.6),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            stacks_finding(BlockedCategory::BusyLoop, 0.75, &[(1.0, 1.0)]),
            Duration::ZERO,
        );
    let (outcome, _) = diagnose_cpu_user(&mut log, backend);
    assert_eq!(
        outcome.bundle.classification.category,
        BlockedCategory::WaitingForEvent,
        "{log}"
    );
}

/// A real spin — a full core, no system calls, the same stack in every
/// sample — is still a busy loop. However sure L1 is of it, the ladder goes
/// on to L2, the only level that can show the stack.
#[test]
fn test_a_cpu_bound_spin_with_a_steady_stack_is_a_busy_loop() {
    let mut log = TestLog::new("test_a_cpu_bound_spin_with_a_steady_stack_is_a_busy_loop");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "spin")
        .with_progress_sampler(CpuUser::new(1.0, 0))
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::BusyLoop, 0.95),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            stacks_finding(BlockedCategory::BusyLoop, 0.95, &[(1.0, 1.0)]),
            Duration::ZERO,
        );
    let (outcome, backend) = diagnose_cpu_user(&mut log, backend);
    assert!(
        backend.calls().contains(&(ROOT, DiagnosticLevel::L2)),
        "{:?} {log}",
        backend.calls()
    );
    assert_eq!(
        outcome.bundle.classification.category,
        BlockedCategory::BusyLoop,
        "{log}"
    );
    assert!(outcome.bundle.classification.confidence >= 0.9, "{log}");
}

/// A spinner the host starves below a full core still wants one: it made no
/// system call, so it never blocked, and its demand counts.
#[test]
fn test_a_starved_spinner_is_a_busy_loop_by_its_demand() {
    let mut log = TestLog::new("test_a_starved_spinner_is_a_busy_loop_by_its_demand");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "spin")
        .with_progress_sampler(CpuUser::new(0.3, 0))
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            stacks_finding(BlockedCategory::BusyLoop, 0.9, &[(1.0, 1.0)]),
            Duration::ZERO,
        );
    let (outcome, _) = diagnose_cpu_user(&mut log, backend);
    assert_eq!(
        outcome.bundle.classification.category,
        BlockedCategory::BusyLoop,
        "{log}"
    );
}

/// A spin whose stacks were never seen (`sample(1)` timed out) is not
/// concluded a busy loop: it stays undecided, at lower confidence.
#[test]
fn test_a_spin_without_sampled_stacks_stays_undecided() {
    let mut log = TestLog::new("test_a_spin_without_sampled_stacks_stays_undecided");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "spin")
        .with_progress_sampler(CpuUser::new(1.0, 0))
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::BusyLoop, 0.8),
            Duration::ZERO,
        )
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            unsampled_finding(BlockedCategory::BusyLoop, 0.8),
            Duration::ZERO,
        );
    let (outcome, _) = diagnose_cpu_user(&mut log, backend);
    let classification = &outcome.bundle.classification;
    assert_eq!(classification.category, BlockedCategory::Unknown, "{log}");
    assert!(classification.confidence <= 0.4, "{log}");
}

/// Steady stacks are not enough: an idle thread parked in the same wait
/// shows one stack in every sample too. Unless L2's stack classifier named a
/// busy loop (it judges the hot thread), a busy tree stays undecided.
#[test]
fn test_steady_stacks_that_l2_did_not_name_a_busy_loop_leave_it_undecided() {
    let mut log =
        TestLog::new("test_steady_stacks_that_l2_did_not_name_a_busy_loop_leave_it_undecided");
    let mut sampled = stacks_finding(BlockedCategory::BusyLoop, 0.8, &[(1.0, 1.0), (1.0, 1.0)]);
    sampled.classification = None;
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "spin")
        .with_progress_sampler(CpuUser::new(1.0, 0))
        .with_level(
            ROOT,
            DiagnosticLevel::L1,
            finding(BlockedCategory::BusyLoop, 0.8),
            Duration::ZERO,
        )
        .with_level(ROOT, DiagnosticLevel::L2, sampled, Duration::ZERO);
    let (outcome, _) = diagnose_cpu_user(&mut log, backend);
    assert_eq!(
        outcome.bundle.classification.category,
        BlockedCategory::Unknown,
        "{log}"
    );
}

/// A confident busy-loop reading at L2 that the CPU does not bear out is set
/// aside before L2 reports and before the stop decision, so the ladder still
/// asks L3 its question about a command that waits.
#[test]
fn test_a_busy_loop_reading_set_aside_at_l2_still_goes_on_to_l3() {
    let mut log = TestLog::new("test_a_busy_loop_reading_set_aside_at_l2_still_goes_on_to_l3");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "poller")
        .with_progress_sampler(CpuUser::new(0.01, 900))
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            stacks_finding(BlockedCategory::BusyLoop, 0.95, &[(1.0, 1.0)]),
            Duration::ZERO,
        );
    let (outcome, backend) = diagnose_cpu_user(&mut log, backend);
    assert_eq!(
        outcome.bundle.classification.category,
        BlockedCategory::WaitingForEvent,
        "{log}"
    );
    assert!(
        backend.calls().contains(&(ROOT, DiagnosticLevel::L3)),
        "{:?} {log}",
        backend.calls()
    );
    let l2 = outcome
        .bundle
        .levels
        .iter()
        .find(|record| record.level == DiagnosticLevel::L2)
        .expect("L2 recorded");
    assert_ne!(l2.category, Some(BlockedCategory::BusyLoop), "{log}");
}

/// Half a core with system calls is neither a busy loop nor a wait: it
/// stays undecided.
#[test]
fn test_half_a_core_with_system_calls_stays_undecided() {
    let mut log = TestLog::new("test_half_a_core_with_system_calls_stays_undecided");
    let backend = MockBackend::new()
        .with_process(ROOT, 1, "worker")
        .with_progress_sampler(CpuUser::new(0.5, 200))
        .with_level(
            ROOT,
            DiagnosticLevel::L2,
            stacks_finding(BlockedCategory::BusyLoop, 0.9, &[(1.0, 1.0)]),
            Duration::ZERO,
        );
    let (outcome, _) = diagnose_cpu_user(&mut log, backend);
    let classification = &outcome.bundle.classification;
    assert_eq!(classification.category, BlockedCategory::Unknown, "{log}");
    assert!(classification.confidence <= 0.4, "{log}");
}
