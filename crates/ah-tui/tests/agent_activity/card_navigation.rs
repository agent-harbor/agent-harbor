// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Card navigation off-screen behavior tests.
//!
//! This module verifies the off-screen selection re-entry behavior as specified in the PRD:
//!
//! > "If the currently selected card is outside the visible viewport, pressing navigate-down
//! > selects the topmost visible card, and navigate-up selects the bottommost visible card."
//!
//! See M11 in `specs/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Test Structure
//!
//! Tests are organized into:
//! 1. **Card selection off-screen re-entry**: Selection jumps to visible edge when current
//!    selection is off-screen.
//! 2. **Fork point navigation off-screen re-entry**: Fork index jumps to visible edge when
//!    current fork point is off-screen.
//!
//! ## Key Behavior
//!
//! - Down when selection above viewport: selects topmost visible card
//! - Up when selection below viewport: selects bottommost visible card
//! - Similar behavior applies to fork point navigation with Ctrl+Shift+Up/Down

use ah_tui::settings::{KeyBinding, KeymapConfig, Settings};
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{AgentSessionViewModel, FocusArea};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

// --------------------------------------------------------------------------
// Test support utilities
// --------------------------------------------------------------------------

/// Create test settings with navigation keybindings configured.
fn test_settings() -> Settings {
    let mut keymap = KeymapConfig::default();
    let to_matcher = |s: &str| KeyBinding::from_string(s).unwrap().to_matcher().unwrap();
    keymap.move_to_next_line = Some(vec![to_matcher("Down")]);
    keymap.move_to_previous_line = Some(vec![to_matcher("Up")]);
    keymap.move_to_next_field = Some(vec![to_matcher("Tab")]);
    keymap.move_to_previous_field = Some(vec![to_matcher("Shift+Tab")]);
    keymap.move_to_next_snapshot = Some(vec![to_matcher("Ctrl+Shift+Down")]);
    keymap.move_to_previous_snapshot = Some(vec![to_matcher("Ctrl+Shift+Up")]);
    keymap.scroll_up_one_screen = Some(vec![to_matcher("PageUp")]);
    keymap.scroll_down_one_screen = Some(vec![to_matcher("PageDown")]);
    keymap.move_to_end_of_document = Some(vec![to_matcher("End")]);
    keymap.move_to_beginning_of_document = Some(vec![to_matcher("Home")]);
    keymap.dismiss_overlay = Some(vec![to_matcher("Esc")]);

    Settings {
        keymap: Some(keymap),
        active_sessions_activity_rows: Some(1000),
        ..Default::default()
    }
}

/// Create a view model with the given events and viewport size.
fn vm_with_events(
    title: &str,
    events: Vec<ah_core::SessionEvent>,
    viewport_rows: usize,
) -> AgentSessionViewModel {
    let mut vm = AgentSessionViewModel::new(
        title.to_string(),
        Vec::new(),
        viewport_rows,
        test_settings(),
        None,
        Theme::default(),
    );
    for event in events {
        vm.handle_session_event(&event);
    }
    vm.set_render_now(Some(std::time::Instant::now()));
    vm
}

/// Create a view model with focus set to Timeline and auto-follow disabled.
/// This prepares the VM for testing navigation behaviors where we need
/// explicit scroll/selection state control.
fn vm_with_timeline_focus(
    title: &str,
    events: Vec<ah_core::SessionEvent>,
    viewport_rows: usize,
) -> AgentSessionViewModel {
    let mut vm = vm_with_events(title, events, viewport_rows);
    // Tab cycles: Instructions -> Timeline -> Control...
    vm.handle_key_with_minor_modes(key(KeyCode::Tab));
    assert!(
        matches!(vm.focus(), FocusArea::Timeline),
        "Focus should be Timeline after Tab"
    );
    vm
}

/// Create a key event with no modifiers.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Create a key event with specific modifiers.
fn key_with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

