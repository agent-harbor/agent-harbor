// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Utility functions for rendering terminal-friendly tables with full grid borders.
//!
//! This module provides functions to render tables with Unicode box-drawing characters,
//! including row and column borders (full grid style). The implementation manually
//! constructs tables using box-drawing characters to provide consistent formatting
//! across different terminal widths.
//!
//! # Example
//!
//! ```ignore
//! use ah_cli::table_utils::{GridTable, GridStyle};
//!
//! let table = GridTable::new()
//!     .title("My Table")
//!     .headers(vec!["Name", "Value"])
//!     .row(vec!["foo", "bar"])
//!     .row(vec!["baz", "qux"]);
//!
//! print!("{}", table.render());
//! ```

#![allow(clippy::disallowed_methods)] // Table rendering needs to use terminal APIs

use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

/// Box-drawing characters for grid-style tables.
/// Uses Unicode box-drawing block (U+2500-U+257F).
/// Reference: https://en.wikipedia.org/wiki/Box-drawing_character
mod box_chars {
    // Corners
    pub const TOP_LEFT: &str = "┌";
    pub const TOP_RIGHT: &str = "┐";
    pub const BOTTOM_LEFT: &str = "└";
    pub const BOTTOM_RIGHT: &str = "┘";

    // T-junctions
    pub const TOP_TEE: &str = "┬";
    pub const BOTTOM_TEE: &str = "┴";
    pub const LEFT_TEE: &str = "├";
    pub const RIGHT_TEE: &str = "┤";

    // Cross
    pub const CROSS: &str = "┼";

    // Lines
    pub const HORIZONTAL: &str = "─";
    pub const VERTICAL: &str = "│";
}

/// A styled cell in the grid table.
#[derive(Clone)]
pub struct StyledCell {
    /// The text content of the cell.
    pub content: String,
    /// The style to apply to the cell content.
    pub style: Style,
}

impl StyledCell {
    /// Create a new styled cell with default style.
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            style: Style::default(),
        }
    }

    /// Create a new styled cell with a specific style.
    pub fn styled(content: impl Into<String>, style: Style) -> Self {
        Self {
            content: content.into(),
            style,
        }
    }

    /// Get the display width of the cell content (handles Unicode properly).
    fn display_width(&self) -> usize {
        self.content.width()
    }
}

impl<T: Into<String>> From<T> for StyledCell {
    fn from(value: T) -> Self {
        StyledCell::new(value)
    }
}

/// A grid-style table with full row and column borders.
///
/// This table implementation uses Unicode box-drawing characters to create
/// a complete grid with borders around every cell.
pub struct GridTable {
    /// Optional title displayed in the top border.
    title: Option<String>,
    /// Header row cells.
    headers: Vec<StyledCell>,
    /// Data rows, each containing cells.
    rows: Vec<Vec<StyledCell>>,
    /// Style for the header row.
    header_style: Style,
    /// Whether to render in compact mode (no borders/grid).
    compact: bool,
    /// Whether columns shrink (and cells truncate) to the terminal's width.
    fit_to_terminal: bool,
}

impl GridTable {
    /// Create a new empty grid table.
    pub fn new() -> Self {
        Self {
            title: None,
            headers: Vec::new(),
            rows: Vec::new(),
            header_style: Style::default().add_modifier(Modifier::BOLD),
            compact: false,
            fit_to_terminal: true,
        }
    }

    /// Enable compact mode (no borders, no grid lines, minimal spacing).
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// Whether to shrink the columns to the terminal's width (the default).
    /// Off, every cell is printed whole: for output that goes to a pipe or a
    /// file, where the 80-column fallback would truncate values a reader or a
    /// script needs.
    pub fn fit_to_terminal(mut self, fit: bool) -> Self {
        self.fit_to_terminal = fit;
        self
    }

    /// Set the table title (displayed in the top border).
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set the header row.
    pub fn headers<I, T>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<StyledCell>,
    {
        self.headers = headers.into_iter().map(|h| h.into()).collect();
        self
    }

