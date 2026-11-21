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
//! See `specs/TUI-PRD.md` §"Scheduled Tasks" for the spec.

use ah_domain_types::scheduled_task::ScheduledTask;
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScheduledTaskRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub next_fire_at: Option<String>,
    pub last_fire_at: Option<String>,
    pub last_run_state: Option<String>,
    /// For a practice-owned task, the practice that manages it (its
    /// Extension's title, else its name): the view shows the row as
    /// "managed by practice <name>" (`specs/Enabled-Practices.md`
    /// § "Practice-owned server resources"). `None` for a manual task.
    pub managed_by: Option<String>,
}

impl ScheduledTaskRow {
    /// The row of `task`, as the REST surface returns it.
    pub fn from_task(task: &ScheduledTask) -> Self {
        Self {
            id: task.id.clone(),
            name: task.name.clone(),
            status: if task.retired_at.is_some() {
                "Retired".to_string()
            } else {
                task.status.as_db_str().to_string()
            },
            next_fire_at: task.next_fire_at.map(|at| at.to_rfc3339()),
            last_fire_at: task.last_fire_at.map(|at| at.to_rfc3339()),
            last_run_state: task.last_run_state.map(|state| state.as_db_str().to_string()),
            managed_by: task.owner.as_ref().map(|owner| owner.display_name().to_string()),
        }
    }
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
            // A practice-owned task's reserved name is long
            // (`practice:<extension>/schedule/<part>@<scope>`); the practice
            // that manages it is the part an operator needs, so it comes
            // right after the (truncated) name, before the timestamps.
            let mut spans = vec![
                Span::styled(
                    format!("{:<24}", truncated(&row.name, 40)),
                    Style::default().fg(Color::White),
                ),
                Span::raw(" "),
                Span::styled(
                    format!("{:<8}", row.status),
                    Style::default().fg(status_color).add_modifier(Modifier::BOLD),
                ),
            ];
            if let Some(practice) = &row.managed_by {
                spans.push(Span::styled(
                    format!(" managed by practice {practice}"),
                    Style::default().fg(Color::LightBlue),
                ));
            }
            spans.extend([
                Span::raw(" next: "),
                Span::styled(next.to_string(), Style::default().fg(Color::Cyan)),
                Span::raw(" last: "),
                Span::styled(last.to_string(), Style::default().fg(Color::Magenta)),
                Span::raw(" "),
                Span::styled(last_state.to_string(), Style::default().fg(Color::Gray)),
            ]);
            let line = Line::from(spans);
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

/// `text` cut to at most `max` characters, ending in `…` when cut.
fn truncated(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Render the keyboard-shortcut help footer.
pub fn render_help(area: Rect, buffer: &mut Buffer) {
    render_footer(None, area, buffer);
}

/// Render the footer: the outcome of the last action when it was refused
/// (`notice`, such as the server's refusal to delete a practice-owned task,
/// which names the Extension and the option to change instead), else the
/// keyboard-shortcut help.
pub fn render_footer(notice: Option<&str>, area: Rect, buffer: &mut Buffer) {
    let p = match notice {
        Some(notice) => Paragraph::new(notice.to_string())
            .style(Style::default().fg(Color::Yellow))
            .wrap(ratatui::widgets::Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title("refused")),
        None => Paragraph::new(
            "p: pause   r: resume   t: trigger   d: delete   Enter: runs   R: refresh   q: back",
        )
        .block(Block::default().borders(Borders::ALL).title("keys")),
    };
    Widget::render(p, area, buffer);
}

// ---------------------------------------------------------------------
// The REST-backed API
// ---------------------------------------------------------------------

/// [`ScheduledTasksApi`] over a server's `/api/v1/scheduled-tasks` REST
/// surface. A refused request answers the server's own explanation (its
/// `detail`), so the view relays, for example, why a practice-owned task
/// cannot be deleted.
pub struct RestScheduledTasksApi {
    http: reqwest::Client,
    base_url: String,
    bearer_token: Option<String>,
}

impl RestScheduledTasksApi {
    /// An API on the server at `base_url` (`http://host:port`), sending
    /// `bearer_token` when given.
    pub fn new(base_url: impl Into<String>, bearer_token: Option<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        Self {
            // Trusts the CA the server's catalog entry names (`ca_cert_file`).
            http: ah_rest_client::trust::client_builder(&base_url)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            base_url,
            bearer_token,
        }
    }

    async fn send(&self, method: reqwest::Method, path: &str) -> Result<serde_json::Value, String> {
        let url = format!("{}/api/v1/scheduled-tasks{path}", self.base_url);
        let mut request = self.http.request(method.clone(), &url);
        if method == reqwest::Method::POST {
            request = request.json(&serde_json::json!({}));
        }
        if let Some(token) = &self.bearer_token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|error| format!("{method} {url}: {error}"))?;
        let status = response.status();
        let text = response.text().await.map_err(|error| format!("{method} {url}: {error}"))?;
        if !status.is_success() {
            return Err(refusal_text(status, &text));
        }
        if text.trim().is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_str(&text).map_err(|error| format!("{method} {url}: {error}"))
    }
}

/// The sentence a refused request shows: the server's `detail` when its body
/// carries one, else the status and the body.
fn refusal_text(status: reqwest::StatusCode, body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("detail").and_then(|d| d.as_str()).map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {status}: {body}"))
}

#[async_trait]
impl ScheduledTasksApi for RestScheduledTasksApi {
    async fn list(&self) -> Result<Vec<ScheduledTaskRow>, String> {
        let body = self.send(reqwest::Method::GET, "").await?;
        let tasks: Vec<ScheduledTask> =
            serde_json::from_value(body.get("items").cloned().unwrap_or_default())
                .map_err(|error| format!("the scheduled-task list: {error}"))?;
        Ok(tasks.iter().map(ScheduledTaskRow::from_task).collect())
    }
    async fn pause(&self, id: &str) -> Result<(), String> {
        self.send(reqwest::Method::POST, &format!("/{id}/pause")).await.map(drop)
    }
    async fn resume(&self, id: &str) -> Result<(), String> {
        self.send(reqwest::Method::POST, &format!("/{id}/resume")).await.map(drop)
    }
    async fn trigger(&self, id: &str) -> Result<(), String> {
        self.send(reqwest::Method::POST, &format!("/{id}/trigger")).await.map(drop)
    }
    async fn delete(&self, id: &str) -> Result<(), String> {
        self.send(reqwest::Method::DELETE, &format!("/{id}")).await.map(drop)
    }
    async fn list_runs(&self, id: &str) -> Result<Vec<ScheduledTaskRunRow>, String> {
        let body = self.send(reqwest::Method::GET, &format!("/{id}/runs")).await?;
        let runs = body
            .get("items")
            .and_then(|items| items.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(runs
            .iter()
            .map(|run| ScheduledTaskRunRow {
                id: run["id"].as_str().unwrap_or_default().to_string(),
                fire_at: run["fire_at"].as_str().unwrap_or_default().to_string(),
                state: run["state"].as_str().unwrap_or_default().to_string(),
                failure_reason: run["failure_reason"].as_str().map(str::to_string),
            })
            .collect())
    }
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
            managed_by: None,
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
