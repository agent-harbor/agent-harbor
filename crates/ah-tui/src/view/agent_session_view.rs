// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Activity TUI view (mock mode).

use crate::view::Theme;
use crate::view::card_rendering::{
    format_deleted_card_content, format_diff_lines, format_edited_card_summary,
    format_plan_card_content, format_read_card_content, markdown_to_content_lines, parse_markdown,
};
use crate::view::draft_card::{self, DraftCardLayout};
use crate::view::hit_test::HitTestRegistry;
use crate::view::title_box::TitleBox;
use crate::view_model::agent_session_model::{
    AgentSessionMouseAction, AgentSessionViewModel, ControlFocus, FocusArea, OutputModalKind,
};
use crate::view_model::task_execution::{AgentActivityRow, PipelineMeta, PipelineStatus};
use ah_domain_types::task::ToolStatus;
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const CARD_HEADER_HEIGHT: u16 = 3;
const CARD_BOTTOM_HEIGHT: u16 = 1;
const CARD_HORIZONTAL_PADDING: u16 = 1;
const CONTENT_MARGIN_X: u16 = 1; // leave a single column gutter; combined with spine = ~2-space mockup padding
const MIN_SEGMENT_WIDTH: usize = 3;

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

// Direct drawing utilities
fn draw_char_at(frame: &mut Frame, x: u16, y: u16, ch: char, color: Color) {
    if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
        cell.set_char(ch);
        cell.set_fg(color);
    }
}

fn draw_string_at(frame: &mut Frame, x: u16, y: u16, s: &str, color: Color) {
    let mut col = x;
    for ch in s.chars() {
        if let Some(cell) = frame.buffer_mut().cell_mut((col, y)) {
            cell.set_char(ch);
            cell.set_fg(color);
        }
        col += UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
    }
}

// ControlBox Component - Segmented control area
#[derive(Debug, Clone)]
pub struct ControlSegment {
    pub content: String,
    pub style: Style,
    pub width: usize,
}

impl From<&str> for ControlSegment {
    fn from(s: &str) -> Self {
        ControlSegment {
            content: s.to_string(),
            style: Style::default(),
            width: UnicodeWidthStr::width(s),
        }
    }
}

impl From<String> for ControlSegment {
    fn from(s: String) -> Self {
        ControlSegment {
            width: UnicodeWidthStr::width(s.as_str()),
            content: s,
            style: Style::default(),
        }
    }
}

