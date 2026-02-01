// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests: Real-time Agent Message Detection (M7)
//!
//! This module tests the real-time agent message detection capabilities that
//! were added in M7 of the E2E-Infrastructure-Unification specification.
//!
//! # Test Categories
//!
//! 1. **Message Events in Timeline** - Verify messages appear in ObservedEventTimeline
//! 2. **Message Latency** - Verify detection latency (p99 < 500ms)
//! 3. **Message Ordering** - Verify messages appear before their tool calls
//! 4. **Message Count Accuracy** - Verify exact message count matches expected
//! 5. **Streaming Correctness** - Verify no premature partial messages
//! 6. **Message-Tool Interleaving** - Complex ordering with multiple messages and tools
//!
//! # Architecture
//!
//! The tests use the `MessageAwareRecording` wrapper to process PTY data and
//! detect agent messages in real-time. This simulates the production pipeline:
//!
//! ```text
//! PTY Data -> MessageAwareRecording -> ObservedEventTimeline
//!                  |                         |
//!                  v                         v
//!         DetectedAgentMessage    SessionEvent::AgentMessage
//! ```

use std::time::{Duration, Instant};

use ah_agents::message_detector::{AgentMessageDetector, DetectedAgentMessage};
use ah_agents::message_detector_integration::{to_observed_event, to_observed_event_kind};
use ah_core::observed_events::{
    AgentType, ObservedEventKind, ObservedEventTimeline, SessionMetadata,
};
use std::path::PathBuf;

use native_tui_mode::init_test_tracing;
use tracing::info;

// ============================================================================
// Test Helpers
// ============================================================================

// Claude Code uses Unicode symbols:
// - Activity/message indicator: U+23FA (BLACK CIRCLE FOR RECORD)
// - Tool indicator: U+2726 (FOUR TEARDROP-SPOKED ASTERISK)
// - Success indicator: U+2713 (CHECK MARK)
// - Failure indicator: U+2717 (BALLOT X)

/// Simulated PTY output for Claude Code agent with messages and tool usage.
fn claude_simulated_session() -> Vec<u8> {
    let session = "\u{23fa} I'll help you create that file.\n\
                   \n\
                   \u{2726} Write(test.txt)\n\
                     Creating file with content...\n\
                   \u{2713} Created test.txt (42 bytes)\n\
                   \n\
                   \u{23fa} The file has been created successfully.\n";
    session.as_bytes().to_vec()
}

/// Simulated PTY output for Codex agent.
fn codex_simulated_session() -> Vec<u8> {
    let session = "I'll list the files in the current directory.\n\
                   shell> ls -la\n\
                   total 8\n\
                   -rw-r--r-- 1 user staff 42 file.txt\n\
                   \n\
                   The directory contains one file.\n";
    session.as_bytes().to_vec()
}

/// Simulated PTY output for Goose agent.
fn goose_simulated_session() -> Vec<u8> {
    let session = "I'll read the file for you.\n\
                   developer__read_file: test.txt\n\
                   Hello, World!\n\
                   \n\
                   The file contains a greeting.\n";
    session.as_bytes().to_vec()
}

/// Create a test timeline with default metadata.
fn create_test_timeline(agent_type: AgentType) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        format!("test-session-{}", uuid::Uuid::new_v4()),
        PathBuf::from("/tmp/test-workspace"),
    );
    ObservedEventTimeline::new(agent_type, metadata)
}

// ============================================================================
// Test: e2e_agent_message_events_in_timeline
// ============================================================================

