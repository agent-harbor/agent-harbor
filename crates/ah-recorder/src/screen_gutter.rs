// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gutter a third-party agent keeps at the edges of its own screen,
//! measured from that screen (`specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ5, § Gutters). The session viewer's status row sits under the
//! agent's screen and keeps the same blank columns at its two ends, so it
//! lines up with the agent's own footer whatever agent it is.
//!
//! [`measure_screen_gutter`] is the measurement: a pure function of a screen
//! grid. [`GutterTracker`] is the hysteresis that decides when a new
//! measurement replaces the applied gutter. [`crate::TerminalState`] owns a
//! tracker and feeds it on each full redraw of the agent's screen and on each
//! resize, so the native live recorder, the post-record viewer and the replay
//! viewer, which all draw the agent's screen from a `TerminalState`, measure
//! the same way.
//!
//! The rules (SVSB-AREQ5, amended 2026-11-12):
//!
//! - The **measured row** is the bottom-most row of the screen that has a
//!   non-blank cell and is not made only of rule characters.
//! - A cell is **blank** when it shows no glyph (its content is empty or a
//!   space) and paints no background (the default background color, not in
//!   inverse video). A space on a colored background is a visible bar, so it
//!   is not blank.
//! - The **rule characters** are the Box Drawing block (U+2500–U+257F: the
//!   `─` rules Claude Code and agy draw around their prompts, `━ ═ ╭ ╯ │ ╹`),
//!   the Block Elements block (U+2580–U+259F: opencode's `▀▀▀` edge under its
//!   composer) and the ASCII rule characters `-`, `_` and `=` (Codex's
//!   non-interactive `--------` rows). A row whose non-blank cells all hold
//!   rule characters is a separator, not text, and is skipped.
//! - A **wide character** (two columns) covers its cell and the continuation
//!   cell after it: the row's last non-blank column is the continuation's.
//! - The **left gutter** is the number of blank cells before the row's first
//!   non-blank cell, the **right gutter** the number after its last.
//! - A side whose blank run is wider than [`MAX_GUTTER`] does not reach that
//!   edge, and the right side reaches the right edge only when its blank run
//!   is at most the left one (right-aligned text or a full-width frame). A
//!   side that does not reach its edge says nothing about that margin: it
//!   mirrors the other side. A row that reaches neither edge (centered text)
//!   measures nothing.

use vt100::{Cell, Color, Screen};

/// The widest gutter a measurement gives, in columns; also the widest one
/// the configuration may set (`tui.status-bar.gutter`).
pub const MAX_GUTTER: u16 = 4;

/// Blank columns at the two ends of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gutter {
    pub left: u16,
    pub right: u16,
}

impl Gutter {
    /// The same gutter at both ends.
    pub const fn both(columns: u16) -> Self {
        Self {
            left: columns,
            right: columns,
        }
    }
}

impl From<u16> for Gutter {
    /// The same gutter at both ends ([`Gutter::both`]).
    fn from(columns: u16) -> Self {
        Self::both(columns)
    }
}

/// Whether `ch` is a rule character: Box Drawing (U+2500–U+257F), Block
/// Elements (U+2580–U+259F), or the ASCII `-`, `_`, `=`.
pub fn is_rule_char(ch: char) -> bool {
    matches!(ch, '\u{2500}'..='\u{259F}' | '-' | '_' | '=')
}

/// Whether `cell` is blank: no glyph (empty, or only spaces) and no
/// background of its own (the default background, not inverse video).
fn is_blank(cell: &Cell) -> bool {
    cell.contents().chars().all(|ch| ch == ' ')
        && cell.bgcolor() == Color::Default
        && !cell.inverse()
}

/// The extent of one row's non-blank cells: the first non-blank column, the
/// last column a non-blank cell covers, and whether every non-blank cell holds
/// only rule characters. `None` for a blank row.
fn row_extent(screen: &Screen, row: u16, cols: u16) -> Option<(u16, u16, bool)> {
    let mut first = None;
    let mut last = 0;
    let mut only_rules = true;
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else {
            continue;
        };
        // A wide character's continuation cell belongs to the character
        // before it, which already counted it.
        if cell.is_wide_continuation() || is_blank(cell) {
            continue;
        }
        first.get_or_insert(col);
        last = if cell.is_wide() {
            col.saturating_add(1).min(cols - 1)
        } else {
            col
        };
        let contents = cell.contents();
        // A non-blank cell without a glyph paints a background: not a rule.
        only_rules &= !contents.trim().is_empty() && contents.chars().all(is_rule_char);
    }
    first.map(|first| (first, last, only_rules))
}

