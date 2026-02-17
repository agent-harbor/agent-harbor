// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Degenerate state fuzz tests for the TUI ViewModel.
//!
//! These tests exercise the dashboard in states that are valid but rare:
//! zero repositories, zero agents, zero draft cards, events for nonexistent
//! tasks, adversarial titles, and extreme token values. These degenerate
//! states have the highest bug-finding ROI because they exercise error paths
//! and boundary conditions that normal usage rarely triggers.

mod common;
mod support;

use ah_core::SessionEvent;
use ah_domain_types::TaskState;
use ah_tui::settings::KeyboardOperation;
use ah_tui::theme::Theme;
use ah_tui::view::ViewCache;
use ah_tui::view_model::{DashboardFocusState, ModalState, MouseAction};
use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;
use ratatui::layout::Rect;

use support::buffer_invariants::{
    assert_buffer_invariants, check_scroll_offset_bounds, check_token_display_valid,
};
use support::dashboard_render::{render_dashboard_buffer, render_dashboard_buffer_with_cache};
use support::proptest_strategies::{
    arb_key_event, arb_modal_state, arb_mouse_action, arb_task_title, arb_viewport,
    assert_draft_focus_valid, assert_focus_valid, open_modal_fuzz_safe,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn degenerate_config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    }
}

// ---------------------------------------------------------------------------
// E1: No repos, no branches — modal opening on empty lists
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(degenerate_config())]

    /// Fuzz: build a ViewModel with zero repos, zero branches, zero models,
    /// and zero draft cards. Open Repository/Branch/Model/Settings modals
    /// and navigate inside them. The ViewModel must never panic, and focus
    /// invariants must hold after every operation.
    ///
    /// Targets bugs where:
    /// - Modal opening on an empty list indexes into a zero-length vec
    /// - Navigation inside an empty modal list causes underflow
    /// - Closing an empty modal leaves stale focus state
    #[test]
    fn fuzz_degenerate_no_repos_no_branches(
        ops in proptest::collection::vec(
            prop_oneof![
                arb_key_event().prop_map(|k| (0u8, k, ModalState::None)),
                arb_modal_state().prop_map(|m| (1u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), m)),
            ],
            20..80
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model_empty();

        for (step, (op_type, key, modal)) in ops.iter().enumerate() {
            match op_type {
                0 => {
                    let _ = vm.handle_key_event(*key);
                }
                1 => {
                    if vm.modal_state == ModalState::None {
                        open_modal_fuzz_safe(&mut vm, *modal);
                    }
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);

            // Render every 10 ops.
            if (step + 1) % 10 == 0 {
                let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
                assert_buffer_invariants(
                    &buffer,
                    &format!("degenerate_no_repos step #{}", step + 1),
                );
            }
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "degenerate_no_repos final");
    }
}