impl ControlSegment {
    pub fn new(content: impl Into<String>, style: Style) -> Self {
        let content = content.into();
        let width = UnicodeWidthStr::width(content.as_str()).max(MIN_SEGMENT_WIDTH);
        Self {
            content,
            width,
            style,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ControlBox {
    pub segments: Vec<ControlSegment>,
    pub focused_segment: Option<ControlFocus>,
}

impl Measureable for ControlBox {
    fn measure(&self, _available_width: u16) -> Size {
        let mut width = 1; // Leading ┤
        for (i, segment) in self.segments.iter().enumerate() {
            if i > 0 {
                width += 1; // │ separator
            }
            let segment_width = segment.width + 2; // space S space
            width += segment_width as u16;
        }
        width += 1; // Trailing ├
        Size { width, height: 1 }
    }
}

impl Renderable for ControlBox {
    fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        // This default implementation is kept for safety but Card::render now handles it directly
        // to ensure proper integration with the card border.
        let mut x = area.x;
        draw_char_at(frame, x, area.y, '├', theme.border);
        x += 1;

        for (i, segment) in self.segments.iter().enumerate() {
            if i > 0 {
                draw_char_at(frame, x, area.y, '│', theme.border);
                x += 1;
            }

            let style = if Some(ControlFocus::from_index(i)) == self.focused_segment {
                Style::default().fg(theme.primary)
            } else {
                segment.style
            };

            let color = style.fg.unwrap_or(theme.muted);

            draw_string_at(frame, x, area.y, &format!(" {} ", segment.content), color);
            x += segment.width as u16 + 2;
        }

        draw_char_at(frame, x, area.y, '├', theme.border);
    }
}

// ContentArea Component - Multi-line content with borders
//
// ContentLine supports two modes:
// 1. Single-style mode: entire line has one optional style (default behavior)
// 2. Multi-span mode: line contains multiple styled segments for complex formatting
//    (e.g., diff summary with "+N" in green and "-N" in red)
//
// Stderr indicator:
// When `is_stderr` is true, a red gutter indicator is rendered on the left side
// of the line using `theme.gutter_stderr_bg` and `theme.gutter_stderr_fg`.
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

impl Renderable for ContentArea {
    fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        for (i, line) in self.lines.iter().enumerate() {
            let y = area.y + i as u16;
            if y >= area.y + area.height {
                break;
            }

            // Left border - render the same for both stderr and non-stderr lines
            // The "! " prefix for stderr is included in the content for proper alignment
            // Note: is_stderr can be used for future styling (e.g., different text color)
            draw_char_at(frame, area.x, y, '│', theme.border);
            draw_char_at(frame, area.x + 1, y, ' ', theme.bg);

            // Content
            let content_x = area.x + 2;
            let max_content_width = area.width.saturating_sub(4); // borders and padding

            // Render content differently based on whether we have spans or plain text.
            // All paths use unicode display width to correctly handle CJK double-width
            // characters and emoji. Byte-index slicing is avoided to prevent panics on
            // multi-byte UTF-8 boundaries.
            let content_len = if line.has_spans() {
                // Multi-span mode: render each span with its own style
                let mut x_offset: u16 = 0;
                for (span_text, span_style) in &line.spans {
                    let style =
                        span_style.unwrap_or_else(|| Style::default().fg(theme.text).bg(theme.bg));
                    for ch in span_text.chars() {
                        let ch_width =
                            unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
                        if x_offset + ch_width > max_content_width {
                            break;
                        }
                        if let Some(cell) = frame.buffer_mut().cell_mut((content_x + x_offset, y)) {
                            cell.set_char(ch);
                            cell.set_style(style);
                        }
                        x_offset += ch_width;
                    }
                }
                x_offset as usize
            } else {
                // Single-style mode: render plain text with optional style.
                // Truncate by display width to avoid slicing inside multi-byte chars.
                let max_w = max_content_width as usize;
                let kept = plain_line_kept_chars(&line.text, max_w);
                let truncated: String = if kept < line.text.chars().count() {
                    let mut result: String = line.text.chars().take(kept).collect();
                    result.push_str("...");
                    result
                } else {
                    line.text.clone()
                };

                let line_style =
                    line.style.unwrap_or_else(|| Style::default().fg(theme.text).bg(theme.bg));
                let mut x_offset: u16 = 0;
                for ch in truncated.chars() {
                    let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
                    if x_offset + ch_width > max_content_width {
                        break;
                    }
                    if let Some(cell) = frame.buffer_mut().cell_mut((content_x + x_offset, y)) {
                        cell.set_char(ch);
                        cell.set_style(line_style);
                    }
                    x_offset += ch_width;
                }
                x_offset as usize
            };

            // Fill remaining space
            let remaining = max_content_width.saturating_sub(content_len as u16);
            for j in 0..remaining {
                draw_char_at(frame, content_x + content_len as u16 + j, y, ' ', theme.bg);
            }

            // Right border
            draw_char_at(frame, area.x + area.width - 2, y, ' ', theme.bg);
            draw_char_at(frame, area.x + area.width - 1, y, '│', theme.border);
        }
    }
}

/// How many leading characters of a plain content line `text` a content row
/// of `max_w` cells shows as they are: all of them when the text fits, and
/// otherwise those that fit before the `...` that replaces the rest.
fn plain_line_kept_chars(text: &str, max_w: usize) -> usize {
    if UnicodeWidthStr::width(text) <= max_w {
        return text.chars().count();
    }
    let target = max_w.saturating_sub(3);
    let mut width = 0usize;
    let mut kept = 0usize;
    for ch in text.chars() {
        let ch_w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_w > target {
            break;
        }
        width += ch_w;
        kept += 1;
    }
    kept
}

/// For each content line of the card [`format_activity_row`] draws for `row`,
/// the line of the event's text it shows, if it shows one: a thought card's
/// lines are the lines of its text (each drawn as parsed markdown, one
/// content line per text line, a code fence's opening line drawn as a header
/// that shows no text and its closing line drawn as nothing), and a tool
/// card's second line is the output line it shows. The annotation stage's
/// marks on those lines are placed on the card
/// ([`crate::view_model::event_text_marks::place_marks`]).
pub(crate) fn card_event_lines(row: &AgentActivityRow) -> Vec<Option<String>> {
    use crate::view::card_rendering::MarkdownLine;
    match row {
        AgentActivityRow::AgentThought { thought } => {
            let parsed = parse_markdown(thought);
            let mut out = Vec::new();
            // `parse_markdown` yields one entry per text line (`str::lines`).
            for (parsed, text) in parsed.iter().zip(thought.lines()) {
                match parsed {
                    MarkdownLine::CodeBlockEnd => {}
                    MarkdownLine::CodeBlockStart { .. } => out.push(None),
                    _ => out.push(Some(text.to_string())),
                }
            }
            if out.is_empty() {
                // The card then shows the text as one plain line.
                out.push(Some(thought.clone()));
            }
            out
        }
        AgentActivityRow::ToolUse { last_line, .. } => vec![None, last_line.clone()],
        _ => Vec::new(),
    }
}

/// The text a content line draws.
fn content_line_text(line: &ContentLine) -> String {
    if line.has_spans() {
        line.spans.iter().map(|(text, _)| text.as_str()).collect()
    } else {
        line.text.clone()
    }
}

/// Underline the annotation stage's file marks on the content lines of the
/// card of row `index`, drawn in `area`, and register a hit zone for each
/// (`AgentSessionMouseAction::OpenEventMark`), so a click opens the marked
/// file as a click on a file mark in the native view does
/// (`specs/Clickable-Identifiers.md` § "Client rendering and hit-testing").
/// The marks are the stage's; this places them and recognizes nothing.
fn draw_card_event_marks(
    frame: &mut Frame,
    area: Rect,
    index: usize,
    row: &AgentActivityRow,
    displayed: &[String],
    vm: &AgentSessionViewModel,
    hits: Option<&mut HitTestRegistry<AgentSessionMouseAction>>,
) {
    if !vm.click_to_open_enabled() || vm.event_marks().is_empty() {
        return;
    }
    let mut hits = hits;
    // The geometry of `Card::render` and `ContentArea::render`.
    let content_x = area.x + CARD_HORIZONTAL_PADDING + 2;
    let content_y = area.y + CARD_HEADER_HEIGHT;
    let content_rows = area
        .height
        .saturating_sub(CARD_HEADER_HEIGHT.saturating_add(CARD_BOTTOM_HEIGHT));
    let max_w = area.width.saturating_sub(2 * CARD_HORIZONTAL_PADDING).saturating_sub(4) as usize;
    for (line_index, source) in card_event_lines(row).iter().enumerate() {
        let (Some(source), Some(text)) = (source, displayed.get(line_index)) else {
            continue;
        };
        if line_index as u16 >= content_rows {
            break;
        }
        let marks = vm.event_marks().marks_on_line(source);
        if marks.is_empty() {
            continue;
        }
        let y = content_y + line_index as u16;
        let shown = plain_line_kept_chars(text, max_w);
        let widths: Vec<u16> =
            text.chars().map(|c| UnicodeWidthChar::width(c).unwrap_or(0) as u16).collect();
        let cell_of = |chars: usize| -> u16 { widths[..chars].iter().sum() };
        for placed in crate::view_model::event_text_marks::place_marks(source, text, shown, marks) {
            if !marks[placed.mark].is_file() {
                continue;
            }
            let x = content_x + cell_of(placed.start);
            let x_end = content_x + cell_of(placed.end);
            if x_end <= x {
                continue;
            }
            for cx in x..x_end {
                if let Some(cell) = frame.buffer_mut().cell_mut((cx, y)) {
                    cell.set_style(cell.style().add_modifier(Modifier::UNDERLINED));
                }
            }
            if let Some(hits) = hits.as_deref_mut() {
                hits.register(
                    Rect {
                        x,
                        y,
                        width: x_end - x,
                        height: 1,
                    },
                    AgentSessionMouseAction::OpenEventMark {
                        card: index,
                        line: line_index as u16,
                        mark: placed.mark as u16,
                    },
                );
            }
        }
    }
}

// Card Container - Orchestrates the layout of nested components
#[derive(Debug, Clone)]
pub struct Card {
    pub title_box: Option<TitleBox<'static>>,
    pub control_box: ControlBox,
    pub content_area: ContentArea,
}

impl Measureable for Card {
    fn measure(&self, available_width: u16) -> Size {
        let inner_width = available_width.saturating_sub(2 * CARD_HORIZONTAL_PADDING + 4); // borders

        // Measure components
        let title_size = self.title_box.as_ref().map_or(
            Size {
                width: 0,
                height: 0,
            },
            |tb| Size {
                width: (7 + UnicodeWidthStr::width(tb.label.as_ref())) as u16,
                height: 3,
            },
        );
        let control_size = self.control_box.measure(inner_width);
        let content_size = self
            .content_area
            .measure(inner_width.saturating_sub(title_size.width + control_size.width));

        // Total width is determined by the components
        let total_width = CARD_HORIZONTAL_PADDING * 2
            + 4u16
            + title_size.width
            + control_size.width
            + content_size.width;
        let total_height = CARD_HEADER_HEIGHT + content_size.height + CARD_BOTTOM_HEIGHT;

        Size {
            width: total_width,
            height: total_height,
        }
    }
}

impl Renderable for Card {
    fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let w = area.width as usize;
        let pad_left = CARD_HORIZONTAL_PADDING as usize;
        let pad_right = CARD_HORIZONTAL_PADDING as usize;

