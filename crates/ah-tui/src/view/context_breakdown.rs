// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Drawing the context breakdown (`specs/Session-Viewer-Status-Bar.md`
//! § Context breakdown, SVSB-AREQ3): the rows of
//! [`ContextBreakdownViewModel::rows`] as styled lines, which the native
//! views' popup ([`render_context_popup`]) and the Agent Activity view's `F2`
//! context sidebar both draw, so the two show the same content.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view::status_bar::context_color;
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

/// Draw the context breakdown popup expanding upward from `anchor` (the
/// cells of `N% ctx`; `None` anchors it at the bottom-right of `area`), and
/// return the rect it occupies (§ Popups).
pub fn render_context_popup(
    frame: &mut Frame<'_>,
    area: Rect,
    anchor: Option<Rect>,
    usage: &SessionUsage,
    theme: &Theme,
) -> Rect {
    let width = POPUP_WIDTH.min(area.width);
    let inner_width = usize::from(width.saturating_sub(4));
    let lines = breakdown_lines(usage, inner_width, theme);
    // The popup ends on the row above its segment's.
    let bottom = anchor.map_or(area.y + area.height.saturating_sub(1), |a| a.y).max(area.y);
    let height = (lines.len() as u16 + 2).min(bottom - area.y);
    let right = anchor.map_or(area.x + area.width, |a| a.x + a.width).min(area.x + area.width);
    let rect = Rect {
        x: right.saturating_sub(width).max(area.x),
        y: bottom - height,
        width,
        height,
    };
    let spec = ah_mux_ah::overlay::OverlayBoxSpec {
        border_style: Some(Style::default().fg(theme.accent)),
        background: Style::default().bg(theme.bg).fg(theme.text),
        title: Some(Line::from(" Context ")),
        fill_background: true,
        ..ah_mux_ah::overlay::OverlayBoxSpec::new(rect)
    };
    let inner = ah_mux_ah::overlay::render_overlay_box(&spec, frame.buffer_mut());
    if inner.width > 2 && inner.height > 0 {
        let body = Rect {
            x: inner.x + 1,
            width: inner.width - 2,
            ..inner
        };
        frame.render_widget(Paragraph::new(lines), body);
    }
    rect
}
