// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Footer context percentage and user instructions optimistic state integration tests (S11 and S12).
//!
//! This module implements integration tests for:
//! - S11: Context percentage color thresholds
//! - S12: User instructions optimistic state
//!
//! # S11: Context Percentage Color Thresholds
//!
//! Tests that the footer context percentage indicator uses appropriate colors
//! based on the usage level:
//! - <80%: Normal text color
//! - 80-94%: Warning color (yellow/orange)
//! - >=95%: Error color (red)
//!
//! # S12: User Instructions Optimistic State
//!
//! Tests the optimistic UI pattern for user instructions:
//! - Before server ack: User card shows spinner in lower-right corner
//! - Before server ack: Action bar shows STOP button, hides GO/OPTIONS
//! - After server ack: Spinner disappears from user card
//!
//! See `specs/Public/Agent-Activity-TUI-Tests.status.org` for full specification.

use agent_activity_integration::harness::ScreenshotTestHarness;
use ah_core::SessionEvent;
use ah_domain_types::task::ToolStatus;
use ah_tui::view_model::agent_session_model::FocusArea;
use ah_tui::view_model::task_execution::{AgentActivityRow, InputType};
use chrono::Utc;

// ============================================================================
// Test Helper Functions
// ============================================================================

/// Creates a Thought session event.
fn thought_event(thought: &str) -> SessionEvent {
    SessionEvent::Thought {
        thought: thought.into(),
        reasoning: None,
        ts: Utc::now(),
    }
}

/// Creates a FileRead session event for generating timeline content.
fn file_read_event(file_path: &str, index: usize) -> SessionEvent {
    SessionEvent::ToolUse {
        tool_name: format!("Read {}", file_path),
        tool_execution_id: format!("read-{}", index),
        tool_args: serde_json::json!({
            "file_path": file_path,
            "offset": 0,
            "limit": 100
        }),
        status: ToolStatus::Completed,
        ts: Utc::now(),
    }
}

/// Creates a UserInput session event.
fn user_input_event(content: &str) -> SessionEvent {
    SessionEvent::UserInput {
        author: "You".into(),
        content: content.into(),
        ts: Utc::now(),
    }
}

/// Creates a ToolUse session event with Started status (running).
fn tool_started_event(tool_name: &str, execution_id: &str) -> SessionEvent {
    SessionEvent::ToolUse {
        tool_name: tool_name.into(),
        tool_execution_id: execution_id.into(),
        tool_args: serde_json::json!({}),
        status: ToolStatus::Started,
        ts: Utc::now(),
    }
}

/// Creates a ToolResult session event with Completed status.
fn tool_completed_event(tool_name: &str, execution_id: &str) -> SessionEvent {
    SessionEvent::ToolResult {
        tool_name: tool_name.into(),
        tool_execution_id: execution_id.into(),
        tool_output: "Completed successfully".into(),
        status: ToolStatus::Completed,
        ts: Utc::now(),
    }
}

// ============================================================================
// S11: Context Percentage Color Thresholds
// ============================================================================
//
// Setup: Simulate sessions at different context usage levels: 45%, 82%, 96%
//
// Visual assertions:
// - 45%: Footer shows "45%" in normal text color
// - 82%: Footer shows "82%" in warning color (yellow/orange)
// - 96%: Footer shows "96%" in error color (red)

/// S11: Context percentage at 45% displays in normal color.
///
/// PRD Requirement: Context percentage colors
///
/// When context usage is below 80%, the percentage should be displayed
/// using the normal text color.
#[test]
fn test_s11_context_percentage_45_normal_color() {
    let mut harness = ScreenshotTestHarness::new("s11_context_45").with_viewport_rows(6);

    // Add some activity to make the view more realistic
    for i in 0..3 {
        let event = file_read_event(&format!("src/module_{}.rs", i), i);
        harness.inject_event(&event);
    }

    // Set context percentage to 45% (normal range: <80%)
    harness.vm().set_context_percent(45);

    // Verify the context percentage is set correctly
    assert_eq!(
        harness.vm_ref().context_percent(),
        45,
        "Context percent should be 45%"
    );

    // Capture screenshot at all resolutions
    // The footer should show "Context: 45%" in normal text color
    harness.assert_snapshot("context_45_normal");
}

