// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use agent_client_protocol::{
    ContentBlock, PromptResponse, SessionId, SessionNotification, SessionUpdate, StopReason,
    TextContent,
};
use ah_acp_bridge::{AcpMessage, acp_message_to_session_events, task_event_to_notification};
use ah_core::task_manager::{OutputStats, PipelineSegmentStatus, SessionEvent};
use ah_domain_types::TaskState;
use ah_domain_types::task::LogLevel;
use chrono::Utc;
use std::path::PathBuf;

/// Verifies that AgentThoughtChunk translates to Thought SessionEvent.
#[test]
fn test_translate_thought_chunk() {
    let notification = SessionNotification {
        session_id: SessionId("sess-123".into()),
        update: SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::Text(TextContent {
                text: "Analyzing the problem...".to_string(),
                annotations: None,
                meta: None,
            }),
        },
        meta: None,
    };

    let msg = AcpMessage::SessionUpdate(notification);
    let events = acp_message_to_session_events(&msg);

    assert_eq!(events.len(), 2);
    match &events[0] {
        SessionEvent::Status { status, .. } => {
            assert_eq!(status, &TaskState::Running);
        }
        _ => panic!("Expected Status event, got {:?}", events[0]),
    }
    match &events[1] {
        SessionEvent::Thought {
            thought, reasoning, ..
        } => {
            assert_eq!(thought, "Analyzing the problem...");
            assert_eq!(reasoning, &None);
        }
        _ => panic!("Expected Thought event, got {:?}", events[1]),
    }
}

/// Verifies that AgentMessageChunk translates to Log SessionEvent.
#[test]
fn test_translate_message_chunk() {
    let notification = SessionNotification {
        session_id: SessionId("sess-123".into()),
        update: SessionUpdate::AgentMessageChunk {
            content: ContentBlock::Text(TextContent {
                text: "Processing your request...".to_string(),
                annotations: None,
                meta: None,
            }),
        },
        meta: None,
    };

    let msg = AcpMessage::SessionUpdate(notification);
    let events = acp_message_to_session_events(&msg);

    assert_eq!(events.len(), 2);
    match &events[0] {
        SessionEvent::Status { status, .. } => {
            assert_eq!(status, &TaskState::Running);
        }
        _ => panic!("Expected Status event, got {:?}", events[0]),
    }
    match &events[1] {
        SessionEvent::Log { level, message, .. } => {
            assert_eq!(level, &LogLevel::Info);
            assert_eq!(message, "Processing your request...");
        }
        _ => panic!("Expected Log event, got {:?}", events[1]),
    }
}

/// Verifies that PromptResponse maps EndTurn to Paused (idle-repromptable).
/// `Paused` allows the TUI to transition back to `Running` on reprompt,
/// since `Completed` is a sticky final state that blocks subsequent transitions.
#[test]
fn test_translate_prompt_response_marks_paused() {
    let msg = AcpMessage::PromptResponse {
        id: serde_json::json!(3),
        response: PromptResponse {
            stop_reason: StopReason::EndTurn,
            meta: None,
        },
    };

    let events = acp_message_to_session_events(&msg);

    assert_eq!(events.len(), 1);
    match &events[0] {
        SessionEvent::Status { status, .. } => {
            assert_eq!(status, &TaskState::Paused);
        }
        _ => panic!("Expected Status event, got {:?}", events[0]),
    }
}

/// Verifies that cancelled PromptResponse maps to cancelled task state.
#[test]
fn test_translate_prompt_response_cancelled_maps_to_cancelled() {
    let msg = AcpMessage::PromptResponse {
        id: serde_json::json!(4),
        response: PromptResponse {
            stop_reason: StopReason::Cancelled,
            meta: None,
        },
    };

    let events = acp_message_to_session_events(&msg);

    assert_eq!(events.len(), 1);
    match &events[0] {
        SessionEvent::Status { status, .. } => {
            assert_eq!(status, &TaskState::Cancelled);
        }
        _ => panic!("Expected Status event, got {:?}", events[0]),
    }
}

/// Verifies that SandboxCommandStarted produces notification with all metadata.
#[test]
fn test_sandbox_command_started_translation() {
    // Test that SandboxCommandStarted events are correctly translated to SessionNotifications
    let event = SessionEvent::SandboxCommandStarted {
        execution_id: "exec-1".to_string(),
        command: "ls -la".to_string(),
        cwd: Some(PathBuf::from("/tmp")),
        session_socket_path: Some(PathBuf::from("/tmp/socket")),
        shell_pid: Some(1234), // Shell PID for correlation testing
        ts: Utc::now(),
    };

    let notification = task_event_to_notification("session-1", &event);

    // Verify the notification structure
    assert_eq!(notification.session_id.0.as_ref(), "session-1");

    // Verify the update is an AgentMessageChunk
    match &notification.update {
        SessionUpdate::AgentMessageChunk { content } => match content {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("[sandbox] Starting: ls -la"));
            }
            _ => panic!("Expected text content block"),
        },
        _ => panic!("Expected AgentMessageChunk, got: {:?}", notification.update),
    }

    // Verify the metadata contains all necessary fields
    let meta = notification.meta.expect("Meta should be present");
    assert_eq!(
        meta.get("type").and_then(|v| v.as_str()),
        Some("sandbox_command_started")
    );
    assert_eq!(
        meta.get("executionId").and_then(|v| v.as_str()),
        Some("exec-1")
    );
    assert_eq!(meta.get("command").and_then(|v| v.as_str()), Some("ls -la"));
    assert_eq!(meta.get("cwd").and_then(|v| v.as_str()), Some("/tmp"));
    assert_eq!(
        meta.get("sessionSocketPath").and_then(|v| v.as_str()),
        Some("/tmp/socket")
    );
    assert!(meta.get("timestamp").is_some());
}

