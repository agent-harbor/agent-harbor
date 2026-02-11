// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rendered soak tests for the TUI dashboard.
//!
//! These tests extend the pure-ViewModel fuzz tests (in `fuzz_viewmodel_tests.rs`)
//! by **actually rendering** the dashboard into a ratatui `Buffer` after pumping
//! randomized input events, then checking a suite of buffer invariants.
//!
//! The goal is to catch View-layer rendering bugs that are invisible at the
//! ViewModel level: garbled characters, leaked ANSI escapes, blank screens,
//! broken wide-character sequences, and other corruption artifacts.
//!
//! # Test categories
//!
//! | Tag  | Name                          | Focus                                    |
//! |------|-------------------------------|------------------------------------------|
//! | RK   | `soak_rendered_key_sequence`  | Random keys → render every 5 events      |
//! | RM   | `soak_rendered_modal_cycles`  | Modal open/close → render after dismiss  |
//! | RC   | `soak_rendered_create_delete` | Ctrl+N / delete interleaved with nav     |
//! | RS   | `soak_rendered_combined_stress` | Mixed operations                       |
//! | Idem | `soak_idempotent_rendering`   | Same VM state → two renders must match   |

mod common;
mod support;

use ah_domain_types::TaskState;
use ah_tui::settings::KeyboardOperation;
use ah_tui::theme::Theme;
use ah_tui::view::ViewCache;
use ah_tui::view_model::{DashboardFocusState, ModalState, MouseAction, Msg, ViewModel};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;
use ratatui::layout::Rect;

use support::buffer_invariants::{
    assert_buffer_invariants, assert_multiframe_buffer_invariants, check_border_integrity,
    check_no_orphan_status_indicators,
};
use support::dashboard_render::{
    render_dashboard_buffer, render_dashboard_buffer_with_cache, PersistentTerminal,
    DASHBOARD_VIEWPORTS,
};
use support::proptest_strategies::{
    arb_adversarial_char, arb_key_event, arb_modal_state, arb_mouse_action, arb_viewport,
    assert_draft_focus_valid, assert_focus_valid, open_modal_fuzz_safe,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Default proptest config for soak tests: 128 cases (rendering is more
/// expensive than pure ViewModel operations), 4096 shrink iterations.
fn soak_config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(128),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    }
}

/// Render the dashboard and assert buffer invariants, providing a diagnostic
/// context string that includes the test name and event index.
fn render_and_check(
    vm: &mut ViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
    cache: &mut ViewCache,
    context: &str,
) {
    let buffer = render_dashboard_buffer_with_cache(vm, width, height, theme, cache);
    assert_buffer_invariants(&buffer, context);
}

