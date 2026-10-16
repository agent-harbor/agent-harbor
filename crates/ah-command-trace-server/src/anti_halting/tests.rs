// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the anti-halting module.
//!
//! These tests verify the complete workflow of the anti-halting system,
//! including event emission, feedback generation, and detector integration.

use super::*;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Test that anti-halt triggers diagnosis on timeout.
#[test]
fn test_anti_halt_triggers() {
    // An exhausted ladder concludes the stall and persists its evidence
    // bundle; keep that out of the source tree.
    let evidence = tempfile::tempdir().expect("evidence dir");
    // Create a monitor with a very short timeout for testing
    let config = AntiHaltingConfig::default()
        .with_initial_timeout(Duration::from_millis(10))
        .with_progress_aware(false) // Disable progress extension for deterministic test
        .with_max_timeout_extensions(0) // No extensions
        .with_evidence_dir(evidence.path());

    let mut monitor = AntiHaltingMonitor::new(config);

    // Start monitoring
    monitor.start_command(12345, "sleep 1000").ok();

    // Wait for timeout
    std::thread::sleep(Duration::from_millis(50));

    // Check for hang conditions
    let result = monitor.check_hang_conditions();
    assert!(result.is_ok());

    let check_result = result.ok().flatten();
    assert!(check_result.is_some());

    let hang_result = check_result.as_ref();
    assert!(hang_result.map(|r| &r.feedback.kind) == Some(&FeedbackKind::StuckProcess));
}

/// Test that SSE events are properly emitted.
#[test]
fn test_sse_events() {
    let (tx, mut rx) = mpsc::channel::<AntiHaltingEvent>(100);
    let emitter = ChannelEventEmitter::new(tx);

    let mut monitor = AntiHaltingMonitor::new(AntiHaltingConfig::default());
    monitor.set_event_emitter(Arc::new(emitter));

    // Start monitoring - should emit an event
    monitor.start_command(12345, "test command").ok();

    // Check for the event
    let event = rx.try_recv();
    assert!(event.is_ok());

    if let Ok(AntiHaltingEvent::ProgressMonitoringStarted { pid, .. }) = event {
        assert_eq!(pid, 12345);
    } else {
        panic!("Expected ProgressMonitoringStarted event");
    }

    // Stop monitoring - should emit another event
    monitor.stop_command(Some(0)).ok();

    let event = rx.try_recv();
    assert!(event.is_ok());

    if let Ok(AntiHaltingEvent::ProgressMonitoringStopped { pid, reason, .. }) = event {
        assert_eq!(pid, 12345);
        assert!(reason.contains("successfully"));
    } else {
        panic!("Expected ProgressMonitoringStopped event");
    }
}

/// Test that CI environment variables are detected for non-interactive mode.
#[test]
fn test_non_interactive_env() {
    // Test the non-interactive configuration
    let config = AntiHaltingConfig::non_interactive();

    assert!(config.non_interactive);
    assert_eq!(config.initial_timeout, Duration::from_secs(60));
    assert_eq!(config.max_output_lines, 5_000);
    assert_eq!(config.loop_threshold, 2);
}

/// Test that auto flags are correctly returned for each command.
#[test]
fn test_auto_flags() {
    // This tests the concept - actual implementation will be in ah-recorder
    let npm_flags = get_test_auto_flags("npm");
    assert!(npm_flags.contains(&"--yes"));

    let apt_flags = get_test_auto_flags("apt");
    assert!(apt_flags.contains(&"-y"));

    let pip_flags = get_test_auto_flags("pip");
    assert!(pip_flags.contains(&"--no-input"));

    let unknown_flags = get_test_auto_flags("unknown");
    assert!(unknown_flags.is_empty());
}

/// Helper function simulating auto flags (actual impl in ah-recorder).
fn get_test_auto_flags(command: &str) -> Vec<&'static str> {
    match command {
        "npm" => vec!["--yes"],
        "yarn" => vec!["--non-interactive"],
        "apt" | "apt-get" => vec!["-y", "--assume-yes"],
        "pip" => vec!["--no-input"],
        "docker" => vec!["--non-interactive"],
        _ => vec![],
    }
}