/// Verifies that SandboxCommandStarted handles missing optional fields.
#[test]
fn test_sandbox_command_started_without_optional_fields() {
    // Test that SandboxCommandStarted works without optional fields
    let event = SessionEvent::SandboxCommandStarted {
        execution_id: "exec-2".to_string(),
        command: "pwd".to_string(),
        cwd: None,
        session_socket_path: None,
        shell_pid: None, // No shell PID for this test case
        ts: Utc::now(),
    };

    let notification = task_event_to_notification("session-2", &event);

    let meta = notification.meta.expect("Meta should be present");
    assert_eq!(
        meta.get("type").and_then(|v| v.as_str()),
        Some("sandbox_command_started")
    );
    assert_eq!(
        meta.get("executionId").and_then(|v| v.as_str()),
        Some("exec-2")
    );
    assert_eq!(meta.get("command").and_then(|v| v.as_str()), Some("pwd"));
    // Optional fields should be null in JSON when None
    assert!(meta.get("cwd").and_then(|v| v.as_str()).is_none());
    assert!(meta.get("sessionSocketPath").and_then(|v| v.as_str()).is_none());
}

/// Verifies that SandboxCommandCompleted includes exit code and stats.
#[test]
fn test_sandbox_command_completed_translation() {
    // Test that SandboxCommandCompleted events are correctly translated
    let event = SessionEvent::SandboxCommandCompleted {
        execution_id: "exec-1".to_string(),
        exit_code: Some(0),
        signal: None,
        stats: OutputStats {
            stdout_bytes: 1024,
            stderr_bytes: 128,
            total_lines: 42,
            estimated_tokens: Some(256),
        },
        pipeline_status: Some(vec![
            PipelineSegmentStatus {
                command: "cat file.txt".to_string(),
                exit_code: Some(0),
                output_bytes: 512,
            },
            PipelineSegmentStatus {
                command: "grep pattern".to_string(),
                exit_code: Some(0),
                output_bytes: 256,
            },
        ]),
        ts: Utc::now(),
    };

    let notification = task_event_to_notification("session-1", &event);

    // Verify the notification structure
    assert_eq!(notification.session_id.0.as_ref(), "session-1");

    // Verify the update is an AgentMessageChunk
    match &notification.update {
        SessionUpdate::AgentMessageChunk { content } => match content {
            ContentBlock::Text(text) => {
                assert!(text.text.contains("[sandbox] Completed: exec-1"));
                assert!(text.text.contains("exit: Some(0)"));
            }
            _ => panic!("Expected text content block"),
        },
        _ => panic!("Expected AgentMessageChunk, got: {:?}", notification.update),
    }

    // Verify the metadata contains all necessary fields
    let meta = notification.meta.expect("Meta should be present");
    assert_eq!(
        meta.get("type").and_then(|v| v.as_str()),
        Some("sandbox_command_completed")
    );
    assert_eq!(
        meta.get("executionId").and_then(|v| v.as_str()),
        Some("exec-1")
    );
    assert_eq!(meta.get("exitCode").and_then(|v| v.as_u64()), Some(0));
    // Signal should be null in JSON when None
    assert!(meta.get("signal").and_then(|v| v.as_i64()).is_none());

    // Verify stats
    let stats = meta.get("stats").expect("Stats should be present");
    assert_eq!(
        stats.get("stdoutBytes").and_then(|v| v.as_u64()),
        Some(1024)
    );
    assert_eq!(stats.get("stderrBytes").and_then(|v| v.as_u64()), Some(128));
    assert_eq!(stats.get("totalLines").and_then(|v| v.as_u64()), Some(42));
    assert_eq!(
        stats.get("estimatedTokens").and_then(|v| v.as_u64()),
        Some(256)
    );

    // Verify pipeline status
    let pipeline = meta
        .get("pipelineStatus")
        .and_then(|v| v.as_array())
        .expect("Pipeline status should be present");
    assert_eq!(pipeline.len(), 2);
    assert_eq!(
        pipeline[0].get("command").and_then(|v| v.as_str()),
        Some("cat file.txt")
    );
    assert_eq!(
        pipeline[0].get("exitCode").and_then(|v| v.as_u64()),
        Some(0)
    );
    assert_eq!(
        pipeline[0].get("outputBytes").and_then(|v| v.as_u64()),
        Some(512)
    );
}

/// Verifies that SandboxCommandCompleted handles signal termination.
#[test]
fn test_sandbox_command_completed_with_signal() {
    // Test that SandboxCommandCompleted handles signal termination
    let event = SessionEvent::SandboxCommandCompleted {
        execution_id: "exec-3".to_string(),
        exit_code: None,
        signal: Some(9), // SIGKILL
        stats: OutputStats {
            stdout_bytes: 0,
            stderr_bytes: 0,
            total_lines: 0,
            estimated_tokens: None,
        },
        pipeline_status: None,
        ts: Utc::now(),
    };

    let notification = task_event_to_notification("session-3", &event);

    let meta = notification.meta.expect("Meta should be present");
    assert_eq!(
        meta.get("type").and_then(|v| v.as_str()),
        Some("sandbox_command_completed")
    );
    assert_eq!(
        meta.get("executionId").and_then(|v| v.as_str()),
        Some("exec-3")
    );
    // Exit code should be null in JSON when None
    assert!(meta.get("exitCode").and_then(|v| v.as_u64()).is_none());
    assert_eq!(meta.get("signal").and_then(|v| v.as_i64()), Some(9));
    // Pipeline status should be null in JSON when None
    assert!(meta.get("pipelineStatus").and_then(|v| v.as_array()).is_none());
}
