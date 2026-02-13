// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared title box component used to straddle card borders.

use crate::view::Theme;
use ratatui::prelude::*;
use std::borrow::Cow;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

fn draw_repeat_at(
    frame: &mut Frame,
    x: u16,
    y: u16,
    ch: char,
    count: usize,
    color: ratatui::style::Color,
) {
    // Box-drawing and ASCII characters are 1 column wide; this helper is only used with those.
    let count = u16::try_from(count).unwrap_or(u16::MAX);
    for dx in 0..count {
        if let Some(cell) = frame.buffer_mut().cell_mut((x.saturating_add(dx), y)) {
            cell.set_char(ch);
            cell.set_fg(color);
        }
    }
}

/// Floating title box that spans three lines and connects into surrounding borders.
#[derive(Debug, Clone)]
pub struct TitleBox<'a> {
    pub label: Cow<'a, str>,
}

impl<'a> TitleBox<'a> {
    pub fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let border_color = theme.border;
        let label = self.label.as_ref();
        let label_width = UnicodeWidthStr::width(label);

        // Top cap (indented by 2 spaces)
        draw_string_at(frame, area.x + 2, area.y, "╭", border_color);
        draw_repeat_at(
            frame,
            area.x + 3,
            area.y,
            '─',
            label_width + 2,
            border_color,
        );
        draw_string_at(
            frame,
            area.x + label_width as u16 + 5,
            area.y,
            "╮",
            border_color,
        );

        // Main line (straddles the card border)
        draw_string_at(frame, area.x, area.y + 1, "╭─┤ ", border_color);
        draw_string_at(frame, area.x + 4, area.y + 1, label, theme.text);
        draw_string_at(
            frame,
            area.x + 4 + label_width as u16,
            area.y + 1,
            " ├─",
            border_color,
        );

        // Bottom cap (starts with card border vertical line)
        draw_string_at(frame, area.x, area.y + 2, "│ ", border_color);
        draw_string_at(frame, area.x + 2, area.y + 2, "╰", border_color);
        draw_repeat_at(
            frame,
            area.x + 3,
            area.y + 2,
            '─',
            label_width + 2,
            border_color,
        );
        draw_string_at(
            frame,
            area.x + label_width as u16 + 5,
            area.y + 2,
            "╯",
            border_color,
        );
    }
}

fn draw_string_at(frame: &mut Frame, x: u16, y: u16, s: &str, color: ratatui::style::Color) {
    let mut col = x;
    for ch in s.chars() {
        if let Some(cell) = frame.buffer_mut().cell_mut((col, y)) {
            cell.set_char(ch);
            cell.set_fg(color);
        }
        col += UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
    }
}

/// Calculate the width needed for a title box with the given label.
/// Returns the total width consumed including borders and connectors.
pub fn title_box_width(label: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    let label_len = UnicodeWidthStr::width(label);
    label_len + 5 // "┤ " + label + " ├─"
}

/// Render a title box in three lines at the given position.
/// This follows the single-pass rendering pattern used in agent_session_view.rs.
///
/// The three lines rendered are:
/// - Top:    ╭─────╮
/// - Middle: ┤ LABEL ├─
/// - Bottom: ╰─────╯
///
/// Returns the width consumed (in columns).
pub fn render_title_box_three_lines(
    frame: &mut Frame,
    x: u16,
    top_y: u16,
    label: &str,
    border_color: ratatui::style::Color,
    text_color: ratatui::style::Color,
) -> u16 {
    use unicode_width::UnicodeWidthStr;

    let label_len = UnicodeWidthStr::width(label);
    let box_width = label_len + 5; // "┤ " + label + " ├─"
    let main_y = top_y + 1;
    let bottom_y = top_y + 2;

    // Top: ╭─────╮
    draw_string_at(frame, x, top_y, "╭", border_color);
    draw_repeat_at(frame, x + 1, top_y, '─', label_len + 2, border_color);
    draw_string_at(
        frame,
        x + 1 + (label_len + 2) as u16,
        top_y,
        "╮",
        border_color,
    );

    // Mid: ┤ LABEL ├─
    draw_string_at(frame, x, main_y, "┤ ", border_color);
    draw_string_at(frame, x + 2, main_y, label, text_color);
    draw_string_at(frame, x + 2 + label_len as u16, main_y, " ├─", border_color);

    // Bot: ╰─────╯
    draw_string_at(frame, x, bottom_y, "╰", border_color);
    draw_repeat_at(frame, x + 1, bottom_y, '─', label_len + 2, border_color);
    draw_string_at(
        frame,
        x + 1 + (label_len + 2) as u16,
        bottom_y,
        "╯",
        border_color,
    );

    box_width as u16
}