/// S11: Context percentage at 82% displays in warning color.
///
/// PRD Requirement: Context percentage colors
///
/// When context usage is between 80-94%, the percentage should be displayed
/// using the warning color (yellow/orange).
#[test]
fn test_s11_context_percentage_82_warning_color() {
    let mut harness = ScreenshotTestHarness::new("s11_context_82").with_viewport_rows(6);

    // Add some activity to make the view more realistic
    for i in 0..3 {
        let event = thought_event(&format!("Analyzing code pattern {} in the project", i + 1));
        harness.inject_event(&event);
    }

    // Set context percentage to 82% (warning range: 80-94%)
    harness.vm().set_context_percent(82);

    // Verify the context percentage is set correctly
    assert_eq!(
        harness.vm_ref().context_percent(),
        82,
        "Context percent should be 82%"
    );

    // Capture screenshot at all resolutions
    // The footer should show "Context: 82%" in warning color
    harness.assert_snapshot("context_82_warning");
}

/// S11: Context percentage at 96% displays in error color.
///
/// PRD Requirement: Context percentage colors
///
/// When context usage is 95% or above, the percentage should be displayed
/// using the error color (red) to indicate critical usage.
#[test]
fn test_s11_context_percentage_96_error_color() {
    let mut harness = ScreenshotTestHarness::new("s11_context_96").with_viewport_rows(6);

    // Add some activity to make the view more realistic
    for i in 0..5 {
        let event = file_read_event(&format!("tests/integration/test_{}.rs", i), i);
        harness.inject_event(&event);
    }

    // Set context percentage to 96% (error range: >=95%)
    harness.vm().set_context_percent(96);

    // Verify the context percentage is set correctly
    assert_eq!(
        harness.vm_ref().context_percent(),
        96,
        "Context percent should be 96%"
    );

    // Capture screenshot at all resolutions
    // The footer should show "Context: 96%" in error color
    harness.assert_snapshot("context_96_error");
}

/// S11: Context percentage at boundary values (79%, 80%, 94%, 95%).
///
/// Tests the exact boundary values where color transitions occur:
/// - 79%: Should be normal (last value before warning)
/// - 80%: Should be warning (first warning value)
/// - 94%: Should be warning (last warning value)
/// - 95%: Should be error (first error value)
#[test]
fn test_s11_context_percentage_boundary_values() {
    // Test 79% (last normal value)
    let mut harness = ScreenshotTestHarness::new("s11_boundary_79").with_viewport_rows(4);
    harness.inject_event(&thought_event("Processing request..."));
    harness.vm().set_context_percent(79);
    harness.assert_snapshot("context_79_normal_boundary");

    // Test 80% (first warning value)
    let mut harness = ScreenshotTestHarness::new("s11_boundary_80").with_viewport_rows(4);
    harness.inject_event(&thought_event("Processing request..."));
    harness.vm().set_context_percent(80);
    harness.assert_snapshot("context_80_warning_boundary");

    // Test 94% (last warning value)
    let mut harness = ScreenshotTestHarness::new("s11_boundary_94").with_viewport_rows(4);
    harness.inject_event(&thought_event("Processing request..."));
    harness.vm().set_context_percent(94);
    harness.assert_snapshot("context_94_warning_boundary");

    // Test 95% (first error value)
    let mut harness = ScreenshotTestHarness::new("s11_boundary_95").with_viewport_rows(4);
    harness.inject_event(&thought_event("Processing request..."));
    harness.vm().set_context_percent(95);
    harness.assert_snapshot("context_95_error_boundary");
}

/// S11: Context percentage at extreme values (0% and 100%).
///
/// Tests that edge cases are handled correctly:
/// - 0%: Should be normal color
/// - 100%: Should be error color
#[test]
fn test_s11_context_percentage_extreme_values() {
    // Test 0% (minimum value)
    let mut harness = ScreenshotTestHarness::new("s11_extreme_0").with_viewport_rows(4);
    harness.inject_event(&thought_event("Starting new session..."));
    harness.vm().set_context_percent(0);
    assert_eq!(harness.vm_ref().context_percent(), 0);
    harness.assert_snapshot("context_0_normal_extreme");

    // Test 100% (maximum value)
    let mut harness = ScreenshotTestHarness::new("s11_extreme_100").with_viewport_rows(4);
    harness.inject_event(&thought_event("Context window full..."));
    harness.vm().set_context_percent(100);
    assert_eq!(harness.vm_ref().context_percent(), 100);
    harness.assert_snapshot("context_100_error_extreme");
}

