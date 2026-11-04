// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rendering utilities for the AH multiplexer.
//!
//! This module provides functions to convert vt100 terminal state to ratatui
//! buffers for display. It handles:
//! - Converting vt100 cells to ratatui styled text
//! - Tab bar rendering for multiple tabs
//! - Pane borders and focus indicators
//! - ANSI color mapping

use crate::terminal_state::TerminalState;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::widgets::{Block, Borders, Tabs, Widget};

use crate::pane::AhPane;
use crate::tab::AhTab;

/// Style for pane borders
#[derive(Debug, Clone)]
pub struct BorderStyle {
    /// Style for focused pane border
    pub focused: Style,
    /// Style for unfocused pane border
    pub unfocused: Style,
    /// Border characters to use
    pub border_set: border::Set,
}

impl Default for BorderStyle {
    fn default() -> Self {
        Self {
            focused: Style::default().fg(Color::LightBlue),
            unfocused: Style::default().fg(Color::DarkGray),
            border_set: border::ROUNDED,
        }
    }
}

/// Style for the tab bar
#[derive(Debug, Clone)]
pub struct TabBarStyle {
    /// Style for the selected tab
    pub selected: Style,
    /// Style for unselected tabs
    pub unselected: Style,
    /// Tab separator
    pub separator: &'static str,
}

impl Default for TabBarStyle {
    fn default() -> Self {
        Self {
            selected: Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
            unselected: Style::default().fg(Color::Gray),
            separator: " | ",
        }
    }
}

/// Render the tab bar at the top of the screen
pub fn render_tab_bar(
    tabs: &[&AhTab],
    selected_index: usize,
    area: Rect,
    buf: &mut Buffer,
    style: &TabBarStyle,
) {
    if tabs.is_empty() || area.height == 0 {
        return;
    }

    // Collect tab titles
    let titles: Vec<String> = tabs
        .iter()
        .enumerate()
        .map(|(i, tab)| {
            let title = if tab.title().is_empty() {
                format!("Tab {}", i + 1)
            } else {
                tab.title().to_string()
            };
            // Truncate long titles
            if title.len() > 20 {
                format!("{}...", &title[..17])
            } else {
                title
            }
        })
        .collect();

    // Create the tabs widget
    let tabs_widget = Tabs::new(titles)
        .select(selected_index)
        .style(style.unselected)
        .highlight_style(style.selected)
        .divider(style.separator);

    tabs_widget.render(area, buf);
}

/// Render a single pane's content from terminal state to the buffer
pub fn render_pane_content(pane: &AhPane, area: Rect, buf: &mut Buffer) {
    let terminal_state = pane.terminal_state();
    render_terminal_state(terminal_state, area, buf);
}

