// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the screenshot test harness.
//!
//! These tests verify that the screenshot capture and normalization
//! infrastructure works correctly across multiple resolutions.

use agent_activity_integration::event_assertions::{
    EventPattern, assert_contains_event, assert_event_count, assert_events_in_order,
    contains_event, count_events,
};
use agent_activity_integration::harness::{ScenarioBuilder, ScreenshotTestHarness};
use agent_activity_integration::screenshot::{
    RESOLUTION_PROFILES, STANDARD_RESOLUTIONS, capture_screenshot, capture_screenshot_framed,
    normalize_content, snapshot_name,
};
use ah_core::SessionEvent;
use ah_domain_types::task::{LogLevel, ToolStatus};
use chrono::Utc;
use serde_json::json;

/// Helper to create a thought event for testing.
fn thought_event(content: &str) -> SessionEvent {
    SessionEvent::Thought {
        thought: content.into(),
        reasoning: None,
        ts: Utc::now(),
    }
}

/// Helper to create a tool use event for testing.
fn tool_use_event(name: &str, status: ToolStatus) -> SessionEvent {
    SessionEvent::ToolUse {
        tool_name: name.into(),
        tool_execution_id: "exec-1".into(),
        tool_args: json!({}),
        status,
        ts: Utc::now(),
    }
}

/// Helper to create a tool result event for testing.
fn tool_result_event(name: &str, output: &str, status: ToolStatus) -> SessionEvent {
    SessionEvent::ToolResult {
        tool_name: name.into(),
        tool_execution_id: "exec-1".into(),
        tool_output: output.into(),
        status,
        ts: Utc::now(),
    }
}

/// Helper to create a user input event for testing.
fn user_input_event(content: &str) -> SessionEvent {
    SessionEvent::UserInput {
        author: "user".into(),
        content: content.into(),
        ts: Utc::now(),
    }
}

/// Helper to create a log event for testing.
fn log_event(message: &str, level: LogLevel) -> SessionEvent {
    SessionEvent::Log {
        message: message.into(),
        tool_execution_id: Some("exec-1".into()),
        level,
        ts: Utc::now(),
    }
}

// ============================================================================
// Screenshot Capture Tests
// ============================================================================

#[test]
fn test_screenshot_capture_produces_non_empty_content() {
    let harness = ScreenshotTestHarness::new("capture_test");
    let buffer = harness.render_at_resolution(80, 24);
    let screenshot = capture_screenshot(&buffer);

    // Screenshot should have content (even if empty view model)
    assert!(!screenshot.is_empty());
    // Should have multiple lines for the height
    assert!(screenshot.lines().count() > 1);
}

#[test]
fn test_screenshot_capture_respects_resolution() {
    let harness = ScreenshotTestHarness::new("resolution_test");

    for &(width, height) in STANDARD_RESOLUTIONS {
        let buffer = harness.render_at_resolution(width, height);
        let screenshot = capture_screenshot(&buffer);

        // Verify buffer has correct dimensions
        assert_eq!(buffer.area().width, width);
        assert_eq!(buffer.area().height, height);

        // Screenshot should have roughly the expected number of lines
        // (may be less due to trailing whitespace trimming)
        assert!(screenshot.lines().count() <= height as usize);
    }
}

#[test]
fn test_screenshot_framed_includes_borders() {
    let harness = ScreenshotTestHarness::new("framed_test");
    let buffer = harness.render_at_resolution(40, 10);
    let framed = capture_screenshot_framed(&buffer);

    // Should include Unicode box drawing characters
    assert!(framed.contains('\u{2554}')); // ╔ top-left corner
    assert!(framed.contains('\u{2557}')); // ╗ top-right corner
    assert!(framed.contains('\u{255a}')); // ╚ bottom-left corner
    assert!(framed.contains('\u{255d}')); // ╝ bottom-right corner
}

// ============================================================================
// Content Normalization Tests
// ============================================================================

#[test]
fn test_normalization_replaces_timestamps() {
    let input = "Event at 2024-01-15T10:30:45.123456Z was processed";
    let normalized = normalize_content(input);
    assert!(normalized.contains("[TIMESTAMP]"));
    assert!(!normalized.contains("2024-01-15"));
}

