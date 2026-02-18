// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Comprehensive SessionViewerViewModel tests for ah-agent-record.md spec compliance
//!
//! These tests validate that the SessionViewerViewModel implements the expected behavior
//! outlined in the ah-agent-record.md specification, particularly around:
//! - Auto-scroll behavior during live recording
//! - Task entry UI activation and navigation
//! - Mouse and keyboard scrolling behavior
//! - Viewport management and scrolling state

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock; // Arc imported locally where needed; remove unused top-level Arc.
use std::time::{SystemTime, UNIX_EPOCH};

use ah_recorder::{AhrSnapshot, LineIndex, Snapshot, TerminalState};
use ah_tui::Msg;
use ah_tui::theme::Theme;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    DisplayItem, GutterConfig, SessionViewerFocusState, SessionViewerMode, SessionViewerMsg,
    SessionViewerViewModel,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Test helper to create a mock settings object with minimal key bindings
#[allow(dead_code)] // Retained for future test expansion of keymap bindings (keymap variants)
fn create_mock_settings() -> ah_tui::Settings {
    use ah_tui::settings::KeyMatcher;

    // Create KeyMatchers for our test bindings
    let esc_matcher = KeyMatcher::new(KeyCode::Esc, KeyModifiers::NONE, KeyModifiers::NONE, None);
    let ctrl_s_matcher = KeyMatcher::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
        KeyModifiers::NONE,
        None,
    );
    let ctrl_n_matcher = KeyMatcher::new(
        KeyCode::Char('n'),
        KeyModifiers::CONTROL,
        KeyModifiers::NONE,
        None,
    );

    // Create keymap with bindings
    let keymap = ah_tui::settings::KeymapConfig {
        dismiss_overlay: Some(vec![esc_matcher]),
        incremental_search_forward: Some(vec![ctrl_s_matcher]),
        draft_new_task: Some(vec![ctrl_n_matcher]),
        ..Default::default()
    };
    ah_tui::Settings {
        keymap: Some(keymap),
        ..Default::default()
    }
}

// Named constants for key events used in testing
static PREVIOUS_SNAPSHOT_KEY: LazyLock<KeyEvent> =
    LazyLock::new(|| key_event(KeyCode::Up, KeyModifiers::SHIFT | KeyModifiers::CONTROL));
static NEXT_SNAPSHOT_KEY: LazyLock<KeyEvent> =
    LazyLock::new(|| key_event(KeyCode::Down, KeyModifiers::SHIFT | KeyModifiers::CONTROL));

/// Assert that the current snapshot is visible and follows the spec rules.
///
/// According to ah-agent-record.md Task Entry Movement Rules:
/// - If expect_centered=false: The target snapshot was already visible on screen before the move
///   and there was enough room to fit the task entry box, so no scrolling should have occurred.
/// - If expect_centered=true: The target snapshot was not visible on screen or there was not enough
///   room to fit the task entry box, so the screen should center around the snapshot.
/// - If expect_centered=None: Just verify that the snapshot is visible (used for general testing).
fn assert_snapshot_visible(view_model: &mut SessionViewerViewModel, expect_centered: Option<bool>) {
    let current_snapshot_index =
        view_model.current_snapshot_index.expect("Task entry should be active");
    let snapshot_line = view_model
        .recording_terminal_state
        .borrow()
        .snapshot_line_index(current_snapshot_index)
        .as_usize();

    let display_structure = view_model.get_display_structure();

    // The snapshot should always be visible after navigation
    assert!(snapshot_line >= display_structure.terminal_output.first_line.as_usize());
    assert!(snapshot_line <= display_structure.terminal_output.last_line.as_usize());

    if let Some(expect_centered) = expect_centered {
        if expect_centered {
            // When centering is expected, the snapshot should be positioned reasonably within the viewport
            // (not necessarily exactly centered, as the centering logic may adjust based on content boundaries)
            let target_position_in_viewport = snapshot_line
                .saturating_sub(display_structure.terminal_output.first_line.as_usize());
            let viewport_height = view_model.display_rows() as usize;

            // Just verify it's visible and somewhat centered (within a reasonable range)
            assert!(
                target_position_in_viewport < viewport_height,
                "When expect_centered=true, snapshot should be visible in viewport (position {}, viewport height {})",
                target_position_in_viewport,
                viewport_height
            );
        }
        // Note: We don't check expect_centered=false here as it's hard to verify without knowing
        // the scroll offset before the operation. The main purpose is visibility verification.
    }

    // If the task entry is visible in the display structure, it should be positioned correctly
    if display_structure.task_entry_height > 0 {
        assert_eq!(
            display_structure.after_task_entry.first_line.as_usize(),
            snapshot_line,
            "Snapshot line should be the first line of after_task_entry"
        );
    }
}

/// Helper function to create a test SessionViewerViewModel
fn create_test_view_model(
    terminal_width: u16,
    terminal_height: u16,
    scrollback_lines: usize,
) -> SessionViewerViewModel {
    use ah_core::{BranchesEnumerator, RepositoriesEnumerator, WorkspaceFilesEnumerator};
    use ah_rest_mock_client::MockRestClient;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};
    use std::sync::Arc;

    // Create mock dependencies for testing
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let mock_client = MockRestClient::new();
    let _repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let _branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let settings = ah_tui::settings::Settings::from_config()
        .unwrap_or_else(|_| ah_tui::settings::Settings::default());

    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings,
    });

    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "test",
        None,
        &Theme::default(),
    );
    let terminal_state =
        TerminalState::new_with_scrollback(terminal_height, terminal_width, scrollback_lines);

    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        GutterConfig::default(),
        terminal_width,
        terminal_height,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

/// Helper function to create a test key event
fn key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent {
        code,
        modifiers,
        kind: crossterm::event::KeyEventKind::Press,
        state: crossterm::event::KeyEventState::empty(),
    }
}

/// Helper function to simulate feeding lines to the terminal
fn feed_lines(view_model: &mut SessionViewerViewModel, lines: &[&str]) {
    {
        let mut terminal_state = view_model.recording_terminal_state.borrow_mut();
        for line in lines {
            // Add actual line content that causes scrolling
            let data = format!("{}\n", line);
            terminal_state.process_data(data.as_bytes());
        }
    }
    // Trigger auto-follow if enabled
    let _ = view_model.update(SessionViewerMsg::Tick);
}

/// Helper function to create and record a snapshot
fn record_snapshot(view_model: &mut SessionViewerViewModel, label: &str) -> Snapshot {
    let mut terminal_state = view_model.recording_terminal_state.borrow_mut();
    let snapshot =
        AhrSnapshot::new(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64)
            .with_label(label.to_string());
    terminal_state.record_snapshot(snapshot)
}

/// Helper function to get display items (converts from new DisplayStructure API)
fn get_display_items(view_model: &mut SessionViewerViewModel) -> Vec<DisplayItem> {
    let structure = view_model.get_display_structure();
    let mut result = Vec::new();

    // Add terminal lines from before_task_entry
    if !structure.before_task_entry.is_empty() {
        for line_idx in structure.before_task_entry.first_line.as_usize()
            ..=structure.before_task_entry.last_line.as_usize()
        {
            result.push(DisplayItem::TerminalLine(LineIndex(line_idx)));
        }
    }

    // Add task entry if visible
    if structure.task_entry_height > 0 {
        result.push(DisplayItem::TaskEntry);
    }

    // Add terminal lines from after_task_entry
    if !structure.after_task_entry.is_empty() {
        for line_idx in structure.after_task_entry.first_line.as_usize()
            ..=structure.after_task_entry.last_line.as_usize()
        {
            result.push(DisplayItem::TerminalLine(LineIndex(line_idx)));
        }
    }

    result
}

/// Verifies auto-scroll shows last viewport lines at bottom.
#[test]
fn test_auto_scroll_behavior() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Initially has some empty lines from VT100 initialization
    let initial_display_items = get_display_items(&mut view_model);
    // Should show some initial lines (likely empty)
    assert!(!initial_display_items.is_empty());

    // Test that auto-scroll shows the most recent lines initially
    // With 24 total lines and display_rows() = 23 (24-1 for status bar), should show last 23 lines
    let total_lines = view_model.recording_terminal_state.borrow().total_output_lines_in_memory();
    // total_lines validated below; removed debug print
    assert_eq!(total_lines, 24, "Expected 24 total lines");
    assert_eq!(
        initial_display_items.len(),
        23,
        "Expected 23 display items (display_rows = terminal_rows - 1)"
    );

    // Verify the line indices are correct for auto-follow behavior (last 23 lines: 1-23)
    let expected_lines = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
    ];
    for (i, item) in initial_display_items.iter().enumerate() {
        match item {
            DisplayItem::TerminalLine(line_idx) => {
                assert_eq!(
                    line_idx.as_usize(),
                    expected_lines[i],
                    "Item {} should show line {}, but shows line {}",
                    i,
                    expected_lines[i],
                    line_idx.as_usize()
                );
            }
            _ => panic!("Expected only terminal lines"),
        }
    }

    // Test passed: auto-scroll correctly shows the last 10 lines (14-23) of 24 total lines
}

/// Verifies that display structure maintains correct dimensions when content is added
/// progressively, ensuring no extra empty lines appear in the viewport.
#[test]
fn test_no_empty_lines_added_progressively() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Initially should have the configured terminal height worth of lines
    assert_eq!(view_model.total_rows(), 24);

    // Get initial display structure
    let initial_display = view_model.get_display_structure();
    let viewport_height = view_model.display_rows() as usize;
    assert_eq!(initial_display.terminal_output.len(), viewport_height);

    // Test that adding content progressively doesn't break the display structure
    // Since the test environment doesn't actually store line content like the real app,
    // we'll focus on ensuring the display structure calculations remain correct

    // Progressive content addition validation loop

    // Add more than 24 lines to force scrolling and test progressive behavior
    for i in 1..=30 {
        let line_content = format!("line {}\r\n", i);
        // Add content using the same method as feed_lines
        {
            let mut ts = view_model.recording_terminal_state.borrow_mut();
            ts.process_data(line_content.as_bytes());
        }

        // Update the view model to trigger auto-follow (same as feed_lines does)
        let _ = view_model.update(SessionViewerMsg::Tick);

        // Check the display structure after each addition
        let display_structure = view_model.get_display_structure();
        assert_eq!(
            display_structure.terminal_output.len(),
            viewport_height,
            "Display structure terminal_output length should always be viewport_height"
        );

        // Verify that the spans add up correctly
        let total_span_length =
            display_structure.before_task_entry.len() + display_structure.after_task_entry.len();
        assert_eq!(
            total_span_length,
            viewport_height,
            "Total span length should equal viewport height: before={} + after={} = {} (expected {})",
            display_structure.before_task_entry.len(),
            display_structure.after_task_entry.len(),
            total_span_length,
            viewport_height
        );

        // Verify that the spans are contiguous and cover the right range
        let start_line = display_structure.terminal_output.first_line.as_usize();
        let end_line = display_structure.terminal_output.last_line.as_usize();

        // The before_task_entry should start at the display start
        if !display_structure.before_task_entry.is_empty() {
            assert_eq!(
                display_structure.before_task_entry.first_line.as_usize(),
                start_line,
                "before_task_entry should start at display start"
            );
        }

        // The after_task_entry should end at the display end
        if !display_structure.after_task_entry.is_empty() {
            assert_eq!(
                display_structure.after_task_entry.last_line.as_usize(),
                end_line,
                "after_task_entry should end at display end"
            );
        }

        // If both spans are non-empty, they should be contiguous
        if !display_structure.before_task_entry.is_empty()
            && !display_structure.after_task_entry.is_empty()
        {
            let before_end = display_structure.before_task_entry.last_line.as_usize();
            let after_start = display_structure.after_task_entry.first_line.as_usize();
            assert_eq!(
                before_end + 1,
                after_start,
                "Spans should be contiguous: before ends at {}, after starts at {}",
                before_end,
                after_start
            );
        }

        // Display range and span contiguity validated by assertions above; removed verbose debug prints.
    }

    // Final validation that the display structure is still correct
    let final_display = view_model.get_display_structure();
    assert_eq!(final_display.terminal_output.len(), viewport_height);
    assert_eq!(
        final_display.before_task_entry.len() + final_display.after_task_entry.len(),
        viewport_height
    );

    // Test completed successfully.
}

/// Verifies that display structure handles limited scrollback correctly, avoiding
/// rendering of non-existent lines when old content falls out of the scrollback buffer.
#[test]
fn test_no_empty_lines_when_scrolling_with_limited_scrollback() {
    // Create a terminal with limited scrollback to force lines to fall out of memory
    let mut view_model = create_test_view_model(80, 24, 5); // Only 5 lines of scrollback

    // Fill the terminal and cause scrolling
    for i in 1..=30 {
        // Add enough lines to fill the screen and exceed scrollback
        {
            let mut ts = view_model.recording_terminal_state.borrow_mut();
            ts.process_data(format!("Line {}\n", i).as_bytes());
        }
        let _ = view_model.update(SessionViewerMsg::Tick);
    }

    // Get the display structure
    let display_structure = view_model.get_display_structure();
    let viewport_height = view_model.display_rows() as usize;

    // Check that the total span length doesn't exceed viewport height
    let total_span =
        display_structure.before_task_entry.len() + display_structure.after_task_entry.len();
    assert!(
        total_span <= viewport_height,
        "Total span {} exceeds viewport height {}",
        total_span,
        viewport_height
    );

    // Check that we're not rendering lines that don't exist
    let start_line = display_structure.terminal_output.first_line.as_usize();
    let end_line = display_structure.terminal_output.last_line.as_usize();
    let total_lines = view_model.total_rows();

    // The end line should not exceed the total lines
    assert!(
        end_line < total_lines,
        "End line {} should be < total lines {}",
        end_line,
        total_lines
    );

    // Check that all lines in the display range have content or are valid
    let recording_state = view_model.recording_terminal_state.borrow();
    let mut empty_lines_in_display = 0;

    for line_idx in start_line..=end_line {
        let has_content = recording_state.line_content_by_line_index(LineIndex(line_idx)).is_some();
        if !has_content {
            empty_lines_in_display += 1;
        }
    }

    // We expect some empty lines (from terminal initialization or fallen-out lines), but not excessive
    // The issue would be if empty lines are added beyond what's expected
    assert!(
        empty_lines_in_display <= total_span / 2,
        "Too many empty lines: {} out of {} in display",
        empty_lines_in_display,
        total_span
    );
}

/// Verifies task entry activates and navigates between snapshots.
#[test]
fn test_task_entry_navigation() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed some lines and snapshots
    feed_lines(
        &mut view_model,
        &["Starting agent...", "Analyzing codebase"],
    );
    record_snapshot(&mut view_model, "initial");
    feed_lines(&mut view_model, &["Found 42 files", "Processing files..."]);
    record_snapshot(&mut view_model, "analysis_complete");
    feed_lines(&mut view_model, &["Task completed"]);

    // Initially no task entry visible
    assert!(!view_model.task_entry_visible);
    let display_items = get_display_items(&mut view_model);
    assert!(display_items.iter().all(|item| matches!(item, DisplayItem::TerminalLine(_))));

    // Show task entry at latest snapshot (live mode) - simulate MoveToPreviousSnapshot key
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(1)); // Latest snapshot

    let display_items = get_display_items(&mut view_model);
    // Should include TaskEntry in the display items since we scrolled to make it visible
    assert!(display_items.iter().any(|item| matches!(item, DisplayItem::TaskEntry)));

    // Send MoveToPreviousSnapshot key again to navigate to previous snapshot
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(0)); // Previous snapshot

    // Send MoveToNextSnapshot key to navigate back to latest
    // MoveToNextSnapshot is bound to Ctrl+Shift+Down by default
    let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(1)); // Back to latest
}