/// S11: Context percentage comparison across all three states.
///
/// Captures all three color states in a single test for easy visual comparison.
#[test]
fn test_s11_context_percentage_all_states_comparison() {
    let events = vec![
        thought_event("Analyzing the codebase"),
        file_read_event("src/main.rs", 0),
        thought_event("Found relevant patterns"),
    ];

    // Normal state (45%)
    let mut harness = ScreenshotTestHarness::new("s11_comparison_normal").with_viewport_rows(6);
    harness.inject_events(&events);
    harness.vm().set_context_percent(45);
    harness.assert_snapshot("comparison_normal_45");

    // Warning state (82%)
    let mut harness = ScreenshotTestHarness::new("s11_comparison_warning").with_viewport_rows(6);
    harness.inject_events(&events);
    harness.vm().set_context_percent(82);
    harness.assert_snapshot("comparison_warning_82");

    // Error state (96%)
    let mut harness = ScreenshotTestHarness::new("s11_comparison_error").with_viewport_rows(6);
    harness.inject_events(&events);
    harness.vm().set_context_percent(96);
    harness.assert_snapshot("comparison_error_96");
}

// ============================================================================
// S12: User Instructions Optimistic State
// ============================================================================
//
// Setup:
// - Submit user instructions
// - Capture screenshot immediately (before server ack)
// - Wait for server acknowledgment
// - Capture screenshot after confirmation
//
// Visual assertions:
// - Before ack: User card shows spinner in lower-right corner
// - Before ack: Action bar shows STOP button, hides GO/OPTIONS
// - After ack: Spinner disappears from user card

/// S12: Unconfirmed user input shows spinner indicator.
///
/// PRD Requirement: User Instructions optimistic state
///
/// When user submits instructions (optimistic update), the user input card
/// should display a spinner indicator to show the submission is pending
/// server confirmation.
#[test]
fn test_s12_unconfirmed_user_input_shows_spinner() {
    let mut harness = ScreenshotTestHarness::new("s12_unconfirmed_spinner").with_viewport_rows(6);

    // Add an unconfirmed user input (optimistic update - before server ack)
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Help me fix the authentication bug in the login module".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Verify the row was added and is unconfirmed
    assert_eq!(
        harness.vm_ref().activity().len(),
        1,
        "Should have 1 activity row"
    );

    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = harness.vm_ref().activity().last()
    {
        assert!(
            !confirmed,
            "User input should be unconfirmed (optimistic state)"
        );
    } else {
        panic!("Last row should be UserInput");
    }

    // Capture screenshot showing spinner in lower-right corner of user card
    // The spinner indicates the submission is pending server confirmation
    harness.assert_snapshot("unconfirmed_with_spinner");
}

/// S12: Confirmed user input has no spinner.
///
/// PRD Requirement: User Instructions optimistic state
///
/// After the server acknowledges the user input, the spinner should
/// disappear from the user card.
#[test]
fn test_s12_confirmed_user_input_no_spinner() {
    let mut harness = ScreenshotTestHarness::new("s12_confirmed_no_spinner").with_viewport_rows(6);

    // Add an unconfirmed user input first
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Run the test suite and fix any failures".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Simulate server acknowledgment by injecting the UserInput event
    // This should mark the unconfirmed row as confirmed
    let server_ack = user_input_event("Run the test suite and fix any failures");
    harness.inject_event(&server_ack);

    // Verify the row is now confirmed (no duplicate created)
    assert_eq!(
        harness.vm_ref().activity().len(),
        1,
        "Should still have 1 row (no duplicate)"
    );

    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = harness.vm_ref().activity().last()
    {
        assert!(
            *confirmed,
            "User input should be confirmed after server ack"
        );
    } else {
        panic!("Last row should be UserInput");
    }

    // Capture screenshot showing user card without spinner
    harness.assert_snapshot("confirmed_no_spinner");
}

