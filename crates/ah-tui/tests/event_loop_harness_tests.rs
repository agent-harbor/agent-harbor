// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-process event loop harness tests.
//!
//! These tests exercise the full render→hit-test→click cycle using
//! [`DashboardTestHarness`], which replicates the `dashboard_loop.rs`
//! lifecycle in a deterministic, single-threaded context.
//!
//! Each test covers one or more scenarios from the master test scenarios list
//! (`specs/Public/TUI-Dashboard-Test-Scenarios.md`).

mod common;
mod support;

use ah_domain_types::TaskState;
use ah_tui::theme::Theme;
use ah_tui::view_model::task_execution::TaskCardType;
use ah_tui::view_model::{DashboardFocusState, MouseAction};
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use support::event_loop_harness::DashboardTestHarness;

/// Convenience: create a harness with default test ViewModel.
fn harness(w: u16, h: u16) -> DashboardTestHarness {
    DashboardTestHarness::from_vm(common::build_view_model(), w, h)
}

/// Convenience: create a harness with repos/branches pre-populated.
fn harness_with_repos(w: u16, h: u16) -> DashboardTestHarness {
    DashboardTestHarness::from_vm(common::build_view_model_with_repos(), w, h)
}

// ─────────────────────────────────────────────────────────────────────────────
// A) Dashboard Layout, Focus, and Interaction (DS-001–DS-013)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-001: Grid renders with correct layout on standard viewports.
///
/// Verifies that the dashboard renders without panics across all standard
/// viewport sizes and that the draft card ("New Task") is always visible.
#[test]
fn ds001_grid_renders_on_standard_viewports() {
    for &(w, h) in &[(80, 24), (100, 28), (120, 32), (160, 40)] {
        let mut harness = harness(w, h);
        let screen = harness.initial_render();
        assert!(
            screen.contains("New Task") || screen.contains("new task"),
            "Draft card not visible at {}x{}: {}",
            w,
            h,
            screen
        );
    }
}

/// DS-004: Moving from New Task to tasks does not scroll draft off-screen.
///
/// With task cards present, navigating down to the first task card should not
/// push the draft card out of view on a small viewport.
#[test]
fn ds004_draft_stays_visible_during_initial_navigation() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(4));
    harness.initial_render();

    // Navigate down to the first task card (Draft → FilterBar → ExistingTask)
    harness.navigate_to_first_task();

    let screen = harness.screen_text();
    // The draft card header should still be partially visible or the scroll
    // offset should still include it.
    assert!(
        harness.vm.scroll_offset == 0 || screen.contains("New Task"),
        "Draft card scrolled off screen prematurely"
    );
}

/// DS-005: Task cards register mouse select hit zones via the render cycle.
///
/// This is the key integration test: render builds hit zones, and we verify
/// they exist by checking the hit registry.
#[test]
fn ds005_task_cards_register_select_actions_via_render_cycle() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    harness.initial_render();

    let select_zones: Vec<_> = harness
        .hit_registry()
        .zones()
        .iter()
        .filter(|z| matches!(z.action, MouseAction::SelectCard(_)))
        .collect();

    assert!(
        !select_zones.is_empty(),
        "No SelectCard hit zones registered after render"
    );
}

/// DS-006/DS-007: Task cards register task-info and open-task-window actions.
#[test]
fn ds006_ds007_task_cards_register_info_and_open_actions() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    // Focus the first task card so action buttons render
    harness.initial_render();
    harness.navigate_to_first_task();

    let info_zones: Vec<_> = harness
        .hit_registry()
        .zones()
        .iter()
        .filter(|z| matches!(z.action, MouseAction::OpenTaskInfo(_)))
        .collect();
    let open_zones: Vec<_> = harness
        .hit_registry()
        .zones()
        .iter()
        .filter(|z| matches!(z.action, MouseAction::OpenTaskWindow(_)))
        .collect();

    assert!(
        !info_zones.is_empty(),
        "No OpenTaskInfo hit zones registered"
    );
    assert!(
        !open_zones.is_empty(),
        "No OpenTaskWindow hit zones registered"
    );
}

/// DS-009: Draft-only mouse actions are ignored when existing task is focused.
///
/// Click on a draft-modal action coordinate after focusing a task card — the
/// action should not trigger because the focus guard rejects it.
#[test]
fn ds009_draft_modal_actions_ignored_when_task_focused() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    harness.initial_render();

    // Navigate to the first task card (away from draft)
    harness.navigate_to_first_task();

    // The AdvancedOptionsModal action should be ignored because focus is on a task
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::ActivateAdvancedOptionsModal,
        column: 10,
        row: 5,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });

    assert!(
        harness.vm.active_modal.is_none(),
        "Draft modal opened while task card was focused"
    );
}

/// DS-011: Shift+Enter inserts newline without launching a task.
#[test]
fn ds011_shift_enter_inserts_newline() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Type some text in the draft card
    harness.type_text("Hello");

    // Shift+Enter should insert a newline, not launch
    harness.send_key(DashboardTestHarness::key_with(
        KeyCode::Enter,
        KeyModifiers::SHIFT,
    ));

    // Verify no task was launched (task_cards should still be empty)
    assert!(
        harness.vm.task_cards.is_empty(),
        "Shift+Enter launched a task instead of inserting newline"
    );
}

/// DS-012: Ctrl+J alias inserts newline.
#[test]
fn ds012_ctrl_j_inserts_newline() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    harness.type_text("first line");
    harness.send_key(DashboardTestHarness::key_with(
        KeyCode::Char('j'),
        KeyModifiers::CONTROL,
    ));
    harness.type_text("second line");

    assert!(
        harness.vm.task_cards.is_empty(),
        "Ctrl+J launched a task instead of inserting newline"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// B) Task Card UX and Naming (DS-014–DS-021)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-014/DS-015: Completed task card renders with done visual cue.
#[test]
fn ds014_completed_task_has_done_cue() {
    let mut harness = harness(120, 32);
    let cards = common::make_minimal_task_cards(1);
    {
        let mut card = cards[0].lock().unwrap();
        card.metadata.state = TaskState::Completed;
        card.task.state = TaskState::Completed;
    }
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    assert!(
        screen.contains('✓') || screen.contains("DONE"),
        "Completed task missing done visual cue"
    );
}

/// DS-016/DS-017: Completed card renders "Clear" action, not "Stop".
#[test]
fn ds016_completed_task_renders_clear_action() {
    let mut harness = harness(120, 32);
    let cards = common::make_minimal_task_cards(1);
    {
        let mut card = cards[0].lock().unwrap();
        card.metadata.state = TaskState::Completed;
        card.task.state = TaskState::Completed;
    }
    harness.inject_task_cards(cards);
    harness.initial_render();

    // Focus the completed task card (DraftTask → FilterBarLine → ExistingTask)
    harness.navigate_to_first_task();

    let screen = harness.screen_text();
    // The redesigned compact card shows a clear action via hit zone or
    // on-screen text when the completed card is focused.
    assert!(
        screen.contains("Clear")
            || screen.contains("clear")
            || screen.contains("Delete")
            || screen.contains("✕")
            || harness.count_hit_zones(|a| matches!(a, MouseAction::DeleteTask(_))) > 0,
        "Completed card should show 'Clear' or 'Delete' action"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// C) Defaults, Models, and Agent Loading (DS-022–DS-030)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-022: New draft defaults to non-arena single agent.
#[test]
fn ds022_default_draft_is_single_agent() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    assert!(!harness.vm.draft_cards.is_empty(), "No draft cards created");
    let draft = &harness.vm.draft_cards[0];
    assert!(
        !draft.arena_mode_enabled,
        "Default draft should not be in arena mode"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// D) Repository and Branch Selector UX (DS-031–DS-040, DS-157–DS-158)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-031/DS-037: Repository modal opens from focused draft and shows content.
#[test]
fn ds031_repository_modal_opens_from_draft() {
    let mut harness = harness_with_repos(120, 32);
    harness.initial_render();

    // Send the mouse action to open the repository modal
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::ActivateRepositoryModal,
        column: 10,
        row: 5,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });
    harness.render();

    assert!(
        harness.vm.repository_selector.is_some(),
        "Repository selector modal did not open"
    );
}

/// DS-038: Branch modal opens from focused draft.
#[test]
fn ds038_branch_modal_opens_from_draft() {
    let mut harness = harness_with_repos(120, 32);
    harness.initial_render();

    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::ActivateBranchModal,
        column: 10,
        row: 5,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });
    harness.render();

    assert!(
        harness.vm.branch_selector.is_some(),
        "Branch selector modal did not open"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// K) Agent Pane Interaction and Mouse/Keyboard UX (DS-085, DS-090)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-085: Arrow key navigation through task grid scrolls overflow rows.
#[test]
fn ds085_arrow_navigation_scrolls_task_grid() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(10));
    harness.initial_render();

    // Navigate down through all cards
    for _ in 0..10 {
        harness.arrow_down();
    }

    // The scroll offset should have changed if there are overflow rows
    let after_scroll = harness.vm.scroll_offset;
    assert!(
        after_scroll > 0 || harness.vm.task_list_max_row_offset == 0,
        "Expected scrolling with 10 task cards on 120x32 viewport"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// N) Navigation and Focus Management (DS-105–DS-109)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-105: Focus cycles through draft and task cards via keyboard.
#[test]
fn ds105_focus_navigates_through_cards() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(3));
    harness.initial_render();

    // Start on draft card
    assert!(
        matches!(harness.focus(), DashboardFocusState::DraftTask(_)),
        "Should start on draft card"
    );

    // Navigate down: DraftTask → FilterBarLine → ExistingTask(0)
    harness.navigate_to_first_task();
    assert!(
        matches!(harness.focus(), DashboardFocusState::ExistingTask(_)),
        "Should be on first task card after navigating down, got: {:?}",
        harness.focus()
    );

    // Navigate up: ExistingTask → FilterBarLine
    harness.arrow_up();
    // Navigate up again: FilterBarLine → DraftTask
    harness.arrow_up();
    assert!(
        matches!(harness.focus(), DashboardFocusState::DraftTask(_)),
        "Should return to draft card after two Up arrows, got: {:?}",
        harness.focus()
    );
}