        // Paint the full card area with the surface background so borders don't inherit the terminal bg.
        let buf = frame.buffer_mut();
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_bg(theme.bg);
                }
            }
        }

        let border_color = theme.border;
        let top_y = area.y;
        let main_y = area.y + 1;
        let bottom_y = area.y + 2;

        let mut x = area.x + pad_left as u16;

        // 1) Render the rounded corner fragment
        // Top: "  "
        // Mid: "╭─"
        // Bot: "│ "
        draw_string_at(frame, x, top_y, "  ", border_color);
        draw_string_at(frame, x, main_y, "╭─", border_color);
        draw_string_at(frame, x, bottom_y, "│ ", border_color);
        x += 2;

        // 2) & 3) Render title box (if present)
        if let Some(ref title_box) = &self.title_box {
            let label_len = width_of(&title_box.label);
            let box_width = label_len + 5; // "┤ " + label + " ├─"

            // Top: ╭─────╮
            draw_string_at(frame, x, top_y, "╭", border_color);
            draw_string_at(
                frame,
                x + 1,
                top_y,
                &"─".repeat(label_len + 2),
                border_color,
            );
            draw_string_at(
                frame,
                x + 1 + (label_len + 2) as u16,
                top_y,
                "╮",
                border_color,
            );

            // Mid: ┤ LABEL ├─
            draw_string_at(frame, x, main_y, "┤ ", border_color);
            draw_string_at(frame, x + 2, main_y, &title_box.label, theme.text);
            draw_string_at(frame, x + 2 + label_len as u16, main_y, " ├─", border_color);

            // Bot: ╰─────╯
            draw_string_at(frame, x, bottom_y, "╰", border_color);
            draw_string_at(
                frame,
                x + 1,
                bottom_y,
                &"─".repeat(label_len + 2),
                border_color,
            );
            draw_string_at(
                frame,
                x + 1 + (label_len + 2) as u16,
                bottom_y,
                "╯",
                border_color,
            );

            x += box_width as u16;
        }

        // 4) Render connecting border to control box
        // Calculate available width for the dash
        let control_width = self.control_box.measure(area.width).width as usize;
        // Total used so far: x - area.x
        // Total needed at end: control_width + 2 (for "─╮") + pad_right
        // Available for dash: w - (x - area.x) - (control_width + 2) - pad_right
        let current_offset = (x - area.x) as usize;
        let dash_len = w
            .saturating_sub(current_offset)
            .saturating_sub(control_width)
            .saturating_sub(2) // "─╮"
            .saturating_sub(pad_right);

        // Top: " " * dash_len
        draw_string_at(frame, x, top_y, &" ".repeat(dash_len), border_color);
        // Mid: "─" * dash_len
        draw_string_at(frame, x, main_y, &"─".repeat(dash_len), border_color);
        // Bot: " " * dash_len
        draw_string_at(frame, x, bottom_y, &" ".repeat(dash_len), border_color);

        x += dash_len as u16;

        // 5) Render the control box and its segments
        // Start: Top "╭", Mid "┤", Bot "╰"
        draw_string_at(frame, x, top_y, "╭", border_color);
        draw_string_at(frame, x, main_y, "┤", border_color);
        draw_string_at(frame, x, bottom_y, "╰", border_color);
        x += 1;

        // Detect if the first segment is a stop button (content is "■")
        let has_stop_button =
            self.control_box.segments.first().map(|s| s.content == "■").unwrap_or(false);

        for (i, segment) in self.control_box.segments.iter().enumerate() {
            if i > 0 {
                // Separator: Top "┬", Mid "│", Bot "┴"
                draw_string_at(frame, x, top_y, "┬", border_color);
                draw_string_at(frame, x, main_y, "│", border_color);
                draw_string_at(frame, x, bottom_y, "┴", border_color);
                x += 1;
            }

            let seg_width = segment.width;

            // Determine if this segment is focused
            // When stop button is present: 0=Stop, 1=Copy, 2=Expand
            // When stop button is absent:  0=Copy, 1=Expand
            let segment_focus = if has_stop_button {
                match i {
                    0 => Some(ControlFocus::Stop),
                    1 => Some(ControlFocus::Copy),
                    2 => Some(ControlFocus::Expand),
                    _ => None,
                }
            } else {
                match i {
                    0 => Some(ControlFocus::Copy),
                    1 => Some(ControlFocus::Expand),
                    _ => None,
                }
            };

            // Determine color: use error for focused stop button, primary for other focused segments
            let color = if segment_focus == self.control_box.focused_segment {
                if segment_focus == Some(ControlFocus::Stop) {
                    theme.error // Use bright error color for focused stop button
                } else {
                    theme.primary
                }
            } else {
                segment.style.fg.unwrap_or(theme.muted)
            };

            // Content block: Top "──...", Mid " S ", Bot "──..."
            // We pad with 1 space on each side: " S "
            let block_width = seg_width + 2;

            draw_string_at(frame, x, top_y, &"─".repeat(block_width), border_color);

            draw_string_at(frame, x, main_y, " ", border_color);
            draw_string_at(frame, x + 1, main_y, &segment.content, color);
            draw_string_at(frame, x + 1 + seg_width as u16, main_y, " ", border_color);

            draw_string_at(frame, x, bottom_y, &"─".repeat(block_width), border_color);

            x += block_width as u16;
        }

        // End: Top "╮", Mid "├", Bot "╯"
        draw_string_at(frame, x, top_y, "╮", border_color);
        draw_string_at(frame, x, main_y, "├", border_color);
        draw_string_at(frame, x, bottom_y, "╯", border_color);
        x += 1;

        // 6) Render the short border and the rounded corner
        // Top: " "
        // Mid: "─╮"
        // Bot: " │"
        draw_string_at(frame, x, top_y, " ", border_color);
        draw_string_at(frame, x, main_y, "─╮", border_color);
        draw_string_at(frame, x, bottom_y, " │", border_color);
        // x += 2; // Done with header

        // Render content area
        let content_y = area.y + CARD_HEADER_HEIGHT;
        let content_height = area
            .height
            .saturating_sub(CARD_HEADER_HEIGHT.saturating_add(CARD_BOTTOM_HEIGHT));
        if content_height > 0 {
            let content_area_rect = Rect {
                x: area.x + pad_left as u16,
                y: content_y,
                width: (w - pad_left - pad_right) as u16,
                height: content_height,
            };
            self.content_area.render(frame, content_area_rect, theme);
        }

        // Bottom border
        let footer_y = area.y + area.height - 1;
        draw_string_at(frame, area.x + pad_left as u16, footer_y, "╰", border_color);
        let inner_width = w.saturating_sub(pad_left + pad_right + 2);
        draw_string_at(
            frame,
            area.x + pad_left as u16 + 1,
            footer_y,
            &"─".repeat(inner_width),
            border_color,
        );
        draw_string_at(
            frame,
            area.x + (w - pad_right - 1) as u16,
            footer_y,
            "╯",
            border_color,
        );
    }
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