/// S12: Full optimistic submission lifecycle.
///
/// Tests the complete user instruction submission workflow:
/// 1. Pre-submit: GO/OPTIONS visible
/// 2. Submit: Unconfirmed row created with spinner
/// 3. Server ack: Row confirmed, spinner removed
///
/// This test captures screenshots at each stage for visual regression.
#[test]
fn test_s12_optimistic_submission_lifecycle() {
    let mut harness = ScreenshotTestHarness::new("s12_optimistic_lifecycle").with_viewport_rows(8);

    // Phase 1: Initial state (no submissions yet)
    // Focus on Instructions area where user would type
    harness.vm().set_focus_area(FocusArea::Instructions);
    harness.assert_snapshot("phase1_initial_state");

    // Phase 2: User submits instructions (optimistic update)
    // Create unconfirmed row - this simulates what happens immediately after
    // the user presses Enter/Go, before the server responds
    let instruction_content = "Implement the new feature for user authentication";
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: instruction_content.into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Verify unconfirmed state
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = harness.vm_ref().activity().last()
    {
        assert!(!confirmed, "Phase 2: Row should be unconfirmed");
    }

    harness.assert_snapshot("phase2_unconfirmed_with_spinner");

    // Phase 3: Server acknowledges the submission
    let server_ack = user_input_event(instruction_content);
    harness.inject_event(&server_ack);

    // Verify confirmed state
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = harness.vm_ref().activity().last()
    {
        assert!(*confirmed, "Phase 3: Row should be confirmed");
    }

    harness.assert_snapshot("phase3_confirmed_no_spinner");
}

/// S12: Multiple sequential submissions with optimistic updates.
///
/// Tests that multiple user inputs can be submitted in sequence,
/// each following the optimistic update pattern correctly.
#[test]
fn test_s12_multiple_optimistic_submissions() {
    let mut harness = ScreenshotTestHarness::new("s12_multiple_submissions").with_viewport_rows(10);

    // First submission: unconfirmed
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "First instruction: analyze the code".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    harness.assert_snapshot("first_submission_unconfirmed");

    // First submission: confirmed by server
    harness.inject_event(&user_input_event("First instruction: analyze the code"));

    // Agent response
    harness.inject_event(&thought_event(
        "I'll analyze the codebase to understand the structure.",
    ));

    harness.assert_snapshot("first_confirmed_with_response");

    // Second submission: unconfirmed
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Second instruction: fix the bug".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    harness.assert_snapshot("second_submission_unconfirmed");

    // Second submission: confirmed by server
    harness.inject_event(&user_input_event("Second instruction: fix the bug"));

    // Verify both user inputs are confirmed
    let confirmed_count = harness
        .vm_ref()
        .activity()
        .iter()
        .filter(|row| {
            matches!(
                row,
                AgentActivityRow::UserInput {
                    confirmed: true,
                    ..
                }
            )
        })
        .count();

    assert_eq!(confirmed_count, 2, "Both user inputs should be confirmed");

    harness.assert_snapshot("both_confirmed");
}

/// S12: Unconfirmed state with running tool.
///
/// Tests the visual state when there's both an unconfirmed user input
/// AND a running tool (which shows its own indicator).
#[test]
fn test_s12_unconfirmed_with_running_tool() {
    let mut harness =
        ScreenshotTestHarness::new("s12_unconfirmed_running_tool").with_viewport_rows(8);

    // Start with a confirmed user input
    harness.inject_event(&user_input_event("Build the project"));

    // Agent starts a tool
    harness.inject_event(&tool_started_event("cargo build --release", "build-1"));

    // While tool is running, user submits another instruction (optimistic)
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Also run the tests after build completes".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Now we have:
    // 1. Confirmed user input
    // 2. Running tool (with its indicator)
    // 3. Unconfirmed user input (with spinner)

    harness.assert_snapshot("mixed_running_and_unconfirmed");

    // Tool completes
    harness.inject_event(&tool_completed_event("cargo build --release", "build-1"));

    // Second instruction gets confirmed
    harness.inject_event(&user_input_event(
        "Also run the tests after build completes",
    ));

    harness.assert_snapshot("all_confirmed_tool_done");
}

/// S12: Fuzzy matching for server acknowledgment.
///
/// Tests that the server acknowledgment correctly matches and confirms
/// the optimistic row even when there are minor differences.
#[test]
fn test_s12_fuzzy_matching_confirmation() {
    let mut harness = ScreenshotTestHarness::new("s12_fuzzy_matching").with_viewport_rows(6);

    // Create unconfirmed row with specific content
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Fix the authentication bug".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Server responds with slightly different author casing
    // (The fuzzy matching should still work)
    harness.inject_event(&SessionEvent::UserInput {
        author: "you".into(), // Different casing
        content: "Fix the authentication bug".into(),
        ts: Utc::now(),
    });

    // Should still have only 1 row (no duplicate created)
    assert_eq!(
        harness.vm_ref().activity().len(),
        1,
        "Fuzzy match should prevent duplicate"
    );

    // And it should be confirmed
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = harness.vm_ref().activity().last()
    {
        assert!(*confirmed, "Should be confirmed via fuzzy match");
    }

    harness.assert_snapshot("fuzzy_matched_confirmed");
}