    /// Add a data row.
    pub fn row<I, T>(mut self, cells: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<StyledCell>,
    {
        self.rows.push(cells.into_iter().map(|c| c.into()).collect());
        self
    }

    /// Set the style for header cells.
    #[allow(dead_code)]
    pub fn header_style(mut self, style: Style) -> Self {
        self.header_style = style;
        self
    }

    /// Calculate column widths based on content and available terminal width.
    fn calculate_column_widths(&self) -> Vec<usize> {
        let num_cols = self.headers.len();
        if num_cols == 0 {
            return Vec::new();
        }

        // Calculate minimum width needed for each column based on content
        let mut min_widths: Vec<usize> = self.headers.iter().map(|h| h.display_width()).collect();

        for row in &self.rows {
            for (i, cell) in row.iter().enumerate() {
                if i < min_widths.len() {
                    min_widths[i] = min_widths[i].max(cell.display_width());
                }
            }
        }
        if !self.fit_to_terminal {
            return min_widths;
        }

        // Get terminal width and calculate available space
        let terminal_width = get_terminal_width() as usize;
        let (border_overhead, padding_overhead) = if self.compact {
            // Compact mode: no borders, just 2 spaces between columns
            (0, (num_cols - 1) * 2) // 2 spaces between each column
        } else {
            // Grid mode: left border (1) + column separators (num_cols - 1) + right border (1) + padding (2 per col)
            (1 + (num_cols - 1) + 1, num_cols * 2) // │col│col│col│
        };
        let available = terminal_width.saturating_sub(border_overhead + padding_overhead);

        // Calculate total minimum width needed
        let total_min: usize = min_widths.iter().sum();

        if total_min <= available {
            // All content fits, use minimum widths
            min_widths
        } else {
            // Need to shrink columns proportionally
            let scale = available as f64 / total_min as f64;
            min_widths
                .iter()
                .map(|w| ((*w as f64 * scale).floor() as usize).max(3)) // Minimum 3 chars
                .collect()
        }
    }

    /// Render the table to a string.
    pub fn render(&self) -> String {
        if self.headers.is_empty() {
            return String::new();
        }

        let col_widths = self.calculate_column_widths();
        let mut output = String::new();

        if self.compact {
            // Compact mode: no borders, just content with spacing
            // Header row (bold)
            output.push_str(&self.render_compact_row(
                &self.headers,
                &col_widths,
                Some(self.header_style),
            ));
            output.push('\n');

            // Data rows
            for row in &self.rows {
                output.push_str(&self.render_compact_row(row, &col_widths, None));
                output.push('\n');
            }
        } else {
            // Grid mode: full borders
            // Top border with optional title
            output.push_str(&self.render_top_border(&col_widths));
            output.push('\n');

            // Header row
            output.push_str(&self.render_row(&self.headers, &col_widths, Some(self.header_style)));
            output.push('\n');

            // Header separator (thicker line under header)
            output.push_str(&self.render_separator(&col_widths, true));
            output.push('\n');

            // Data rows with separators
            for (i, row) in self.rows.iter().enumerate() {
                output.push_str(&self.render_row(row, &col_widths, None));
                output.push('\n');

                // Add separator between rows (but not after the last row)
                if i < self.rows.len() - 1 {
                    output.push_str(&self.render_separator(&col_widths, false));
                    output.push('\n');
                }
            }

            // Bottom border
            output.push_str(&self.render_bottom_border(&col_widths));
            output.push('\n');
        }

        output
    }

    /// Render the top border, optionally including a title.
    fn render_top_border(&self, col_widths: &[usize]) -> String {
        let mut line = String::new();
        line.push_str(box_chars::TOP_LEFT);

        // Calculate total inner width
        let inner_width: usize =
            col_widths.iter().map(|w| w + 2).sum::<usize>() + col_widths.len() - 1;

        if let Some(title) = &self.title {
            // Title format: ┌─ Title ─────────  (bold, with ─ space before and space ─ after)
            let title_with_padding = format!(" {} ", title);
            // Account for the leading ─ in the width calculation
            let title_display_width = 1 + title_with_padding.width(); // 1 for leading ─
            if title_display_width <= inner_width {
                // Leading horizontal line before title
                line.push_str(box_chars::HORIZONTAL);
                // Apply bold styling to the title
                let styled_title = format!("\x1b[1m{}\x1b[0m", title_with_padding);
                line.push_str(&styled_title);
                let _remaining = inner_width - title_display_width;
                // Fill rest with horizontal lines and column markers
                let mut pos = title_display_width;
                for (i, width) in col_widths.iter().enumerate() {
                    let col_end = if i == 0 {
                        width + 2
                    } else {
                        col_widths[..=i].iter().map(|w| w + 2).sum::<usize>() + i
                    };
                    while pos < col_end && pos < inner_width {
                        line.push_str(box_chars::HORIZONTAL);
                        pos += 1;
                    }
                    if i < col_widths.len() - 1 && pos < inner_width {
                        line.push_str(box_chars::TOP_TEE);
                        pos += 1;
                    }
                }
                // Fill any remaining space
                while pos < inner_width {
                    line.push_str(box_chars::HORIZONTAL);
                    pos += 1;
                }
            } else {
                // Title too long, just use normal border
                self.append_horizontal_segments(&mut line, col_widths, box_chars::TOP_TEE);
            }
        } else {
            self.append_horizontal_segments(&mut line, col_widths, box_chars::TOP_TEE);
        }

        line.push_str(box_chars::TOP_RIGHT);
        line
    }

    /// Render a horizontal separator line between rows.
    fn render_separator(&self, col_widths: &[usize], _is_header_sep: bool) -> String {
        let mut line = String::new();
        line.push_str(box_chars::LEFT_TEE);
        self.append_horizontal_segments(&mut line, col_widths, box_chars::CROSS);
        line.push_str(box_chars::RIGHT_TEE);
        line
    }

    /// Render the bottom border.
    fn render_bottom_border(&self, col_widths: &[usize]) -> String {
        let mut line = String::new();
        line.push_str(box_chars::BOTTOM_LEFT);
        self.append_horizontal_segments(&mut line, col_widths, box_chars::BOTTOM_TEE);
        line.push_str(box_chars::BOTTOM_RIGHT);
        line
    }

    /// Helper to append horizontal line segments with column separators.
    fn append_horizontal_segments(&self, line: &mut String, col_widths: &[usize], sep: &str) {
        for (i, width) in col_widths.iter().enumerate() {
            // +2 for padding on each side
            for _ in 0..(width + 2) {
                line.push_str(box_chars::HORIZONTAL);
            }
            if i < col_widths.len() - 1 {
                line.push_str(sep);
            }
        }
    }

    /// Render a single row of cells.
    fn render_row(
        &self,
        cells: &[StyledCell],
        col_widths: &[usize],
        override_style: Option<Style>,
    ) -> String {
        let mut line = String::new();
        line.push_str(box_chars::VERTICAL);

        for (i, width) in col_widths.iter().enumerate() {
            let cell = cells.get(i);
            let content = cell.map(|c| c.content.as_str()).unwrap_or("");
            let style = override_style.or_else(|| cell.map(|c| c.style)).unwrap_or_default();

            // Truncate content if needed (accounting for display width)
            let display_width = content.width();
            let truncated = if display_width > *width {
                truncate_to_width(content, width.saturating_sub(1)) + "…"
            } else {
                content.to_string()
            };

            // Pad content to column width
            let padding_needed = width.saturating_sub(truncated.width());
            let padded = format!("{}{}", truncated, " ".repeat(padding_needed));

            // Apply style and add padding
            let styled = apply_style(&padded, &style);
            line.push(' ');
            line.push_str(&styled);
            line.push(' ');

            line.push_str(box_chars::VERTICAL);
        }

        line
    }

    /// Render a single row of cells in compact mode (no borders).
    fn render_compact_row(
        &self,
        cells: &[StyledCell],
        col_widths: &[usize],
        override_style: Option<Style>,
    ) -> String {
        let mut line = String::new();

        for (i, width) in col_widths.iter().enumerate() {
            let cell = cells.get(i);
            let content = cell.map(|c| c.content.as_str()).unwrap_or("");
            let style = override_style.or_else(|| cell.map(|c| c.style)).unwrap_or_default();

            // Truncate content if needed (accounting for display width)
            let display_width = content.width();
            let truncated = if display_width > *width {
                truncate_to_width(content, width.saturating_sub(1)) + "…"
            } else {
                content.to_string()
            };

            // Pad content to column width
            let padding_needed = width.saturating_sub(truncated.width());
            let padded = format!("{}{}", truncated, " ".repeat(padding_needed));

            // Apply style
            let styled = apply_style(&padded, &style);
            line.push_str(&styled);

            // Add spacing between columns (but not after the last one)
            if i < col_widths.len() - 1 {
                line.push_str("  ");
            }
        }

        line
    }
}

impl Default for GridTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Get the terminal width, falling back to 80 columns if unavailable.
///
/// This function queries the terminal for its current width using crossterm.
/// If the terminal size cannot be determined (e.g., when output is redirected
/// to a file), it falls back to a reasonable default of 80 columns.
pub fn get_terminal_width() -> u16 {
    terminal_width_from_detection(crossterm::terminal::size())
}

fn terminal_width_from_detection<E>(detected: Result<(u16, u16), E>) -> u16 {
    ah_recorder::usable_terminal_dimensions(detected)
        .map(|(width, _)| width)
        .unwrap_or(80)
}

/// Truncate a string to fit within a given display width.
/// Handles multi-byte Unicode characters properly.
fn truncate_to_width(s: &str, max_width: usize) -> String {
    let mut result = String::new();
    let mut current_width = 0;

    for ch in s.chars() {
        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width + ch_width > max_width {
            break;
        }
        result.push(ch);
        current_width += ch_width;
    }

    result
}

/// Apply ANSI styling to text based on ratatui Style.
fn apply_style(text: &str, style: &Style) -> String {
    let mut codes = Vec::new();

    // Handle foreground color
    if let Some(fg) = style.fg {
        match fg {
            Color::Reset => codes.push("39".to_string()),
            Color::Black => codes.push("30".to_string()),
            Color::Red => codes.push("31".to_string()),
            Color::Green => codes.push("32".to_string()),
            Color::Yellow => codes.push("33".to_string()),
            Color::Blue => codes.push("34".to_string()),
            Color::Magenta => codes.push("35".to_string()),
            Color::Cyan => codes.push("36".to_string()),
            Color::Gray => codes.push("90".to_string()),
            Color::DarkGray => codes.push("90".to_string()),
            Color::LightRed => codes.push("91".to_string()),
            Color::LightGreen => codes.push("92".to_string()),
            Color::LightYellow => codes.push("93".to_string()),
            Color::LightBlue => codes.push("94".to_string()),
            Color::LightMagenta => codes.push("95".to_string()),
            Color::LightCyan => codes.push("96".to_string()),
            Color::White => codes.push("97".to_string()),
            Color::Rgb(r, g, b) => codes.push(format!("38;2;{};{};{}", r, g, b)),
            Color::Indexed(i) => codes.push(format!("38;5;{}", i)),
        }
    }

    // Handle text modifiers
    if style.add_modifier.contains(Modifier::BOLD) {
        codes.push("1".to_string());
    }
    if style.add_modifier.contains(Modifier::DIM) {
        codes.push("2".to_string());
    }
    if style.add_modifier.contains(Modifier::ITALIC) {
        codes.push("3".to_string());
    }
    if style.add_modifier.contains(Modifier::UNDERLINED) {
        codes.push("4".to_string());
    }

    if codes.is_empty() {
        text.to_string()
    } else {
        format!("\x1b[{}m{}\x1b[0m", codes.join(";"), text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn test_grid_table_basic() {
        let table = GridTable::new()
            .title("Test")
            .headers(vec!["Name", "Value"])
            .row(vec!["foo", "bar"]);

        let output = table.render();

        // Output should contain our data
        assert!(output.contains("Name"));
        assert!(output.contains("Value"));
        assert!(output.contains("foo"));
        assert!(output.contains("bar"));
        // Should have box characters
        assert!(output.contains("┌"));
        assert!(output.contains("┐"));
        assert!(output.contains("└"));
        assert!(output.contains("┘"));
        assert!(output.contains("│"));
        assert!(output.contains("─"));
    }

    /// A table not fitted to the terminal prints every cell whole, however
    /// wide; fitted, it truncates to the terminal (80 columns at most here,
    /// the fallback, unless the test runs in a wider terminal).
    #[test]
    #[serial_test::parallel(env)]
    fn a_table_not_fitted_to_the_terminal_prints_every_cell_whole() {
        let wide = "w".repeat(400);
        let whole = GridTable::new()
            .compact(true)
            .fit_to_terminal(false)
            .headers(["A", "B"])
            .row([wide.as_str(), "end"]);
        let rendered = whole.render();
        assert!(rendered.contains(&wide), "the wide cell is whole");
        assert!(rendered.contains("end"));
        assert!(!rendered.contains('…'));

        let fitted = GridTable::new().compact(true).headers(["A", "B"]).row([wide.as_str(), "end"]);
        if (get_terminal_width() as usize) < 400 {
            assert!(fitted.render().contains('…'), "a fitted table truncates");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn terminal_width_falls_back_for_zero_sized_terminal() {
        let detected = terminal_width_from_detection(Ok::<_, ()>((0, 0)));
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos();
        let log_dir = std::path::Path::new("target/test-logs/ah-cli-table");
        std::fs::create_dir_all(log_dir).expect("create table test log directory");
        let log_path = log_dir.join(format!(
            "terminal-width-zero-size-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            format!("query=Ok((0, 0))\ndetected={detected}\nexpected=80\n"),
        )
        .expect("write terminal width test log");
        let log_size = std::fs::metadata(&log_path).expect("stat terminal width test log").len();

        assert_eq!(
            detected,
            80,
            "test log: {} ({log_size} bytes)",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grid_table_with_separators() {
        let table =
            GridTable::new().headers(vec!["A", "B"]).row(vec!["1", "2"]).row(vec!["3", "4"]);

        let output = table.render();

        // Should have row separators (cross character)
        assert!(output.contains("┼"));
        // Should have T-junctions
        assert!(output.contains("├"));
        assert!(output.contains("┤"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_apply_style_no_style() {
        let style = Style::default();
        let result = apply_style("test", &style);
        assert_eq!(result, "test");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_apply_style_with_color() {
        let style = Style::default().fg(Color::Green);
        let result = apply_style("test", &style);
        assert!(result.contains("\x1b[32m")); // Green color code
        assert!(result.contains("\x1b[0m")); // Reset code
        assert!(result.contains("test"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_apply_style_with_bold() {
        let style = Style::default().add_modifier(Modifier::BOLD);
        let result = apply_style("test", &style);
        assert!(result.contains("\x1b[1m")); // Bold code
        assert!(result.contains("\x1b[0m")); // Reset code
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_truncate_to_width() {
        assert_eq!(truncate_to_width("hello", 3), "hel");
        assert_eq!(truncate_to_width("hi", 10), "hi");
        assert_eq!(truncate_to_width("", 5), "");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_styled_cell() {
        let cell = StyledCell::new("test");
        assert_eq!(cell.content, "test");
        assert_eq!(cell.display_width(), 4);

        let styled = StyledCell::styled("colored", Style::default().fg(Color::Red));
        assert_eq!(styled.content, "colored");
    }
}