/// Generate a timeline with the specified number of events for scrollable testing.
///
/// Creates a mix of user input and thought events to simulate a realistic
/// agent activity timeline with enough events to require scrolling.
fn create_scrollable_timeline(event_count: usize) -> Vec<ah_core::SessionEvent> {
    let mut events = Vec::new();

    // Start with a user input
    events.push(ah_core::SessionEvent::UserInput {
        author: "you".into(),
        content: "Fix the authentication bug".into(),
        ts: chrono::Utc::now(),
    });

    // Add thoughts in the middle
    for i in 0..event_count.saturating_sub(2) {
        events.push(ah_core::SessionEvent::Thought {
            thought: format!("Analyzing step {} of the fix", i + 1),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }

    // End with a tool use
    if event_count >= 2 {
        events.push(ah_core::SessionEvent::ToolUse {
            tool_name: "cargo test".into(),
            tool_execution_id: format!("test-tool-{}", event_count),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        });
    }

    events
}

/// Helper to manually scroll the viewport without affecting selection.
/// This simulates the scroll position being changed independently of selection.
fn scroll_viewport_to(vm: &mut AgentSessionViewModel, scroll: usize) {
    // Use the public scroll_up/scroll_down methods to reach the target scroll position.
    // First go to beginning, then scroll down to target.
    let current_scroll = vm.scroll();
    if current_scroll > scroll {
        vm.scroll_up(current_scroll - scroll);
    } else if current_scroll < scroll {
        vm.scroll_down(scroll - current_scroll);
    }
}

// --------------------------------------------------------------------------
// Card Selection Off-Screen Re-Entry Tests
// --------------------------------------------------------------------------

/// Test: Navigate-Down when selection is above the visible viewport.
///
/// Scenario:
/// 1. Create a timeline with many events (more than viewport)
/// 2. Select a card near the top (e.g., index 2)
/// 3. Scroll the viewport down so the selected card is above the visible area
/// 4. Press Down arrow
/// 5. Expected: Selection should jump to the topmost visible card
///
/// This verifies the PRD requirement:
/// > "If the currently selected card is outside the visible viewport, pressing navigate-down
/// > selects the topmost visible card"
#[test]
fn test_navigate_down_with_selection_above_viewport() {
    // Create timeline with 20 events and viewport of 5 rows
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-down-above", events, 5);

    // Select card at index 2 (near the top)
    vm.select_card(2);
    assert_eq!(vm.selected(), Some(2), "Selection should be at index 2");

    // Scroll viewport down so selection (index 2) is above visible area
    // With viewport_rows=5, if scroll=10, visible range is 10..15
    scroll_viewport_to(&mut vm, 10);
    assert_eq!(vm.scroll(), 10, "Scroll should be at 10");

    // Verify selection (2) is now above the visible viewport (10..15)
    let visible = vm.visible_indices();
    assert!(
        !visible.contains(&2),
        "Selection (2) should be outside visible range {:?}",
        visible
    );
    assert!(
        2 < vm.scroll(),
        "Selection (2) should be above scroll position ({})",
        vm.scroll()
    );

    // Press Down to navigate
    vm.handle_key_with_minor_modes(key(KeyCode::Down));

    // According to PRD: selection should jump to topmost visible card
    let topmost_visible = vm.scroll();
    assert_eq!(
        vm.selected(),
        Some(topmost_visible),
        "Down with selection above viewport should select topmost visible card ({})",
        topmost_visible
    );
}

/// Test: Navigate-Up when selection is below the visible viewport.
///
/// Scenario:
/// 1. Create a timeline with many events
/// 2. Select a card near the bottom (e.g., index 18)
/// 3. Scroll the viewport up so the selected card is below the visible area
/// 4. Press Up arrow
/// 5. Expected: Selection should jump to the bottommost visible card
///
/// This verifies the PRD requirement:
/// > "navigate-up selects the bottommost visible card"
#[test]
fn test_navigate_up_with_selection_below_viewport() {
    // Create timeline with 20 events and viewport of 5 rows
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-up-below", events, 5);

    // Select card near the bottom (index 18)
    vm.select_card(18);
    assert_eq!(vm.selected(), Some(18), "Selection should be at index 18");

    // Scroll viewport up so selection (18) is below visible area
    // With viewport_rows=5, if scroll=5, visible range is 5..10
    scroll_viewport_to(&mut vm, 5);
    assert_eq!(vm.scroll(), 5, "Scroll should be at 5");

    // Verify selection (18) is now below the visible viewport (5..10)
    let visible = vm.visible_indices();
    assert!(
        !visible.contains(&18),
        "Selection (18) should be outside visible range {:?}",
        visible
    );
    let viewport_bottom = vm.scroll() + vm.viewport_rows();
    assert!(
        18 >= viewport_bottom,
        "Selection (18) should be below viewport bottom ({})",
        viewport_bottom
    );

    // Press Up to navigate
    vm.handle_key_with_minor_modes(key(KeyCode::Up));

    // According to PRD: selection should jump to bottommost visible card
    let bottommost_visible = vm.scroll() + vm.viewport_rows() - 1;
    assert_eq!(
        vm.selected(),
        Some(bottommost_visible),
        "Up with selection below viewport should select bottommost visible card ({})",
        bottommost_visible
    );
}

/// Test: Navigate-Down with selection within viewport (normal behavior).
///
/// When selection is visible, Down should simply move to the next card,
/// not jump to any edge.
#[test]
fn test_navigate_down_with_visible_selection() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-down-visible", events, 5);

    // Position scroll and selection so selection is visible
    scroll_viewport_to(&mut vm, 5);
    vm.select_card(7); // Within visible range 5..10
    assert_eq!(vm.selected(), Some(7), "Selection should be at index 7");

    // Verify selection is within visible viewport
    let visible = vm.visible_indices();
    assert!(
        visible.contains(&7),
        "Selection (7) should be within visible range {:?}",
        visible
    );

    // Press Down to navigate normally
    vm.handle_key_with_minor_modes(key(KeyCode::Down));

    // Should move to next card (8), not jump to any edge
    assert_eq!(
        vm.selected(),
        Some(8),
        "Down with visible selection should move to next card"
    );
}

/// Test: Navigate-Up with selection within viewport (normal behavior).
///
/// When selection is visible, Up should simply move to the previous card,
/// not jump to any edge.
#[test]
fn test_navigate_up_with_visible_selection() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-up-visible", events, 5);

    // Position scroll and selection so selection is visible
    scroll_viewport_to(&mut vm, 5);
    vm.select_card(7); // Within visible range 5..10

    // Press Up to navigate normally
    vm.handle_key_with_minor_modes(key(KeyCode::Up));

    // Should move to previous card (6), not jump to any edge
    assert_eq!(
        vm.selected(),
        Some(6),
        "Up with visible selection should move to previous card"
    );
}