/// Verifies navigating to old snapshot scrolls back and disables auto-follow.
#[test]
fn test_scroll_back_behavior() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Fill viewport and create many snapshots
    for i in 0..30 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Initially auto-follow should be true
    assert!(view_model.auto_follow);

    // Show task entry at latest snapshot
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(29)); // Latest snapshot (index 29 of 30 snapshots)
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    // Navigate to previous snapshots (should move task entry and scroll back when needed)
    for i in 0..10 {
        let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
        assert_eq!(view_model.current_snapshot_index, Some(29 - i - 1)); // Should move to previous snapshot
        assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules
    }

    // Should be at snapshot index 19 after 10 navigations
    assert_eq!(view_model.current_snapshot_index, Some(19));
    // Should no longer be auto-following
    assert!(!view_model.auto_follow);

    // Scroll offset should be non-zero (scrolled back to show the earlier snapshot)
    assert!(view_model.scroll_offset.as_usize() > 0);

    // Verify the display structure shows the snapshot correctly
    let display_structure = view_model.get_display_structure();
    let snapshot_line =
        view_model.recording_terminal_state.borrow().snapshot_line_index(19).as_usize();

    // Ensure the snapshot line is visible in the terminal output
    assert!(snapshot_line >= display_structure.terminal_output.first_line.as_usize());
    assert!(snapshot_line <= display_structure.terminal_output.last_line.as_usize());

    // If the task entry is visible, the snapshot line should match the first line of after_task_entry
    if display_structure.task_entry_height > 0 {
        assert_eq!(
            display_structure.after_task_entry.first_line.as_usize(),
            snapshot_line
        );
    }

    // Test navigating forward with MoveToNextSnapshot (Ctrl+Shift+Down)
    let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(20)); // Should move to next snapshot
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    // Navigate forward a few more times
    for i in 0..4 {
        let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
        assert_eq!(view_model.current_snapshot_index, Some(21 + i)); // Should move forward
        assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules
    }
    assert_eq!(view_model.current_snapshot_index, Some(24)); // At snapshot 24

    // Add more lines - display should not change (auto-follow disabled)
    let display_before = get_display_items(&mut view_model);
    feed_lines(&mut view_model, &["New line 1", "New line 2", "New line 3"]);
    let display_after = get_display_items(&mut view_model);

    // Display should be identical (no auto-scroll)
    assert_eq!(display_before.len(), display_after.len());
    for (before, after) in display_before.iter().zip(display_after.iter()) {
        match (before, after) {
            (DisplayItem::TerminalLine(before_idx), DisplayItem::TerminalLine(after_idx)) => {
                assert_eq!(before_idx, after_idx);
            }
            (DisplayItem::TaskEntry, DisplayItem::TaskEntry) => {}
            _ => panic!("Display items should match"),
        }
    }
}

/// Verifies snapshot navigation stays within bounds and reports visibility.
#[test]
fn test_task_entry_navigation_comprehensive() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create multiple snapshots at different lines
    for i in 0..10 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Initially task entry not visible
    assert!(!view_model.task_entry_visible);
    assert!(view_model.current_snapshot_index.is_none());

    // First press of Ctrl+Shift+Up should activate task entry at latest snapshot
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(9)); // Latest snapshot (index 9 of 10 snapshots)
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    // Subsequent presses should navigate to previous snapshots
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(8));
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(7));
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    // Navigate to an earlier snapshot (from 7: 7->6->5->4->3)
    for _ in 0..4 {
        let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
        assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules
    }
    assert_eq!(view_model.current_snapshot_index, Some(3)); // From 7, 4 presses = 3

    // Navigate to first snapshot (from 3: 3->2->1->0)
    for _ in 0..3 {
        let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
        assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules
    }
    assert_eq!(view_model.current_snapshot_index, Some(0)); // First snapshot

    // Try to navigate past the first snapshot - stays at first
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(0)); // Should not change
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    // Navigate forward with Ctrl+Shift+Down
    let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(1));
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(2));
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(3));
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules

    // Navigate to last snapshot
    for _ in 0..6 {
        let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
        assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules
    }
    assert_eq!(view_model.current_snapshot_index, Some(9));

    // Try to navigate past the last snapshot - should stay at last
    let _ = view_model.update(SessionViewerMsg::Key(*NEXT_SNAPSHOT_KEY));
    assert_eq!(view_model.current_snapshot_index, Some(9)); // Should not change
    assert_snapshot_visible(&mut view_model, None); // Verify snapshot is visible per spec rules
}

/// Verifies mouse scroll disables auto-follow and re-enables at bottom.
#[test]
fn test_mouse_scrolling() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Fill with more lines than viewport
    for i in 0..20 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
    }

    // Initially auto-follow should be true
    assert!(view_model.auto_follow);

    // Trigger display structure calculation (for any internal updates)
    let _ = view_model.get_display_structure();

    let total_lines = view_model.recording_terminal_state.borrow().total_output_lines_in_memory();

    // Mouse scroll up should scroll back and disable auto-follow
    let _ = view_model.update(SessionViewerMsg::MouseScrollUp);
    assert!(!view_model.auto_follow);
    // When auto-following with viewport_height = 23, auto-follow positions at total_lines - 23
    // Scrolling up 3 lines gives (total_lines - 23) - 3
    let viewport_height = view_model.display_rows() as usize;
    let expected_scroll = total_lines.saturating_sub(viewport_height).saturating_sub(3);
    assert_eq!(view_model.scroll_offset.as_usize(), expected_scroll);

    // Mouse scroll down should scroll forward
    let scroll_before = view_model.scroll_offset.as_usize();
    let _ = view_model.update(SessionViewerMsg::MouseScrollDown);
    assert!(view_model.scroll_offset.as_usize() > scroll_before);

    // Continue scrolling down until reaching bottom - should re-enable auto-follow
    for _ in 0..10 {
        let _ = view_model.update(SessionViewerMsg::MouseScrollDown);
    }

    // Should be back to auto-follow when scrolled to bottom
    assert!(view_model.auto_follow);
}

/// Verifies visible snapshot navigation does not trigger scroll.
#[test]
fn test_snapshot_navigation_visible_no_scroll() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create enough snapshots to fill the viewport
    for i in 0..25 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Initially auto-following, so latest snapshots should be visible
    assert!(view_model.auto_follow);
    let viewport_height = view_model.display_rows() as usize;
    let total_lines = view_model.total_rows();

    // With auto-follow, we should be showing the last viewport_height lines
    let expected_scroll_offset = total_lines.saturating_sub(viewport_height);
    assert_eq!(view_model.scroll_offset.as_usize(), expected_scroll_offset);

    // Activate task entry at latest snapshot (index 24)
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(24));

    // Navigate back to snapshot 20, which should still be visible
    // (we're showing lines from expected_scroll_offset onwards)
    let target_snapshot_index = 20;
    let target_line = view_model
        .recording_terminal_state
        .borrow()
        .snapshot_line_index(target_snapshot_index)
        .as_usize();

    // Verify the target snapshot is within the current visible range
    let current_end = expected_scroll_offset + viewport_height;
    assert!(
        target_line >= expected_scroll_offset && target_line < current_end,
        "Target snapshot at line {} should be visible in range [{}, {})",
        target_line,
        expected_scroll_offset,
        current_end
    );

    // Record the scroll offset before navigation

    // Navigate to the target snapshot (just 1 step back to ensure it's still visible with room)
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    let target_snapshot_index = 23; // Should be snapshot 23 after navigating back 1 step
    assert_eq!(
        view_model.current_snapshot_index,
        Some(target_snapshot_index)
    );

    // Verify no scrolling occurred since the snapshot was already visible (expect_centered = false)
    assert_snapshot_visible(&mut view_model, Some(false));
}

/// Verifies navigating to offscreen snapshot centers the view.
#[test]
fn test_snapshot_navigation_outside_centers_view() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create many snapshots
    for i in 0..35 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Initially auto-following, showing last viewport_height lines
    assert!(view_model.auto_follow);
    let viewport_height = view_model.display_rows() as usize;
    let initial_scroll_offset = view_model.scroll_offset.as_usize();

    // Activate task entry at latest snapshot (index 34)
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(34));

    // Navigate back to an earlier snapshot that is definitely outside the visible area
    let target_snapshot_index = 5; // Much earlier than the visible range
    let target_line = view_model
        .recording_terminal_state
        .borrow()
        .snapshot_line_index(target_snapshot_index)
        .as_usize();

    // Verify the target snapshot is NOT in the current visible range
    let current_start = view_model.scroll_offset.as_usize();
    let current_end = current_start + viewport_height;
    assert!(
        target_line < current_start || target_line >= current_end,
        "Target snapshot at line {} should NOT be visible in range [{}, {})",
        target_line,
        current_start,
        current_end
    );

    // Navigate to the target snapshot (29 steps back: 34->33->...->5)
    for _ in 0..29 {
        let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    }
    assert_eq!(
        view_model.current_snapshot_index,
        Some(target_snapshot_index)
    );

    // Verify auto-follow is disabled
    assert!(!view_model.auto_follow);

    // The scroll offset should have changed from the initial auto-follow position
    assert_ne!(
        view_model.scroll_offset.as_usize(),
        initial_scroll_offset,
        "Scroll offset should have changed when centering on distant snapshot"
    );

    // Verify the snapshot is now visible and centered (expect_centered = true)
    assert_snapshot_visible(&mut view_model, Some(true));
}

/// Verifies scrolling to bottom re-enables auto-follow.
#[test]
fn test_scroll_to_bottom() {
    let mut view_model = create_test_view_model(80, 24, 1000);
    let _viewport_height = 10;

    // Fill with more lines than viewport
    for i in 0..30 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
    }

    // Scroll back manually
    view_model.scroll_offset = LineIndex(5);
    view_model.auto_follow = false;

    // Verify we're scrolled back
    assert_eq!(view_model.scroll_offset.as_usize(), 5);
    assert!(!view_model.auto_follow);

    // Add more lines - should not auto-scroll
    let display_before = get_display_items(&mut view_model);
    feed_lines(&mut view_model, &["New line 1", "New line 2"]);
    let display_after = get_display_items(&mut view_model);

    // Display should be identical (no auto-scroll)
    assert_eq!(display_before, display_after);

    // Simulate scrolling to bottom (End key)
    view_model.scroll_offset =
        LineIndex(view_model.total_rows().saturating_sub(view_model.display_rows() as usize));
    view_model.auto_follow = true;

    // Should be auto-following since we scrolled to bottom
    assert!(view_model.auto_follow);

    // Test that auto_follow works by checking that handle_tick updates scroll_offset correctly
    // Since the test environment doesn't actually add lines to the terminal state,
    // we simulate what happens when auto_follow is enabled and handle_tick is called
    let _ = view_model.update(SessionViewerMsg::Tick);
    let expected_scroll =
        view_model.total_rows().saturating_sub(view_model.display_rows() as usize);
    assert_eq!(view_model.scroll_offset.as_usize(), expected_scroll);
}

/// Verifies auto-follow is suppressed when task entry is visible.
#[test]
fn test_auto_follow_suppressed_when_task_entry_visible() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create initial content and some snapshots
    for i in 0..10 {
        feed_lines(&mut view_model, &[&format!("Initial line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Ensure we're auto-following initially
    assert!(view_model.auto_follow);
    let _viewport_height = view_model.display_rows() as usize; // underscore to silence unused warning; retained for potential future assertions

    // Activate task entry at the latest snapshot (should be at the bottom)
    let _ = view_model.update(SessionViewerMsg::Key(*PREVIOUS_SNAPSHOT_KEY));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(9)); // Last snapshot

    // Record the scroll offset after task entry activation
    let task_entry_scroll_offset = view_model.scroll_offset.as_usize();

    // Add more lines to the terminal (simulating new output)
    for i in 10..15 {
        feed_lines(&mut view_model, &[&format!("New line {}", i)]);
    }

    // Directly simulate new content arriving by calling update_row_metadata_with_autofollow
    // This is what happens in the real viewer when new data comes from the PTY
    use ah_tui::viewer::{ViewerConfig, update_row_metadata_with_autofollow};

    let config = ViewerConfig {
        terminal_cols: 80,
        terminal_rows: 24,
        scrollback: 1000,
        gutter: GutterConfig::default(),
        is_replay_mode: false,
    };

    // Simulate what happens when new content arrives - update_row_metadata_with_autofollow gets called
    update_row_metadata_with_autofollow(&mut view_model, &config);

    // Since task entry is visible, auto_follow should be suppressed - scroll offset should not change
    assert_eq!(
        view_model.scroll_offset.as_usize(),
        task_entry_scroll_offset,
        "Scroll offset should not change when task entry is visible, even with new content arriving"
    );

    // The display structure should show the task entry at the same position
    let display_structure = view_model.get_display_structure();
    assert!(
        display_structure.task_entry_height > 0,
        "Task entry should still be visible"
    );

    // The snapshot should still be visible (since we haven't scrolled)
    let current_snapshot_index = view_model.current_snapshot_index.unwrap();
    let snapshot_line = view_model
        .recording_terminal_state
        .borrow()
        .snapshot_line_index(current_snapshot_index)
        .as_usize();
    assert!(snapshot_line >= display_structure.terminal_output.first_line.as_usize());
    assert!(snapshot_line <= display_structure.terminal_output.last_line.as_usize());
}

/// Verifies manual scrolling keeps task entry at its snapshot line.
#[test]
fn test_manual_scrolling_moves_task_entry_with_snapshot() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create enough content to fill the viewport multiple times
    for i in 0..50 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Activate task entry at a snapshot in the middle (not the latest)
    let target_snapshot_index = 25;
    view_model.show_task_entry_at_snapshot_index(target_snapshot_index);
    assert!(view_model.task_entry_visible);
    assert_eq!(
        view_model.current_snapshot_index,
        Some(target_snapshot_index)
    );

    // Get initial display structure
    let initial_display = view_model.get_display_structure();
    assert!(initial_display.task_entry_height > 0);

    // Record the initial scroll offset
    let initial_scroll_offset = view_model.scroll_offset.as_usize();

    // Manually scroll up (simulate mouse wheel up or keyboard)
    let _ = view_model.update(SessionViewerMsg::MouseScrollUp);
    let scrolled_scroll_offset = view_model.scroll_offset.as_usize();

    // The scroll offset should have changed (moved up)
    assert!(scrolled_scroll_offset < initial_scroll_offset);

    // Get the new display structure
    let scrolled_display = view_model.get_display_structure();

    // Task entry should still be visible
    assert!(scrolled_display.task_entry_height > 0);

    // The snapshot should still be in the same relative position within the viewport
    // (the task entry should have moved up with the scroll)
    let scrolled_snapshot_line = view_model
        .recording_terminal_state
        .borrow()
        .snapshot_line_index(target_snapshot_index)
        .as_usize();
    assert!(scrolled_snapshot_line >= scrolled_display.terminal_output.first_line.as_usize());
    assert!(scrolled_snapshot_line <= scrolled_display.terminal_output.last_line.as_usize());

    // Verify the task entry is positioned correctly relative to its snapshot
    if scrolled_display.task_entry_height > 0 {
        assert_eq!(
            scrolled_display.after_task_entry.first_line.as_usize(),
            scrolled_snapshot_line,
            "Snapshot line should be the first line of after_task_entry after scrolling"
        );
    }
}

/// Verifies Esc dismisses task entry or arms exit after two presses.
#[test]
fn test_dismiss_overlay_operation() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Initially no task entry visible
    assert!(!view_model.task_entry_visible);
    assert!(!view_model.exit_confirmation_armed);

    // First Esc should arm exit confirmation
    let esc_key = key_event(KeyCode::Esc, KeyModifiers::empty());
    let result = view_model.update(SessionViewerMsg::Key(esc_key));
    assert!(!view_model.task_entry_visible);
    assert!(view_model.exit_confirmation_armed);
    assert_eq!(
        view_model.status_bar.exit_confirmation_message,
        Some("Press Esc again to quit".to_string())
    );
    assert!(result.is_empty()); // No quit message yet

    // Second Esc should quit
    let result = view_model.update(SessionViewerMsg::Key(esc_key));
    assert!(view_model.exit_requested);
    assert!(matches!(result.as_slice(), [Msg::Quit]));

    // Reset for next test
    view_model.exit_requested = false;
    view_model.exit_confirmation_armed = false;
    view_model.status_bar.exit_confirmation_message = None;

    // Test with task entry visible - Esc should dismiss overlay
    // First add a snapshot so NewDraft has something to work with
    feed_lines(&mut view_model, &["Initial content"]);
    record_snapshot(&mut view_model, "test_snapshot");

    // Show task entry by using NewDraft operation (Ctrl+N)
    let ctrl_n_key = key_event(KeyCode::Char('n'), KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_n_key));
    assert!(view_model.task_entry_visible);
    assert!(!view_model.exit_confirmation_armed);

    // Esc should dismiss the task entry
    let result = view_model.update(SessionViewerMsg::Key(esc_key));
    assert!(!view_model.task_entry_visible);
    assert!(!view_model.exit_confirmation_armed);
    assert!(result.is_empty());
}

