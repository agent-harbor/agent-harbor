// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hero card and fork scenario integration tests (S9 and S10).
//!
//! This module implements integration tests for:
//! - S9: Hero card with scrolling and docking behavior
//! - S10: Fork with dimmed events and tooltip behavior
//!
//! # S9: Hero Card with Scrolling and Docking
//!
//! Tests the hero card position state machine:
//! - Chronological: Hero visible in timeline at scroll bottom (auto_follow=true)
//! - DockedBottom: Hero pins above instructions when scrolled away (auto_follow=false)
//! - Return to Chronological: Hero returns when scrolled back to bottom
//!
//! # S10: Fork with Dimmed Events and Tooltip
//!
//! Tests the fork tooltip and event dimming:
//! - Tooltip appears on hover with "Click here to fork" text
//! - Tooltip disappears after 5-second timeout (simulated)
//! - Cards before fork point have normal styling
//! - Cards after fork point have dimmed border and text colors
//! - Instructions card appears at fork point
//!
//! See `specs/Public/Agent-Activity-TUI-Tests.status.org` for full specification.

use agent_activity_integration::harness::ScreenshotTestHarness;
use ah_core::SessionEvent;
use ah_domain_types::task::ToolStatus;
use ah_tui::view_model::agent_session_model::FocusArea;
#[allow(unused_imports)]
use ah_tui::view_model::task_execution::AgentActivityRow;
use chrono::Utc;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

// ============================================================================
// Test Helper Functions
// ============================================================================

/// Creates a KeyEvent with no modifiers.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Creates a KeyEvent with Control modifier.
#[allow(dead_code)]
fn key_ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

/// Creates a KeyEvent with Control+Shift modifiers.
fn key_ctrl_shift(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL | KeyModifiers::SHIFT)
}