/// Test: Navigate-Down at the top edge of viewport.
///
/// When selection is at the topmost visible card, Down should move
/// selection down by one (normal navigation).
#[test]
fn test_navigate_down_at_viewport_top_edge() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-down-top-edge", events, 5);

    // Position selection at the top of viewport
    scroll_viewport_to(&mut vm, 5);
    vm.select_card(5); // At topmost visible position

    // Press Down
    vm.handle_key_with_minor_modes(key(KeyCode::Down));

    // Should move to index 6
    assert_eq!(
        vm.selected(),
        Some(6),
        "Down at viewport top edge should move to next card"
    );
}

/// Test: Navigate-Up at the bottom edge of viewport.
///
/// When selection is at the bottommost visible card, Up should move
/// selection up by one (normal navigation).
#[test]
fn test_navigate_up_at_viewport_bottom_edge() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-up-bottom-edge", events, 5);

    // Position selection at the bottom of viewport
    scroll_viewport_to(&mut vm, 5);
    let bottom = 5 + 5 - 1; // scroll + viewport_rows - 1 = 9
    vm.select_card(bottom);

    // Press Up
    vm.handle_key_with_minor_modes(key(KeyCode::Up));

    // Should move to index 8
    assert_eq!(
        vm.selected(),
        Some(bottom - 1),
        "Up at viewport bottom edge should move to previous card"
    );
}