/// The gutter of a row whose first non-blank cell has `left` blank cells
/// before it and whose last has `right` after it, clamped to
/// [`MAX_GUTTER`]; `None` when the row reaches neither edge.
pub fn row_gutter(left: u16, right: u16) -> Option<Gutter> {
    let reaches_left = left <= MAX_GUTTER;
    let reaches_right = right <= MAX_GUTTER && right <= left;
    match (reaches_left, reaches_right) {
        (true, true) => Some(Gutter { left, right }),
        // A left-aligned row says nothing about the right margin.
        (true, false) => Some(Gutter::both(left)),
        // A right-aligned row says nothing about the left margin.
        (false, true) => Some(Gutter::both(right)),
        (false, false) => None,
    }
}

/// Measure the gutter of `screen`, the agent's own screen (the rules are in
/// the module documentation). `None` when the screen has no measurable row:
/// it is blank, holds only rules, or its bottom-most text reaches neither
/// edge.
pub fn measure_screen_gutter(screen: &Screen) -> Option<Gutter> {
    let (rows, cols) = screen.size();
    if cols == 0 {
        return None;
    }
    (0..rows)
        .rev()
        .filter_map(|row| row_extent(screen, row, cols))
        .find(|&(_, _, only_rules)| !only_rules)
        .and_then(|(first, last, _)| row_gutter(first, cols - 1 - last))
}

/// The hysteresis between measurements and the applied gutter: a measured
/// value is applied once the same value has been measured twice in a row, so
/// a frame that happens to end differently (a transient status line) does
/// not move the status row back and forth.
///
/// Until a value has been applied, [`Self::applied`] is `None` and the status
/// row uses its fallback (the gutter table of
/// `specs/Session-Viewer-Status-Bar.md` § Gutters).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GutterTracker {
    applied: Option<Gutter>,
    candidate: Option<Gutter>,
}

impl GutterTracker {
    /// Take one measurement. A screen with nothing to measure (`None`) is
    /// not a measurement: it neither confirms nor breaks a candidate.
    pub fn observe(&mut self, measured: Option<Gutter>) {
        let Some(measured) = measured else {
            return;
        };
        if self.applied == Some(measured) {
            self.candidate = None;
        } else if self.candidate == Some(measured) {
            self.applied = Some(measured);
            self.candidate = None;
        } else {
            self.candidate = Some(measured);
        }
    }

    /// The gutter measured twice in a row most recently, or `None` before
    /// any has been.
    pub fn applied(&self) -> Option<Gutter> {
        self.applied
    }
}

#[cfg(test)]
mod tests {
    //! The measurement's rules one by one, on screens drawn through the real
    //! vt100 parser. Real agents' screens are measured in
    //! `crates/ah-tui/tests/status_row_gutter.rs`.

    use super::*;

    fn screen(cols: u16, rows: u16, bytes: &str) -> vt100::Parser {
        let mut parser = vt100::Parser::new(rows, cols, 0);
        parser.process(bytes.as_bytes());
        parser
    }

    fn measure(cols: u16, bytes: &str) -> Option<Gutter> {
        measure_screen_gutter(screen(cols, 6, bytes).screen())
    }

    #[test]
    fn a_left_aligned_row_mirrors_its_left_gutter() {
        assert_eq!(measure(40, "  short"), Some(Gutter::both(2)));
        assert_eq!(measure(40, "short"), Some(Gutter::both(0)));
    }