/// Control-box time shown for a card whose row carries no event time
/// (AFID-AREQ7: a value the view cannot know is shown as unknown, never as a
/// plausible clock reading).
const UNKNOWN_TIME: &str = "--:--";

/// A collapsed group's card: `READ 4 FILES` and its subjects, or a turn's
/// summary (`WORKED`, `read 6 files · ran 4 commands`), in the patterns of
/// AFP-AREQ5 (the state in the colour, the expand hint on the card).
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
    let mut first = ContentLine::plain(String::new());
    first.spans = vec![
        ("\u{25cf} ".to_string(), Some(Style::default().fg(state))),
        (group.detail.clone(), Some(Style::default().fg(theme.text))),
    ];
    let hint = if group.failed > 0 && !group.summary {
        format!("{} failed \u{b7} Enter expands", group.failed)
    } else {
        format!("{} rows \u{b7} Enter expands", group.members.len())
    };
    let lines = vec![
        first,
        ContentLine::styled(hint, Style::default().fg(theme.muted)),
    ];
    Card {
        title_box: Some(TitleBox {
            label: group.title.to_uppercase().into(),
        }),
        control_box: ControlBox {
            segments: vec!["\u{25b8}".into()],
            focused_segment: None,
        },
        content_area: ContentArea { lines },
    }
}