// ---------------------------------------------------------------------------
// E2: No draft cards — mouse clicks targeting nonexistent drafts
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(degenerate_config())]

    /// Fuzz: delete all draft cards, then send random mouse actions including
    /// FocusDraftTextarea(0) and SelectCard(0) when no drafts exist.
    ///
    /// Targets the `DashboardFocusState::DraftTask(0)` guard: setting this
    /// focus when `draft_cards.is_empty()` must be prevented.
    #[test]
    fn fuzz_degenerate_no_draft_cards(
        ops in proptest::collection::vec(
            prop_oneof![
                arb_key_event().prop_map(|k| (0u8, k)),
                arb_mouse_action().prop_map(|_| (1u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()))),
            ],
            20..60
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        // Delete all draft cards.
        vm.draft_cards.clear();
        vm.change_focus(DashboardFocusState::FilterBarLine);
        // Add some task cards so there's something to interact with.
        vm.task_cards = common::make_minimal_task_cards(3);

        let bounds = Rect { x: 0, y: 0, width: 120, height: 32 };

        for (step, (op_type, key)) in ops.iter().enumerate() {
            match op_type {
                0 => {
                    let _ = vm.handle_key_event(*key);
                }
                1 => {
                    // Try various mouse actions that reference draft cards.
                    let actions = [
                        MouseAction::FocusDraftTextarea(0),
                        MouseAction::SelectCard(0),
                        MouseAction::SelectFilterBarLine,
                        MouseAction::ActivateGoButton,
                        MouseAction::ToggleArenaMode,
                    ];
                    let action = &actions[step % actions.len()];
                    match action {
                        MouseAction::FocusDraftTextarea(_) => {
                            vm.handle_mouse_click(action.clone(), 10, 5, &bounds);
                        }
                        _ => {
                            vm.perform_mouse_action(action.clone());
                        }
                    }
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render at each viewport.
        for &(w, h) in &[(80, 24), (120, 32), (160, 40)] {
            let buffer = render_dashboard_buffer(&mut vm, w, h, &theme);
            assert_buffer_invariants(
                &buffer,
                &format!("degenerate_no_drafts final {w}x{h}"),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// E3: Zero task cards — navigation with nothing to focus
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(degenerate_config())]

    /// Fuzz: set task_cards to empty, then navigate with Down/Up/Tab/Enter.
    /// No panics from indexing into an empty vec.
    #[test]
    fn fuzz_degenerate_zero_task_cards_navigation(
        ops in proptest::collection::vec(
            prop_oneof![
                Just(KeyEvent::new(KeyCode::Down, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Up, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                Just(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)),
                arb_key_event(),
            ],
            20..60
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.task_cards.clear();

        for (step, key) in ops.iter().enumerate() {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);

            if (step + 1) % 10 == 0 {
                let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
                assert_buffer_invariants(
                    &buffer,
                    &format!("degenerate_zero_tasks step #{}", step + 1),
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// E4: Events for nonexistent tasks
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(degenerate_config())]

    /// Fuzz: have 3 active task cards, then send SessionEvents addressed to
    /// task IDs that don't exist ("deleted-xyz"). process_task_event must
    /// silently ignore events for unknown task IDs.
    #[test]
    fn fuzz_degenerate_events_for_nonexistent_tasks(
        events in proptest::collection::vec(
            prop_oneof![
                // Event for a nonexistent task
                Just(("deleted-xyz".to_string(), SessionEvent::Status {
                    status: TaskState::Completed,
                    ts: Utc::now(),
                })),
                Just(("ghost-task".to_string(), SessionEvent::Thought {
                    thought: "I am a ghost".to_string(),
                    reasoning: None,
                    ts: Utc::now(),
                })),
                Just(("null-task".to_string(), SessionEvent::Log {
                    level: ah_core::LogLevel::Error,
                    message: "error from nowhere".to_string(),
                    tool_execution_id: None,
                    ts: Utc::now(),
                })),
                // Event for a valid task (to interleave valid and invalid)
                Just(("task-0000".to_string(), SessionEvent::Status {
                    status: TaskState::Running,
                    ts: Utc::now(),
                })),
            ],
            30..80
        ),
        keys in proptest::collection::vec(arb_key_event(), 5..20)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.task_cards = common::make_minimal_task_cards(3);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Send events, interleaved with keys.
        for (step, (task_id, event)) in events.iter().enumerate() {
            vm.process_task_event(task_id, event.clone());

            if step < keys.len() {
                let _ = vm.handle_key_event(keys[step]);
            }

            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "degenerate_nonexistent_tasks final");
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// E5: Adversarial task titles
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: create task cards with adversarial titles (empty, exactly at
    /// MAX_TITLE_CHARS=96, one over, 200+ chars, CJK, newlines) and render
    /// at multiple viewports. Title truncation and display-width calculations
    /// must not panic or corrupt the buffer.
    #[test]
    fn fuzz_degenerate_adversarial_task_titles(
        titles in proptest::collection::vec(arb_task_title(), 2..8),
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 5..15)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        // Create task cards with the adversarial titles.
        let cards = common::make_minimal_task_cards(titles.len());
        for (i, card_arc) in cards.iter().enumerate() {
            let mut card = card_arc.lock().unwrap();
            card.title = titles[i].clone();
        }
        vm.task_cards = cards;
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Navigate and render.
        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("degenerate_adversarial_titles {width}x{height}"),
        );
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// E6: Token boundary values
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: create task cards with extreme token values (0, u64::MAX/2,
    /// u64::MAX) and render. The token display must not show NaN/Inf and
    /// must not overflow display-width calculations.
    #[test]
    fn fuzz_degenerate_token_boundaries(
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 5..15)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = common::make_task_cards_with_token_boundaries(5);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("degenerate_token_boundaries {width}x{height}"),
        );

        // Additional: check for NaN/Inf in token display.
        let token_violations = check_token_display_valid(&buffer);
        assert!(
            token_violations.is_empty(),
            "Token display violations: {:?}",
            token_violations,
        );

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// E7: Modal on empty lists
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: with an empty VM (no repos/branches/models), open each modal type,
    /// search/navigate inside it, then close. Must not panic on empty lists.
    #[test]
    fn fuzz_degenerate_modal_on_empty_lists(
        modal_ops in proptest::collection::vec(
            (
                arb_modal_state(),
                proptest::collection::vec(arb_key_event(), 2..10),
            ),
            3..10
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model_empty();
        let mut cache = ViewCache::default();

        for (cycle, (modal, keys)) in modal_ops.iter().enumerate() {
            // Open modal.
            open_modal_fuzz_safe(&mut vm, *modal);

            // Navigate inside the modal.
            for key in keys {
                let _ = vm.handle_key_event(*key);
            }

            // Type a search query to exercise filtering on empty lists.
            let _ = vm.handle_char_input('x');
            let _ = vm.handle_char_input('y');
            let _ = vm.handle_char_input('z');

            // Dismiss.
            let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
            let _ = vm.handle_key_event(esc);

            assert_focus_valid(&vm);

            let buffer = render_dashboard_buffer_with_cache(
                &mut vm, 120, 32, &theme, &mut cache,
            );
            assert_buffer_invariants(
                &buffer,
                &format!("degenerate_modal_empty cycle #{cycle} ({:?})", modal),
            );
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// E8: Rapid create/delete cycles
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: rapidly create and delete draft cards (Ctrl+N → delete) 50-100
    /// times, verifying that no orphan LaunchOptions/autocomplete state is
    /// left behind and that focus invariants hold.
    #[test]
    fn fuzz_degenerate_rapid_create_delete_cycles(
        cycle_count in 50usize..=100,
        keys_between in proptest::collection::vec(arb_key_event(), 0..5)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        for i in 0..cycle_count {
            // Create a new draft.
            let ctrl_n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
            let _ = vm.handle_key_event(ctrl_n);
            assert_focus_valid(&vm);

            // Type something into the draft.
            let _ = vm.handle_char_input('a');

            // Optionally apply some navigation keys.
            if i < keys_between.len() {
                let _ = vm.handle_key_event(keys_between[i]);
            }

            // Delete the current task.
            let dummy = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
            let _ = vm.handle_keyboard_operation(
                KeyboardOperation::DeleteCurrentTask,
                &dummy,
            );

            assert_focus_valid(&vm);
            assert_draft_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "degenerate_rapid_create_delete final");
    }
}

// ---------------------------------------------------------------------------
// E9: Resize during events
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(64),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// Fuzz: create 5 task cards with a PersistentTerminal, then interleave
    /// session events with random viewport resizes. The resize mid-event
    /// path must not leave stale cells or invalid scroll offsets.
    #[test]
    fn fuzz_degenerate_resize_during_events(
        ops in proptest::collection::vec(
            prop_oneof![
                // Key event
                arb_key_event().prop_map(|k| (0u8, k, (0u16, 0u16))),
                // Resize (random viewport)
                arb_viewport().prop_map(|vp| (1u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), vp)),
                // Session event (status change)
                Just((2u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), (0u16, 0u16))),
            ],
            20..60
        )
    ) {
        use support::buffer_invariants::assert_multiframe_buffer_invariants;
        use support::dashboard_render::PersistentTerminal;

        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.task_cards = common::make_task_cards_with_activity(5, 4);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let card_ids: Vec<String> = vm
            .task_cards
            .iter()
            .map(|c| c.lock().unwrap().id.clone())
            .collect();

        let mut term = PersistentTerminal::new(120, 32);
        term.draw(&mut vm, &theme);

        for (step, (op_type, key, viewport)) in ops.iter().enumerate() {
            match op_type {
                0 => {
                    let _ = vm.handle_key_event(*key);
                }
                1 => {
                    let (w, h) = *viewport;
                    if w >= 40 && h >= 10 {
                        // Resize: create a new terminal at the new size.
                        term = PersistentTerminal::new(w, h);
                        vm.needs_redraw = true;
                        term.draw(&mut vm, &theme);

                        let buffer = term.buffer();
                        assert_multiframe_buffer_invariants(
                            &buffer,
                            &format!("resize step #{step} to {w}x{h}"),
                        );

                        // Check scroll offset.
                        let scroll_violations = check_scroll_offset_bounds(
                            vm.scroll_offset,
                            vm.task_list_max_row_offset,
                        );
                        assert!(
                            scroll_violations.is_empty(),
                            "Scroll offset out of bounds after resize to {w}x{h}: {:?}",
                            scroll_violations,
                        );
                    }
                }
                2 => {
                    // Send a status event to a random card.
                    if !card_ids.is_empty() {
                        let idx = step % card_ids.len();
                        let event = SessionEvent::Status {
                            status: TaskState::Running,
                            ts: Utc::now(),
                        };
                        vm.process_task_event(&card_ids[idx], event);
                    }
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
        }

        assert_draft_focus_valid(&vm);
    }
}
