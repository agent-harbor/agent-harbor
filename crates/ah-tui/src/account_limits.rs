// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The TUI account-limits page (milestone AL35 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § AL-AREQ4).
//!
//! A self-contained Ratatui view, by the `scheduled_tasks` pattern: an
//! injected [`AccountLimitsApi`] for the data, display-shaped row
//! projections, a key-to-action map the tests drive without a terminal, and
//! pure render functions.
//!
//! **Where the hub comes in.** [`AccountLimitsApi`] is the seam. Production
//! wires it to the local daemon's REST API today
//! (`GET /api/v1/account-limits`, the same list `ah account-limits` and the
//! WebUI read). Milestone AL33 makes the fleet hub the source a client pulls
//! the merged view from — every reporting device's readings rather than this
//! machine's — and it replaces the implementation behind this trait. Nothing
//! in this module names a transport, a URL or a daemon, so the page moves to
//! hub-pull without a line changing here.
//!
//! **One reading of the wire shapes.** [`rows_of`] is the only place that
//! reads [`AccountLimitsList`], and it is pure: a list in, display rows out,
//! no clock of its own (the caller passes `now_ms`, as the REST list states
//! it). The row's columns are the CLI table's, so the two surfaces say the
//! same thing about the same account; the CLI's own renderer stays where it
//! is until AL34's follow-up factors it out, rather than being refactored
//! from under a verb the operator uses daily.

use async_trait::async_trait;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Widget},
};

use ah_rest_api_contract::{AccountLimitWindow, AccountLimits, AccountLimitsList};

// ---------------------------------------------------------------------
// API trait: the hub seam
// ---------------------------------------------------------------------

/// The reading the page drives. Production wires this to the daemon's REST
/// API; AL33 replaces it with the fleet hub; tests use
/// [`stubs::MockAccountLimitsApi`].
///
/// One call, because the page shows one thing. A refresh is the same call
/// again, which is what `R` does.
#[async_trait]
pub trait AccountLimitsApi: Send + Sync + 'static {
    /// The account-limits list, as `GET /api/v1/account-limits` serves it.
    async fn list(&self) -> Result<AccountLimitsList, String>;
}

// ---------------------------------------------------------------------
// Display-shaped projections
// ---------------------------------------------------------------------

/// One meter of a row: a window's used share, ready to draw.
///
/// `percent` is `None` when the provider stated a window but no share —
/// MiniMax's Token Plan states its total and reset but not how much is
/// spent (AL-AREQ9), and reporting that as 0 % would be a reading nobody
/// made.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterCell {
    /// The used share, 0-100, when the provider stated one.
    pub percent: Option<f64>,
    /// The window's status (`ok`, `warning`, `limited`, `unknown`).
    pub status: String,
}

impl MeterCell {
    /// The cell's text: `40%`, or `—` for a window with no stated share.
    pub fn label(&self) -> String {
        match self.percent {
            Some(percent) => format!("{}%", percent.round() as i64),
            None => "—".to_string(),
        }
    }

    /// The colour the share is drawn in: the provider's status first, so a
    /// provider that says "limited" is red whatever its percentage reads.
    pub fn color(&self) -> Color {
        match self.status.as_str() {
            "limited" => Color::Red,
            "warning" => Color::Yellow,
            "ok" => Color::Green,
            _ => Color::DarkGray,
        }
    }
}

/// One account's row, holding only what the page draws.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountLimitRow {
    /// `<agent>:<name>`, the id the CLI's ACCOUNT argument takes.
    pub account_id: String,
    /// The account's name on its own.
    pub name: String,
    /// The limit provider's stored spelling (`anthropic`, `kimi-code`, …).
    pub provider: String,
    /// The plan as the provider states it, when it states one.
    pub plan: Option<String>,
    /// The account-wide five-hour window.
    pub five_hour: Option<MeterCell>,
    /// The account-wide weekly window.
    pub weekly: Option<MeterCell>,
    /// How many further windows the account has (per-model and the rest).
    pub other_windows: usize,
    /// `Available now`, `Available in 22m`, `Unknown (signed out)`.
    pub availability: String,
    /// Why no limits are shown, when that is the state: the provider
    /// publishes none, or none has been read yet. `None` when the row has
    /// readings.
    pub no_limits: Option<&'static str>,
}

/// What the page shows: the rows and the line above them.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountLimitsView {
    /// One row per account, in the order the list served them.
    pub rows: Vec<AccountLimitRow>,
    /// Where the readings came from and how fresh they are — the REST
    /// list's `sync_status`, rendered as the CLI's note. AL33 makes this
    /// say "the fleet" rather than "this device".
    pub source_note: String,
}