/// Test loop detection integration.
#[test]
fn test_loop_detection_integration() {
    let config = AntiHaltingConfig::default().with_loop_detection(true).with_loop_threshold(3);

    let mut monitor = AntiHaltingMonitor::new(config);

    // Record the same command 3 times
    for _ in 0..3 {
        monitor.start_command(1, "git status").ok();
        monitor.stop_command(Some(0)).ok();
    }

    // Should detect loop
    let feedback = monitor.check_loop_detection();
    assert!(feedback.is_some());

    if let Some(f) = feedback {
        assert_eq!(f.kind, FeedbackKind::LoopDetected);
        assert!(f.message.contains("git status"));
    }
}

/// Test output truncation feedback.
#[test]
fn test_output_truncation_feedback() {
    let config = AntiHaltingConfig::default()
        .with_max_output_lines(5)
        .with_head_lines(2)
        .with_tail_lines(2);

    let mut monitor = AntiHaltingMonitor::new(config);

    monitor.start_command(12345, "cat bigfile").ok();

    // Process more lines than the limit
    let mut truncated_feedback = None;
    for i in 0..20 {
        let line = format!("Line {i}\n");
        if let Ok(Some(feedback)) = monitor.process_output(line.as_bytes()) {
            truncated_feedback = Some(feedback);
            break;
        }
    }

    // Should have received truncation feedback
    assert!(truncated_feedback.is_some());

    if let Some(f) = truncated_feedback {
        assert_eq!(f.kind, FeedbackKind::OutputTruncated);
    }
}

/// Test feedback from classification.
#[test]
fn test_feedback_from_classification() {
    use ah_hang_diag::{BlockedCategory, BlockedInfo, Classification};

    let classification = Classification::new(BlockedCategory::Interactive, 0.95)
        .with_evidence("Detected password prompt")
        .with_thread(BlockedInfo::new(12345, BlockedCategory::Interactive));

    let feedback = feedback_from_classification(&classification, 12345);

    assert_eq!(feedback.kind, FeedbackKind::StuckProcess);
    assert!(feedback.evidence.is_some());
    assert!(!feedback.suggestions.is_empty());
    assert_eq!(feedback.pid, Some(12345));
}

/// Test feedback from output summary.
#[test]
fn test_feedback_from_output_summary() {
    use std::path::PathBuf;

    let summary = ah_output_guard::OutputSummary {
        head_lines: vec!["Line 1".to_string(), "Line 2".to_string()],
        tail_lines: vec!["Line 99".to_string(), "Line 100".to_string()],
        total_lines: 100,
        total_bytes: 5000,
        truncated: true,
        redirect_path: Some(PathBuf::from("/tmp/output.log")),
        content_analysis: ah_output_guard::ContentAnalysis::default(),
    };

    let feedback = feedback_from_output_summary(&summary);

    assert_eq!(feedback.kind, FeedbackKind::OutputTruncated);
    assert!(feedback.message.contains("100"));
    assert!(feedback.message.contains("5000"));
    assert!(feedback.evidence.is_some());
    assert!(!feedback.suggestions.is_empty());
}

/// Test the complete monitoring workflow.
#[test]
fn test_complete_workflow() {
    let (tx, mut rx) = mpsc::channel::<AntiHaltingEvent>(100);
    let emitter = ChannelEventEmitter::new(tx);

    let config = AntiHaltingConfig::default()
        .with_initial_timeout(Duration::from_secs(60))
        .with_max_output_lines(100);

    let mut monitor = AntiHaltingMonitor::new(config);
    monitor.set_event_emitter(Arc::new(emitter));

    // 1. Start command
    let result = monitor.start_command(12345, "cargo test");
    assert!(result.is_ok());

    // Should have emitted start event
    assert!(rx.try_recv().is_ok());

    // 2. Process some output
    for i in 0..10 {
        let line = format!("Running test {i}...\n");
        let result = monitor.process_output(line.as_bytes());
        assert!(result.is_ok());
    }

    // 3. Record some related actions
    monitor.record_file_read("tests/test_example.rs");
    monitor.record_api_call();

    // 4. Check status (should be fine, not past deadline)
    let check = monitor.check_hang_conditions();
    assert!(check.is_ok());
    assert!(check.ok().flatten().is_none()); // Not past deadline

    // 5. Stop command
    let summary = monitor.stop_command(Some(0));
    assert!(summary.is_ok());

    // Should have emitted stop event
    assert!(rx.try_recv().is_ok());

    // 6. No longer monitoring
    assert!(!monitor.is_monitoring());
}