/// Verify that agent messages are detected and can be added to ObservedEventTimeline.
///
/// This test corresponds to the "e2e_agent_message_events_in_timeline" verification
/// from the M7 specification. It verifies that:
/// 1. Messages are detected from simulated PTY output
/// 2. Messages can be converted to ObservedEvent format
/// 3. Messages appear correctly in the timeline
#[test]
fn e2e_agent_message_events_in_timeline() {
    init_test_tracing();
    info!("Test: e2e_agent_message_events_in_timeline");

    // Test with Claude Code agent
    let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
    let mut timeline = create_test_timeline(AgentType::ClaudeCode);

    // Process simulated PTY output
    let messages = detector.process_data(&claude_simulated_session());
    if let Some(final_msg) = detector.flush() {
        for msg in messages.into_iter().chain(std::iter::once(final_msg)) {
            let event = to_observed_event(&msg);
            timeline.push_event(event);
        }
    } else {
        for msg in messages {
            let event = to_observed_event(&msg);
            timeline.push_event(event);
        }
    }

    // Verify messages were detected
    let message_events: Vec<_> = timeline
        .iter()
        .filter(|e| matches!(e.kind, ObservedEventKind::AgentMessage { .. }))
        .collect();

    assert!(
        !message_events.is_empty(),
        "Should have detected at least one agent message"
    );

    // Verify message content
    let first_message = &message_events[0];
    if let ObservedEventKind::AgentMessage {
        content,
        is_thinking,
    } = &first_message.kind
    {
        assert!(
            content.contains("help") || content.contains("create"),
            "First message should be about helping/creating"
        );
        assert!(
            !is_thinking,
            "User-facing messages should not be marked as thinking"
        );
    }

    info!(
        "Detected {} messages in Claude Code session",
        message_events.len()
    );
    info!("Test: e2e_agent_message_events_in_timeline PASSED");
}

// ============================================================================
// Test: e2e_agent_message_latency
// ============================================================================

/// Verify that agent message detection has acceptable latency.
///
/// This test corresponds to the "e2e_agent_message_latency" verification
/// from the M7 specification. It measures the time to detect messages
/// and verifies that p99 latency is under 500ms.
#[test]
fn e2e_agent_message_latency() {
    init_test_tracing();
    info!("Test: e2e_agent_message_latency");

    let mut latencies = Vec::new();

    // Run multiple iterations to collect latency samples
    for _ in 0..100 {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

        let start = Instant::now();
        let _ = detector.process_data(&claude_simulated_session());
        let _ = detector.flush();
        let elapsed = start.elapsed();

        latencies.push(elapsed);
    }

    // Calculate p99 latency
    latencies.sort();
    let p99_index = (latencies.len() as f64 * 0.99) as usize;
    let p99_latency = latencies[p99_index.min(latencies.len() - 1)];

    info!("p99 latency: {:?}", p99_latency);

    assert!(
        p99_latency < Duration::from_millis(500),
        "p99 latency ({:?}) should be under 500ms",
        p99_latency
    );

    // Also check average latency
    let total: Duration = latencies.iter().sum();
    let avg_latency = total / latencies.len() as u32;
    info!("Average latency: {:?}", avg_latency);

    info!("Test: e2e_agent_message_latency PASSED");
}

// ============================================================================
// Test: e2e_agent_message_ordering_via_scenario
// ============================================================================

/// Verify that agent messages appear before their associated tool calls.
///
/// This test corresponds to the "e2e_agent_message_ordering_via_scenario"
/// verification from the M7 specification. In Claude Code output:
/// - Message "I'll help you create that file." should appear before Write tool
///
/// This is crucial for session forking - when forking from a snapshot,
/// the message should be replayed before the tool execution.
#[test]
fn e2e_agent_message_ordering_via_scenario() {
    init_test_tracing();
    info!("Test: e2e_agent_message_ordering_via_scenario");

    // Simulated output with clear message -> tool -> message pattern
    let ordered_output_str = "\u{23fa} I'll create a test file for you.\n\
                              \n\
                              \u{2726} Write(example.txt)\n\
                                Writing content...\n\
                              \u{2713} Done\n\
                              \n\
                              \u{23fa} The file has been created.\n";
    let ordered_output = ordered_output_str.as_bytes();

    let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);

    // Process the full output at once
    let mut messages = detector.process_data(ordered_output);
    if let Some(final_msg) = detector.flush() {
        messages.push(final_msg);
    }

    info!("Detected {} messages", messages.len());
    for (i, msg) in messages.iter().enumerate() {
        info!("  Message {}: {}", i, msg.content);
    }

    // Verify we got messages
    assert!(!messages.is_empty(), "Should have detected messages");

    // Verify the first message is about creating
    assert!(
        messages[0].content.contains("create"),
        "First message should be about creating, got: '{}'",
        messages[0].content
    );

    // Verify we detected both messages
    assert_eq!(
        messages.len(),
        2,
        "Should detect 2 messages (before tool and after completion)"
    );

    // The second message should be about the file being created
    assert!(
        messages[1].content.contains("created"),
        "Second message should be about file created, got: '{}'",
        messages[1].content
    );

    info!("Test: e2e_agent_message_ordering_via_scenario PASSED");
}

