// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Settings and configuration permutation fuzz tests for the TUI.
//!
//! The `Settings` struct has 20+ fields and `TuiConfig` has 14 fields — all
//! `Option<T>` — giving an enormous configuration space. The settings dialog
//! has 4 tabs, scope cycling, and field navigation. None of these were
//! previously fuzzed. This file closes that gap with 8 tests that randomize
//! all configuration fields and exercise the settings dialog interactively.

mod common;
mod support;

use ah_tui::settings::{FontStyle, Settings};
use ah_tui::theme::Theme;
use ah_tui::view_model::{DashboardFocusState, ModalState};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;

use support::buffer_invariants::assert_buffer_invariants;
use support::dashboard_render::render_dashboard_buffer;
use support::proptest_strategies::{
    SettingsDialogOp, arb_key_event, arb_settings, arb_settings_dialog_op, arb_tui_config,
    arb_viewport, assert_draft_focus_valid, assert_focus_valid,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn settings_config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(256),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    }
}

/// Apply a settings dialog operation as key events through the ViewModel.
///
/// The settings dialog input is routed through `vm.handle_key_event()` when
/// `vm.modal_state == ModalState::Settings`, so we translate each
/// `SettingsDialogOp` into the corresponding `KeyEvent`.
fn apply_settings_dialog_op(vm: &mut ah_tui::view_model::ViewModel, op: &SettingsDialogOp) {
    let key = match op {
        SettingsDialogOp::NextTab => KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()),
        SettingsDialogOp::PrevTab => KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
        SettingsDialogOp::FieldDown => KeyEvent::new(KeyCode::Down, KeyModifiers::empty()),
        SettingsDialogOp::FieldUp => KeyEvent::new(KeyCode::Up, KeyModifiers::empty()),
        SettingsDialogOp::CycleForward => KeyEvent::new(KeyCode::Right, KeyModifiers::empty()),
        SettingsDialogOp::CycleBackward => KeyEvent::new(KeyCode::Left, KeyModifiers::empty()),
        SettingsDialogOp::ToggleScopeFocus => {
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
        }
        SettingsDialogOp::Escape => KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()),
        SettingsDialogOp::Enter => KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
    };
    let _ = vm.handle_key_event(key);
}