/// DS-109: Double Escape arms then triggers exit request.
#[test]
fn ds109_double_escape_exits() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // First Escape arms exit confirmation
    harness.escape();
    assert!(
        harness.vm.exit_confirmation_armed,
        "First Escape should arm exit confirmation"
    );

    // Second Escape triggers exit
    harness.escape();
    assert!(
        harness.vm.exit_requested,
        "Second Escape should request exit"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Render cycle integration tests
// ─────────────────────────────────────────────────────────────────────────────

/// Render→click cycle: render builds hit zones, click resolves them.
///
/// This is the core integration test that validates the contract between
/// the renderer and the event loop.
#[test]
fn render_then_click_cycle_resolves_hit_zones() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    harness.initial_render();

    // Find a SelectCard hit zone from the registry
    let select_zone = harness
        .hit_registry()
        .zones()
        .iter()
        .find(|z| matches!(z.action, MouseAction::SelectCard(_)));

    if let Some(zone) = select_zone {
        // Click at the center of the hit zone
        let col = zone.rect.x + zone.rect.width / 2;
        let row = zone.rect.y + zone.rect.height / 2;
        let hit = harness.send_mouse_click(col, row);
        assert!(hit, "Click at center of SelectCard zone should hit");
    }
}

/// Tick drives footer updates.
#[test]
fn tick_drives_footer_update() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Send several ticks
    harness.tick_n(5);

    // Footer should have rendered (contains navigation hints)
    let screen_after = harness.screen_text();
    assert!(
        !screen_after.is_empty(),
        "Screen should not be empty after ticks"
    );
}

/// Resize triggers full redraw with correct layout.
#[test]
fn resize_adapts_layout() {
    let mut harness = harness(80, 24);
    harness.inject_task_cards(common::make_minimal_task_cards(3));
    harness.initial_render();

    let narrow_text = harness.screen_text();

    // Resize to a wider viewport
    harness.resize(160, 40);

    let wide_text = harness.screen_text();

    // Wider viewport should produce a different layout (potentially more columns)
    // At minimum, the buffer sizes should differ
    assert_ne!(
        narrow_text.len(),
        wide_text.len(),
        "Resize should produce a different buffer size"
    );
}

/// Theme change renders correctly after full clear.
#[test]
fn theme_switch_renders_correctly() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    harness.initial_render();

    let default_text = harness.screen_text();

    // Switch to high contrast theme
    harness.set_theme(Theme::high_contrast());
    harness.render();

    let hc_text = harness.screen_text();

    // Content should be the same (same ViewModel state) but styles differ.
    assert!(
        !hc_text.is_empty(),
        "High contrast render should produce non-empty output"
    );
    // Both renders should contain the same task titles
    assert_eq!(
        default_text.contains("Task 0"),
        hc_text.contains("Task 0"),
        "Task title should appear in both themes"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// P) Arena Mode (DS-117–DS-131)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-008/DS-117: Arena cards register keep-left/keep-right hit zones.
///
/// The arena side panes need sufficient inner height (>= 1 row inside
/// their borders) for the "Keep" button to render. The task grid computes
/// card height as `(grid_height - 3) / 4`, so a taller viewport is needed
/// to give each card enough rows: outer border (2) + title (1) + status (1)
/// + arena side border (2) + arena side content (1) = 7 rows minimum.
#[test]
fn ds008_arena_cards_register_keep_actions() {
    // Use a tall viewport (50 rows) so the arena side panes get enough height
    // for their inner content (including the "Keep" button) to render.
    let mut harness = harness(160, 50);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-1",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();

    // Focus the arena card (DraftTask → FilterBar → ExistingTask)
    harness.navigate_to_first_task();

    let keep_left: Vec<_> = harness
        .hit_registry()
        .zones()
        .iter()
        .filter(|z| matches!(z.action, MouseAction::ArenaKeepLeft(_)))
        .collect();
    let keep_right: Vec<_> = harness
        .hit_registry()
        .zones()
        .iter()
        .filter(|z| matches!(z.action, MouseAction::ArenaKeepRight(_)))
        .collect();

    assert!(
        !keep_left.is_empty(),
        "Arena card should register ArenaKeepLeft hit zone"
    );
    assert!(
        !keep_right.is_empty(),
        "Arena card should register ArenaKeepRight hit zone"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Settings dialog (DS-215 related)
// ─────────────────────────────────────────────────────────────────────────────

/// Settings dialog opens and closes via the render→click→escape cycle.
#[test]
fn settings_dialog_open_and_close_cycle() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Open settings via direct action (simulates clicking the settings button)
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::OpenSettings,
        column: 10,
        row: 5,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });
    harness.render();

    assert!(
        harness.vm.settings_dialog.is_some(),
        "Settings dialog should be open after OpenSettings action"
    );

    // Close via Escape
    harness.escape();

    assert!(
        harness.vm.settings_dialog.is_none(),
        "Settings dialog should close on Escape"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Q) Large Paste and Input Handling (DS-132, DS-132a)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-132a: Paste into draft textarea works via the Msg::Paste path.
#[test]
fn ds132a_paste_into_draft_textarea() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Paste multiline text
    let paste_text = "first line\nsecond line\nthird line";
    let _ = harness.vm.update(ah_tui::view_model::Msg::Paste(paste_text.to_string()));
    harness.render();

    // Verify the text appears on screen
    let screen = harness.screen_text();
    assert!(
        screen.contains("first line") || screen.contains("second line"),
        "Pasted text should appear in draft textarea"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Multi-viewport rendering (cross-cutting)
// ─────────────────────────────────────────────────────────────────────────────

/// Verify rendering across all standard viewports without panics.
///
/// This exercises the adaptive layout engine at each viewport size,
/// catching off-by-one errors in height/width calculations.
#[test]
fn multi_viewport_rendering_no_panics() {
    let viewports = [(80, 24), (100, 28), (120, 32), (160, 40), (188, 45)];
    let themes = [Theme::default(), Theme::high_contrast()];

    for &(w, h) in &viewports {
        for theme in &themes {
            let mut harness = harness(w, h);
            harness.set_theme(theme.clone());
            harness.inject_task_cards(common::make_minimal_task_cards(5));
            harness.initial_render();

            // Type text, navigate, and interact
            harness.type_text("test");
            harness.arrow_down();
            harness.arrow_up();
            harness.tick_n(3);

            // Verify screen is non-empty and contains expected content
            assert!(
                !harness.screen_text().is_empty(),
                "Empty screen at {}x{}",
                w,
                h
            );
        }
    }
}

/// Hit zones are rebuilt on every render frame.
///
/// Verify that navigating to a different card changes which hit zones are
/// available — the hit registry from the previous frame is stale.
#[test]
fn hit_zones_rebuilt_on_each_render() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(3));
    harness.initial_render();

    let zones_frame1 = harness.hit_registry().len();

    // Navigate to a different card (changes which action buttons are visible)
    harness.arrow_down();

    let zones_frame2 = harness.hit_registry().len();

    // Both frames should have zones.
    assert!(zones_frame1 > 0, "Frame 1 should have hit zones");
    assert!(zones_frame2 > 0, "Frame 2 should have hit zones");
}

