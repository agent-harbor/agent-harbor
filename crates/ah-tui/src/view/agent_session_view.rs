// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Activity TUI view (mock mode).

use crate::l10n::tr;
use crate::view::Theme;
use crate::view::card_rendering::{
    format_deleted_card_content, format_diff_lines, format_edited_card_summary,
    format_plan_card_content, format_read_card_content, markdown_to_content_lines, parse_markdown,
};
use crate::view::draft_card::{self, DraftCardLayout};
use crate::view::hit_test::HitTestRegistry;
use crate::view_model::agent_session_model::{
    AgentSessionMouseAction, AgentSessionViewModel, FocusArea, OutputModalKind,
};
use crate::view_model::task_execution::{AgentActivityRow, PipelineMeta, PipelineStatus};
use ah_domain_types::task::ToolStatus;
use ah_l10n::{t, tn};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const CONTENT_MARGIN_X: u16 = 1; // leave a single column gutter; combined with spine = ~2-space mockup padding

// GUI Component Architecture - Nested Controls with Measure/Layout/Render
#[derive(Debug, Clone, Copy)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

pub trait Measureable {
    fn measure(&self, available_width: u16) -> Size;
}

pub trait Renderable {
    fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme);
}

// Auto-implement Component for anything that is both Measureable and Renderable
pub trait Component: Measureable + Renderable {}
impl<T> Component for T where T: Measureable + Renderable {}

// ContentArea Component - a card's body lines
//
// ContentLine supports two modes:
// 1. Single-style mode: entire line has one optional style (default behavior)
// 2. Multi-span mode: line contains multiple styled segments for complex formatting
//    (e.g., diff summary with "+N" in green and "-N" in red)
//
// Stderr indicator:
// When `is_stderr` is true, the cell before the line is painted
// `theme.gutter_stderr_bg` (the stderr gutter).
#[derive(Debug, Clone)]
pub struct ContentLine {
    /// Plain text content (used when spans is empty)
    pub text: String,
    /// Single style for the entire line (used when spans is empty)
    pub style: Option<Style>,
    /// Multiple styled segments for complex line formatting.
    /// When non-empty, `text` and `style` are ignored in favor of spans.
    pub spans: Vec<(String, Option<Style>)>,
    /// Whether this line is from stderr output.
    /// When true, a red gutter indicator is displayed on the left.
    pub is_stderr: bool,
}

impl ContentLine {
    pub fn plain<S: Into<String>>(text: S) -> Self {
        Self {
            text: text.into(),
            style: None,
            spans: Vec::new(),
            is_stderr: false,
        }
    }

    pub fn styled<S: Into<String>>(text: S, style: Style) -> Self {
        Self {
            text: text.into(),
            style: Some(style),
            spans: Vec::new(),
            is_stderr: false,
        }
    }

    /// Create a content line with multiple styled spans.
    ///
    /// Use this for lines that need different colors for different parts,
    /// such as diff summary headers: "file.rs +3 -1" where "+3" is green and "-1" is red.
    pub fn with_spans(spans: Vec<(String, Option<Style>)>) -> Self {
        Self {
            text: String::new(),
            style: None,
            spans,
            is_stderr: false,
        }
    }

    /// Create a stderr output line with a gutter indicator.
    ///
    /// Stderr lines display a red gutter indicator using theme.gutter_stderr_bg/fg.
    pub fn stderr<S: Into<String>>(text: S) -> Self {
        Self {
            text: text.into(),
            style: None,
            spans: Vec::new(),
            is_stderr: true,
        }
    }

    /// Mark this line as coming from stderr output.
    ///
    /// This will cause a red gutter indicator to be rendered.
    pub fn with_stderr(mut self, is_stderr: bool) -> Self {
        self.is_stderr = is_stderr;
        self
    }

    /// Returns true if this line uses multi-span mode.
    pub fn has_spans(&self) -> bool {
        !self.spans.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct ContentArea {
    pub lines: Vec<ContentLine>,
}

impl Measureable for ContentArea {
    fn measure(&self, available_width: u16) -> Size {
        let height = self.lines.len() as u16;
        Size {
            width: available_width,
            height,
        }
    }
}

/// Where a card's body text starts, in from the band's left edge: one column
/// more than the header's, so the body reads as the header's.
const BODY_INSET: u16 = 3;
/// Where the header's text starts, in from the band's left edge.
const HEADER_INSET: u16 = 1;

impl ContentArea {
    /// Draw the lines into `area`, one per row, on `band` (the card's
    /// background). A line whose first styled span (or whose own style) has a
    /// background (code, output, diffs) carries that background to the end
    /// of its row, an inset band inside the card (AAT-AREQ1); every other
    /// cell keeps the card's background.
    pub fn render_on(&self, frame: &mut Frame, area: Rect, theme: &Theme, band: Color) {
        let base = Style::default().fg(theme.text).bg(band);
        for (i, line) in self.lines.iter().enumerate() {
            let y = area.y + i as u16;
            if y >= area.y + area.height {
                break;
            }
            let spans: Vec<(&str, Style)> = if line.has_spans() {
                line.spans
                    .iter()
                    .map(|(text, style)| (text.as_str(), base.patch(style.unwrap_or_default())))
                    .collect()
            } else {
                vec![(
                    line.text.as_str(),
                    base.patch(line.style.unwrap_or_default()),
                )]
            };
            let inset_bg = if line.has_spans() {
                line.spans.iter().find_map(|(_, style)| style.and_then(|s| s.bg))
            } else {
                line.style.and_then(|s| s.bg)
            };
            let fill = Style::default().bg(inset_bg.unwrap_or(band));
            // A stderr line's gutter: one cell of the stderr colour before
            // it (a coloured cell, not a glyph).
            if line.is_stderr && area.x > 0 {
                if let Some(cell) = frame.buffer_mut().cell_mut((area.x - 1, y)) {
                    cell.set_char(' ');
                    cell.set_style(Style::default().bg(theme.gutter_stderr_bg));
                }
            }
            let width = area.width;
            let mut x: u16 = 0;
            let mut truncated = false;
            'spans: for (text, style) in spans {
                for ch in text.chars() {
                    let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
                    if x + ch_width > width.saturating_sub(1) {
                        truncated = true;
                        break 'spans;
                    }
                    if let Some(cell) = frame.buffer_mut().cell_mut((area.x + x, y)) {
                        cell.set_char(ch);
                        cell.set_style(style);
                    }
                    x += ch_width;
                }
            }
            if truncated {
                if let Some(cell) = frame.buffer_mut().cell_mut((area.x + x, y)) {
                    cell.set_char('\u{2026}');
                    cell.set_style(Style::default().fg(theme.muted).bg(inset_bg.unwrap_or(band)));
                }
                x += 1;
            }
            for j in x..width {
                if let Some(cell) = frame.buffer_mut().cell_mut((area.x + j, y)) {
                    cell.set_char(' ');
                    cell.set_style(fill);
                }
            }
        }
    }
}

/// An activity card (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ1, AAT-AREQ2):
/// a band of background colour whose first row is the header (the kind
/// label, the summary, and right-aligned the duration, the time and the
/// disclosure mark) and whose body follows, clamped at rest to the style's
/// lines and whole when the card is open.
#[derive(Debug, Clone)]
pub struct Card {
    /// The kind label (`RAN`, `THOUGHT`, `YOU WROTE`…), bold in its role colour.
    pub label: String,
    pub label_style: Style,
    /// The header's summary after the label.
    pub summary: Vec<(String, Option<Style>)>,
    /// A running command's stop mark (`■`), before the duration.
    pub stop: bool,
    /// The duration of a timed event (`0:42`).
    pub duration: Option<String>,
    /// The event's time (`14:23`), when it is known.
    pub time: Option<String>,
    /// The body, every line of it (what an open card shows).
    pub content_area: ContentArea,
    /// How many body lines the card shows at rest (AFP-AREQ4's clamp for its
    /// kind and the style); `None` shows them all.
    pub rest_lines: Option<usize>,
    /// The card shows its whole body whatever its state (an unanswered
    /// question, which takes its answer in place).
    pub always_open: bool,
    /// Opening shows more than the body: a collapsed group opens as its
    /// members (AFP-AREQ1).
    pub opens_to_more: bool,
    /// A card of the user's (a prompt), drawn on the user's background so
    /// the user's and the agent's cards are told apart by colour alone
    /// (AAT-AREQ1).
    pub from_user: bool,
    /// Drawn in the outlined style (AAT-AREQ3): a rounded box around the
    /// same rows, two rows taller.
    pub outlined: bool,
    /// A message's lines (a thought, a prompt), whose first line is the
    /// summary: kept whole until [`Card::fit_to`] knows the width, so the
    /// summary takes what fits in the header and the rest continues in the
    /// body (AAT-AREQ1).
    pub message: Option<Vec<ContentLine>>,
}

/// What a card shows in its current state.
pub struct CardLayout {
    /// Body lines shown (from the first).
    pub shown: usize,
    /// Body lines not shown (`… +N lines` when non-zero).
    pub hidden: usize,
    /// The disclosure mark: `▸` closed, `▾` open, none when there is
    /// nothing more to show.
    pub mark: Option<char>,
}

impl Card {
    /// A card with `label` in `label_style` and `summary`, no body.
    pub fn new(label: impl Into<String>, label_style: Style) -> Self {
        Self {
            label: label.into(),
            label_style,
            summary: Vec::new(),
            stop: false,
            duration: None,
            time: None,
            content_area: ContentArea { lines: Vec::new() },
            rest_lines: None,
            always_open: false,
            opens_to_more: false,
            from_user: false,
            outlined: false,
            message: None,
        }
    }

    /// Wrap the card to a band `width` columns wide (AAT-AREQ1): every body
    /// line at the body's width, a message's first line at what the header
    /// leaves after the label and the right end (the rest of it continuing
    /// in the body). A continued line keeps its indentation, list marker or
    /// line-number gutter.
    pub fn fit_to(&mut self, width: u16) {
        // The body's text ends a column before its edge (`render_on`).
        let body = usize::from(width.saturating_sub(BODY_INSET + 2));
        if body < 8 {
            return;
        }
        if let Some(message) = self.message.take() {
            let controls: usize = self
                .header_controls(Some('\u{25b8}'), &Theme::default())
                .iter()
                .map(|(text, _)| width_of(text))
                .sum();
            let room = usize::from(width)
                .saturating_sub(
                    usize::from(HEADER_INSET) + width_of(&self.label) + 1 + controls + 3,
                )
                .max(8);
            let mut lines = message.into_iter().skip_while(is_blank);
            let mut body_lines = Vec::new();
            self.summary = Vec::new();
            if let Some(first) = lines.next() {
                let mut pieces = wrap_line(&first, room, body).into_iter();
                if let Some(head) = pieces.next() {
                    self.summary = summary_of(&head);
                }
                body_lines.extend(pieces);
            }
            for line in lines {
                body_lines.extend(wrap_line(&line, body, body));
            }
            self.content_area.lines = body_lines;
        } else {
            self.content_area.lines = self
                .content_area
                .lines
                .iter()
                .flat_map(|line| wrap_line(line, body, body))
                .collect();
        }
    }

    /// What the card shows at rest (`open` false) or open.
    pub fn layout(&self, open: bool) -> CardLayout {
        let total = self.content_area.lines.len();
        let rest = self.rest_lines.map_or(total, |clamp| clamp.min(total));
        let has_more = rest < total || self.opens_to_more;
        if open || self.always_open {
            CardLayout {
                shown: total,
                hidden: 0,
                mark: (has_more && !self.always_open).then_some('\u{25be}'),
            }
        } else {
            CardLayout {
                shown: rest,
                hidden: total - rest,
                mark: has_more.then_some('\u{25b8}'),
            }
        }
    }

    /// The card's height in rows, at rest or open.
    pub fn height(&self, open: bool) -> u16 {
        let layout = self.layout(open);
        let chrome = if self.outlined { 2 } else { 0 };
        chrome + 1 + layout.shown as u16 + u16::from(layout.hidden > 0)
    }

    /// The header's right end: `■ `, the duration, ` · `, the time, the
    /// mark; each part present only when known.
    fn header_controls(&self, mark: Option<char>, theme: &Theme) -> Vec<(String, Style)> {
        let mut parts: Vec<(String, Style)> = Vec::new();
        if self.stop {
            parts.push((
                "\u{25a0} ".to_string(),
                Style::default().fg(theme.dim_error),
            ));
        }
        if let Some(duration) = &self.duration {
            parts.push((duration.clone(), Style::default().fg(theme.text)));
        }
        if let Some(time) = &self.time {
            if self.duration.is_some() {
                parts.push((" \u{b7} ".to_string(), Style::default().fg(theme.muted)));
            }
            parts.push((time.clone(), Style::default().fg(theme.muted)));
        }
        if let Some(mark) = mark {
            if !parts.is_empty() {
                parts.push((" ".to_string(), Style::default()));
            }
            parts.push((mark.to_string(), Style::default().fg(theme.muted)));
        }
        parts
    }

    /// Draw the card into `area` (its full height for `open`) on `band`.
    /// Returns the header row, which a click toggles.
    pub fn render_band(
        &self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        band: Color,
        open: bool,
    ) -> Rect {
        let layout = self.layout(open);
        let fill = Style::default().bg(band);
        for y in area.y..area.y.saturating_add(area.height) {
            for x in area.x..area.x.saturating_add(area.width) {
                if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                    cell.set_char(' ');
                    cell.set_style(fill);
                }
            }
        }
        let header = Rect {
            height: 1.min(area.height),
            ..area
        };
        // The right end first, so the summary is cut where it begins.
        let controls = self.header_controls(layout.mark, theme);
        let controls_width: u16 = controls.iter().map(|(text, _)| width_of(text) as u16).sum();
        let right = area.x + area.width.saturating_sub(1);
        let controls_x = right.saturating_sub(controls_width);
        let mut x = controls_x;
        for (text, style) in &controls {
            draw_styled(frame, x, area.y, text, fill.patch(*style), right);
            x += width_of(text) as u16;
        }
        let left_end = controls_x.saturating_sub(if controls.is_empty() { 0 } else { 2 });
        let mut x = area.x + HEADER_INSET;
        x = draw_styled(
            frame,
            x,
            area.y,
            &self.label,
            fill.patch(self.label_style),
            left_end,
        );
        if !self.summary.is_empty() {
            x = draw_styled(frame, x, area.y, " ", fill, left_end);
            let base = fill.fg(theme.text);
            for (text, style) in &self.summary {
                let style = base.patch(style.unwrap_or_default());
                let before = x;
                x = draw_styled(frame, x, area.y, text, style, left_end);
                if x - before < width_of(text) as u16 {
                    // Cut: the last cell says so.
                    if x > area.x + HEADER_INSET {
                        draw_styled(
                            frame,
                            x.saturating_sub(1),
                            area.y,
                            "\u{2026}",
                            fill.fg(theme.muted),
                            left_end + 1,
                        );
                    }
                    break;
                }
            }
        }
        // The body, then the clamp's `… +N lines`.
        if area.height > 1 && layout.shown > 0 {
            let body = Rect {
                x: area.x + BODY_INSET,
                y: area.y + 1,
                width: area.width.saturating_sub(BODY_INSET + 1),
                height: (area.height - 1).min(layout.shown as u16),
            };
            let shown = ContentArea {
                lines: self.content_area.lines[..layout.shown].to_vec(),
            };
            shown.render_on(frame, body, theme, band);
        }
        if layout.hidden > 0 {
            let y = area.y + 1 + layout.shown as u16;
            if y < area.y + area.height {
                let hidden = layout.hidden;
                let more = tr(&tn!("+{$hidden} line", "+{$hidden} lines", hidden = hidden));
                draw_styled(
                    frame,
                    area.x + BODY_INSET,
                    y,
                    &format!("\u{2026} {more}"),
                    fill.fg(theme.muted),
                    right,
                );
            }
        }
        header
    }
}