/// Render terminal state to a ratatui buffer
///
/// This converts vt100 screen content to ratatui cells with proper colors and styles.
pub fn render_terminal_state(terminal_state: &TerminalState, area: Rect, buf: &mut Buffer) {
    let screen = terminal_state.parser().screen();
    let (screen_rows, screen_cols) = screen.size();

    // Render each visible row
    for row_idx in 0..area.height.min(screen_rows) {
        for col_idx in 0..area.width.min(screen_cols) {
            let cell = screen.cell(row_idx, col_idx);
            if let Some(cell) = cell {
                let buf_x = area.x + col_idx;
                let buf_y = area.y + row_idx;

                if buf_x < buf.area.width && buf_y < buf.area.height {
                    let buf_cell = buf.cell_mut((buf_x, buf_y)).unwrap();

                    // Get the character (handle wide characters)
                    let ch = cell.contents();
                    if !ch.is_empty() {
                        // Set the character
                        buf_cell.set_symbol(ch);
                    } else {
                        buf_cell.set_symbol(" ");
                    }

                    // Convert vt100 colors to ratatui colors
                    let fg_color = vt100_color_to_ratatui(cell.fgcolor());
                    let bg_color = vt100_color_to_ratatui(cell.bgcolor());

                    let mut style = Style::default();

                    if let Some(fg) = fg_color {
                        style = style.fg(fg);
                    }
                    if let Some(bg) = bg_color {
                        style = style.bg(bg);
                    }

                    // Handle text attributes
                    if cell.bold() {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    if cell.dim() {
                        style = style.add_modifier(Modifier::DIM);
                    }
                    if cell.italic() {
                        style = style.add_modifier(Modifier::ITALIC);
                    }
                    if cell.underline() {
                        style = style.add_modifier(Modifier::UNDERLINED);
                    }
                    if cell.inverse() {
                        // Swap foreground and background
                        let (fg, bg) = (style.bg, style.fg);
                        style = style.fg(bg.unwrap_or(Color::Black)).bg(fg.unwrap_or(Color::White));
                    }

                    buf_cell.set_style(style);
                }
            }
        }
    }

    // Render cursor if visible
    let cursor_pos = screen.cursor_position();
    let cursor_x = area.x + cursor_pos.1;
    let cursor_y = area.y + cursor_pos.0;

    if cursor_x < area.x + area.width && cursor_y < area.y + area.height && !screen.hide_cursor() {
        if let Some(cell) = buf.cell_mut((cursor_x, cursor_y)) {
            // Invert the cursor cell
            let current_style = cell.style();
            let inverted = current_style.add_modifier(Modifier::REVERSED);
            cell.set_style(inverted);
        }
    }
}

/// Convert a vt100 color to a ratatui color
fn vt100_color_to_ratatui(color: vt100::Color) -> Option<Color> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(idx) => Some(match idx {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::White,
            8 => Color::DarkGray,
            9 => Color::LightRed,
            10 => Color::LightGreen,
            11 => Color::LightYellow,
            12 => Color::LightBlue,
            13 => Color::LightMagenta,
            14 => Color::LightCyan,
            15 => Color::Gray,
            _ => Color::Indexed(idx),
        }),
        vt100::Color::Rgb(r, g, b) => Some(Color::Rgb(r, g, b)),
    }
}

/// Render a pane with its border
pub fn render_pane_with_border(
    pane: &AhPane,
    area: Rect,
    buf: &mut Buffer,
    is_focused: bool,
    border_style: &BorderStyle,
) {
    let style = if is_focused {
        border_style.focused
    } else {
        border_style.unfocused
    };

    // Create the border block
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(style)
        .border_set(border_style.border_set);

    // Get the inner area for content
    let inner_area = block.inner(area);

    // Render the border
    block.render(area, buf);

    // Render the pane content in the inner area
    render_pane_content(pane, inner_area, buf);
}

/// Render all panes in a tab according to its layout
pub fn render_tab_panes(
    tab: &AhTab,
    area: Rect,
    buf: &mut Buffer,
    show_borders: bool,
    border_style: &BorderStyle,
) {
    if tab.is_zoomed() {
        // In zoom mode, render only the zoomed pane
        if let Some(zoomed_id) = tab.zoomed_pane_id() {
            if let Some(pane) = tab.get_pane(zoomed_id) {
                if show_borders {
                    render_pane_with_border(pane, area, buf, true, border_style);
                } else {
                    render_pane_content(pane, area, buf);
                }
            }
        }
        return;
    }

    // Render each pane according to its calculated layout position
    let focused_id = tab.focused_pane_id();

    for (pane_id, pane) in tab.panes() {
        if let Some(pane_rect) = tab.layout().get_pane_rect(pane_id) {
            // Ensure the pane rect is within the available area
            let clamped_rect = clamp_rect(pane_rect, area);

            if clamped_rect.width > 0 && clamped_rect.height > 0 {
                let is_focused = pane_id == focused_id;

                if show_borders {
                    render_pane_with_border(pane, clamped_rect, buf, is_focused, border_style);
                } else {
                    render_pane_content(pane, clamped_rect, buf);
                }
            }
        }
    }
}

/// Clamp a rectangle to fit within another rectangle
fn clamp_rect(inner: Rect, outer: Rect) -> Rect {
    let x = inner.x.max(outer.x);
    let y = inner.y.max(outer.y);
    let max_x = (inner.x + inner.width).min(outer.x + outer.width);
    let max_y = (inner.y + inner.height).min(outer.y + outer.height);

    Rect {
        x,
        y,
        width: max_x.saturating_sub(x),
        height: max_y.saturating_sub(y),
    }
}

/// A widget for rendering a single pane
pub struct PaneWidget<'a> {
    pane: &'a AhPane,
    is_focused: bool,
    show_border: bool,
    border_style: BorderStyle,
}

