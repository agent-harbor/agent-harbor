// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Drawing the cost popup (`specs/Session-Viewer-Status-Bar.md` § Cost
//! popup): an `ah-mux-ah` overlay expanding upward from the cost segment
//! (§ Popups), with the **Show real cost** checkbox on its first row, so it
//! stays reachable however short the screen, then the rows of
//! [`CostPopupViewModel`] and the spending rate's 1-minute history as a
//! sparkline.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Sparkline};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view_model::context_breakdown::{BreakdownRow, BreakdownRowKind};
use crate::view_model::cost_popup::CostPopupViewModel;

/// The popup's width, borders included, when the area allows it.
const POPUP_WIDTH: u16 = 56;

/// The checkbox's label.
pub const SHOW_REAL_COST_LABEL: &str = "Show real cost";

/// Where the popup was drawn, for the caller's click handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostPopupRects {
    /// The whole popup (a click outside it closes it).
    pub popup: Rect,
    /// The checkbox row (a click on it toggles it); `None` when the popup is
    /// too small to draw it.
    pub checkbox: Option<Rect>,
}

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

/// The popup's lines `width` columns wide, the sparkline's place marked by
/// its index: (lines, the line the sparkline takes).
fn popup_lines(
    model: &CostPopupViewModel,
    width: usize,
    theme: &Theme,
) -> (Vec<Line<'static>>, usize) {
    let mut lines = vec![Line::from(vec![
        Span::styled(
            if model.show_real { "[x] " } else { "[ ] " },
            Style::default().fg(theme.accent),
        ),
        Span::styled(SHOW_REAL_COST_LABEL, Style::default().fg(theme.text)),
    ])];
    lines.extend(model.rows.iter().cloned().map(|row| row_line(row, width, theme)));
    lines.push(Line::from(Span::styled(
        "Rate over the session, per minute",
        Style::default().fg(theme.muted),
    )));
    let sparkline_at = lines.len();
    // The sparkline's own row, drawn over this blank line.
    lines.push(Line::default());
    lines.extend(model.rows_after_history.iter().cloned().map(|row| row_line(row, width, theme)));
    (lines, sparkline_at)
}

/// Draw the cost popup expanding upward from `anchor` (the cells of the cost
/// segment; `None` anchors it at the bottom-left of `area`), and return where
/// it and its checkbox are.
pub fn render_cost_popup(
    frame: &mut Frame<'_>,
    area: Rect,
    anchor: Option<Rect>,
    model: &CostPopupViewModel,
    theme: &Theme,
) -> CostPopupRects {
    let width = POPUP_WIDTH.min(area.width);
    let inner_width = usize::from(width.saturating_sub(4));
    let (lines, sparkline_at) = popup_lines(model, inner_width, theme);
    // The popup ends on the row above its segment's.
    let bottom = anchor.map_or(area.y + area.height.saturating_sub(1), |a| a.y).max(area.y);
    let height = (lines.len() as u16 + 2).min(bottom - area.y);
    let left = anchor.map_or(area.x, |a| a.x).max(area.x);
    let rect = Rect {
        x: left.min((area.x + area.width).saturating_sub(width)),
        y: bottom - height,
        width,
        height,
    };
    let spec = ah_mux_ah::overlay::OverlayBoxSpec {
        border_style: Some(Style::default().fg(theme.accent)),
        background: Style::default().bg(theme.bg).fg(theme.text),
        title: Some(Line::from(" Session cost ")),
        fill_background: true,
        ..ah_mux_ah::overlay::OverlayBoxSpec::new(rect)
    };
    let inner = ah_mux_ah::overlay::render_overlay_box(&spec, frame.buffer_mut());
    let mut checkbox = None;
    if inner.width > 2 && inner.height > 0 {
        let body = Rect {
            x: inner.x + 1,
            width: inner.width - 2,
            ..inner
        };
        frame.render_widget(Paragraph::new(lines), body);
        checkbox = Some(Rect { height: 1, ..body });
        if let Ok(offset) = u16::try_from(sparkline_at) {
            if offset < body.height {
                let room = usize::from(body.width);
                let tail = &model.history[model.history.len().saturating_sub(room)..];
                // Cents per hour: the sparkline scales to its maximum.
                let data: Vec<u64> =
                    tail.iter().map(|rate| (rate * 100.0).round() as u64).collect();
                frame.render_widget(
                    Sparkline::default()
                        .data(&data)
                        .style(Style::default().fg(theme.accent).bg(theme.bg)),
                    Rect {
                        y: body.y + offset,
                        height: 1,
                        ..body
                    },
                );
            }
        }
    }
    CostPopupRects {
        popup: rect,
        checkbox,
    }
}