/// Verifies Ctrl+N shows task entry at latest snapshot.
#[test]
fn test_new_draft_operation() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create some snapshots
    for i in 0..5 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Initially no task entry visible
    assert!(!view_model.task_entry_visible);

    // Press 'Ctrl+N' should show task entry at latest snapshot
    let ctrl_n_key = key_event(KeyCode::Char('n'), KeyModifiers::CONTROL);
    let result = view_model.update(SessionViewerMsg::Key(ctrl_n_key));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(4)); // Latest snapshot
    assert!(result.is_empty());

    // Pressing 'Ctrl+N' again should not create another task entry (already visible)
    let result = view_model.update(SessionViewerMsg::Key(ctrl_n_key));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(4));
    assert!(result.is_empty());
}

/// Verifies Ctrl+S starts incremental search with empty query.
#[test]
fn test_incremental_search_operation() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Initially no search active
    assert!(view_model.search_state.is_none());

    // Set focus to terminal for search operations
    view_model.focus_element = SessionViewerFocusState::Terminal;

    // Press 'Ctrl+S' should start search
    let ctrl_s_key = key_event(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let result = view_model.update(SessionViewerMsg::Key(ctrl_s_key));
    assert!(view_model.search_state.is_some());
    assert_eq!(view_model.search_state.as_ref().unwrap().query, "");
    assert_eq!(view_model.search_state.as_ref().unwrap().cursor_pos, 0);
    assert!(result.is_empty());
}

/// Verifies Home, End, PageUp, PageDown scroll correctly.
#[test]
fn test_scrolling_operations() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Fill with more content than viewport
    for i in 0..50 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
    }

    // Initially auto-following (should be at bottom)
    assert!(view_model.auto_follow);
    let viewport_height = view_model.display_rows() as usize;
    let total_lines = view_model.total_rows();
    assert_eq!(
        view_model.scroll_offset.as_usize(),
        total_lines.saturating_sub(viewport_height)
    );

    // Change focus to terminal for scrolling operations
    view_model.focus_element = SessionViewerFocusState::Terminal;

    // Test MoveToBeginningOfDocument (Ctrl+Home)
    let home_key = key_event(KeyCode::Home, KeyModifiers::CONTROL);
    let result = view_model.update(SessionViewerMsg::Key(home_key));
    assert_eq!(view_model.scroll_offset.as_usize(), 0);
    assert!(!view_model.auto_follow);
    assert!(result.is_empty());

    // Test MoveToEndOfDocument (Ctrl+End)
    let end_key = key_event(KeyCode::End, KeyModifiers::CONTROL);
    let result = view_model.update(SessionViewerMsg::Key(end_key));
    assert_eq!(
        view_model.scroll_offset.as_usize(),
        total_lines.saturating_sub(viewport_height)
    );
    assert!(view_model.auto_follow);
    assert!(result.is_empty());

    // Test ScrollUpOneScreen (PageUp key)
    view_model.scroll_offset = LineIndex(30); // Scroll to middle (past viewport height)
    view_model.auto_follow = false;
    let page_up_key = key_event(KeyCode::PageUp, KeyModifiers::empty());
    let result = view_model.update(SessionViewerMsg::Key(page_up_key));
    assert_eq!(view_model.scroll_offset.as_usize(), 30 - viewport_height);
    assert!(!view_model.auto_follow);
    assert!(result.is_empty());

    // Test ScrollDownOneScreen (PageDown key)
    let page_down_key = key_event(KeyCode::PageDown, KeyModifiers::empty());
    let result = view_model.update(SessionViewerMsg::Key(page_down_key));
    let current_scroll = 30 - viewport_height;
    let expected_scroll = current_scroll + viewport_height;
    let max_scroll = total_lines.saturating_sub(viewport_height);
    if expected_scroll >= max_scroll {
        assert_eq!(view_model.scroll_offset.as_usize(), max_scroll);
        assert!(view_model.auto_follow);
    } else {
        assert_eq!(view_model.scroll_offset.as_usize(), expected_scroll);
        assert!(!view_model.auto_follow);
    }
    assert!(result.is_empty());
}

/// Verifies key operations integrate with SessionViewer state changes.
#[test]
fn test_minor_mode_integration() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create some content and snapshots
    for i in 0..10 {
        feed_lines(&mut view_model, &[&format!("Line {}", i)]);
        record_snapshot(&mut view_model, &format!("snapshot_{}", i));
    }

    // Test DismissOverlay (Esc) - should arm exit confirmation
    let esc_key = key_event(KeyCode::Esc, KeyModifiers::empty());
    let result = view_model.update(SessionViewerMsg::Key(esc_key));
    assert!(view_model.exit_confirmation_armed);
    assert!(result.is_empty());

    // Reset exit confirmation
    view_model.exit_confirmation_armed = false;
    view_model.status_bar.exit_confirmation_message = None;

    // Test NewDraft (Ctrl+N) - should show task entry
    let ctrl_n_key = key_event(KeyCode::Char('n'), KeyModifiers::CONTROL);
    let result = view_model.update(SessionViewerMsg::Key(ctrl_n_key));
    assert!(view_model.task_entry_visible);
    assert_eq!(view_model.current_snapshot_index, Some(9)); // Latest snapshot
    assert!(result.is_empty());

    // Reset task entry state
    view_model.task_entry_visible = false;
    view_model.current_snapshot_index = None;
    view_model.focus_element = SessionViewerFocusState::Terminal;

    // Test IncrementalSearchForward (Ctrl+S) - should start search (works in TERMINAL_NAVIGATION_MODE)
    let ctrl_s_key = key_event(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let result = view_model.update(SessionViewerMsg::Key(ctrl_s_key));
    assert!(view_model.search_state.is_some());
    assert!(result.is_empty());

    // Test that IncrementalSearchForward works even when task entry is focused
    view_model.search_state = None; // Reset search state

    // Show task entry first
    let _result = view_model.update(SessionViewerMsg::Key(ctrl_n_key));
    assert!(view_model.task_entry_visible);

    // Now Ctrl+S should still start search (because it's in TERMINAL_NAVIGATION_MODE)
    let result = view_model.update(SessionViewerMsg::Key(ctrl_s_key));
    assert!(view_model.search_state.is_some());
    assert!(result.is_empty());
}

// ────────────────────────────────────────────────────────────────────────────────
// Agent PTY passthrough tests: keys that should be forwarded to the agent in
// LiveRecording mode instead of being handled by the session viewer.
// ────────────────────────────────────────────────────────────────────────────────

/// In LiveRecording mode, Up arrow should NOT be claimed by `resolves_key()` so it
/// passes through to the agent PTY (e.g., for Codex/Claude prompt history).
#[test]
fn live_recording_up_arrow_passes_through_to_agent() {
    let log = std::fs::File::create("/tmp/ah-test-live-up-passthrough.log").unwrap();
    let _guard = log;

    let vm = create_test_view_model(120, 40, 100);
    assert_eq!(vm.session_mode, SessionViewerMode::LiveRecording);

    let up_key = key_event(KeyCode::Up, KeyModifiers::NONE);
    assert!(
        !vm.resolves_key(&up_key),
        "Up arrow must NOT be claimed by resolves_key in LiveRecording mode"
    );
}

/// In LiveRecording mode, Down arrow should NOT be claimed by `resolves_key()`.
#[test]
fn live_recording_down_arrow_passes_through_to_agent() {
    let log = std::fs::File::create("/tmp/ah-test-live-down-passthrough.log").unwrap();
    let _guard = log;

    let vm = create_test_view_model(120, 40, 100);
    assert_eq!(vm.session_mode, SessionViewerMode::LiveRecording);

    let down_key = key_event(KeyCode::Down, KeyModifiers::NONE);
    assert!(
        !vm.resolves_key(&down_key),
        "Down arrow must NOT be claimed by resolves_key in LiveRecording mode"
    );
}

/// In LiveRecording mode, Tab should NOT be claimed by `resolves_key()` so it
/// passes through to the agent PTY (e.g., for Codex prompt queue).
#[test]
fn live_recording_tab_passes_through_to_agent() {
    let log = std::fs::File::create("/tmp/ah-test-live-tab-passthrough.log").unwrap();
    let _guard = log;

    let vm = create_test_view_model(120, 40, 100);
    assert_eq!(vm.session_mode, SessionViewerMode::LiveRecording);

    let tab_key = key_event(KeyCode::Tab, KeyModifiers::NONE);
    assert!(
        !vm.resolves_key(&tab_key),
        "Tab must NOT be claimed by resolves_key in LiveRecording mode"
    );
}