/// Draw `text` from `x` on row `y` in `style`, stopping before `end`;
/// returns the column after the last cell drawn.
fn draw_styled(frame: &mut Frame, x: u16, y: u16, text: &str, style: Style, end: u16) -> u16 {
    let mut col = x;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
        if col + w > end {
            break;
        }
        if let Some(cell) = frame.buffer_mut().cell_mut((col, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
        col += w;
    }
    col
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Shell operators that separate commands in a pipeline or compound statement.
///
/// These operators are rendered with warning color (bold) and trigger the next
/// word to be treated as a command (rendered with primary color, bold).
const SHELL_OPERATORS: &[&str] = &["|", "&&", ";", ">", ">>", "||", "2>", "2>>", "&"];

/// Apply syntax highlighting to a shell command string.
///
/// This function provides syntax highlighting for shell commands according to the spec:
/// - **Commands**: primary color, bold (executable names after operators)
/// - **Operators** (`|`, `&&`, `;`, `>`, `>>`): warning color, bold
/// - **Flags** (`-help`, `--verbose`): accent color
/// - **Arguments**: text color
///
/// Reference: tui_mockup.py lines 173-195
pub fn highlight_command_syntax(cmd: &str, theme: &Theme, dimmed: bool) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let parts: Vec<&str> = cmd.split(' ').collect();
    let mut expect_command = true;

    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            // Handle multiple spaces - preserve whitespace
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            continue;
        }

        // Check if this part is a shell operator
        if SHELL_OPERATORS.contains(part) {
            spans.push(Span::styled(
                (*part).to_string(),
                Style::default()
                    .fg(if dimmed {
                        theme.dim_text
                    } else {
                        theme.warning
                    })
                    .add_modifier(Modifier::BOLD),
            ));
            expect_command = true;
        } else if expect_command {
            // This is a command (executable name)
            spans.push(Span::styled(
                (*part).to_string(),
                Style::default()
                    .fg(if dimmed {
                        theme.dim_text
                    } else {
                        theme.primary
                    })
                    .add_modifier(Modifier::BOLD),
            ));
            expect_command = false;
        } else if part.starts_with('-') {
            // This is a flag
            spans.push(Span::styled(
                (*part).to_string(),
                Style::default().fg(if dimmed { theme.dim_text } else { theme.accent }),
            ));
        } else {
            // This is an argument
            spans.push(Span::styled(
                (*part).to_string(),
                Style::default().fg(if dimmed { theme.dim_text } else { theme.text }),
            ));
        }

        // Add space between parts
        spans.push(Span::raw(" "));
    }

    // Remove trailing space if present
    if !spans.is_empty() && spans.last().map(|s| s.content.as_ref()) == Some(" ") {
        spans.pop();
    }

    spans
}

/// Format a shell pipeline with semantic coloring and optional size metadata.
///
/// This function applies per-segment coloring based on execution status:
/// - Success (exit 0): accent/green color
/// - Failed (non-zero exit): error/red color
/// - Skipped (prior failure): muted/gray color
///
/// It also displays output size metadata next to each segment when available.
fn format_command_line(
    cmd: &str,
    theme: &Theme,
    status: Option<ToolStatus>,
    size: Option<&str>,
    dimmed: bool,
    pipeline: Option<&PipelineMeta>,
) -> Line<'static> {
    let mut spans = Vec::new();
    let segments: Vec<&str> = cmd.split('|').collect();
    let pipeline_segments = pipeline.map(|p| p.segments.as_slice()).unwrap_or(&[]);

    let mut global_size_available = size;
    for (idx, seg) in segments.iter().enumerate() {
        let trimmed = seg.trim();
        if trimmed.is_empty() {
            continue;
        }
        let words: Vec<&str> = trimmed.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }

        let seg_status: Option<PipelineStatus> =
            pipeline_segments.get(idx).and_then(|p| p.status).or_else(|| {
                status.map(|s| match s {
                    ToolStatus::Failed => PipelineStatus::Failed,
                    ToolStatus::Completed => PipelineStatus::Success,
                    ToolStatus::Started => PipelineStatus::Success,
                })
            });

        let cmd_color = match (seg_status, dimmed) {
            (_, true) => theme.dim_text,
            (Some(PipelineStatus::Failed), _) => theme.error,
            (Some(PipelineStatus::Success), _) => theme.accent,
            (Some(PipelineStatus::Skipped), _) => theme.muted,
            _ => theme.text,
        };

        for (word_idx, word) in words.iter().enumerate() {
            let styled = if word_idx == 0 {
                Span::styled(
                    (*word).to_string(),
                    Style::default().fg(cmd_color).add_modifier(Modifier::BOLD),
                )
            } else if word.starts_with('-') {
                Span::styled((*word).to_string(), Style::default().fg(theme.accent))
            } else {
                Span::styled(
                    (*word).to_string(),
                    Style::default().fg(if dimmed { theme.dim_text } else { theme.text }),
                )
            };
            spans.push(styled);
            spans.push(Span::raw(" "));
        }

        // Attach per-segment output size if provided either in pipeline metadata or global size.
        let segment_size =
            pipeline_segments.get(idx).and_then(|p| p.output_size.as_deref()).or_else(|| {
                if let Some(sz) = global_size_available {
                    // Use the global size only once to avoid duplicating labels across segments.
                    global_size_available = None;
                    Some(sz)
                } else {
                    None
                }
            });
        if let Some(size_txt) = segment_size {
            spans.push(Span::styled(
                size_txt.to_string(),
                Style::default().fg(if dimmed { theme.dim_text } else { theme.muted }),
            ));
            spans.push(Span::raw(" "));
        }

        if idx + 1 != segments.len() {
            spans.push(Span::styled(
                "|",
                Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(" "));
        }
    }

    Line::from(spans)
}

/// Convert a ratatui Line to a ContentLine with spans.
///
/// This helper bridges the gap between `format_command_line()` which returns
/// a ratatui `Line` for testing purposes and the `ContentLine` structure
/// used by the card rendering system.
fn line_to_content_line(line: Line<'static>) -> ContentLine {
    let spans: Vec<(String, Option<Style>)> = line
        .spans
        .into_iter()
        .map(|span| (span.content.to_string(), Some(span.style)))
        .collect();
    ContentLine::with_spans(spans)
}

/// What a card needs to know besides its row: the style (AFP-AREQ4), the
/// render clock, and the view model's wall clock for the header's time.
#[derive(Clone, Copy)]
pub struct CardContext<'a> {
    /// The presentation level (the style), which sets the rest clamps.
    pub level: u8,
    pub render_now: Option<std::time::Instant>,
    pub vm: Option<&'a AgentSessionViewModel>,
    pub dimmed: bool,
}

impl CardContext<'_> {
    fn time_of(&self, at: std::time::Instant) -> Option<String> {
        self.vm.and_then(|vm| vm.wall_time_label(at))
    }
}

/// A content line as header summary spans.
fn summary_of(line: &ContentLine) -> Vec<(String, Option<Style>)> {
    if line.has_spans() {
        line.spans.clone()
    } else {
        vec![(line.text.clone(), line.style)]
    }
}

/// Whether a content line shows nothing.
fn is_blank(line: &ContentLine) -> bool {
    if line.has_spans() {
        line.spans.iter().all(|(text, _)| text.trim().is_empty())
    } else {
        line.text.trim().is_empty()
    }
}

/// The first non-blank line as the summary and the lines after it as the
/// body.
fn split_summary(lines: Vec<ContentLine>) -> (Vec<(String, Option<Style>)>, Vec<ContentLine>) {
    let mut lines = lines.into_iter().skip_while(is_blank);
    let summary = lines.next().map(|line| summary_of(&line)).unwrap_or_default();
    (summary, lines.collect())
}

fn label_style(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

/// A collapsed group's card: `READ 4 FILES` and its subjects, or a turn's
/// summary (`WORKED`, `read 6 files · ran 4 commands`), in the patterns of
/// AFP-AREQ5 (the state in the colour); `Enter` opens it in place, as its
/// members.
fn format_group_card(
    group: &crate::view_model::activity_presentation::GroupRow,
    theme: &Theme,
) -> Card {
    let state = if group.failed > 0 {
        theme.error
    } else if group.running {
        theme.primary
    } else {
        theme.success
    };
    let mut card = Card::new(group.title.to_uppercase(), label_style(state));
    card.summary = vec![(group.detail.clone(), None)];
    // `Enter` opens it in place as its members.
    card.summary.push((
        format!(
            "  {}",
            tr(&tn!(
                "{$count} row",
                "{$count} rows",
                count = group.members.len()
            ))
        ),
        Some(Style::default().fg(theme.muted)),
    ));
    if group.failed > 0 && !group.summary {
        card.summary.push((
            format!(
                " \u{b7} {}",
                tr(&tn!(
                    "{$count} failed",
                    "{$count} failed",
                    count = group.failed,
                    ctx = "failed rows"
                ))
            ),
            Some(Style::default().fg(theme.error)),
        ));
    }
    card.opens_to_more = true;
    card
}

fn format_activity_row(row: &AgentActivityRow, theme: &Theme, ctx: CardContext<'_>) -> Card {
    let message_clamp = crate::view_model::activity_presentation::message_lines_at_rest(ctx.level);
    let output_clamp = crate::view_model::activity_presentation::output_lines_at_rest(ctx.level);
    match row {
        AgentActivityRow::AgentThought { thought } => {
            let parsed = parse_markdown(&reflow_paragraphs(thought));
            let lines = markdown_to_content_lines(&parsed, theme);
            let message = (!lines.is_empty()).then(|| lines.clone());
            let (summary, body) = if lines.is_empty() {
                (vec![(thought.clone(), None)], Vec::new())
            } else {
                split_summary(lines)
            };
            let mut card = Card::new(
                tr(&t!("THOUGHT", ctx = "card title")),
                label_style(theme.success),
            );
            card.summary = summary;
            card.content_area.lines = body;
            card.message = message;
            card.rest_lines = message_clamp.map(|lines| lines.saturating_sub(1));
            card
        }
        AgentActivityRow::AgentEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
        } => {
            let summary_line =
                format_edited_card_summary(file_path, *lines_added, *lines_removed, theme);
            let mut card = Card::new(
                tr(&t!("EDITED", ctx = "card title")),
                label_style(theme.success),
            );
            card.summary = summary_of(&summary_line);
            if let Some(desc) = description {
                card.content_area.lines = format_diff_lines(desc, theme);
            }
            card.rest_lines = output_clamp;
            card
        }
        AgentActivityRow::AgentRead { file_path, range } => {
            let (summary, body) =
                split_summary(format_read_card_content(file_path, range.as_deref(), theme));
            let mut card = Card::new(
                tr(&t!("READ", ctx = "card title")),
                label_style(theme.success),
            );
            card.summary = summary;
            card.content_area.lines = body;
            card.rest_lines = output_clamp;
            card
        }
        AgentActivityRow::AgentDeleted {
            file_path,
            lines_removed,
        } => {
            let line = format_deleted_card_content(file_path, *lines_removed, theme);
            let mut card = Card::new(
                tr(&t!("DELETED", ctx = "card title")),
                label_style(theme.success),
            );
            card.summary = summary_of(&line);
            card
        }
        AgentActivityRow::UserInput {
            author,
            content,
            input_type,
            confirmed,
            timestamp,
        } => {
            // "YOU WROTE" / "YOU SAID", or the collaborator's name.
            // The native session's own user is the user (AAT-AREQ1).
            let label = crate::view::card_rendering::format_user_input_title(
                *input_type,
                if is_the_user(author) { "you" } else { author },
            );
            let display_content = if !*confirmed {
                if let Some(spinner) = theme.spinners.get("awaiting_confirmation") {
                    let frame = spinner.current_frame(std::time::Duration::ZERO);
                    format!("{content}  {}", frame.text)
                } else {
                    format!("{content} ...")
                }
            } else {
                content.clone()
            };
            let lines: Vec<ContentLine> = reflow_paragraphs(&display_content)
                .split('\n')
                .map(ContentLine::plain)
                .collect();
            let message = Some(lines.clone());
            let (summary, body) = split_summary(lines);
            let mut card = Card::new(label, label_style(theme.primary));
            card.summary = summary;
            card.content_area.lines = body;
            card.message = message;
            card.rest_lines = message_clamp.map(|lines| lines.saturating_sub(1));
            card.time = ctx.time_of(*timestamp);
            card.from_user = true;
            card
        }
        AgentActivityRow::ToolUse {
            tool_name,
            command,
            tool_execution_id,
            last_line,
            completed,
            status,
            pipeline,
            start_time,
            end_time,
        } => {
            // The header names the command the tool ran, when known, else the
            // tool; the label is RAN (coloured by its exit) or RUNNING.
            let display_command = command.as_deref().unwrap_or(tool_name);
            let command_name = tool_name.split_whitespace().next().unwrap_or(tool_name);
            let (ran, color) = if *completed {
                let failed = matches!(status, ToolStatus::Failed)
                    || pipeline.as_ref().is_some_and(|p| {
                        p.segments.last().and_then(|s| s.exit_code).is_some_and(|code| code != 0)
                    });
                (true, if failed { theme.error } else { theme.success })
            } else {
                (false, theme.primary)
            };
            // The label names the tool (`RAN Bash`), which the native
            // clients show and AFID-AREQ4 preserves.
            let label = if ran {
                t!("RAN {$command_name}", ctx = "card title")
            } else {
                t!("RUNNING {$command_name}", ctx = "card title")
            };
            let mut card = Card::new(tr(&label), label_style(color));
            let total_size: Option<String> = pipeline.as_ref().map(|p| {
                let total_bytes: u64 = p.segments.iter().map(|s| s.output_bytes).sum();
                crate::view_model::task_execution::format_bytes(total_bytes)
            });
            // A shell command after `$ `; another tool's subject (its
            // pattern, path, URL, task or message) as it is, or nothing when
            // its event names none: the label names the tool already. A row
            // a command trace made is named by its command line.
            let shell = crate::view_model::task_execution::is_bash_like_tool(tool_name)
                || pipeline.is_some()
                || tool_name.trim().contains(char::is_whitespace);
            let mut summary = vec![("$ ".to_string(), Some(Style::default().fg(theme.muted)))];
            if !shell {
                summary = command.iter().map(|subject| (subject.clone(), None)).collect();
            } else if pipeline.is_some() || *completed {
                let formatted = format_command_line(
                    display_command,
                    theme,
                    Some(*status),
                    total_size.as_deref(),
                    ctx.dimmed,
                    pipeline.as_ref(),
                );
                summary.extend(summary_of(&line_to_content_line(formatted)));
            } else {
                summary.push((display_command.to_string(), None));
            }
            card.summary = summary;
            card.stop = !*completed;
            let elapsed = match end_time {
                Some(end) => end.saturating_duration_since(*start_time),
                None => ctx
                    .render_now
                    .unwrap_or_else(std::time::Instant::now)
                    .saturating_duration_since(*start_time),
            };
            card.duration = Some(crate::view_model::task_execution::format_elapsed_time(
                elapsed,
            ));
            card.time = ctx.time_of(*start_time);
            // The output, on the inset output band (AAT-AREQ1): the whole
            // output when the tool finished with one, else its last line.
            let output = ctx.vm.and_then(|vm| vm.tool_output(tool_execution_id));
            if let Some(output) = output {
                card.content_area.lines = output_lines(output, theme);
            } else if let Some(line) = last_line {
                let style = if line.starts_with("! ") {
                    Style::default().fg(theme.error).bg(theme.code_bg)
                } else {
                    Style::default().fg(theme.text).bg(theme.code_bg)
                };
                card.content_area.lines = vec![
                    ContentLine::styled(line.clone(), style).with_stderr(line.starts_with("! ")),
                ];
            }
            card.rest_lines = output_clamp;
            card
        }
        AgentActivityRow::Plan {
            entries,
            is_update,
            timestamp: _,
        } => {
            let label = if *is_update {
                tr(&t!("PLAN UPDATE", ctx = "card title"))
            } else {
                tr(&t!("PLAN", ctx = "card title"))
            };
            let lines = format_plan_card_content(entries, *is_update, theme);
            let mut card = Card::new(label, label_style(theme.primary));
            let done = entries
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.status,
                        crate::view_model::task_execution::PlanStatusVM::Completed
                    )
                })
                .count();
            card.summary = vec![(
                if entries.is_empty() {
                    tr(&t!("No plan items"))
                } else {
                    let total = entries.len();
                    tr(&t!("{$done}/{$total} done", ctx = "plan progress"))
                },
                None,
            )];
            card.content_area.lines = lines;
            card.rest_lines = message_clamp;
            card
        }
        AgentActivityRow::AgentQuestion(q) => format_agent_question_card(q, theme),
    }
}

/// Build the inline **AGENT QUESTION** card (Agent-Question-Automation M7).
///
/// The prompt's first line is the header's summary, the rest of it and then
/// a per-kind affordance the body:
/// - `single_choice` / `multi_choice`: a numbered, selectable option list with
///   a `>` cursor on the highlighted row and `[x]`/`( )` markers for multi;
/// - `free_form`: a free-text input line with the typed buffer and a caret;
/// - `confirmation`: a `[y] Yes  [n] No` prompt.
///
/// Once answered in place, the card renders the resolved answer instead of the
/// input affordance. An unanswered question is always open and its band is
/// `surface_attention` ([`render_card`]).
fn format_agent_question_card(
    q: &crate::view_model::task_execution::AgentQuestionRow,
    theme: &Theme,
) -> Card {
    use ah_rest_api_contract::types::SessionAgentQuestionKind as Kind;

    let mut prompt = q.prompt.split('\n');
    let first = prompt.next().unwrap_or_default().to_string();
    let mut lines: Vec<ContentLine> = prompt
        .map(|line| {
            ContentLine::styled(
                line.to_string(),
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            )
        })
        .collect();

    if let Some(answer) = &q.answer {
        lines.push(ContentLine::with_spans(vec![
            (
                format!("✓ {} ", tr(&t!("You answered:"))),
                Some(Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)),
            ),
            (answer.clone(), Some(Style::default().fg(theme.text))),
        ]));
    } else {
        match q.kind {
            Kind::SingleChoice | Kind::MultiChoice => {
                let multi = matches!(q.kind, Kind::MultiChoice);
                for (i, opt) in q.options.iter().enumerate() {
                    let is_cursor = i == q.cursor;
                    let is_selected = q.selected.contains(&i);
                    let marker = if multi {
                        if is_selected { "[x]" } else { "[ ]" }
                    } else if is_selected {
                        "(o)"
                    } else {
                        "( )"
                    };
                    let cursor_glyph = if is_cursor { ">" } else { " " };
                    let style = if is_cursor {
                        Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text)
                    };
                    let mut label = format!("{cursor_glyph} {marker} {}. {}", i + 1, opt.label);
                    if let Some(desc) = &opt.description {
                        label.push_str(&format!(" — {desc}"));
                    }
                    lines.push(ContentLine::styled(label, style));
                }
            }
            Kind::FreeForm => {
                lines.push(ContentLine::with_spans(vec![
                    ("> ".to_string(), Some(Style::default().fg(theme.accent))),
                    (
                        format!("{}\u{2588}", q.text),
                        Some(Style::default().fg(theme.text)),
                    ),
                ]));
            }
            Kind::Confirmation => {
                lines.push(ContentLine::styled(
                    // The keys are the bindings; only the words translate.
                    format!(
                        "[y] {}    [n] {}",
                        tr(&t!("Yes", ctx = "answer")),
                        tr(&t!("No", ctx = "answer"))
                    ),
                    Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
                ));
            }
        }
    }

    let mut card = Card::new(
        tr(&t!("AGENT QUESTION", ctx = "card title")),
        label_style(theme.warning),
    );
    card.summary = vec![(
        first,
        Some(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
    )];
    card.content_area.lines = lines;
    card.always_open = q.is_unanswered();
    card
}

