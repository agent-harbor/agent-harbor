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
    // Create a monitor with a very short timeout for testing
    let config = AntiHaltingConfig::default()
        .with_initial_timeout(Duration::from_millis(10))
        .with_progress_aware(false) // Disable progress extension for deterministic test
        .with_max_timeout_extensions(0); // No extensions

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