// ---------------------------------------------------------------------------
// RK: Random key sequence → render every 5 events
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: random key sequences must produce valid rendered output at every
    /// 5-event checkpoint.
    #[test]
    fn soak_rendered_key_sequence(
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 10..80)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();

        for (i, key) in keys.iter().enumerate() {
            let _ = vm.handle_key_event(*key);

            if (i + 1) % 5 == 0 {
                render_and_check(
                    &mut vm, width, height, &theme, &mut cache,
                    &format!("soak_rendered_key_sequence event #{}", i + 1),
                );
            }
        }

        // Final invariant checks
        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// RM: Modal open/close cycles → render after each dismiss
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: open modals, send random navigation keys, dismiss, then render.
    /// The rendered output must pass all buffer invariants after every cycle.
    #[test]
    fn soak_rendered_modal_cycles(
        (width, height) in arb_viewport(),
        actions in proptest::collection::vec(
            (arb_modal_state(), proptest::collection::vec(arb_key_event(), 1..10)),
            3..10
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model_with_repos();
        let mut cache = ViewCache::default();

        for (cycle, (modal_state, keys)) in actions.iter().enumerate() {
            // Open modal (using fuzz-safe helper for LaunchOptions)
            open_modal_fuzz_safe(&mut vm, *modal_state);

            // Send random keys while modal is open
            for key in keys {
                let _ = vm.handle_key_event(*key);
            }

            // Dismiss via Esc
            let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
            let _ = vm.handle_key_event(esc);

            // Render and check
            render_and_check(
                &mut vm, width, height, &theme, &mut cache,
                &format!("soak_rendered_modal_cycles cycle #{cycle}"),
            );
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// RC: Create/delete draft cards → render every 5 events
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: interleave Ctrl+N (create) and delete operations with navigation,
    /// rendering every 5 events.
    #[test]
    fn soak_rendered_create_delete(
        (width, height) in arb_viewport(),
        ops in proptest::collection::vec(
            prop_oneof![
                Just(0u8),  // Create (Ctrl+N)
                Just(1u8),  // Delete
                Just(2u8),  // Tab
                Just(3u8),  // Down
                Just(4u8),  // Type character
            ],
            10..60
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();

        for (i, op) in ops.iter().enumerate() {
            match op {
                0 => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                    let _ = vm.handle_key_event(key);
                }
                1 => {
                    let key = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                    let _ = vm.handle_keyboard_operation(
                        KeyboardOperation::DeleteCurrentTask,
                        &key,
                    );
                }
                2 => {
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                3 => {
                    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                4 => {
                    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);

            if (i + 1) % 5 == 0 {
                render_and_check(
                    &mut vm, width, height, &theme, &mut cache,
                    &format!("soak_rendered_create_delete event #{}", i + 1),
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// RS: Combined stress → render every 5 events
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: mix all operation types (keys, mouse, modals, create/delete) and
    /// render every 5 events.
    #[test]
    fn soak_rendered_combined_stress(
        (width, height) in arb_viewport(),
        ops in proptest::collection::vec(
            prop_oneof![
                // Key event
                arb_key_event().prop_map(|k| (0u8, k, ModalState::None, MouseAction::SelectFilterBarLine)),
                // Modal open
                arb_modal_state().prop_map(|ms| (1u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), ms, MouseAction::SelectFilterBarLine)),
                // Mouse action
                arb_mouse_action().prop_map(|ma| (2u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), ModalState::None, ma)),
                // Char input
                (0x20u32..=0x7Eu32).prop_map(|c| {
                    let ch = char::from_u32(c).unwrap();
                    (3u8, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()), ModalState::None, MouseAction::SelectFilterBarLine)
                }),
            ],
            20..100
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model_with_repos();
        let mut cache = ViewCache::default();
        let bounds = Rect { x: 0, y: 0, width: 120, height: 40 };

        for (i, (op_type, key, modal_state, mouse_action)) in ops.iter().enumerate() {
            match op_type {
                0 => { let _ = vm.handle_key_event(*key); }
                1 => {
                    if vm.modal_state == ModalState::None {
                        open_modal_fuzz_safe(&mut vm, *modal_state);
                    }
                }
                2 => {
                    match mouse_action {
                        MouseAction::FocusDraftTextarea(_) => {
                            vm.handle_mouse_click(mouse_action.clone(), 10, 5, &bounds);
                        }
                        _ => {
                            vm.perform_mouse_action(mouse_action.clone());
                        }
                    }
                }
                3 => {
                    if let KeyCode::Char(ch) = key.code {
                        let _ = vm.handle_char_input(ch);
                    }
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);

            if (i + 1) % 5 == 0 {
                render_and_check(
                    &mut vm, width, height, &theme, &mut cache,
                    &format!("soak_rendered_combined_stress event #{}", i + 1),
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Idem: Idempotent rendering
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: after applying random events, rendering twice with fresh caches
    /// must produce identical buffers. This proves that rendering is
    /// deterministic given the same ViewModel state.
    #[test]
    fn soak_idempotent_rendering(
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 3..20)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        for key in &keys {
            let _ = vm.handle_key_event(*key);
        }

        // Render A: fresh cache
        let buffer_a = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(&buffer_a, "soak_idempotent_rendering render A");

        // Render B: another fresh cache, same ViewModel state
        let buffer_b = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(&buffer_b, "soak_idempotent_rendering render B");

        // The two buffers must be identical cell-by-cell.
        for y in 0..height {
            for x in 0..width {
                let cell_a = buffer_a.cell((x, y)).expect("cell A");
                let cell_b = buffer_b.cell((x, y)).expect("cell B");
                assert_eq!(
                    cell_a.symbol(),
                    cell_b.symbol(),
                    "idempotent render mismatch at ({x},{y}): \
                     A={:?} B={:?} after {} key events",
                    cell_a.symbol(),
                    cell_b.symbol(),
                    keys.len(),
                );
            }
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Resize: alternating key events with random viewport resizes
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: alternate between applying random key events and rendering at
    /// different viewport sizes within a single test case. A single [`ViewCache`]
    /// persists across all renders (matching real behavior where the cache
    /// survives terminal resize). This targets the `last_separator_width` cache
    /// key path and scroll-offset clamping after viewport shrink.
    #[test]
    fn soak_rendered_resize_sequence(
        steps in proptest::collection::vec(
            (arb_viewport(), arb_key_event(), 0u8..5u8),
            20..60
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();
        let mut current_viewport = (80u16, 24u16);

        for (i, step) in steps.iter().enumerate() {
            let ((vw, vh), key, resize_point) = step;
            if *resize_point == 0 {
                // Resize: switch viewport and render
                current_viewport = (*vw, *vh);
                render_and_check(
                    &mut vm, *vw, *vh, &theme, &mut cache,
                    &format!("soak_rendered_resize_sequence resize #{i} to {vw}x{vh}"),
                );
                // After resize, verify focus is still valid
                assert_focus_valid(&vm);
                // Scroll offset should be clamped by the view layer after resize
                assert!(
                    vm.scroll_offset <= vm.task_list_max_row_offset,
                    "scroll_offset {} exceeds max {} after resize to {vw}x{vh}",
                    vm.scroll_offset, vm.task_list_max_row_offset,
                );
            } else {
                // Apply key event at current viewport
                let _ = vm.handle_key_event(*key);
            }
        }

        // Final render at last viewport
        render_and_check(
            &mut vm, current_viewport.0, current_viewport.1, &theme, &mut cache,
            "soak_rendered_resize_sequence final",
        );

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Scroll + Focus: populate many task cards and fuzz scrolling with navigation
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: populate 20–50 task cards, focus on the first, then apply a mix
    /// of scroll and navigation events. Renders every 5 events and verifies
    /// `scroll_offset <= task_list_max_row_offset` after each render.
    #[test]
    fn soak_rendered_scroll_focus(
        (width, height) in arb_viewport(),
        task_count in 20usize..=50usize,
        actions in proptest::collection::vec(
            prop_oneof![
                Just(0u8),  // ScrollDown
                Just(1u8),  // ScrollUp
                Just(2u8),  // Down
                Just(3u8),  // Up
                Just(4u8),  // Tab
                Just(5u8),  // BackTab
                Just(6u8),  // Enter
                Just(7u8),  // Esc
            ],
            30..100
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();

        // Populate with task cards
        vm.task_cards = common::make_minimal_task_cards(task_count);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Prime render to set view-derived layout hints (task_list_max_row_offset)
        render_and_check(
            &mut vm, width, height, &theme, &mut cache,
            "soak_rendered_scroll_focus prime",
        );

        for (i, action) in actions.iter().enumerate() {
            match action {
                0 => { let _ = vm.update(Msg::MouseScrollDown { column: 0, row: 0 }); }
                1 => { let _ = vm.update(Msg::MouseScrollUp { column: 0, row: 0 }); }
                2 => {
                    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                3 => {
                    let key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                4 => {
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                5 => {
                    let key = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
                    let _ = vm.handle_key_event(key);
                }
                6 => {
                    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                7 => {
                    let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);

            // Render every 5 events and check invariants
            if (i + 1) % 5 == 0 {
                render_and_check(
                    &mut vm, width, height, &theme, &mut cache,
                    &format!("soak_rendered_scroll_focus event #{}", i + 1),
                );
                // Scroll offset must stay within bounds after render
                assert!(
                    vm.scroll_offset <= vm.task_list_max_row_offset,
                    "scroll_offset {} exceeds max {} after event #{}",
                    vm.scroll_offset, vm.task_list_max_row_offset, i + 1,
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Long session: 1000 iterations with a single ViewCache to detect
// artifacts from cache accumulation over extended use.
// ---------------------------------------------------------------------------

/// Deterministic long-running soak test that simulates 1200 event-loop
/// iterations through a single [`ViewCache`], targeting the "artifacts after
/// extended use" bug report. The cycling pattern exercises draft creation,
/// text editing, navigation, scrolling, modal open/close (Repository, Branch,
/// LaunchOptions), and task deletion.
#[test]
fn soak_rendered_long_session() {
    let theme = Theme::default();
    let mut vm = common::build_view_model_with_repos();
    let mut cache = ViewCache::default();

    // Prime render
    render_and_check(&mut vm, 80, 24, &theme, &mut cache, "long_session prime");

    for i in 0..1200 {
        let step = i % 24;
        match step {
            // Ctrl+N (create draft)
            0 => {
                let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                let _ = vm.handle_key_event(key);
            }
            // Type "abc"
            1 => { let _ = vm.handle_char_input('a'); }
            2 => { let _ = vm.handle_char_input('b'); }
            3 => { let _ = vm.handle_char_input('c'); }
            // Tab ×3 (move through draft card fields)
            4 | 5 | 6 => {
                let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Esc (back to draft overview)
            7 => {
                let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Down ×2 (toward filter bar / task grid)
            8 | 9 => {
                let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // ScrollDown ×2
            10 | 11 => {
                let _ = vm.update(Msg::MouseScrollDown { column: 0, row: 0 });
            }
            // Up
            12 => {
                let key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Tab
            13 => {
                let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Open RepositorySearch modal
            14 => {
                if vm.modal_state == ModalState::None {
                    vm.open_modal(ModalState::RepositorySearch);
                }
            }
            // Type 'a' (in modal or textarea)
            15 => { let _ = vm.handle_char_input('a'); }
            // Esc (dismiss modal)
            16 => {
                let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Delete current task
            17 => {
                let dummy = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                let _ = vm.handle_keyboard_operation(
                    KeyboardOperation::DeleteCurrentTask, &dummy,
                );
            }
            // Down / Up
            18 => {
                let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            19 => {
                let key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Open BranchSearch modal, type to filter, dismiss
            20 => {
                if vm.modal_state == ModalState::None {
                    vm.open_modal(ModalState::BranchSearch);
                }
            }
            21 => { let _ = vm.handle_char_input('m'); }
            22 => {
                let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Open LaunchOptions modal (via fuzz-safe helper) and dismiss
            23 => {
                if vm.modal_state == ModalState::None {
                    open_modal_fuzz_safe(&mut vm, ModalState::LaunchOptions);
                }
            }
            _ => unreachable!(),
        }

        // Focus validity on every iteration
        assert_focus_valid(&vm);

        // Buffer invariants every 50 iterations (checking every iteration
        // would be too slow for 1000 events)
        if (i + 1) % 50 == 0 {
            render_and_check(
                &mut vm, 80, 24, &theme, &mut cache,
                &format!("soak_rendered_long_session iteration #{}", i + 1),
            );
        }
    }

    // Final render and thorough check
    render_and_check(
        &mut vm, 80, 24, &theme, &mut cache,
        "soak_rendered_long_session final",
    );
    assert_draft_focus_valid(&vm);
}

// ---------------------------------------------------------------------------
// Unicode stress: adversarial characters into draft card textarea
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: type adversarial Unicode (CJK, emoji, ZWJ, combining marks,
    /// BiDi markers) into a draft card textarea and render. This exercises
    /// the wide-character consistency invariant and control-character checks.
    #[test]
    fn soak_rendered_unicode_stress(
        (width, height) in arb_viewport(),
        chars in proptest::collection::vec(arb_adversarial_char(), 20..200)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();

        // build_view_model() creates a VM with one draft card focused on
        // DraftTask(0) with the description textarea active.

        for (i, ch) in chars.iter().enumerate() {
            let _ = vm.handle_char_input(*ch);

            if (i + 1) % 10 == 0 {
                render_and_check(
                    &mut vm, width, height, &theme, &mut cache,
                    &format!("soak_rendered_unicode_stress char #{}", i + 1),
                );
            }
        }

        // Final render and check
        render_and_check(
            &mut vm, width, height, &theme, &mut cache,
            "soak_rendered_unicode_stress final",
        );

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Extreme task counts: 0, 1, 50, 200 cards with navigation and rendering
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: render the dashboard with extreme task card counts (0, 1, 50,
    /// 200) and navigate through them. Verifies no panics from empty grids,
    /// heavy scrolling, or grid overflow.
    #[test]
    fn soak_rendered_extreme_task_counts(
        count in prop_oneof![Just(0usize), Just(1), Just(50), Just(200)],
        keys in proptest::collection::vec(arb_key_event(), 5..20)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = common::make_minimal_task_cards(count);
        if count > 0 {
            vm.change_focus(DashboardFocusState::ExistingTask(0));
        }

        // Apply navigation events
        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        // Render at each standard viewport
        let mut cache = ViewCache::default();
        for &(w, h) in DASHBOARD_VIEWPORTS {
            render_and_check(
                &mut vm, w, h, &theme, &mut cache,
                &format!(
                    "soak_rendered_extreme_task_counts count={count} viewport={w}x{h}"
                ),
            );
            // After render, scroll_offset must be within bounds
            assert!(
                vm.scroll_offset <= vm.task_list_max_row_offset,
                "scroll_offset {} exceeds max {} with {} task cards at {}x{}",
                vm.scroll_offset, vm.task_list_max_row_offset, count, w, h,
            );
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Draft visibility toggle stress: rapidly alternate between DraftTask and
// ExistingTask focus to toggle `show_drafts` on/off.
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: populate task cards, then rapidly toggle between DraftTask(0) focus
    /// (which shows the draft section) and ExistingTask(0) focus (which may
    /// collapse drafts), rendering after each toggle. Verifies that layout
    /// transitions don't leave stale content in regions that change ownership.
    #[test]
    fn soak_rendered_draft_visibility_toggle(
        (width, height) in arb_viewport(),
        toggle_count in 10usize..=40usize,
        task_count in 3usize..=12usize,
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();

        // Populate with task cards so that draft visibility actually toggles
        // (when focus is on ExistingTask and we're past the first grid row,
        // drafts collapse).
        vm.task_cards = common::make_minimal_task_cards(task_count);

        // Prime render
        render_and_check(
            &mut vm, width, height, &theme, &mut cache,
            "soak_rendered_draft_visibility_toggle prime",
        );

        for i in 0..toggle_count {
            if i % 2 == 0 {
                // Focus draft card (shows drafts)
                vm.change_focus(DashboardFocusState::DraftTask(0));
            } else {
                // Focus existing task (may collapse drafts)
                let idx = i.min(task_count.saturating_sub(1));
                vm.change_focus(DashboardFocusState::ExistingTask(idx));
            }

            vm.needs_redraw = true;
            let buffer = render_dashboard_buffer_with_cache(
                &mut vm, width, height, &theme, &mut cache,
            );
            assert_buffer_invariants(
                &buffer,
                &format!("soak_rendered_draft_visibility_toggle toggle #{i}"),
            );

            // When draft is visible (even toggles), the top rows belong to the
            // draft card — no task status indicators should be there. The draft
            // card occupies approximately the first `card.height` rows.
            if i % 2 == 0 {
                if let Some(card) = vm.draft_cards.first() {
                    let draft_region = Rect {
                        x: 0,
                        y: 0,
                        width,
                        height: card.height.min(height),
                    };
                    let orphans = check_no_orphan_status_indicators(
                        &buffer, Some(draft_region),
                    );
                    assert!(
                        orphans.is_empty(),
                        "Orphan status indicators in draft region after toggle #{i}: {:?}",
                        orphans,
                    );
                }
            }
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// Status animation stress: rapidly change task states and verify no status
// indicators leak into the draft card area.
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Soak: create task cards with rapidly changing status (Running → Paused →
    /// Running → Completed) while focus alternates between draft and task.
    /// Renders after each state change and checks that task status indicator
    /// characters don't appear in the draft card region.
    #[test]
    fn soak_rendered_status_animation_stress(
        (width, height) in arb_viewport(),
        state_transitions in proptest::collection::vec(
            prop_oneof![
                Just(TaskState::Running),
                Just(TaskState::Paused),
                Just(TaskState::Completed),
                Just(TaskState::Stopping),
            ],
            10..40
        ),
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();

        // Create a small grid of task cards
        vm.task_cards = common::make_minimal_task_cards(4);

        // Prime render
        render_and_check(
            &mut vm, width, height, &theme, &mut cache,
            "soak_rendered_status_animation_stress prime",
        );

        for (i, new_state) in state_transitions.iter().enumerate() {
            // Mutate the state of the first task card
            if let Ok(mut card) = vm.task_cards[0].lock() {
                card.task.state = *new_state;
                card.metadata.state = *new_state;
            }

            // Alternate focus between draft and task every 3 transitions
            if i % 3 == 0 {
                vm.change_focus(DashboardFocusState::DraftTask(0));
            } else {
                vm.change_focus(DashboardFocusState::ExistingTask(0));
            }

            vm.needs_redraw = true;
            let buffer = render_dashboard_buffer_with_cache(
                &mut vm, width, height, &theme, &mut cache,
            );
            assert_buffer_invariants(
                &buffer,
                &format!(
                    "soak_rendered_status_animation_stress transition #{i} to {:?}",
                    new_state,
                ),
            );

            // When focus is on draft, verify no orphan indicators in draft area
            if i % 3 == 0 {
                if let Some(card) = vm.draft_cards.first() {
                    let draft_region = Rect {
                        x: 0,
                        y: 0,
                        width,
                        height: card.height.min(height),
                    };
                    let orphans = check_no_orphan_status_indicators(
                        &buffer, Some(draft_region),
                    );
                    assert!(
                        orphans.is_empty(),
                        "Orphan status indicators in draft region during status \
                         animation at transition #{i} (state={:?}): {:?}",
                        new_state, orphans,
                    );
                }
            }
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ===========================================================================
// Multi-frame persistent-Terminal tests
//
// These tests create a **single** `PersistentTerminal` and call `draw()`
// multiple times, exercising ratatui's double-buffering diff mechanism.
// The existing soak tests above create a fresh `Terminal` per render, which
// means the diff path (only sending changed cells) is never exercised —
// bugs where stale cells survive a partial frame update are invisible.
// ===========================================================================

// ---------------------------------------------------------------------------
// MFK: Multi-frame key sequence — persistent Terminal, random keys
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Multi-frame soak: create a single persistent Terminal, pump random key
    /// events, and render every 5 events via the diff path. Buffer invariants
    /// and border integrity are checked after each draw.
    #[test]
    fn soak_multiframe_key_sequence(
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 10..80)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut term = PersistentTerminal::new(width, height);

        // Prime render — establishes the baseline buffer for diff.
        term.draw(&mut vm, &theme);
        assert_multiframe_buffer_invariants(&term.buffer(), "soak_multiframe_key_sequence prime");

        for (i, key) in keys.iter().enumerate() {
            let _ = vm.handle_key_event(*key);

            if (i + 1) % 5 == 0 {
                term.draw(&mut vm, &theme);
                let buffer = term.buffer();
                assert_multiframe_buffer_invariants(
                    &buffer,
                    &format!("soak_multiframe_key_sequence event #{}", i + 1),
                );

                // Verify border integrity on rendered card areas.
                let card_areas = vm.last_rendered_task_card_areas.clone();
                let border_violations = check_border_integrity(&buffer, &card_areas);
                assert!(
                    border_violations.is_empty(),
                    "Border integrity violations at event #{}: {:?}",
                    i + 1, border_violations,
                );
            }
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// MFL: Multi-frame layout transitions — toggle draft visibility
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Multi-frame soak: toggle between DraftTask and ExistingTask focus on a
    /// persistent Terminal, rendering after each toggle. The layout shift
    /// (draft section appears/disappears) exercises the diff in regions that
    /// change ownership between frames.
    #[test]
    fn soak_multiframe_layout_transitions(
        (width, height) in arb_viewport(),
        toggle_count in 10usize..=40usize,
        task_count in 3usize..=12usize,
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut term = PersistentTerminal::new(width, height);

        vm.task_cards = common::make_minimal_task_cards(task_count);

        // Prime render.
        term.draw(&mut vm, &theme);
        assert_multiframe_buffer_invariants(&term.buffer(), "soak_multiframe_layout_transitions prime");

        for i in 0..toggle_count {
            if i % 2 == 0 {
                // Focus draft card (shows draft section).
                vm.change_focus(DashboardFocusState::DraftTask(0));
            } else {
                // Focus existing task (may collapse drafts).
                let idx = i.min(task_count.saturating_sub(1));
                vm.change_focus(DashboardFocusState::ExistingTask(idx));
            }

            vm.needs_redraw = true;
            term.draw(&mut vm, &theme);
            let buffer = term.buffer();
            assert_multiframe_buffer_invariants(
                &buffer,
                &format!("soak_multiframe_layout_transitions toggle #{i}"),
            );

            // Verify card borders after layout shift.
            let card_areas = vm.last_rendered_task_card_areas.clone();
            let border_violations = check_border_integrity(&buffer, &card_areas);
            assert!(
                border_violations.is_empty(),
                "Border integrity violations after layout toggle #{i}: {:?}",
                border_violations,
            );
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// MFS: Multi-frame task state churn — mutate task states between renders
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Multi-frame soak: mutate task card states (Running → Paused →
    /// Completed → Running) between renders on a persistent Terminal. The
    /// status indicator region changes on each state transition; the diff
    /// must not leave stale status characters in the gap between the old
    /// and new indicator positions.
    #[test]
    fn soak_multiframe_task_state_churn(
        (width, height) in arb_viewport(),
        state_transitions in proptest::collection::vec(
            prop_oneof![
                Just(TaskState::Running),
                Just(TaskState::Paused),
                Just(TaskState::Completed),
                Just(TaskState::Stopping),
            ],
            10..40
        ),
        task_count in 3usize..=8usize,
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut term = PersistentTerminal::new(width, height);

        vm.task_cards = common::make_minimal_task_cards(task_count);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Prime render.
        term.draw(&mut vm, &theme);
        assert_multiframe_buffer_invariants(&term.buffer(), "soak_multiframe_task_state_churn prime");

        for (i, new_state) in state_transitions.iter().enumerate() {
            // Mutate the state of the card at index (i % task_count) to
            // spread changes across multiple cards.
            let target = i % task_count;
            if let Ok(mut card) = vm.task_cards[target].lock() {
                card.task.state = *new_state;
                card.metadata.state = *new_state;
                card.needs_redraw = true;
            }

            vm.needs_redraw = true;
            term.draw(&mut vm, &theme);
            let buffer = term.buffer();
            assert_multiframe_buffer_invariants(
                &buffer,
                &format!(
                    "soak_multiframe_task_state_churn transition #{i} card[{target}]→{:?}",
                    new_state,
                ),
            );

            // Verify border integrity — state changes should not damage borders.
            let card_areas = vm.last_rendered_task_card_areas.clone();
            let border_violations = check_border_integrity(&buffer, &card_areas);
            assert!(
                border_violations.is_empty(),
                "Border violations after state churn #{i}: {:?}",
                border_violations,
            );
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// MFA: Multi-frame activity growth — incrementally add activity entries
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(soak_config())]

    /// Multi-frame soak: start with task cards that have populated activity
    /// entries, then incrementally add more activity between renders on a
    /// persistent Terminal. Growing content must not leave stale cells from
    /// shorter prior activity text in the diff.
    #[test]
    fn soak_multiframe_activity_growth(
        (width, height) in arb_viewport(),
        growth_steps in 5usize..=20usize,
        task_count in 2usize..=6usize,
    ) {
        use ah_tui::view_model::AgentActivityRow;

        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut term = PersistentTerminal::new(width, height);

        // Start with cards that already have some activity.
        vm.task_cards = common::make_task_cards_with_activity(task_count, 2);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Prime render.
        term.draw(&mut vm, &theme);
        assert_multiframe_buffer_invariants(&term.buffer(), "soak_multiframe_activity_growth prime");

        for step in 0..growth_steps {
            // Add a new activity entry to each card.
            for card_arc in &vm.task_cards {
                if let Ok(mut card) = card_arc.lock() {
                    if let ah_tui::view_model::TaskCardType::Active {
                        ref mut activity_entries,
                        ..
                    } = card.card_type
                    {
                        activity_entries.push(AgentActivityRow::AgentThought {
                            thought: format!(
                                "Step {step}: analyzing deeper patterns in the codebase"
                            ),
                        });
                        // Cap at 10 entries to avoid unbounded growth.
                        while activity_entries.len() > 10 {
                            activity_entries.remove(0);
                        }
                    }
                    card.needs_redraw = true;
                }
            }

            vm.needs_redraw = true;
            term.draw(&mut vm, &theme);
            let buffer = term.buffer();
            assert_multiframe_buffer_invariants(
                &buffer,
                &format!("soak_multiframe_activity_growth step #{step}"),
            );

            // Verify border integrity after activity growth.
            let card_areas = vm.last_rendered_task_card_areas.clone();
            let border_violations = check_border_integrity(&buffer, &card_areas);
            assert!(
                border_violations.is_empty(),
                "Border violations after activity growth step #{step}: {:?}",
                border_violations,
            );
        }

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}