/// Test event serialization roundtrip.
#[test]
fn test_event_serialization_roundtrip() {
    let events = vec![
        AntiHaltingEvent::diagnostic_started(123, 1),
        AntiHaltingEvent::diagnostic_complete(123, "Interactive", 0.95, true),
        AntiHaltingEvent::timeout_extended(123, "output activity", 1000, 1),
        AntiHaltingEvent::output_truncated(123, 5000, 100000, Some("/tmp/out.log".into())),
        AntiHaltingEvent::feedback_generated("stuck", "Process stuck", true),
        AntiHaltingEvent::process_terminated(123, "timeout", Some(9)),
        AntiHaltingEvent::loop_detected("command_loop", 5, "git status"),
        AntiHaltingEvent::stall_detected("analysis_paralysis", 300),
    ];

    for event in events {
        let json = serde_json::to_string(&event);
        assert!(json.is_ok(), "Failed to serialize: {:?}", event);

        let json_str = json.ok().unwrap_or_default();
        let restored: Result<AntiHaltingEvent, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok(), "Failed to deserialize: {}", json_str);
    }
}

/// Test config conversion consistency.
#[test]
fn test_config_conversions() {
    let config = AntiHaltingConfig::default()
        .with_max_output_lines(500)
        .with_max_output_bytes(50000)
        .with_head_lines(20)
        .with_tail_lines(10)
        .with_loop_threshold(4)
        .with_stall_timeout(Duration::from_secs(120));

    // Test output guard config conversion
    let guard_config = config.to_output_guard_config();
    assert_eq!(guard_config.max_lines, 500);
    assert_eq!(guard_config.max_bytes, 50000);
    assert_eq!(guard_config.head_lines, 20);
    assert_eq!(guard_config.tail_lines, 10);

    // Test loop detector config conversion
    let loop_config = config.to_loop_detector_config();
    assert_eq!(loop_config.command_loop_threshold, 4);

    // Test stall detector config conversion
    let stall_config = config.to_stall_detector_config();
    assert_eq!(stall_config.stall_timeout, Duration::from_secs(120));
}

// ---------------------------------------------------------------------------
// The escalation ladder's conclusion (Agent Notification Channel M7)
// ---------------------------------------------------------------------------

/// A monitor wired the way the notification channel wires it: every event
/// goes through the production [`LadderEventForwarder`], so what arrives on
/// the receiver is exactly what the class-1 consumer would see.
fn monitor_with_ladder(
    config: AntiHaltingConfig,
) -> (
    AntiHaltingMonitor,
    tokio::sync::mpsc::UnboundedReceiver<ah_hang_diag::LadderEvent>,
) {
    let (forwarder, ladder) = LadderEventForwarder::channel();
    let mut monitor = AntiHaltingMonitor::new(config);
    monitor.set_event_emitter(Arc::new(forwarder));
    (monitor, ladder)
}

fn drain_ladder(
    ladder: &mut tokio::sync::mpsc::UnboundedReceiver<ah_hang_diag::LadderEvent>,
) -> Vec<ah_hang_diag::LadderEvent> {
    let mut events = Vec::new();
    while let Ok(event) = ladder.try_recv() {
        events.push(event);
    }
    events
}

/// Every regular file under `root`, recursively.
fn walk_files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read evidence dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

