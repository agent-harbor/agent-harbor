// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase S.8: TUI Scheduled Tasks view.
//!
//! Self-contained Ratatui view module mirroring the existing
//! `sessions.rs` / `dashboard_view.rs` pattern.  Operators reach it
//! from the main menu; the view lists configured scheduled tasks
//! with status, next-fire, last-run summary and dispatches
//! pause / resume / trigger / delete actions through an injected
//! [`ScheduledTasksApi`] trait so production wiring and tests share
//! the same handler.
//!
//! See `specs/Public/TUI-PRD.md` §"Scheduled Tasks" for the spec.

use async_trait::async_trait;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Widget},
};
use std::sync::Arc;

// ---------------------------------------------------------------------
// API trait
// ---------------------------------------------------------------------

/// Abstraction over the REST surface the view drives.  Production
/// callers wire this against `RestClient`; tests use the
/// [`stubs::MockScheduledTasksApi`] below.
#[async_trait]
pub trait ScheduledTasksApi: Send + Sync + 'static {
    async fn list(&self) -> Result<Vec<ScheduledTaskRow>, String>;
    async fn pause(&self, id: &str) -> Result<(), String>;
    async fn resume(&self, id: &str) -> Result<(), String>;
    async fn trigger(&self, id: &str) -> Result<(), String>;
    async fn delete(&self, id: &str) -> Result<(), String>;
    async fn list_runs(&self, id: &str) -> Result<Vec<ScheduledTaskRunRow>, String>;
}

/// Display-shaped projection of a single scheduled task row.  Holds
/// only the columns the view renders so production wiring can map a
/// richer payload without touching the view code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub next_fire_at: Option<String>,
    pub last_fire_at: Option<String>,
    pub last_run_state: Option<String>,
}

/// Display-shaped projection of a single run row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskRunRow {
    pub id: String,
    pub fire_at: String,
    pub state: String,
    pub failure_reason: Option<String>,
}

// ---------------------------------------------------------------------
// Actions + key dispatch
// ---------------------------------------------------------------------

/// One operator-initiated action raised by the view's key handler.
///
/// Kept in a dedicated enum so the integration tests can assert which
/// action a key sequence maps to without mocking the REST API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduledTaskAction {
    /// `p` — pause the currently highlighted task.
    Pause(String),
    /// `r` — resume the currently highlighted task.
    Resume(String),
    /// `t` — fire the currently highlighted task immediately.
    Trigger(String),
    /// `d` — soft-delete the currently highlighted task.  The view
    /// raises this only after the operator confirms in the modal.
    Delete(String),
    /// Enter — expand the currently highlighted task into the runs
    /// sub-view.
    OpenRuns(String),
    /// `j` / `Down` -- move selection down one row.
    SelectNext,
    /// `k` / `Up` -- move selection up one row.
    SelectPrev,
    /// Refresh the list (no implicit row-state change).
    Refresh,
    /// No action (key was not recognized).
    None,
}

/// Map a single key press onto a [`ScheduledTaskAction`] given the
/// currently selected row.  Returns [`ScheduledTaskAction::None`] for
/// unrecognized keys.  The view layer never blocks on this call.
pub fn key_to_action(key: char, selected: Option<&ScheduledTaskRow>) -> ScheduledTaskAction {
    let Some(row) = selected else {
        return match key {
            'j' => ScheduledTaskAction::SelectNext,
            'k' => ScheduledTaskAction::SelectPrev,
            'R' => ScheduledTaskAction::Refresh,
            _ => ScheduledTaskAction::None,
        };
    };
    match key {
        'p' => ScheduledTaskAction::Pause(row.id.clone()),
        'r' => ScheduledTaskAction::Resume(row.id.clone()),
        't' => ScheduledTaskAction::Trigger(row.id.clone()),
        'd' => ScheduledTaskAction::Delete(row.id.clone()),
        '\n' => ScheduledTaskAction::OpenRuns(row.id.clone()),
        'j' => ScheduledTaskAction::SelectNext,
        'k' => ScheduledTaskAction::SelectPrev,
        'R' => ScheduledTaskAction::Refresh,
        _ => ScheduledTaskAction::None,
    }
}

