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

use ah_hang_diag_fixtures::FixtureStdin;

use super::*;
use crate::stack::macos::{MacosStackSampler, SampleTool};
use crate::test_support::{TestLog, fixture};

fn macos_engine() -> HangDiagnosticEngine {
    HangDiagnosticEngine::new(Arc::new(MacosBackend::new()), EngineConfig::default())
}

/// Diagnose `name` (spawned with `stdin`) and check the category and the
/// platform's documented minimum confidence.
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
    let classification = &outcome.bundle.classification;
    assert_eq!(classification.category, category, "{name}: {log}");
    assert!(
        classification.confidence >= min_confidence,
        "{name}: confidence {} below the documented macOS minimum {min_confidence}: {log}",
        classification.confidence
    );
    assert!(outcome.is_stalled(), "{log}");
    assert!(
        outcome.bundle.degraded,
        "macOS bundles are degraded and say why: {log}"
    );
    assert_eq!(outcome.bundle.platform.as_deref(), Some("macos"), "{log}");
    assert!(
        outcome.elapsed < EngineConfig::default().total_budget + std::time::Duration::from_secs(2),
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
        outcome.bundle.stacks.is_some(),
        "L2 stacks are what make it certain"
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
    assert_eq!(outcome.bundle.diagnostic_level, DiagnosticLevel::L2);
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
        BlockedCategory::WaitingForEvent,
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