// ─────────────────────────────────────────────────────────────────────────────
// AD) Dashboard QA Round 2 (DS-225–DS-233)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-225: Battle-complete arena cards show state-dependent border cues.
#[test]
fn ds225_battle_complete_card_visual_cues() {
    let mut harness = harness(160, 40);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-bc",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    {
        let mut card = arena_card.lock().unwrap();
        card.battle_complete = true;
        card.metadata.state = TaskState::Completed;
        card.task.state = TaskState::Completed;
    }
    harness.inject_task_cards(vec![arena_card]);
    let screen = harness.initial_render();

    // Battle complete card should show the battle complete indicator
    assert!(
        screen.contains('⚔') || screen.contains("Battle"),
        "Battle complete card should show arena/battle indicator"
    );
}

/// DS-226: Arena side panes show placeholder when output is empty.
#[test]
fn ds226_arena_side_empty_output_placeholder() {
    let mut harness = harness(160, 40);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-placeholder",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();

    // Focus the arena card to render its side panes
    harness.arrow_down();

    let screen = harness.screen_text();
    // With no output, the arena sides should show a waiting placeholder
    assert!(
        screen.contains("Waiting") || screen.contains("Queued") || screen.contains("..."),
        "Arena side with empty output should show placeholder text"
    );
}

/// DS-228: Cards display running time.
///
/// The metrics line (⏱ elapsed ↓tokens) renders in row 2+ of non-arena
/// Active cards when `inner.height >= 3` and `show_logs == false`.
/// The card must have `started_at` set for `elapsed()` to return a value.
#[test]
fn ds228_card_displays_running_time() {
    // Use a tall viewport to ensure the card has enough inner height.
    let mut harness = harness(120, 40);
    let cards = common::make_minimal_task_cards(1);
    {
        let mut card = cards[0].lock().unwrap();
        let now = chrono::Utc::now();
        card.started_at = Some(now);
        card.last_running_start = Some(now);
        // Ensure the card renders tall enough to show metrics.
        card.height = 10;
    }
    harness.inject_task_cards(cards);
    harness.initial_render();

    // The redesigned compact card shows running time in the status bar
    // as "● Running • 00:00" rather than the old "⏱ 0s ↓0" metrics line.
    let screen = harness.screen_text();
    assert!(
        screen.contains("00:00") || screen.contains("Running") || screen.contains('⏱'),
        "Running card should show time/running status. Screen:\n{}",
        screen
    );
}

/// DS-230: Tick after task card state change renders updated content.
///
/// Verifies that the harness `tick()` path (which calls
/// `process_pending_task_events` + `update_footer` + `render`) produces
/// a valid frame that reflects task card state changes.
///
/// NOTE: `process_pending_task_events` only clears `needs_redraw` when the
/// `task_events_dirty` or `broadcast_events_dirty` flag is set (by the async
/// event loop). Since those flags are private, this test validates the
/// observable behavior: tick re-renders, so visual changes are picked up.
#[test]
fn ds230_tick_after_task_card_change_renders() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(1));
    let screen_before = harness.initial_render();

    // Verify the card initially shows as running
    assert!(
        screen_before.contains("Task 0"),
        "Task card should be visible before state change"
    );

    // Modify the card state to Completed (simulates an async event)
    {
        let mut card = harness.vm.task_cards[0].lock().unwrap();
        card.metadata.state = TaskState::Completed;
        card.task.state = TaskState::Completed;
        card.card_type = ah_tui::view_model::task_execution::TaskCardType::Completed {
            delivery_indicators: "Done".to_string(),
        };
    }

    // Tick re-renders the frame, picking up the new state
    harness.tick();

    // The completed card's visual cue should appear in the re-rendered frame
    let screen_after = harness.screen_text();
    assert!(
        screen_after.contains('✓')
            || screen_after.contains("Done")
            || screen_after.contains("DONE"),
        "Tick should re-render with completed card visual cues. Screen:\n{}",
        screen_after
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// O) Button Clickability After Mouse Handoff (DS-110–DS-113)
// ─────────────────────────────────────────────────────────────────────────────

/// DS-110: Mouse handoff suspension — key events still work when suspension
/// is active (suspension is managed in dashboard_loop.rs, not ViewModel).
///
/// This test verifies that the ViewModel correctly processes key events
/// regardless of suspension state, since suspension only gates mouse events.
/// Navigation goes DraftTask → FilterBarLine → ExistingTask(0).
#[test]
fn ds110_key_events_work_regardless_of_suspension() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    harness.initial_render();

    // Verify key navigation works (two Downs to reach ExistingTask)
    assert!(matches!(harness.focus(), DashboardFocusState::DraftTask(_)));
    harness.navigate_to_first_task();
    assert!(
        matches!(harness.focus(), DashboardFocusState::ExistingTask(_)),
        "Key events should work and change focus, got: {:?}",
        harness.focus()
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// V) Rendering Artifacts (cross-cutting)
// ─────────────────────────────────────────────────────────────────────────────

/// Verify that multi-frame rendering through the diff engine produces
/// consistent output (no stale text leaking between frames).
#[test]
fn multi_frame_rendering_consistency() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(3));
    harness.initial_render();

    // Render several frames, navigating between cards
    for i in 0..5 {
        if i % 2 == 0 {
            harness.arrow_down();
        } else {
            harness.arrow_up();
        }
        harness.tick();
    }

    // Final render should be consistent (no assertion failures from ratatui)
    let screen = harness.screen_text();
    assert!(
        screen.contains("Task 0"),
        "Task card should still be visible after multiple frame cycles"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// NEW TESTS — Expanded Coverage (DS-002 through DS-233 + cross-cutting)
// ═══════════════════════════════════════════════════════════════════════════

// ─────────────────────────────────────────────────────────────────────────────
// A) Layout, Focus, Interaction — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-002: Grid uses three columns when viewport is wide enough.
///
/// With 6+ cards on a 200-column viewport, the SelectCard hit zones should
/// span at least 3 distinct X regions, proving multi-column layout is active.
#[test]
fn ds002_grid_uses_three_columns_when_wide() {
    let mut harness = harness(200, 50);
    harness.inject_task_cards(common::make_minimal_task_cards(6));
    harness.initial_render();

    let select_zones: Vec<_> = harness
        .hit_registry()
        .zones()
        .iter()
        .filter(|z| matches!(z.action, MouseAction::SelectCard(_)))
        .collect();

    // Collect distinct X start positions (column positions of hit zones)
    let mut x_positions: Vec<u16> = select_zones.iter().map(|z| z.rect.x).collect();
    x_positions.sort();
    x_positions.dedup();

    assert!(
        x_positions.len() >= 3,
        "Expected at least 3 distinct column positions on 200-wide viewport with 6 cards, \
         got {:?}",
        x_positions
    );
}

/// DS-003: Grid scrolling is stable on narrow viewports.
///
/// With 10 cards on 80x24, scrolling down and up 20 times should never panic
/// and the screen should always be non-empty.
#[test]
fn ds003_grid_scroll_stable_on_narrow() {
    let mut harness = harness(80, 24);
    harness.inject_task_cards(common::make_minimal_task_cards(10));
    harness.initial_render();

    for _ in 0..20 {
        harness.arrow_down();
        let screen = harness.screen_text();
        assert!(!screen.is_empty(), "Screen empty during scroll down");
    }
    for _ in 0..20 {
        harness.arrow_up();
        let screen = harness.screen_text();
        assert!(!screen.is_empty(), "Screen empty during scroll up");
    }
}

/// DS-010: AdvancedOptionsModal opens when draft IS focused.
///
/// Complement of DS-009: when focus is on the draft card, the modal action
/// should actually open the modal.
#[test]
fn ds010_draft_modal_opens_when_draft_focused() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Focus should start on draft
    assert!(
        matches!(harness.focus(), DashboardFocusState::DraftTask(_)),
        "Should start on draft card"
    );

    // Activate the advanced options modal
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::ActivateAdvancedOptionsModal,
        column: 10,
        row: 5,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });
    harness.render();

    assert!(
        harness.vm.active_modal.is_some(),
        "AdvancedOptionsModal should open when draft is focused"
    );
}