fn format_activity_row(
    row: &AgentActivityRow,
    theme: &Theme,
    _dimmed: bool,
    render_now: Option<std::time::Instant>,
) -> Card {
    match row {
        AgentActivityRow::AgentThought { thought } => {
            // Parse markdown content for thought cards
            // This handles headers, bullet points, and code blocks
            let parsed = parse_markdown(thought);
            let content_lines = markdown_to_content_lines(&parsed, theme);

            Card {
                title_box: Some(TitleBox {
                    label: "THOUGHT".into(),
                }),
                control_box: ControlBox {
                    segments: vec!["❐".into(), "▼".into(), UNKNOWN_TIME.into()],
                    focused_segment: None,
                },
                content_area: ContentArea {
                    lines: if content_lines.is_empty() {
                        vec![ContentLine::plain(thought.clone())]
                    } else {
                        content_lines
                    },
                },
            }
        }
        AgentActivityRow::AgentEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
        } => {
            // Use the specialized card_rendering function for the summary
            // This creates colored diff summary: "file.rs +5 -3"
            // where +5 is green (accent) and -3 is red (error)
            let summary_line =
                format_edited_card_summary(file_path, *lines_added, *lines_removed, theme);
            let mut content_lines = vec![summary_line];

            // Format diff content with proper colors if available
            if let Some(desc) = description {
                let diff_lines = format_diff_lines(desc, theme);
                content_lines.extend(diff_lines);
            }

            Card {
                title_box: Some(TitleBox {
                    label: "EDITED".into(),
                }),
                control_box: ControlBox {
                    segments: vec!["❐".into(), "▼".into(), UNKNOWN_TIME.into()],
                    focused_segment: None,
                },
                content_area: ContentArea {
                    lines: content_lines,
                },
            }
        }
        AgentActivityRow::AgentRead { file_path, range } => {
            // Use the specialized card_rendering function for read cards
            // This formats as: "file.rs (lines 40-50)" with proper styling
            let content_lines = format_read_card_content(file_path, range.as_deref(), theme);

            Card {
                title_box: Some(TitleBox {
                    label: "READ".into(),
                }),
                control_box: ControlBox {
                    segments: vec!["❐".into(), "▼".into(), UNKNOWN_TIME.into()],
                    focused_segment: None,
                },
                content_area: ContentArea {
                    lines: content_lines,
                },
            }
        }
        AgentActivityRow::AgentDeleted {
            file_path,
            lines_removed,
        } => {
            // Use the specialized card_rendering function for deleted cards
            // This displays the file path and line count in error (red) color
            let content_line = format_deleted_card_content(file_path, *lines_removed, theme);

            Card {
                title_box: Some(TitleBox {
                    label: "DELETED".into(),
                }),
                control_box: ControlBox {
                    segments: vec!["❐".into(), "▼".into(), UNKNOWN_TIME.into()],
                    focused_segment: None,
                },
                content_area: ContentArea {
                    lines: vec![content_line],
                },
            }
        }
        AgentActivityRow::UserInput {
            author,
            content,
            input_type,
            confirmed,
            timestamp: _timestamp,
        } => {
            // Generate the title based on author and input type:
            // - Current user (author == "you"/"YOU"): "YOU WROTE" or "YOU SAID"
            // - Collaborative user: "JOHN WROTE" or "JOHN SAID"
            let verb = input_type.verb();
            let label = if author.eq_ignore_ascii_case("you") {
                format!("YOU {}", verb)
            } else {
                format!("{} {}", author.to_ascii_uppercase(), verb)
            };

            let segments: Vec<ControlSegment> = vec!["❐".into(), "▼".into(), UNKNOWN_TIME.into()];

            // Place spinner inside the card body (lower-right) instead of control box.
            // For unconfirmed input, show a spinner indicator to reflect optimistic UI state.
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

            Card {
                title_box: Some(TitleBox {
                    label: label.into(),
                }),
                control_box: ControlBox {
                    segments,
                    focused_segment: None,
                },
                content_area: ContentArea {
                    // Split on newlines so each line maps to its own terminal row.
                    lines: display_content.split('\n').map(ContentLine::plain).collect(),
                },
            }
        }
        AgentActivityRow::ToolUse {
            tool_name,
            command,
            tool_execution_id: _,
            last_line,
            completed,
            status,
            pipeline,
            start_time,
            end_time,
        } => {
            let command_name = tool_name.split_whitespace().next().unwrap_or(tool_name);
            // The `$ …` line shows the actual command the tool ran when we have
            // it (e.g. a shell command from the tool_use args); otherwise it
            // falls back to the tool name. The title box keeps the tool-name
            // label ("RAN Bash") so the card type stays identifiable.
            let display_command = command.as_deref().unwrap_or(tool_name);
            let title_label = if *completed {
                format!("RAN {}", command_name)
            } else {
                format!("RUNNING {}", command_name)
            };

            // Build control segments with optional stop button for running commands.
            // Stop button uses dim-error color when idle, error color when focused/hover.
            // The stop button is rendered as "■" (filled square) per the PRD spec.
            let mut segments: Vec<ControlSegment> = Vec::new();
            if !*completed {
                // Add stop button for running commands (index 0)
                segments.push(ControlSegment::new(
                    "■",
                    Style::default().fg(theme.dim_error),
                ));
            }

            // Compute elapsed time display:
            // - For running commands: show live "MM:SS" elapsed since start
            // - For completed commands: show frozen duration from start to end
            let elapsed_display = if let Some(end) = end_time {
                // Completed: show the frozen duration
                crate::view_model::task_execution::format_elapsed_time(*end - *start_time)
            } else {
                // Running: compute live elapsed time
                crate::view_model::task_execution::format_elapsed_time(
                    render_now.unwrap_or_else(std::time::Instant::now) - *start_time,
                )
            };

            // Standard control segments: Copy, Expand, Timestamp
            segments.push("❐".into());
            segments.push("▼".into());
            segments.push(elapsed_display.into());

            // Build content lines with pipeline-aware coloring
            let mut content_lines: Vec<ContentLine> = Vec::new();

            // Format the command line with per-segment coloring when pipeline metadata is available
            // This applies semantic colors: green for success, red for failure, gray for skipped
            if pipeline.is_some() || *completed {
                // Compute output size from pipeline segments if available
                let total_size: Option<String> = pipeline.as_ref().map(|p| {
                    let total_bytes: u64 = p.segments.iter().map(|s| s.output_bytes).sum();
                    crate::view_model::task_execution::format_bytes(total_bytes)
                });

                let formatted_line = format_command_line(
                    display_command, // Don't include "$ " prefix - it's added separately below
                    theme,
                    Some(*status),
                    total_size.as_deref(),
                    false, // not dimmed
                    pipeline.as_ref(),
                );
                // Prepend the "$ " prompt with muted styling, then add the colored command
                let mut spans = vec![("$ ".to_string(), Some(Style::default().fg(theme.muted)))];
                let mut formatted_content = line_to_content_line(formatted_line);
                spans.append(&mut formatted_content.spans);
                content_lines.push(ContentLine::with_spans(spans));
            } else {
                // Fallback to plain text for incomplete commands without pipeline metadata
                content_lines.push(ContentLine::plain(format!("$ {}", display_command)));
            }

            if let Some(line) = last_line {
                // Detect stderr lines (prefixed with "! " from CommandChunk processing)
                // The "! " prefix is kept in the content for proper alignment with other lines
                if line.starts_with("! ") {
                    // Mark as stderr for potential styling purposes (e.g., different text color)
                    content_lines.push(ContentLine::stderr(line.clone()));
                } else {
                    content_lines.push(ContentLine::plain(line.clone()));
                }
            }

            Card {
                title_box: Some(TitleBox {
                    label: title_label.into(),
                }),
                control_box: ControlBox {
                    segments,
                    focused_segment: None,
                },
                content_area: ContentArea {
                    lines: content_lines,
                },
            }
        }
        AgentActivityRow::Plan {
            entries,
            is_update,
            timestamp: _,
        } => {
            // Determine the title based on whether this is an update
            let title_label = if *is_update {
                "PLAN UPDATE".to_string()
            } else {
                "PLAN".to_string()
            };

            // Format the plan entries using the card_rendering function
            let content_lines = format_plan_card_content(entries, *is_update, theme);

            Card {
                title_box: Some(TitleBox {
                    label: title_label.into(),
                }),
                control_box: ControlBox {
                    segments: vec!["❐".into(), "▼".into(), UNKNOWN_TIME.into()],
                    focused_segment: None,
                },
                content_area: ContentArea {
                    lines: if content_lines.is_empty() {
                        vec![ContentLine::plain("No plan items".to_string())]
                    } else {
                        content_lines
                    },
                },
            }
        }
        AgentActivityRow::AgentQuestion(q) => format_agent_question_card(q, theme),
    }
}