impl<'a> PaneWidget<'a> {
    pub fn new(pane: &'a AhPane) -> Self {
        Self {
            pane,
            is_focused: false,
            show_border: true,
            border_style: BorderStyle::default(),
        }
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.is_focused = focused;
        self
    }

    pub fn show_border(mut self, show: bool) -> Self {
        self.show_border = show;
        self
    }

    pub fn border_style(mut self, style: BorderStyle) -> Self {
        self.border_style = style;
        self
    }
}

impl Widget for PaneWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if self.show_border {
            render_pane_with_border(self.pane, area, buf, self.is_focused, &self.border_style);
        } else {
            render_pane_content(self.pane, area, buf);
        }
    }
}

/// A widget for rendering a tab with all its panes
pub struct TabWidget<'a> {
    tab: &'a AhTab,
    show_borders: bool,
    border_style: BorderStyle,
}

impl<'a> TabWidget<'a> {
    pub fn new(tab: &'a AhTab) -> Self {
        Self {
            tab,
            show_borders: true,
            border_style: BorderStyle::default(),
        }
    }

    pub fn show_borders(mut self, show: bool) -> Self {
        self.show_borders = show;
        self
    }

    pub fn border_style(mut self, style: BorderStyle) -> Self {
        self.border_style = style;
        self
    }
}

impl Widget for TabWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        render_tab_panes(self.tab, area, buf, self.show_borders, &self.border_style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_state::TerminalState;

    /// Verifies basic terminal state rendering
    #[test]
    fn test_render_terminal_state() {
        let mut terminal_state = TerminalState::new(10, 20);
        terminal_state.process_data(b"Hello, World!");

        let area = Rect::new(0, 0, 20, 10);
        let mut buf = Buffer::empty(area);

        render_terminal_state(&terminal_state, area, &mut buf);

        // Check that "Hello, World!" appears in the buffer
        let content: String = (0..13).map(|i| buf.cell((i, 0)).unwrap().symbol()).collect();
        assert_eq!(content, "Hello, World!");
    }

    /// The agent's bold, dim, italic and underline reach the pane's cells, on
    /// their own words only
    /// (issues/2026-11-03-the-session-viewer-drops-the-dim-attribute-so-claude-codes-suggestions-look-typed.org).
    /// Reverse is drawn by swapping the colours, so it is not a modifier here.
    #[test]
    fn test_render_terminal_state_keeps_text_attributes() {
        let mut terminal_state = TerminalState::new(1, 20);
        terminal_state
            .process_data(b"\x1b[1mB\x1b[0m\x1b[2mD\x1b[0m\x1b[3mI\x1b[0m\x1b[4mU\x1b[0mP");

        let area = Rect::new(0, 0, 20, 1);
        let mut buf = Buffer::empty(area);
        render_terminal_state(&terminal_state, area, &mut buf);

        let all = Modifier::BOLD | Modifier::DIM | Modifier::ITALIC | Modifier::UNDERLINED;
        let expected = [
            ("B", Modifier::BOLD),
            ("D", Modifier::DIM),
            ("I", Modifier::ITALIC),
            ("U", Modifier::UNDERLINED),
            ("P", Modifier::empty()),
        ];
        for (col, (symbol, modifier)) in expected.into_iter().enumerate() {
            let cell = buf.cell((col as u16, 0)).unwrap();
            assert_eq!(cell.symbol(), symbol, "col {col}");
            assert_eq!(cell.modifier & all, modifier, "attributes of {symbol:?}");
        }
    }

    /// Verifies vt100 color conversion
    #[test]
    fn test_color_conversion() {
        assert_eq!(vt100_color_to_ratatui(vt100::Color::Default), None);
        assert_eq!(
            vt100_color_to_ratatui(vt100::Color::Idx(1)),
            Some(Color::Red)
        );
        assert_eq!(
            vt100_color_to_ratatui(vt100::Color::Rgb(255, 128, 64)),
            Some(Color::Rgb(255, 128, 64))
        );
    }

    /// Verifies rect clamping
    #[test]
    fn test_clamp_rect() {
        let outer = Rect::new(10, 10, 20, 20);
        let inner = Rect::new(5, 5, 30, 30);

        let clamped = clamp_rect(inner, outer);

        assert_eq!(clamped.x, 10);
        assert_eq!(clamped.y, 10);
        assert_eq!(clamped.width, 20);
        assert_eq!(clamped.height, 20);
    }
}