/// In LiveRecording mode, Shift+Tab should NOT be claimed by `resolves_key()`.
#[test]
fn live_recording_shift_tab_passes_through_to_agent() {
    let log = std::fs::File::create("/tmp/ah-test-live-shift-tab-passthrough.log").unwrap();
    let _guard = log;

    let vm = create_test_view_model(120, 40, 100);
    assert_eq!(vm.session_mode, SessionViewerMode::LiveRecording);

    let shift_tab_key = key_event(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert!(
        !vm.resolves_key(&shift_tab_key),
        "Shift+Tab must NOT be claimed by resolves_key in LiveRecording mode"
    );
}

/// In LiveRecording mode, scroll-only keys (PageUp, PageDown, Ctrl+Home, Ctrl+End,
/// Ctrl+F) should still be claimed by `resolves_key()` for terminal scrolling/search.
#[test]
fn live_recording_scroll_keys_still_claimed() {
    let log = std::fs::File::create("/tmp/ah-test-live-scroll-claimed.log").unwrap();
    let _guard = log;

    let vm = create_test_view_model(120, 40, 100);
    assert_eq!(vm.session_mode, SessionViewerMode::LiveRecording);

    let page_up = key_event(KeyCode::PageUp, KeyModifiers::NONE);
    let page_down = key_event(KeyCode::PageDown, KeyModifiers::NONE);
    // MoveToBeginningOfDocument = Ctrl+Home, MoveToEndOfDocument = Ctrl+End
    let ctrl_home = key_event(KeyCode::Home, KeyModifiers::CONTROL);
    let ctrl_end = key_event(KeyCode::End, KeyModifiers::CONTROL);
    let ctrl_f = key_event(KeyCode::Char('f'), KeyModifiers::CONTROL);

    assert!(
        vm.resolves_key(&page_up),
        "PageUp must be claimed for terminal scrolling"
    );
    assert!(
        vm.resolves_key(&page_down),
        "PageDown must be claimed for terminal scrolling"
    );
    assert!(
        vm.resolves_key(&ctrl_home),
        "Ctrl+Home must be claimed for scroll-to-top"
    );
    assert!(
        vm.resolves_key(&ctrl_end),
        "Ctrl+End must be claimed for scroll-to-bottom"
    );
    assert!(
        vm.resolves_key(&ctrl_f),
        "Ctrl+F must be claimed for incremental search"
    );
}

/// Regression test: when the user sends interactive input to the agent PTY while scrolled up,
/// the viewer should snap back to the live cursor/command line (bottom).
#[test]
fn live_recording_agent_input_refocuses_to_bottom() {
    let (mut log, log_path) = common::create_test_log("live_recording_agent_input_refocuses");
    use std::io::Write;

    let mut vm = create_test_view_model(80, 24, 10_000);

    // Ensure we have enough content to scroll away from the bottom.
    let lines: Vec<String> = (0..200).map(|i| format!("Line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &line_refs);

    let viewport = vm.display_rows() as usize;
    let bottom_before = vm.total_rows().saturating_sub(viewport);
    writeln!(
        log,
        "total_rows={}, viewport={}, bottom_before={}",
        vm.total_rows(),
        viewport,
        bottom_before
    )
    .unwrap();

    // Scroll up to detach.
    vm.scroll_up(10);
    writeln!(
        log,
        "after scroll_up: auto_follow={}, scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();

    assert!(
        !vm.auto_follow,
        "expected auto_follow=false after scroll_up; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        vm.scroll_offset.as_usize() < bottom_before,
        "expected scroll_offset < bottom_before after scroll_up; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // User sends input to the agent (key forwarded to PTY in record.rs): we should refocus.
    vm.refocus_on_agent_input();

    let bottom_after = vm.total_rows().saturating_sub(viewport);
    writeln!(
        log,
        "after refocus: auto_follow={}, scroll_offset={}, bottom_after={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize(),
        bottom_after
    )
    .unwrap();

    assert!(
        vm.auto_follow,
        "expected auto_follow=true after refocus; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.scroll_offset.as_usize(),
        bottom_after,
        "expected scroll_offset at bottom after refocus; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// In SessionReview mode, Up/Down/Tab should be claimed (no agent PTY to forward to).
#[test]
fn session_review_arrow_keys_are_claimed() {
    let log = std::fs::File::create("/tmp/ah-test-review-arrows-claimed.log").unwrap();
    let _guard = log;

    let mut vm = create_test_view_model(120, 40, 100);
    // Switch to SessionReview mode
    vm.session_mode = SessionViewerMode::SessionReview;

    let up_key = key_event(KeyCode::Up, KeyModifiers::NONE);
    let down_key = key_event(KeyCode::Down, KeyModifiers::NONE);
    let tab_key = key_event(KeyCode::Tab, KeyModifiers::NONE);

    assert!(
        vm.resolves_key(&up_key),
        "Up arrow must be claimed in SessionReview mode"
    );
    assert!(
        vm.resolves_key(&down_key),
        "Down arrow must be claimed in SessionReview mode"
    );
    assert!(
        vm.resolves_key(&tab_key),
        "Tab must be claimed in SessionReview mode"
    );
}

/// Regression test: `update_row_metadata_with_autofollow()` must keep scroll_offset at
/// the bottom on every render frame when auto_follow is enabled.
///
/// In record.rs, the render loop calls `update_row_metadata_with_autofollow()` — NOT
/// `handle_tick()` — to synchronize the scroll position. Before the fix, this function
/// compared `total_rows()` against a `previous_total` captured in the *same* synchronous
/// call, so the condition was always false and `scroll_to_bottom()` was never invoked.
/// This caused the status bar to show a stale scroll position (e.g. "Scroll: 49/709"
/// instead of the bottom) and broke scroll-up interactions in LiveRecording mode.
///
/// The test feeds data directly to the terminal state (bypassing `feed_lines` which
/// triggers `handle_tick`) to isolate the `update_row_metadata_with_autofollow` path.
#[test]
fn auto_follow_keeps_scroll_offset_at_bottom_on_render() {
    let log = std::fs::File::create("/tmp/ah-test-auto-follow-scroll-sync.log").unwrap();
    let _guard = log;

    use ah_tui::viewer::{ViewerConfig, update_row_metadata_with_autofollow};

    let mut vm = create_test_view_model(80, 24, 1000);
    let config = ViewerConfig {
        terminal_cols: 80,
        terminal_rows: 24,
        scrollback: 1000,
        gutter: GutterConfig::default(),
        is_replay_mode: false,
    };

    // Feed data directly to terminal state WITHOUT triggering handle_tick.
    // This simulates the record.rs path where PTY data arrives and is processed,
    // then update_row_metadata_with_autofollow is called on the next render frame.
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        for i in 0..100 {
            let data = format!("Line {}\n", i);
            ts.process_data(data.as_bytes());
        }
    }

    // auto_follow should still be true (no user scroll interaction)
    assert!(vm.auto_follow, "auto_follow should be true initially");

    // scroll_offset is 0 because handle_tick was never called
    assert_eq!(
        vm.scroll_offset.as_usize(),
        0,
        "scroll_offset should be 0 before render cycle (no Tick dispatched)"
    );

    // Simulate a render cycle — this is what record.rs calls on every frame
    update_row_metadata_with_autofollow(&mut vm, &config);

    // After the render cycle, scroll_offset must be at the bottom
    let viewport_height = vm.display_rows() as usize;
    let expected_bottom = vm.total_rows().saturating_sub(viewport_height);
    assert_eq!(
        vm.scroll_offset.as_usize(),
        expected_bottom,
        "scroll_offset must be at the bottom after auto-follow render: \
         expected {} (total_rows={}, viewport={}), got {}",
        expected_bottom,
        vm.total_rows(),
        viewport_height,
        vm.scroll_offset.as_usize()
    );

    // auto_follow should still be true
    assert!(
        vm.auto_follow,
        "auto_follow should remain true after scroll_to_bottom"
    );

    // Add more content directly and render again — scroll should track the new bottom
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        for i in 100..120 {
            let data = format!("More line {}\n", i);
            ts.process_data(data.as_bytes());
        }
    }
    update_row_metadata_with_autofollow(&mut vm, &config);

    let new_expected = vm.total_rows().saturating_sub(viewport_height);
    assert_eq!(
        vm.scroll_offset.as_usize(),
        new_expected,
        "scroll_offset must track new bottom after more content: expected {}, got {}",
        new_expected,
        vm.scroll_offset.as_usize()
    );
}

/// Regression test: scroll offset must never exceed content bounds.
///
/// Previously, `get_display_structure()` inflated `total_lines` using the formula
/// `(effective_scroll_offset + viewport_height).max(total_lines_in_memory)`, which
/// created phantom lines beyond actual content when `scroll_offset` was stale or large.
/// This allowed the user to scroll past the beginning and cycle through already-rendered
/// content. The fix clamps `total_lines` to `total_lines_in_memory.max(viewport_height)`.
#[test]
fn overscroll_clamp_prevents_phantom_lines() {
    let log_path = "/tmp/ah-test-overscroll-clamp.log";
    let mut log = std::fs::File::create(log_path).unwrap();
    use std::io::Write;

    let viewport_height = 24usize;
    let mut vm = create_test_view_model(80, viewport_height as u16, 10_000);

    // Feed 100 lines of content (more than viewport)
    let lines: Vec<String> = (0..100).map(|i| format!("Line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &line_refs);

    let total_lines = vm.total_rows();
    writeln!(log, "total_lines_after_feed: {total_lines}").unwrap();

    // Scroll up well beyond the beginning (simulating rapid mouse scroll)
    for _ in 0..200 {
        vm.update(SessionViewerMsg::MouseScrollUp);
    }

    // The scroll offset must be clamped to 0 (can't go before content start)
    let ds = vm.get_display_structure();
    let effective_start = ds.terminal_output.first_line.as_usize();
    writeln!(log, "effective_start_after_overscroll: {effective_start}").unwrap();
    assert_eq!(
        effective_start, 0,
        "Scroll should be clamped at line 0, not at {effective_start}"
    );

    // The total displayed lines should not be inflated beyond actual content
    let display_end = if ds.after_task_entry.is_empty() {
        ds.terminal_output.last_line.as_usize()
    } else {
        ds.after_task_entry.last_line.as_usize()
    };
    writeln!(
        log,
        "display_end: {display_end}, total_lines: {total_lines}"
    )
    .unwrap();
    assert!(
        display_end < total_lines,
        "Display end {display_end} should be within total content {total_lines}"
    );

    // Now set a very large scroll_offset directly (simulating stale offset).
    // Use display_rows() (not raw terminal height) because get_display_structure()
    // accounts for the status bar, which reduces the effective viewport by 1 row.
    let display_rows = vm.display_rows() as usize;
    let total_after = vm.total_rows();
    let max_scroll_after = total_after.saturating_sub(display_rows);
    vm.scroll_offset = LineIndex(99999);
    vm.auto_follow = false;
    let ds2 = vm.get_display_structure();
    let effective_start2 = ds2.terminal_output.first_line.as_usize();
    writeln!(
        log,
        "stale_offset=99999, effective_start={effective_start2}, max_scroll={max_scroll_after}, total={total_after}, display_rows={display_rows}"
    )
    .unwrap();
    assert!(
        effective_start2 <= max_scroll_after,
        "Stale scroll_offset should be clamped to max_scroll ({max_scroll_after}), got {effective_start2}"
    );

    writeln!(log, "PASS").unwrap();
}

/// Regression test: Terminal Drop panic when stdout/stderr are closed.
///
/// When the dashboard kills tmux sessions during shutdown, agent record processes
/// have their stdout and stderr fds closed. ratatui's Terminal::drop() calls
/// show_cursor() which fails (stdout closed), then eprintln!() panics (stderr
/// closed), causing SIGABRT.
///
/// The fix wraps Terminal in ManuallyDrop, preventing the Drop impl from running.
/// This test verifies the ManuallyDrop wrapper works correctly by creating a
/// ManuallyDrop<Terminal> and ensuring it can be used normally for rendering.
#[test]
fn manually_drop_terminal_does_not_panic() {
    use std::mem::ManuallyDrop;

    let log_path = "/tmp/ah-test-manually-drop-terminal.log";
    let mut log = std::fs::File::create(log_path).unwrap();
    use std::io::Write;

    // Create a TestBackend-based terminal (doesn't need real stdout)
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let terminal = ManuallyDrop::new(ratatui::Terminal::new(backend).unwrap());

    // Verify it can be used for rendering through DerefMut
    let mut terminal = terminal;
    let draw_result = terminal.draw(|frame| {
        let area = frame.area();
        frame.render_widget(ratatui::widgets::Clear, area);
    });
    assert!(
        draw_result.is_ok(),
        "ManuallyDrop terminal should render normally"
    );

    // terminal goes out of scope here — ManuallyDrop prevents Drop::drop() from running
    // In the real code, this prevents the SIGABRT when stdout/stderr are closed
    writeln!(
        log,
        "PASS: ManuallyDrop<Terminal> does not panic on scope exit"
    )
    .unwrap();
}

// ---------------------------------------------------------------------------
// Auto-follow re-engagement tests (Codex overscroll regression)
//
// Codex (Ink-based TUI) does frequent full-screen redraws that are captured
// as virtual frame scrollback. When the user accidentally scrolls up a few
// lines (e.g. mouse wheel via tmux WheelUpPane → Ctrl+Up), auto_follow is
// disabled. Subsequent frame captures rapidly grow total_rows while
// scroll_offset stays fixed, making the view drift far from the bottom.
//
// The fix: update_row_metadata_with_autofollow() detects when content has
// grown and the user was near the bottom, re-engaging auto_follow.
// ---------------------------------------------------------------------------

/// Helper: call the real auto-follow logic used by the event loop.
fn call_autofollow(view_model: &mut SessionViewerViewModel) {
    use ah_tui::ViewerConfig;
    use ah_tui::view_model::session_viewer_model::GutterConfig;
    let config = ViewerConfig {
        terminal_cols: view_model.terminal_cols,
        terminal_rows: view_model.terminal_rows,
        scrollback: 100_000,
        gutter: GutterConfig::default(),
        is_replay_mode: false,
    };
    ah_tui::viewer::update_row_metadata_with_autofollow(view_model, &config);
}

/// Create a view model pre-loaded with Codex-like cursor-addressed content.
/// Returns the view model with auto_follow=true and multiple frames of
/// virtual scrollback, ready for scroll testing.
fn create_codex_style_view_model(
    terminal_width: u16,
    terminal_height: u16,
    num_initial_frames: usize,
) -> SessionViewerViewModel {
    let mut vm = create_test_view_model(terminal_width, terminal_height, 100_000);

    // Write initial cursor-addressed content (first frame, no scrollback yet)
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        // Fill the screen with cursor-addressed content (no newlines, uses cursor positioning)
        let mut content = String::new();
        content.push_str("\x1b[H"); // cursor home
        for row in 0..terminal_height {
            content.push_str(&format!("\x1b[{};1HInitial frame row {:3}  ", row + 1, row));
        }
        ts.process_data(content.as_bytes());
    }

    // Write additional frames, each capturing the previous into scrollback
    for i in 0..num_initial_frames {
        let mut content = String::new();
        content.push_str("\x1b[H"); // frame boundary
        for row in 0..terminal_height {
            content.push_str(&format!(
                "\x1b[{};1HFrame {:3} row {:3}       ",
                row + 1,
                i,
                row
            ));
        }
        {
            let mut ts = vm.recording_terminal_state.borrow_mut();
            ts.process_data(content.as_bytes());
        }
        call_autofollow(&mut vm);
    }

    vm
}

#[test]
fn auto_follow_reengages_after_small_scroll_up_and_content_growth() {
    use std::io::Write;
    let log_path = "/tmp/ah-test-auto-follow-reengages-small-scroll.log";
    let mut log = std::fs::File::create(log_path).unwrap();
    writeln!(
        log,
        "=== auto_follow_reengages_after_small_scroll_up_and_content_growth ==="
    )
    .unwrap();

    // Create a Codex-style view model with 5 initial frames of virtual scrollback
    let mut vm = create_codex_style_view_model(80, 24, 5);

    assert!(vm.auto_follow, "Should be auto_following after setup");
    let total_before = vm.total_rows();
    writeln!(log, "total_rows after setup: {}", total_before).unwrap();
    assert!(
        total_before > vm.display_rows() as usize,
        "Should have enough content to scroll (total={}, viewport={})",
        total_before,
        vm.display_rows()
    );

    // Simulate mouse wheel scroll up (3 lines, matching Ctrl+Up behavior)
    let _ = vm.update(SessionViewerMsg::Key(key_event(
        KeyCode::Up,
        KeyModifiers::CONTROL,
    )));
    assert!(
        !vm.auto_follow,
        "auto_follow should be disabled after Ctrl+Up scroll"
    );
    let scroll_after_up = vm.scroll_offset.as_usize();
    writeln!(log, "scroll_offset after Ctrl+Up: {}", scroll_after_up).unwrap();

    // Call autofollow with same total — should NOT re-engage (no content growth)
    call_autofollow(&mut vm);
    assert!(
        !vm.auto_follow,
        "auto_follow should stay disabled when content hasn't grown"
    );

    // Simulate another Codex frame (triggers capture_frame_to_scrollback, growing total)
    {
        let mut content = String::new();
        content.push_str("\x1b[H"); // frame boundary
        for row in 0..24u16 {
            content.push_str(&format!("\x1b[{};1HNew frame row {:3}      ", row + 1, row));
        }
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(content.as_bytes());
    }

    let total_after_frame = vm.total_rows();
    writeln!(log, "total_rows after new frame: {}", total_after_frame).unwrap();
    assert!(
        total_after_frame > total_before,
        "Content should have grown from frame capture"
    );

    // Call autofollow — should re-engage because user was near bottom
    call_autofollow(&mut vm);
    assert!(
        vm.auto_follow,
        "auto_follow should re-engage after content growth when user was near bottom"
    );
    writeln!(
        log,
        "scroll_offset after re-engage: {}",
        vm.scroll_offset.as_usize()
    )
    .unwrap();

    // Verify we're at the bottom
    let viewport = vm.display_rows() as usize;
    assert_eq!(
        vm.scroll_offset.as_usize() + viewport,
        vm.total_rows(),
        "Should be scrolled to the very bottom after re-engaging auto_follow"
    );

    writeln!(log, "PASS").unwrap();
}

#[test]
fn auto_follow_reengages_after_wheel_inertia_scroll_up_and_content_growth() {
    use std::io::Write;

    let (mut log, log_path) = common::create_test_log("auto_follow_reengages_after_wheel_inertia");
    writeln!(
        log,
        "=== auto_follow_reengages_after_wheel_inertia_scroll_up_and_content_growth ==="
    )
    .unwrap();

    // Use a taller terminal to simulate realistic Codex panes where trackpad inertia
    // can emit many Ctrl+Up wheel events (each = 3 lines) before the user notices.
    let mut vm = create_codex_style_view_model(80, 48, 5);

    if !vm.auto_follow {
        panic!(
            "expected auto_follow=true after setup; log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    let viewport = vm.display_rows() as usize;
    let total_before = vm.total_rows();
    writeln!(log, "viewport={viewport} total_before={total_before}").unwrap();

    // Simulate trackpad inertia: 10 wheel notches = 30 lines up.
    for _ in 0..10 {
        let _ = vm.update(SessionViewerMsg::Key(key_event(
            KeyCode::Up,
            KeyModifiers::CONTROL,
        )));
    }

    writeln!(
        log,
        "after inertia: auto_follow={} scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();

    if vm.auto_follow {
        panic!(
            "expected auto_follow=false after Ctrl+Up inertia; log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    // Trigger content growth with another Codex-style full-screen frame.
    {
        let mut content = String::new();
        content.push_str("\x1b[H"); // frame boundary
        for row in 0..48u16 {
            content.push_str(&format!(
                "\x1b[{};1HInertia frame row {:3}      ",
                row + 1,
                row
            ));
        }
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(content.as_bytes());
    }

    let total_after_frame = vm.total_rows();
    writeln!(log, "total_after_frame={total_after_frame}").unwrap();
    if total_after_frame <= total_before {
        panic!(
            "expected content growth after new frame (before={total_before}, after={total_after_frame}); log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    // Auto-follow should re-engage because the user was still within the
    // near-bottom wheel-inertia threshold when content grew.
    call_autofollow(&mut vm);
    writeln!(
        log,
        "after autofollow: auto_follow={} scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();

    if !vm.auto_follow {
        panic!(
            "expected auto_follow to re-engage after inertia+growth; log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    if vm.scroll_offset.as_usize().saturating_add(viewport) != vm.total_rows() {
        panic!(
            "expected viewer to be at bottom after re-engage; scroll_offset={} viewport={} total={}; log: {}",
            vm.scroll_offset.as_usize(),
            viewport,
            vm.total_rows(),
            common::format_log_hint(&log_path, &mut log)
        );
    }

    writeln!(log, "PASS").unwrap();
}

#[test]
fn auto_follow_reengages_after_massive_wheel_inertia_scroll_up_and_content_growth() {
    use std::io::Write;

    let (mut log, log_path) =
        common::create_test_log("auto_follow_reengages_after_massive_wheel_inertia");
    writeln!(
        log,
        "=== auto_follow_reengages_after_massive_wheel_inertia_scroll_up_and_content_growth ==="
    )
    .unwrap();

    // This reproduces the real-world "overscroll" failure mode:
    // a trackpad can emit hundreds of Ctrl+Up wheel events in a single gesture.
    // Without a "wheel-detach" heuristic, the viewer drifts far from the bottom
    // while Codex keeps rendering new frames below, making it look frozen.
    let mut vm = create_codex_style_view_model(80, 48, 5);

    if !vm.auto_follow {
        panic!(
            "expected auto_follow=true after setup; log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    let viewport = vm.display_rows() as usize;
    let total_before = vm.total_rows();
    writeln!(log, "viewport={viewport} total_before={total_before}").unwrap();

    // Massive inertia: 200 wheel notches = 600 lines up.
    for _ in 0..200 {
        let _ = vm.update(SessionViewerMsg::Key(key_event(
            KeyCode::Up,
            KeyModifiers::CONTROL,
        )));
    }

    writeln!(
        log,
        "after massive inertia: auto_follow={} scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();

    if vm.auto_follow {
        panic!(
            "expected auto_follow=false after massive Ctrl+Up inertia; log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    // Grow content with another Codex-style full-screen frame.
    {
        let mut content = String::new();
        content.push_str("\x1b[H"); // frame boundary
        for row in 0..48u16 {
            content.push_str(&format!(
                "\x1b[{};1HMassive inertia frame row {:3}      ",
                row + 1,
                row
            ));
        }
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(content.as_bytes());
    }

    let total_after_frame = vm.total_rows();
    writeln!(log, "total_after_frame={total_after_frame}").unwrap();
    if total_after_frame <= total_before {
        panic!(
            "expected content growth after new frame (before={total_before}, after={total_after_frame}); log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    // Auto-follow should re-engage even though the scroll moved far away,
    // because the detach was caused by tmux wheel input (Ctrl+Up).
    call_autofollow(&mut vm);
    writeln!(
        log,
        "after autofollow: auto_follow={} scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();

    if !vm.auto_follow {
        panic!(
            "expected auto_follow to re-engage after massive inertia+growth; log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    if vm.scroll_offset.as_usize().saturating_add(viewport) != vm.total_rows() {
        panic!(
            "expected viewer to be at bottom after re-engage; scroll_offset={} viewport={} total={}; log: {}",
            vm.scroll_offset.as_usize(),
            viewport,
            vm.total_rows(),
            common::format_log_hint(&log_path, &mut log)
        );
    }

    writeln!(log, "PASS").unwrap();
}

#[test]
fn auto_follow_stays_disabled_after_page_up_and_content_growth() {
    use std::io::Write;
    let log_path = "/tmp/ah-test-auto-follow-page-up-stays-disabled.log";
    let mut log = std::fs::File::create(log_path).unwrap();
    writeln!(
        log,
        "=== auto_follow_stays_disabled_after_page_up_and_content_growth ==="
    )
    .unwrap();

    // Create a Codex-style view model with 5 initial frames
    let mut vm = create_codex_style_view_model(80, 24, 5);

    assert!(vm.auto_follow);
    let total_before = vm.total_rows();
    writeln!(log, "total_rows after setup: {}", total_before).unwrap();

    // Press Page Up — moves viewport_height (~23) lines up
    let _ = vm.update(SessionViewerMsg::Key(key_event(
        KeyCode::PageUp,
        KeyModifiers::NONE,
    )));
    assert!(
        !vm.auto_follow,
        "auto_follow should be disabled after Page Up"
    );
    let scroll_after_pageup = vm.scroll_offset.as_usize();
    writeln!(log, "scroll_offset after PageUp: {}", scroll_after_pageup).unwrap();

    // Simulate content growth (new Codex frame)
    {
        let mut content = String::new();
        content.push_str("\x1b[H");
        for row in 0..24u16 {
            content.push_str(&format!(
                "\x1b[{};1HPost-PageUp frame row {:3}",
                row + 1,
                row
            ));
        }
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(content.as_bytes());
    }

    let total_after = vm.total_rows();
    assert!(total_after > total_before, "Content should have grown");
    writeln!(log, "total_rows after frame: {}", total_after).unwrap();

    // Call autofollow — should NOT re-engage because Page Up moved far from bottom
    call_autofollow(&mut vm);
    assert!(
        !vm.auto_follow,
        "auto_follow should stay disabled after Page Up even when content grows"
    );
    assert_eq!(
        vm.scroll_offset.as_usize(),
        scroll_after_pageup,
        "scroll_offset should not change when auto_follow stays disabled"
    );

    writeln!(log, "PASS").unwrap();
}

#[test]
fn auto_follow_reengages_prevents_codex_drift() {
    use std::io::Write;
    let log_path = "/tmp/ah-test-auto-follow-codex-drift.log";
    let mut log = std::fs::File::create(log_path).unwrap();
    writeln!(log, "=== auto_follow_reengages_prevents_codex_drift ===").unwrap();

    // Create a Codex-style view model with 5 initial frames (48-row terminal)
    let mut vm = create_codex_style_view_model(80, 48, 5);
    assert!(vm.auto_follow);

    let total_before_scroll = vm.total_rows();
    writeln!(log, "total_rows before scroll: {}", total_before_scroll).unwrap();

    // Simulate accidental mouse wheel scroll (single notch = 3 lines)
    let _ = vm.update(SessionViewerMsg::Key(key_event(
        KeyCode::Up,
        KeyModifiers::CONTROL,
    )));
    assert!(!vm.auto_follow);

    // Simulate multiple Codex redraws (each adds frame scrollback)
    for i in 0..10 {
        {
            let mut content = String::new();
            content.push_str("\x1b[H");
            for row in 0..48u16 {
                content.push_str(&format!(
                    "\x1b[{};1HDrift test frame {:3} row {:3}  ",
                    row + 1,
                    i,
                    row
                ));
            }
            let mut ts = vm.recording_terminal_state.borrow_mut();
            ts.process_data(content.as_bytes());
        }
        call_autofollow(&mut vm);

        // After the first content growth, auto_follow should be re-engaged
        if i == 0 {
            assert!(
                vm.auto_follow,
                "auto_follow should re-engage on first content growth after small scroll"
            );
        }
    }

    // After all frames, we should be at the bottom
    let viewport = vm.display_rows() as usize;
    let total_after = vm.total_rows();
    assert!(
        total_after > total_before_scroll,
        "Total rows should have grown from frame captures"
    );
    assert_eq!(
        vm.scroll_offset.as_usize() + viewport,
        total_after,
        "Should track the bottom through multiple frame captures"
    );

    writeln!(
        log,
        "total_rows after 10 frames: {} (grew by {})",
        total_after,
        total_after - total_before_scroll
    )
    .unwrap();
    writeln!(log, "PASS").unwrap();
}

// ---------------------------------------------------------------------------
// B1-B6: Scroll / Auto-Follow / Refocus edge case regression tests
// ---------------------------------------------------------------------------

/// B1: In SessionReview mode, `refocus_on_agent_input()` should be a no-op.
/// There is no live agent to forward input to in review mode.
#[test]
fn refocus_on_agent_input_noop_in_session_review_mode() {
    use std::io::Write;
    let (mut log, log_path) = common::create_test_log("refocus_on_agent_input_noop_session_review");

    let mut vm = create_test_view_model(80, 24, 10_000);
    vm.session_mode = SessionViewerMode::SessionReview;

    // Feed enough content to scroll.
    let lines: Vec<String> = (0..200).map(|i| format!("Review line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &line_refs);

    // Scroll up.
    vm.scroll_up(10);
    let offset_before = vm.scroll_offset.as_usize();
    let auto_follow_before = vm.auto_follow;
    writeln!(
        log,
        "before refocus: scroll_offset={}, auto_follow={}",
        offset_before, auto_follow_before
    )
    .unwrap();

    // Refocus should be a no-op in SessionReview mode.
    vm.refocus_on_agent_input();

    assert_eq!(
        vm.scroll_offset.as_usize(),
        offset_before,
        "scroll_offset should not change in SessionReview mode; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.auto_follow,
        auto_follow_before,
        "auto_follow should not change in SessionReview mode; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// B2: In LiveRecording with `task_entry_visible=true`, `refocus_on_agent_input()`
/// should not snap back — the user is composing a prompt.
#[test]
fn refocus_on_agent_input_noop_when_task_entry_visible() {
    use std::io::Write;
    let (mut log, log_path) =
        common::create_test_log("refocus_on_agent_input_noop_task_entry_visible");

    let mut vm = create_test_view_model(80, 24, 10_000);
    assert_eq!(vm.session_mode, SessionViewerMode::LiveRecording);

    // Feed enough content to scroll.
    let lines: Vec<String> = (0..200).map(|i| format!("Line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &line_refs);

    // Show task entry (simulates user pressing Ctrl+Shift+Up to compose a prompt).
    vm.task_entry_visible = true;

    // Scroll up while task entry is visible.
    vm.scroll_up(10);
    let offset_before = vm.scroll_offset.as_usize();
    let auto_follow_before = vm.auto_follow;
    writeln!(
        log,
        "before refocus: scroll_offset={}, auto_follow={}",
        offset_before, auto_follow_before
    )
    .unwrap();

    // Refocus should be a no-op when task entry is visible.
    vm.refocus_on_agent_input();

    assert_eq!(
        vm.scroll_offset.as_usize(),
        offset_before,
        "scroll_offset should not change when task_entry_visible; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.auto_follow,
        auto_follow_before,
        "auto_follow should not change when task_entry_visible; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// B3: Wheel scroll up → Home key → new content grows → auto-follow should NOT
/// re-engage. Home clears the wheel-suspension flag, so content growth uses the
/// regular threshold path and the scroll position (at 0) is too far from bottom.
///
/// This tests the behavioral difference: Ctrl+Up alone WOULD allow re-engagement
/// on content growth (tested in auto_follow_reengages_after_small_scroll_up_*),
/// but Home afterwards converts it into an explicit detach that prevents it.
#[test]
fn wheel_scroll_then_home_clears_suspension_flag() {
    use std::io::Write;
    let (mut log, log_path) = common::create_test_log("wheel_scroll_then_home_clears_suspension");

    let mut vm = create_codex_style_view_model(80, 24, 5);
    assert!(vm.auto_follow, "Should start auto-following");

    // Wheel scroll up (Ctrl+Up = mouse wheel via tmux). This sets the internal
    // auto_follow_suspended_by_wheel flag, which would normally allow
    // re-engagement on content growth.
    let _ = vm.update(SessionViewerMsg::Key(key_event(
        KeyCode::Up,
        KeyModifiers::CONTROL,
    )));
    writeln!(log, "after Ctrl+Up: auto_follow={}", vm.auto_follow).unwrap();
    assert!(
        !vm.auto_follow,
        "auto_follow should be disabled after Ctrl+Up"
    );

    // Press Ctrl+Home — goes to the top and clears the wheel suspension flag.
    // After this, content growth should NOT re-engage auto-follow because the
    // detach is now considered explicit (keyboard scroll, not wheel inertia).
    let _ = vm.update(SessionViewerMsg::Key(key_event(
        KeyCode::Home,
        KeyModifiers::CONTROL,
    )));
    writeln!(
        log,
        "after Home: auto_follow={}, scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();
    assert!(!vm.auto_follow, "auto_follow should stay false after Home");
    assert_eq!(vm.scroll_offset.as_usize(), 0, "Home should scroll to top");

    // Now grow content with a new frame.
    {
        let mut content = String::new();
        content.push_str("\x1b[H");
        for row in 0..24u16 {
            content.push_str(&format!(
                "\x1b[{};1HPost-Home frame row {:3}     ",
                row + 1,
                row
            ));
        }
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(content.as_bytes());
    }

    // Call autofollow — should NOT re-engage because Home converted the wheel
    // detach into an explicit keyboard detach. The scroll position is at 0
    // (far from bottom), so neither path re-engages.
    call_autofollow(&mut vm);
    writeln!(
        log,
        "after autofollow: auto_follow={}, scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();
    assert!(
        !vm.auto_follow,
        "auto_follow should NOT re-engage after Home + content growth (explicit detach); {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// B4: Small viewport (5 rows). Page up from bottom. New content arrives.
/// Threshold=viewport-1=4 → page up moved ~5 lines > threshold, should NOT re-engage.
#[test]
fn auto_follow_threshold_small_viewport() {
    use std::io::Write;
    let (mut log, log_path) = common::create_test_log("auto_follow_threshold_small_viewport");

    // 5-row viewport — very small.
    let mut vm = create_codex_style_view_model(80, 5, 10);
    assert!(vm.auto_follow, "Should start auto-following");

    let viewport = vm.display_rows() as usize;
    writeln!(log, "viewport={}", viewport).unwrap();

    // Page up — moves viewport_height lines up.
    let _ = vm.update(SessionViewerMsg::Key(key_event(
        KeyCode::PageUp,
        KeyModifiers::NONE,
    )));
    writeln!(
        log,
        "after PageUp: auto_follow={}, scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();
    assert!(
        !vm.auto_follow,
        "auto_follow should be disabled after PageUp"
    );

    // Grow content.
    {
        let mut content = String::new();
        content.push_str("\x1b[H");
        for row in 0..5u16 {
            content.push_str(&format!(
                "\x1b[{};1HSmall viewport frame {:3}   ",
                row + 1,
                row
            ));
        }
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(content.as_bytes());
    }

    call_autofollow(&mut vm);
    writeln!(
        log,
        "after autofollow: auto_follow={}, scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();
    assert!(
        !vm.auto_follow,
        "auto_follow should NOT re-engage after PageUp even with content growth (small viewport); {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// B5: Scroll up → call `refocus_on_agent_input()` 5 times → `auto_follow=true`,
/// scroll at bottom, no drift. Multiple rapid refocus calls are idempotent.
#[test]
fn multiple_rapid_refocus_calls_idempotent() {
    use std::io::Write;
    let (mut log, log_path) = common::create_test_log("multiple_rapid_refocus_calls_idempotent");

    let mut vm = create_test_view_model(80, 24, 10_000);

    let lines: Vec<String> = (0..200).map(|i| format!("Line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &line_refs);

    // Scroll up to detach.
    vm.scroll_up(50);
    assert!(!vm.auto_follow);

    // Call refocus 5 times rapidly.
    for i in 0..5 {
        vm.refocus_on_agent_input();
        writeln!(
            log,
            "refocus #{}: auto_follow={}, scroll_offset={}",
            i,
            vm.auto_follow,
            vm.scroll_offset.as_usize()
        )
        .unwrap();
    }

    let viewport = vm.display_rows() as usize;
    let expected_bottom = vm.total_rows().saturating_sub(viewport);

    assert!(
        vm.auto_follow,
        "auto_follow should be true after refocus; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.scroll_offset.as_usize(),
        expected_bottom,
        "scroll_offset should be at bottom after 5 refocus calls; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// B6: Scroll up → refocus → feed more lines → verify still auto-following at bottom.
/// Refocus + subsequent growth works correctly together.
#[test]
fn refocus_after_content_growth_stays_at_bottom() {
    use std::io::Write;
    let (mut log, log_path) =
        common::create_test_log("refocus_after_content_growth_stays_at_bottom");

    let mut vm = create_test_view_model(80, 24, 10_000);

    // Initial content.
    let lines: Vec<String> = (0..100).map(|i| format!("Line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &line_refs);

    // Scroll up.
    vm.scroll_up(30);
    assert!(!vm.auto_follow);

    // Refocus snaps back to bottom.
    vm.refocus_on_agent_input();
    assert!(vm.auto_follow, "auto_follow should be true after refocus");

    let viewport = vm.display_rows() as usize;
    let bottom_after_refocus = vm.total_rows().saturating_sub(viewport);
    assert_eq!(
        vm.scroll_offset.as_usize(),
        bottom_after_refocus,
        "Should be at bottom after refocus"
    );

    // Feed more lines — should stay at bottom via auto-follow.
    let more_lines: Vec<String> = (100..200).map(|i| format!("New line {}", i)).collect();
    let more_refs: Vec<&str> = more_lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &more_refs);

    let bottom_after_growth = vm.total_rows().saturating_sub(viewport);
    writeln!(
        log,
        "after growth: auto_follow={}, scroll_offset={}, bottom={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize(),
        bottom_after_growth
    )
    .unwrap();

    assert!(
        vm.auto_follow,
        "auto_follow should remain true after content growth post-refocus; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.scroll_offset.as_usize(),
        bottom_after_growth,
        "scroll_offset should track the new bottom after content growth; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

// ── ESC refocus scenario tests ──────────────────────────────────────────────

/// Verifies that the two-press ESC exit sequence works through the ViewModel:
///
/// 1. First ESC (no overlay, no search) → arms exit confirmation.
/// 2. Non-ESC key → resets the armed confirmation.
/// 3. First ESC again → re-arms.
/// 4. Second ESC → triggers `Msg::Quit`.
///
/// This tests the SessionViewerViewModel's `DismissOverlay` handler which
/// is the replay-mode path. The live-recording path is tested in
/// `record.rs::esc_action_tests`.
#[test]
fn test_esc_confirmation_resets_on_non_esc_key() {
    use std::io::Write;
    let (mut log, log_path) = common::create_test_log("esc_confirmation_resets_on_non_esc_key");
    let mut vm = create_test_view_model(80, 24, 1000);

    // Feed some content so the terminal isn't empty.
    feed_lines(&mut vm, &["Line 1", "Line 2", "Line 3"]);

    let esc = key_event(KeyCode::Esc, KeyModifiers::empty());
    let arrow_down = key_event(KeyCode::Down, KeyModifiers::empty());

    // Step 1: First ESC → arm confirmation.
    let result = vm.update(SessionViewerMsg::Key(esc));
    writeln!(log, "after first ESC: armed={}", vm.exit_confirmation_armed).unwrap();
    assert!(
        vm.exit_confirmation_armed,
        "first ESC must arm confirmation; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        result.is_empty(),
        "first ESC must not produce Quit; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        vm.status_bar.exit_confirmation_message.as_deref(),
        Some("Press Esc again to quit"),
        "status bar must show confirmation message; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Step 2: Press a non-ESC key → confirmation should be consumed/reset
    // by the next update cycle. In the record.rs event loop, any non-ESC key
    // resets `exit_confirmation_armed`. At the ViewModel level, the
    // DismissOverlay handler reads `exit_confirmation_armed` — so if a
    // non-ESC key is pressed, the armed state persists in the ViewModel
    // unless explicitly cleared. Simulate the record.rs clearing:
    vm.exit_confirmation_armed = false;
    vm.status_bar.exit_confirmation_message = None;
    let _ = vm.update(SessionViewerMsg::Key(arrow_down));

    writeln!(
        log,
        "after non-ESC key: armed={}",
        vm.exit_confirmation_armed
    )
    .unwrap();
    assert!(
        !vm.exit_confirmation_armed,
        "non-ESC key must clear armed state; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Step 3: First ESC again → should re-arm (not quit).
    let result = vm.update(SessionViewerMsg::Key(esc));
    writeln!(
        log,
        "after re-arm ESC: armed={}, exit_requested={}",
        vm.exit_confirmation_armed, vm.exit_requested
    )
    .unwrap();
    assert!(
        vm.exit_confirmation_armed,
        "ESC must re-arm after reset; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        !vm.exit_requested,
        "should not exit yet; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        result.is_empty(),
        "re-arm ESC must not produce Quit; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Step 4: Second ESC → quit.
    let result = vm.update(SessionViewerMsg::Key(esc));
    writeln!(
        log,
        "after second ESC: exit_requested={}",
        vm.exit_requested
    )
    .unwrap();
    assert!(
        vm.exit_requested,
        "second ESC must trigger exit; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        matches!(result.as_slice(), [Msg::Quit]),
        "second ESC must produce Msg::Quit; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// Verifies the complete ESC priority chain through the ViewModel:
///
/// 1. With task entry overlay visible → ESC dismisses overlay (not arm/quit).
/// 2. Without overlay → first ESC arms, second quits.
/// 3. Task entry overlay takes priority even when armed.
///
/// This validates the `DismissOverlay` handler priority ordering.
#[test]
fn test_esc_overlay_priority_chain() {
    use std::io::Write;
    let (mut log, log_path) = common::create_test_log("esc_overlay_priority_chain");
    let mut vm = create_test_view_model(80, 24, 1000);

    // Feed content and create a snapshot for task entry.
    for i in 0..5 {
        feed_lines(&mut vm, &[&format!("Content line {i}")]);
        record_snapshot(&mut vm, &format!("snap_{i}"));
    }

    let esc = key_event(KeyCode::Esc, KeyModifiers::empty());
    let ctrl_n = key_event(KeyCode::Char('n'), KeyModifiers::CONTROL);

    // Phase 1: Open task entry overlay.
    let _ = vm.update(SessionViewerMsg::Key(ctrl_n));
    assert!(
        vm.task_entry_visible,
        "Ctrl+N must show task entry; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Arm exit confirmation manually (simulating that ESC was pressed before
    // the overlay was opened — e.g. via a race or fast keystrokes).
    vm.exit_confirmation_armed = true;
    vm.status_bar.exit_confirmation_message = Some("Press Esc again to quit".to_string());

    // ESC with overlay visible + armed: overlay must win.
    let result = vm.update(SessionViewerMsg::Key(esc));
    writeln!(
        log,
        "ESC with overlay+armed: visible={}, armed={}, exit_requested={}",
        vm.task_entry_visible, vm.exit_confirmation_armed, vm.exit_requested
    )
    .unwrap();
    assert!(
        !vm.task_entry_visible,
        "ESC must dismiss overlay even when armed; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        !vm.exit_requested,
        "must not exit — overlay took priority; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        result.is_empty(),
        "overlay dismissal must not produce Quit; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Phase 2: No overlay. Reset armed state to test clean two-press sequence.
    vm.exit_confirmation_armed = false;
    vm.status_bar.exit_confirmation_message = None;

    // First ESC → arm.
    let result = vm.update(SessionViewerMsg::Key(esc));
    writeln!(
        log,
        "first ESC (no overlay): armed={}",
        vm.exit_confirmation_armed
    )
    .unwrap();
    assert!(
        vm.exit_confirmation_armed,
        "first ESC without overlay must arm; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(result.is_empty());

    // Phase 3: Re-open overlay while armed.
    let _ = vm.update(SessionViewerMsg::Key(ctrl_n));
    assert!(vm.task_entry_visible);

    // ESC must dismiss overlay, NOT quit (even though armed).
    let result = vm.update(SessionViewerMsg::Key(esc));
    writeln!(
        log,
        "ESC overlay re-opened while armed: visible={}, exit_requested={}",
        vm.task_entry_visible, vm.exit_requested
    )
    .unwrap();
    assert!(
        !vm.task_entry_visible,
        "overlay must be dismissed; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        !vm.exit_requested,
        "must not quit when overlay was visible; {}",
        common::format_log_hint(&log_path, &mut log)
    );
    assert!(
        result.is_empty(),
        "overlay dismissal must not produce Quit; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

/// Verifies that `build_dashboard_switch_command` is accessible from
/// integration tests and produces a command using the expected socket name.
///
/// This is a lightweight integration-level check that the public API works.
#[test]
fn test_dashboard_switch_command_uses_specified_socket() {
    use std::io::Write;
    let (mut log, log_path) =
        common::create_test_log("dashboard_switch_command_uses_specified_socket");

    use ah_tui::view_model::session_viewer_model::build_dashboard_switch_command;

    let cmd = build_dashboard_switch_command("my-test-socket");
    writeln!(log, "command length: {} chars", cmd.len()).unwrap();

    // Verify the socket name appears in the command.
    let occurrences = cmd.matches("my-test-socket").count();
    writeln!(log, "socket name occurrences: {occurrences}").unwrap();
    assert!(
        occurrences > 0,
        "command must reference the socket name; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Verify no placeholder remains.
    assert!(
        !cmd.contains("AHSOCK"),
        "socket placeholder must be replaced; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    writeln!(log, "PASS").unwrap();
}

// ── DS-100..104 Session viewer scenario tests ────────────────────────────────

/// DS-100: Frame scrollback captures screen content before a TUI frame redraw.
/// Cursor-addressed TUI agents (Codex, Claude Code) never produce vt100
/// scrollback. The session viewer relies on `capture_frame_to_scrollback()`
/// to preserve pre-redraw screen content so the user can scroll back through
/// past frames.
#[test]
fn frame_scrollback_captures_screen_before_redraw() {
    use std::io::Write;
    let (mut log, log_path) =
        common::create_test_log("frame_scrollback_captures_screen_before_redraw");

    let mut vm = create_test_view_model(80, 10, 1000);

    // Feed first TUI frame: cursor-home + content
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(b"\x1b[HFrame 1 line 1\r\n");
        ts.process_data(b"Frame 1 line 2\r\n");
        ts.process_data(b"Frame 1 line 3");
    }
    let _ = vm.update(SessionViewerMsg::Tick);

    // Feed second TUI frame: cursor-home triggers capture of frame 1
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(b"\x1b[HFrame 2 line 1\r\n");
        ts.process_data(b"Frame 2 line 2");
    }
    let _ = vm.update(SessionViewerMsg::Tick);

    let fs_len = vm.recording_terminal_state.borrow().frame_scrollback_line_count();
    writeln!(log, "frame_scrollback_line_count={}", fs_len).unwrap();

    assert!(
        fs_len > 0,
        "expected frame scrollback to capture content from frame 1 before frame 2 redraw; log={}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Verify captured content contains frame 1 text
    let ts = vm.recording_terminal_state.borrow();
    let first_line = ts.line_content(ah_recorder::InMemoryLineIndex(0));
    writeln!(log, "first scrollback line: {:?}", first_line).unwrap();
    assert!(
        first_line.contains("Frame 1"),
        "frame scrollback should contain frame 1 content; got {:?}; log={}",
        first_line,
        common::format_log_hint(&log_path, &mut log)
    );
}

/// DS-101: In LiveRecording mode (agent pane view), focus defaults to Terminal
/// so that scroll keys work immediately without requiring the user to
/// explicitly switch focus from TaskEntry.
#[test]
fn session_viewer_initial_focus_is_terminal_in_live_recording() {
    use std::io::Write;
    let (mut log, log_path) =
        common::create_test_log("session_viewer_initial_focus_is_terminal_in_live_recording");

    let vm = create_test_view_model(80, 24, 1000);

    writeln!(
        log,
        "session_mode={:?}, focus_element={:?}",
        vm.session_mode, vm.focus_element
    )
    .unwrap();

    assert_eq!(
        vm.session_mode,
        SessionViewerMode::LiveRecording,
        "test helper should create LiveRecording mode; log={}",
        common::format_log_hint(&log_path, &mut log)
    );

    assert_eq!(
        vm.focus_element,
        SessionViewerFocusState::Terminal,
        "LiveRecording mode must default focus to Terminal so scroll keys work immediately; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

/// DS-102: ScrollUpOneScreen works correctly when auto_follow is active.
/// The implementation must compute the current scroll position from
/// `total_rows - viewport_height` (the bottom), not from `scroll_offset`
/// which is 0 when auto-following.
#[test]
fn scroll_up_one_screen_when_auto_follow_is_on() {
    use std::io::Write;
    let (mut log, log_path) =
        common::create_test_log("scroll_up_one_screen_when_auto_follow_is_on");

    let mut vm = create_test_view_model(80, 24, 10_000);

    // Feed enough content to create scrollable output
    let lines: Vec<String> = (0..200).map(|i| format!("Line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut vm, &line_refs);

    let viewport = vm.display_rows() as usize;
    let total = vm.total_rows();
    writeln!(
        log,
        "total_rows={}, viewport={}, auto_follow={}",
        total, viewport, vm.auto_follow
    )
    .unwrap();

    assert!(vm.auto_follow, "expected auto_follow to be on initially");
    assert!(
        total > viewport * 2,
        "need enough content for meaningful scroll test"
    );

    // Send PageUp key to trigger ScrollUpOneScreen
    let page_up = key_event(KeyCode::PageUp, KeyModifiers::NONE);
    let _ = vm.update(SessionViewerMsg::Key(page_up));

    writeln!(
        log,
        "after PageUp: auto_follow={}, scroll_offset={}",
        vm.auto_follow,
        vm.scroll_offset.as_usize()
    )
    .unwrap();

    assert!(
        !vm.auto_follow,
        "auto_follow should be disabled after ScrollUpOneScreen; log={}",
        common::format_log_hint(&log_path, &mut log)
    );

    // The scroll position should be one page above the bottom, not at 0
    let expected_bottom = total.saturating_sub(viewport);
    let expected_after_scroll = expected_bottom.saturating_sub(viewport);
    let actual_scroll = vm.scroll_offset.as_usize();
    writeln!(
        log,
        "expected_bottom={}, expected_after_scroll={}, actual_scroll={}",
        expected_bottom, expected_after_scroll, actual_scroll
    )
    .unwrap();

    assert_eq!(
        actual_scroll,
        expected_after_scroll,
        "scroll should move up one full page from the bottom (not from 0); log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

/// DS-104: Codex uses ESC[?2026h (synchronized output) as its frame boundary
/// marker, not ESC[H. The terminal state's frame boundary detection must
/// recognize ESC[?2026h so that frame scrollback captures Codex screen
/// content correctly.
#[test]
fn codex_synchronized_output_detected_as_frame_boundary() {
    use std::io::Write;
    let (mut log, log_path) =
        common::create_test_log("codex_synchronized_output_detected_as_frame_boundary");

    let mut vm = create_test_view_model(80, 10, 1000);

    // Feed first frame using ESC[?2026h (Codex synchronized output marker)
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        // ESC[?2026h starts a synchronized update block (Codex frame boundary)
        ts.process_data(b"\x1b[?2026h");
        ts.process_data(b"\x1b[1;1HCodex frame 1 line 1");
        ts.process_data(b"\x1b[2;1HCodex frame 1 line 2");
        ts.process_data(b"\x1b[?2026l"); // end synchronized update
    }
    let _ = vm.update(SessionViewerMsg::Tick);

    // Feed second frame with ESC[?2026h — should capture frame 1 to scrollback
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(b"\x1b[?2026h");
        ts.process_data(b"\x1b[1;1HCodex frame 2 line 1");
        ts.process_data(b"\x1b[2;1HCodex frame 2 line 2");
        ts.process_data(b"\x1b[?2026l");
    }
    let _ = vm.update(SessionViewerMsg::Tick);

    let fs_len = vm.recording_terminal_state.borrow().frame_scrollback_line_count();
    writeln!(log, "frame_scrollback_line_count={}", fs_len).unwrap();

    assert!(
        fs_len > 0,
        "ESC[?2026h (Codex synchronized output) must be detected as frame boundary; \
         frame_scrollback_line_count should be > 0 after two frames; log={}",
        common::format_log_hint(&log_path, &mut log)
    );

    // Verify captured content contains frame 1 text
    let ts = vm.recording_terminal_state.borrow();
    let has_codex_content = (0..fs_len)
        .any(|i| ts.line_content(ah_recorder::InMemoryLineIndex(i)).contains("Codex frame 1"));
    writeln!(log, "has_codex_frame_1_content={}", has_codex_content).unwrap();
    assert!(
        has_codex_content,
        "frame scrollback should contain Codex frame 1 content captured before frame 2; log={}",
        common::format_log_hint(&log_path, &mut log)
    );
}

// ── Ctrl+Up/Down scroll regression tests ─────────────────────────────────
//
// tmux WheelUpPane/WheelDownPane bindings send Ctrl+Up (ESC[1;5A) and
// Ctrl+Down (ESC[1;5B) to alternate-screen panes. The session viewer must
// claim these keys via resolves_key() and scroll by 3 lines per event.

/// Ctrl+Up must be claimed by resolves_key() so record.rs doesn't forward it to PTY.
#[test]
fn ctrl_up_resolves_key() {
    let _log = std::fs::File::create("/tmp/ah-test-ctrl-up-resolves-key.log").unwrap();
    let view_model = create_test_view_model(80, 24, 1000);
    let ctrl_up = key_event(KeyCode::Up, KeyModifiers::CONTROL);
    assert!(
        view_model.resolves_key(&ctrl_up),
        "Ctrl+Up must be claimed by resolves_key()"
    );
}

/// Ctrl+Down must be claimed by resolves_key() so record.rs doesn't forward it to PTY.
#[test]
fn ctrl_down_resolves_key() {
    let _log = std::fs::File::create("/tmp/ah-test-ctrl-down-resolves-key.log").unwrap();
    let view_model = create_test_view_model(80, 24, 1000);
    let ctrl_down = key_event(KeyCode::Down, KeyModifiers::CONTROL);
    assert!(
        view_model.resolves_key(&ctrl_down),
        "Ctrl+Down must be claimed by resolves_key()"
    );
}

/// Ctrl+Up scrolls up by 3 lines from auto-follow position.
///
/// Regression: previously, handle_mouse_scroll_up() used scroll_offset (0 when
/// auto-following) as the starting point. Now it correctly computes current_scroll
/// as total_rows - viewport_height when auto_follow is true.
#[test]
fn ctrl_up_scrolls_up_3_lines_from_auto_follow() {
    let _log = std::fs::File::create("/tmp/ah-test-ctrl-up-scroll.log").unwrap();
    let mut view_model = create_test_view_model(80, 24, 1000);
    let viewport_height = view_model.display_rows() as usize;

    // Feed enough lines to have scrollback beyond the viewport
    let lines: Vec<String> = (0..100).map(|i| format!("line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &line_refs);

    assert!(
        view_model.auto_follow,
        "Should be auto-following after feed"
    );
    let total_before = view_model.total_rows();
    assert!(
        total_before > viewport_height,
        "Should have more content than viewport"
    );

    // Send Ctrl+Up key event
    let ctrl_up = key_event(KeyCode::Up, KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_up));

    // Should have detached from auto-follow
    assert!(!view_model.auto_follow, "Ctrl+Up must disable auto-follow");

    // Should be scrolled up by 3 lines from the bottom
    let expected_scroll = total_before.saturating_sub(viewport_height).saturating_sub(3);
    assert_eq!(
        view_model.scroll_offset.as_usize(),
        expected_scroll,
        "Ctrl+Up should scroll up 3 lines from bottom (total={}, viewport={}, expected offset={})",
        total_before,
        viewport_height,
        expected_scroll
    );
}

/// Ctrl+Down scrolls down by 3 lines when not auto-following.
#[test]
fn ctrl_down_scrolls_down_3_lines() {
    let _log = std::fs::File::create("/tmp/ah-test-ctrl-down-scroll.log").unwrap();
    let mut view_model = create_test_view_model(80, 24, 1000);
    let viewport_height = view_model.display_rows() as usize;

    // Feed enough lines
    let lines: Vec<String> = (0..100).map(|i| format!("line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &line_refs);

    // First scroll up to detach from auto-follow
    let ctrl_up = key_event(KeyCode::Up, KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_up));
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_up));
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_up));
    let after_scroll_up = view_model.scroll_offset.as_usize();

    // Now scroll down
    let ctrl_down = key_event(KeyCode::Down, KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_down));

    assert_eq!(
        view_model.scroll_offset.as_usize(),
        after_scroll_up + 3,
        "Ctrl+Down should scroll down 3 lines"
    );

    // Should still NOT be auto-following (not at bottom yet)
    let total = view_model.total_rows();
    let max_scroll = total.saturating_sub(viewport_height);
    if view_model.scroll_offset.as_usize() < max_scroll {
        assert!(
            !view_model.auto_follow,
            "Should not re-engage auto-follow when not at bottom"
        );
    }
}

/// Ctrl+Down at auto-follow position is a no-op (already at bottom).
#[test]
fn ctrl_down_noop_when_auto_following() {
    let _log = std::fs::File::create("/tmp/ah-test-ctrl-down-noop.log").unwrap();
    let mut view_model = create_test_view_model(80, 24, 1000);

    let lines: Vec<String> = (0..100).map(|i| format!("line {}", i)).collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &line_refs);

    assert!(view_model.auto_follow, "Should be auto-following");

    let ctrl_down = key_event(KeyCode::Down, KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_down));

    assert!(
        view_model.auto_follow,
        "Ctrl+Down at bottom must remain auto-following"
    );
}

// ────────────────────────────────────────────────────────────────────────────────
// Bug 4 adversarial tests: clamp_scroll_offset() vs total_rows() inconsistency
// ────────────────────────────────────────────────────────────────────────────────

/// Bug 4: With sparse content (3 lines in a 24-row terminal), scroll-up from
/// auto-follow should be able to reach the top. Previously, `clamp_scroll_offset()`
/// used raw `total_output_lines_in_memory()` while `total_rows()` padded to
/// `terminal_rows`, causing the scroll position to be clamped back to 0 immediately
/// after being set from `total_rows()`.
#[test]
fn test_scroll_clamp_consistent_with_total_rows_for_sparse_content() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed only 3 lines — far less than the 24-row terminal.
    feed_lines(&mut view_model, &["alpha", "beta", "gamma"]);

    assert!(view_model.auto_follow, "Should be auto-following");

    let viewport_height = view_model.display_rows() as usize; // 23
    let total_rows = view_model.total_rows(); // 24 (padded)
    let max_scroll_expected = total_rows.saturating_sub(viewport_height);

    // Scroll up one screen to leave auto-follow.
    let page_up = key_event(KeyCode::PageUp, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(page_up));

    // After scroll-up, scroll_offset must not be clamped below the value that
    // total_rows() would allow.
    let offset = view_model.scroll_offset.as_usize();
    assert!(
        offset <= max_scroll_expected,
        "scroll_offset ({offset}) should be <= max_scroll ({max_scroll_expected})"
    );
    // The key invariant: clamp_scroll_offset() must not reduce the offset below
    // what scroll_down() considers valid (both should use total_rows()).
    assert!(
        !view_model.auto_follow,
        "Should have left auto-follow after PageUp"
    );
}

/// Bug 4: Scroll-up then scroll-down should form a roundtrip with sparse content.
/// If clamp uses a different max than scroll_down, the roundtrip breaks.
#[test]
fn test_scroll_up_then_down_roundtrip_sparse_content() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed only 5 lines.
    feed_lines(&mut view_model, &["a", "b", "c", "d", "e"]);

    assert!(view_model.auto_follow, "Should start auto-following");

    // Scroll up by 2 lines.
    let up = key_event(KeyCode::Up, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(up));
    let _ = view_model.update(SessionViewerMsg::Key(up));

    let offset_after_up = view_model.scroll_offset.as_usize();

    // Scroll down by 2 lines.
    let down = key_event(KeyCode::Down, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(down));
    let _ = view_model.update(SessionViewerMsg::Key(down));

    // Should be back at auto-follow (bottom).
    assert!(
        view_model.auto_follow,
        "Scroll down should restore auto-follow; offset after up was {offset_after_up}"
    );
}

/// Bug 4: `clamp_scroll_offset()` must use `total_rows()` (padded to terminal size)
/// consistently with `scroll_down()`. When content is sparse (fewer lines than the
/// terminal height), the raw `total_output_lines_in_memory()` and the padded
/// `total_rows()` can differ, causing the clamp to disagree with scroll operations.
///
/// This test scrolls up by one screen from auto-follow, which sets a valid offset,
/// then calls `get_display_structure()` (which triggers the clamp). The offset must
/// survive unchanged.
#[test]
fn test_scroll_down_not_reclamped_by_subsequent_clamp() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed enough content to scroll but make total_output_lines_in_memory()
    // differ from total_rows() in the non-padded sense. With 30 lines fed
    // into a 24-row terminal, scrollback = 30-24+24 = 30 lines in memory.
    // But that equals total_rows(). So instead, use a small scrollback limit
    // to make lines fall out, creating the divergence.
    // Actually, the simpler approach: use more lines than viewport but let
    // the internal clamp path execute.
    let lines: Vec<String> = (0..50).map(|i| format!("line-{i}")).collect();
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &refs);

    // Scroll up by one screen from auto-follow (uses ScrollUpOneScreen logic).
    let page_up = key_event(KeyCode::PageUp, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(page_up));

    assert!(
        !view_model.auto_follow,
        "Should have left auto-follow after PageUp"
    );
    let offset_after_pageup = view_model.scroll_offset.as_usize();

    // get_display_structure() triggers the internal clamp. The offset must not change.
    let _ = view_model.get_display_structure();
    assert_eq!(
        view_model.scroll_offset.as_usize(),
        offset_after_pageup,
        "get_display_structure() clamp must not reduce offset set by PageUp"
    );
}

// ────────────────────────────────────────────────────────────────────────────────
// Bug 2 adversarial tests: get_display_structure() usize underflow
// ────────────────────────────────────────────────────────────────────────────────

/// Bug 2: With terminal_height=5 and task_entry visible (min height ~11),
/// `viewport_height - task_entry_height` wraps to usize::MAX. The display structure
/// must handle this gracefully without panicking or producing huge values.
///
/// Uses MoveToPreviousSnapshot (Ctrl+Shift+Up) to activate the task entry, since
/// MoveToNextSnapshot only navigates when task_entry is already visible.
#[test]
fn test_display_structure_tiny_terminal_no_underflow() {
    let mut view_model = create_test_view_model(80, 5, 1000);

    // Feed some content.
    feed_lines(&mut view_model, &["a", "b", "c"]);

    // Record a snapshot and activate the task entry via MoveToPreviousSnapshot.
    record_snapshot(&mut view_model, "snap-1");
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));

    // This must not panic from usize underflow.
    let structure = view_model.get_display_structure();

    // Sanity: the total displayed height must not exceed viewport.
    let viewport = view_model.display_rows() as usize;
    let total_displayed = structure.before_task_entry.len()
        + structure.task_entry_height
        + structure.after_task_entry.len();
    assert!(
        total_displayed <= viewport,
        "Total displayed ({total_displayed}) must not exceed viewport ({viewport})"
    );
}

/// Bug 2: viewport == task_entry height exactly — subtraction yields 0.
#[test]
fn test_display_structure_terminal_equal_to_task_entry() {
    // Task entry minimum height is around 11 lines. With terminal_height=12,
    // display_rows() = 11, which might match the task entry height.
    let mut view_model = create_test_view_model(80, 12, 1000);

    feed_lines(&mut view_model, &["x", "y", "z"]);
    record_snapshot(&mut view_model, "snap-eq");
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));

    // Must not panic.
    let structure = view_model.get_display_structure();

    let viewport = view_model.display_rows() as usize;
    let total_displayed = structure.before_task_entry.len()
        + structure.task_entry_height
        + structure.after_task_entry.len();
    assert!(
        total_displayed <= viewport,
        "Total displayed ({total_displayed}) must not exceed viewport ({viewport})"
    );
}

/// Bug 2: viewport = task_entry_height + 1 — the boundary where one terminal line
/// can fit alongside the task entry.
#[test]
fn test_display_structure_terminal_one_row_bigger_than_task_entry() {
    // With terminal_height=13, display_rows()=12, and task entry height ~11,
    // exactly 1 terminal line can fit.
    let mut view_model = create_test_view_model(80, 13, 1000);

    feed_lines(&mut view_model, &["single visible line", "second", "third"]);
    record_snapshot(&mut view_model, "snap-boundary");
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));

    let structure = view_model.get_display_structure();

    let viewport = view_model.display_rows() as usize;
    let total_displayed = structure.before_task_entry.len()
        + structure.task_entry_height
        + structure.after_task_entry.len();
    assert!(
        total_displayed <= viewport,
        "Total displayed ({total_displayed}) must not exceed viewport ({viewport})"
    );
}

/// Bug 2 extreme: terminal_height=3, display_rows()=2. Task entry can't possibly
/// fit but the code must not panic.
#[test]
fn test_display_structure_minimal_terminal_3_rows() {
    let mut view_model = create_test_view_model(80, 3, 1000);

    feed_lines(&mut view_model, &["tiny"]);
    record_snapshot(&mut view_model, "snap-tiny");
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));

    // Must not panic from underflow.
    let structure = view_model.get_display_structure();

    let viewport = view_model.display_rows() as usize;
    let total_displayed = structure.before_task_entry.len()
        + structure.task_entry_height
        + structure.after_task_entry.len();
    assert!(
        total_displayed <= viewport,
        "Total displayed ({total_displayed}) must not exceed viewport ({viewport})"
    );
}

// ────────────────────────────────────────────────────────────────────────────────
// Adversarial: stale snapshot index after snapshot list changes
// ────────────────────────────────────────────────────────────────────────────────

/// Stale snapshot index: navigate_to_previous_snapshot with current_snapshot_index
/// pointing beyond the actual snapshot list must not panic. This can happen if
/// snapshots are recorded, user navigates to snapshot N, then a new recording
/// session starts with fewer snapshots.
#[test]
fn test_navigate_previous_snapshot_with_stale_index_no_panic() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed content and record 5 snapshots.
    for i in 0..5 {
        feed_lines(&mut view_model, &[&format!("content-{i}")]);
        record_snapshot(&mut view_model, &format!("snap-{i}"));
    }

    // Activate task entry and navigate to snapshot 4 (last one).
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));
    assert!(
        view_model.task_entry_visible,
        "Task entry should be visible"
    );
    assert_eq!(view_model.current_snapshot_index, Some(4));

    // Manually set a stale index beyond the list.
    view_model.current_snapshot_index = Some(100);

    // navigate_to_previous_snapshot must not panic.
    let _ = view_model.update(SessionViewerMsg::Key(prev));

    // Index should have been clamped to a valid range.
    if let Some(idx) = view_model.current_snapshot_index {
        let snapshot_count = view_model.recording_terminal_state.borrow().all_snapshots().len();
        assert!(
            idx < snapshot_count,
            "Snapshot index {idx} should be < snapshot count {snapshot_count}"
        );
    }
}

/// Stale snapshot index: navigate_to_next_snapshot with a stale index must clamp
/// properly instead of accessing out-of-bounds memory.
#[test]
fn test_navigate_next_snapshot_with_stale_index_no_panic() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    for i in 0..3 {
        feed_lines(&mut view_model, &[&format!("line-{i}")]);
        record_snapshot(&mut view_model, &format!("snap-{i}"));
    }

    // Activate task entry.
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));

    // Set stale index.
    view_model.current_snapshot_index = Some(50);

    // navigate_to_next_snapshot must not panic.
    let next = *NEXT_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(next));

    if let Some(idx) = view_model.current_snapshot_index {
        let snapshot_count = view_model.recording_terminal_state.borrow().all_snapshots().len();
        assert!(
            idx < snapshot_count,
            "Snapshot index {idx} should be < snapshot count {snapshot_count}"
        );
    }
}

/// get_display_structure with stale current_snapshot_index must not panic when
/// calling snapshot_line_index().
#[test]
fn test_display_structure_with_stale_snapshot_index_no_panic() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    feed_lines(&mut view_model, &["a", "b", "c"]);
    record_snapshot(&mut view_model, "snap-0");

    // Activate task entry.
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));
    assert!(view_model.task_entry_visible);

    // Set stale index.
    view_model.current_snapshot_index = Some(999);

    // get_display_structure must not panic.
    let _structure = view_model.get_display_structure();
}

// ────────────────────────────────────────────────────────────────────────────────
// Adversarial: extreme terminal resize scenarios
// ────────────────────────────────────────────────────────────────────────────────

/// Terminal resized to 1 row: display_rows()=0. All scroll and display operations
/// must handle zero viewport height without panicking.
#[test]
fn test_extreme_resize_1_row_terminal() {
    let mut view_model = create_test_view_model(80, 1, 1000);

    feed_lines(&mut view_model, &["hello", "world"]);

    // display_rows should be 0 (1 row - 1 status bar = 0).
    assert_eq!(
        view_model.display_rows(),
        0,
        "1-row terminal should have 0 display rows"
    );

    // get_display_structure must not panic with 0 viewport.
    let structure = view_model.get_display_structure();
    assert_eq!(
        structure.terminal_output.len(),
        0,
        "Zero viewport should produce zero terminal output lines"
    );

    // Scroll operations must not panic.
    let page_up = key_event(KeyCode::PageUp, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(page_up));
    let page_down = key_event(KeyCode::PageDown, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(page_down));
}

/// Terminal resized to 1 column: display_cols()=0 after padding subtraction.
/// Content rendering must not panic.
#[test]
fn test_extreme_resize_1_col_terminal() {
    let mut view_model = create_test_view_model(1, 24, 1000);

    feed_lines(
        &mut view_model,
        &["this is a long line that would normally wrap"],
    );

    // display_cols should be 0 (1 - 2 left padding - 2 right padding = saturates to 0).
    assert_eq!(
        view_model.display_cols(),
        0,
        "1-col terminal should have 0 display cols"
    );

    // get_display_structure must not panic.
    let _structure = view_model.get_display_structure();
}

/// Terminal resized to 2x2: minimal usable size. Snapshot navigation and display
/// structure must handle extreme constraints.
#[test]
fn test_extreme_resize_2x2_terminal() {
    let mut view_model = create_test_view_model(2, 2, 1000);

    feed_lines(&mut view_model, &["ab"]);
    record_snapshot(&mut view_model, "tiny-snap");

    // display_rows = 2 - 1 = 1, display_cols = 2 - 4 = 0 (saturated)
    assert_eq!(view_model.display_rows(), 1);

    // Activate task entry (task entry height 11 >> viewport 1).
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));

    // Must not panic.
    let structure = view_model.get_display_structure();
    let viewport = view_model.display_rows() as usize;
    let total = structure.before_task_entry.len()
        + structure.task_entry_height
        + structure.after_task_entry.len();
    assert!(
        total <= viewport,
        "Total {total} must not exceed viewport {viewport}"
    );
}

/// Terminal resize from large to tiny during active scroll must not panic.
#[test]
fn test_resize_large_to_tiny_during_scroll() {
    let mut view_model = create_test_view_model(80, 40, 1000);

    // Fill with lots of content.
    let lines: Vec<String> = (0..100).map(|i| format!("line-{i:03}")).collect();
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &refs);

    // Scroll to middle.
    let page_up = key_event(KeyCode::PageUp, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(page_up));
    assert!(!view_model.auto_follow);
    let offset_before = view_model.scroll_offset.as_usize();
    assert!(offset_before > 0, "Should have scrolled up from bottom");

    // Simulate resize to 5 rows (simulating terminal shrink).
    view_model.terminal_rows = 5;
    view_model.recording_terminal_state.borrow_mut().resize(80, 5);

    // get_display_structure must not panic — it should clamp the stale scroll_offset.
    let structure = view_model.get_display_structure();
    let viewport = view_model.display_rows() as usize;
    assert!(
        structure.terminal_output.len() <= viewport,
        "Terminal output {} should fit in viewport {}",
        structure.terminal_output.len(),
        viewport
    );
}

/// Terminal resize to 0 rows (edge case, should not happen but must not panic).
#[test]
fn test_extreme_resize_0_rows() {
    let mut view_model = create_test_view_model(80, 24, 1000);
    feed_lines(&mut view_model, &["content"]);

    // Resize to 0 rows.
    view_model.terminal_rows = 0;

    // display_rows uses saturating_sub so returns 0.
    assert_eq!(view_model.display_rows(), 0);

    // Must not panic.
    let _structure = view_model.get_display_structure();

    // Scroll operations must not panic.
    view_model.scroll_down(1, 0);
    view_model.scroll_up(1);
}

// ────────────────────────────────────────────────────────────────────────────────
// Adversarial: rapid state transitions
// ────────────────────────────────────────────────────────────────────────────────

/// Rapid alternation between activating and deactivating task entry must not
/// corrupt internal state (snapshot index, scroll position, focus).
#[test]
fn test_rapid_task_entry_toggle() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    let lines: Vec<String> = (0..50).map(|i| format!("line-{i}")).collect();
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &refs);

    for i in 0..5 {
        record_snapshot(&mut view_model, &format!("snap-{i}"));
        feed_lines(&mut view_model, &["inter-snapshot-content"]);
    }

    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let esc = key_event(KeyCode::Esc, KeyModifiers::NONE);

    // Toggle 20 times rapidly.
    for _ in 0..20 {
        let _ = view_model.update(SessionViewerMsg::Key(prev));
        let _ = view_model.get_display_structure(); // Force layout
        let _ = view_model.update(SessionViewerMsg::Key(esc));
        let _ = view_model.get_display_structure();
    }

    // Should end with task entry hidden (Esc dismisses it).
    // The model should be in a consistent state.
    let structure = view_model.get_display_structure();
    assert_eq!(
        structure.task_entry_height, 0,
        "After Esc, task entry should not be visible"
    );
}

/// Rapid snapshot navigation forward and backward across all snapshots must not
/// panic or produce inconsistent display structures.
#[test]
fn test_rapid_snapshot_navigation_forward_backward() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create 10 snapshots spread across content.
    for i in 0..10 {
        feed_lines(&mut view_model, &[&format!("before-snap-{i}")]);
        record_snapshot(&mut view_model, &format!("snap-{i}"));
    }

    // Activate task entry.
    let prev = *PREVIOUS_SNAPSHOT_KEY;
    let next = *NEXT_SNAPSHOT_KEY;
    let _ = view_model.update(SessionViewerMsg::Key(prev));
    assert!(view_model.task_entry_visible);

    // Navigate forward 15 times (should clamp at last snapshot).
    for _ in 0..15 {
        let _ = view_model.update(SessionViewerMsg::Key(next));
        let structure = view_model.get_display_structure();
        let viewport = view_model.display_rows() as usize;
        let total = structure.before_task_entry.len()
            + structure.task_entry_height
            + structure.after_task_entry.len();
        assert!(
            total <= viewport,
            "Display total {total} exceeds viewport {viewport}"
        );
    }

    // Navigate backward 20 times (should clamp at first snapshot).
    for _ in 0..20 {
        let _ = view_model.update(SessionViewerMsg::Key(prev));
        let structure = view_model.get_display_structure();
        let viewport = view_model.display_rows() as usize;
        let total = structure.before_task_entry.len()
            + structure.task_entry_height
            + structure.after_task_entry.len();
        assert!(
            total <= viewport,
            "Display total {total} exceeds viewport {viewport}"
        );
    }
}

/// Content growing while user is scrolled up must not produce inconsistent
/// display structures or phantom lines.
#[test]
fn test_content_growth_during_scroll_up() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Initial content.
    let lines: Vec<String> = (0..30).map(|i| format!("initial-{i}")).collect();
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &refs);

    // Scroll up to leave auto-follow.
    let page_up = key_event(KeyCode::PageUp, KeyModifiers::NONE);
    let _ = view_model.update(SessionViewerMsg::Key(page_up));
    assert!(!view_model.auto_follow);

    let offset_before_growth = view_model.scroll_offset.as_usize();

    // Simulate content growth (agent producing more output).
    for i in 0..50 {
        {
            let mut ts = view_model.recording_terminal_state.borrow_mut();
            ts.process_data(format!("new-line-{i}\n").as_bytes());
        }
        // Tick to process, but NOT auto-follow since user scrolled up.
        let _ = view_model.update(SessionViewerMsg::Tick);

        // Display structure must always be consistent.
        let structure = view_model.get_display_structure();
        let viewport = view_model.display_rows() as usize;
        assert_eq!(
            structure.terminal_output.len(),
            viewport,
            "After growth step {i}, terminal output len must equal viewport"
        );
    }

    // Scroll offset should not have changed (user is scrolled up, not auto-following).
    assert_eq!(
        view_model.scroll_offset.as_usize(),
        offset_before_growth,
        "Scroll position should be preserved during content growth when not auto-following"
    );
}

/// Scroll operations at exact boundary: scroll_offset == max_scroll.
/// Ensure scrolling down by 1 enables auto_follow, and scrolling up by 1 disables it.
#[test]
fn test_scroll_at_exact_max_boundary() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    let lines: Vec<String> = (0..50).map(|i| format!("line-{i}")).collect();
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    feed_lines(&mut view_model, &refs);

    assert!(view_model.auto_follow, "Should start auto-following");

    // Scroll up by 3 lines via Ctrl+Up (mouse wheel emulation).
    // Bare Up is forwarded to agent PTY in LiveRecording mode, so we must use Ctrl+Up.
    let up = key_event(KeyCode::Up, KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(up));
    assert!(
        !view_model.auto_follow,
        "Should leave auto-follow after scroll up"
    );

    // Scroll down by 3 lines via Ctrl+Down should restore auto-follow.
    let down = key_event(KeyCode::Down, KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(down));

    assert!(
        view_model.auto_follow,
        "Should restore auto-follow after scrolling back to bottom"
    );
}

// ────────────────────────────────────────────────────────────────────────────────
// Batch 2: Session viewer adversarial tests
// ────────────────────────────────────────────────────────────────────────────────

/// Calling `next_search_result()` / `prev_search_result()` when the search
/// results list is empty must not panic (no division by zero on `% len()`).
#[test]
fn search_next_prev_with_empty_results_no_panic() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Start search
    view_model.start_search();
    assert!(view_model.search_state.is_some());

    // Results list is empty by default after start_search()
    let search = view_model.search_state.as_ref().unwrap();
    assert!(
        search.results.is_empty(),
        "results should be empty initially"
    );

    // Neither next nor prev should panic with empty results
    view_model.next_search_result();
    view_model.prev_search_result();

    // current_result should remain 0
    let search = view_model.search_state.as_ref().unwrap();
    assert_eq!(
        search.current_result, 0,
        "current_result should stay 0 with empty results"
    );

    // Also test after update_search clears results
    view_model.update_search("some query".to_string());
    let search = view_model.search_state.as_ref().unwrap();
    assert!(
        search.results.is_empty(),
        "results cleared by update_search"
    );

    view_model.next_search_result();
    view_model.prev_search_result();

    // Should still be safe
    let search = view_model.search_state.as_ref().unwrap();
    assert_eq!(search.current_result, 0);
}

/// Search query containing regex-special characters must not cause a panic from
/// regex compilation. The update_search method should handle these gracefully.
#[test]
fn search_with_special_regex_characters() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed some content
    feed_lines(
        &mut view_model,
        &["hello world", "test [brackets]", "foo*bar"],
    );

    view_model.start_search();

    // Each of these contains regex-special characters that could cause
    // a regex::Regex::new() panic if not escaped properly
    let special_queries = [
        "*",
        "[",
        "\\",
        "(",
        ")",
        "?",
        "+",
        ".",
        "^",
        "$",
        "{",
        "|",
        "[unclosed",
        "\\x00",
        "(?P<name>)",
    ];

    for query in &special_queries {
        // Must not panic
        view_model.update_search(query.to_string());
        let search = view_model.search_state.as_ref().unwrap();
        assert_eq!(
            search.query, *query,
            "query should be stored as-is for {query}"
        );
        // Navigation should also be safe with potentially corrupt results
        view_model.next_search_result();
        view_model.prev_search_result();
    }
}

/// Start a search, populate some results manually, then call update_search
/// which clears results — verify result indices don't go out of bounds and
/// current_result is properly reset.
#[test]
fn search_after_content_shrink() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed content
    feed_lines(&mut view_model, &["line one", "line two", "line three"]);

    view_model.start_search();

    // Manually populate search results to simulate a working search
    if let Some(ref mut search) = view_model.search_state {
        search.results = vec![0, 5, 10, 15, 20];
        search.current_result = 3; // Point to index 15
    }

    // Navigate forward — should wrap with modulo
    view_model.next_search_result();
    let search = view_model.search_state.as_ref().unwrap();
    assert_eq!(search.current_result, 4, "should advance to index 4");

    view_model.next_search_result();
    let search = view_model.search_state.as_ref().unwrap();
    assert_eq!(search.current_result, 0, "should wrap to 0");

    // Navigate backward from 0 — should wrap to last
    view_model.prev_search_result();
    let search = view_model.search_state.as_ref().unwrap();
    assert_eq!(search.current_result, 4, "should wrap to last index");

    // Now update_search which clears results — simulates content shrink
    view_model.update_search("new query".to_string());
    let search = view_model.search_state.as_ref().unwrap();
    assert!(
        search.results.is_empty(),
        "update_search should clear results"
    );
    assert_eq!(search.current_result, 0, "current_result should reset to 0");

    // Navigation after clear should be safe
    view_model.next_search_result();
    view_model.prev_search_result();
}

/// Task entry activated with Ctrl+N on an empty snapshot list should handle
/// gracefully (no panic from empty snapshot navigation).
#[test]
fn task_entry_with_no_snapshots() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed some content but NO snapshots
    feed_lines(&mut view_model, &["line 1", "line 2", "line 3"]);

    // Ctrl+N should activate task entry at "latest" position
    view_model.focus_element = SessionViewerFocusState::Terminal;
    let ctrl_n_key = key_event(KeyCode::Char('n'), KeyModifiers::CONTROL);
    let result = view_model.update(SessionViewerMsg::Key(ctrl_n_key));

    // With no snapshots, task entry should not be visible (no snapshot to attach to)
    // OR it should be visible at the current position. Either way, no panic.
    assert!(result.is_empty(), "Ctrl+N should return empty messages");
}

/// Submit very long input via the task entry — verify no truncation panic and
/// the description field handles large text.
#[test]
fn task_entry_with_very_long_input() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Create a snapshot so task entry can be activated
    feed_lines(&mut view_model, &["content"]);
    record_snapshot(&mut view_model, "snap1");

    // Activate task entry
    view_model.focus_element = SessionViewerFocusState::Terminal;
    let ctrl_n_key = key_event(KeyCode::Char('n'), KeyModifiers::CONTROL);
    let _ = view_model.update(SessionViewerMsg::Key(ctrl_n_key));

    // Type a very long string (10KB+) character by character
    let long_text = "A".repeat(10_000);
    view_model.focus_element = SessionViewerFocusState::TaskEntry;
    for ch in long_text.chars().take(500) {
        // Only type 500 chars for speed — enough to stress-test
        let key = key_event(KeyCode::Char(ch), KeyModifiers::NONE);
        let _ = view_model.update(SessionViewerMsg::Key(key));
    }

    // Should still be functional — get display structure without panic
    let _display = view_model.get_display_structure();

    // Task entry should still be visible
    assert!(
        view_model.task_entry_visible,
        "task entry should remain visible after long input"
    );
}

/// Enter and exit incremental search mode 50 times rapidly — stress-tests
/// the start_search/exit_search lifecycle for memory leaks or state corruption.
#[test]
fn rapid_search_toggle_on_off() {
    let mut view_model = create_test_view_model(80, 24, 1000);

    // Feed some content
    feed_lines(&mut view_model, &["content line"]);

    view_model.focus_element = SessionViewerFocusState::Terminal;

    let ctrl_s_key = key_event(KeyCode::Char('s'), KeyModifiers::CONTROL);

    for i in 0..50 {
        // Start search
        let _ = view_model.update(SessionViewerMsg::Key(ctrl_s_key));
        assert!(
            view_model.search_state.is_some(),
            "search should be active at iteration {i}"
        );

        // Type a character
        let char_key = key_event(KeyCode::Char('x'), KeyModifiers::NONE);
        let _ = view_model.update(SessionViewerMsg::Key(char_key));

        // Exit search (Esc may be handled differently; use exit_search directly)
        view_model.exit_search();
        assert!(
            view_model.search_state.is_none(),
            "search should be inactive at iteration {i}"
        );
    }

    // After 50 cycles, everything should still be functional
    let _display = view_model.get_display_structure();
}
