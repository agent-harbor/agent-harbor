// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extreme scale fuzz tests for the TUI dashboard.
//!
//! These tests push the dashboard to its limits: 100 simultaneous task cards,
//! 4K+ viewports, 1000+ activity entries per card, and extended soak sessions.
//! They detect grid layout overflow, scroll saturation, rendering bottlenecks,
//! and cache accumulation bugs that only manifest at scale.

mod common;
mod support;

use ah_core::SessionEvent;
use ah_domain_types::{AgentSoftware, TaskState};
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view::ViewCache;
use ah_tui::view_model::{DashboardFocusState, Msg};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;

use support::buffer_invariants::{
    assert_buffer_invariants, assert_multiframe_buffer_invariants, check_border_integrity,
    check_cards_within_viewport, check_no_overlapping_card_rects, check_scroll_offset_bounds,
};
use support::dashboard_render::{
    PersistentTerminal, render_dashboard_buffer, render_dashboard_buffer_with_cache,
};
use support::proptest_strategies::{
    arb_key_event, arb_large_viewport, arb_session_event, arb_viewport, assert_draft_focus_valid,
    assert_focus_valid,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn extreme_config(default_cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(default_cases),
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    }
}

// ---------------------------------------------------------------------------
// D1: 100 cards with concurrent events
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(extreme_config(128))]

    /// Fuzz: populate the dashboard with 100 active task cards, then send
    /// a mix of key events and session events. Focus validity must hold
    /// across 100 cards with concurrent state changes.
    ///
    /// Targets bugs where:
    /// - Focus indices overflow when navigating past many cards
    /// - Scroll offset saturates and then underflows
    /// - Task card locking degrades with 100 Arc<Mutex<>> entries
    #[test]
    fn fuzz_extreme_scale_100_cards_events(
        ops in proptest::collection::vec(
            prop_oneof![
                // Key events: navigation heavy
                4 => arb_key_event().prop_map(|k| (0u8, k)),
                // Session events on random cards
                4 => Just((1u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()))),
                // Scroll
                1 => Just((2u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()))),
                // Render
                1 => Just((3u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()))),
            ],
            100..300
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.task_cards = common::make_minimal_task_cards(100);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let card_ids: Vec<String> = vm
            .task_cards
            .iter()
            .map(|c| c.lock().unwrap().id.clone())
            .collect();

        let mut render_count = 0u32;

        for (step, (op_type, key)) in ops.iter().enumerate() {
            match op_type {
                0 => {
                    let _ = vm.handle_key_event(*key);
                }
                1 => {
                    // Send a status event to a random card.
                    let idx = step % card_ids.len();
                    let event = SessionEvent::Status {
                        status: TaskState::Running,
                        ts: chrono::Utc::now(),
                    };
                    vm.process_task_event(&card_ids[idx], event);
                }
                2 => {
                    let _ = vm.update(Msg::MouseScrollDown { column: 0, row: 0 });
                }
                3 => {
                    let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!("extreme_100_cards render #{render_count} step #{step}"),
                    );
                    render_count += 1;
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 160, 40, &theme);
        assert_buffer_invariants(&buffer, "extreme_100_cards final");

        let scroll = check_scroll_offset_bounds(
            vm.scroll_offset,
            vm.task_list_max_row_offset,
        );
        assert!(scroll.is_empty(), "Scroll out of bounds: {:?}", scroll);

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// D2: Diverse agents (all 13 types)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(extreme_config(128))]

    /// Fuzz: create 26 task cards (2 of each of the 13 AgentSoftware types)
    /// and render at various viewports. All 13 agent icons/labels must
    /// render without crash or buffer corruption.
    #[test]
    fn fuzz_extreme_scale_diverse_agents(
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 20..60)
    ) {
        let all_agents = [
            AgentSoftware::Codex,
            AgentSoftware::Claude,
            AgentSoftware::Copilot,
            AgentSoftware::Gemini,
            AgentSoftware::Opencode,
            AgentSoftware::Qwen,
            AgentSoftware::CursorCli,
            AgentSoftware::Goose,
            AgentSoftware::Acp,
            AgentSoftware::CloudCodex,
            AgentSoftware::CloudCopilot,
            AgentSoftware::CloudCursor,
            AgentSoftware::CloudJules,
        ];
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.task_cards = common::make_task_cards_with_diverse_agents(26, &all_agents);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("diverse_agents {width}x{height}"),
        );
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// D3: 4K+ viewport with 100 tasks
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(extreme_config(64))]

    /// Fuzz: render 100 task cards with activity at 4K+ viewports (240x60 to
    /// 480x120). The grid layout must not overflow column counts or produce
    /// overlapping card rects.
    #[test]
    fn fuzz_extreme_scale_4k_viewport_100_tasks(
        (width, height) in arb_large_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 10..30)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.task_cards = common::make_task_cards_with_activity(100, 3);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("4k_viewport_100_tasks {width}x{height}"),
        );

        // Check card layout integrity.
        let card_rects = vm.last_rendered_task_card_areas.clone();
        let overlap = check_no_overlapping_card_rects(&card_rects);
        assert!(
            overlap.is_empty(),
            "Overlapping cards at {width}x{height}: {:?}",
            overlap,
        );

        let bounds = check_cards_within_viewport(&card_rects, width, height);
        assert!(
            bounds.is_empty(),
            "Cards out of viewport at {width}x{height}: {:?}",
            bounds,
        );

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// D4: Concurrent arena events (10 arena + 10 non-arena)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(extreme_config(128))]

    /// Fuzz: create 10 arena cards and 10 non-arena cards, then interleave
    /// session events on all cards with keyboard navigation. Multiple arenas
    /// receiving concurrent events must not corrupt each other's state.
    #[test]
    fn fuzz_extreme_scale_concurrent_arena_events(
        ops in proptest::collection::vec(
            prop_oneof![
                4 => arb_key_event().prop_map(|k| (0u8, k, 0usize)),
                4 => (0usize..20, arb_session_event()).prop_map(|(idx, _)| {
                    (1u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), idx)
                }),
                1 => Just((2u8, KeyEvent::new(KeyCode::Null, KeyModifiers::empty()), 0)),
            ],
            80..160
        )
    ) {
        let theme = Theme::default();
        let settings = Settings::default();
        let mut vm = common::build_view_model();

        // 10 arena cards.
        for i in 0..10 {
            let card = common::make_arena_task_card_with_agents(
                &format!("arena-{i}"),
                AgentSoftware::Claude,
                AgentSoftware::Codex,
            );
            vm.task_cards.push(card);
        }
        // 10 non-arena cards.
        let non_arena = common::make_minimal_task_cards(10);
        vm.task_cards.extend(non_arena);

        vm.change_focus(DashboardFocusState::ExistingTask(0));

        for (step, (op_type, key, card_idx)) in ops.iter().enumerate() {
            match op_type {
                0 => {
                    let _ = vm.handle_key_event(*key);
                }
                1 => {
                    if vm.task_cards.is_empty() {
                        continue;
                    }
                    let idx = card_idx % vm.task_cards.len();
                    let card_arc = &vm.task_cards[idx];
                    let mut card = card_arc.lock().unwrap();

                    let event = SessionEvent::Status {
                        status: TaskState::Running,
                        ts: chrono::Utc::now(),
                    };

                    if card.arena.is_some() {
                        // Route to left side for arena cards.
                        let session_id = format!("session-left-arena-{}", idx);
                        card.process_task_event_for_session(
                            &session_id,
                            event,
                            &settings,
                        );
                    } else {
                        card.process_task_event(event, &settings);
                    }
                }
                2 => {
                    let buffer = render_dashboard_buffer(&mut vm, 188, 45, &theme);
                    assert_buffer_invariants(
                        &buffer,
                        &format!("concurrent_arenas render step #{step}"),
                    );
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);
        }

        // Final render.
        let buffer = render_dashboard_buffer(&mut vm, 188, 45, &theme);
        assert_buffer_invariants(&buffer, "concurrent_arenas final");
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// D5: Scroll massive grid (200 cards)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(extreme_config(128))]

    /// Fuzz: populate 200 task cards and aggressively scroll in both
    /// directions. Scroll offset must saturate correctly at both ends and
    /// never go negative or exceed the max row offset.
    #[test]
    fn fuzz_extreme_scale_scroll_massive_grid(
        ops in proptest::collection::vec(
            prop_oneof![
                Just(0u8),  // ScrollDown
                Just(1u8),  // ScrollUp
                Just(2u8),  // Down key
                Just(3u8),  // Up key
                Just(4u8),  // PageDown
                Just(5u8),  // PageUp
                Just(6u8),  // Tab
                Just(7u8),  // BackTab
            ],
            200..500
        )
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        let mut cache = ViewCache::default();

        vm.task_cards = common::make_minimal_task_cards(200);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        // Prime render to establish layout.
        let buffer = render_dashboard_buffer_with_cache(
            &mut vm, 160, 40, &theme, &mut cache,
        );
        assert_buffer_invariants(&buffer, "massive_scroll prime");

        for (step, op) in ops.iter().enumerate() {
            match op {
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
                    let key = KeyEvent::new(KeyCode::PageDown, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                5 => {
                    let key = KeyEvent::new(KeyCode::PageUp, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                6 => {
                    let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                    let _ = vm.handle_key_event(key);
                }
                7 => {
                    let key = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
                    let _ = vm.handle_key_event(key);
                }
                _ => unreachable!(),
            }

            assert_focus_valid(&vm);

            // Check scroll and render every 20 ops.
            if (step + 1) % 20 == 0 {
                let buffer = render_dashboard_buffer_with_cache(
                    &mut vm, 160, 40, &theme, &mut cache,
                );
                assert_buffer_invariants(
                    &buffer,
                    &format!("massive_scroll step #{}", step + 1),
                );

                let scroll = check_scroll_offset_bounds(
                    vm.scroll_offset,
                    vm.task_list_max_row_offset,
                );
                assert!(
                    scroll.is_empty(),
                    "Scroll out of bounds at step #{}: {:?}",
                    step + 1,
                    scroll,
                );
            }
        }

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// D6: Extreme activity (1000+ entries per card)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(extreme_config(64))]

    /// Fuzz: create 5 cards with 1000 activity entries each and render.
    /// Rendering truncation must handle 1000+ entries without panic or
    /// excessive rendering time.
    #[test]
    fn fuzz_extreme_activity_1000_entries(
        (width, height) in arb_viewport(),
        keys in proptest::collection::vec(arb_key_event(), 10..30)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();

        vm.task_cards = common::make_task_cards_with_extreme_activity(5, 1000);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        for key in &keys {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);
        }

        let buffer = render_dashboard_buffer(&mut vm, width, height, &theme);
        assert_buffer_invariants(
            &buffer,
            &format!("extreme_1000_entries {width}x{height}"),
        );
        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// D7: Multiframe persistent with 100 cards
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(extreme_config(64))]

    /// Fuzz: create 100 task cards, then render 60-150 frames through a
    /// PersistentTerminal with random key events between frames. Stale cells
    /// from the diff algorithm must not accumulate across 100+ frames.
    #[test]
    fn fuzz_extreme_scale_multiframe_persistent(
        keys in proptest::collection::vec(arb_key_event(), 60..150)
    ) {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.task_cards = common::make_minimal_task_cards(100);
        vm.change_focus(DashboardFocusState::ExistingTask(0));

        let mut term = PersistentTerminal::new(160, 40);
        term.draw(&mut vm, &theme);
        assert_multiframe_buffer_invariants(
            &term.buffer(),
            "extreme_multiframe prime",
        );

        for (step, key) in keys.iter().enumerate() {
            let _ = vm.handle_key_event(*key);
            assert_focus_valid(&vm);

            // Render every 5 events.
            if (step + 1) % 5 == 0 {
                vm.needs_redraw = true;
                term.draw(&mut vm, &theme);
                let buffer = term.buffer();
                assert_multiframe_buffer_invariants(
                    &buffer,
                    &format!("extreme_multiframe step #{}", step + 1),
                );
            }
        }

        // Final border integrity check.
        let buffer = term.buffer();
        let card_areas = vm.last_rendered_task_card_areas.clone();
        let border_violations = check_border_integrity(&buffer, &card_areas);
        assert!(
            border_violations.is_empty(),
            "Border violations in extreme_multiframe: {:?}",
            border_violations,
        );

        assert_draft_focus_valid(&vm);
    }
}

// ---------------------------------------------------------------------------
// D8: Long soak session with 100 cards (deterministic)
// ---------------------------------------------------------------------------

/// Deterministic long soak test: 100 task cards, 2000 iterations through a
/// repeating 20-step cycle, single ViewCache. Targets cache accumulation
/// and memory growth over extended use at scale.
#[test]
fn soak_extreme_long_session_100_cards() {
    let theme = Theme::default();
    let mut vm = common::build_view_model_with_repos();
    let mut cache = ViewCache::default();

    vm.task_cards = common::make_task_cards_with_activity(100, 5);
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    // Prime render.
    let buffer = render_dashboard_buffer_with_cache(&mut vm, 160, 40, &theme, &mut cache);
    assert_buffer_invariants(&buffer, "soak_extreme_100 prime");

    for i in 0..2000 {
        let step = i % 20;
        match step {
            // Navigate down through task cards.
            0..=3 => {
                let key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Scroll down.
            4..=5 => {
                let _ = vm.update(Msg::MouseScrollDown { column: 0, row: 0 });
            }
            // Navigate up.
            6..=8 => {
                let key = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Scroll up.
            9 => {
                let _ = vm.update(Msg::MouseScrollUp { column: 0, row: 0 });
            }
            // Tab through controls.
            10..=11 => {
                let key = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Create and immediately delete a draft.
            12 => {
                let ctrl_n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
                let _ = vm.handle_key_event(ctrl_n);
            }
            13 => {
                let _ = vm.handle_char_input('x');
            }
            14 => {
                let dummy = KeyEvent::new(KeyCode::Null, KeyModifiers::empty());
                let _ = vm.handle_keyboard_operation(
                    ah_tui::settings::KeyboardOperation::DeleteCurrentTask,
                    &dummy,
                );
            }
            // BackTab.
            15 => {
                let key = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
                let _ = vm.handle_key_event(key);
            }
            // Enter (may open task info if focused on existing).
            16 => {
                let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // Escape (dismiss any modal).
            17 => {
                let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            // PageDown / PageUp.
            18 => {
                let key = KeyEvent::new(KeyCode::PageDown, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            19 => {
                let key = KeyEvent::new(KeyCode::PageUp, KeyModifiers::empty());
                let _ = vm.handle_key_event(key);
            }
            _ => unreachable!(),
        }

        assert_focus_valid(&vm);

        // Render every 100 iterations to check for accumulated artifacts.
        if (i + 1) % 100 == 0 {
            let buffer = render_dashboard_buffer_with_cache(&mut vm, 160, 40, &theme, &mut cache);
            assert_buffer_invariants(&buffer, &format!("soak_extreme_100 iteration #{}", i + 1));

            let scroll = check_scroll_offset_bounds(vm.scroll_offset, vm.task_list_max_row_offset);
            assert!(
                scroll.is_empty(),
                "Scroll out of bounds at iteration #{}: {:?}",
                i + 1,
                scroll,
            );
        }
    }

    // Final comprehensive check.
    let buffer = render_dashboard_buffer_with_cache(&mut vm, 160, 40, &theme, &mut cache);
    assert_buffer_invariants(&buffer, "soak_extreme_100 final");
    assert_draft_focus_valid(&vm);
}
