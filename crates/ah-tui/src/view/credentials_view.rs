// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credentials screen rendering (Credential-Automation **M14**, TUI parity).
//!
//! The ratatui twin of the WebUI `CredentialsManager`. Draws the
//! [`CredentialsScreenModel`] as a stack of per-credential cards, each with a
//! header (account · kind · worst-urgency badge), an optional reset-recommended
//! banner, the planner's recommended action, and a per-executor status matrix
//! with urgency / health / expiry / last-refresh columns. The focused card and
//! executor row are highlighted, and a footer advertises the Refresh-now /
//! 2FA-enroll / Use-reset key affordances.
//!
//! Secrets are NEVER rendered: this View only ever reads the secret-free
//! [`crate::view_model::credentials_model::CredentialRenderModel`] projection,
//! whose fields carry health/urgency/telemetry metadata only.

use ratatui::{prelude::*, widgets::*};

use crate::theme::Theme;
use crate::view_model::credentials_model::{
    CredentialRenderModel, CredentialsScreenModel, ExecutorRenderRow, UrgencySeverity,
};

/// Column widths for the per-executor matrix (chars).
const COL_EXECUTOR: usize = 20;
const COL_URGENCY: usize = 16;
const COL_HEALTH: usize = 16;
const COL_EXPIRES: usize = 11;
const COL_REFRESH: usize = 12;

/// Map a semantic urgency/expiry severity onto a theme color (the View is the
/// only place a concrete color appears — the ViewModel stays presentation-free).
/// Mirrors the WebUI `SEVERITY_BADGE` mapping (ok→green, info→sky/blue,
/// warn→amber, critical→red).
fn severity_color(severity: UrgencySeverity, theme: &Theme) -> Color {
    match severity {
        UrgencySeverity::Ok => theme.success,
        UrgencySeverity::Info => theme.primary,
        UrgencySeverity::Warn => theme.warning,
        UrgencySeverity::Critical => theme.error,
    }
}

/// Fit `s` into `width` columns: truncate with an ellipsis or right-pad.
fn fit(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len > width {
        if width == 0 {
            String::new()
        } else {
            let keep = width.saturating_sub(1);
            let truncated: String = s.chars().take(keep).collect();
            format!("{truncated}…")
        }
    } else {
        format!("{s:<width$}")
    }
}

/// Render the Credentials screen into `area`.
pub fn render_credentials_screen(
    frame: &mut Frame<'_>,
    model: &CredentialsScreenModel,
    area: Rect,
    theme: &Theme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .title(Span::styled(
            " Credentials ",
            Style::default().fg(theme.primary).bold(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // subtitle
            Constraint::Min(1),    // credential cards
            Constraint::Length(1), // footer key hints
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "Per-executor health, urgency, and 2FA for agent authentication.",
            Style::default().fg(theme.muted),
        ))),
        chunks[0],
    );

    let mut lines: Vec<Line> = Vec::new();
    if model.is_empty() {
        lines.push(Line::from(Span::styled(
            "No agent accounts yet — add one to see its per-executor health here.",
            Style::default().fg(theme.muted),
        )));
    } else {
        for (idx, cred) in model.credentials().iter().enumerate() {
            let focused = idx == model.selected_credential_index();
            let selected_row = if focused {
                Some(model.selected_executor_index())
            } else {
                None
            };
            render_credential_card(&mut lines, cred, focused, selected_row, theme);
            lines.push(Line::from(""));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), chunks[1]);

    render_footer(frame, chunks[2], theme);
}