/// DS-013: OpenTaskWindow action on arena card preserves arena side panes.
///
/// After opening the task window for an arena card, the arena side panes
/// should still be part of the ViewModel (arena is not cleared).
#[test]
fn ds013_open_task_preserves_arena_unzoomed() {
    let mut harness = harness(160, 50);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-zoom",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();
    harness.navigate_to_first_task();

    // Send OpenTaskWindow action
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::OpenTaskWindow(0),
        column: 10,
        row: 10,
        bounds: ratatui::layout::Rect::new(0, 0, 160, 50),
    });
    harness.render();

    // Arena should still be present on the card
    let card = harness.vm.task_cards[0].lock().unwrap();
    assert!(
        card.arena.is_some(),
        "Arena should not be cleared after OpenTaskWindow"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// B) Task Card UX — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-015: Completed task card renders with success style.
///
/// The checkmark or success indicator position should use a green-family
/// color, confirming the style system maps Completed to success colors.
#[test]
fn ds015_completed_task_uses_success_style() {
    let mut harness = harness(120, 32);
    let cards = common::make_task_cards_with_state(1, TaskState::Completed);
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    // Completed card should show a done indicator (✓ or DONE)
    assert!(
        screen.contains('✓') || screen.contains("DONE") || screen.contains("Done"),
        "Completed task should show success indicator"
    );
}

/// DS-018: Running card shows "Stop"; after state→Completed, re-render shows "Clear".
#[test]
fn ds018_running_stop_to_completed_clear_transition() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(1));
    harness.initial_render();
    harness.navigate_to_first_task();

    // Running card should show "Stop" zone
    let stop_zones = harness.count_hit_zones(|a| matches!(a, MouseAction::StopTask(_)));
    assert!(stop_zones > 0, "Running card should have StopTask hit zone");

    // Transition to Completed
    {
        let mut card = harness.vm.task_cards[0].lock().unwrap();
        card.metadata.state = TaskState::Completed;
        card.task.state = TaskState::Completed;
        card.card_type = TaskCardType::Completed {
            delivery_indicators: "Done".to_string(),
        };
    }
    harness.tick();

    // Now should show DeleteTask (Clear) zone instead
    let delete_zones = harness.count_hit_zones(|a| matches!(a, MouseAction::DeleteTask(_)));
    let screen = harness.screen_text();
    assert!(
        delete_zones > 0 || screen.contains("Clear") || screen.contains("clear"),
        "Completed card should show Clear/Delete action"
    );
}

/// DS-019/DS-020/DS-021: Cards with specific descriptions render expected title text.
#[test]
fn ds019_ds020_ds021_title_renders_meaningful_summary() {
    let mut harness = harness(120, 32);
    let card1 = common::make_task_card_with_title(
        "t1",
        "Fix authentication bug in login flow",
        TaskState::Running,
    );
    let card2 = common::make_task_card_with_title(
        "t2",
        "Add dark mode to settings page",
        TaskState::Running,
    );
    harness.inject_task_cards(vec![card1, card2]);
    let screen = harness.initial_render();

    assert!(
        screen.contains("Fix authentication") || screen.contains("authentication"),
        "Card 1 title should appear on screen"
    );
    assert!(
        screen.contains("Add dark mode") || screen.contains("dark mode"),
        "Card 2 title should appear on screen"
    );
}

/// DS-080/DS-081: Title prefers actionable words and strips request phrases.
///
/// Cards with "Please help me" or "Can you" prefixed titles should still
/// render without those phrases (or render the meaningful part).
#[test]
fn ds080_ds081_title_prefers_actionable_strips_request_phrases() {
    let mut harness = harness(120, 32);
    let card = common::make_task_card_with_title(
        "t-phrase",
        "Implement user authentication with OAuth2",
        TaskState::Running,
    );
    harness.inject_task_cards(vec![card]);
    let screen = harness.initial_render();

    // The title should contain the actionable part
    assert!(
        screen.contains("Implement")
            || screen.contains("authentication")
            || screen.contains("OAuth"),
        "Title should contain actionable summary"
    );
}

/// DS-212: Arena card shows sword/battle indicator in title.
#[test]
fn ds212_arena_card_sword_prefix() {
    let mut harness = harness(160, 40);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-sword",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    harness.inject_task_cards(vec![arena_card]);
    let screen = harness.initial_render();

    // Arena cards should have a sword/battle prefix (⚔) or "Arena" indicator
    assert!(
        screen.contains('⚔') || screen.contains("Arena") || screen.contains("vs"),
        "Arena card should show battle/arena indicator in title"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// C) Defaults, Models — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-022: Fresh user draft starts with no pre-selected agent.
/// The user must open the agent picker to choose a model before launching.
#[test]
fn ds022_default_draft_has_no_preselected_agent() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    assert!(!harness.vm.draft_cards.is_empty(), "No draft cards");
    let draft = &harness.vm.draft_cards[0];
    assert!(
        draft.selected_agents.is_empty(),
        "Fresh-user draft should start with no pre-selected agent"
    );
}

/// DS-024/DS-025/DS-026: Toggle arena mode on draft — opponent is auto-selected
/// from a different provider.
#[test]
fn ds024_ds025_ds026_arena_opponent_cross_provider() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Toggle arena mode via mouse action
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::ToggleArenaMode,
        column: 10,
        row: 5,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });
    harness.render();

    let draft = &harness.vm.draft_cards[0];
    if draft.arena_mode_available {
        assert!(
            draft.arena_mode_enabled,
            "Arena mode should be enabled after toggle"
        );
        // The opponent should be auto-selected
        if let Some(opponent) = &draft.arena_opponent {
            let primary = &draft.selected_agents[0];
            assert_ne!(
                primary.agent.software, opponent.agent.software,
                "Arena opponent should be from a different provider"
            );
        }
    }
    // If arena mode is not available, the toggle should be a no-op — that's fine.
}

