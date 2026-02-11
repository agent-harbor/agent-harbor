// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Concurrent mutation tests for the TUI dashboard.
//!
//! In production, background threads mutate task cards (via
//! [`TaskExecutionViewModel::process_task_event`]) while the main render loop
//! reads them through `Arc<Mutex<TaskExecutionViewModel>>`.  These tests
//! verify that the locking discipline holds under real concurrency: no
//! deadlocks, no poisoned mutexes, and buffer invariants pass on every render.
//!
//! This is **not** a proptest — it uses `std::thread::spawn` for real
//! concurrent access and `std::sync::Mutex` contention.

mod common;
mod support;

use std::io::Write;
use std::thread;
use std::time::Duration;

use ah_core::LogLevel;
use ah_core::SessionEvent;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view::ViewCache;
use ah_tui::view_model::DashboardFocusState;
use chrono::Utc;

use support::buffer_invariants::assert_buffer_invariants;
use support::dashboard_render::render_dashboard_buffer_with_cache;

/// Spawn mutator threads that concurrently call `process_task_event()` on
/// task cards while the main thread renders the dashboard.
///
/// The test verifies:
/// - No deadlock (completes within the nextest timeout)
/// - No panic from poisoned mutexes
/// - Buffer invariants pass on every render
/// - All task cards remain accessible after threads join
#[test]
fn concurrent_render_no_corruption() {
    let (mut log, log_path) = common::create_test_log("concurrent_render_no_corruption");

    let theme = Theme::default();
    let mut vm = common::build_view_model();

    // Populate with 5 task cards
    vm.task_cards = common::make_minimal_task_cards(5);
    vm.change_focus(DashboardFocusState::ExistingTask(0));

    // Clone Arc handles for mutator threads (clones the Arc, not the data)
    let card_handles: Vec<_> = vm.task_cards.iter().cloned().collect();

    // Spawn 5 mutator threads — one per task card
    let mutator_handles: Vec<_> = card_handles
        .into_iter()
        .enumerate()
        .map(|(thread_idx, card)| {
            thread::spawn(move || {
                let settings = Settings::default();
                for iter in 0..100 {
                    let event = SessionEvent::Log {
                        level: LogLevel::Info,
                        message: format!("thread-{} iteration {}", thread_idx, iter),
                        tool_execution_id: None,
                        ts: Utc::now(),
                    };
                    // Lock → mutate → unlock. The render thread may contend
                    // for this lock, which is the whole point of the test.
                    card.lock().unwrap().process_task_event(event, &settings);
                    thread::sleep(Duration::from_millis(1));
                }
            })
        })
        .collect();

    // Main thread renders 50 times while mutators are running
    let mut cache = ViewCache::default();
    for render_idx in 0..50 {
        let buffer =
            render_dashboard_buffer_with_cache(&mut vm, 80, 24, &theme, &mut cache);
        assert_buffer_invariants(
            &buffer,
            &format!("concurrent_render #{}", render_idx),
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Join all mutator threads — a panic here means a thread panicked
    for (i, handle) in mutator_handles.into_iter().enumerate() {
        handle.join().unwrap_or_else(|e| {
            let _ = writeln!(log, "mutator thread {} panicked: {:?}", i, e);
            let log_hint = common::format_log_hint(&log_path, &mut log);
            panic!("mutator thread {} panicked (log: {})", i, log_hint);
        });
    }

    // Final render after all mutations complete
    let buffer =
        render_dashboard_buffer_with_cache(&mut vm, 80, 24, &theme, &mut cache);
    assert_buffer_invariants(&buffer, "concurrent_render final");

    // Verify all task cards are still accessible (no poisoned mutexes)
    for (i, card) in vm.task_cards.iter().enumerate() {
        let locked = card
            .lock()
            .unwrap_or_else(|_| panic!("task card {} mutex poisoned", i));
        assert_eq!(
            locked.id,
            format!("task-{:04}", i),
            "task card {} has unexpected id",
            i
        );
    }
}