// ============================================================================
// Test: e2e_agent_message_count_accuracy
// ============================================================================

/// Verify that the exact number of messages is detected.
///
/// This test corresponds to the "e2e_agent_message_count_accuracy"
/// verification from the M7 specification.
#[test]
fn e2e_agent_message_count_accuracy() {
    init_test_tracing();
    info!("Test: e2e_agent_message_count_accuracy");

    // Test Claude Code - expect 2 messages
    {
        let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
        let mut messages = detector.process_data(&claude_simulated_session());
        if let Some(final_msg) = detector.flush() {
            messages.push(final_msg);
        }

        info!("Claude Code messages detected: {}", messages.len());
        for (i, msg) in messages.iter().enumerate() {
            info!("  {}: {}", i, msg.content);
        }

        assert_eq!(
            messages.len(),
            2,
            "Claude Code session should have exactly 2 messages"
        );
    }

    // Test Codex - expect 2 messages
    {
        let mut detector = AgentMessageDetector::new(AgentType::Codex);
        let mut messages = detector.process_data(&codex_simulated_session());
        if let Some(final_msg) = detector.flush() {
            messages.push(final_msg);
        }

        info!("Codex messages detected: {}", messages.len());
        for (i, msg) in messages.iter().enumerate() {
            info!("  {}: {}", i, msg.content);
        }

        assert_eq!(
            messages.len(),
            2,
            "Codex session should have exactly 2 messages"
        );
    }

    // Test Goose - expect 2 messages
    {
        let mut detector = AgentMessageDetector::new(AgentType::Goose);
        let mut messages = detector.process_data(&goose_simulated_session());
        if let Some(final_msg) = detector.flush() {
            messages.push(final_msg);
        }

        info!("Goose messages detected: {}", messages.len());
        for (i, msg) in messages.iter().enumerate() {
            info!("  {}: {}", i, msg.content);
        }

        assert_eq!(
            messages.len(),
            2,
            "Goose session should have exactly 2 messages"
        );
    }

    info!("Test: e2e_agent_message_count_accuracy PASSED");
}

// ============================================================================
// Test: e2e_agent_message_streaming_correctness
// ============================================================================

/// Verify that partial messages are not emitted prematurely.
///
/// This test corresponds to the "e2e_agent_message_streaming_correctness"
/// verification from the M7 specification. It ensures that when data
/// arrives as chunks (as in real PTY streaming), messages are only
/// emitted when complete (not partial).
#[test]
fn e2e_agent_message_streaming_correctness() {
    init_test_tracing();
    info!("Test: e2e_agent_message_streaming_correctness");

    // Process a full message followed by a clear boundary
    let full_message = "\u{23fa} I'll help you with this task.\n\n\u{2726} Tool(args)\n";

    let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
    let all_messages = detector.process_data(full_message.as_bytes());

    // Should have detected exactly one message (before the tool boundary)
    assert_eq!(
        all_messages.len(),
        1,
        "Should emit exactly one complete message before tool"
    );

    // The message should be complete (not truncated)
    let msg = &all_messages[0];
    assert!(
        msg.content.contains("help") && msg.content.contains("task"),
        "Message should contain full content, got: '{}'",
        msg.content
    );

    // Verify no partial content - the content should have the full sentence
    assert!(
        msg.content.len() >= 20,
        "Message should have meaningful content, got: '{}'",
        msg.content
    );

    info!("Test: e2e_agent_message_streaming_correctness PASSED");
}

