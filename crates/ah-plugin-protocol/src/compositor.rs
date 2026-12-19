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

use crate::palette::FramePalette;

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
/// columns of a wide cell, or its full grapheme cluster (with any trailing
/// ZWJ trimmed so ratatui does not join the next cell's character to it)
/// whenever `unicode-width` agrees with the cell's expected display width
/// (`2` when `cell.is_wide() && !in_last_column`, else `1`).
///
/// That preserves both wide multi-codepoint clusters (VARIATION SELECTOR-16
/// emoji presentation like `⚠️`, ZWJ sequences like `❤️‍🔥`, skin-tone
/// modifiers, flags) and narrow width-1 clusters (VARIATION SELECTOR-15 text
/// presentation like Qwen's `◆\u{fe0e}` headings, or combining diacritical
/// marks like `e\u{0301}`), while still clamping wide clusters in the last
/// column (`in_last_column == true`) to their 1-column base glyph. An empty
/// cell, or one starting with a control character, draws a blank.
#[must_use]
pub fn cell_symbol(cell: &vt100::Cell, in_last_column: bool) -> &str {
    let contents = cell.contents();
    match contents.chars().next() {
        Some(c) if !c.is_control() && contents.len() > c.len_utf8() => {
            let cluster = contents.trim_end_matches('\u{200d}');
            let expected_width = if cell.is_wide() && !in_last_column {
                2
            } else {
                1
            };
            if unicode_width::UnicodeWidthStr::width(cluster) == expected_width {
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
/// that carry the terminal-default background. Colours are drawn as the frame
/// names them; [`composite_ansi_into_rect_with`] draws them in a theme's roles.
pub fn composite_ansi_into_rect(ansi: &[u8], area: Rect, buf: &mut Buffer, default_bg: Color) {
    composite(ansi, area, buf, default_bg, &map_fg, &|c| {
        map_bg(c, default_bg)
    });
}

/// [`composite_ansi_into_rect`] with palette parity
/// (`specs/Design-System/UI-Kit.md` § "`ah-tui-kit`: the TUI side"): each
/// of the frame's 16 ANSI colour indices is drawn in the theme colour
/// `palette` gives it at its rung, and at the `none` rung no cell carries a
/// colour while the attributes stay ([`FramePalette`]).
pub fn composite_ansi_into_rect_with(
    ansi: &[u8],
    area: Rect,
    buf: &mut Buffer,
    default_bg: Color,
    palette: &FramePalette,
) {
    let box_bg = palette.background(default_bg);
    composite(ansi, area, buf, box_bg, &|c| palette.map_fg(c), &|c| {
        palette.map_bg(c, default_bg)
    });
}

/// The shared compositing loop: `fg`/`bg` map the parser's colours, and
/// `empty_bg` fills a cell the parser has none for.
fn composite(
    ansi: &[u8],
    area: Rect,
    buf: &mut Buffer,
    empty_bg: Color,
    fg: &dyn Fn(vt100::Color) -> Color,
    bg: &dyn Fn(vt100::Color) -> Color,
) {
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
                target.set_style(Style::default().bg(empty_bg));
                continue;
            };

            // The parser has the box's width: a cell in its last column is
            // never wide, and cell_symbol draws a narrow cell's first
            // character.
            let symbol = cell_symbol(cell, false);
            let style = Style::default()
                .fg(fg(cell.fgcolor()))
                .bg(bg(cell.bgcolor()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_symbol_preserves_vs15_and_combining_marks_in_narrow_cells() {
        let mut parser = vt100::Parser::new(2, 20, 0);
        parser.process("  \u{25c6}\u{fe0e} Heading\r\ne\u{0301} \u{26a0}\u{fe0f}!".as_bytes());
        let screen = parser.screen();

        let diamond = screen.cell(0, 2).expect("diamond cell");
        assert!(!diamond.is_wide());
        assert_eq!(cell_symbol(diamond, false), "\u{25c6}\u{fe0e}");

        let accented = screen.cell(1, 0).expect("accented cell");
        assert!(!accented.is_wide());
        assert_eq!(cell_symbol(accented, false), "e\u{0301}");

        let warning = screen.cell(1, 2).expect("warning cell");
        assert!(warning.is_wide());
        assert_eq!(cell_symbol(warning, false), "\u{26a0}\u{fe0f}");
        // Clamped to its 1-column base glyph when at the last column.
        assert_eq!(cell_symbol(warning, true), "\u{26a0}");
    }
}