#[test]
fn test_normalization_replaces_relative_times() {
    let test_cases = vec!["5s ago", "30m ago", "2h ago", "1d ago"];

    for case in test_cases {
        let input = format!("Last updated {}", case);
        let normalized = normalize_content(&input);
        assert!(
            normalized.contains("[TIME_AGO]"),
            "Failed for input: {}",
            case
        );
    }
}

#[test]
fn test_normalization_replaces_uuids() {
    let input = "Session 550e8400-e29b-41d4-a716-446655440000 started";
    let normalized = normalize_content(input);
    assert!(normalized.contains("[SESSION_ID]"));
    assert!(!normalized.contains("550e8400"));
}

#[test]
fn test_normalization_removes_cursor_sequences() {
    let input = "Text\x1b[?25hmore\x1b[?25lend";
    let normalized = normalize_content(input);
    assert_eq!(normalized, "Textmoreend");
}

#[test]
fn test_normalization_preserves_regular_text() {
    let input = "This is regular text without dynamic content";
    let normalized = normalize_content(input);
    assert_eq!(normalized, input);
}

// ============================================================================
// Harness Multi-Resolution Tests
// ============================================================================

#[test]
fn test_harness_captures_at_all_resolutions() {
    let mut harness = ScreenshotTestHarness::new("multi_res_test");
    harness.inject_event(&thought_event("Test thought"));

    let multi_res = harness.capture_screenshot("test_point");

    // Should have screenshots for all standard resolutions
    assert_eq!(multi_res.screenshots.len(), STANDARD_RESOLUTIONS.len());

    for &resolution in STANDARD_RESOLUTIONS {
        assert!(
            multi_res.get(resolution).is_some(),
            "Missing screenshot for {}x{}",
            resolution.0,
            resolution.1
        );
    }
}

#[test]
fn test_harness_with_framing() {
    let harness = ScreenshotTestHarness::new("framing_test").with_framing();

    let screenshot = harness.capture_screenshot_at_resolution("test", 40, 10);

    assert!(screenshot.framed);
    assert!(screenshot.raw_content.contains('\u{2554}')); // ╔
}

#[test]
fn test_harness_event_injection() {
    let mut harness = ScreenshotTestHarness::new("injection_test");

    // Inject multiple events
    harness.inject_event(&user_input_event("Help me"));
    harness.inject_event(&thought_event("Analyzing request"));
    harness.inject_event(&tool_use_event("grep", ToolStatus::Started));

    // Capture and verify the view model processed events
    let screenshot = harness.capture_screenshot_at_resolution("after_events", 80, 24);
    assert!(!screenshot.normalized_content.is_empty());
}

#[test]
fn test_harness_multiple_screenshots() {
    let mut harness = ScreenshotTestHarness::new("multiple_screenshots_test");

    harness.capture_screenshot("initial");
    harness.inject_event(&thought_event("First thought"));
    harness.capture_screenshot("after_first");
    harness.inject_event(&thought_event("Second thought"));
    harness.capture_screenshot("after_second");

    assert_eq!(harness.screenshots().len(), 3);
    assert!(harness.get_screenshot("initial").is_some());
    assert!(harness.get_screenshot("after_first").is_some());
    assert!(harness.get_screenshot("after_second").is_some());
}

// ============================================================================
// Scenario Builder Tests
// ============================================================================

#[test]
fn test_scenario_builder_basic() {
    let harness = ScenarioBuilder::new("builder_basic_test")
        .event(thought_event("First thought"))
        .screenshot("after_thought")
        .event(tool_use_event("cargo", ToolStatus::Started))
        .screenshot("after_tool")
        .build_and_run();

    assert_eq!(harness.screenshots().len(), 2);
}

#[test]
fn test_scenario_builder_with_multiple_events() {
    let harness = ScenarioBuilder::new("builder_multi_event_test")
        .events(vec![
            user_input_event("Fix the bug"),
            thought_event("Analyzing issue"),
            tool_use_event("grep", ToolStatus::Started),
            log_event("Searching...", LogLevel::Info),
            tool_result_event("grep", "Found 3 matches", ToolStatus::Completed),
        ])
        .screenshot("final_state")
        .build_and_run();

    assert!(harness.get_screenshot("final_state").is_some());
}