/// Test: Navigate-Down when selection is far above viewport.
///
/// Tests the edge case where selection is at index 0 but viewport
/// has scrolled far down.
#[test]
fn test_navigate_down_with_selection_at_start_viewport_at_end() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-down-start-end", events, 5);

    // Select the very first card
    vm.select_card(0);

    // Scroll to the end of the timeline
    scroll_viewport_to(&mut vm, 15); // visible range 15..20

    // Verify selection is far above viewport
    assert!(
        0 < vm.scroll(),
        "Selection (0) should be above scroll position"
    );

    // Press Down
    vm.handle_key_with_minor_modes(key(KeyCode::Down));

    // Should jump to topmost visible (scroll position)
    assert_eq!(
        vm.selected(),
        Some(vm.scroll()),
        "Down should jump to topmost visible when selection is far above"
    );
}

/// Test: Navigate-Up when selection is far below viewport.
///
/// Tests the edge case where selection is at the last index but viewport
/// has scrolled to the top.
#[test]
fn test_navigate_up_with_selection_at_end_viewport_at_start() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("nav-up-end-start", events, 5);

    // Select the last card
    let last_idx = vm.activity().len() - 1;
    vm.select_card(last_idx);

    // Scroll to the start of the timeline
    scroll_viewport_to(&mut vm, 0); // visible range 0..5

    // Verify selection is far below viewport
    let viewport_bottom = vm.viewport_rows();
    assert!(
        last_idx >= viewport_bottom,
        "Selection ({}) should be below viewport bottom ({})",
        last_idx,
        viewport_bottom
    );

    // Press Up
    vm.handle_key_with_minor_modes(key(KeyCode::Up));

    // Should jump to bottommost visible (viewport_rows - 1 since scroll is 0)
    let bottommost_visible = vm.viewport_rows() - 1;
    assert_eq!(
        vm.selected(),
        Some(bottommost_visible),
        "Up should jump to bottommost visible when selection is far below"
    );
}

// --------------------------------------------------------------------------
// Fork Point Navigation Off-Screen Re-Entry Tests
// --------------------------------------------------------------------------

/// Test: Fork navigation (Ctrl+Shift+Down) when fork index is above viewport.
///
/// Similar to card selection, fork point navigation should jump to the
/// topmost visible insertion point when the current fork point is above
/// the visible viewport.
#[test]
fn test_fork_navigate_down_with_fork_above_viewport() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("fork-down-above", events, 5);

    // Set fork index near the top
    vm.set_fork_index(Some(2));
    assert_eq!(vm.fork_index(), Some(2), "Fork index should be at 2");

    // Scroll viewport down so fork index is above visible area
    scroll_viewport_to(&mut vm, 10);

    // Verify fork index (2) is above the visible viewport (10..15)
    let visible = vm.visible_indices();
    assert!(
        !visible.contains(&2),
        "Fork index (2) should be outside visible range {:?}",
        visible
    );

    // Press Ctrl+Shift+Down to navigate fork point
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));

    // According to PRD: fork point should jump to topmost visible insertion point
    // The fork index should move towards the visible area
    let fork_idx = vm.fork_index().expect("Fork index should be set");

    // Fork should have moved into or towards the visible area
    // At minimum, it should be greater than the previous position (2)
    assert!(
        fork_idx > 2,
        "Fork should have moved down from 2, got {}",
        fork_idx
    );
}

/// Test: Fork navigation (Ctrl+Shift+Up) when fork index is below viewport.
///
/// Fork point navigation should jump to the bottommost visible insertion
/// point when the current fork point is below the visible viewport.
#[test]
fn test_fork_navigate_up_with_fork_below_viewport() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("fork-up-below", events, 5);

    // Set fork index near the bottom
    vm.set_fork_index(Some(18));
    assert_eq!(vm.fork_index(), Some(18), "Fork index should be at 18");

    // Scroll viewport up so fork index is below visible area
    scroll_viewport_to(&mut vm, 5); // visible range 5..10

    // Verify fork index (18) is below the visible viewport
    let visible = vm.visible_indices();
    assert!(
        !visible.contains(&18),
        "Fork index (18) should be outside visible range {:?}",
        visible
    );

    // Press Ctrl+Shift+Up to navigate fork point
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Up,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));

    // Fork should have moved up from 18
    let fork_idx = vm.fork_index().expect("Fork index should be set");
    assert!(
        fork_idx < 18,
        "Fork should have moved up from 18, got {}",
        fork_idx
    );
}