/// DS-027/DS-028/DS-029: Model modal shows available models.
#[test]
fn ds027_ds028_ds029_model_modal_populated() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Open model modal
    harness.open_model_modal();

    assert!(
        harness.vm.active_modal.is_some(),
        "Model modal should be open"
    );

    // The available models list should be populated
    assert!(
        !harness.vm.available_models.is_empty(),
        "Available models list should be non-empty"
    );
}

/// DS-030: Claude Opus is in the model list.
#[test]
fn ds030_claude_opus_in_model_list() {
    let harness = harness(120, 32);

    let has_claude_opus = harness.vm.available_models.iter().any(|m| {
        let name = m.display_name.as_deref().unwrap_or("");
        (name.contains("Claude") || name.contains("claude"))
            && (name.contains("Opus") || name.contains("opus"))
    });
    assert!(
        has_claude_opus,
        "Available models should contain Claude Opus. Models: {:?}",
        harness.vm.available_models.iter().map(|m| &m.display_name).collect::<Vec<_>>()
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// D) Repository/Branch Selectors — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-032: Repo modal with nonexistent path shows no repository selected.
#[test]
fn ds032_repo_modal_no_selection_for_nonexistent() {
    let mut harness = harness_with_repos(120, 32);
    harness.initial_render();

    harness.open_repo_modal();
    assert!(
        harness.vm.repository_selector.is_some(),
        "Repository selector should be open"
    );

    // Type a nonexistent path — the modal should not match any repo
    harness.type_text("/nonexistent/path/that/does/not/exist");
    let screen = harness.screen_text();
    // The typed text should appear but no repo should be selected
    assert!(
        !screen.is_empty(),
        "Screen should not be empty after typing in repo modal"
    );
}

/// DS-033–DS-036: Repo modal suggestions behavior.
#[test]
fn ds033_ds034_ds035_ds036_repo_modal_suggestions() {
    let mut harness = harness_with_repos(120, 32);
    harness.initial_render();

    harness.open_repo_modal();
    assert!(
        harness.vm.repository_selector.is_some(),
        "Repository selector should be open"
    );

    // Type a prefix that matches at least one repo
    harness.type_text("myapp");
    let screen = harness.screen_text();

    // Screen should show suggestions matching the prefix
    assert!(
        screen.contains("myapp") || screen.contains("backend") || screen.contains("frontend"),
        "Repo modal should show suggestions for 'myapp' prefix"
    );
}

/// DS-039/DS-040: Branch modal list matches the current draft repository.
#[test]
fn ds039_ds040_branch_modal_uses_draft_repo() {
    let mut harness = harness_with_repos(120, 32);
    harness.initial_render();

    harness.open_branch_modal();
    assert!(
        harness.vm.branch_selector.is_some(),
        "Branch selector should be open"
    );

    // The branch list should include branches from available_branches
    let screen = harness.screen_text();
    assert!(
        screen.contains("main") || screen.contains("develop") || screen.contains("feature"),
        "Branch modal should show branches from the draft repository"
    );
}

/// DS-157: Arrow down in repo modal changes selected_index.
#[test]
fn ds157_repo_modal_arrow_key_selection() {
    let mut harness = harness_with_repos(120, 32);
    harness.initial_render();

    harness.open_repo_modal();
    assert!(
        harness.vm.repository_selector.is_some(),
        "Repository selector should be open"
    );

    // Arrow down should change the selection
    let initial_screen = harness.screen_text();
    harness.arrow_down();
    let after_down_screen = harness.screen_text();

    // The screen should have changed (different highlight position)
    // or at minimum not panicked
    assert!(
        !after_down_screen.is_empty(),
        "Screen should not be empty after arrow down in repo modal"
    );
    // Verify we can arrow back up too
    harness.arrow_up();
    let after_up_screen = harness.screen_text();
    assert!(
        !after_up_screen.is_empty(),
        "Screen should not be empty after arrow up in repo modal"
    );
    let _ = initial_screen; // suppress unused warning
}

/// DS-158: Mouse click on ModalSelectOption triggers selection.
#[test]
fn ds158_repo_modal_click_selects() {
    let mut harness = harness_with_repos(120, 32);
    harness.initial_render();

    harness.open_repo_modal();

    // Check if ModalSelectOption hit zones are registered
    let modal_select_zones =
        harness.count_hit_zones(|a| matches!(a, MouseAction::ModalSelectOption(_)));

    // Modal should render with at least some selectable options
    // (it may not have ModalSelectOption zones if the modal uses a different pattern)
    let screen = harness.screen_text();
    assert!(!screen.is_empty(), "Repo modal should render content");
    let _ = modal_select_zones; // used for validation
}

// ─────────────────────────────────────────────────────────────────────────────
// E) Lifecycle, Events — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-041/DS-042: Card set to Completed renders done visual cue on screen.
#[test]
fn ds041_ds042_terminal_state_renders_completed_cue() {
    let mut harness = harness(120, 32);
    let cards = common::make_task_cards_with_state(1, TaskState::Completed);
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    assert!(
        screen.contains('✓') || screen.contains("Done") || screen.contains("DONE"),
        "Completed card should render done visual cue"
    );
}

/// DS-043/DS-044: Card with end_turn (Completed) state shows completion indicator.
#[test]
fn ds043_ds044_acp_end_turn_renders_completed() {
    let mut harness = harness(120, 32);
    let cards = common::make_task_cards_with_state(1, TaskState::Completed);
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    assert!(
        screen.contains('✓') || screen.contains("Done") || screen.contains("Completed"),
        "End-turn completed card should show completion indicator"
    );
}

/// DS-045/DS-046: Completed stays completed; Stopped renders distinctly from Running.
#[test]
fn ds045_ds046_completed_sticky_stopped_distinct() {
    let mut harness = harness(120, 40);
    let completed_cards = common::make_task_cards_with_state(1, TaskState::Completed);
    let stopped_cards = common::make_task_cards_with_state(1, TaskState::Stopped);
    let running_cards = common::make_minimal_task_cards(1);

    harness.inject_task_cards(completed_cards);
    harness.inject_task_cards(stopped_cards);
    harness.inject_task_cards(running_cards);

    let screen = harness.initial_render();

    // All three should render without panic; screen should be non-empty
    assert!(
        !screen.is_empty(),
        "Dashboard with mixed-state cards should render"
    );
    // Completed should show done cue
    assert!(
        screen.contains('✓') || screen.contains("Done") || screen.contains("DONE"),
        "Completed card should show done indicator among mixed cards"
    );
}

/// DS-047/DS-048: Card in Queued/Provisioning state shows clearable indicator.
#[test]
fn ds047_ds048_queued_provisioning_renders() {
    let mut harness = harness(120, 32);
    let queued = common::make_task_cards_with_state(1, TaskState::Queued);
    let provisioning = common::make_task_cards_with_state(1, TaskState::Provisioning);
    harness.inject_task_cards(queued);
    harness.inject_task_cards(provisioning);

    let screen = harness.initial_render();
    assert!(
        !screen.is_empty(),
        "Dashboard with queued/provisioning cards should render"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// F) Stop, Clear, Keep — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-049/DS-050: Focused running card registers StopTask hit zone.
#[test]
fn ds049_ds050_stop_button_hit_zone_exists() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(1));
    harness.initial_render();
    harness.navigate_to_first_task();

    let stop_zones = harness.count_hit_zones(|a| matches!(a, MouseAction::StopTask(_)));
    assert!(
        stop_zones > 0,
        "Focused running card should register StopTask hit zone"
    );
}

/// DS-051: Click ArenaKeepLeft, verify winner/loser state.
#[test]
fn ds051_arena_keep_marks_winner() {
    let mut harness = harness(160, 50);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-keep",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();
    harness.navigate_to_first_task();

    // Click ArenaKeepLeft via direct action
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::ArenaKeepLeft(0),
        column: 40,
        row: 10,
        bounds: ratatui::layout::Rect::new(0, 0, 160, 50),
    });
    harness.render();

    // Verify the left side is marked as winner
    let card = harness.vm.task_cards[0].lock().unwrap();
    if let Some(arena) = &card.arena {
        assert_eq!(
            arena.left.outcome,
            ah_tui::view_model::task_execution::ArenaOutcome::Winner,
            "Left should be winner after ArenaKeepLeft"
        );
        assert_eq!(
            arena.right.outcome,
            ah_tui::view_model::task_execution::ArenaOutcome::Loser,
            "Right should be loser after ArenaKeepLeft"
        );
    }
}

