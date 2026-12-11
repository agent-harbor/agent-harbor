// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cost popup's content (`specs/Session-Viewer-Status-Bar.md` § Cost
//! popup), which the shared status-row popup draws (SVSB-AREQ11): the
//! **Show real cost** checkbox on its first row, so it is in view when the
//! popup opens however short the screen, then the rows of
//! [`CostPopupViewModel`] and the spending rate's 1-minute history as a
//! sparkline.

use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view::status_popup::{
    ContentKey, PopupAction, PopupBody, PopupContent, PopupRow, RowWidget, StatusPopup,
    StatusPopupKind,
};
use crate::view_model::context_breakdown::{BreakdownRow, BreakdownRowKind};
use crate::view_model::cost_popup::CostPopupViewModel;

/// The popup's width, borders included, when the area allows it.
const POPUP_WIDTH: u16 = 56;

/// The checkbox's label.
pub const SHOW_REAL_COST_LABEL: &str = "Show real cost";

fn row_line(row: BreakdownRow, width: usize, theme: &Theme) -> Line<'static> {
    match row.kind {
        BreakdownRowKind::Heading => Line::from(Span::styled(
            row.label,
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        )),
        BreakdownRowKind::Note => {
            Line::from(Span::styled(row.label, Style::default().fg(theme.muted)))
        }
        BreakdownRowKind::Figure => {
            let gap = width.saturating_sub(row.label.width() + row.value.width()).max(1);
            let (tilde, value) = match row.value.strip_prefix('~') {
                Some(rest) => ("~", rest.to_string()),
                None => ("", row.value),
            };
            Line::from(vec![
                Span::styled(row.label, Style::default().fg(theme.muted)),
                Span::raw(" ".repeat(gap)),
                Span::styled(tilde, Style::default().fg(theme.muted)),
                Span::styled(value, Style::default().fg(theme.text)),
            ])
        }
    }
}

/// The cost popup's title in the popup's top border.
pub const COST_POPUP_TITLE: &str = "Session cost";

/// The cost popup's own keys besides the shared popup's: `Space` and `Enter`
/// toggle **Show real cost** wherever the popup is scrolled to.
pub const COST_POPUP_KEYS: &[ContentKey] = &[
    ContentKey {
        code: KeyCode::Char(' '),
        action: PopupAction::ToggleRealCost,
    },
    ContentKey {
        code: KeyCode::Enter,
        action: PopupAction::ToggleRealCost,
    },
];

/// The cost popup as a status-row popup (SVSB-AREQ11), anchored to the
/// `anchor_index`-th of its segments (0: the cost, 1: the spending rate).
pub fn cost_popup_at(anchor_index: usize) -> StatusPopup {
    StatusPopup::open_at(StatusPopupKind::Cost, COST_POPUP_KEYS, anchor_index)
}

/// The cost popup's content on a screen `screen_width` columns wide: the
/// checkbox first (a click on it toggles it), then the rows of
/// [`CostPopupViewModel`], the spending rate's 1-minute history as a
/// sparkline over its own row, then the rows after it. The shared
/// status-row popup draws it ([`crate::view::status_popup`]).
pub fn cost_popup_content(
    model: &CostPopupViewModel,
    screen_width: u16,
    theme: &Theme,
) -> PopupContent {
    let width = PopupContent::row_width_on(POPUP_WIDTH, screen_width);
    let mut rows = vec![PopupRow {
        line: Line::from(vec![
            Span::styled(
                if model.show_real { "[x] " } else { "[ ] " },
                Style::default().fg(theme.accent),
            ),
            Span::styled(SHOW_REAL_COST_LABEL, Style::default().fg(theme.text)),
        ]),
        widget: None,
        target: Some(PopupAction::ToggleRealCost),
    }];
    // The account in use, its limits and their resets, right below the
    // checkbox so they are in view when the popup opens (SVSB-AREQ17).
    if let Some(account) = &model.account {
        rows.push(PopupRow {
            line: row_line(
                BreakdownRow::figure("Account", account.account.clone()),
                width,
                theme,
            ),
            widget: None,
            // Where the account popup is offered, the row opens it.
            target: model.account_popup_offered.then_some(PopupAction::OpenAccountPopup),
        });
        if let Some(limits) = &account.limits {
            // The windows on one row when they fit, else each window's part
            // on its own row, right-aligned under the first (a narrow screen,
            // or a limited window's longer text).
            let one_row = "Limits".width() + 1 + limits.text.width() <= width;
            let parts: Vec<String> = if one_row {
                vec![limits.text.clone()]
            } else {
                limits.text.split(" \u{b7} ").map(str::to_string).collect()
            };
            for (index, part) in parts.into_iter().enumerate() {
                let label = if index == 0 { "Limits" } else { "" };
                let mut line = row_line(BreakdownRow::figure(label, part), width, theme);
                if limits.limited {
                    // A limited window: the value in the error color, as the
                    // runway segment of a limited account.
                    if let Some(value) = line.spans.last_mut() {
                        value.style = Style::default().fg(theme.error);
                    }
                }
                rows.push(PopupRow::text(line));
            }
        }
    }
    let text = |row: BreakdownRow| PopupRow::text(row_line(row, width, theme));
    rows.extend(model.rows.iter().cloned().map(text));
    rows.push(PopupRow::text(Line::from(Span::styled(
        "Rate over the session, per minute",
        Style::default().fg(theme.muted),
    ))));
    // Cents per hour: the sparkline scales to its maximum.
    let history = model.history.iter().map(|rate| (rate * 100.0).round() as u64).collect();
    rows.push(PopupRow {
        line: Line::default(),
        widget: Some(RowWidget::Sparkline(history)),
        target: None,
    });
    rows.extend(model.rows_after_history.iter().cloned().map(text));
    PopupContent {
        title: COST_POPUP_TITLE.to_string(),
        width: POPUP_WIDTH,
        body: PopupBody::Rows(rows),
    }
}