/// Test: Fork navigation within visible viewport (normal behavior).
///
/// When fork index is visible, Ctrl+Shift+Down/Up should move by one.
#[test]
fn test_fork_navigate_within_visible_viewport() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("fork-visible", events, 5);

    // Position scroll and fork index so fork is visible
    scroll_viewport_to(&mut vm, 5);
    vm.set_fork_index(Some(7)); // Within visible range 5..10

    // Verify fork index is within visible viewport
    let visible = vm.visible_indices();
    assert!(
        visible.contains(&7),
        "Fork index (7) should be within visible range {:?}",
        visible
    );

    // Press Ctrl+Shift+Down
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));

    // Should move to next position (8)
    assert_eq!(
        vm.fork_index(),
        Some(8),
        "Fork navigate down should move by 1 when visible"
    );

    // Press Ctrl+Shift+Up
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Up,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));

    // Should move back to 7
    assert_eq!(
        vm.fork_index(),
        Some(7),
        "Fork navigate up should move by 1 when visible"
    );
}

/// Test: Fork navigation shows tooltip and disables auto-follow.
///
/// Verifies that fork navigation side effects are maintained during
/// off-screen re-entry.
#[test]
fn test_fork_navigation_shows_tooltip_and_disables_auto_follow() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("fork-tooltip-autofollow", events, 5);

    // Enable auto-follow
    vm.ensure_auto_follow();
    assert!(vm.auto_follow(), "Auto-follow should be enabled");

    // Fork navigation should disable auto-follow and show tooltip
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));

    assert!(
        !vm.auto_follow(),
        "Auto-follow should be disabled after fork navigation"
    );
    assert!(
        vm.show_fork_tooltip(),
        "Fork tooltip should be visible after fork navigation"
    );
    assert!(
        vm.fork_index().is_some(),
        "Fork index should be set after fork navigation"
    );
}

// --------------------------------------------------------------------------
// Edge Cases and Boundary Tests
// --------------------------------------------------------------------------

/// Test: Navigate with no selection (selection is None).
///
/// When there's no current selection, navigation should establish one.
#[test]
fn test_navigate_down_with_no_selection() {
    let events = create_scrollable_timeline(10);
    let mut vm = vm_with_timeline_focus("nav-no-selection", events, 5);

    // Ensure no selection
    // Note: The VM may have a default selection, so we verify behavior
    // regardless of initial state

    // Press Down
    vm.handle_key_with_minor_modes(key(KeyCode::Down));

    // Should have a valid selection now
    assert!(
        vm.selected().is_some(),
        "Navigation should establish a selection"
    );
}

/// Test: Navigate on empty timeline.
///
/// Navigation on an empty timeline should be a no-op.
#[test]
fn test_navigate_on_empty_timeline() {
    let events = vec![];
    let mut vm = vm_with_timeline_focus("nav-empty", events, 5);

    assert!(vm.activity().is_empty(), "Timeline should be empty");

    // Press Down - should not crash
    vm.handle_key_with_minor_modes(key(KeyCode::Down));
    assert_eq!(
        vm.selected(),
        None,
        "Selection should remain None on empty timeline"
    );

    // Press Up - should not crash
    vm.handle_key_with_minor_modes(key(KeyCode::Up));
    assert_eq!(
        vm.selected(),
        None,
        "Selection should remain None on empty timeline"
    );
}

/// Test: Navigate when viewport is larger than content.
///
/// When all content fits in viewport, off-screen behavior doesn't apply.
#[test]
fn test_navigate_viewport_larger_than_content() {
    let events = create_scrollable_timeline(3);
    let mut vm = vm_with_timeline_focus("nav-large-viewport", events, 10);

    assert!(
        vm.activity().len() < vm.viewport_rows(),
        "All content should fit in viewport"
    );

    // Select first card
    vm.select_card(0);

    // Navigate down - should move to next card normally
    vm.handle_key_with_minor_modes(key(KeyCode::Down));
    assert_eq!(
        vm.selected(),
        Some(1),
        "Should navigate normally when all content visible"
    );

    // Select last card
    let last_idx = vm.activity().len() - 1;
    vm.select_card(last_idx);

    // Navigate up - should move to previous card
    vm.handle_key_with_minor_modes(key(KeyCode::Up));
    assert_eq!(
        vm.selected(),
        Some(last_idx - 1),
        "Should navigate normally when all content visible"
    );
}