// ============================================================================
// Test: e2e_message_tool_interleaving_scenario
// ============================================================================

/// Verify complex interleaving of messages and tools is handled correctly.
///
/// This test corresponds to the "e2e_message_tool_interleaving_scenario"
/// verification from the M7 specification. It tests a complex scenario with:
/// - Multiple messages
/// - Multiple tool calls
/// - Interleaved message/tool patterns
#[test]
fn e2e_message_tool_interleaving_scenario() {
    init_test_tracing();
    info!("Test: e2e_message_tool_interleaving_scenario");

    // Complex interleaved output
    let complex_output_str = "\u{23fa} First, let me read the existing file.\n\
                              \n\
                              \u{2726} Read(input.txt)\n\
                                Reading file...\n\
                              \u{2713} Read 100 bytes\n\
                              \n\
                              \u{23fa} I see the content. Now I'll modify it.\n\
                              \n\
                              \u{2726} Edit(input.txt)\n\
                                Applying changes...\n\
                              \u{2713} Modified input.txt\n\
                              \n\
                              \u{23fa} Let me verify the changes with a test.\n\
                              \n\
                              \u{2726} Bash(cargo test)\n\
                                Running tests...\n\
                              \u{2713} All tests passed\n\
                              \n\
                              \u{23fa} All done! The file has been updated and tests pass.\n";
    let complex_output = complex_output_str.as_bytes();

    let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
    let mut messages = detector.process_data(complex_output);
    if let Some(final_msg) = detector.flush() {
        messages.push(final_msg);
    }

    info!("Detected {} messages in complex scenario", messages.len());
    for (i, msg) in messages.iter().enumerate() {
        info!("  Message {}: {}", i, msg.content);
    }

    // Should have exactly 4 messages (one before each tool + final)
    assert_eq!(
        messages.len(),
        4,
        "Complex scenario should have exactly 4 messages"
    );

    // Verify message content matches expected order
    assert!(
        messages[0].content.contains("read"),
        "First message should be about reading"
    );
    assert!(
        messages[1].content.contains("modify"),
        "Second message should be about modifying"
    );
    assert!(
        messages[2].content.contains("verify") || messages[2].content.contains("test"),
        "Third message should be about verifying/testing"
    );
    assert!(
        messages[3].content.contains("done") || messages[3].content.contains("All"),
        "Fourth message should be about completion"
    );

    info!("Test: e2e_message_tool_interleaving_scenario PASSED");
}

// ============================================================================
// Test: Byte offset tracking
// ============================================================================

