// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compositing a plugin's ANSI terminal frame into a host-allocated `Rect`.
//!
//! This is the `tui-term` / tmux-pane technique the TUI spec calls for: the host
//! allocates a fixed-size box, the plugin renders an ANSI terminal frame sized to
//! that box, and `ah-tui` runs a VT parser over the bytes and blits the resulting
//! screen grid into the box's `Rect` in the ratatui `Buffer`. Because the parser
//! renders into a fixed-size virtual screen, a plugin can never draw outside its
//! box — the compositor clips to `area`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

/// Map a vt100 foreground color to a ratatui color.
fn map_fg(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Map a vt100 background color to a ratatui color, substituting `default_bg`
/// for the terminal-default background so the box inherits the TUI theme.
fn map_bg(c: vt100::Color, default_bg: Color) -> Color {
    match c {
        vt100::Color::Default => default_bg,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// The ratatui modifiers for the text attributes of a vt100 cell: bold (SGR 1),
/// dim (SGR 2), italic (SGR 3), underline (SGR 4) and reverse (SGR 7).
///
/// These are every attribute the vt100 parser tracks; it ignores blink (SGR 5),
/// hidden (SGR 8) and strikethrough (SGR 9), so those never reach a cell. Each
/// renderer that turns a parsed screen back into ratatui styles (plugin boxes
/// here, the session viewer in `ah-tui`) uses this so they all keep the same
/// attributes. See <https://en.wikipedia.org/wiki/ANSI_escape_code#SGR>.
pub fn cell_modifiers(cell: &vt100::Cell) -> Modifier {
    let mut modifiers = Modifier::empty();
    if cell.bold() {
        modifiers |= Modifier::BOLD;
    }
    if cell.dim() {
        modifiers |= Modifier::DIM;
    }
    if cell.italic() {
        modifiers |= Modifier::ITALIC;
    }
    if cell.underline() {
        modifiers |= Modifier::UNDERLINED;
    }
    if cell.inverse() {
        modifiers |= Modifier::REVERSED;
    }
    modifiers
}

/// The text a vt100 cell is drawn with in a ratatui buffer
/// (`specs/Plugin-Framework.md`, "The Frame Protocol", TUI "Cells"; the
/// session viewer follows the same rule, `specs/ah-agent-record.md` § 7.2).
///
/// A cell draws its first character, which ratatui lays out over both
/// columns of a wide cell. A wide cell holding more than one character (a
/// character the parser made wide with VARIATION SELECTOR-16, or an emoji
/// cluster: a ZWJ sequence, an emoji with a skin-tone modifier, a flag)
/// draws them all, which ratatui lays out as one grapheme two columns wide,
/// when `unicode-width` measures them two columns wide and `in_last_column`
/// is false: its first character alone can be one column wide (`❤` of
/// `❤️‍🔥`, a regional indicator). A ZWJ the cluster ends with is left out,
/// so ratatui does not join the next cell's character to it. A caller whose
/// parser is wider than the grid the cell was laid out on passes
/// `in_last_column` for that grid's last column, where the cell was one
/// column wide. An empty cell, or one starting with a control character,
/// draws a blank.
#[must_use]
pub fn cell_symbol(cell: &vt100::Cell, in_last_column: bool) -> &str {
    let contents = cell.contents();
    match contents.chars().next() {
        Some(c) if !c.is_control() && cell.is_wide() && contents.len() > c.len_utf8() => {
            let cluster = contents.trim_end_matches('\u{200d}');
            if !in_last_column && unicode_width::UnicodeWidthStr::width(cluster) == 2 {
                cluster
            } else {
                &contents[..c.len_utf8()]
            }
        }
        Some(c) if !c.is_control() => &contents[..c.len_utf8()],
        _ => " ",
    }
}

/// VT-parse `ansi` sized to `area` and composite the resulting screen into the
/// buffer, clipped to `area`. `default_bg` is the theme background used for cells
/// that carry the terminal-default background.
pub fn composite_ansi_into_rect(ansi: &[u8], area: Rect, buf: &mut Buffer, default_bg: Color) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let rows = area.height;
    let cols = area.width;
    let mut parser = vt100::Parser::new(rows, cols, 0);
    parser.process(ansi);
    let screen = parser.screen();

    for row in 0..rows {
        for col in 0..cols {
            let x = area.x + col;
            let y = area.y + row;
            let target = &mut buf[(x, y)];

            let Some(cell) = screen.cell(row, col) else {
                target.set_char(' ');
                target.set_style(Style::default().bg(default_bg));
                continue;
            };

            // The parser has the box's width: a cell in its last column is
            // never wide, and cell_symbol draws a narrow cell's first
            // character.
            let symbol = cell_symbol(cell, false);
            let style = Style::default()
                .fg(map_fg(cell.fgcolor()))
                .bg(map_bg(cell.bgcolor(), default_bg))
                .add_modifier(cell_modifiers(cell));
            target.set_symbol(symbol);
            target.set_style(style);
        }
    }
}

/// A diffable, text-only snapshot of a composited box: one `String` per row,
/// plus the set of (row, col) cells that carry the BOLD modifier. Useful for
/// golden cell-grid snapshots (T2) without depending on a real terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellGridSnapshot {
    /// The visible text of each row, left-to-right.
    pub rows: Vec<String>,
    /// `(row, col)` coordinates whose cell is rendered bold.
    pub bold_cells: Vec<(u16, u16)>,
}

/// Composite `ansi` into a `w`×`h` box and return a text cell-grid snapshot.
pub fn render_ansi_to_grid(ansi: &[u8], w: u16, h: u16) -> CellGridSnapshot {
    let area = Rect::new(0, 0, w, h);
    let mut buf = Buffer::empty(area);
    composite_ansi_into_rect(ansi, area, &mut buf, Color::Reset);

    let mut rows = Vec::with_capacity(h as usize);
    let mut bold_cells = Vec::new();
    for row in 0..h {
        let mut line = String::with_capacity(w as usize);
        for col in 0..w {
            let cell = &buf[(col, row)];
            line.push_str(cell.symbol());
            if cell.modifier.contains(Modifier::BOLD) {
                bold_cells.push((row, col));
            }
        }
        rows.push(line.trim_end().to_string());
    }
    CellGridSnapshot { rows, bold_cells }
}