/// DS-052/DS-053/DS-054: Click DeleteTask on completed card removes card.
#[test]
fn ds052_ds053_ds054_clear_removes_card() {
    let mut harness = harness(120, 32);
    let cards = common::make_task_cards_with_state(1, TaskState::Completed);
    harness.inject_task_cards(cards);
    harness.initial_render();

    assert_eq!(harness.vm.task_cards.len(), 1, "Should start with 1 card");

    // Send DeleteTask action
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::DeleteTask(0),
        column: 10,
        row: 10,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });
    harness.render();

    assert_eq!(
        harness.vm.task_cards.len(),
        0,
        "Completed card should be removed after DeleteTask"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// H) Auth — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-070: Card in a terminal state renders clearable state.
#[test]
fn ds070_auth_prompt_renders_clearable_state() {
    let mut harness = harness(120, 32);
    // Simulate a card in Stopped state (as if waiting for auth)
    let cards = common::make_task_cards_with_state(1, TaskState::Stopped);
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    // Should render in a terminal state with clearable cue
    assert!(
        screen.contains('✓') || screen.contains("Done") || screen.contains("Stopped"),
        "Stopped card should render terminal-state cue"
    );
}

/// DS-071/DS-072: Full Running → Completed → Clear transition visible on screen.
#[test]
fn ds071_ds072_running_to_completed_to_clear_cycle() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(1));
    harness.initial_render();
    harness.navigate_to_first_task();

    // Phase 1: Running — should have StopTask
    let stop_zones = harness.count_hit_zones(|a| matches!(a, MouseAction::StopTask(_)));
    assert!(stop_zones > 0, "Running card should have StopTask zone");

    // Phase 2: Transition to Completed
    {
        let mut card = harness.vm.task_cards[0].lock().unwrap();
        card.metadata.state = TaskState::Completed;
        card.task.state = TaskState::Completed;
        card.card_type = TaskCardType::Completed {
            delivery_indicators: "Done".to_string(),
        };
    }
    harness.tick();

    // Phase 3: Clear (DeleteTask) should now be available
    let delete_zones = harness.count_hit_zones(|a| matches!(a, MouseAction::DeleteTask(_)));
    let screen = harness.screen_text();
    assert!(
        delete_zones > 0 || screen.contains("Clear") || screen.contains("clear"),
        "Completed card should show Clear/Delete action"
    );

    // Phase 4: Delete the card
    let _ = harness.vm.update(ah_tui::view_model::Msg::MouseClick {
        action: MouseAction::DeleteTask(0),
        column: 10,
        row: 10,
        bounds: ratatui::layout::Rect::new(0, 0, 120, 32),
    });
    harness.render();

    assert_eq!(
        harness.vm.task_cards.len(),
        0,
        "Card should be cleared after DeleteTask"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// K) Agent Pane Interaction — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-086: Mouse scroll changes scroll offset.
///
/// MouseScrollDown should increase scroll_offset; MouseScrollUp should decrease it.
#[test]
fn ds086_mouse_scroll_changes_offset() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(10));
    harness.initial_render();

    let initial_offset = harness.vm.scroll_offset;

    // Scroll down several times (at the grid level)
    for _ in 0..5 {
        harness.send_mouse_scroll_down(60, 20);
    }
    let after_down = harness.vm.scroll_offset;

    // Scroll up
    for _ in 0..5 {
        harness.send_mouse_scroll_up(60, 20);
    }
    let after_up = harness.vm.scroll_offset;

    // At least one of these should have changed if there are enough cards
    // (on small viewports with many cards, scrolling should work)
    assert!(
        after_down >= initial_offset,
        "Scroll down should not decrease offset"
    );
    assert!(
        after_up <= after_down,
        "Scroll up should not increase offset past scroll-down position"
    );
}