/// Build the inline **AGENT QUESTION** card (Agent-Question-Automation M7).
///
/// The prompt is shown first, then a per-kind affordance:
/// - `single_choice` / `multi_choice`: a numbered, selectable option list with
///   a `>` cursor on the highlighted row and `[x]`/`( )` markers for multi;
/// - `free_form`: a free-text input line with the typed buffer and a caret;
/// - `confirmation`: a `[y] Yes  [n] No` prompt.
///
/// Once answered in place, the card renders the resolved answer instead of the
/// input affordance. The blocked accent (warning-colored border) is applied by
/// [`render_card`] for unanswered questions.
fn format_agent_question_card(
    q: &crate::view_model::task_execution::AgentQuestionRow,
    theme: &Theme,
) -> Card {
    use ah_rest_api_contract::types::SessionAgentQuestionKind as Kind;

    let mut lines: Vec<ContentLine> = Vec::new();
    for prompt_line in q.prompt.split('\n') {
        lines.push(ContentLine::styled(
            prompt_line.to_string(),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(ContentLine::plain(String::new()));

    if let Some(answer) = &q.answer {
        // Answered in place: show the resolved answer (rendered like a
        // "YOU RESPONDED" resolution) instead of the input affordance.
        lines.push(ContentLine::with_spans(vec![
            (
                "✓ You answered: ".to_string(),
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
                    "[y] Yes    [n] No".to_string(),
                    Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
                ));
            }
        }
    }

    Card {
        title_box: Some(TitleBox {
            label: "AGENT QUESTION".into(),
        }),
        control_box: ControlBox {
            segments: vec!["❐".into(), "▼".into(), UNKNOWN_TIME.into()],
            focused_segment: None,
        },
        content_area: ContentArea { lines },
    }
}

fn card_height(data: &Card) -> u16 {
    data.measure(u16::MAX).height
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

#[allow(clippy::too_many_arguments)]
fn render_card(
    frame: &mut Frame,
    area: Rect,
    data: Card,
    theme: &Theme,
    hero: bool,
    dimmed: bool,
    selected: bool,
    control_focus: Option<ControlFocus>,
    hits: Option<&mut HitTestRegistry<AgentSessionMouseAction>>,
    index: Option<usize>,
    is_search_match: bool,
    is_current_search_match: bool,
    blocked: bool,
) {
    // Update the card's control focus
    let mut card = data;
    card.control_box.focused_segment = control_focus;

    // Create themed version for rendering
    let mut render_theme = theme.clone();

    // Determine border color with search highlighting priority:
    // 1. Current search match gets brightest highlight
    // 2. Other search matches get regular highlight
    // 3. Blocked (unanswered AGENT QUESTION) gets the warning accent — the
    //    agent is STOPPED waiting for this answer (Agent-Question-Automation M7)
    // 4. Hero card gets accent color
    // 5. Selected card gets focused border
    // 6. Dimmed cards get dim border
    // 7. Normal cards get regular border
    render_theme.border = if is_current_search_match {
        theme.search_current_match_bg // Use the highlight color for border
    } else if is_search_match {
        theme.search_match_bg // Use the search match color for border
    } else if blocked {
        theme.warning
    } else if hero {
        theme.accent
    } else if selected {
        theme.border_focused
    } else if dimmed {
        theme.dim_border
    } else {
        theme.border
    };
    render_theme.surface = theme.surface;
    render_theme.text = if dimmed { theme.dim_text } else { theme.text };

    // Render the card component
    card.render(frame, area, &render_theme);

    // Register hit zones for interactive control segments
    if let (Some(hits), Some(index)) = (hits, index) {
        let control_width = card.control_box.measure(area.width).width as usize;
        let control_start_x = area.x + (area.width as usize - control_width) as u16;

        // Detect if the first segment is a stop button (running commands have "■" as first segment)
        let has_stop_button =
            card.control_box.segments.first().map(|s| s.content == "■").unwrap_or(false);

        let mut seg_x = control_start_x + 1; // Skip the opening ┤
        for (i, segment) in card.control_box.segments.iter().enumerate() {
            if i > 0 {
                seg_x += 1; // Skip the │ separator
            }

            let segment_width = (segment.width + 2) as u16;
            let hit_area = Rect {
                x: seg_x,
                y: area.y + 1, // Main line
                width: segment_width,
                height: 1,
            };

            // Map segment index to action, accounting for optional stop button
            // When stop button is present: 0=Stop, 1=Copy, 2=Expand, 3=Timestamp
            // When stop button is absent:  0=Copy, 1=Expand, 2=Timestamp
            let action = if has_stop_button {
                match i {
                    0 => AgentSessionMouseAction::Stop(index),
                    1 => AgentSessionMouseAction::Copy(index),
                    2 => AgentSessionMouseAction::Expand(index),
                    _ => continue, // Skip timestamp segment
                }
            } else {
                match i {
                    0 => AgentSessionMouseAction::Copy(index),
                    1 => AgentSessionMouseAction::Expand(index),
                    _ => continue, // Skip timestamp segment
                }
            };

            hits.register(hit_area, action);
            seg_x += segment_width;
        }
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
        " (no matches)".to_string()
    } else {
        String::new()
    };

    // Help text aligned to the right
    // Using key binding hints per PRD: "Next • Prev • Select • Cancel"
    let help_text = "/ Next  ?  Prev  Enter Select  Esc Cancel";

    let search_display = format!("{}{}", search_input, match_display);
    let left_width = width_of(&search_display);
    let help_width = width_of(help_text);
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
    let mut lines: Vec<Line<'_>> = vec![heading(" Context".to_string())];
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
    lines.push(heading(format!(" Context Files ({})", files.len())));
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
    let groups: &[(&str, &[&str])] = &[
        ("Agent Instructions", &agents_md),
        ("Referenced Guides", &guides),
        ("Requested Files", &requested),
    ];
    for (label, paths) in groups {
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
    let hero_height = hero_row
        .map(|row| card_height(&format_activity_row(row, theme, false, render_now)))
        .unwrap_or(6);

    let header_height = 2u16;
    let footer_height = 1u16;
    let min_timeline = CARD_HEADER_HEIGHT + CARD_BOTTOM_HEIGHT + 1;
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
        Span::styled(
            "Agent Activity",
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
    .style(Style::default().bg(theme.bg));
    frame.render_widget(header, layout[0]);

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

    // The scroll's window of the shown rows. The hero card is drawn in its
    // own area below the timeline.
    let window = vm.timeline_window();
    let shown_until_end: Vec<usize> = window.display[..window.end]
        .iter()
        .copied()
        .filter(|idx| *idx != hero_idx)
        .collect();

    // Bottom-anchored layout: new cards appear at the bottom (just above hero/task entry),
    // pushing older cards up. We render from bottom to top, starting at the
    // window's last card and continuing past the window's first one while
    // there is room, so the screen is full wherever the window is.
    //
    // First pass: calculate heights and determine which cards fit
    type FittedCard = (usize, Card, u16, bool, bool);
    let mut card_data: Vec<FittedCard> = Vec::new();
    let mut total_height: u16 = 0;
    let fit_card = |idx: usize, card_data: &mut Vec<FittedCard>, total_height: &mut u16| -> bool {
        let row = &vm.activity()[idx];
        let dimmed = vm.is_event_dimmed(idx);
        // An unanswered blocking AGENT QUESTION gets the blocked accent.
        let blocked = matches!(
            row,
            AgentActivityRow::AgentQuestion(q) if q.is_unanswered()
        );
        // A collapsed run (AFP-AREQ3) or turn (level 0) is one card.
        let data = match vm.collapsed_group_at(idx) {
            Some(group) => format_group_card(&group, theme),
            None => format_activity_row(row, theme, dimmed, render_now),
        };
        let height = card_height(&data);
        // Check if this card fits (including 1px gap)
        let needed = if card_data.is_empty() {
            height
        } else {
            height + 1
        };
        if *total_height + needed > tl_center.height {
            return false;
        }
        *total_height += needed;
        card_data.push((idx, data, height, dimmed, blocked));
        true
    };
    for idx in shown_until_end.iter().rev() {
        if !fit_card(*idx, &mut card_data, &mut total_height) {
            break;
        }
    }
    // Reverse to get chronological order (oldest first) for rendering top-to-bottom
    card_data.reverse();
    // A window scrolled to the top shows the first card: when the cards
    // ending at the window's end do not all fit (they are taller than the
    // ones the window was sized by), lay the screen out from the first card
    // down instead, or the first cards could not be scrolled to.
    let first_shown = window.display.iter().copied().find(|idx| *idx != hero_idx);
    if !vm.auto_follow()
        && window.start == 0
        && first_shown.is_some()
        && card_data.first().map(|card| card.0) != first_shown
    {
        card_data.clear();
        total_height = 0;
        let shown: Vec<usize> =
            window.display.iter().copied().filter(|idx| *idx != hero_idx).collect();
        for idx in shown {
            if !fit_card(idx, &mut card_data, &mut total_height) {
                break;
            }
        }
    }
    // Room left once the cards up to the window's end are all drawn (the
    // window is shorter than the screen: it was sized by an earlier render
    // at another size, or by taller cards) is filled with the cards after
    // it, so the screen never shows empty space while cards are left out.
    if let Some(last) = card_data.last().map(|card| card.0) {
        let after: Vec<usize> = window
            .display
            .iter()
            .copied()
            .filter(|idx| *idx != hero_idx)
            .skip_while(|idx| *idx != last)
            .skip(1)
            .collect();
        for idx in after {
            if !fit_card(idx, &mut card_data, &mut total_height) {
                break;
            }
        }
    }
    // The scroll counts its window in the cards that fit (see
    // `AgentSessionViewModel::window_len`).
    vm.record_fitted_cards(card_data.len());

    // Second pass: render cards from top of available space, but positioned so that
    // the last card is at the bottom of tl_center (anchored to hero card area)
    let start_y = tl_center.y + tl_center.height.saturating_sub(total_height);
    let mut y = start_y;
    let mut card_positions: Vec<(usize, Rect)> = Vec::new();
    for (idx, data, height, dimmed, blocked) in card_data {
        let card_area = Rect {
            x: tl_center.x,
            y,
            width: tl_center.width,
            height,
        };
        let displayed: Vec<String> =
            data.content_area.lines.iter().map(content_line_text).collect();
        render_card(
            frame,
            card_area,
            data,
            theme,
            false,
            dimmed,
            vm.selected() == Some(idx),
            if vm.selected() == Some(idx) {
                match vm.focus() {
                    FocusArea::Control(ControlFocus::Copy) => Some(ControlFocus::Copy),
                    FocusArea::Control(ControlFocus::Expand) => Some(ControlFocus::Expand),
                    FocusArea::Control(ControlFocus::Stop) => Some(ControlFocus::Stop),
                    _ => None,
                }
            } else {
                None
            },
            hits.as_deref_mut(),
            Some(idx),
            vm.is_search_match(idx),
            vm.is_current_search_match(idx),
            blocked,
        );
        draw_card_event_marks(
            frame,
            card_area,
            idx,
            &vm.activity()[idx],
            &displayed,
            vm,
            hits.as_deref_mut(),
        );
        card_positions.push((idx, card_area));
        y = y.saturating_add(height + 1);
    }

    // Hero card pinned above instructions
    if let Some(hero) = hero_row {
        let hero_blocked = matches!(
            hero,
            AgentActivityRow::AgentQuestion(q) if q.is_unanswered()
        );
        let data = format_activity_row(hero, theme, false, render_now);
        let displayed: Vec<String> =
            data.content_area.lines.iter().map(content_line_text).collect();
        let [hero_left, hero_center_raw, hero_right] = split_with_spines(layout[2]);
        render_spine(frame, hero_left, theme);
        render_spine(frame, hero_right, theme);
        let hero_center = Rect {
            x: hero_center_raw.x.saturating_add(1),
            y: hero_center_raw.y,
            width: hero_center_raw.width.saturating_sub(2),
            height: hero_center_raw.height,
        };
        render_card(
            frame,
            hero_center,
            data,
            theme,
            true,
            false,
            vm.selected() == Some(hero_idx),
            if vm.selected() == Some(hero_idx) {
                match vm.focus() {
                    FocusArea::Control(ControlFocus::Copy) => Some(ControlFocus::Copy),
                    FocusArea::Control(ControlFocus::Expand) => Some(ControlFocus::Expand),
                    FocusArea::Control(ControlFocus::Stop) => Some(ControlFocus::Stop),
                    _ => None,
                }
            } else {
                None
            },
            hits.as_deref_mut(),
            Some(hero_idx),
            vm.is_search_match(hero_idx),
            vm.is_current_search_match(hero_idx),
            hero_blocked,
        );
        draw_card_event_marks(
            frame,
            hero_center,
            hero_idx,
            hero,
            &displayed,
            vm,
            hits.as_deref_mut(),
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
            "Click here to fork",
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
            Some(StatusWidget::halts(&indicators, theme)),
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
        let layout = vm.status_template().layout();
        let row = StatusRow::from_template(DEFAULT_STATUS_ROW_INSET, &template, available)
            .with_drop_order(layout.drop_order().as_deref())
            .with_tiers(layout.tiers.as_ref());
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
            OutputModalKind::Text => "OUTPUT",
            OutputModalKind::Stderr => "STDERR",
            OutputModalKind::Binary => "BINARY",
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

    /// Each content line of a thought card is paired with the text line it
    /// draws: one per text line, a code fence's opening line drawn as a
    /// header that shows no text, its closing line drawn as nothing.
    #[test]
    fn card_event_lines_pair_each_content_line_with_its_text_line() {
        let thought = "# Where\n- see src/a.rs\n```rust\nlet x = 1;\n```\nend src/b.rs";
        let row = AgentActivityRow::AgentThought {
            thought: thought.to_string(),
        };
        let lines = card_event_lines(&row);
        let card = format_activity_row(&row, &Theme::default(), false, None);
        assert_eq!(lines.len(), card.content_area.lines.len());
        assert_eq!(
            lines,
            vec![
                Some("# Where".to_string()),
                Some("- see src/a.rs".to_string()),
                None,
                Some("let x = 1;".to_string()),
                Some("end src/b.rs".to_string()),
            ]
        );
        let displayed: Vec<String> =
            card.content_area.lines.iter().map(content_line_text).collect();
        // The drawn text keeps each line's end, which the marks are placed by.
        for (source, shown) in lines.iter().zip(&displayed) {
            if let Some(source) = source {
                let kept = source.trim_start_matches(['#', '-', ' ']);
                assert!(shown.ends_with(kept), "{shown:?} ends with {kept:?}");
            }
        }
    }
    use crate::view_model::task_execution::{InputType, PipelineSegment};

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
            let card = format_activity_row(row, &theme, false, None);
            let segments: Vec<&str> =
                card.control_box.segments.iter().map(|s| s.content.as_str()).collect();
            assert!(
                !segments.contains(&"14:22"),
                "{row:?} shows the fixed clock 14:22: {segments:?}"
            );
            assert!(
                segments.contains(&UNKNOWN_TIME),
                "{row:?} must mark its time as unknown: {segments:?}"
            );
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
        let card = format_activity_row(
            &AgentActivityRow::AgentRead {
                file_path: "src/lib.rs".into(),
                range: Some("10-20".into()),
            },
            &theme,
            false,
            None,
        );

        // With the new card_rendering integration, we now have a single line
        // with spans: "file.rs (lines 10-20)"
        assert!(
            !card.content_area.lines.is_empty(),
            "Should have at least one content line"
        );

        let first_line = &card.content_area.lines[0];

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
        let card = format_activity_row(
            &AgentActivityRow::AgentThought {
                thought: "DimMe".into(),
            },
            &theme,
            true, // dimmed flag
            None,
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
                    card.clone(),
                    &theme,
                    false,
                    true,
                    false,
                    None,
                    None,
                    Some(0),
                    false, // is_search_match
                    false, // is_current_search_match
                    false, // blocked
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

        let card = format_activity_row(&row, &theme, false, None);

        // The first content line should be a command line with colored spans
        let first_line = &card.content_area.lines[0];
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

        let card = format_activity_row(&row, &theme, false, None);
        let first_line = &card.content_area.lines[0];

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

        let card = format_activity_row(&row, &theme, false, None);
        let first_line = &card.content_area.lines[0];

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

        let card = format_activity_row(&row, &theme, false, None);
        let first_line = &card.content_area.lines[0];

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

        let running_card = format_activity_row(&running_row, &theme, false, None);

        // Verify title says "RUNNING" not "RAN"
        if let Some(ref title_box) = running_card.title_box {
            assert!(
                title_box.label.contains("RUNNING"),
                "Running command should have 'RUNNING' in title, got: {}",
                title_box.label
            );
        }

        // Verify stop button is present (first segment is "■")
        assert!(
            !running_card.control_box.segments.is_empty(),
            "Control box should have segments"
        );
        assert_eq!(
            running_card.control_box.segments[0].content, "■",
            "First segment should be stop button '■' for running command"
        );

        // Verify stop button uses dim_error color when not focused
        assert_eq!(
            running_card.control_box.segments[0].style.fg,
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

        let completed_card = format_activity_row(&completed_row, &theme, false, None);

        // Verify title says "RAN" not "RUNNING"
        if let Some(ref title_box) = completed_card.title_box {
            assert!(
                title_box.label.contains("RAN"),
                "Completed command should have 'RAN' in title, got: {}",
                title_box.label
            );
            assert!(
                !title_box.label.contains("RUNNING"),
                "Completed command should NOT have 'RUNNING' in title"
            );
        }

        // Verify first segment is NOT a stop button (should be copy button "❐")
        assert!(
            !completed_card.control_box.segments.is_empty(),
            "Control box should have segments"
        );
        assert_ne!(
            completed_card.control_box.segments[0].content, "■",
            "First segment should NOT be stop button for completed command"
        );
        assert_eq!(
            completed_card.control_box.segments[0].content, "❐",
            "First segment should be copy button for completed command"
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

        let card = format_activity_row(&row, &theme, false, None);

        // Collect the full rendered text of the command (`$ …`) line, joining
        // both plain text and per-token spans.
        let command_line = &card.content_area.lines[0];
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
        let title = card.title_box.as_ref().expect("RAN card has a title box");
        assert!(
            title.label.contains("RAN"),
            "completed tool card title should say RAN, got: {}",
            title.label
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
        let fallback_card = format_activity_row(&fallback_row, &theme, false, None);
        let fb_line = &fallback_card.content_area.lines[0];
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

        let card = format_activity_row(&thought_row, &theme, false, None);

        // Verify that bullet points are converted to "• "
        let bullet_lines: Vec<_> =
            card.content_area.lines.iter().filter(|l| l.text.contains("• ")).collect();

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

        let card = format_activity_row(&thought_row, &theme, false, None);

        // Find the code block header line (should have spans with language and copy button)
        let header_line = card.content_area.lines.iter().find(|l| {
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

        let card = format_activity_row(&read_row, &theme, false, None);

        assert!(
            !card.content_area.lines.is_empty(),
            "Read card should have content"
        );

        let first_line = &card.content_area.lines[0];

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

        let card = format_activity_row(&edit_row, &theme, false, None);

        assert!(
            !card.content_area.lines.is_empty(),
            "Edit card should have content"
        );

        let summary_line = &card.content_area.lines[0];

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

        let card = format_activity_row(&delete_row, &theme, false, None);

        assert!(
            !card.content_area.lines.is_empty(),
            "Delete card should have content"
        );

        let content_line = &card.content_area.lines[0];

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

        let card = format_activity_row(&thought_row, &theme, false, None);

        // Find header lines (they should have primary color with bold)
        let header_lines: Vec<_> = card
            .content_area
            .lines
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