// ---------------------------------------------------------------------------
// F1: Settings all fields randomized
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(settings_config())]

    /// Fuzz: build a ViewModel with fully randomized Settings (activity_rows=0,
    /// font=Ascii, suggestions=false, etc.) and exercise basic navigation and
    /// rendering. Every Settings combination must produce a valid dashboard.
    #[test]
    fn fuzz_settings_all_fields_randomized(
        settings in arb_settings(),
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 10..30)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model_with_settings(settings);

        // Add task cards so settings affect rendering.
        vm.task_cards = common::make_task_cards_with_activity(4, 3);

        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("settings_all_randomized {width}x{height}"),
        );
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// F2: TuiConfig all fields randomized
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(settings_config())]

    /// Fuzz: build a ViewModel with fully randomized TuiConfig (high_contrast,
    /// activity_lines_count=0, word_wrap, etc.) combined with randomized
    /// Settings and render at varying viewports.
    #[test]
    fn fuzz_tui_config_all_fields_randomized(
        settings in arb_settings(),
        config in arb_tui_config(),
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 10..30)
    ) {
        let theme = if config.high_contrast == Some(true) {
            Theme::high_contrast()
        } else {
            Theme::default()
        };
        let mut vm = common::build_view_model_with_config(settings, config);

        vm.task_cards = common::make_task_cards_with_activity(3, 2);

        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("tui_config_all_randomized {width}x{height}"),
        );
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// F3: Settings dialog navigation storm
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(settings_config())]

    /// Fuzz: open the Settings dialog and rapidly apply random dialog
    /// operations (tab switch, field nav, scope cycle, enter, escape).
    /// The dialog must not panic on any operation sequence.
    #[test]
    fn fuzz_settings_dialog_navigation_storm(
        ops in proptest::collection::vec(arb_settings_dialog_op(), 50..200)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        // Open Settings dialog.
        vm.open_modal(ModalState::Settings);
        assert_eq!(vm.modal_state, ModalState::Settings);

        for (step, op) in ops.iter().enumerate() {
            apply_settings_dialog_op(&mut vm, op);
            assert_focus_valid(&vm);

            // If Escape closed the dialog, reopen it to continue testing.
            if vm.modal_state != ModalState::Settings {
                vm.open_modal(ModalState::Settings);
            }

            // Render periodically.
            if (step + 1) % 20 == 0 {
                let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
                assert_buffer_invariants(
                    &buffer,
                    &format!("settings_dialog_storm step #{}", step + 1),
                );
            }
        }

        // Final render with dialog open.
        let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
        assert_buffer_invariants(&buffer, "settings_dialog_storm final");
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// F4: Settings dialog all tabs cycling
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(settings_config())]

    /// Fuzz: open the Settings dialog, then systematically cycle through all
    /// 4 tabs (General, Keyboard, Agent, ActiveAgents) with field navigation
    /// in each tab. Verify consistent rendering at each step.
    #[test]
    fn fuzz_settings_dialog_all_tabs_cycling(
        nav_keys in proptest::collection::vec(
            prop_oneof![
                // Tab-switch keys
                Just(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                // Field navigation
                Just(KeyEvent::new(KeyCode::Down, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Up, KeyModifiers::empty())),
                // Value cycling
                Just(KeyEvent::new(KeyCode::Right, KeyModifiers::empty())),
                Just(KeyEvent::new(KeyCode::Left, KeyModifiers::empty())),
                // Enter
                Just(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())),
            ],
            30..100
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.open_modal(ModalState::Settings);

        for (step, key) in nav_keys.iter().enumerate() {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);

            // If the dialog was dismissed (by Enter on certain fields),
            // reopen it.
            if vm.modal_state != ModalState::Settings {
                vm.open_modal(ModalState::Settings);
            }

            if (step + 1) % 10 == 0 {
                let buffer = render_dashboard_buffer(&mut vm, 120, 32, &theme);
                assert_buffer_invariants(
                    &buffer,
                    &format!("settings_tabs_cycling step #{}", step + 1),
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// F5: Settings dialog render all states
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

    /// Fuzz: open the Settings modal with randomized dialog navigation, then
    /// render at each standard viewport. The settings overlay must render
    /// correctly regardless of which tab/field is focused.
    #[test]
    fn fuzz_settings_dialog_render_all_states(
        ops in proptest::collection::vec(arb_settings_dialog_op(), 5..20),
        (width, height) in arb_viewport(),
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model_with_repos();

        // Add task cards behind the modal.
        vm.task_cards = common::make_minimal_task_cards(4);

        vm.open_modal(ModalState::Settings);

        // Apply dialog operations.
        for op in &ops {
            apply_settings_dialog_op(&mut vm, op);
            // Reopen if dismissed.
            if vm.modal_state != ModalState::Settings {
                vm.open_modal(ModalState::Settings);
            }
        }

        // Render and check.
        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("settings_dialog_render {width}x{height}"),
        );

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// F6: Font style rendering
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

    /// Fuzz: render the dashboard with each FontStyle (Unicode, NerdFont, Ascii)
    /// at each viewport, with task cards active. NerdFont PUA icons must not
    /// violate buffer invariants; Ascii fallback symbols must not contain
    /// unrenderable characters.
    #[test]
    fn fuzz_settings_font_style_rendering(
        font in prop_oneof![
            Just(FontStyle::Unicode),
            Just(FontStyle::NerdFont),
            Just(FontStyle::Ascii),
        ],
        (width, height) in arb_viewport(),
        task_count in 2usize..=8,
    ) {
        let settings = Settings {
            font_style: Some(font.clone()),
            workspace_suggestions: Some(true),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut vm = common::build_view_model_with_settings(settings);

        vm.task_cards = common::make_task_cards_with_activity(task_count, 3);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("font_style_{:?} {width}x{height}", font),
        );
        assert_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// F7: Activity rows boundary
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

    /// Fuzz: test with activity_rows at boundary values (0, 1, 2, 3, 10, 50).
    /// activity_rows=0 must still render card headers without crashing.
    /// activity_rows=50 must not overflow the card height calculation.
    #[test]
    fn fuzz_settings_activity_rows_boundary(
        activity_rows in prop_oneof![
            Just(0usize),
            Just(1),
            Just(2),
            Just(3),
            Just(10),
            Just(50),
        ],
        (width, height) in arb_viewport(),
    ) {
        let settings = Settings {
            active_sessions_activity_rows: Some(activity_rows),
            workspace_suggestions: Some(true),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut vm = common::build_view_model_with_settings(settings);

        // Add task cards with plenty of activity entries.
        vm.task_cards = common::make_task_cards_with_activity(4, 20);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Navigate to exercise scroll calculations with the activity row count.
        for _ in 0..10 {
            let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
            let _ = vm.handle_key_event(key);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("activity_rows_{activity_rows} {width}x{height}"),
        );

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// F8: Agent defaults permutations
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(settings_config())]

    /// Fuzz: randomize all agent execution fields (output_format, sandbox,
    /// working_copy_mode, etc.) and verify that the ViewModel builds and
    /// renders without error. These fields are surfaced in the Settings
    /// dialog's Agent tab.
    #[test]
    fn fuzz_settings_agent_defaults_permutations(
        output_format in prop_oneof![
            Just(Some("compact".to_string())),
            Just(Some("detailed".to_string())),
            Just(Some("json".to_string())),
            Just(Some("streaming".to_string())),
            Just(None),
        ],
        sandbox in prop_oneof![
            Just(Some("strict".to_string())),
            Just(Some("permissive".to_string())),
            Just(None),
        ],
        allow_network in proptest::option::of(proptest::bool::ANY),
        record in proptest::option::of(proptest::bool::ANY),
        arena_non_interactive in proptest::option::of(proptest::bool::ANY),
        (width, height) in arb_viewport(),
    ) {
        let settings = Settings {
            agent_output_format: output_format,
            agent_sandbox_profile: sandbox,
            agent_allow_network: allow_network,
            agent_record_sessions: record,
            agent_arena_non_interactive: arena_non_interactive,
            workspace_suggestions: Some(true),
            ..Default::default()
        };
        let theme = Theme::default();
        let mut vm = common::build_view_model_with_settings(settings);

        vm.task_cards = common::make_minimal_task_cards(3);

        // Open Settings dialog (Agent tab) and navigate.
        vm.open_modal(ModalState::Settings);

        // Navigate to Agent Settings tab (Tab twice from General).
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
        let _ = vm.handle_key_event(tab);
        let _ = vm.handle_key_event(tab);

        // Navigate through fields.
        for _ in 0..5 {
            let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
            let _ = vm.handle_key_event(down);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("agent_defaults_permutations {width}x{height}"),
        );

        assert_focus_valid(&vm);
        assert_draft_focus_valid(&vm);
    }
}