/// The account-wide window of `kind` (scope empty), when the account has one.
fn account_wide<'a>(account: &'a AccountLimits, kind: &str) -> Option<&'a AccountLimitWindow> {
    account
        .windows
        .iter()
        .find(|window| window.window_kind == kind && window.scope.is_empty())
}

fn meter(window: &AccountLimitWindow) -> MeterCell {
    MeterCell {
        percent: window.used_percent,
        status: window.status.clone(),
    }
}

/// Why an account shows no limits, when that is the state.
fn no_limits_reason(account: &AccountLimits) -> Option<&'static str> {
    if account.no_limit_source {
        // The provider publishes nothing a collector can read. A state, not
        // an error (§ Provider sources).
        Some("the provider publishes no usage limits")
    } else if account.windows.is_empty() {
        Some("no reading yet")
    } else {
        None
    }
}

/// The display rows of `list`, read at `now_ms`.
///
/// Pure: the only reading of the wire shapes, and the only place a column is
/// decided. `now_ms` is the list's own `now_ms`, not a clock read here, so a
/// test and the terminal agree.
pub fn rows_of(list: &AccountLimitsList, now_ms: i64) -> AccountLimitsView {
    let rows = list
        .accounts
        .iter()
        .map(|account| {
            let five_hour = account_wide(account, "rolling_5h").map(meter);
            let weekly = account_wide(account, "weekly").map(meter);
            let counted = usize::from(five_hour.is_some()) + usize::from(weekly.is_some());
            AccountLimitRow {
                account_id: account.account_id.clone(),
                name: account.name.clone(),
                provider: account.limit_provider.clone(),
                plan: account.plan_tier.clone(),
                five_hour,
                weekly,
                other_windows: account.windows.len().saturating_sub(counted),
                availability: availability_label(account, now_ms),
                no_limits: no_limits_reason(account),
            }
        })
        .collect();
    AccountLimitsView {
        rows,
        source_note: source_note(list),
    }
}

/// `Available now`, `Available in 22m`, or why it is not known.
fn availability_label(account: &AccountLimits, now_ms: i64) -> String {
    match account.availability.state.as_str() {
        "now" => "now".to_string(),
        "at" => match account.availability.available_at_ms {
            Some(at_ms) => format!("in {}", compact_duration(at_ms.saturating_sub(now_ms))),
            None => "later".to_string(),
        },
        _ => match account.availability.reason.as_deref() {
            Some(reason) => format!("unknown ({reason})"),
            None => "unknown".to_string(),
        },
    }
}

/// `45s`, `22m`, `3h`, `2d` — the CLI table's own compact form.
fn compact_duration(ms: i64) -> String {
    let seconds = (ms.max(0) / 1000) as u64;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours}h");
    }
    format!("{}d", hours / 24)
}

/// The line above the table: where these readings came from.
fn source_note(list: &AccountLimitsList) -> String {
    let Some(status) = list.sync_status.as_ref() else {
        // A server's own answer, the CLI's offline reading, or a daemon that
        // predates AL16: it states no synchronization either way.
        return "This device's data only".into();
    };
    match status.state.as_str() {
        "local" => "This device's data only (no sync server)".into(),
        "connected" => match status.server.as_deref() {
            Some(server) => format!("Synchronized with {server}"),
            None => "Synchronized with the server".into(),
        },
        "connecting" => "Connecting to the server; showing this device's state".into(),
        "unreachable" => match status.reason.as_deref() {
            Some(reason) => {
                format!("Server unreachable ({reason}); showing this device's last state")
            }
            None => "Server unreachable; showing this device's last state".into(),
        },
        // A state this version does not know is reported, not guessed at.
        other => format!("Synchronization state: {other}"),
    }
}

// ---------------------------------------------------------------------
// Actions + key dispatch
// ---------------------------------------------------------------------

/// One operator-initiated action of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountLimitsAction {
    /// `j` / `Down` — move the selection down one row.
    SelectNext,
    /// `k` / `Up` — move the selection up one row.
    SelectPrev,
    /// `R` — read the list again.
    Refresh,
    /// Enter — the highlighted account's windows in full.
    OpenAccount(String),
    /// No action (the key is not the page's).
    None,
}

/// Map one key press onto an action, given the highlighted row. The view
/// layer never blocks on this call.
pub fn key_to_action(key: char, selected: Option<&AccountLimitRow>) -> AccountLimitsAction {
    match key {
        'j' => AccountLimitsAction::SelectNext,
        'k' => AccountLimitsAction::SelectPrev,
        'R' => AccountLimitsAction::Refresh,
        '\n' => match selected {
            Some(row) => AccountLimitsAction::OpenAccount(row.account_id.clone()),
            None => AccountLimitsAction::None,
        },
        _ => AccountLimitsAction::None,
    }
}

