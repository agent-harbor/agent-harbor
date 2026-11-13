// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase S.8 verification: `tui_scheduled_tasks_view_pause_resume_trigger`.
//!
//! Drives the TUI Scheduled Tasks view through its public action API
//! (`key_to_action` + `dispatch_action`) and asserts:
//!
//!   * `p` -> pause(highlighted_id)
//!   * `r` -> resume(highlighted_id)
//!   * `t` -> trigger(highlighted_id)
//!   * `d` -> delete(highlighted_id)
//!
//! The view dispatches actions through the [`ScheduledTasksApi`]
//! trait; the test wires a [`MockScheduledTasksApi`] that captures
//! every call so a single test can verify the entire key-to-REST map.

mod common;

use ah_tui::scheduled_tasks::{
    ScheduledTaskAction, ScheduledTaskRow, ScheduledTasksApi, dispatch_action, key_to_action,
    render_list, stubs::MockScheduledTasksApi,
};
use ah_tui::view_model::ModalState;
use ratatui::{buffer::Buffer, layout::Rect};
use std::sync::Arc;

fn rows() -> Vec<ScheduledTaskRow> {
    vec![
        ScheduledTaskRow {
            id: "stk-hourly".to_string(),
            name: "hourly-marketing".to_string(),
            status: "Enabled".to_string(),
            next_fire_at: Some("2026-06-11T01:00:00Z".to_string()),
            last_fire_at: Some("2026-06-11T00:00:00Z".to_string()),
            last_run_state: Some("Succeeded".to_string()),
            managed_by: None,
        },
        ScheduledTaskRow {
            id: "stk-nightly".to_string(),
            name: "nightly-vacuum".to_string(),
            status: "Paused".to_string(),
            next_fire_at: None,
            last_fire_at: Some("2026-06-10T02:00:00Z".to_string()),
            last_run_state: Some("Succeeded".to_string()),
            managed_by: None,
        },
    ]
}