fn render_spine(frame: &mut Frame, area: Rect, theme: &Theme) {
    // Spines are purely spacing gutters in the mockup; render padding only (no border glyphs).
    let block = Block::default().borders(Borders::NONE).style(Style::default().bg(theme.bg));
    frame.render_widget(block, area);
}

fn split_with_spines(area: Rect) -> [Rect; 3] {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(0),
            Constraint::Min(1),
            Constraint::Length(0),
        ])
        .split(area);
    [chunks[0], chunks[1], chunks[2]]
}

/// The band a card is painted on (AAT-AREQ1): the selected card's is
/// `surface_selected`, an unanswered question's `surface_attention`, a
/// user's card's `surface_raised`, every agent card's (the Hero Card's
/// among them) `surface`.
/// A tool's output as body lines on the inset output band. Tabs become
/// spaces (a terminal cell has no tab). A file read as `cat -n` gives it
/// (`1\t[project]`, Claude Code's `Read`) keeps its line numbers in a muted
/// gutter, right-aligned and two columns from the text, as the native client
/// shows them (`1 [project]`), never glued to it (`1[project]`).
fn output_lines(output: &str, theme: &Theme) -> Vec<ContentLine> {
    let band = Style::default().fg(theme.text).bg(theme.code_bg);
    let gutter = Style::default().fg(theme.muted).bg(theme.code_bg);
    let numbered = |line: &str| -> Option<(String, String)> {
        let trimmed = line.trim_start();
        let digits = trimmed.find(|c: char| !c.is_ascii_digit())?;
        if digits == 0 {
            return None;
        }
        let rest = &trimmed[digits..];
        let text = rest.strip_prefix('\t').or_else(|| rest.strip_prefix('\u{2192}'))?;
        Some((trimmed[..digits].to_string(), text.to_string()))
    };
    let lines: Vec<&str> = output.lines().collect();
    let non_blank = lines.iter().filter(|line| !line.trim().is_empty()).count();
    let numbered_count = lines.iter().filter(|line| numbered(line).is_some()).count();
    let width = lines
        .iter()
        .filter_map(|line| numbered(line))
        .map(|(number, _)| number.len())
        .max()
        .unwrap_or(0);
    let as_listing = numbered_count > 0 && numbered_count * 2 >= non_blank;
    lines
        .iter()
        .map(|line| match numbered(line).filter(|_| as_listing) {
            Some((number, text)) => ContentLine::with_spans(vec![
                (format!("{number:>width$}  "), Some(gutter)),
                (expand_tabs(&text), Some(band)),
            ]),
            None => ContentLine::styled(expand_tabs(line), band),
        })
        .collect()
}

/// `text` with each tab replaced by the spaces to the next 4-column stop.
fn expand_tabs(text: &str) -> String {
    if !text.contains('\t') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut column = 0;
    for ch in text.chars() {
        if ch == '\t' {
            let spaces = 4 - column % 4;
            out.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            out.push(ch);
            column += UnicodeWidthChar::width(ch).unwrap_or(0);
        }
    }
    out
}

/// `line` in rows of at most `first` columns, then of `rest`: broken after a
/// space where one fits, else mid-word. A continued row is indented as far
/// as the line's own indentation and list marker (`• `, `1. `) or
/// line-number gutter (`12  `), on the line's first style (its background).
fn wrap_line(line: &ContentLine, first: usize, rest: usize) -> Vec<ContentLine> {
    let cells: Vec<(char, Option<Style>)> = if line.has_spans() {
        line.spans
            .iter()
            .flat_map(|(text, style)| text.chars().map(move |c| (c, *style)))
            .collect()
    } else {
        line.text.chars().map(|c| (c, line.style)).collect()
    };
    let cell_width = |c: char| UnicodeWidthChar::width(c).unwrap_or(0);
    let total: usize = cells.iter().map(|(c, _)| cell_width(*c)).sum();
    if total <= first.max(1) {
        return vec![line.clone()];
    }
    let text: String = cells.iter().map(|(c, _)| *c).collect();
    let lead = text.chars().take_while(|c| *c == ' ').count();
    let after: String = text.chars().skip(lead).collect();
    let digits = after.chars().take_while(char::is_ascii_digit).count();
    let marker = if ["• ", "- ", "* "].iter().any(|m| after.starts_with(m)) {
        2
    } else if digits > 0 && (after[digits..].starts_with(". ") || after[digits..].starts_with("  "))
    {
        digits + 2
    } else {
        0
    };
    let indent = (lead + marker).min(rest / 2);
    let indent_style = cells.first().and_then(|(_, style)| *style);
    let mut rows = Vec::new();
    let mut start = 0;
    let mut limit = first.max(1);
    while start < cells.len() {
        let mut used = 0;
        let mut end = start;
        let mut break_at = None;
        let mut seen_text = false;
        while end < cells.len() {
            let w = cell_width(cells[end].0);
            if used + w > limit {
                break;
            }
            if cells[end].0 == ' ' {
                if seen_text {
                    break_at = Some(end);
                }
            } else {
                seen_text = true;
            }
            used += w;
            end += 1;
        }
        if end < cells.len() {
            if let Some(space) = break_at {
                end = space + 1;
            }
        }
        if end == start {
            end = start + 1;
        }
        let mut spans: Vec<(String, Option<Style>)> = Vec::new();
        if !rows.is_empty() && indent > 0 {
            spans.push((" ".repeat(indent), indent_style));
        }
        // A broken row does not end in the space it broke at.
        let mut piece_end = end;
        while end < cells.len() && piece_end > start + 1 && cells[piece_end - 1].0 == ' ' {
            piece_end -= 1;
        }
        for (c, style) in &cells[start..piece_end] {
            match spans.last_mut() {
                Some((text, last)) if *last == *style => text.push(*c),
                _ => spans.push((c.to_string(), *style)),
            }
        }
        rows.push(ContentLine {
            text: String::new(),
            style: None,
            spans,
            is_stderr: line.is_stderr,
        });
        start = end;
        while start < cells.len() && cells[start].0 == ' ' {
            start += 1;
        }
        limit = rest.saturating_sub(indent).max(1);
    }
    rows
}

/// A message's Markdown paragraphs each on one line: a single line break
/// inside a paragraph is a space, as Markdown and the WebUI read it, so the
/// card wraps the text at its own width (AAT-AREQ1). Blank lines, headings,
/// list items, quotes, tables, indented and fenced code keep their lines.
fn reflow_paragraphs(text: &str) -> String {
    let starts_block = |t: &str| {
        let digits = t.chars().take_while(char::is_ascii_digit).count();
        ["- ", "* ", "+ ", "• ", "#", ">", "|"].iter().any(|m| t.starts_with(m))
            || (digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") ")))
    };
    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut can_join = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            out.push(line.to_string());
            can_join = false;
            continue;
        }
        if in_fence {
            out.push(line.to_string());
            continue;
        }
        let keeps_line = trimmed.is_empty()
            || starts_block(trimmed)
            || line.starts_with("    ")
            || line.starts_with('\t');
        match out.last_mut() {
            Some(last) if can_join && !keeps_line => {
                last.push(' ');
                last.push_str(trimmed);
            }
            _ => out.push(line.to_string()),
        }
        can_join = !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with('|');
    }
    out.join("\n")
}

/// Whether `author` names the user at the keyboard: `you`, `user`, or the
/// native session's user (`native-session`), whom a recording names so.
fn is_the_user(author: &str) -> bool {
    ["you", "user", "native-session", ""]
        .iter()
        .any(|name| author.trim().eq_ignore_ascii_case(name))
}

fn card_band(theme: &Theme, from_user: bool, selected: bool, blocked: bool) -> Color {
    if selected {
        theme.surface_selected
    } else if blocked {
        theme.surface_attention
    } else if from_user {
        theme.surface_raised
    } else {
        theme.surface
    }
}

// ---------------------------------------------------------------------------
// The annotation stage's marks on the event text a card shows
// (`specs/Clickable-Identifiers.md`, "TUI Agent Activity view"). The card is
// laid out by the code above, untouched; its rows are matched back to the
// lines of event text they show by their text, and a mark is drawn only on
// characters a row draws as they are.
// ---------------------------------------------------------------------------

/// A line of event text inside a line a card shows: the line, where it
/// starts in the shown line's source text, and how many of its leading
/// characters the join dropped (its indentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourcePart {
    pub line: String,
    pub at: usize,
    pub lead: usize,
}

/// A line of event text a card shows, before the card wraps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CardTextLine {
    /// The text the marks are counted in: the event-text line, or the lines
    /// of a paragraph [`reflow_paragraphs`] joined with a space.
    pub source: String,
    /// The event-text lines `source` is made of.
    pub parts: Vec<SourcePart>,
}

/// The lines a card shows its event's text in, before it wraps them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CardEventLines {
    /// The text the card draws for each of its message lines (a thought) or
    /// body lines (a tool's output): a bullet drawn as `•`, a heading's `#`s
    /// dropped, a code line indented, tabs expanded.
    pub displayed: Vec<String>,
    /// Which of those lines show a line of event text, and which.
    pub text: Vec<Option<CardTextLine>>,
    /// The lines are a message, whose first non-blank line starts in the
    /// header ([`Card::fit_to`]).
    pub message: bool,
}

/// The lines of `thought` each line of `reflowed` ([`reflow_paragraphs`] of
/// it) joins, found by walking both: a reflowed line is a message line kept
/// whole, then each line it joins, trimmed, after a space. `None` when they
/// do not line up.
fn reflow_sources(thought: &str, reflowed: &str) -> Option<Vec<Vec<SourcePart>>> {
    let mut originals = thought.lines();
    let mut out = Vec::new();
    for line in reflowed.lines() {
        let first = originals.next()?;
        let mut rest = line.strip_prefix(first)?;
        let mut parts = vec![SourcePart {
            line: first.to_string(),
            at: 0,
            lead: 0,
        }];
        let mut at = first.chars().count();
        while !rest.is_empty() {
            rest = rest.strip_prefix(' ')?;
            at += 1;
            let next = originals.next()?;
            let trimmed = next.trim();
            if trimmed.is_empty() {
                return None;
            }
            rest = rest.strip_prefix(trimmed)?;
            parts.push(SourcePart {
                line: next.to_string(),
                at,
                lead: next.chars().count() - next.trim_start().chars().count(),
            });
            at += trimmed.chars().count();
        }
        out.push(parts);
    }
    originals.next().is_none().then_some(out)
}

/// The lines of event text the card of `row` shows, as `format_activity_row`
/// builds them; empty for a card that shows none. `vm` gives a tool's output.
pub(crate) fn card_event_lines(
    row: &AgentActivityRow,
    vm: &AgentSessionViewModel,
) -> CardEventLines {
    use crate::view::card_rendering::MarkdownLine;
    let theme = Theme::default();
    let one = |source: &str| {
        Some(CardTextLine {
            source: source.to_string(),
            parts: vec![SourcePart {
                line: source.to_string(),
                at: 0,
                lead: 0,
            }],
        })
    };
    match row {
        AgentActivityRow::AgentThought { thought } => {
            let reflowed = reflow_paragraphs(thought);
            let parsed = parse_markdown(&reflowed);
            let drawn = markdown_to_content_lines(&parsed, &theme);
            let Some(sources) = reflow_sources(thought, &reflowed) else {
                return CardEventLines::default();
            };
            if drawn.is_empty() || parsed.len() != sources.len() {
                return CardEventLines::default();
            }
            // One message line per markdown entry, except a code fence's
            // closing line, which draws nothing; its opening line draws a
            // header that shows no event text.
            let mut text = Vec::new();
            for ((entry, line), parts) in parsed.iter().zip(reflowed.lines()).zip(sources) {
                match entry {
                    MarkdownLine::CodeBlockEnd => {}
                    MarkdownLine::CodeBlockStart { .. } => text.push(None),
                    _ => text.push(Some(CardTextLine {
                        source: line.to_string(),
                        parts,
                    })),
                }
            }
            if text.len() != drawn.len() {
                return CardEventLines::default();
            }
            CardEventLines {
                displayed: drawn.iter().map(content_line_text).collect(),
                text,
                message: true,
            }
        }
        AgentActivityRow::ToolUse {
            tool_execution_id,
            last_line,
            ..
        } => match vm.tool_output(tool_execution_id) {
            Some(output) => CardEventLines {
                displayed: output_lines(output, &theme).iter().map(content_line_text).collect(),
                text: output.lines().map(one).collect(),
                message: false,
            },
            None => CardEventLines {
                displayed: last_line.iter().cloned().collect(),
                text: last_line.iter().map(|line| one(line)).collect(),
                message: false,
            },
        },
        _ => CardEventLines::default(),
    }
}

/// The annotation stage's marks on `line`, counted in its `source`: the
/// marks of each event-text line it is made of, moved to where that line
/// starts in it.
pub(crate) fn card_line_marks(
    marks: &crate::view_model::event_text_marks::EventTextMarks,
    line: &CardTextLine,
) -> Vec<crate::view_model::event_text_marks::EventMark> {
    let mut out = Vec::new();
    for part in &line.parts {
        for mark in marks.marks_on_line(&part.line) {
            let (start, end) = (mark.start as usize, mark.end as usize);
            if start < part.lead {
                continue;
            }
            let mut moved = mark.clone();
            moved.start = (start - part.lead + part.at) as u32;
            moved.end = (end - part.lead + part.at) as u32;
            out.push(moved);
        }
    }
    out
}

/// The text a content line draws.
fn content_line_text(line: &ContentLine) -> String {
    if line.has_spans() {
        line.spans.iter().map(|(text, _)| text.as_str()).collect()
    } else {
        line.text.clone()
    }
}

/// Which characters of which of a card's lines of event text a row draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowOrigin {
    /// The line's index in [`CardEventLines`].
    line: usize,
    /// The first character of the line's displayed text the row draws.
    start: usize,
    /// One past the last one.
    end: usize,
    /// How many characters the row draws before them (a continued row's
    /// indentation).
    lead: usize,
}

/// The lines of `lines` that `card`'s header summary (for a message) and
/// each of its body rows draw, matched by text: a line's first row starts
/// with it, and each further row is the line's next characters after the
/// spaces the wrap dropped, behind its indentation. `None` when the rows do
/// not spell the lines out, so no mark is placed on text it was not made for.
fn event_rows(
    card: &Card,
    lines: &CardEventLines,
) -> Option<(Option<RowOrigin>, Vec<Option<RowOrigin>>)> {
    let mut rows: Vec<String> = Vec::new();
    if lines.message {
        rows.push(card.summary.iter().map(|(text, _)| text.as_str()).collect());
    }
    rows.extend(card.content_area.lines.iter().map(content_line_text));
    let mut origins = vec![None; rows.len()];
    let first = if lines.message {
        lines.displayed.iter().position(|line| !line.trim().is_empty())?
    } else {
        0
    };
    let mut r = 0usize;
    for (index, displayed) in lines.displayed.iter().enumerate().skip(first) {
        let text: Vec<char> = displayed.chars().collect();
        let mut cursor = 0usize;
        let mut first_row = true;
        loop {
            let row: Vec<char> = rows.get(r)?.chars().collect();
            let lead = if first_row {
                0
            } else {
                row.iter().take_while(|c| **c == ' ').count()
            };
            let piece = &row[lead..];
            let end = cursor + piece.len();
            if end > text.len() || text[cursor..end] != *piece {
                return None;
            }
            if lines.text.get(index)?.is_some() {
                origins[r] = Some(RowOrigin {
                    line: index,
                    start: cursor,
                    end,
                    lead,
                });
            }
            cursor = end;
            r += 1;
            first_row = false;
            while cursor < text.len() && text[cursor] == ' ' {
                cursor += 1;
            }
            if cursor >= text.len() {
                break;
            }
        }
    }
    if r != rows.len() {
        return None;
    }
    if lines.message {
        let summary = origins.remove(0);
        Some((summary, origins))
    } else {
        Some((None, origins))
    }
}