/// Effect an action through the API. `Ok(true)` when the view should redraw
/// from a fresh list afterwards.
pub async fn dispatch_action(
    api: &std::sync::Arc<dyn AccountLimitsApi>,
    action: &AccountLimitsAction,
) -> Result<bool, String> {
    match action {
        AccountLimitsAction::Refresh => {
            api.list().await?;
            Ok(true)
        }
        AccountLimitsAction::SelectNext
        | AccountLimitsAction::SelectPrev
        | AccountLimitsAction::OpenAccount(_)
        | AccountLimitsAction::None => Ok(false),
    }
}

// ---------------------------------------------------------------------
// Render
// ---------------------------------------------------------------------

/// The page's header line and table into `area`.
///
/// Pure: no async, no I/O, no clock reads. Production feeds the newest
/// [`AccountLimitsView`] it has; the view owns only the selection cursor.
pub fn render_list(view: &AccountLimitsView, selected: usize, area: Rect, buffer: &mut Buffer) {
    let items: Vec<ListItem<'_>> = view
        .rows
        .iter()
        .map(|row| {
            let mut spans = vec![
                Span::styled(
                    format!("{:<28}", truncate(&row.account_id, 28)),
                    Style::default().fg(Color::White),
                ),
                Span::styled(
                    format!("{:<14}", truncate(&row.provider, 14)),
                    Style::default().fg(Color::Gray),
                ),
            ];
            match &row.no_limits {
                // One sentence instead of three dashes: an account with no
                // readings is a state the operator should be able to read.
                Some(reason) => spans.push(Span::styled(
                    (*reason).to_string(),
                    Style::default().fg(Color::DarkGray),
                )),
                None => {
                    spans.push(Span::raw("5h "));
                    spans.push(cell(row.five_hour.as_ref()));
                    spans.push(Span::raw("  weekly "));
                    spans.push(cell(row.weekly.as_ref()));
                    if row.other_windows > 0 {
                        spans.push(Span::styled(
                            format!("  +{}", row.other_windows),
                            Style::default().fg(Color::Gray),
                        ));
                    }
                    spans.push(Span::raw("  "));
                    spans.push(Span::styled(
                        row.availability.clone(),
                        Style::default().fg(Color::Cyan),
                    ));
                }
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Account limits — {}", view.source_note)),
        )
        .highlight_style(
            Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    let mut state = ListState::default();
    if !view.rows.is_empty() {
        state.select(Some(selected.min(view.rows.len() - 1)));
    }
    ratatui::widgets::StatefulWidget::render(list, area, buffer, &mut state);
}

fn cell(meter: Option<&MeterCell>) -> Span<'static> {
    match meter {
        Some(meter) => Span::styled(
            format!("{:>4}", meter.label()),
            Style::default().fg(meter.color()),
        ),
        None => Span::styled("   —".to_string(), Style::default().fg(Color::DarkGray)),
    }
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let kept: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// The keyboard-shortcut footer.
pub fn render_help(area: Rect, buffer: &mut Buffer) {
    let text = "j/k: move   Enter: account   R: refresh   q: back";
    let paragraph =
        Paragraph::new(text).block(Block::default().borders(Borders::ALL).title("keys"));
    Widget::render(paragraph, area, buffer);
}

// ---------------------------------------------------------------------
// Stubs (test-only, but pub for cross-crate test consumers).
// ---------------------------------------------------------------------

/// An in-memory [`AccountLimitsApi`] for tests: the list it is given, and a
/// count of the reads, so a test can assert that `R` read again.
pub mod stubs {
    use super::*;
    use std::sync::Mutex;

    pub struct MockAccountLimitsApi {
        pub list: Mutex<AccountLimitsList>,
        pub reads: Mutex<usize>,
        /// When set, every read fails with it, so a test can drive the
        /// unreachable-source path.
        pub failure: Mutex<Option<String>>,
    }

    impl MockAccountLimitsApi {
        pub fn new(list: AccountLimitsList) -> Self {
            Self {
                list: Mutex::new(list),
                reads: Mutex::new(0),
                failure: Mutex::new(None),
            }
        }

        /// A mock whose every read fails.
        pub fn failing(message: &str) -> Self {
            let mock = Self::new(AccountLimitsList {
                now_ms: 0,
                accounts: Vec::new(),
                sync_status: None,
                view: None,
            });
            *mock.failure.lock().expect("mu") = Some(message.to_string());
            mock
        }

        pub fn reads(&self) -> usize {
            *self.reads.lock().expect("mu")
        }
    }

    #[async_trait]
    impl AccountLimitsApi for MockAccountLimitsApi {
        async fn list(&self) -> Result<AccountLimitsList, String> {
            *self.reads.lock().expect("mu") += 1;
            match self.failure.lock().expect("mu").clone() {
                Some(message) => Err(message),
                None => Ok(self.list.lock().expect("mu").clone()),
            }
        }
    }
}