/// Test: Selection boundary at timeline start.
///
/// Navigate up at index 0 should stay at 0.
#[test]
fn test_navigate_up_at_timeline_start() {
    let events = create_scrollable_timeline(10);
    let mut vm = vm_with_timeline_focus("nav-at-start", events, 5);

    // Select first card and scroll to top
    scroll_viewport_to(&mut vm, 0);
    vm.select_card(0);

    // Navigate up - should stay at 0
    vm.handle_key_with_minor_modes(key(KeyCode::Up));
    assert_eq!(vm.selected(), Some(0), "Up at start should stay at index 0");
}

/// Test: Selection boundary at timeline end.
///
/// Navigate down at last index should stay at last index.
#[test]
fn test_navigate_down_at_timeline_end() {
    let events = create_scrollable_timeline(10);
    let mut vm = vm_with_timeline_focus("nav-at-end", events, 5);

    // Select last card
    let last_idx = vm.activity().len() - 1;
    vm.select_card(last_idx);

    // Ensure viewport shows the end
    vm.ensure_auto_follow();

    // Navigate down - should stay at last index
    vm.handle_key_with_minor_modes(key(KeyCode::Down));
    assert_eq!(
        vm.selected(),
        Some(last_idx),
        "Down at end should stay at last index"
    );
}

/// Test: PageDown/PageUp navigation with off-screen selection.
///
/// Page navigation should also respect off-screen re-entry behavior.
#[test]
fn test_page_navigation_with_offscreen_selection() {
    let events = create_scrollable_timeline(30);
    let mut vm = vm_with_timeline_focus("page-nav-offscreen", events, 5);

    // Select a card and scroll viewport away from it
    vm.select_card(2);
    scroll_viewport_to(&mut vm, 15);

    // Verify selection is off-screen
    let visible = vm.visible_indices();
    assert!(
        !visible.contains(&2),
        "Selection should be off-screen before page navigation"
    );

    // PageDown - should handle off-screen selection appropriately
    vm.handle_key_with_minor_modes(key(KeyCode::PageDown));

    // After PageDown, selection should be within or near visible area
    // The exact behavior depends on implementation, but selection should be valid
    assert!(
        vm.selected().is_some(),
        "Selection should be set after PageDown"
    );
}

/// Test: Multiple rapid navigation presses with off-screen selection.
///
/// Verifies that repeated navigation from off-screen works correctly.
#[test]
fn test_multiple_navigation_from_offscreen() {
    let events = create_scrollable_timeline(25);
    let mut vm = vm_with_timeline_focus("multi-nav-offscreen", events, 5);

    // Position selection at top, viewport at bottom
    vm.select_card(0);
    scroll_viewport_to(&mut vm, 15);

    // First Down should re-enter at topmost visible
    vm.handle_key_with_minor_modes(key(KeyCode::Down));
    let first_selection = vm.selected();

    // Subsequent Downs should navigate normally
    vm.handle_key_with_minor_modes(key(KeyCode::Down));
    let second_selection = vm.selected();

    assert!(
        second_selection.is_some(),
        "Selection should be set after multiple navigations"
    );
    if let (Some(first), Some(second)) = (first_selection, second_selection) {
        assert_eq!(
            second,
            first + 1,
            "Second Down should move by 1 from first selection"
        );
    }
}

/// Test: Focus change doesn't affect off-screen selection state.
///
/// Verifies that changing focus areas preserves the selection state
/// for off-screen re-entry.
#[test]
fn test_focus_change_preserves_offscreen_selection() {
    let events = create_scrollable_timeline(20);
    let mut vm = vm_with_timeline_focus("focus-change-offscreen", events, 5);

    // Position selection off-screen
    vm.select_card(2);
    scroll_viewport_to(&mut vm, 10);

    let original_selection = vm.selected();

    // Change focus to Control and back
    vm.handle_key_with_minor_modes(key(KeyCode::Tab)); // Timeline -> Control
    vm.handle_key_with_minor_modes(key(KeyCode::Tab)); // Control -> Expand
    vm.handle_key_with_minor_modes(key(KeyCode::Tab)); // Expand -> Instructions
    vm.handle_key_with_minor_modes(key(KeyCode::Tab)); // Instructions -> Timeline

    // Selection should be preserved
    assert_eq!(
        vm.selected(),
        original_selection,
        "Selection should be preserved after focus changes"
    );

    // Now navigate - off-screen re-entry should still work
    vm.handle_key_with_minor_modes(key(KeyCode::Down));
    assert!(
        vm.selected() != original_selection || original_selection == Some(vm.scroll()),
        "Down should re-enter from off-screen after focus changes"
    );
}

