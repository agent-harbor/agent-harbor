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

use ah_tui::scheduled_tasks::{
    ScheduledTaskAction, ScheduledTaskRow, ScheduledTasksApi, dispatch_action, key_to_action,
    render_list, stubs::MockScheduledTasksApi,
};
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
        },
        ScheduledTaskRow {
            id: "stk-nightly".to_string(),
            name: "nightly-vacuum".to_string(),
            status: "Paused".to_string(),
            next_fire_at: None,
            last_fire_at: Some("2026-06-10T02:00:00Z".to_string()),
            last_run_state: Some("Succeeded".to_string()),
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