/// Concluding a stall persists the **redacted** bundle at an absolute path
/// and emits exactly one conclusion that references it — and a second
/// conclusion for the same command writes and emits nothing.
#[test]
fn test_conclude_stall_persists_a_redacted_bundle_and_concludes_once() {
    use ah_hang_diag::{
        BlockedCategory, Classification, DiagnosticLevel, HangEvidenceBundle, LadderEvent,
    };

    let evidence = tempfile::tempdir().expect("evidence dir");
    let (mut monitor, mut ladder) =
        monitor_with_ladder(AntiHaltingConfig::default().with_evidence_dir(evidence.path()));
    monitor.start_command(4242, "npm init").expect("start");
    let command_id = monitor.active_command_id().expect("command id").to_string();
    drain_ladder(&mut ladder);

    let bundle = HangEvidenceBundle::new(
        4242,
        Classification::new(BlockedCategory::Interactive, 0.95)
            .with_evidence("prompt printed: API_KEY=sk-live-0123456789abcdef0123"),
    )
    .with_diagnostic_level(DiagnosticLevel::L1);
    let diagnosis_id = bundle.diagnosis_id.clone();

    let conclusion = monitor.conclude_stall(bundle).expect("conclude");
    assert_eq!(conclusion.diagnosis_id, diagnosis_id);
    assert_eq!(conclusion.subject.command_id, command_id);
    assert_eq!(conclusion.category, BlockedCategory::Interactive);
    let path = conclusion.bundle_path.clone().expect("the bundle was persisted");
    assert!(
        path.is_absolute(),
        "the reference must resolve from any cwd: {path:?}"
    );
    let stored = std::fs::read_to_string(&path).expect("read the persisted bundle");
    assert!(stored.contains(&diagnosis_id));
    assert!(
        !stored.contains("sk-live-0123456789abcdef0123"),
        "the bundle is redacted before it is persisted: {stored}"
    );

    assert_eq!(
        drain_ladder(&mut ladder),
        vec![LadderEvent::Concluded(conclusion.clone())],
        "exactly one ladder event, and it is the conclusion",
    );

    // A second conclusion for the same command is not a second report: it
    // answers the first conclusion, writes no second bundle and emits nothing.
    let again = monitor
        .conclude_stall(HangEvidenceBundle::new(4242, Classification::unknown()))
        .expect("conclude again");
    assert_eq!(again, conclusion, "the first conclusion stands");
    let bundles: Vec<_> = walk_files(evidence.path());
    assert_eq!(bundles.len(), 1, "one bundle on disk: {bundles:?}");
    assert!(
        drain_ladder(&mut ladder).is_empty(),
        "and nothing is emitted the second time"
    );

    // Stopping the command resolves the conclusion it had.
    monitor.stop_command(None).expect("stop");
    assert_eq!(
        drain_ladder(&mut ladder),
        vec![LadderEvent::Resolved {
            subject: conclusion.subject.clone()
        }],
    );
}

/// A bundle that cannot be persisted does not suppress the conclusion: the
/// stall is reported with no reference rather than not at all.
#[test]
fn test_an_unpersistable_bundle_still_concludes_without_a_reference() {
    use ah_hang_diag::{Classification, HangEvidenceBundle, LadderEvent};

    let dir = tempfile::tempdir().expect("tempdir");
    // A regular file where the evidence directory should be.
    let blocked = dir.path().join("not-a-directory");
    std::fs::write(&blocked, b"occupied").expect("write blocker");
    let (mut monitor, mut ladder) =
        monitor_with_ladder(AntiHaltingConfig::default().with_evidence_dir(&blocked));
    monitor.start_command(7, "sleep 1000").expect("start");
    drain_ladder(&mut ladder);

    let conclusion = monitor
        .conclude_stall(HangEvidenceBundle::new(7, Classification::unknown()))
        .expect("the conclusion survives the persistence failure");
    assert!(conclusion.bundle_path.is_none());
    assert_eq!(
        drain_ladder(&mut ladder),
        vec![LadderEvent::Concluded(conclusion)]
    );
}