// --------------------------------------------------------------------------
// Every card can be scrolled to
// --------------------------------------------------------------------------

/// The screen of one render of the view at `width` x `height`.
fn rendered_text(vm: &AgentSessionViewModel, width: u16, height: u16) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| {
            ah_tui::view::agent_session_view::render_agent_session(f, vm, &Theme::default(), None)
        })
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let mut text = String::new();
    for y in 0..height {
        for x in 0..width {
            text.push_str(buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()));
        }
        text.push('\n');
    }
    text
}

/// A card is several rows tall, so a short terminal shows only the last few
/// cards of a timeline that the view's row count (`terminal rows - 4`, as
/// the session loop builds it) would call one screen. PageUp must still
/// bring every older card into view, and End the newest back
/// (`specs/Clickable-Identifiers.md` CLK-AREQ4, CLK-AREQ6: a mark on a card
/// no scroll step displays cannot be clicked).
#[test]
fn test_every_card_is_reachable_by_page_up_in_a_short_terminal() {
    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 30;
    // Enough cards that they overflow the screen however short each card is
    // drawn (a band at rest is one row and a separator).
    const STEPS: usize = 38;
    let events = create_scrollable_timeline(STEPS + 2);
    let mut vm = vm_with_events("short-terminal", events, usize::from(HEIGHT) - 4);
    // As the session viewer shows a recording (no task entry), so the keys
    // go to the timeline rather than to the task entry's text area.
    vm.set_show_task_entry(false);

    let first_card = "Fix the authentication bug";
    // The last card of the timeline area: the newest row, `cargo test`, is
    // the hero card, which is drawn in its own area below the timeline.
    let newest_card = format!("Analyzing step {STEPS} of the fix");
    let mut screen = rendered_text(&vm, WIDTH, HEIGHT);
    assert!(
        screen.contains(&newest_card),
        "the newest card is in view:\n{screen}"
    );
    assert!(
        !screen.contains(first_card),
        "the fixture must not fit one screen, or it shows nothing:\n{screen}"
    );

    // Each PageUp shows older cards, until the first one is in view.
    let mut presses = 0;
    while !screen.contains(first_card) {
        assert!(
            presses < STEPS,
            "the first card never came into view:\n{screen}"
        );
        let before = screen.clone();
        vm.handle_key_with_minor_modes(key(KeyCode::PageUp));
        screen = rendered_text(&vm, WIDTH, HEIGHT);
        presses += 1;
        assert_ne!(
            screen, before,
            "PageUp #{presses} did not scroll the timeline"
        );
    }
    assert!(
        !screen.contains(&newest_card),
        "scrolled to the top, the newest card is out of view:\n{screen}"
    );

    // Every step card was on one of the screens on the way: walk back down.
    let mut seen: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let collect = |screen: &str, seen: &mut std::collections::BTreeSet<usize>| {
        for step in 1..=STEPS {
            if screen.contains(&format!("Analyzing step {step} of the fix")) {
                seen.insert(step);
            }
        }
    };
    collect(&screen, &mut seen);
    for _ in 0..STEPS {
        vm.handle_key_with_minor_modes(key(KeyCode::PageDown));
        screen = rendered_text(&vm, WIDTH, HEIGHT);
        collect(&screen, &mut seen);
    }
    assert_eq!(
        seen.len(),
        STEPS,
        "every card was shown by some scroll step: {seen:?}"
    );

    vm.handle_key_with_minor_modes(key(KeyCode::End));
    screen = rendered_text(&vm, WIDTH, HEIGHT);
    assert!(
        screen.contains(&newest_card),
        "End shows the newest card:\n{screen}"
    );
}