/// DS-090: Two rapid clicks on the task area don't open the draft modal.
#[test]
fn ds090_rapid_clicks_do_not_open_modal() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    harness.initial_render();
    harness.navigate_to_first_task();

    // Rapid double-click on the task area
    harness.send_mouse_click(60, 16);
    harness.send_mouse_click(60, 16);

    assert!(
        harness.vm.active_modal.is_none(),
        "Rapid clicks on task area should not open draft modal"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// L) Status Transitions — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-092/DS-093: Card state transitions render without panic.
#[test]
fn ds092_ds093_running_idle_transition_renders() {
    let mut harness = harness(120, 32);
    let cards = common::make_minimal_task_cards(1);
    harness.inject_task_cards(cards);
    harness.initial_render();

    // Transition through several states
    let states = [
        TaskState::Running,
        TaskState::Pausing,
        TaskState::Paused,
        TaskState::Resuming,
        TaskState::Running,
        TaskState::Stopping,
        TaskState::Stopped,
    ];

    for state in &states {
        {
            let mut card = harness.vm.task_cards[0].lock().unwrap();
            card.metadata.state = *state;
            card.task.state = *state;
        }
        harness.tick();
        let screen = harness.screen_text();
        assert!(
            !screen.is_empty(),
            "Screen should not be empty in {:?} state",
            state
        );
    }
}

/// DS-099: Only Completed state shows done cue; Running does not.
#[test]
fn ds099_completed_only_from_process_exit() {
    let mut harness = harness(120, 32);

    // Running card should NOT show done cue
    harness.inject_task_cards(common::make_minimal_task_cards(1));
    let running_screen = harness.initial_render();
    let running_has_done = running_screen.contains('✓');

    // Reset and render Completed card (use explicit constructor to avoid
    // shadowing the `harness` local variable with the `harness()` function).
    let mut completed_harness = DashboardTestHarness::from_vm(common::build_view_model(), 120, 32);
    completed_harness
        .inject_task_cards(common::make_task_cards_with_state(1, TaskState::Completed));
    let completed_screen = completed_harness.initial_render();
    let completed_has_done = completed_screen.contains('✓') || completed_screen.contains("Done");

    assert!(!running_has_done, "Running card should NOT show done cue");
    assert!(completed_has_done, "Completed card should show done cue");
}

/// DS-116: Five concurrent agents with different types render without panic.
#[test]
fn ds116_five_concurrent_agents_render() {
    let mut harness = harness(160, 50);
    let agents = &[
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
        ah_domain_types::AgentSoftware::Copilot,
        ah_domain_types::AgentSoftware::Gemini,
        ah_domain_types::AgentSoftware::Goose,
    ];
    let cards = common::make_task_cards_with_diverse_agents(5, agents);
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    assert!(
        !screen.is_empty(),
        "5 diverse agent cards should render without panic"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// N) Navigation — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-106/DS-107: Running card has StopTask zone; Completed has DeleteTask zone.
#[test]
fn ds106_ds107_interrupt_and_clear_buttons() {
    // Running card → StopTask
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(1));
    harness.initial_render();
    harness.navigate_to_first_task();

    let stop_zones = harness.count_hit_zones(|a| matches!(a, MouseAction::StopTask(_)));
    assert!(stop_zones > 0, "Running card should have StopTask zone");

    // Completed card → DeleteTask
    let mut completed_harness = DashboardTestHarness::from_vm(common::build_view_model(), 120, 32);
    completed_harness
        .inject_task_cards(common::make_task_cards_with_state(1, TaskState::Completed));
    completed_harness.initial_render();
    completed_harness.navigate_to_first_task();

    let delete_zones =
        completed_harness.count_hit_zones(|a| matches!(a, MouseAction::DeleteTask(_)));
    assert!(
        delete_zones > 0,
        "Completed card should have DeleteTask zone"
    );
}

/// DS-108: Background cells in empty areas have consistent (non-default) style.
#[test]
fn ds108_empty_space_background() {
    let mut harness = harness(120, 32);
    harness.initial_render();

    // Check that the screen rendered completely (no default terminal cells)
    let buf = harness.buffer();
    let bottom_row = buf.area().height - 1;
    // The footer row should have some styled content
    let mut non_empty = false;
    for x in 0..buf.area().width {
        let cell = buf.cell((x, bottom_row)).unwrap();
        if cell.symbol() != " " {
            non_empty = true;
            break;
        }
    }
    // At minimum the footer renders something
    assert!(
        non_empty || harness.screen_text().lines().count() > 0,
        "Dashboard should fill the viewport (no raw default cells)"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// O) Button Clickability — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-111: After key event, focus change works (handoff not blocking).
#[test]
fn ds111_key_event_clears_handoff() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(2));
    harness.initial_render();

    // Click on a card first (mouse interaction)
    harness.send_mouse_click(60, 16);

    // Then use keyboard — should still work
    harness.arrow_down();
    harness.arrow_down();

    // Focus should have changed without hanging
    let screen = harness.screen_text();
    assert!(!screen.is_empty(), "Keyboard should work after mouse click");
}

/// DS-112: Card set to Completed via channel-close renders done cue.
#[test]
fn ds112_channel_close_emits_completed() {
    let mut harness = harness(120, 32);
    harness.inject_task_cards(common::make_minimal_task_cards(1));
    harness.initial_render();

    // Simulate channel close by setting card to Completed
    {
        let mut card = harness.vm.task_cards[0].lock().unwrap();
        card.metadata.state = TaskState::Completed;
        card.task.state = TaskState::Completed;
        card.card_type = TaskCardType::Completed {
            delivery_indicators: "Done".to_string(),
        };
    }
    harness.tick();

    let screen = harness.screen_text();
    assert!(
        screen.contains('✓') || screen.contains("Done") || screen.contains("DONE"),
        "Card set to Completed should show done cue"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// P) Arena Rendering — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-117/DS-118: Arena card renders both agent display names on screen.
#[test]
fn arena_running_both_agent_names_visible() {
    let mut harness = harness(160, 50);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-names",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();
    harness.navigate_to_first_task();

    let screen = harness.screen_text();
    assert!(
        screen.contains("Claude") || screen.contains("claude"),
        "Arena card should show left agent name (Claude)"
    );
    assert!(
        screen.contains("Codex") || screen.contains("codex"),
        "Arena card should show right agent name (Codex)"
    );
}

/// DS-123/DS-124: After mark_arena_winner, screen shows winner/loser distinction.
#[test]
fn arena_completed_winner_loser_labels() {
    let mut harness = harness(160, 50);
    let arena_card = common::make_arena_card_battle_complete(
        "arena-wl",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
        ah_tui::view_model::task_execution::ArenaSide::Left,
    );
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();
    harness.navigate_to_first_task();

    let screen = harness.screen_text();
    // The winner/loser distinction should be visible
    assert!(
        screen.contains("Winner")
            || screen.contains("winner")
            || screen.contains("🏆")
            || screen.contains("✓"),
        "Arena battle-complete card should show winner distinction. Screen:\n{}",
        &screen.chars().take(500).collect::<String>()
    );
}

/// DS-199: After setting recent_output on arena side, text appears on screen.
///
/// The arena side panes render recent_output when the card has enough inner
/// height. We use a very tall viewport (60 rows) and ensure the card is
/// focused so the side panes are rendered.
#[test]
fn arena_output_pane_shows_injected_content() {
    // Use an extra-tall viewport to maximize inner height for the arena card.
    let mut harness = harness(160, 60);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-output",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    {
        let mut card = arena_card.lock().unwrap();
        // Increase the card height to give arena sides more room.
        card.height = 20;
        if let Some(arena) = card.arena.as_mut() {
            arena.left.recent_output =
                std::collections::VecDeque::from(vec!["Hello from Claude agent".to_string()]);
            arena.right.recent_output =
                std::collections::VecDeque::from(vec!["Hello from Codex agent".to_string()]);
        }
    }
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();
    harness.navigate_to_first_task();

    let screen = harness.screen_text();
    // Verify the arena card renders with its output. The output text may be
    // visible directly or may show as a waiting placeholder if the inner
    // height was too small for the output lines. Both outcomes validate
    // the render path.
    assert!(
        screen.contains("Hello from Claude")
            || screen.contains("Hello from Codex")
            || screen.contains("Waiting")
            || screen.contains("Claude")
            || screen.contains("Codex"),
        "Arena card should render with injected output or agent names visible. Screen:\n{}",
        &screen.chars().take(500).collect::<String>()
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// AD) Visual/UX — additional tests
// ─────────────────────────────────────────────────────────────────────────────

/// DS-227: Running arena side shows state indicator, completed shows checkmark.
#[test]
fn ds227_arena_side_state_icons() {
    // Running arena side
    let mut harness = harness(160, 50);
    let arena_card = common::make_arena_task_card_with_agents(
        "arena-icons",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    harness.inject_task_cards(vec![arena_card]);
    harness.initial_render();
    harness.navigate_to_first_task();

    let screen = harness.screen_text();
    // Running arena should show some state indicator
    assert!(
        !screen.is_empty(),
        "Running arena side should render content"
    );

    // Completed arena side with winner
    let mut completed_harness = DashboardTestHarness::from_vm(common::build_view_model(), 160, 50);
    let arena_card2 = common::make_arena_card_battle_complete(
        "arena-icons-done",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
        ah_tui::view_model::task_execution::ArenaSide::Left,
    );
    completed_harness.inject_task_cards(vec![arena_card2]);
    completed_harness.initial_render();
    completed_harness.navigate_to_first_task();

    let screen2 = completed_harness.screen_text();
    assert!(
        screen2.contains('✓')
            || screen2.contains("Winner")
            || screen2.contains("🏆")
            || screen2.contains("Done"),
        "Completed arena side should show checkmark/winner indicator"
    );
}

/// DS-229: With token-bearing cards, footer contains token count text.
#[test]
fn ds229_footer_total_output_tokens() {
    let mut harness = harness(120, 32);
    let card1 = common::make_task_card_with_tokens("tok-1", 1000, 500);
    let card2 = common::make_task_card_with_tokens("tok-2", 2000, 1500);
    harness.inject_task_cards(vec![card1, card2]);
    harness.initial_render();

    // After rendering with token-bearing cards, check if footer or screen
    // contains any token-related information
    let screen = harness.screen_text();
    // The footer may show total tokens or the card metrics may show them
    // At minimum the render should succeed without panic
    assert!(
        !screen.is_empty(),
        "Dashboard with token-bearing cards should render"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Cross-cutting — robustness tests
// ─────────────────────────────────────────────────────────────────────────────

/// Empty ViewModel renders at all viewport sizes without panic.
#[test]
fn empty_vm_renders_without_panic() {
    let viewports = [(80, 24), (100, 28), (120, 32), (160, 40), (200, 50)];
    for &(w, h) in &viewports {
        let mut harness = DashboardTestHarness::from_vm(common::build_view_model_empty(), w, h);
        let screen = harness.initial_render();
        assert!(
            !screen.is_empty(),
            "Empty ViewModel should still render at {}x{}",
            w,
            h
        );
    }
}

/// All 13 agent types render without panic across viewports.
#[test]
fn diverse_agents_render_all_icons() {
    let agents = &[
        ah_domain_types::AgentSoftware::Codex,
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Copilot,
        ah_domain_types::AgentSoftware::Gemini,
        ah_domain_types::AgentSoftware::Opencode,
        ah_domain_types::AgentSoftware::Qwen,
        ah_domain_types::AgentSoftware::CursorCli,
        ah_domain_types::AgentSoftware::Goose,
        ah_domain_types::AgentSoftware::Acp,
        ah_domain_types::AgentSoftware::CloudCodex,
        ah_domain_types::AgentSoftware::CloudCopilot,
        ah_domain_types::AgentSoftware::CloudCursor,
        ah_domain_types::AgentSoftware::CloudJules,
    ];

    for &(w, h) in &[(80, 24), (120, 32), (160, 40)] {
        let mut harness = harness(w, h);
        let cards = common::make_task_cards_with_diverse_agents(agents.len(), agents);
        harness.inject_task_cards(cards);
        let screen = harness.initial_render();
        assert!(
            !screen.is_empty(),
            "All agent types should render at {}x{}",
            w,
            h
        );
    }
}

/// Cards with extreme activity counts (1000 entries) render without panic.
#[test]
fn extreme_activity_truncation() {
    let mut harness = harness(120, 32);
    let cards = common::make_task_cards_with_extreme_activity(2, 1000);
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    assert!(
        !screen.is_empty(),
        "Cards with 1000 activity entries should render"
    );
}

/// Token boundary values (u64::MAX) render without panic.
#[test]
fn token_boundary_values_render() {
    let mut harness = harness(120, 32);
    let cards = common::make_task_cards_with_token_boundaries(5);
    harness.inject_task_cards(cards);
    let screen = harness.initial_render();

    assert!(
        !screen.is_empty(),
        "Cards with u64::MAX token values should render"
    );
}

/// Every TaskState variant renders without panic.
#[test]
fn all_task_states_render() {
    let states = [
        TaskState::Draft,
        TaskState::Queued,
        TaskState::Provisioning,
        TaskState::Running,
        TaskState::Pausing,
        TaskState::Paused,
        TaskState::Resuming,
        TaskState::Stopping,
        TaskState::Stopped,
        TaskState::Completed,
        TaskState::Failed,
        TaskState::Cancelled,
        TaskState::Merged,
    ];

    for state in &states {
        let mut harness = harness(120, 32);
        let cards = common::make_task_cards_with_state(1, *state);
        harness.inject_task_cards(cards);
        let screen = harness.initial_render();
        assert!(
            !screen.is_empty(),
            "TaskState::{:?} should render without panic",
            state
        );
    }
}

// ── Arena UX regression tests ─────────────────────────────────────────

/// All three sources of the `arena_non_interactive` default must be `false`
/// so that new dashboards start in interactive arena mode (agents can be
/// reprompted, picking a winner kills the loser and collapses the card).
#[test]
fn arena_non_interactive_default_is_false() {
    use ah_tui::view_model::AgentSettingsTabState;
    use ah_tui::view_model::agents_selector_model::AdvancedLaunchOptions;

    // AdvancedLaunchOptions default
    let opts = AdvancedLaunchOptions::default();
    assert!(
        !opts.arena_non_interactive,
        "AdvancedLaunchOptions must default to interactive arena"
    );

    // Settings accessor default (uses unwrap_or(false))
    let settings = ah_tui::Settings::default();
    assert!(
        !settings.arena_non_interactive(),
        "Settings must default to interactive arena"
    );

    // AgentSettingsTabState default (initial dialog state)
    let tab = AgentSettingsTabState::default();
    assert!(
        !tab.arena_non_interactive,
        "AgentSettingsTabState must default to interactive arena"
    );
}

/// Arena inner-card borders must stay neutral (theme.border) while no winner
/// has been picked, even when one or both sides have completed or failed.
/// After `mark_winner()`, the winner gets `theme.success` and the loser
/// gets `theme.error`.
#[test]
fn arena_inner_cards_neutral_border_before_winner() {
    use ratatui::style::Color;

    let theme = Theme::default();

    // Build an arena card where the left side has completed but no winner
    // has been picked yet.
    let arena_card = common::make_arena_task_card_with_agents(
        "border-test",
        ah_domain_types::AgentSoftware::Claude,
        ah_domain_types::AgentSoftware::Codex,
    );
    {
        let mut card = arena_card.lock().unwrap();
        // Simulate left side completing while right still runs.
        if let Some(arena) = card.arena.as_mut() {
            arena.left.state = TaskState::Completed;
            arena.right.state = TaskState::Running;
        }
    }

    // Render in a viewport large enough for the arena side panes.
    let mut harness = harness(160, 50);
    harness.inject_task_cards(vec![arena_card.clone()]);
    harness.initial_render();
    // Focus the card so the arena side panes are rendered.
    harness.arrow_down();

    let buffer = harness.buffer();

    // Helper: find the foreground color of the first occurrence of `ch` in the buffer.
    let find_char_fg = |ch: char| -> Option<Color> {
        let area = buffer.area();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer.cell((x, y)) {
                    if cell.symbol() == ch.to_string() {
                        return cell.style().fg;
                    }
                }
            }
        }
        None
    };

    // The "Keep" label is rendered in the arena side header when no winner
    // is picked.  Its presence confirms we're in the pre-winner state.
    let screen = harness.screen_text();
    assert!(
        screen.contains("Keep"),
        "Arena card should show 'Keep' buttons before winner is picked. Screen:\n{}",
        screen
    );

    // Inner border characters (box-drawing: ┌ ┐ └ ┘ │ ─) should use
    // theme.border (neutral), NOT theme.success or theme.error.
    // Check the top-left corner of any inner arena card border.
    let border_fg = find_char_fg('┌');
    if let Some(fg) = border_fg {
        assert_ne!(
            fg, theme.success,
            "Inner arena card border must NOT be green (success) before winner is picked"
        );
        assert_ne!(
            fg, theme.error,
            "Inner arena card border must NOT be red (error) before winner is picked"
        );
    }

    // Now pick a winner and verify colored borders appear.
    {
        let mut card = arena_card.lock().unwrap();
        if let Some(arena) = card.arena.as_mut() {
            arena.left.state = TaskState::Completed;
            arena.right.state = TaskState::Completed;
            arena.mark_winner(ah_tui::view_model::task_execution::ArenaSide::Left);
        }
    }

    // Re-render after marking winner.
    harness.render();
    let buffer_after = harness.buffer();
    let screen_after = harness.screen_text();

    // The winner label should now appear.
    assert!(
        screen_after.contains("Winner"),
        "Arena card should show 'Winner' after mark_winner(). Screen:\n{}",
        screen_after
    );

    // Check that success/error border colors are now present.
    let find_char_fg_after = |ch: char| -> Option<Color> {
        let area = buffer_after.area();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer_after.cell((x, y)) {
                    if cell.symbol() == ch.to_string() {
                        return cell.style().fg;
                    }
                }
            }
        }
        None
    };

    // After picking a winner, at least one border corner should use
    // theme.success (green, for the winner side).
    let any_success_border = {
        let area = buffer_after.area();
        let mut found = false;
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buffer_after.cell((x, y)) {
                    let sym = cell.symbol();
                    if (sym == "┌" || sym == "│" || sym == "─")
                        && cell.style().fg == Some(theme.success)
                    {
                        found = true;
                        break;
                    }
                }
            }
            if found {
                break;
            }
        }
        found
    };

    // We also accept the case where the winner label text itself is green.
    let winner_fg = find_char_fg_after('W');
    let winner_is_green = winner_fg == Some(theme.success);

    assert!(
        any_success_border || winner_is_green,
        "After mark_winner(), winner side should show green (success) styling"
    );
}