/// The annotation stage's marks on the lines of event text a card shows,
/// one list per line, counted in the line's source.
pub(crate) struct CardMarks {
    lines: CardEventLines,
    marks: Vec<Vec<crate::view_model::event_text_marks::EventMark>>,
}

impl CardMarks {
    /// The marks of `row`'s card, or `None` when it shows none (click to
    /// open is off, nothing is marked, or the card shows no event text).
    pub(crate) fn of(vm: &AgentSessionViewModel, row: &AgentActivityRow) -> Option<Self> {
        if !vm.click_to_open_enabled() || vm.event_marks().is_empty() {
            return None;
        }
        let lines = card_event_lines(row, vm);
        let marks: Vec<_> = lines
            .text
            .iter()
            .map(|line| {
                line.as_ref()
                    .map(|line| card_line_marks(vm.event_marks(), line))
                    .unwrap_or_default()
            })
            .collect();
        marks.iter().any(|marks| !marks.is_empty()).then_some(Self { lines, marks })
    }
}

/// A row of a card that shows event text: where its characters are on screen.
struct DrawnRow {
    y: u16,
    /// The cell column of each character the row draws, and one past the
    /// last.
    columns: Vec<u16>,
    /// How many of the row's characters are drawn as they are: the rest are
    /// cut, or covered by the `…` that says so.
    shown: usize,
    origin: RowOrigin,
}

/// The cell columns of `text` drawn from `x`, and one past its end.
fn char_columns(text: &str, x: u16) -> Vec<u16> {
    let mut columns = Vec::with_capacity(text.chars().count() + 1);
    let mut col = x;
    for ch in text.chars() {
        columns.push(col);
        col += UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
    }
    columns.push(col);
    columns
}

/// The rows of `card`, drawn in `area` at rest or `open` by
/// [`Card::render_band`], that show event text, with the geometry that
/// method draws them with.
fn drawn_event_rows(
    card: &Card,
    area: Rect,
    open: bool,
    theme: &Theme,
    summary: Option<RowOrigin>,
    body: &[Option<RowOrigin>],
) -> Vec<DrawnRow> {
    let layout = card.layout(open);
    let mut rows = Vec::new();
    if let Some(origin) = summary {
        // The header: the label from `HEADER_INSET`, a space, the summary,
        // all stopped where the right end's controls begin.
        let controls = card.header_controls(layout.mark, theme);
        let controls_width: u16 = controls.iter().map(|(text, _)| width_of(text) as u16).sum();
        let right = area.x + area.width.saturating_sub(1);
        let controls_x = right.saturating_sub(controls_width);
        let left_end = controls_x.saturating_sub(if controls.is_empty() { 0 } else { 2 });
        let label_end = area.x + HEADER_INSET + width_of(&card.label) as u16;
        if label_end < left_end {
            let text: String = card.summary.iter().map(|(text, _)| text.as_str()).collect();
            let columns = char_columns(&text, label_end + 1);
            let drawn = columns.iter().skip(1).take_while(|end| **end <= left_end).count();
            // A cut summary's last drawn cell is the `…`.
            let shown = if drawn < text.chars().count() {
                drawn.saturating_sub(1)
            } else {
                drawn
            };
            rows.push(DrawnRow {
                y: area.y,
                columns,
                shown,
                origin,
            });
        }
    }
    // The body, as `ContentArea::render_on` draws it: a character is drawn
    // while it ends before the row's last cell, which a cut row gives to the
    // `…`.
    let body_x = area.x + BODY_INSET;
    let body_end = body_x + area.width.saturating_sub(BODY_INSET + 1).saturating_sub(1);
    for (r, line) in card.content_area.lines.iter().take(layout.shown).enumerate() {
        let y = area.y + 1 + r as u16;
        if y >= area.y + area.height {
            break;
        }
        let Some(Some(origin)) = body.get(r) else {
            continue;
        };
        let columns = char_columns(&content_line_text(line), body_x);
        let shown = columns.iter().skip(1).take_while(|end| **end <= body_end).count();
        rows.push(DrawnRow {
            y,
            columns,
            shown,
            origin: *origin,
        });
    }
    rows
}

/// Underline the annotation stage's file marks on the event text `card` (row
/// `index`'s card, drawn in `area`) shows, and register a hit zone on each
/// drawn piece (`AgentSessionMouseAction::OpenEventMark`), so a click opens
/// the marked file as a click on a file mark in the native view does
/// (`specs/Clickable-Identifiers.md`, "TUI Agent Activity view"). A mark is
/// drawn only when every one of its characters is drawn as it is, on the
/// rows the card wraps its line into: a mark reaching into a line's changed
/// start, a cut-off end, a row the card does not show or a space the wrap
/// dropped is not drawn. The marks are the stage's; this places them and
/// recognizes nothing.
#[allow(clippy::too_many_arguments)]
fn draw_card_marks(
    frame: &mut Frame,
    area: Rect,
    card: &Card,
    open: bool,
    theme: &Theme,
    index: usize,
    marks: &CardMarks,
    hits: Option<&mut HitTestRegistry<AgentSessionMouseAction>>,
) {
    let Some((summary, body)) = event_rows(card, &marks.lines) else {
        return;
    };
    let mut hits = hits;
    let rows = drawn_event_rows(card, area, open, theme, summary, &body);
    for (line_index, line) in marks.lines.text.iter().enumerate() {
        let Some(line) = line else { continue };
        let line_marks = &marks.marks[line_index];
        if line_marks.is_empty() {
            continue;
        }
        let displayed = &marks.lines.displayed[line_index];
        let placed = crate::view_model::event_text_marks::place_marks(
            &line.source,
            displayed,
            displayed.chars().count(),
            line_marks,
        );
        let line_rows: Vec<&DrawnRow> =
            rows.iter().filter(|row| row.origin.line == line_index).collect();
        for mark in placed {
            if !line_marks[mark.mark].is_file() {
                continue;
            }
            // The pieces of the mark on its rows, as (row, first, end)
            // characters of the row's text.
            let mut pieces = Vec::new();
            let mut covered = 0usize;
            for row in &line_rows {
                let (start, end) = (
                    mark.start.max(row.origin.start),
                    mark.end.min(row.origin.end),
                );
                if start >= end {
                    continue;
                }
                let first = row.origin.lead + start - row.origin.start;
                let last = row.origin.lead + end - row.origin.start;
                if last > row.shown {
                    break;
                }
                covered += end - start;
                pieces.push((*row, first, last));
            }
            if covered != mark.end - mark.start {
                continue;
            }
            for (row, first, last) in pieces {
                let (x, x_end) = (row.columns[first], row.columns[last]);
                for cx in x..x_end {
                    if let Some(cell) = frame.buffer_mut().cell_mut((cx, row.y)) {
                        cell.set_style(cell.style().add_modifier(Modifier::UNDERLINED));
                    }
                }
                if let Some(hits) = hits.as_deref_mut() {
                    hits.register(
                        Rect {
                            x,
                            y: row.y,
                            width: x_end - x,
                            height: 1,
                        },
                        AgentSessionMouseAction::OpenEventMark {
                            card: index,
                            line: line_index as u16,
                            mark: mark.mark as u16,
                        },
                    );
                }
            }
        }
    }
}

/// Draw one card and register its hit zones: the header row toggles it, the
/// stop mark stops a running command.
#[allow(clippy::too_many_arguments)]
fn render_card(
    frame: &mut Frame,
    area: Rect,
    card: &Card,
    theme: &Theme,
    open: bool,
    hero: bool,
    dimmed: bool,
    selected: bool,
    hits: Option<&mut HitTestRegistry<AgentSessionMouseAction>>,
    index: Option<usize>,
    is_search_match: bool,
    is_current_search_match: bool,
    blocked: bool,
    marks: Option<&CardMarks>,
) {
    let mut hits = hits;
    let band = card_band(theme, card.from_user, selected, blocked);
    let mut render_theme = theme.clone();
    if dimmed {
        render_theme.text = theme.dim_text;
    }
    let mut card = card.clone();
    if dimmed {
        card.label_style = card.label_style.fg(theme.dim_text);
    }
    // A search match marks the label with the match colours.
    if is_current_search_match {
        card.label_style = card
            .label_style
            .fg(theme.search_current_match_fg)
            .bg(theme.search_current_match_bg);
    } else if is_search_match {
        card.label_style = card.label_style.fg(theme.search_match_fg).bg(theme.search_match_bg);
    }
    let header = if card.outlined {
        // The outlined style (AAT-AREQ3): the same rows inside a rounded
        // box on the base colour; the box's colour says what the band's
        // background says in the bands style.
        let border = if selected {
            theme.border_focused
        } else if blocked {
            theme.warning
        } else if hero {
            theme.accent
        } else if dimmed {
            theme.dim_border
        } else {
            theme.border
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(Style::default().fg(border).bg(theme.bg))
            .style(Style::default().bg(theme.bg));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let mut inside = card.clone();
        inside.outlined = false;
        let inner_band = if selected {
            theme.surface_selected
        } else {
            theme.bg
        };
        inside.render_band(frame, inner, &render_theme, inner_band, open)
    } else {
        card.render_band(frame, area, &render_theme, band, open)
    };
    if let (Some(hits), Some(index)) = (hits.as_deref_mut(), index) {
        if card.stop {
            // The stop mark sits at the start of the right end.
            let right = card.header_controls(card.layout(open).mark, theme);
            let width: u16 = right.iter().map(|(text, _)| width_of(text) as u16).sum();
            let x = header.x + header.width.saturating_sub(1).saturating_sub(width);
            hits.register(
                Rect {
                    x,
                    y: header.y,
                    width: 1,
                    height: 1,
                },
                AgentSessionMouseAction::Stop(index),
            );
        }
        hits.register(header, AgentSessionMouseAction::ToggleCard(index));
    }
    // The marks last: a mark's zone, which may lie on the header row, takes
    // the click before the row's toggle. An outlined card's band is inside
    // its box.
    if let (Some(marks), Some(index)) = (marks, index) {
        let band_area = if card.outlined {
            Block::default().borders(Borders::ALL).inner(area)
        } else {
            area
        };
        draw_card_marks(frame, band_area, &card, open, theme, index, marks, hits);
    }
}

fn render_task_entry_card(
    frame: &mut Frame,
    area: Rect,
    vm: &AgentSessionViewModel,
    theme: &Theme,
    is_selected: bool,
) -> DraftCardLayout {
    draft_card::render_draft_card(frame, area, vm.task_entry(), theme, is_selected)
}

/// Renders the search footer overlay when search mode is active.
///
/// Per the PRD (lines 317-324):
/// - Temporarily replaces the status bar (footer) content with the incremental search input box
/// - Shows the current search query with a "/" prefix
/// - Shows match count (e.g., "1/5" for match 1 of 5)
/// - Footer help aligned to the right: "/ Next • ? Prev • Enter Select • Esc Cancel"
fn render_search_footer(frame: &mut Frame, area: Rect, vm: &AgentSessionViewModel, theme: &Theme) {
    let footer_width = area.width as usize;

    // Build the search input display
    let query = vm.search_query().unwrap_or("");
    let search_input = format!("/{}", query);

    // Build match count display
    let match_count = vm.search_matches().len();
    let match_display = if match_count > 0 {
        let current_match = vm.search_cursor().map(|c| c + 1).unwrap_or(0);
        format!(" ({}/{})", current_match, match_count)
    } else if !query.is_empty() {
        format!(" {}", tr(&t!("(no matches)")))
    } else {
        String::new()
    };

    // Help text aligned to the right
    // Using key binding hints per PRD: "Next • Prev • Select • Cancel"
    // The keys are the bindings; only the words translate.
    let help_text = format!(
        "/ {}  ?  {}  Enter {}  Esc {}",
        tr(&t!("Next", ctx = "search hint")),
        tr(&t!("Prev", ctx = "search hint")),
        tr(&t!("Select", ctx = "search hint")),
        tr(&t!("Cancel", ctx = "search hint"))
    );

    let search_display = format!("{}{}", search_input, match_display);
    let left_width = width_of(&search_display);
    let help_width = width_of(&help_text);
    let spacer =
        footer_width.saturating_sub(left_width + help_width + (2 * CONTENT_MARGIN_X as usize) + 2);

    let line = Line::from(vec![
        Span::raw(" ".repeat(CONTENT_MARGIN_X as usize)),
        // Search input with primary background (like an input field)
        Span::styled(
            search_input,
            Style::default().fg(theme.bg).bg(theme.primary),
        ),
        // Match count in muted color
        Span::styled(match_display, Style::default().fg(theme.muted)),
        Span::raw(" ".repeat(spacer.max(1))),
        // Help text in muted color
        Span::styled(help_text, Style::default().fg(theme.muted)),
        Span::raw(" ".repeat(CONTENT_MARGIN_X as usize)),
    ]);

    let footer = Paragraph::new(line).style(Style::default().bg(theme.bg));
    frame.render_widget(footer, area);
}

/// Render the context sidebar (`keys:toggle-context-sidebar`,
/// `specs/Agent-Activity-TUI-PRD.md` § Context Sidebar): the context
/// breakdown, the same content as the status row's `N% ctx` popup
/// (`specs/Session-Viewer-Status-Bar.md` § Context breakdown), then the
/// files loaded into the agent's context grouped by why they were loaded
/// (agents_md, referenced_guide, requested).
fn render_context_sidebar(
    frame: &mut Frame,
    area: Rect,
    vm: &AgentSessionViewModel,
    theme: &Theme,
) {
    // Clear and draw background
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.surface));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width < 4 {
        return;
    }
    let width = inner.width as usize;
    let heading = |text: String| {
        Line::from(Span::styled(
            text,
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ))
    };

    // The context breakdown, one column in from each side.
    let mut lines: Vec<Line<'_>> = vec![heading(format!(
        " {}",
        tr(&t!("Context", ctx = "context panel heading"))
    ))];
    for line in crate::view::context_breakdown::breakdown_lines(
        vm.context_usage(),
        width.saturating_sub(2),
        theme,
    ) {
        let mut spans = vec![Span::raw(" ")];
        spans.extend(line.spans);
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(Span::styled(
        "\u{2500}".repeat(width),
        Style::default().fg(theme.border),
    )));

    // The files loaded into the context, grouped by reason.
    let files = vm.context_files();
    let count = files.len();
    lines.push(heading(format!(" {}", tr(&t!("Context Files ({$count})")))));
    let mut agents_md: Vec<&str> = Vec::new();
    let mut guides: Vec<&str> = Vec::new();
    let mut requested: Vec<&str> = Vec::new();
    for f in files {
        match f.reason.as_str() {
            "agents_md" => agents_md.push(&f.path),
            "referenced_guide" => guides.push(&f.path),
            _ => requested.push(&f.path),
        }
    }
    let groups: [(String, &[&str]); 3] = [
        (tr(&t!("Agent Instructions")), &agents_md),
        (tr(&t!("Referenced Guides")), &guides),
        (tr(&t!("Requested Files")), &requested),
    ];
    for (label, paths) in &groups {
        if paths.is_empty() {
            continue;
        }
        // Group header
        lines.push(Line::from(Span::styled(
            format!(" {label}:"),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        )));
        for path in *paths {
            let display = if path.len() > width.saturating_sub(4) {
                let truncated = &path[path.len().saturating_sub(width.saturating_sub(7))..];
                format!("   ...{truncated}")
            } else {
                format!("   {path}")
            };
            lines.push(Line::from(Span::styled(
                display,
                Style::default().fg(theme.muted),
            )));
        }
        lines.push(Line::from("")); // blank separator between groups
    }

    let list = Paragraph::new(lines).style(Style::default().bg(theme.surface));
    frame.render_widget(list, inner);
}