#[test]
fn test_scenario_builder_framed() {
    let harness = ScenarioBuilder::new("builder_framed_test")
        .framed()
        .screenshot("framed_initial")
        .build_and_run();

    let screenshot = harness.get_screenshot("framed_initial").unwrap();
    // At least one resolution should have framed content
    let any_framed = screenshot.iter().any(|(_, s)| s.framed);
    assert!(any_framed);
}

// ============================================================================
// Event Assertions Tests
// ============================================================================

#[test]
fn test_event_pattern_matching() {
    let events = vec![
        user_input_event("Fix bug"),
        thought_event("Analyzing"),
        tool_use_event("grep", ToolStatus::Started),
    ];

    assert!(contains_event(&events, &EventPattern::any_user_input()));
    assert!(contains_event(&events, &EventPattern::any_thought()));
    assert!(contains_event(&events, &EventPattern::any_tool_use()));
    assert!(!contains_event(&events, &EventPattern::any_tool_result()));
}

#[test]
fn test_event_pattern_with_content() {
    let events = vec![
        thought_event("Looking for bugs in the code"),
        thought_event("Found a null pointer issue"),
    ];

    assert!(contains_event(
        &events,
        &EventPattern::thought_with_content("bugs")
    ));
    assert!(contains_event(
        &events,
        &EventPattern::thought_with_content("null pointer")
    ));
    assert!(!contains_event(
        &events,
        &EventPattern::thought_with_content("syntax error")
    ));
}

#[test]
fn test_event_count() {
    let events = vec![
        thought_event("First"),
        tool_use_event("cargo", ToolStatus::Started),
        thought_event("Second"),
        thought_event("Third"),
    ];

    assert_eq!(count_events(&events, &EventPattern::any_thought()), 3);
    assert_eq!(count_events(&events, &EventPattern::any_tool_use()), 1);
    assert_eq!(count_events(&events, &EventPattern::any_status()), 0);
}

#[test]
fn test_events_in_order() {
    let events = vec![
        user_input_event("Start task"),
        thought_event("Processing"),
        tool_use_event("cargo", ToolStatus::Started),
        tool_result_event("cargo", "Success", ToolStatus::Completed),
    ];

    // Correct order
    assert_events_in_order(
        &events,
        &[
            EventPattern::any_user_input(),
            EventPattern::any_thought(),
            EventPattern::any_tool_use(),
        ],
    );
}

#[test]
fn test_assert_contains_event() {
    let events = vec![thought_event("Test")];
    assert_contains_event(&events, &EventPattern::any_thought());
}

#[test]
fn test_assert_event_count() {
    let events = vec![thought_event("One"), thought_event("Two")];
    assert_event_count(&events, &EventPattern::any_thought(), 2);
}

// ============================================================================
// Snapshot Naming Tests
// ============================================================================

#[test]
fn test_snapshot_name_format() {
    assert_eq!(snapshot_name("dashboard", (80, 24)), "dashboard__80x24");
    assert_eq!(snapshot_name("editor", (120, 40)), "editor__120x40");
    assert_eq!(snapshot_name("wide_view", (160, 50)), "wide_view__160x50");
}

#[test]
fn test_resolution_profiles_exist() {
    assert!(!RESOLUTION_PROFILES.is_empty());

    // Verify we have the expected profiles
    let names: Vec<_> = RESOLUTION_PROFILES.iter().map(|p| p.name).collect();
    assert!(names.contains(&"standard"));
    assert!(names.contains(&"large"));
    assert!(names.contains(&"wide"));
}

// ============================================================================
// run_multi_resolution_test Helper Tests
// ============================================================================

// Note: This test uses insta, so it will create snapshots on first run.
// The test is commented out to avoid creating snapshots during initial development.
// Uncomment to verify the helper works correctly.

// #[test]
// fn test_run_multi_resolution_test_helper() {
//     run_multi_resolution_test(
//         "helper_test",
//         |harness| {
//             harness.inject_event(&thought_event("Test thought"));
//         },
//         "final_state",
//     );
// }