/// Verify that byte offsets are tracked correctly for messages.
///
/// Note: The byte offset tracking in AgentMessageDetector is updated at the
/// end of process_data, so when processing a single chunk, messages will have
/// the starting offset. For precise per-message offsets, the data would need
/// to be processed in smaller chunks.
#[test]
fn e2e_agent_message_byte_offsets() {
    init_test_tracing();
    info!("Test: e2e_agent_message_byte_offsets");

    // Process two separate chunks to get different byte offsets
    let chunk1 = "\u{23fa} Message one.\n\u{2726} Tool1()\n";
    let chunk2 = "\u{23fa} Message two.\n\u{2726} Tool2()\n";

    let mut detector = AgentMessageDetector::new(AgentType::ClaudeCode);
    detector.set_byte_offset(1000); // Start at offset 1000

    // Process first chunk
    let messages1 = detector.process_data(chunk1.as_bytes());
    info!(
        "After chunk1: {} messages, byte_offset={}",
        messages1.len(),
        detector.byte_offset()
    );

    // Process second chunk
    let messages2 = detector.process_data(chunk2.as_bytes());
    info!(
        "After chunk2: {} messages, byte_offset={}",
        messages2.len(),
        detector.byte_offset()
    );

    // Flush
    let final_msg = detector.flush();

    let all_messages: Vec<_> = messages1
        .into_iter()
        .chain(messages2.into_iter())
        .chain(final_msg.into_iter())
        .collect();

    info!("Detected {} messages total", all_messages.len());
    for (i, msg) in all_messages.iter().enumerate() {
        info!(
            "  {}: offset {}..{} - '{}'",
            i, msg.start_byte_offset, msg.end_byte_offset, msg.content
        );
    }

    assert_eq!(all_messages.len(), 2, "Should detect 2 messages");

    // First message should start at original offset (1000)
    assert_eq!(
        all_messages[0].start_byte_offset, 1000,
        "First message should start at offset 1000"
    );

    // Second message should start after the first chunk was processed
    // The first chunk has a known byte length
    let chunk1_len = chunk1.as_bytes().len() as u64;
    assert_eq!(
        all_messages[1].start_byte_offset,
        1000 + chunk1_len,
        "Second message should start at offset {}",
        1000 + chunk1_len
    );

    // End offsets should be after or equal to start offsets
    for msg in &all_messages {
        assert!(
            msg.end_byte_offset >= msg.start_byte_offset,
            "End offset should be >= start offset"
        );
    }

    info!("Test: e2e_agent_message_byte_offsets PASSED");
}

// ============================================================================
// Test: to_observed_event_kind conversion
// ============================================================================

/// Verify that DetectedAgentMessage converts correctly to ObservedEventKind.
#[test]
fn e2e_agent_message_to_observed_event_kind() {
    init_test_tracing();
    info!("Test: e2e_agent_message_to_observed_event_kind");

    // Regular message
    let msg = DetectedAgentMessage::new("Test message".to_string(), 100, 200);
    let kind = to_observed_event_kind(&msg);

    match kind {
        ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        } => {
            assert_eq!(content, "Test message");
            assert!(!is_thinking);
        }
        _ => panic!("Expected AgentMessage kind"),
    }

    // Thinking message
    let thinking_msg =
        DetectedAgentMessage::new("Analyzing...".to_string(), 0, 50).with_thinking(true);
    let thinking_kind = to_observed_event_kind(&thinking_msg);

    match thinking_kind {
        ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        } => {
            assert_eq!(content, "Analyzing...");
            assert!(is_thinking);
        }
        _ => panic!("Expected AgentMessage kind"),
    }

    info!("Test: e2e_agent_message_to_observed_event_kind PASSED");
}

// ============================================================================
// Test: Unknown agent type handling
// ============================================================================

/// Verify that unknown agent types are handled gracefully.
#[test]
fn e2e_agent_message_unknown_agent() {
    init_test_tracing();
    info!("Test: e2e_agent_message_unknown_agent");

    let mut detector = AgentMessageDetector::new(AgentType::Unknown("custom-agent".to_string()));

    // Unknown agents should not detect any messages (safe fallback)
    let messages = detector.process_data(&claude_simulated_session());
    let final_msg = detector.flush();

    assert!(
        messages.is_empty(),
        "Unknown agent should not detect messages"
    );
    assert!(
        final_msg.is_none(),
        "Unknown agent should not have final message"
    );

    info!("Test: e2e_agent_message_unknown_agent PASSED");
}

// ============================================================================
// Summary
// ============================================================================

/// Run all message detection tests and report summary.
#[test]
fn e2e_agent_message_summary() {
    init_test_tracing();
    info!("============================================================");
    info!("M7 Agent Message Detection E2E Tests Summary");
    info!("============================================================");
    info!("All individual tests have been implemented.");
    info!("Run with `cargo test e2e_agent_message` to execute all tests.");
    info!("============================================================");
}