/// Dispatch an action through the [`ScheduledTasksApi`] trait.  The
/// view raises the action; the dashboard / app layer calls this to
/// effect the REST round-trip.  Returns `Ok(true)` when the task list
/// should be refreshed after the action completes.
pub async fn dispatch_action(
    api: &Arc<dyn ScheduledTasksApi>,
    action: &ScheduledTaskAction,
) -> Result<bool, String> {
    match action {
        ScheduledTaskAction::Pause(id) => {
            api.pause(id).await?;
            Ok(true)
        }
        ScheduledTaskAction::Resume(id) => {
            api.resume(id).await?;
            Ok(true)
        }
        ScheduledTaskAction::Trigger(id) => {
            api.trigger(id).await?;
            Ok(true)
        }
        ScheduledTaskAction::Delete(id) => {
            api.delete(id).await?;
            Ok(true)
        }
        ScheduledTaskAction::Refresh => Ok(true),
        ScheduledTaskAction::OpenRuns(_)
        | ScheduledTaskAction::SelectNext
        | ScheduledTaskAction::SelectPrev
        | ScheduledTaskAction::None => Ok(false),
    }
}

// ---------------------------------------------------------------------
// Render
// ---------------------------------------------------------------------

/// Render the Scheduled Tasks list view into `area` of `buffer`.
///
/// Pure function: no async, no I/O, no clock reads.  Production code
/// feeds the most recent `Vec<ScheduledTaskRow>` snapshot it has; the
/// view only owns the selection cursor.
pub fn render_list(rows: &[ScheduledTaskRow], selected: usize, area: Rect, buffer: &mut Buffer) {
    let items: Vec<ListItem<'_>> = rows
        .iter()
        .map(|row| {
            let status_color = match row.status.as_str() {
                "Enabled" => Color::Green,
                "Paused" => Color::Yellow,
                "Disabled" => Color::DarkGray,
                _ => Color::White,
            };
            let next = row.next_fire_at.as_deref().unwrap_or("—");
            let last = row.last_fire_at.as_deref().unwrap_or("—");
            let last_state = row.last_run_state.as_deref().unwrap_or("—");
            let line = Line::from(vec![
                Span::styled(
                    format!("{:<24}", row.name),
                    Style::default().fg(Color::White),
                ),
                Span::raw(" "),
                Span::styled(
                    format!("{:<8}", row.status),
                    Style::default().fg(status_color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(" next: "),
                Span::styled(next.to_string(), Style::default().fg(Color::Cyan)),
                Span::raw(" last: "),
                Span::styled(last.to_string(), Style::default().fg(Color::Magenta)),
                Span::raw(" "),
                Span::styled(last_state.to_string(), Style::default().fg(Color::Gray)),
            ]);
            ListItem::new(line)
        })
        .collect();
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title("Scheduled Tasks"))
        .highlight_style(
            Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    let mut state = ListState::default();
    if !rows.is_empty() {
        state.select(Some(selected.min(rows.len() - 1)));
    }
    ratatui::widgets::StatefulWidget::render(list, area, buffer, &mut state);
}

/// Render the keyboard-shortcut help footer.
pub fn render_help(area: Rect, buffer: &mut Buffer) {
    let text = "p: pause   r: resume   t: trigger   d: delete   Enter: runs   R: refresh   q: back";
    let p = Paragraph::new(text).block(Block::default().borders(Borders::ALL).title("keys"));
    Widget::render(p, area, buffer);
}

// ---------------------------------------------------------------------
// Stubs (test-only, but pub for cross-crate test consumers).
// ---------------------------------------------------------------------

/// In-memory [`ScheduledTasksApi`] for tests.  Records each call into
/// a public `Arc<Mutex<Vec<_>>>` so assertions can inspect the
/// dispatch history.
pub mod stubs {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct MockScheduledTasksApi {
        pub rows: Mutex<Vec<ScheduledTaskRow>>,
        pub paused: Mutex<Vec<String>>,
        pub resumed: Mutex<Vec<String>>,
        pub triggered: Mutex<Vec<String>>,
        pub deleted: Mutex<Vec<String>>,
        pub runs: Mutex<std::collections::HashMap<String, Vec<ScheduledTaskRunRow>>>,
    }

    impl MockScheduledTasksApi {
        pub fn new(rows: Vec<ScheduledTaskRow>) -> Self {
            Self {
                rows: Mutex::new(rows),
                paused: Mutex::new(Vec::new()),
                resumed: Mutex::new(Vec::new()),
                triggered: Mutex::new(Vec::new()),
                deleted: Mutex::new(Vec::new()),
                runs: Mutex::new(std::collections::HashMap::new()),
            }
        }

        pub fn paused_snapshot(&self) -> Vec<String> {
            self.paused.lock().expect("mu").clone()
        }
        pub fn resumed_snapshot(&self) -> Vec<String> {
            self.resumed.lock().expect("mu").clone()
        }
        pub fn triggered_snapshot(&self) -> Vec<String> {
            self.triggered.lock().expect("mu").clone()
        }
        pub fn deleted_snapshot(&self) -> Vec<String> {
            self.deleted.lock().expect("mu").clone()
        }
    }

    #[async_trait]
    impl ScheduledTasksApi for MockScheduledTasksApi {
        async fn list(&self) -> Result<Vec<ScheduledTaskRow>, String> {
            Ok(self.rows.lock().expect("mu").clone())
        }
        async fn pause(&self, id: &str) -> Result<(), String> {
            self.paused.lock().expect("mu").push(id.to_string());
            // Mirror the production server's idempotent state flip.
            if let Some(r) = self.rows.lock().expect("mu").iter_mut().find(|r| r.id == id) {
                r.status = "Paused".to_string();
            }
            Ok(())
        }
        async fn resume(&self, id: &str) -> Result<(), String> {
            self.resumed.lock().expect("mu").push(id.to_string());
            if let Some(r) = self.rows.lock().expect("mu").iter_mut().find(|r| r.id == id) {
                r.status = "Enabled".to_string();
            }
            Ok(())
        }
        async fn trigger(&self, id: &str) -> Result<(), String> {
            self.triggered.lock().expect("mu").push(id.to_string());
            Ok(())
        }
        async fn delete(&self, id: &str) -> Result<(), String> {
            self.deleted.lock().expect("mu").push(id.to_string());
            self.rows.lock().expect("mu").retain(|r| r.id != id);
            Ok(())
        }
        async fn list_runs(&self, id: &str) -> Result<Vec<ScheduledTaskRunRow>, String> {
            Ok(self.runs.lock().expect("mu").get(id).cloned().unwrap_or_default())
        }
    }
}

// ---------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, status: &str) -> ScheduledTaskRow {
        ScheduledTaskRow {
            id: format!("stk-{name}"),
            name: name.to_string(),
            status: status.to_string(),
            next_fire_at: Some("2026-06-11T01:00:00Z".to_string()),
            last_fire_at: Some("2026-06-11T00:00:00Z".to_string()),
            last_run_state: Some("Succeeded".to_string()),
        }
    }

    #[test]
    fn key_to_action_maps_known_keys() {
        let r = row("hourly", "Enabled");
        assert_eq!(
            key_to_action('p', Some(&r)),
            ScheduledTaskAction::Pause(r.id.clone())
        );
        assert_eq!(
            key_to_action('r', Some(&r)),
            ScheduledTaskAction::Resume(r.id.clone())
        );
        assert_eq!(
            key_to_action('t', Some(&r)),
            ScheduledTaskAction::Trigger(r.id.clone())
        );
        assert_eq!(
            key_to_action('d', Some(&r)),
            ScheduledTaskAction::Delete(r.id.clone())
        );
        assert_eq!(
            key_to_action('\n', Some(&r)),
            ScheduledTaskAction::OpenRuns(r.id.clone())
        );
        assert_eq!(
            key_to_action('j', Some(&r)),
            ScheduledTaskAction::SelectNext
        );
        assert_eq!(
            key_to_action('k', Some(&r)),
            ScheduledTaskAction::SelectPrev
        );
        assert_eq!(key_to_action('R', Some(&r)), ScheduledTaskAction::Refresh);
        assert_eq!(key_to_action('?', Some(&r)), ScheduledTaskAction::None);
    }

    #[test]
    fn key_to_action_handles_no_selection() {
        assert_eq!(key_to_action('j', None), ScheduledTaskAction::SelectNext);
        assert_eq!(key_to_action('p', None), ScheduledTaskAction::None);
    }

    #[tokio::test]
    async fn dispatch_pause_resume_trigger_calls_api() {
        let mock = Arc::new(stubs::MockScheduledTasksApi::new(vec![row(
            "hourly", "Enabled",
        )]));
        let api: Arc<dyn ScheduledTasksApi> = mock.clone();
        let row = row("hourly", "Enabled");

        // p -> pause
        let action = key_to_action('p', Some(&row));
        let refresh = dispatch_action(&api, &action).await.unwrap();
        assert!(refresh, "pause should ask for refresh");
        assert_eq!(mock.paused_snapshot(), vec![row.id.clone()]);

        // r -> resume
        let action = key_to_action('r', Some(&row));
        let refresh = dispatch_action(&api, &action).await.unwrap();
        assert!(refresh);
        assert_eq!(mock.resumed_snapshot(), vec![row.id.clone()]);

        // t -> trigger
        let action = key_to_action('t', Some(&row));
        let refresh = dispatch_action(&api, &action).await.unwrap();
        assert!(refresh);
        assert_eq!(mock.triggered_snapshot(), vec![row.id.clone()]);

        // d -> delete
        let action = key_to_action('d', Some(&row));
        let refresh = dispatch_action(&api, &action).await.unwrap();
        assert!(refresh);
        assert_eq!(mock.deleted_snapshot(), vec![row.id.clone()]);
    }

    #[tokio::test]
    async fn dispatch_select_keys_do_not_call_api() {
        let mock = Arc::new(stubs::MockScheduledTasksApi::new(vec![row(
            "hourly", "Enabled",
        )]));
        let api: Arc<dyn ScheduledTasksApi> = mock.clone();
        let action = ScheduledTaskAction::SelectNext;
        let refresh = dispatch_action(&api, &action).await.unwrap();
        assert!(!refresh, "select keys must not trigger a refresh");
        assert!(mock.paused_snapshot().is_empty());
    }

    #[test]
    fn render_list_produces_expected_first_row() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let rows = vec![row("hourly", "Enabled"), row("nightly", "Paused")];
        let area = Rect::new(0, 0, 120, 6);
        let mut buf = Buffer::empty(area);
        render_list(&rows, 0, area, &mut buf);
        // The "Scheduled Tasks" title and the row name "hourly" must
        // appear somewhere in the buffer.
        let dump = render_buffer_to_string(&buf);
        assert!(dump.contains("Scheduled Tasks"), "title missing\n{dump}");
        assert!(dump.contains("hourly"), "row name missing\n{dump}");
        assert!(dump.contains("Enabled"), "status missing\n{dump}");
    }

    fn render_buffer_to_string(buf: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn render_help_includes_shortcut_letters() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let area = Rect::new(0, 0, 120, 3);
        let mut buf = Buffer::empty(area);
        render_help(area, &mut buf);
        let dump = render_buffer_to_string(&buf);
        assert!(dump.contains("pause"));
        assert!(dump.contains("resume"));
        assert!(dump.contains("trigger"));
        assert!(dump.contains("delete"));
    }
}
