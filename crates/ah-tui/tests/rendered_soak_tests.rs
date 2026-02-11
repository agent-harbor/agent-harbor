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

use ah_tui::settings::KeyboardOperation;
use ah_tui::theme::Theme;
use ah_tui::view::ViewCache;
use ah_tui::view_model::{ModalState, MouseAction, ViewModel};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;
use ratatui::layout::Rect;

use support::buffer_invariants::assert_buffer_invariants;
use support::dashboard_render::{render_dashboard_buffer, render_dashboard_buffer_with_cache};
use support::proptest_strategies::{
    arb_key_event, arb_modal_state, arb_mouse_action, arb_viewport, assert_draft_focus_valid,
    assert_focus_valid,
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
            // Open modal
            vm.open_modal(*modal_state);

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
                        vm.open_modal(*modal_state);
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