fn dump_buffer(buf: &Buffer) -> String {
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

#[tokio::test]
async fn tui_scheduled_tasks_view_pause_resume_trigger() {
    let mock = Arc::new(MockScheduledTasksApi::new(rows()));
    let api: Arc<dyn ScheduledTasksApi> = mock.clone();
    let snapshot = mock.list().await.expect("list");
    assert_eq!(snapshot.len(), 2);

    let highlighted = &snapshot[0];

    // p -> pause
    let action = key_to_action('p', Some(highlighted));
    assert_eq!(
        action,
        ScheduledTaskAction::Pause(highlighted.id.clone()),
        "p must map to Pause"
    );
    let refresh = dispatch_action(&api, &action).await.unwrap();
    assert!(refresh, "pause must request a refresh");
    assert_eq!(mock.paused_snapshot(), vec![highlighted.id.clone()]);

    // r -> resume
    let action = key_to_action('r', Some(highlighted));
    assert_eq!(
        action,
        ScheduledTaskAction::Resume(highlighted.id.clone()),
        "r must map to Resume"
    );
    dispatch_action(&api, &action).await.unwrap();
    assert_eq!(mock.resumed_snapshot(), vec![highlighted.id.clone()]);

    // t -> trigger
    let action = key_to_action('t', Some(highlighted));
    assert_eq!(
        action,
        ScheduledTaskAction::Trigger(highlighted.id.clone()),
        "t must map to Trigger"
    );
    dispatch_action(&api, &action).await.unwrap();
    assert_eq!(mock.triggered_snapshot(), vec![highlighted.id.clone()]);

    // d -> delete (in production this requires modal confirmation; the
    // map keeps the action raise + dispatch separate so the modal can
    // intercept).  We verify here that the dispatch path itself works
    // end-to-end.
    let action = key_to_action('d', Some(highlighted));
    assert_eq!(
        action,
        ScheduledTaskAction::Delete(highlighted.id.clone()),
        "d must map to Delete"
    );
    dispatch_action(&api, &action).await.unwrap();
    assert_eq!(mock.deleted_snapshot(), vec![highlighted.id.clone()]);

    // After every dispatch the second-row row (nightly-vacuum) is now
    // the head of the list; rendering it must still produce a buffer
    // that mentions both rows + the status badge.
    let now = mock.list().await.unwrap();
    let area = Rect::new(0, 0, 120, 6);
    let mut buf = Buffer::empty(area);
    render_list(&now, 0, area, &mut buf);
    let dump = dump_buffer(&buf);
    assert!(
        dump.contains("nightly-vacuum"),
        "remaining row must render\n{dump}"
    );
    assert!(
        dump.contains("Paused"),
        "Paused status badge must render\n{dump}"
    );
}

// =====================================================================
// Wave D: dashboard menu adoption coverage
// =====================================================================
//
// The view module above ships in isolation; Wave D wires it into the
// main dashboard's `ModalState` dispatch.  The tests below exercise
// the public API the dashboard offers for opening / refreshing the
// view + routing keys to the existing
// [`crate::scheduled_tasks::dispatch_action`] flow.

#[test]
fn dashboard_menu_includes_scheduled_tasks() {
    let mut vm = common::build_view_model();
    // No modal active on a freshly-built ViewModel.
    assert_eq!(vm.modal_state, ModalState::None);

    // Open the Scheduled Tasks view with two seeded rows.
    vm.open_scheduled_tasks(rows());

    // Modal state flipped + the public accessors expose the row list.
    assert_eq!(vm.modal_state, ModalState::ScheduledTasks);
    assert_eq!(vm.scheduled_tasks_row_count(), Some(2));
    let first = vm.scheduled_tasks_selected_row().expect("selected row");
    assert_eq!(first.id, "stk-hourly");

    // The footer-shortcut catalog must include the dismiss-overlay
    // action so operators can leave the view.  Other modal states
    // share the same Escape mapping; we assert the Scheduled Tasks
    // route does not regress.
    let dismiss_present = vm.footer.shortcuts.iter().any(|s| {
        matches!(
            s.operation,
            ah_tui::settings::KeyboardOperation::DismissOverlay
        )
    });
    assert!(
        dismiss_present,
        "ScheduledTasks footer must include DismissOverlay\nfooter={:?}",
        vm.footer.shortcuts
    );
}

#[test]
fn dashboard_scheduled_tasks_key_dispatch_routes_to_action_enum() {
    let mut vm = common::build_view_model();
    vm.open_scheduled_tasks(rows());
    // The highlighted row id is the first one in the snapshot.
    let highlighted_id = vm.scheduled_tasks_selected_row().expect("selected row").id.clone();

    // p -> Pause(highlighted_id) — the dashboard adoption reuses
    // the existing `key_to_action` mapper.
    assert_eq!(
        vm.scheduled_tasks_key_to_action('p'),
        Some(ScheduledTaskAction::Pause(highlighted_id.clone()))
    );
    assert_eq!(
        vm.scheduled_tasks_key_to_action('r'),
        Some(ScheduledTaskAction::Resume(highlighted_id.clone()))
    );
    assert_eq!(
        vm.scheduled_tasks_key_to_action('t'),
        Some(ScheduledTaskAction::Trigger(highlighted_id.clone()))
    );
    assert_eq!(
        vm.scheduled_tasks_key_to_action('d'),
        Some(ScheduledTaskAction::Delete(highlighted_id))
    );

    // Outside the ScheduledTasks modal the key dispatcher returns
    // None so global handlers still see those keys.
    vm.modal_state = ModalState::None;
    assert_eq!(vm.scheduled_tasks_key_to_action('p'), None);
}

#[test]
fn dashboard_scheduled_tasks_select_delta_moves_cursor() {
    let mut vm = common::build_view_model();
    vm.open_scheduled_tasks(rows());
    assert_eq!(vm.scheduled_tasks_selected_row().unwrap().id, "stk-hourly");

    vm.scheduled_tasks_select_delta(1);
    assert_eq!(vm.scheduled_tasks_selected_row().unwrap().id, "stk-nightly");

    // Wrap around back to the head.
    vm.scheduled_tasks_select_delta(1);
    assert_eq!(vm.scheduled_tasks_selected_row().unwrap().id, "stk-hourly");

    // Backwards from the head wraps to the tail.
    vm.scheduled_tasks_select_delta(-1);
    assert_eq!(vm.scheduled_tasks_selected_row().unwrap().id, "stk-nightly");
}

#[test]
fn dashboard_set_scheduled_tasks_rows_preserves_selection_when_possible() {
    let mut vm = common::build_view_model();
    vm.open_scheduled_tasks(rows());
    vm.scheduled_tasks_select_delta(1); // select stk-nightly

    // Refresh with a new snapshot that still contains stk-nightly.
    let mut new_rows = rows();
    new_rows.reverse(); // index 0 is now stk-nightly
    vm.set_scheduled_tasks_rows(new_rows);

    // Selection cursor moved to track the id, not the index.
    assert_eq!(vm.scheduled_tasks_selected_row().unwrap().id, "stk-nightly");

    // Now drop that row from the snapshot — selection falls back to 0.
    let trimmed = vec![ScheduledTaskRow {
        id: "stk-other".to_string(),
        name: "other".to_string(),
        status: "Enabled".to_string(),
        next_fire_at: None,
        last_fire_at: None,
        last_run_state: None,
        managed_by: None,
    }];
    vm.set_scheduled_tasks_rows(trimmed);
    assert_eq!(vm.scheduled_tasks_selected_row().unwrap().id, "stk-other");
}

/// Enabled-Practices EP5: a practice-owned row renders as managed by its
/// practice, and a refused action (the server refusing to delete an owned
/// task) is kept as the view's notice until an action succeeds; reopening
/// the view clears it. The refusal text is what the REST-backed API answers
/// (`RestScheduledTasksApi`, exercised against a real server by
/// `e2e_practices_schedule_owned_edit_refusals`).
#[test]
fn tui_scheduled_tasks_view_relays_a_refusal_and_marks_managed_rows() {
    let mut managed = rows();
    managed[0].managed_by = Some("Fixture practice".to_string());
    let area = Rect::new(0, 0, 140, 6);
    let mut buf = Buffer::empty(area);
    render_list(&managed, 0, area, &mut buf);
    let dump = dump_buffer(&buf);
    assert!(
        dump.contains("managed by practice Fixture practice"),
        "{dump}"
    );
    assert!(
        !dump
            .lines()
            .filter(|l| l.contains("nightly-vacuum"))
            .any(|l| l.contains("managed")),
        "a manual row is not marked: {dump}"
    );

    let mut vm = common::build_view_model();
    vm.open_scheduled_tasks(managed);
    let refusal = "this scheduled task is managed by practice Fixture practice (Extension \
                   'fixture-practice', part 'digest'): it cannot be deleted";
    assert!(!vm.record_scheduled_task_outcome(Err(refusal.to_string())));
    assert_eq!(vm.scheduled_tasks_notice.as_deref(), Some(refusal));
    assert!(
        vm.record_scheduled_task_outcome(Ok(true)),
        "a success asks for a refresh"
    );
    assert_eq!(
        vm.scheduled_tasks_notice, None,
        "a success clears the notice"
    );
    vm.record_scheduled_task_outcome(Err(refusal.to_string()));
    vm.open_scheduled_tasks(rows());
    assert_eq!(
        vm.scheduled_tasks_notice, None,
        "reopening the view clears the notice"
    );

    let area = Rect::new(0, 0, 140, 5);
    let mut buf = Buffer::empty(area);
    ah_tui::scheduled_tasks::render_footer(Some(refusal), area, &mut buf);
    let dump = dump_buffer(&buf);
    assert!(
        dump.contains("refused") && dump.contains("fixture-practice"),
        "{dump}"
    );
}