    #[test]
    fn a_row_reaching_the_right_edge_measures_both_sides() {
        // 2 blank cells, 37 glyphs, 1 blank cell.
        let row = format!("  {}", "x".repeat(37));
        assert_eq!(measure(40, &row), Some(Gutter { left: 2, right: 1 }));
        // The right run equal to the left one still reaches the edge.
        let row = format!("  {}", "x".repeat(36));
        assert_eq!(measure(40, &row), Some(Gutter::both(2)));
        // One wider does not: the right mirrors the left.
        let row = format!("  {}", "x".repeat(35));
        assert_eq!(measure(40, &row), Some(Gutter::both(2)));
    }

    #[test]
    fn a_right_aligned_row_mirrors_its_right_gutter() {
        let row = format!("{}model", " ".repeat(35));
        assert_eq!(measure(40, &row), Some(Gutter::both(0)));
        let row = format!("{}model", " ".repeat(33));
        assert_eq!(measure(40, &row), Some(Gutter::both(2)));
    }

    #[test]
    fn a_centered_row_measures_nothing() {
        let row = format!("{}centered", " ".repeat(16));
        assert_eq!(measure(40, &row), None);
    }

    #[test]
    fn gutters_are_clamped_to_four() {
        // 4 reaches, 5 does not.
        assert_eq!(measure(40, "    four"), Some(Gutter::both(4)));
        let row = format!("     {}", "x".repeat(35));
        assert_eq!(measure(40, &row), Some(Gutter::both(0)));
        assert_eq!(row_gutter(5, 5), None);
        assert_eq!(row_gutter(4, 4), Some(Gutter::both(4)));
    }

    #[test]
    fn rule_rows_are_skipped() {
        let bytes = format!(
            "  text\r\n{}\r\n {}\r\n--------\r\n\u{2579}\u{2580}\u{2580}",
            "\u{2500}".repeat(40),
            "\u{2550}".repeat(10)
        );
        assert_eq!(measure(40, &bytes), Some(Gutter::both(2)));
        // A row of rules and text is text.
        assert_eq!(
            measure(40, "  text\r\n\u{2570}\u{2500} model \u{2500}\u{256F}"),
            Some(Gutter::both(0))
        );
    }

    #[test]
    fn blank_rows_below_are_skipped_and_a_blank_screen_measures_nothing() {
        assert_eq!(measure(40, "   text\r\n\r\n\r\n"), Some(Gutter::both(3)));
        assert_eq!(measure(40, ""), None);
        assert_eq!(measure(40, &"\u{2500}".repeat(40)), None);
    }

    #[test]
    fn a_colored_background_is_not_blank() {
        // A bar of spaces on a blue background from the first column.
        assert_eq!(
            measure(40, "\x1b[44m   \x1b[m  text"),
            Some(Gutter::both(0))
        );
        // Inverse video paints a background too.
        assert_eq!(measure(40, "  \x1b[7m \x1b[m"), Some(Gutter::both(2)));
        // A colored foreground on a space paints nothing.
        assert_eq!(measure(40, "\x1b[31m  \x1b[mtext"), Some(Gutter::both(2)));
    }

    #[test]
    fn a_wide_character_covers_two_columns() {
        // 38 columns of text ending in a wide character: the last column it
        // covers is 39, the right edge.
        let row = format!("  {}\u{4E2D}", "x".repeat(36));
        assert_eq!(measure(40, &row), Some(Gutter { left: 2, right: 0 }));
        // A wide character first.
        assert_eq!(measure(40, " \u{4E2D}x"), Some(Gutter::both(1)));
    }

    #[test]
    fn the_tracker_applies_a_value_seen_twice_in_a_row() {
        let a = Gutter::both(0);
        let b = Gutter::both(2);
        let mut tracker = GutterTracker::default();
        tracker.observe(Some(a));
        assert_eq!(tracker.applied(), None, "one measurement is not enough");
        tracker.observe(None);
        assert_eq!(tracker.applied(), None, "nothing measured changes nothing");
        tracker.observe(Some(a));
        assert_eq!(tracker.applied(), Some(a));
        // A, B, A, B: never twice in a row.
        for measured in [b, a, b, a, b] {
            tracker.observe(Some(measured));
            assert_eq!(tracker.applied(), Some(a), "{measured:?}");
        }
        tracker.observe(Some(b));
        assert_eq!(tracker.applied(), Some(b));
    }
}