#[allow(clippy::needless_option_as_deref)]
pub fn render_agent_session(
    frame: &mut Frame,
    vm: &AgentSessionViewModel,
    theme: &Theme,
    mut hits: Option<&mut HitTestRegistry<AgentSessionMouseAction>>,
) {
    if let Some(h) = hits.as_deref_mut() {
        h.clear();
    }

    // Resolve "now" through the view model's clock so production renders
    // see wall-clock time while scenario tests see a deterministic
    // `ManualClock`. Using `clock_now()` (rather than `Instant::now()`)
    // here is what keeps the ToolUse elapsed-time control segment stable
    // across snapshot runs.
    let render_now = Some(vm.render_now().unwrap_or_else(|| vm.clock_now()));
    let area = frame.area();
    // Paint the entire viewport with the base color (matches `scripts/tui_mockup.py`).
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);
    let inner = Rect {
        x: area.x.saturating_add(CONTENT_MARGIN_X),
        y: area.y,
        width: area.width.saturating_sub(CONTENT_MARGIN_X.saturating_mul(2)),
        height: area.height,
    };

    // In non-interactive mode (show_task_entry=false), don't allocate space for the task entry
    let mut instruction_height = if vm.show_task_entry() {
        vm.task_entry().height.saturating_add(4).max(8)
    } else {
        0
    };
    let hero_idx = vm.activity().len().saturating_sub(1);
    let hero_row = vm.activity().get(hero_idx);
    let card_context = |dimmed: bool| CardContext {
        level: vm.verbosity(),
        render_now,
        vm: Some(vm),
        dimmed,
    };
    let outlined = theme.activity_card_style == crate::theme::ActivityCardStyle::Outlined;
    // A card wraps to its band's width (the outlined box takes a column
    // each side).
    let band_width = |width: u16| {
        if outlined {
            width.saturating_sub(2)
        } else {
            width
        }
    };
    // The timeline's and the Hero Card's column: between the spines, a
    // column in from each.
    let center_width = split_with_spines(inner)[1].width.saturating_sub(2);
    let hero_card = hero_row.map(|row| {
        let mut card = format_activity_row(row, theme, card_context(false));
        card.outlined = outlined;
        card.fit_to(band_width(center_width));
        card
    });
    // The Hero Card takes at most half the view, so the timeline keeps room.
    let hero_height = hero_card
        .as_ref()
        .map(|card| card.height(vm.is_card_open(hero_idx)).min(inner.height / 2).max(1) + 1)
        .unwrap_or(0);

    let header_height = 2u16;
    let footer_height = 1u16;
    let min_timeline = 3u16;
    let fixed_heights = header_height + hero_height + footer_height;
    if fixed_heights + instruction_height + min_timeline > inner.height {
        let overflow = fixed_heights + instruction_height + min_timeline - inner.height;
        instruction_height = instruction_height
            .saturating_sub(overflow)
            .max(if vm.show_task_entry() { 3 } else { 0 });
    }
    let timeline_height = inner
        .height
        .saturating_sub(fixed_heights + instruction_height)
        .max(min_timeline);

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Length(timeline_height),
            Constraint::Length(hero_height),
            Constraint::Length(instruction_height),
            Constraint::Length(footer_height),
        ])
        .split(inner);

    // Fill all layout areas with background color to prevent unrendered gaps
    for area in layout.iter() {
        frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), *area);
    }

    // Header
    let header = Paragraph::new(Line::from(vec![
        Span::raw(" "),
        Span::styled(
            tr(&t!("Agent Activity")),
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(vm.title(), Style::default().fg(theme.muted)),
        Span::raw("  "),
        // The verbosity (AFP-AREQ4), which `keys:cycle-verbosity` cycles.
        Span::styled(
            format!(
                "\u{b7} {}",
                crate::view_model::activity_presentation::level_name(vm.verbosity())
            ),
            Style::default().fg(theme.muted),
        ),
    ]))
    // The title row is a `surface` band across the screen (AAT-AREQ1).
    .style(Style::default().bg(theme.surface));
    let title_row = Rect {
        x: area.x,
        width: area.width,
        height: 1.min(layout[0].height),
        ..layout[0]
    };
    frame.render_widget(header, title_row);

    // Timeline area
    let [tl_left, tl_center_raw, tl_right] = split_with_spines(layout[1]);
    render_spine(frame, tl_left, theme);
    render_spine(frame, tl_right, theme);
    let tl_center = Rect {
        x: tl_center_raw.x.saturating_add(1),
        y: tl_center_raw.y,
        width: tl_center_raw.width.saturating_sub(2),
        height: tl_center_raw.height,
    };

    let visible_indices: Vec<usize> =
        vm.visible_indices().into_iter().filter(|idx| *idx != hero_idx).collect();

    // Bottom-anchored layout: new cards appear at the bottom (just above the
    // Hero Card), pushing older cards up. Which cards fit, and where each
    // header sits, is decided at rest; an open card's extra rows then push
    // the cards after it down, so opening one moves no text above it or of
    // its own (AFP-AREQ8). One row of the base colour separates two cards.
    struct Placed {
        idx: usize,
        card: Card,
        dimmed: bool,
        blocked: bool,
        open: bool,
    }
    let place = |idx: usize| -> Placed {
        let row = &vm.activity()[idx];
        let dimmed = vm.is_event_dimmed(idx);
        // An unanswered blocking AGENT QUESTION is on the attention band.
        let blocked = matches!(
            row,
            AgentActivityRow::AgentQuestion(q) if q.is_unanswered()
        );
        // A collapsed run (AFP-AREQ3) or turn (level 0) is one card.
        let mut card = match vm.collapsed_group_at(idx) {
            Some(group) => format_group_card(&group, theme),
            None => format_activity_row(row, theme, card_context(dimmed)),
        };
        card.outlined = outlined;
        card.fit_to(band_width(tl_center.width));
        Placed {
            idx,
            card,
            dimmed,
            blocked,
            open: vm.is_card_open(idx),
        }
    };
    // The cards that fit, at rest, from the newest of `indices` back.
    let fit_from_bottom = |indices: &[usize]| -> (Vec<Placed>, u16) {
        let mut placed: Vec<Placed> = Vec::new();
        let mut total: u16 = 0;
        for idx in indices.iter().rev() {
            let item = place(*idx);
            let rest = item.card.height(false);
            let needed = if placed.is_empty() { rest } else { rest + 1 };
            if total + needed > tl_center.height {
                break;
            }
            total += needed;
            placed.push(item);
        }
        placed.reverse();
        (placed, total)
    };
    // Following the session, the newest card sits at the bottom. Scrolled
    // back, the first card of the scroll sits at the top, so the top of the
    // session can be reached; when the selected card would fall below the
    // screen, the cards up to it are placed from the bottom instead.
    let (placed, top_y) = if vm.auto_follow() {
        let (placed, total) = fit_from_bottom(&visible_indices);
        (placed, tl_center.y + tl_center.height.saturating_sub(total))
    } else {
        let mut placed: Vec<Placed> = Vec::new();
        let mut total: u16 = 0;
        for idx in &visible_indices {
            let item = place(*idx);
            let rest = item.card.height(false);
            let needed = if placed.is_empty() { rest } else { rest + 1 };
            if total + needed > tl_center.height {
                break;
            }
            total += needed;
            placed.push(item);
        }
        let selected_below = vm.selected().is_some_and(|selected| {
            placed.last().is_some_and(|last| selected > last.idx)
                && visible_indices.contains(&selected)
        });
        if selected_below {
            let selected = vm.selected().unwrap_or_default();
            let upto: Vec<usize> =
                visible_indices.iter().copied().filter(|idx| *idx <= selected).collect();
            let (placed, total) = fit_from_bottom(&upto);
            (placed, tl_center.y + tl_center.height.saturating_sub(total))
        } else {
            (placed, tl_center.y)
        }
    };
    // A screen step moves by the cards a screen shows (see
    // `AgentSessionViewModel::screen_cards`).
    vm.record_shown_cards(placed.len());

    let bottom = tl_center.y + tl_center.height;
    let mut y = top_y;
    let mut card_positions: Vec<(usize, Rect)> = Vec::new();
    for item in placed {
        if y >= bottom {
            break;
        }
        let height = item.card.height(item.open).min(bottom - y);
        let card_area = Rect {
            x: tl_center.x,
            y,
            width: tl_center.width,
            height,
        };
        render_card(
            frame,
            card_area,
            &item.card,
            theme,
            item.open,
            false,
            item.dimmed,
            vm.selected() == Some(item.idx),
            hits.as_deref_mut(),
            Some(item.idx),
            vm.is_search_match(item.idx),
            vm.is_current_search_match(item.idx),
            item.blocked,
            CardMarks::of(vm, &vm.activity()[item.idx]).as_ref(),
        );
        card_positions.push((item.idx, card_area));
        y = y.saturating_add(item.card.height(item.open) + 1);
    }

    // Hero card pinned above instructions
    if let (Some(hero), Some(hero_card)) = (hero_row, hero_card.as_ref()) {
        let hero_blocked = matches!(
            hero,
            AgentActivityRow::AgentQuestion(q) if q.is_unanswered()
        );
        let [hero_left, hero_center_raw, hero_right] = split_with_spines(layout[2]);
        render_spine(frame, hero_left, theme);
        render_spine(frame, hero_right, theme);
        // One row of the base colour above it, as between any two cards.
        let hero_center = Rect {
            x: hero_center_raw.x.saturating_add(1),
            y: hero_center_raw.y.saturating_add(1),
            width: hero_center_raw.width.saturating_sub(2),
            height: hero_center_raw.height.saturating_sub(1),
        };
        render_card(
            frame,
            hero_center,
            hero_card,
            theme,
            vm.is_card_open(hero_idx),
            true,
            false,
            vm.selected() == Some(hero_idx),
            hits.as_deref_mut(),
            Some(hero_idx),
            vm.is_search_match(hero_idx),
            vm.is_current_search_match(hero_idx),
            hero_blocked,
            CardMarks::of(vm, hero).as_ref(),
        );
        card_positions.push((hero_idx, hero_center));
    }

    // Instructions card (only rendered when show_task_entry is true)
    if vm.show_task_entry() {
        let [instr_left, instr_center_raw, instr_right] = split_with_spines(layout[3]);
        render_spine(frame, instr_left, theme);
        render_spine(frame, instr_right, theme);
        let instr_center = Rect {
            x: instr_center_raw.x.saturating_add(1),
            y: instr_center_raw.y,
            width: instr_center_raw.width.saturating_sub(2),
            height: instr_center_raw.height,
        };
        let is_focused = matches!(vm.focus(), FocusArea::Instructions);
        let card_layout = render_task_entry_card(frame, instr_center, vm, theme, is_focused);

        // Set cursor position when task entry textarea is focused
        // Ratatui hides the cursor by default each frame, so we need to explicitly position it
        if is_focused {
            let task_entry = vm.task_entry();
            if task_entry.focus_element
                == crate::view_model::task_entry::CardFocusElement::TaskDescription
            {
                let (cursor_row, cursor_col) = task_entry.description.cursor();

                // Calculate absolute screen position within the textarea
                // Account for any block borders/padding
                let inner_rect = task_entry
                    .description
                    .block()
                    .map(|block| block.inner(card_layout.textarea))
                    .unwrap_or(card_layout.textarea);

                let cursor_x = inner_rect.x + cursor_col as u16;
                let cursor_y = inner_rect.y + cursor_row as u16;

                // Tell Ratatui to show the cursor at this position
                frame.set_cursor_position((cursor_x, cursor_y));
            }
        }
    }

    // Fork tooltip if enabled
    if vm.show_fork_tooltip() {
        let target_idx = vm.fork_index().unwrap_or_else(|| vm.activity().len().saturating_sub(1));
        let target_area = card_positions
            .iter()
            .find(|(idx, _)| *idx >= target_idx)
            .map(|(_, rect)| *rect)
            .or_else(|| card_positions.last().map(|(_, rect)| *rect));
        let tooltip_y = target_area.map(|rect| rect.y.saturating_sub(1)).unwrap_or(tl_center.y);
        let tooltip_width = tl_center.width.clamp(14, 30);
        let tooltip_x =
            tl_center.x.saturating_add(tl_center.width.saturating_sub(tooltip_width) / 2);
        let tooltip_area = Rect {
            x: tooltip_x,
            y: tooltip_y,
            width: tooltip_width,
            height: 1,
        };
        let tooltip = Paragraph::new(Span::styled(
            tr(&t!("Click here to fork")),
            Style::default()
                .fg(theme.tooltip_text)
                .bg(theme.bg)
                .add_modifier(Modifier::BOLD),
        ));
        frame.render_widget(tooltip, tooltip_area);
        if let Some(hits) = hits.as_deref_mut() {
            hits.register(tooltip_area, AgentSessionMouseAction::ForkHere(target_idx));
        }
    }

    // Footer with left/right segments
    // When search is active, show search input box instead of normal footer
    let footer_area = layout[4];
    if vm.search_active() {
        render_search_footer(frame, footer_area, vm, theme);
    } else {
        // The status row shared with the native views, laid out from the
        // Agent Activity view's template (`specs/Session-Viewer-Status-Bar.md`
        // SVSB-AREQ8, § Layout), with the default gutter (§ Gutters). The
        // shortcut widgets are the view's (SVSB-AREQ14; the live recorder's
        // are its native view's), the `tools` chips among them
        // (SVSB-AREQ13), and the shared widget is not built yet. The switch
        // affordance and the ACP label are mutually
        // exclusive:
        //  (a) the interactive runtime UI-switch affordance
        //      (Session-Viewer-UI-Extensions M2), a clickable
        //      "<key> Switch to <Agent> TUI" with a `SwitchUi` hit zone
        //      (record/replay sessions that have a native view); or
        //  (b) a passive `<Agent> (ACP)` label naming the bridged ACP agent,
        //      drawn WITHOUT any hit zone (structured-only ACP sessions).
        use crate::view::status_bar::{
            DEFAULT_STATUS_ROW_INSET, ShortcutHits, StatusRow, StatusView, StatusWidget,
            contributed_status_widgets, render_relay_notice, render_status_row, shortcut_widgets,
        };

        // The row spans the whole screen width: its gutter is counted from the
        // screen's edges, not from the view's content margin, so it is the
        // default inset of 1 (§ Gutters), like a native view of an agent with
        // that inset.
        let footer_area = Rect {
            x: area.x,
            width: area.width,
            ..footer_area
        };
        // A rejected template is said once in the relay notice's place
        // (SVSB-AREQ8).
        let (template, template_notice) = vm.status_template().resolve(
            StatusView::Activity,
            vm.contributed_widgets(),
            std::time::Instant::now(),
        );
        // The live recorder's relay notice, while its relay is degraded,
        // takes the left edge (`specs/ah-agent-record.md` § "Relay guarantees").
        let notices: Vec<&str> = [
            vm.relay_notice(),
            template_notice.as_deref(),
            vm.navigation_notice(),
            vm.launch_prompt_notice(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let footer_area = if notices.is_empty() {
            footer_area
        } else {
            render_relay_notice(
                frame,
                footer_area,
                &notices.join(" \u{b7} "),
                theme,
                DEFAULT_STATUS_ROW_INSET,
            )
        };
        let indicators = vm.footer_indicators();
        let switch = vm
            .show_switch_affordance()
            .then(|| {
                StatusWidget::switch(
                    vm.switch_affordance_label(),
                    vm.switch_affordance_short(),
                    theme,
                    AgentSessionMouseAction::SwitchUi,
                )
            })
            .flatten();
        let acp = (!vm.show_switch_affordance())
            .then(|| StatusWidget::acp(vm.acp_info_label(), theme))
            .flatten();
        // The cost segments while a usage source is attached (SVSB-AREQ6,
        // SVSB-AREQ10), and the contributed widgets the template names
        // (SVSB-AREQ9).
        let cost = vm.cost_segment();
        let model = vm.context_usage().current_model();
        let mut available = vec![
            model.as_deref().and_then(|model| {
                StatusWidget::model(model, theme, AgentSessionMouseAction::OpenCostPopup)
            }),
            Some(StatusWidget::halts(
                &indicators,
                theme,
                Some(AgentSessionMouseAction::OpenHaltsPopup),
            )),
            StatusWidget::changes(&indicators, theme),
            cost.as_ref().map(|segment| {
                StatusWidget::cost(segment, theme, AgentSessionMouseAction::OpenCostPopup)
            }),
            cost.as_ref().map(|segment| {
                StatusWidget::cost_rate(segment, theme, AgentSessionMouseAction::OpenCostPopup)
            }),
            vm.runway_segment().map(|segment| {
                StatusWidget::runway(&segment, theme, AgentSessionMouseAction::OpenAccountPopup)
            }),
            vm.context_percent_opt().map(|percent| {
                StatusWidget::context(
                    percent,
                    theme,
                    AgentSessionMouseAction::OpenContextBreakdown,
                )
            }),
            switch,
            acp,
        ];
        // The shortcut widgets (SVSB-AREQ14).
        available.extend(shortcut_widgets(
            vm.status_shortcuts(),
            theme,
            ShortcutHits {
                inbox: AgentSessionMouseAction::OpenInbox,
                next: AgentSessionMouseAction::InboxNext,
                new: AgentSessionMouseAction::NewConversation,
                help: AgentSessionMouseAction::ShowAllShortcuts,
                leader: AgentSessionMouseAction::EnterLeader,
                tool: AgentSessionMouseAction::OpenWorkspaceTool,
            },
        ));
        available.extend(contributed_status_widgets(
            &template,
            vm.contributed_widgets(),
            theme,
            AgentSessionMouseAction::ContributedWidget,
        ));
        let row = StatusRow::from_template(DEFAULT_STATUS_ROW_INSET, &template, available);
        let hits_drawn = render_status_row(frame, footer_area, theme, &row);
        if let Some(h) = hits.as_deref_mut() {
            for (action, rect) in hits_drawn {
                h.register(rect, action);
            }
        }
    }

    // Context files sidebar (rendered as an overlay on the right side)
    if vm.context_sidebar_visible() {
        let sidebar_width = (area.width * 30 / 100).max(20).min(area.width.saturating_sub(40));
        let sidebar_area = Rect {
            x: area.x + area.width.saturating_sub(sidebar_width),
            y: area.y,
            width: sidebar_width,
            height: area.height.saturating_sub(1), // leave room for footer
        };
        render_context_sidebar(frame, sidebar_area, vm, theme);
    }

    // Output modal overlay (dim background + centered panel)
    if let Some(modal) = vm.output_modal() {
        frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

        let modal_w = area.width.saturating_sub(area.width / 3).max(20);
        let modal_h = area.height.saturating_sub(area.height / 3).max(8);
        // Positioning shared with every other centered modal (M3 consolidation).
        let modal_area = ah_mux_ah::overlay::centered_overlay_rect(area, modal_w, modal_h);

        let header = match modal.kind {
            OutputModalKind::Text => tr(&t!("OUTPUT", ctx = "output modal header")),
            // The stream's name, not a word to translate.
            OutputModalKind::Stderr => "STDERR".to_string(),
            OutputModalKind::Binary => tr(&t!("BINARY", ctx = "output modal header")),
        };

        let header_style = match modal.kind {
            OutputModalKind::Stderr => Style::default()
                .fg(theme.gutter_stderr_fg)
                .bg(theme.bg)
                .add_modifier(Modifier::BOLD),
            _ => Style::default().fg(theme.primary).bg(theme.bg).add_modifier(Modifier::BOLD),
        };

        let body_style = match modal.kind {
            OutputModalKind::Stderr => Style::default().fg(theme.error).bg(theme.bg),
            OutputModalKind::Binary => Style::default().fg(theme.muted).bg(theme.bg),
            OutputModalKind::Text => Style::default().fg(theme.text).bg(theme.bg),
        };

        let mut lines = Vec::new();
        lines.push(Line::from(vec![Span::styled(header, header_style)]));
        lines.push(Line::from(vec![Span::raw(modal.title.clone())]));
        for chunk in modal.body.lines() {
            lines.push(Line::from(vec![Span::styled(
                chunk.to_string(),
                body_style,
            )]));
        }

        // Draw the modal box (Clear + bordered block) through the shared
        // overlay-box primitive so the overlay mechanics live once (M3). The
        // border inherits the block background/fg, matching the historical look;
        // the content is drawn into `modal_area` as before for visual parity.
        let box_spec = ah_mux_ah::overlay::OverlayBoxSpec {
            borders: Borders::ALL,
            background: Style::default().bg(theme.bg).fg(theme.text),
            ..ah_mux_ah::overlay::OverlayBoxSpec::new(modal_area)
        };
        ah_mux_ah::overlay::render_overlay_box(&box_spec, frame.buffer_mut());
        frame.render_widget(Paragraph::new(lines).style(body_style), modal_area);
    }

    // Sudo-broker approval dialog (M4) — highest-priority overlay.
    if let Some(sudo_vm) = vm.sudo_approval() {
        crate::view::sudo_approval_view::render_sudo_approval(frame, sudo_vm, area, theme);
    }

    // Egress-broker domain approval dialog (EG1) — same highest-priority overlay
    // treatment as sudo. Only one of the two is ever shown at a time.
    if let Some(domain_vm) = vm.domain_approval() {
        crate::view::domain_approval_view::render_domain_approval(frame, domain_vm, area, theme);
    }

    // Share popup (Session-Sharing M12) — centered overlay opened by the
    // `share-session` operation (default Ctrl+Alt+S).
    if let Some(share_vm) = vm.share_modal() {
        crate::view::share_view::render_share_popup(frame, share_vm, area, theme);
    }

    // The `?` keyboard-shortcut help modal (shared with the native SessionViewer),
    // topmost. Lists the session-viewer controls with key labels sourced from the
    // live keymap so user overrides show correctly.
    if vm.show_shortcut_help() {
        let entries = crate::view::dialogs::build_session_viewer_shortcuts(vm.settings());
        crate::view::dialogs::render_shortcut_help_entries(frame, area, &entries, theme);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod event_marks_on_cards {
        //! The annotation stage's marks on the event text of Agent Activity
        //! cards (`specs/Clickable-Identifiers.md`, "TUI Agent Activity
        //! view"): drawn on the rows the card wraps a line into, read back
        //! from the rendered buffer, never on text they were not made for.
        use super::*;
        use crate::view::hit_test::HitTestRegistry;
        use ah_rest_api_contract::{
            IdentifierSpan, IdentifierTarget, SPAN_ACTIVITY, SessionEvent,
            SessionIdentifierSpansEvent, SessionThoughtEvent,
        };
        use ratatui::{Terminal, backend::TestBackend};

        /// A view model with click-to-open on whose marks are the stage's
        /// file marks `spans` (character ranges of `text`, each naming
        /// `path`) on an event whose text is `text`.
        fn marked_vm(text: &str, spans: &[(u32, u32, &str)]) -> AgentSessionViewModel {
            let mut vm = AgentSessionViewModel::new(
                "marks".to_string(),
                Vec::new(),
                30,
                crate::settings::Settings::default(),
                None,
                Theme::default(),
            );
            vm.set_click_to_open_enabled(true);
            vm.observe_mark_event(&SessionEvent::Thought(SessionThoughtEvent {
                thought: text.as_bytes().to_vec(),
                reasoning: None,
                timestamp: 10,
            }));
            vm.observe_mark_event(&SessionEvent::IdentifierSpans(
                SessionIdentifierSpansEvent {
                    source: SPAN_ACTIVITY,
                    spans: spans
                        .iter()
                        .map(|(start, end, path)| IdentifierSpan {
                            kind: SPAN_ACTIVITY,
                            start: *start,
                            end: *end,
                            id_kind: b"file".to_vec(),
                            targets: vec![IdentifierTarget {
                                key: format!("file:{path}").into_bytes(),
                                path: path.as_bytes().to_vec(),
                                exists: true,
                                line: ah_rest_api_contract::link_map::NO_POS,
                                col: ah_rest_api_contract::link_map::NO_POS,
                                ..IdentifierTarget::default()
                            }],
                        })
                        .collect(),
                    timestamp: 11,
                    event_timestamp: 10,
                    ..SessionIdentifierSpansEvent::default()
                },
            ));
            vm
        }

        /// The character range of `needle` in `text`.
        fn range_of(text: &str, needle: &str) -> (u32, u32) {
            let byte = text.find(needle).expect("needle in text");
            let start = text[..byte].chars().count() as u32;
            (start, start + needle.chars().count() as u32)
        }

        struct Drawn {
            /// The text of every row the card draws, top to bottom.
            rows: Vec<String>,
            /// The underlined text of each row, top to bottom, rows without
            /// underlined cells left out.
            underlined: Vec<String>,
            /// The mark zones registered: (card, line, mark) and the text
            /// under each.
            zones: Vec<((usize, u16, u16), String)>,
        }

        /// Draw `row`'s card `width` columns wide at rest (or `open`) at
        /// presentation `level`, with `vm`'s marks.
        fn draw(
            vm: &AgentSessionViewModel,
            row: &AgentActivityRow,
            width: u16,
            open: bool,
            level: u8,
        ) -> Drawn {
            let theme = Theme::default();
            let mut card = format_activity_row(
                row,
                &theme,
                CardContext {
                    level,
                    render_now: None,
                    vm: Some(vm),
                    dimmed: false,
                },
            );
            card.fit_to(width);
            let height = card.height(open);
            let marks = CardMarks::of(vm, row);
            let mut hits = HitTestRegistry::new();
            let mut terminal = Terminal::new(TestBackend::new(width, height + 1)).unwrap();
            terminal
                .draw(|f| {
                    render_card(
                        f,
                        Rect {
                            x: 0,
                            y: 0,
                            width,
                            height,
                        },
                        &card,
                        &theme,
                        open,
                        false,
                        false,
                        false,
                        Some(&mut hits),
                        Some(0),
                        false,
                        false,
                        false,
                        marks.as_ref(),
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            let cell_text = |x: u16, y: u16| buffer[(x, y)].symbol().to_string();
            let rows: Vec<String> =
                (0..height).map(|y| (0..width).map(|x| cell_text(x, y)).collect()).collect();
            let mut underlined = Vec::new();
            for y in 0..height {
                let text: String = (0..width)
                    .filter(|x| buffer[(*x, y)].modifier.contains(Modifier::UNDERLINED))
                    .map(|x| cell_text(x, y))
                    .collect();
                if !text.is_empty() {
                    underlined.push(text);
                }
            }
            let zones = hits
                .zones()
                .iter()
                .filter_map(|zone| match zone.action {
                    AgentSessionMouseAction::OpenEventMark { card, line, mark } => {
                        let text: String = (zone.rect.x..zone.rect.x + zone.rect.width)
                            .map(|x| cell_text(x, zone.rect.y))
                            .collect();
                        Some(((card, line, mark), text))
                    }
                    _ => None,
                })
                .collect();
            Drawn {
                rows,
                underlined,
                zones,
            }
        }

        fn thought(text: &str) -> AgentActivityRow {
            AgentActivityRow::AgentThought {
                thought: text.to_string(),
            }
        }

        /// The mark a click on a zone opens, resolved the way the viewer's
        /// click handler resolves it (`open_event_mark`).
        fn clicked_path(
            vm: &AgentSessionViewModel,
            row: &AgentActivityRow,
            line: u16,
            mark: u16,
        ) -> String {
            let lines = card_event_lines(row, vm);
            let line = lines.text[line as usize].as_ref().expect("an event-text line");
            let marks = card_line_marks(vm.event_marks(), line);
            String::from_utf8(marks[mark as usize].targets[0].path.clone()).unwrap()
        }

        #[test]
        fn a_path_in_a_wrapped_paragraph_is_marked_where_it_is_drawn() {
            let path = "src/view/agent_session_view.rs";
            // Two message lines the card joins into one paragraph, which it
            // then wraps: the path is on the second source line.
            let text = format!(
                "The rendering of cards lives in a single module of the crate\n\
                 and the file is {path} which the view uses for every card."
            );
            let (start, end) = range_of(&text, path);
            let vm = marked_vm(&text, &[(start, end, path)]);
            let row = thought(&text);
            let drawn = draw(&vm, &row, 44, true, 0);
            assert_eq!(
                drawn.underlined,
                vec![path.to_string()],
                "{:?}",
                drawn.underlined
            );
            assert_eq!(drawn.zones.len(), 1);
            let ((card, line, mark), under) = &drawn.zones[0];
            assert_eq!((*card, under.as_str()), (0, path));
            assert_eq!(clicked_path(&vm, &row, *line, *mark), path);
        }

        #[test]
        fn a_path_in_the_header_summary_is_marked() {
            let path = "src/a.rs";
            let text = format!("See {path} now");
            let (start, end) = range_of(&text, path);
            let vm = marked_vm(&text, &[(start, end, path)]);
            let row = thought(&text);
            let drawn = draw(&vm, &row, 60, false, 0);
            assert_eq!(drawn.underlined, vec![path.to_string()]);
            // The mark's zone is registered after the header's toggle, so a
            // click on it opens the file instead of toggling the card.
            assert_eq!(drawn.zones.len(), 1);
            assert_eq!(drawn.zones[0].1, path);
        }

        #[test]
        fn a_path_longer_than_a_row_is_marked_on_both_rows_it_is_drawn_on() {
            let path = "crates/some-very-long-crate-name/src/deeply/nested/module/file_name.rs";
            let text = format!("Look:\n{path}");
            let (start, end) = range_of(&text, path);
            let vm = marked_vm(&text, &[(start, end, path)]);
            let row = thought(&text);
            let drawn = draw(&vm, &row, 40, true, 0);
            assert!(drawn.underlined.len() >= 2, "{:?}", drawn.underlined);
            assert_eq!(drawn.underlined.concat(), path);
            // One zone per drawn piece, all opening the same mark.
            assert_eq!(drawn.zones.len(), drawn.underlined.len());
            let pieces: String = drawn.zones.iter().map(|(_, text)| text.as_str()).collect();
            assert_eq!(pieces, path);
            for ((_, line, mark), _) in &drawn.zones {
                assert_eq!(clicked_path(&vm, &row, *line, *mark), path);
            }
        }

        #[test]
        fn a_path_on_a_row_the_clamp_hides_is_not_marked_until_the_card_opens() {
            // A level whose messages are clamped at rest.
            let level = (0..8u8)
                .find(|level| {
                    crate::view_model::activity_presentation::message_lines_at_rest(*level)
                        .is_some_and(|lines| lines <= 4)
                })
                .expect("a level that clamps messages");
            let path = "src/late.rs";
            let mut text = String::from("Summary line");
            for i in 0..12 {
                text.push_str(&format!("\n- item {i}"));
            }
            text.push_str(&format!("\n- last {path}"));
            let (start, end) = range_of(&text, path);
            let vm = marked_vm(&text, &[(start, end, path)]);
            let row = thought(&text);
            let at_rest = draw(&vm, &row, 60, false, level);
            assert!(at_rest.underlined.is_empty(), "{:?}", at_rest.underlined);
            assert!(at_rest.zones.is_empty());
            let open = draw(&vm, &row, 60, true, level);
            assert_eq!(open.underlined, vec![path.to_string()]);
        }

        #[test]
        fn a_mark_the_header_cuts_is_not_drawn() {
            // The summary is cut where the header's right end begins, inside
            // the path: no part of it is drawn.
            let path = "src/a/really/long/path/that/the/header/cuts.rs";
            let text = format!("Path {path}");
            let (start, end) = range_of(&text, path);
            let vm = marked_vm(&text, &[(start, end, path)]);
            let theme = Theme::default();
            let row = thought(&text);
            let card = format_activity_row(
                &row,
                &theme,
                CardContext {
                    level: 0,
                    render_now: None,
                    vm: Some(&vm),
                    dimmed: false,
                },
            );
            // Unwrapped (as a card too narrow to wrap is), the whole line is
            // the summary and the header cuts it.
            let mut terminal = Terminal::new(TestBackend::new(30, 2)).unwrap();
            let marks = CardMarks::of(&vm, &row);
            terminal
                .draw(|f| {
                    render_card(
                        f,
                        Rect {
                            x: 0,
                            y: 0,
                            width: 30,
                            height: 1,
                        },
                        &card,
                        &theme,
                        false,
                        false,
                        false,
                        false,
                        None,
                        Some(0),
                        false,
                        false,
                        false,
                        marks.as_ref(),
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert!(
                (0..30).all(|x| !buffer[(x, 0)].modifier.contains(Modifier::UNDERLINED)),
                "a cut mark is not drawn"
            );
        }

        #[test]
        fn a_path_in_a_tool_cards_output_line_is_marked() {
            let path = "target/out/report.txt";
            let line = format!("wrote {path}");
            let (start, end) = range_of(&line, path);
            let vm = marked_vm(&line, &[(start, end, path)]);
            let row = AgentActivityRow::ToolUse {
                tool_name: "Bash".to_string(),
                command: Some("make report".to_string()),
                tool_execution_id: "t1".to_string(),
                last_line: Some(line.clone()),
                completed: true,
                status: ToolStatus::Completed,
                pipeline: None,
                start_time: std::time::Instant::now(),
                end_time: None,
            };
            let drawn = draw(&vm, &row, 60, true, 0);
            assert_eq!(drawn.underlined, vec![path.to_string()]);
            let ((_, line_index, mark), _) = &drawn.zones[0];
            assert_eq!(clicked_path(&vm, &row, *line_index, *mark), path);
        }

        #[test]
        fn card_event_lines_follow_the_message_lines_the_card_draws() {
            // A blank line ends the list item, so the paragraph is a line of
            // its own (without it the paragraph continues the item; see
            // `a_line_continuing_a_list_item_is_marked_on_the_row_that_draws_it`).
            let text = "# Where\n- see src/a.rs\n\nA paragraph that\n  continues here.\n```rust\nlet x = 1;\n```\nend src/b.rs";
            let vm = marked_vm("", &[]);
            let row = thought(text);
            let lines = card_event_lines(&row, &vm);
            let card = format_activity_row(
                &row,
                &Theme::default(),
                CardContext {
                    level: 0,
                    render_now: None,
                    vm: Some(&vm),
                    dimmed: false,
                },
            );
            let message = card.message.expect("a thought card has message lines");
            assert!(lines.message);
            let drawn: Vec<String> = message.iter().map(content_line_text).collect();
            assert_eq!(lines.displayed, drawn);
            let sources: Vec<Option<&str>> =
                lines.text.iter().map(|line| line.as_ref().map(|l| l.source.as_str())).collect();
            assert_eq!(
                sources,
                vec![
                    Some("# Where"),
                    Some("- see src/a.rs"),
                    Some(""),
                    Some("A paragraph that continues here."),
                    None,
                    Some("let x = 1;"),
                    Some("end src/b.rs"),
                ]
            );
            // The joined paragraph keeps where each of its lines starts.
            let paragraph = lines.text[3].as_ref().unwrap();
            assert_eq!(
                paragraph.parts,
                vec![
                    SourcePart {
                        line: "A paragraph that".to_string(),
                        at: 0,
                        lead: 0
                    },
                    SourcePart {
                        line: "  continues here.".to_string(),
                        at: 17,
                        lead: 2
                    },
                ]
            );
        }

        /// The card draws a plain line after a list item on the item's row
        /// (`reflow_paragraphs` joins it, as Markdown reads it): each path is
        /// marked where that row draws it, and only there.
        #[test]
        fn a_line_continuing_a_list_item_is_marked_on_the_row_that_draws_it() {
            let text = "Intro\n- see src/a.rs\nand also src/c.rs here";
            let (a_start, a_end) = range_of(text, "src/a.rs");
            let (c_start, c_end) = range_of(text, "src/c.rs");
            let vm = marked_vm(
                text,
                &[(a_start, a_end, "src/a.rs"), (c_start, c_end, "src/c.rs")],
            );
            let row = thought(text);
            let drawn = draw(&vm, &row, 80, true, 0);
            assert!(
                drawn
                    .rows
                    .iter()
                    .any(|row| row.contains("• see src/a.rs and also src/c.rs here")),
                "the item and its continuation are one drawn row: {:#?}",
                drawn.rows
            );
            assert_eq!(drawn.underlined, vec!["src/a.rssrc/c.rs".to_string()]);
            let under: Vec<&str> = drawn.zones.iter().map(|(_, text)| text.as_str()).collect();
            assert_eq!(under, vec!["src/a.rs", "src/c.rs"]);
            for ((_, line, mark), under) in &drawn.zones {
                assert_eq!(&clicked_path(&vm, &row, *line, *mark), under);
            }
        }

        #[test]
        fn a_card_whose_rows_do_not_spell_out_its_lines_draws_no_marks() {
            // The marks of one text, the card of another: nothing lines up,
            // so nothing is drawn, rather than a mark on the wrong text.
            let path = "src/a.rs";
            let text = format!("See {path} now");
            let (start, end) = range_of(&text, path);
            let vm = marked_vm(&text, &[(start, end, path)]);
            let marks = CardMarks::of(&vm, &thought(&text)).expect("marks");
            let theme = Theme::default();
            let mut other = format_activity_row(
                &thought("Something else entirely"),
                &theme,
                CardContext {
                    level: 0,
                    render_now: None,
                    vm: Some(&vm),
                    dimmed: false,
                },
            );
            other.fit_to(60);
            assert_eq!(event_rows(&other, &marks.lines), None);
        }
    }
    use crate::view_model::task_execution::{InputType, PipelineSegment};

    /// The card built as the view builds it, at the default style.
    fn card_for(row: &AgentActivityRow, theme: &Theme, dimmed: bool) -> Card {
        format_activity_row(
            row,
            theme,
            CardContext {
                level: crate::view_model::activity_presentation::default_verbosity(),
                render_now: None,
                vm: None,
                dimmed,
            },
        )
    }

    /// The card's lines: its header's summary as the first line, then its
    /// body.
    fn lines_of(card: &Card) -> Vec<ContentLine> {
        let first = match card.summary.as_slice() {
            [(text, Some(style))] => ContentLine::styled(text.clone(), *style),
            [(text, None)] => ContentLine::plain(text.clone()),
            spans => ContentLine::with_spans(spans.to_vec()),
        };
        let mut lines = vec![first];
        lines.extend(card.content_area.lines.iter().cloned());
        lines
    }

    /// AF-M5 / AFID-AREQ7 (specs/Activity-View-Fidelity.md): a card whose row
    /// carries no event time must show the time as unknown. The views used to
    /// print a fixed `14:22` on every thought, edit, read, delete and user
    /// prompt, which reads as a real timestamp and is wrong for every session.
    #[test]
    fn rows_without_event_time_show_unknown_not_a_fabricated_clock() {
        let theme = Theme::default();
        let rows = [
            AgentActivityRow::AgentThought {
                thought: "reasoning".into(),
            },
            AgentActivityRow::AgentEdit {
                file_path: "src/lib.rs".into(),
                lines_added: 1,
                lines_removed: 0,
                description: None,
            },
            AgentActivityRow::AgentRead {
                file_path: "src/lib.rs".into(),
                range: None,
            },
            AgentActivityRow::AgentDeleted {
                file_path: "src/old.rs".into(),
                lines_removed: 3,
            },
            AgentActivityRow::UserInput {
                author: "you".into(),
                content: "hello".into(),
                input_type: InputType::Text,
                confirmed: true,
                timestamp: std::time::Instant::now(),
            },
            AgentActivityRow::Plan {
                entries: Vec::new(),
                is_update: false,
                timestamp: None,
            },
        ];
        for row in &rows {
            let card = card_for(row, &theme, false);
            assert_eq!(
                card.time, None,
                "{row:?}: a row without an event time shows no time, never a made-up one"
            );
            assert!(card.duration.is_none(), "{row:?} has no duration");
        }
    }

    /// Verifies pipeline commands are colored based on their execution status.
    #[test]
    fn pipeline_metadata_colors_each_command() {
        let theme = Theme::default();
        let pipeline = PipelineMeta {
            segments: vec![
                PipelineSegment::new(Some(PipelineStatus::Success), Some("1KB".into())),
                PipelineSegment::new(Some(PipelineStatus::Failed), None),
                PipelineSegment::new(Some(PipelineStatus::Skipped), None),
            ],
        };

        let line = format_command_line(
            "cat a | grep b | sort",
            &theme,
            Some(ToolStatus::Failed),
            Some("9KB"),
            false,
            Some(&pipeline),
        );

        let find_color = |needle: &str| -> Option<Color> {
            line.spans.iter().find(|s| s.content.contains(needle)).and_then(|s| s.style.fg)
        };

        assert_eq!(find_color("cat"), Some(theme.accent));
        assert_eq!(find_color("grep"), Some(theme.error));
        assert_eq!(find_color("sort"), Some(theme.muted));
        // Size attaches to the first provided output slot
        assert_eq!(find_color("1KB"), Some(theme.muted));
    }

    /// Verifies dimmed pipelines use dim color styling.
    #[test]
    fn dimmed_pipeline_prefers_dim_colors() {
        let theme = Theme::default();
        let pipeline = PipelineMeta {
            segments: vec![PipelineSegment::new(None, None)],
        };

        let line = format_command_line(
            "echo done",
            &theme,
            Some(ToolStatus::Completed),
            Some("2KB"),
            true,
            Some(&pipeline),
        );

        let cmd_style =
            line.spans.iter().find(|s| s.content.contains("echo")).and_then(|s| s.style.fg);
        assert_eq!(cmd_style, Some(theme.dim_text));
        assert!(line.spans.iter().any(|s| s.content.contains("2KB")));
    }

    /// Verifies read cards show "file.rs (lines 40-50)" format with dim text for range.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_read_card_line_range_format
    #[test]
    fn read_range_lines_are_dimmed() {
        let theme = Theme::default();
        let card = card_for(
            &AgentActivityRow::AgentRead {
                file_path: "src/lib.rs".into(),
                range: Some("10-20".into()),
            },
            &theme,
            false,
        );
        let card_lines = lines_of(&card);

        // With the new card_rendering integration, we now have a single line
        // with spans: "file.rs (lines 10-20)"
        assert!(
            !card_lines.is_empty(),
            "Should have at least one content line"
        );

        let first_line = &card_lines[0];

        // The line should use spans for formatting
        assert!(
            first_line.has_spans(),
            "Read card should use spans for formatting"
        );

        // Collect all text from spans
        let full_text: String = first_line.spans.iter().map(|(text, _)| text.as_str()).collect();

        // Verify format: "file.rs (lines 10-20)"
        assert!(
            full_text.contains("src/lib.rs"),
            "Should contain file path, got: {}",
            full_text
        );
        assert!(
            full_text.contains("(lines 10-20)"),
            "Should contain line range in format '(lines 10-20)', got: {}",
            full_text
        );

        // Verify the range part uses dim_text color
        let range_span = first_line.spans.iter().find(|(text, _)| text.contains("(lines"));
        assert!(range_span.is_some(), "Should find range span");
        if let Some((_, style)) = range_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.dim_text),
                "Range should use dim_text color"
            );
        }
    }

    /// Verifies dimmed activity cards render content with dim text color.
    #[test]
    fn dimmed_cards_use_dim_text_for_content() {
        use ratatui::{Terminal, backend::TestBackend};
        let theme = Theme::default();
        let card = card_for(
            &AgentActivityRow::AgentThought {
                thought: "DimMe".into(),
            },
            &theme,
            true,
        );
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
        terminal
            .draw(|f| {
                render_card(
                    f,
                    Rect {
                        x: 0,
                        y: 0,
                        width: 40,
                        height: 5,
                    },
                    &card,
                    &theme,
                    false, // open
                    false, // hero
                    true,  // dimmed
                    false, // selected
                    None,
                    Some(0),
                    false, // is_search_match
                    false, // is_current_search_match
                    false, // blocked
                    None,  // marks
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        // find text "DimMe"
        let mut found = false;
        for y in 0..buffer.area().height {
            for x in 0..buffer.area().width {
                if let Some(cell) = buffer.cell((x, y)) {
                    if cell.symbol() == "D" {
                        found = true;
                        assert_eq!(
                            cell.style().fg,
                            Some(theme.dim_text),
                            "dimmed card text should use dim_text color"
                        );
                        break;
                    }
                }
            }
            if found {
                break;
            }
        }
        assert!(found, "expected to render dimmed content text");
    }

    /// Verifies that format_activity_row() produces colored pipeline output in production.
    ///
    /// This test ensures that the production rendering path (not just tests) uses
    /// the pipeline metadata to apply semantic coloring to command segments.
    #[test]
    fn test_production_pipeline_coloring() {
        let theme = Theme::default();
        let pipeline = PipelineMeta {
            segments: vec![
                PipelineSegment::new(Some(PipelineStatus::Success), Some("512B".into())),
                PipelineSegment::new(Some(PipelineStatus::Failed), Some("0B".into())),
            ],
        };

        let now = std::time::Instant::now();
        let row = AgentActivityRow::ToolUse {
            tool_name: "cat file.txt | grep error".to_string(),
            command: None,
            tool_execution_id: "test-123".to_string(),
            last_line: Some("no matches found".to_string()),
            completed: true,
            status: ToolStatus::Failed,
            pipeline: Some(pipeline),
            start_time: now,
            end_time: Some(now),
        };

        let card = card_for(&row, &theme, false);
        let card_lines = lines_of(&card);

        // The first content line should be a command line with colored spans
        let first_line = &card_lines[0];
        assert!(
            first_line.has_spans(),
            "Production format_activity_row should produce a ContentLine with spans for pipeline coloring"
        );

        // Verify that we have multiple spans (indicating colored output)
        assert!(
            first_line.spans.len() > 1,
            "Pipeline command line should have multiple styled spans"
        );

        // Find the 'cat' span and verify it's green (success/accent color)
        let cat_span = first_line.spans.iter().find(|(text, _)| text.contains("cat"));
        assert!(cat_span.is_some(), "Should find 'cat' command in spans");
        if let Some((_, style)) = cat_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.accent),
                "Successful pipeline segment 'cat' should be green/accent colored"
            );
        }

        // Find the 'grep' span and verify it's red (error color)
        let grep_span = first_line.spans.iter().find(|(text, _)| text.contains("grep"));
        assert!(grep_span.is_some(), "Should find 'grep' command in spans");
        if let Some((_, style)) = grep_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.error),
                "Failed pipeline segment 'grep' should be red/error colored"
            );
        }
    }

    /// Verifies green for exit 0, red for non-zero, gray for skipped in production.
    #[test]
    fn test_pipeline_success_failure_colors() {
        let theme = Theme::default();
        let pipeline = PipelineMeta {
            segments: vec![
                PipelineSegment::new(Some(PipelineStatus::Success), None),
                PipelineSegment::new(Some(PipelineStatus::Failed), None),
                PipelineSegment::new(Some(PipelineStatus::Skipped), None),
            ],
        };

        let now = std::time::Instant::now();
        let row = AgentActivityRow::ToolUse {
            tool_name: "ls | wc | sort".to_string(),
            command: None,
            tool_execution_id: "test-456".to_string(),
            last_line: None,
            completed: true,
            status: ToolStatus::Failed,
            pipeline: Some(pipeline),
            start_time: now,
            end_time: Some(now),
        };

        let card = card_for(&row, &theme, false);
        let card_lines = lines_of(&card);
        let first_line = &card_lines[0];

        // Verify colors for each segment
        let ls_span = first_line.spans.iter().find(|(text, _)| text.contains("ls"));
        let wc_span = first_line.spans.iter().find(|(text, _)| text.contains("wc"));
        let sort_span = first_line.spans.iter().find(|(text, _)| text.contains("sort"));

        // Success segment (ls) should be green/accent
        if let Some((_, style)) = ls_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.accent),
                "Success segment should be accent/green"
            );
        }

        // Failed segment (wc) should be red/error
        if let Some((_, style)) = wc_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.error),
                "Failed segment should be error/red"
            );
        }

        // Skipped segment (sort) should be gray/muted
        if let Some((_, style)) = sort_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.muted),
                "Skipped segment should be muted/gray"
            );
        }
    }

    /// Verifies output size (e.g., "12K") appears next to pipeline segments.
    #[test]
    fn test_output_size_displayed() {
        let theme = Theme::default();
        let pipeline = PipelineMeta {
            segments: vec![
                PipelineSegment {
                    command: "cat".to_string(),
                    exit_code: Some(0),
                    output_bytes: 12288, // 12K
                    output_size: Some("12K".to_string()),
                    status: Some(PipelineStatus::Success),
                    is_skipped: false,
                },
                PipelineSegment {
                    command: "grep".to_string(),
                    exit_code: Some(0),
                    output_bytes: 1536, // 1.5K
                    output_size: Some("1.5K".to_string()),
                    status: Some(PipelineStatus::Success),
                    is_skipped: false,
                },
            ],
        };

        let now = std::time::Instant::now();
        let row = AgentActivityRow::ToolUse {
            tool_name: "cat file | grep pattern".to_string(),
            command: None,
            tool_execution_id: "test-789".to_string(),
            last_line: None,
            completed: true,
            status: ToolStatus::Completed,
            pipeline: Some(pipeline),
            start_time: now,
            end_time: Some(now),
        };

        let card = card_for(&row, &theme, false);
        let card_lines = lines_of(&card);
        let first_line = &card_lines[0];

        // Verify output size is displayed
        let all_text: String = first_line.spans.iter().map(|(text, _)| text.as_str()).collect();

        assert!(
            all_text.contains("12K"),
            "Output size '12K' should appear in the command line, got: {}",
            all_text
        );
        assert!(
            all_text.contains("1.5K"),
            "Output size '1.5K' should appear in the command line, got: {}",
            all_text
        );

        // Verify size spans are styled with muted color
        let size_12k_span = first_line.spans.iter().find(|(text, _)| text.contains("12K"));
        if let Some((_, style)) = size_12k_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.muted),
                "Output size should be styled with muted color"
            );
        }
    }

    /// Verifies commands after failure are grayed (muted color).
    ///
    /// Verification requirement: test_ran_card_skipped_command_gray
    /// When a pipeline command fails, subsequent commands are skipped and should
    /// be displayed in muted/gray color to indicate they were not executed.
    #[test]
    fn test_ran_card_skipped_command_gray() {
        let theme = Theme::default();
        // Pipeline: first command succeeds, second fails, third is skipped
        let pipeline = PipelineMeta {
            segments: vec![
                PipelineSegment {
                    command: "find".to_string(),
                    exit_code: Some(0),
                    output_bytes: 4096,
                    output_size: Some("4K".to_string()),
                    status: Some(PipelineStatus::Success),
                    is_skipped: false,
                },
                PipelineSegment {
                    command: "xargs".to_string(),
                    exit_code: Some(1),
                    output_bytes: 0,
                    output_size: Some("0B".to_string()),
                    status: Some(PipelineStatus::Failed),
                    is_skipped: false,
                },
                PipelineSegment {
                    command: "head".to_string(),
                    exit_code: None, // Not executed
                    output_bytes: 0,
                    output_size: None,
                    status: Some(PipelineStatus::Skipped),
                    is_skipped: true,
                },
            ],
        };

        let now = std::time::Instant::now();
        let row = AgentActivityRow::ToolUse {
            tool_name: "find . -name '*.rs' | xargs grep TODO | head -10".to_string(),
            command: None,
            tool_execution_id: "test-skipped".to_string(),
            last_line: None,
            completed: true,
            status: ToolStatus::Failed,
            pipeline: Some(pipeline),
            start_time: now,
            end_time: Some(now),
        };

        let card = card_for(&row, &theme, false);
        let card_lines = lines_of(&card);
        let first_line = &card_lines[0];

        // Find the 'head' command span (skipped command)
        let head_span = first_line.spans.iter().find(|(text, _)| text.contains("head"));
        assert!(head_span.is_some(), "Should find 'head' command in spans");

        if let Some((_, style)) = head_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.muted),
                "Skipped command 'head' should be grayed out with muted color, but got {:?}",
                style.and_then(|s| s.fg)
            );
        }

        // Also verify the failed command is red
        let xargs_span = first_line.spans.iter().find(|(text, _)| text.contains("xargs"));
        if let Some((_, style)) = xargs_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.error),
                "Failed command 'xargs' should be red/error colored"
            );
        }
    }

    /// Verifies command syntax highlighting for shell operators.
    ///
    /// Tests the highlight_command_syntax() function which provides syntax
    /// coloring for shell commands:
    /// - Commands: primary color, bold
    /// - Operators: warning color, bold
    /// - Flags: accent color
    /// - Arguments: text color
    #[test]
    fn test_command_syntax_highlighting() {
        let theme = Theme::default();

        // Test command with pipe operator
        let spans = highlight_command_syntax("cat file.txt | grep pattern", &theme, false);

        // Find and verify 'cat' is primary/bold (first command)
        let cat_span = spans.iter().find(|s| s.content.contains("cat"));
        assert!(cat_span.is_some(), "Should find 'cat' command");
        if let Some(span) = cat_span {
            assert_eq!(
                span.style.fg,
                Some(theme.primary),
                "Command 'cat' should be primary color"
            );
        }

        // Find and verify '|' is warning/bold (operator)
        let pipe_span = spans.iter().find(|s| s.content.as_ref() == "|");
        assert!(pipe_span.is_some(), "Should find '|' operator");
        if let Some(span) = pipe_span {
            assert_eq!(
                span.style.fg,
                Some(theme.warning),
                "Operator '|' should be warning color"
            );
        }

        // Find and verify 'grep' is primary/bold (command after operator)
        let grep_span = spans.iter().find(|s| s.content.contains("grep"));
        assert!(grep_span.is_some(), "Should find 'grep' command");
        if let Some(span) = grep_span {
            assert_eq!(
                span.style.fg,
                Some(theme.primary),
                "Command 'grep' after operator should be primary color"
            );
        }
    }

    /// Verifies command syntax highlighting for flags.
    #[test]
    fn test_command_syntax_highlighting_flags() {
        let theme = Theme::default();

        let spans = highlight_command_syntax("ls -la --color=auto /tmp", &theme, false);

        // Find and verify '-la' is accent color (flag)
        let la_span = spans.iter().find(|s| s.content.contains("-la"));
        assert!(la_span.is_some(), "Should find '-la' flag");
        if let Some(span) = la_span {
            assert_eq!(
                span.style.fg,
                Some(theme.accent),
                "Flag '-la' should be accent color"
            );
        }

        // Find and verify '--color=auto' is accent color (long flag)
        let color_span = spans.iter().find(|s| s.content.contains("--color"));
        assert!(color_span.is_some(), "Should find '--color=auto' flag");
        if let Some(span) = color_span {
            assert_eq!(
                span.style.fg,
                Some(theme.accent),
                "Flag '--color=auto' should be accent color"
            );
        }
    }

    /// Verifies stderr gutter indicator is properly set on ContentLine.
    #[test]
    fn test_stderr_content_line() {
        // Test that stderr() constructor sets is_stderr to true
        let stderr_line = ContentLine::stderr("Error: command not found");
        assert!(
            stderr_line.is_stderr,
            "stderr() should set is_stderr to true"
        );
        assert_eq!(stderr_line.text, "Error: command not found");

        // Test that with_stderr() builder method works
        let line = ContentLine::plain("some output").with_stderr(true);
        assert!(
            line.is_stderr,
            "with_stderr(true) should set is_stderr to true"
        );

        // Test that normal lines have is_stderr false
        let normal_line = ContentLine::plain("normal output");
        assert!(
            !normal_line.is_stderr,
            "plain() should set is_stderr to false"
        );
    }

    /// Verifies stop button is rendered for running commands.
    #[test]
    fn test_stop_button_for_running_commands() {
        let theme = Theme::default();

        // Running command (not completed)
        let running_row = AgentActivityRow::ToolUse {
            tool_name: "npm run build".to_string(),
            command: None,
            tool_execution_id: "test-running".to_string(),
            last_line: Some("Building...".to_string()),
            completed: false,
            status: ToolStatus::Started,
            pipeline: None,
            start_time: std::time::Instant::now(),
            end_time: None,
        };

        let running_card = card_for(&running_row, &theme, false);

        assert_eq!(running_card.label, "RUNNING npm");
        assert!(running_card.stop, "a running command has the stop mark");
        let controls = running_card.header_controls(None, &theme);
        assert_eq!(
            controls[0].0, "\u{25a0} ",
            "the stop mark leads the header's right end"
        );
        assert_eq!(
            controls[0].1.fg,
            Some(theme.dim_error),
            "Stop button should use dim_error color when not focused"
        );
    }

    /// Verifies stop button is NOT rendered for completed commands.
    #[test]
    fn test_no_stop_button_for_completed_commands() {
        let theme = Theme::default();

        // Completed command
        let now = std::time::Instant::now();
        let completed_row = AgentActivityRow::ToolUse {
            tool_name: "npm run build".to_string(),
            command: None,
            tool_execution_id: "test-completed".to_string(),
            last_line: Some("Build successful".to_string()),
            completed: true,
            status: ToolStatus::Completed,
            pipeline: None,
            start_time: now,
            end_time: Some(now),
        };

        let completed_card = card_for(&completed_row, &theme, false);

        assert_eq!(completed_card.label, "RAN npm");
        assert!(!completed_card.stop, "a finished command has no stop mark");
        assert!(
            completed_card
                .header_controls(None, &theme)
                .iter()
                .all(|(text, _)| !text.contains('\u{25a0}')),
            "no stop mark on a finished command"
        );
    }

    /// FM2 verification: the RAN card renders the actual command line the tool
    /// ran (from the `tool_use` event args), not just the tool name.
    ///
    /// Regression guard for the M7 dual-UI parity finding where the Agent
    /// Activity RAN card showed `$ Bash` (the tool NAME) instead of the real
    /// command (`$ echo "hello from terminal" > terminal-output.txt`). The
    /// command flows in the `SessionEvent::ToolUse` args and is lifted into
    /// `AgentActivityRow::ToolUse.command`; this test asserts it reaches the
    /// rendered card content.
    #[test]
    fn test_activity_ran_card_renders_command_line() {
        let theme = Theme::default();
        let now = std::time::Instant::now();

        let command = "echo \"hello from terminal\" > terminal-output.txt";
        let row = AgentActivityRow::ToolUse {
            tool_name: "Bash".to_string(),
            command: Some(command.to_string()),
            tool_execution_id: "exec-echo-1".to_string(),
            last_line: None,
            completed: true,
            status: ToolStatus::Completed,
            pipeline: None,
            start_time: now,
            end_time: Some(now),
        };

        let card = card_for(&row, &theme, false);
        let card_lines = lines_of(&card);

        // Collect the full rendered text of the command (`$ …`) line, joining
        // both plain text and per-token spans.
        let command_line = &card_lines[0];
        let rendered: String = if command_line.has_spans() {
            command_line.spans.iter().map(|(t, _)| t.as_str()).collect()
        } else {
            command_line.text.clone()
        };

        // The card must render the actual command, not the bare tool name.
        assert!(
            rendered.contains("echo") && rendered.contains("terminal-output.txt"),
            "RAN card must render the real command line, got: {rendered:?}"
        );
        assert_ne!(
            rendered.trim(),
            "$ Bash",
            "RAN card must not render just the tool name (`$ Bash`)"
        );
        assert!(
            !rendered.contains("Bash"),
            "RAN card command line must show the command, not the tool name 'Bash', got: {rendered:?}"
        );

        // The title box keeps the tool-name label so the card type stays
        // identifiable ("RAN Bash").
        assert_eq!(
            card.label, "RAN Bash",
            "completed tool card's label is RAN and the tool"
        );

        // Sanity: when no command is carried, the card falls back to the tool
        // name (preserving behavior for tools without a command string).
        let fallback_row = AgentActivityRow::ToolUse {
            tool_name: "Bash".to_string(),
            command: None,
            tool_execution_id: "exec-echo-2".to_string(),
            last_line: None,
            completed: true,
            status: ToolStatus::Completed,
            pipeline: None,
            start_time: now,
            end_time: Some(now),
        };
        let fallback_card = card_for(&fallback_row, &theme, false);
        let fallback_card_lines = lines_of(&fallback_card);
        let fb_line = &fallback_card_lines[0];
        let fb_rendered: String = if fb_line.has_spans() {
            fb_line.spans.iter().map(|(t, _)| t.as_str()).collect()
        } else {
            fb_line.text.clone()
        };
        assert!(
            fb_rendered.contains("Bash"),
            "without a command, the RAN card falls back to the tool name, got: {fb_rendered:?}"
        );
    }

    /// A tool that is not a shell names its subject after its label, as the
    /// native clients do (`Search(pattern: "pub fn")`; AAT-AREQ4), without
    /// the shell prompt.
    #[test]
    fn a_non_shell_tool_card_names_its_subject() {
        let theme = Theme::default();
        let now = std::time::Instant::now();
        let args = serde_json::json!({"pattern": "pub fn", "path": "src"});
        assert_eq!(
            crate::view_model::task_execution::command_from_tool_args("Grep", &args).as_deref(),
            Some("pub fn")
        );
        let row = AgentActivityRow::ToolUse {
            tool_name: "Grep".to_string(),
            command: crate::view_model::task_execution::command_from_tool_args("Grep", &args),
            tool_execution_id: "grep-1".to_string(),
            last_line: None,
            completed: true,
            status: ToolStatus::Completed,
            pipeline: None,
            start_time: now,
            end_time: Some(now),
        };
        let card = card_for(&row, &theme, false);
        let summary: String = card.summary.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(summary, "pub fn");
        assert_eq!(card.label, "RAN Grep");
        let read = serde_json::json!({"file_path": "/work/project/src/utils.rs"});
        assert_eq!(
            crate::view_model::task_execution::command_from_tool_args("Read", &read).as_deref(),
            Some("…/src/utils.rs")
        );
        let shell = serde_json::json!({"command": "cargo test", "description": "Run tests"});
        assert_eq!(
            crate::view_model::task_execution::command_from_tool_args("Bash", &shell).as_deref(),
            Some("cargo test")
        );
    }

    // ========================================================================
    // M3 Verification Requirement Tests
    // ========================================================================

    /// Verifies thought cards render "- " as "• " (bullet conversion).
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_thought_card_markdown_bullet_points
    #[test]
    fn test_thought_card_markdown_bullet_points() {
        let theme = Theme::default();

        // Create a thought with markdown bullet points
        let thought_row = AgentActivityRow::AgentThought {
            thought: "Tasks to complete:\n- First task\n- Second task\n* Third task".to_string(),
        };

        let card = card_for(&thought_row, &theme, false);
        let card_lines = lines_of(&card);

        // Verify that bullet points are converted to "• "
        let bullet_lines: Vec<_> = card_lines.iter().filter(|l| l.text.contains("• ")).collect();

        assert_eq!(
            bullet_lines.len(),
            3,
            "Should have 3 bullet point lines, got: {}",
            bullet_lines.len()
        );

        // Verify bullet content
        assert!(
            bullet_lines.iter().any(|l| l.text.contains("• First task")),
            "Should contain '• First task'"
        );
        assert!(
            bullet_lines.iter().any(|l| l.text.contains("• Second task")),
            "Should contain '• Second task'"
        );
        assert!(
            bullet_lines.iter().any(|l| l.text.contains("• Third task")),
            "Should contain '• Third task'"
        );
    }

    /// Verifies code blocks have language header with copy button.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_thought_card_code_block_header
    #[test]
    fn test_thought_card_code_block_header() {
        let theme = Theme::default();

        // Create a thought with a code block
        let thought_row = AgentActivityRow::AgentThought {
            thought: "Here's some code:\n```rust\nfn main() {\n    println!(\"hello\");\n}\n```"
                .to_string(),
        };

        let card = card_for(&thought_row, &theme, false);
        let card_lines = lines_of(&card);

        // Find the code block header line (should have spans with language and copy button)
        let header_line = card_lines.iter().find(|l| {
            l.has_spans() && {
                let text: String = l.spans.iter().map(|(t, _)| t.as_str()).collect();
                text.contains("rust") && text.contains("❐")
            }
        });

        assert!(
            header_line.is_some(),
            "Should find a code block header with language 'rust' and copy button '❐'"
        );

        // Verify the header has the expected structure
        if let Some(line) = header_line {
            let full_text: String = line.spans.iter().map(|(t, _)| t.as_str()).collect();
            assert!(
                full_text.contains("rust"),
                "Header should contain language 'rust', got: {}",
                full_text
            );
            assert!(
                full_text.contains("❐"),
                "Header should contain copy button '❐', got: {}",
                full_text
            );

            // Verify copy button has primary color
            let copy_span = line.spans.iter().find(|(t, _)| t.contains("❐"));
            if let Some((_, style)) = copy_span {
                assert_eq!(
                    style.and_then(|s| s.fg),
                    Some(theme.primary),
                    "Copy button should have primary color"
                );
            }

            // Verify the header has code_header_bg background
            let lang_span = line.spans.iter().find(|(t, _)| t.contains("rust"));
            if let Some((_, style)) = lang_span {
                assert_eq!(
                    style.and_then(|s| s.bg),
                    Some(theme.code_header_bg),
                    "Language header should have code_header_bg background"
                );
            }
        }
    }

    /// Verifies read cards show "file.rs (lines 40-50)" format.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_read_card_line_range_format
    #[test]
    fn test_read_card_line_range_format() {
        let theme = Theme::default();

        let read_row = AgentActivityRow::AgentRead {
            file_path: "src/config.rs".into(),
            range: Some("40-50".into()),
        };

        let card = card_for(&read_row, &theme, false);
        let card_lines = lines_of(&card);

        assert!(!card_lines.is_empty(), "Read card should have content");

        let first_line = &card_lines[0];

        // Should use spans for formatting
        assert!(
            first_line.has_spans(),
            "Read card should use spans for formatting"
        );

        // Collect text from spans
        let full_text: String = first_line.spans.iter().map(|(t, _)| t.as_str()).collect();

        // Verify the exact format: "file.rs (lines 40-50)"
        assert!(
            full_text.contains("src/config.rs"),
            "Should contain file path"
        );
        assert!(
            full_text.contains("(lines 40-50)"),
            "Should contain '(lines 40-50)', got: {}",
            full_text
        );
    }

    /// Verifies edited cards show "+5 -3" summary in green/red.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_edited_card_diff_summary
    #[test]
    fn test_edited_card_diff_summary() {
        let theme = Theme::default();

        let edit_row = AgentActivityRow::AgentEdit {
            file_path: "src/main.rs".into(),
            lines_added: 5,
            lines_removed: 3,
            description: None,
        };

        let card = card_for(&edit_row, &theme, false);
        let card_lines = lines_of(&card);

        assert!(!card_lines.is_empty(), "Edit card should have content");

        let summary_line = &card_lines[0];

        // Should use spans for coloring
        assert!(
            summary_line.has_spans(),
            "Edit summary should use spans for coloring"
        );

        // Find the +5 span and verify it's green (accent)
        let plus_span = summary_line.spans.iter().find(|(t, _)| t.contains("+5"));
        assert!(plus_span.is_some(), "Should have +5 span");
        if let Some((_, style)) = plus_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.accent),
                "+5 should be accent (green) color"
            );
        }

        // Find the -3 span and verify it's red (error)
        let minus_span = summary_line.spans.iter().find(|(t, _)| t.contains("-3"));
        assert!(minus_span.is_some(), "Should have -3 span");
        if let Some((_, style)) = minus_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.error),
                "-3 should be error (red) color"
            );
        }
    }

    /// Verifies deleted cards use error (red) color scheme.
    #[test]
    fn test_deleted_card_error_color() {
        let theme = Theme::default();

        let delete_row = AgentActivityRow::AgentDeleted {
            file_path: "old_file.rs".into(),
            lines_removed: 150,
        };

        let card = card_for(&delete_row, &theme, false);
        let card_lines = lines_of(&card);

        assert!(!card_lines.is_empty(), "Delete card should have content");

        let content_line = &card_lines[0];

        // Should use spans for coloring
        assert!(
            content_line.has_spans(),
            "Delete card should use spans for coloring"
        );

        // Verify file path is in error color
        let file_span = content_line.spans.iter().find(|(t, _)| t.contains("old_file.rs"));
        assert!(file_span.is_some(), "Should have file path span");
        if let Some((_, style)) = file_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.error),
                "File path should be error (red) color"
            );
        }

        // Verify line count is also in error color
        let count_span = content_line.spans.iter().find(|(t, _)| t.contains("-150"));
        assert!(count_span.is_some(), "Should have -150 span");
        if let Some((_, style)) = count_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.error),
                "-150 should be error (red) color"
            );
        }
    }

    /// Verifies thought cards parse markdown headers with proper styling.
    #[test]
    fn test_thought_card_markdown_headers() {
        let theme = Theme::default();

        let thought_row = AgentActivityRow::AgentThought {
            thought: "# Main Header\n## Sub Header\nRegular text".to_string(),
        };

        let card = card_for(&thought_row, &theme, false);
        let card_lines = lines_of(&card);

        // Find header lines (they should have primary color with bold)
        let header_lines: Vec<_> = card_lines
            .iter()
            .filter(|l| l.style.as_ref().map(|s| s.fg == Some(theme.primary)).unwrap_or(false))
            .collect();

        assert!(
            header_lines.len() >= 2,
            "Should have at least 2 header lines with primary color"
        );

        // Verify header content (should not include # prefixes)
        assert!(
            header_lines.iter().any(|l| l.text.contains("Main Header")),
            "Should contain 'Main Header'"
        );
        assert!(
            header_lines.iter().any(|l| l.text.contains("Sub Header")),
            "Should contain 'Sub Header'"
        );
    }
}
