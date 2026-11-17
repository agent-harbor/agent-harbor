// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Drawing the context breakdown (`specs/Session-Viewer-Status-Bar.md`
//! § Context breakdown, SVSB-AREQ3): the rows of
//! [`ContextBreakdownViewModel::rows`] as styled lines, which the context
//! breakdown popup ([`context_popup_content`], drawn by the shared status-row
//! popup) and the Agent Activity view's `F2` context sidebar both draw, so the
//! two show the same content.

use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view::status_bar::context_color;
use crate::view::status_popup::{
    ContentKey, PopupAction, PopupBody, PopupContent, PopupRow, StatusPopup, StatusPopupKind,
};
use crate::view_model::context_breakdown::{BreakdownRowKind, SessionUsage};

/// The popup's width, borders included, when the area allows it.
const POPUP_WIDTH: u16 = 48;

/// `label` cut to `max` columns by dropping its start (`…/foo.rs 1-200`), so a
/// long path keeps the file name and the ranges that follow it.
fn fit_label(label: String, max: usize) -> String {
    if label.width() <= max {
        return label;
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 1; // the ellipsis
    for c in label.chars().rev() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > max {
            break;
        }
        used += w;
        kept.push(c);
    }
    kept.reverse();
    format!("\u{2026}{}", kept.into_iter().collect::<String>())
}

/// `label` cut to `max` columns at its end, with an ellipsis.
fn cut_label(label: String, max: usize) -> String {
    if label.width() <= max {
        return label;
    }
    let mut kept = String::new();
    let mut used = 1; // the ellipsis
    for c in label.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > max {
            break;
        }
        used += w;
        kept.push(c);
    }
    kept.push('\u{2026}');
    kept
}

/// The breakdown's rows as lines `width` columns wide: headings bold, figures
/// with their value right-aligned (the occupancy in the color of `N% ctx`),
/// notes muted. `usage` is the view's usage source with its endpoint state, so
/// what the endpoint answered is drawn as it stands now.
pub fn breakdown_lines(usage: &SessionUsage, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let breakdown = usage.breakdown();
    usage
        .rows()
        .into_iter()
        .enumerate()
        .map(|(index, row)| match row.kind {
            BreakdownRowKind::Heading => Line::from(Span::styled(
                row.label,
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            )),
            BreakdownRowKind::Note => {
                Line::from(Span::styled(row.label, Style::default().fg(theme.muted)))
            }
            BreakdownRowKind::Figure => {
                let room = width.saturating_sub(row.value.width() + 1);
                let label = if row.path {
                    fit_label(row.label, room)
                } else {
                    cut_label(row.label, room)
                };
                // The first row is the occupancy, colored as the segment is.
                let value_style = if index == 0 && breakdown.occupancy.is_some() {
                    Style::default().fg(context_color(breakdown.percent(), theme))
                } else {
                    Style::default().fg(theme.text)
                };
                let gap = width.saturating_sub(label.width() + row.value.width()).max(1);
                Line::from(vec![
                    Span::styled(label, Style::default().fg(theme.muted)),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(row.value, value_style),
                ])
            }
        })
        .collect()
}

/// The context breakdown's title in the popup's top border.
pub const CONTEXT_POPUP_TITLE: &str = "Context";

/// The context breakdown's own key besides the shared popup's: `r` asks the
/// endpoint again (§ Context breakdown; the viewer never asks by itself).
pub const CONTEXT_POPUP_KEYS: &[ContentKey] = &[
    ContentKey {
        code: KeyCode::Char('r'),
        action: PopupAction::RefreshContextBreakdown,
    },
    ContentKey {
        code: KeyCode::Char('R'),
        action: PopupAction::RefreshContextBreakdown,
    },
];

/// The context breakdown as a status-row popup (SVSB-AREQ11), opened from
/// the keyboard or from `N% ctx`.
pub fn context_popup() -> StatusPopup {
    StatusPopup::open(StatusPopupKind::ContextBreakdown, CONTEXT_POPUP_KEYS)
}

/// The context breakdown popup's content on a screen `screen_width` columns
/// wide: its title, its width and the breakdown's rows laid out for the
/// popup's row width. The shared status-row popup draws it
/// ([`crate::view::status_popup`]).
pub fn context_popup_content(
    usage: &SessionUsage,
    screen_width: u16,
    theme: &Theme,
) -> PopupContent {
    let row_width = PopupContent::row_width_on(POPUP_WIDTH, screen_width);
    PopupContent {
        title: CONTEXT_POPUP_TITLE.to_string(),
        width: POPUP_WIDTH,
        body: PopupBody::Rows(
            breakdown_lines(usage, row_width, theme)
                .into_iter()
                .map(PopupRow::text)
                .collect(),
        ),
    }
}