fn render_credential_card(
    lines: &mut Vec<Line>,
    cred: &CredentialRenderModel,
    focused: bool,
    selected_row: Option<usize>,
    theme: &Theme,
) {
    // Header: ▸ account  [kind]  <worst-urgency badge>
    let marker = if focused { "▸ " } else { "  " };
    let header_style = if focused {
        Style::default().fg(theme.text).bold()
    } else {
        Style::default().fg(theme.text)
    };
    let worst_color = severity_color(cred.worst_urgency.severity, theme);
    let shared_tag = if cred.shared { " · shared" } else { "" };
    lines.push(Line::from(vec![
        Span::styled(marker, Style::default().fg(theme.primary)),
        Span::styled(format!("{}  ", cred.account), header_style),
        Span::styled(
            format!("[{}{}]  ", cred.kind_label, shared_tag),
            Style::default().fg(theme.muted),
        ),
        Span::styled(
            format!("● {}", cred.worst_urgency.label),
            Style::default().fg(worst_color).bold(),
        ),
    ]));

    // Agent sub-line.
    lines.push(Line::from(Span::styled(
        format!("    agent: {}", cred.agent),
        Style::default().fg(theme.muted),
    )));

    // Reset-recommended banner (only when a reactive fault was observed).
    if cred.reset.recommended {
        lines.push(Line::from(vec![
            Span::styled(
                "    ⚠ Reset recommended  ",
                Style::default().fg(theme.primary).bold(),
            ),
            Span::styled(cred.reset.reason.clone(), Style::default().fg(theme.muted)),
        ]));
    }

    // Planner recommendation.
    lines.push(Line::from(vec![
        Span::styled("    → ", Style::default().fg(theme.accent)),
        Span::styled(
            format!("{}: ", cred.recommendation.label),
            Style::default().fg(theme.accent).bold(),
        ),
        Span::styled(
            cred.recommendation.reason.clone(),
            Style::default().fg(theme.muted),
        ),
    ]));

    // Matrix header row.
    lines.push(Line::from(Span::styled(
        format!(
            "    {}{}{}{}{}",
            fit("EXECUTOR", COL_EXECUTOR),
            fit("URGENCY", COL_URGENCY),
            fit("HEALTH", COL_HEALTH),
            fit("EXPIRES", COL_EXPIRES),
            fit("LAST REFRESH", COL_REFRESH),
        ),
        Style::default().fg(theme.muted).bold(),
    )));

    // Per-executor rows.
    for (row_idx, row) in cred.executors.iter().enumerate() {
        let is_selected = selected_row == Some(row_idx);
        render_executor_row(lines, row, is_selected, theme);
    }
}

fn render_executor_row(
    lines: &mut Vec<Line>,
    row: &ExecutorRenderRow,
    is_selected: bool,
    theme: &Theme,
) {
    let row_marker = if is_selected { "  ▶ " } else { "    " };
    let base = if is_selected {
        Style::default().fg(theme.text).bold()
    } else {
        Style::default().fg(theme.text)
    };
    let urgency_color = severity_color(row.urgency.severity, theme);
    let expiry_color = severity_color(row.expiry_severity, theme);

    lines.push(Line::from(vec![
        Span::styled(row_marker, Style::default().fg(theme.primary)),
        Span::styled(fit(&row.executor, COL_EXECUTOR), base),
        Span::styled(
            fit(&row.urgency.label, COL_URGENCY),
            Style::default().fg(urgency_color),
        ),
        Span::styled(
            fit(&row.health_label, COL_HEALTH),
            Style::default().fg(theme.muted),
        ),
        Span::styled(
            fit(&row.expires_label, COL_EXPIRES),
            Style::default().fg(expiry_color),
        ),
        Span::styled(
            fit(&row.last_refresh_label, COL_REFRESH),
            Style::default().fg(theme.muted),
        ),
    ]));
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, theme: &Theme) {
    let key = |k: &str| Span::styled(k.to_string(), Style::default().fg(theme.primary).bold());
    let lbl = |l: &str| Span::styled(l.to_string(), Style::default().fg(theme.muted));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            key("[r]"),
            lbl(" Refresh now  "),
            key("[e]"),
            lbl(" 2FA enroll  "),
            key("[x]"),
            lbl(" Use reset  "),
            key("[↑↓]"),
            lbl(" account  "),
            key("[Tab]"),
            lbl(" executor"),
        ])),
        area,
    );
}