/// Applies a sequence of key events to the view model.
fn apply_keys(harness: &mut ScreenshotTestHarness, keys: &[KeyEvent]) {
    for key in keys {
        harness.vm().handle_key_with_minor_modes(*key);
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

/// Creates a Thought session event.
fn thought_event(thought: &str) -> SessionEvent {
    SessionEvent::Thought {
        thought: thought.into(),
        reasoning: None,
        ts: Utc::now(),
    }
}

/// Creates a long-running ToolUse session event (Started status).
fn long_running_tool_event(tool_name: &str, execution_id: &str) -> SessionEvent {
    SessionEvent::ToolUse {
        tool_name: tool_name.into(),
        tool_execution_id: execution_id.into(),
        tool_args: serde_json::json!({}),
        status: ToolStatus::Started,
        ts: Utc::now(),
    }
}

/// Creates a completed ToolUse session event.
fn completed_tool_event(tool_name: &str, execution_id: &str) -> SessionEvent {
    SessionEvent::ToolResult {
        tool_name: tool_name.into(),
        tool_execution_id: execution_id.into(),
        tool_output: "Completed successfully".into(),
        status: ToolStatus::Completed,
        ts: Utc::now(),
    }
}

// ============================================================================
// S9: Hero Card with Scrolling and Docking
// ============================================================================
//
// Setup:
// - Generate many events (25+ file reads) to create scrollable timeline
// - Start long-running command (`test-long-running`) to create hero card
// - Scroll up several pages, then scroll back to bottom
//
// Visual assertions:
// - At bottom: hero card in chronological position with accent border
// - After scrolling up: hero card docks at bottom above instructions
// - After scrolling back: hero returns to chronological position

/// S9: Hero card maintains chronological position at scroll bottom.
///
/// When auto_follow is true (at scroll bottom), the hero card should appear
/// in its natural chronological position at the end of the timeline.
#[test]
fn test_s9_hero_card_at_bottom_chronological_position() {
    let mut harness = ScreenshotTestHarness::new("s9_hero_chronological").with_viewport_rows(6);

    // Generate 25+ file read events to create a scrollable timeline
    for i in 0..25 {
        let event = file_read_event(&format!("src/file_{}.rs", i), i);
        harness.inject_event(&event);
    }

    // Start a long-running command to create the hero card
    let hero_event = long_running_tool_event("test-long-running --duration 60s", "hero-exec-1");
    harness.inject_event(&hero_event);

    // Verify we're at the bottom with auto_follow enabled
    assert!(
        harness.vm_ref().auto_follow(),
        "Should be in auto_follow mode at bottom"
    );

    // The hero should be the last activity (the long-running command)
    let activity_len = harness.vm_ref().activity().len();
    assert_eq!(activity_len, 26, "Should have 25 file reads + 1 hero tool");

    // Capture screenshot at bottom showing hero in chronological position
    harness.assert_snapshot("hero_at_bottom");
}

/// S9: Hero card docks when scrolled away from bottom.
///
/// When the user scrolls up (auto_follow=false), the hero card should
/// dock at the bottom above the instructions card, maintaining visibility.
#[test]
fn test_s9_hero_card_docked_when_scrolled_up() {
    let mut harness = ScreenshotTestHarness::new("s9_hero_docked").with_viewport_rows(6);

    // Generate 25+ events for scrollable timeline
    for i in 0..25 {
        let event = file_read_event(&format!("src/module_{}.rs", i), i);
        harness.inject_event(&event);
    }

    // Start long-running command (hero)
    let hero_event = long_running_tool_event("test-long-running --duration 120s", "hero-exec-2");
    harness.inject_event(&hero_event);

    // Set focus to Timeline so scroll/navigation keys affect the timeline
    harness.vm().set_focus_area(FocusArea::Timeline);

    // Scroll up several pages using PageUp
    apply_keys(&mut harness, &[key(KeyCode::PageUp), key(KeyCode::PageUp)]);

    // Verify auto_follow is now disabled
    assert!(
        !harness.vm_ref().auto_follow(),
        "Auto_follow should be disabled after scrolling up"
    );

    // Capture screenshot showing hero docked at bottom
    harness.assert_snapshot("hero_docked");
}

/// S9: Hero card returns to chronological position when scrolled back to bottom.
///
/// After scrolling up and then scrolling back to the end, the hero card
/// should return to its chronological position and auto_follow should re-enable.
#[test]
fn test_s9_hero_card_returns_after_scroll_to_end() {
    let mut harness = ScreenshotTestHarness::new("s9_hero_returned").with_viewport_rows(6);

    // Generate scrollable timeline
    for i in 0..25 {
        let event = file_read_event(&format!("lib/component_{}.rs", i), i);
        harness.inject_event(&event);
    }

    // Start long-running command
    let hero_event = long_running_tool_event("cargo test --workspace", "hero-exec-3");
    harness.inject_event(&hero_event);

    // Set focus to timeline for navigation
    harness.vm().set_focus_area(FocusArea::Timeline);

    // Scroll up several pages
    apply_keys(
        &mut harness,
        &[
            key(KeyCode::PageUp),
            key(KeyCode::PageUp),
            key(KeyCode::PageUp),
        ],
    );

    // Verify we're no longer at the bottom
    assert!(
        !harness.vm_ref().auto_follow(),
        "Should not be auto_following after scroll up"
    );

    // Scroll back to the end using Ctrl+End key (MoveToEndOfDocument)
    apply_keys(&mut harness, &[key_ctrl(KeyCode::End)]);

    // Verify auto_follow is re-enabled
    assert!(
        harness.vm_ref().auto_follow(),
        "Auto_follow should be re-enabled after scrolling to end"
    );

    // Capture screenshot showing hero returned to chronological position
    harness.assert_snapshot("hero_returned");
}

/// S9: Full scroll cycle test with multiple screenshots.
///
/// This test captures the complete scrolling cycle:
/// 1. Initial state at bottom
/// 2. After scrolling up (hero docked)
/// 3. After scrolling back to bottom (hero returned)
#[test]
fn test_s9_full_scroll_cycle() {
    let mut harness = ScreenshotTestHarness::new("s9_full_cycle").with_viewport_rows(8);

    // Generate 30 events for a well-scrollable timeline
    for i in 0..30 {
        let event = thought_event(&format!(
            "Analyzing code pattern {} in the project structure",
            i + 1
        ));
        harness.inject_event(&event);
    }

    // Start the hero tool (long-running test)
    let hero_event = long_running_tool_event("test-long-running --iterations 1000", "hero-cycle");
    harness.inject_event(&hero_event);

    // Phase 1: At bottom - hero in chronological position
    assert!(
        harness.vm_ref().auto_follow(),
        "Phase 1: auto_follow should be true"
    );
    harness.assert_snapshot("phase1_at_bottom");

    // Phase 2: Scroll up - hero docks
    harness.vm().set_focus_area(FocusArea::Timeline);
    apply_keys(
        &mut harness,
        &[
            key(KeyCode::PageUp),
            key(KeyCode::PageUp),
            key(KeyCode::PageUp),
        ],
    );

    assert!(
        !harness.vm_ref().auto_follow(),
        "Phase 2: auto_follow should be false after scrolling"
    );
    harness.assert_snapshot("phase2_scrolled_up");

    // Phase 3: Scroll back to bottom - hero returns (Ctrl+End for MoveToEndOfDocument)
    apply_keys(&mut harness, &[key_ctrl(KeyCode::End)]);

    assert!(
        harness.vm_ref().auto_follow(),
        "Phase 3: auto_follow should be true after End"
    );
    harness.assert_snapshot("phase3_returned_to_bottom");
}

/// S9: Hero card with completed status after scrolling.
///
/// Tests that completed hero cards also behave correctly with scrolling.
#[test]
fn test_s9_completed_hero_scroll_behavior() {
    let mut harness = ScreenshotTestHarness::new("s9_completed_hero_scroll").with_viewport_rows(6);

    // Generate timeline events
    for i in 0..20 {
        let event = file_read_event(&format!("tests/test_{}.rs", i), i);
        harness.inject_event(&event);
    }

    // Start tool
    let start_event = long_running_tool_event("cargo build --release", "build-hero");
    harness.inject_event(&start_event);

    // Complete the tool
    let complete_event = completed_tool_event("cargo build --release", "build-hero");
    harness.inject_event(&complete_event);

    // Capture at bottom with completed hero
    harness.assert_snapshot("completed_hero_at_bottom");

    // Scroll up
    harness.vm().set_focus_area(FocusArea::Timeline);
    apply_keys(&mut harness, &[key(KeyCode::PageUp), key(KeyCode::PageUp)]);

    // Capture with completed hero docked
    harness.assert_snapshot("completed_hero_docked");
}

// ============================================================================
// S10: Fork with Dimmed Events and Tooltip
// ============================================================================
//
// Setup:
// - Generate 10 command events
// - Hover in gap between cards 5 and 6 to trigger tooltip
// - Wait >5 seconds for tooltip expiration
// - Fork at position 5
//
// Visual assertions:
// - Tooltip appears on hover with "Click here to fork" text
// - Tooltip disappears after 5-second timeout
// - After fork: cards 0-5 have normal styling
// - After fork: cards 6-9 have dimmed border and text colors
// - Instructions card appears at fork point

/// S10: Fork tooltip appears with correct text.
///
/// When showing the fork tooltip, it should display "Click here to fork" text
/// and position correctly between cards.
#[test]
fn test_s10_fork_tooltip_appears_with_correct_text() {
    let mut harness = ScreenshotTestHarness::new("s10_fork_tooltip_appears").with_viewport_rows(8);

    // Generate 10 command events
    for i in 0..10 {
        let event = SessionEvent::ToolUse {
            tool_name: format!("command_{}", i),
            tool_execution_id: format!("cmd-exec-{}", i),
            tool_args: serde_json::json!({}),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        };
        harness.inject_event(&event);
    }

    // Simulate hover by showing the tooltip at position 5
    harness.vm().set_fork_tooltip(true);
    harness.vm().set_fork_index(Some(5));

    // Verify tooltip state
    assert!(
        harness.vm_ref().show_fork_tooltip(),
        "Fork tooltip should be visible"
    );
    assert_eq!(
        harness.vm_ref().fork_index(),
        Some(5),
        "Fork index should be 5"
    );

    // Capture screenshot showing tooltip
    harness.assert_snapshot("tooltip_visible");
}

/// S10: Fork tooltip disappears after timeout simulation.
///
/// Simulates the 5-second tooltip timeout by hiding the tooltip.
/// In a real implementation, this would be timer-driven.
#[test]
fn test_s10_fork_tooltip_expiration() {
    let mut harness = ScreenshotTestHarness::new("s10_fork_tooltip_timeout").with_viewport_rows(8);

    // Generate 10 events
    for i in 0..10 {
        let event = thought_event(&format!("Analysis step {}", i));
        harness.inject_event(&event);
    }

    // Show tooltip
    harness.vm().set_fork_tooltip(true);
    harness.vm().set_fork_index(Some(5));

    // Capture with tooltip visible
    harness.assert_snapshot("before_timeout");

    // Simulate 5-second timeout by hiding the tooltip
    // In real implementation, this would be triggered by a timer
    harness.vm().set_fork_tooltip(false);

    // Verify tooltip is now hidden
    assert!(
        !harness.vm_ref().show_fork_tooltip(),
        "Tooltip should be hidden after timeout"
    );

    // Fork index may or may not be cleared depending on implementation
    // The important thing is the tooltip visibility is gone
    harness.assert_snapshot("after_timeout");
}

/// S10: Fork creates dimmed events after fork point.
///
/// After forking at position 5, events 0-5 should have normal styling
/// and events 6-9 should have dimmed border and text colors.
#[test]
fn test_s10_fork_creates_dimmed_events() {
    let mut harness = ScreenshotTestHarness::new("s10_fork_dimmed").with_viewport_rows(10);

    // Generate 10 command events with distinct names for identification
    for i in 0..10 {
        let event = SessionEvent::ToolUse {
            tool_name: format!("git commit -m 'Change {}'", i),
            tool_execution_id: format!("commit-{}", i),
            tool_args: serde_json::json!({}),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        };
        harness.inject_event(&event);
    }

    // Fork at position 5 (events 0-5 normal, events 6-9 dimmed)
    harness.vm().set_fork_index(Some(5));

    // Verify fork state
    assert_eq!(
        harness.vm_ref().fork_index(),
        Some(5),
        "Fork index should be 5"
    );

    // Capture screenshot showing dimmed events after fork point
    harness.assert_snapshot("after_fork");
}

/// S10: Full fork workflow with tooltip and dimming.
///
/// Tests the complete fork workflow:
/// 1. Initial state with 10 events
/// 2. Tooltip appears on hover
/// 3. After fork: dimmed events visible
#[test]
fn test_s10_full_fork_workflow() {
    let mut harness = ScreenshotTestHarness::new("s10_full_workflow").with_viewport_rows(12);

    // Generate 10 command events
    for i in 0..10 {
        let event = SessionEvent::ToolUse {
            tool_name: format!("make step-{}", i),
            tool_execution_id: format!("make-{}", i),
            tool_args: serde_json::json!({}),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        };
        harness.inject_event(&event);
    }

    // Phase 1: Initial state
    harness.assert_snapshot("initial_state");

    // Phase 2: Tooltip appears between cards 5 and 6
    harness.vm().set_fork_tooltip(true);
    harness.vm().set_fork_index(Some(5));

    assert!(
        harness.vm_ref().show_fork_tooltip(),
        "Tooltip should be visible"
    );
    harness.assert_snapshot("tooltip_hover");

    // Phase 3: Fork executed - dimmed events
    // Hide tooltip but keep fork index to show the dimming
    harness.vm().set_fork_tooltip(false);

    harness.assert_snapshot("forked_with_dimming");
}

/// S10: Fork using keyboard navigation.
///
/// Tests forking using Ctrl+Shift+Down/Up keyboard shortcuts.
#[test]
fn test_s10_fork_keyboard_navigation() {
    let mut harness = ScreenshotTestHarness::new("s10_fork_keyboard").with_viewport_rows(10);

    // Generate events
    for i in 0..8 {
        let event = thought_event(&format!("Processing item {}", i));
        harness.inject_event(&event);
    }

    // Initial state - no fork
    assert_eq!(harness.vm_ref().fork_index(), None, "Initially no fork");
    harness.assert_snapshot("before_keyboard_fork");

    // Move fork down using Ctrl+Shift+Down
    apply_keys(&mut harness, &[key_ctrl_shift(KeyCode::Down)]);

    // Fork index should now be set and tooltip visible
    assert!(
        harness.vm_ref().fork_index().is_some(),
        "Fork index should be set"
    );
    assert!(
        harness.vm_ref().show_fork_tooltip(),
        "Tooltip should be visible after keyboard navigation"
    );

    harness.assert_snapshot("after_first_keyboard_fork");

    // Move fork down more
    apply_keys(
        &mut harness,
        &[key_ctrl_shift(KeyCode::Down), key_ctrl_shift(KeyCode::Down)],
    );

    harness.assert_snapshot("after_more_keyboard_forks");

    // Move fork up
    apply_keys(&mut harness, &[key_ctrl_shift(KeyCode::Up)]);

    harness.assert_snapshot("after_keyboard_fork_up");
}

/// S10: Fork index clamping behavior.
///
/// Tests that fork index is properly clamped to valid bounds.
#[test]
fn test_s10_fork_index_clamping() {
    let mut harness = ScreenshotTestHarness::new("s10_fork_clamping").with_viewport_rows(8);

    // Generate 5 events
    for i in 0..5 {
        let event = file_read_event(&format!("config/setting_{}.toml", i), i);
        harness.inject_event(&event);
    }

    let max_idx = harness.vm_ref().activity().len().saturating_sub(1);

    // Try to set fork index beyond bounds
    harness.vm().set_fork_index(Some(100));

    // Should be clamped to max valid index
    assert_eq!(
        harness.vm_ref().fork_index(),
        Some(max_idx),
        "Fork index should be clamped to max ({})",
        max_idx
    );

    harness.assert_snapshot("clamped_fork");
}

/// S10: Fork disables auto_follow.
///
/// Setting a fork index should disable auto_follow since the user
/// is now interacting with a specific point in the timeline.
#[test]
fn test_s10_fork_disables_auto_follow() {
    let mut harness = ScreenshotTestHarness::new("s10_fork_autofollow").with_viewport_rows(8);

    // Generate events
    for i in 0..10 {
        let event = thought_event(&format!("Step {} of analysis", i));
        harness.inject_event(&event);
    }

    // Should be auto_following initially
    assert!(harness.vm_ref().auto_follow(), "Initially auto_following");

    // Use keyboard to set fork (this should disable auto_follow)
    apply_keys(&mut harness, &[key_ctrl_shift(KeyCode::Down)]);

    // Auto_follow should now be disabled
    assert!(
        !harness.vm_ref().auto_follow(),
        "Auto_follow should be disabled when forking"
    );

    harness.assert_snapshot("fork_disables_autofollow");
}

/// S10: Fork with mixed event types.
///
/// Tests that forking works correctly with a mix of different event types.
#[test]
fn test_s10_fork_mixed_event_types() {
    let mut harness = ScreenshotTestHarness::new("s10_fork_mixed_events").with_viewport_rows(12);

    // Mix of different event types
    harness.inject_event(&SessionEvent::UserInput {
        author: "user".into(),
        content: "Fix the authentication bug".into(),
        ts: Utc::now(),
    });

    harness.inject_event(&thought_event("I'll investigate the auth module first"));

    harness.inject_event(&file_read_event("src/auth/mod.rs", 0));
    harness.inject_event(&file_read_event("src/auth/token.rs", 1));

    harness.inject_event(&thought_event("Found the issue in token validation"));

    // Tool use events
    for i in 0..5 {
        let event = SessionEvent::ToolUse {
            tool_name: format!("git diff src/auth/file_{}.rs", i),
            tool_execution_id: format!("diff-{}", i),
            tool_args: serde_json::json!({}),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        };
        harness.inject_event(&event);
    }

    // Fork at position 5 (after the initial analysis)
    harness.vm().set_fork_index(Some(5));
    harness.vm().set_fork_tooltip(true);

    // Capture showing fork with mixed event types
    harness.assert_snapshot("fork_mixed_types");
}

// ============================================================================
// Combined S9+S10 Integration Tests
// ============================================================================

/// Combined test: Scrolling and forking interaction.
///
/// Tests that scrolling and forking can work together correctly.
#[test]
fn test_s9_s10_scroll_and_fork_interaction() {
    let mut harness = ScreenshotTestHarness::new("s9_s10_scroll_fork").with_viewport_rows(8);

    // Generate many events for scrolling
    for i in 0..20 {
        let event = file_read_event(&format!("src/module_{}/lib.rs", i), i);
        harness.inject_event(&event);
    }

    // Add hero tool
    let hero_event = long_running_tool_event("cargo test --all-features", "combined-hero");
    harness.inject_event(&hero_event);

    // Phase 1: At bottom with hero
    harness.assert_snapshot("initial_with_hero");

    // Phase 2: Scroll up
    harness.vm().set_focus_area(FocusArea::Timeline);
    apply_keys(&mut harness, &[key(KeyCode::PageUp), key(KeyCode::PageUp)]);

    harness.assert_snapshot("scrolled_up");

    // Phase 3: Set a fork while scrolled up
    harness.vm().set_fork_index(Some(10));
    harness.vm().set_fork_tooltip(true);

    harness.assert_snapshot("fork_while_scrolled");

    // Phase 4: Scroll back to bottom (Ctrl+End for MoveToEndOfDocument)
    apply_keys(&mut harness, &[key_ctrl(KeyCode::End)]);

    // Fork should still be set even after scrolling to end
    assert_eq!(
        harness.vm_ref().fork_index(),
        Some(10),
        "Fork should persist after scroll"
    );

    harness.assert_snapshot("back_at_bottom_with_fork");
}