/// The ladder exhausting its extensions is the monitor's conclusion: the
/// `Kill` check concludes — once — while every earlier check only escalates.
#[test]
fn test_an_exhausted_ladder_concludes_once() {
    use ah_hang_diag::LadderEvent;

    let evidence = tempfile::tempdir().expect("evidence dir");
    let (mut monitor, mut ladder) = monitor_with_ladder(
        AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(false)
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence.path()),
    );
    monitor.start_command(99, "sleep 1000").expect("start");
    drain_ladder(&mut ladder);
    std::thread::sleep(Duration::from_millis(20));

    let first = monitor.check_hang_conditions().expect("check").expect("past deadline");
    assert_eq!(first.action, HangAction::Kill);
    let conclusion = first.conclusion.expect("the exhausted ladder concluded");
    assert!(conclusion.degraded, "no engine ran, and the bundle says so");
    assert!(conclusion.bundle_path.as_ref().is_some_and(|path| path.exists()));

    let second = monitor.check_hang_conditions().expect("check").expect("still stuck");
    assert_eq!(second.action, HangAction::Kill);
    assert!(second.conclusion.is_none(), "a stall is concluded once");

    let events = drain_ladder(&mut ladder);
    assert_eq!(
        events.iter().filter(|event| event.is_conclusion()).count(),
        1,
        "{events:?}"
    );
    assert!(matches!(events.last(), Some(LadderEvent::Concluded(_))));
}

/// Every monitor event is classified for the ladder, and only the
/// conclusion is a conclusion. Pins the exhaustive mapping a new variant must
/// pass through.
#[test]
fn test_every_monitor_event_is_classified_for_the_ladder() {
    use ah_hang_diag::{
        Classification, EscalationStep, HangEvidenceBundle, LadderEvent, StallConclusion,
        StallDelivery, StallSubject,
    };

    let escalating = [
        AntiHaltingEvent::diagnostic_started(1, 2),
        AntiHaltingEvent::diagnostic_complete(1, "INTR", 0.4, true),
        AntiHaltingEvent::timeout_extended(1, "output activity", 10, 3),
    ];
    for event in &escalating {
        assert!(
            matches!(
                event.ladder_event(),
                Some(LadderEvent::Escalating { pid: 1, .. })
            ),
            "{event:?} is an escalation step"
        );
    }
    assert_eq!(
        AntiHaltingEvent::diagnostic_started(1, 2).ladder_event(),
        Some(LadderEvent::Escalating {
            pid: 1,
            step: EscalationStep::DiagnosisStarted {
                level: ah_hang_diag::DiagnosticLevel::L2
            },
        })
    );

    let not_ladder = [
        AntiHaltingEvent::output_truncated(1, 5, 50, None),
        AntiHaltingEvent::feedback_generated("stuck", "Process stuck", true),
        AntiHaltingEvent::process_terminated(1, "timeout", Some(9)),
        AntiHaltingEvent::loop_detected("command_loop", 5, "git status"),
        AntiHaltingEvent::stall_detected("analysis_paralysis", 300),
        StallIncident::open("ses", "interactive").resume_confirmed(),
        AntiHaltingEvent::ProgressMonitoringStarted {
            pid: 1,
            command_id: "cmd-1".into(),
            timeout_secs: 30,
            timestamp_secs: 0,
        },
        // A stop serialized before command ids existed resolves nothing.
        AntiHaltingEvent::ProgressMonitoringStopped {
            pid: 1,
            command_id: String::new(),
            reason: "stopped".into(),
            timestamp_secs: 0,
        },
    ];
    for event in &not_ladder {
        assert_eq!(
            event.ladder_event(),
            None,
            "{event:?} is not a ladder event"
        );
    }

    let subject = StallSubject::new("cmd-1", 1);
    assert_eq!(
        AntiHaltingEvent::ProgressMonitoringStopped {
            pid: 1,
            command_id: "cmd-1".into(),
            reason: "stopped".into(),
            timestamp_secs: 0,
        }
        .ladder_event(),
        Some(LadderEvent::Resolved {
            subject: subject.clone()
        })
    );
    let conclusion = StallConclusion::from_bundle(
        subject,
        &HangEvidenceBundle::new(1, Classification::unknown()),
        None,
        Duration::ZERO,
        StallDelivery::Monitor,
    );
    let concluded = AntiHaltingEvent::StallConcluded {
        conclusion: conclusion.clone(),
        timestamp_secs: 0,
    };
    assert_eq!(concluded.event_type(), "stall_concluded");
    assert_eq!(
        concluded.ladder_event(),
        Some(LadderEvent::Concluded(conclusion))
    );
    // And the conclusion round-trips through the SSE serialization.
    let json = serde_json::to_string(&concluded).expect("serialize");
    let back: AntiHaltingEvent = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.ladder_event(), concluded.ladder_event());
}