/// S12: Unconfirmed user input card visual appearance.
///
/// Detailed test focusing on the visual appearance of the unconfirmed
/// user input card, verifying the spinner is correctly positioned.
#[test]
fn test_s12_unconfirmed_card_visual_details() {
    let mut harness = ScreenshotTestHarness::new("s12_visual_details").with_viewport_rows(8);

    // Add some context (previous interactions)
    harness.inject_event(&user_input_event("Previous instruction"));
    harness.inject_event(&thought_event("Working on previous task..."));

    // Add unconfirmed user input with longer content to test layout
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "This is a longer instruction to test how the spinner appears when there is more content in the user input card body area".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Capture with various viewport sizes
    harness.assert_snapshot("unconfirmed_card_visual");
}

// ============================================================================
// Combined S11+S12 Integration Tests
// ============================================================================

/// Combined test: Context percentage with optimistic submission.
///
/// Tests that context percentage display and optimistic UI work
/// correctly together.
#[test]
fn test_s11_s12_context_with_optimistic_submission() {
    let mut harness = ScreenshotTestHarness::new("s11_s12_combined").with_viewport_rows(8);

    // Set up initial context (moderate usage)
    harness.vm().set_context_percent(50);

    // Add confirmed user input and agent response
    harness.inject_event(&user_input_event("Analyze the project structure"));
    harness.inject_event(&thought_event("I'll examine the directory layout first."));

    harness.assert_snapshot("combined_phase1_normal_context");

    // Increase context usage as conversation grows
    harness.vm().set_context_percent(75);

    harness.inject_event(&file_read_event("src/main.rs", 0));
    harness.inject_event(&file_read_event("src/lib.rs", 1));

    harness.assert_snapshot("combined_phase2_context_growing");

    // Submit new instruction (optimistic) while context is in warning range
    harness.vm().set_context_percent(85);
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Now refactor the authentication module".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    harness.assert_snapshot("combined_phase3_warning_with_spinner");

    // Confirm and continue until context is critical
    harness.inject_event(&user_input_event("Now refactor the authentication module"));
    harness.vm().set_context_percent(97);

    harness.inject_event(&thought_event("Warning: Context window nearly full."));

    harness.assert_snapshot("combined_phase4_critical_context");
}

/// Combined test: Full conversation flow with context tracking.
///
/// Simulates a realistic conversation flow where context percentage
/// increases over time, combined with optimistic UI updates.
#[test]
fn test_s11_s12_realistic_conversation_flow() {
    let mut harness = ScreenshotTestHarness::new("s11_s12_realistic_flow").with_viewport_rows(10);

    // Start of conversation - low context usage
    harness.vm().set_context_percent(15);

    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Help me debug the failing test".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });
    harness.assert_snapshot("flow_step1_start");

    // Server confirms, agent responds
    harness.inject_event(&user_input_event("Help me debug the failing test"));
    harness.inject_event(&thought_event("I'll investigate the test failure."));
    harness.vm().set_context_percent(30);

    harness.assert_snapshot("flow_step2_investigating");

    // Tool execution increases context
    harness.inject_event(&file_read_event("tests/auth_test.rs", 0));
    harness.inject_event(&file_read_event("src/auth/mod.rs", 1));
    harness.vm().set_context_percent(55);

    harness.assert_snapshot("flow_step3_reading_files");

    // User provides more context (optimistic)
    harness.vm().push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "The error occurs when the token expires".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });
    harness.vm().set_context_percent(65);

    harness.assert_snapshot("flow_step4_user_context");

    // Confirm and continue
    harness.inject_event(&user_input_event("The error occurs when the token expires"));
    harness.inject_event(&thought_event(
        "I see, the token expiration logic has a bug.",
    ));
    harness.inject_event(&file_read_event("src/auth/token.rs", 2));
    harness.vm().set_context_percent(82);

    harness.assert_snapshot("flow_step5_warning_threshold");

    // Final fix suggestion in critical context
    harness.inject_event(&thought_event("I found the issue and have a fix ready."));
    harness.vm().set_context_percent(95);

    harness.assert_snapshot("flow_step6_critical_context");
}
