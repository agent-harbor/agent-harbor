// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Renders draft task cards (Task Entry) using the floating button style shared
//! with the Agent Activity TUI.

use ratatui::{prelude::*, widgets::*};
use unicode_width::UnicodeWidthStr;

use ah_domain_types::AgentChoice;
use std::fmt::Write;

use super::Theme;
use super::ViewCache;
use super::colors::brighten_color;
use crate::view_model::task_entry::{
    CardFocusElement, MIN_TEXTAREA_VISIBLE_LINES, TASK_ENTRY_BOTTOM_STACK_HEIGHT,
    TASK_ENTRY_TOP_BORDER_HEIGHT, TaskEntryViewModel,
};

// ============================================================================
// CONTROL CONSTANTS
// ============================================================================

/// Controls whether non-selected buttons use bold text
const BOLD_UNSELECTED_BUTTONS: bool = false;

// ============================================================================
// LAYOUT CONSTANTS
// ============================================================================

/// Horizontal padding between the card content and the viewport edges.
const CARD_HORIZONTAL_PADDING: u16 = 0;
/// Minimum segment width for floating control boxes.
const MIN_SEGMENT_WIDTH: usize = 3;

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

fn draw_text(buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, text: &str, style: Style) -> u16 {
    // Use ratatui's buffer writer to correctly handle wide graphemes and reset
    // the hidden trailing cells for 2-column symbols (emoji, CJK).
    buf.set_stringn(x, y, text, usize::MAX, style).0
}

fn set_cell(buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, ch: char, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_char(ch);
        cell.set_style(style);
    }
}

fn fill_cells(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    count: u16,
    ch: char,
    style: Style,
) {
    for dx in 0..count {
        set_cell(buf, x.saturating_add(dx), y, ch, style);
    }
}

/// Geometry describing interactive regions inside a rendered draft card.
#[derive(Debug, Clone, Copy)]
pub struct DraftCardLayout {
    pub textarea: Rect,
    pub arena_mode_button: Rect,
    pub repository_button: Rect,
    pub branch_button: Rect,
    pub model_button: Rect,
    pub opponent_model_button: Rect,
    pub go_button: Rect,
    pub advanced_options_button: Rect,
}

#[derive(Debug, Clone, Copy)]
pub struct DraftCardVisibility {
    pub show_branch_selector: bool,
    pub show_advanced_options_button: bool,
}

#[derive(Debug, Default)]
struct DraftCardLeftScratch {
    repository_label: String,
    branch_label: String,
    models_label: String,
    primary_label: String,
    opponent_label: String,
}

#[derive(Debug, Default)]
struct DraftCardRightScratch {
    spinner_label: String,
}

#[derive(Debug, Default)]
pub struct DraftCardRenderScratch {
    left: DraftCardLeftScratch,
    right: DraftCardRightScratch,
}

#[derive(Debug, Clone, Copy)]
struct ControlSegment<'a> {
    content: &'a str,
    style: Style,
    width: usize,
}

impl<'a> ControlSegment<'a> {
    fn new(content: &'a str, style: Style) -> Self {
        let width = width_of(content).max(MIN_SEGMENT_WIDTH);
        Self {
            content,
            style,
            width,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SegmentList<'a, const N: usize> {
    segments: [Option<ControlSegment<'a>>; N],
    len: usize,
}

impl<'a, const N: usize> SegmentList<'a, N> {
    fn new() -> Self {
        Self {
            segments: [None; N],
            len: 0,
        }
    }

    fn push(&mut self, segment: ControlSegment<'a>) -> usize {
        debug_assert!(self.len < N);
        let idx = self.len;
        self.segments[idx] = Some(segment);
        self.len += 1;
        idx
    }

    fn len(&self) -> usize {
        self.len
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn get(&self, idx: usize) -> &ControlSegment<'a> {
        self.segments[idx].as_ref().expect("segment index must be valid")
    }

    fn iter(&self) -> impl Iterator<Item = &ControlSegment<'a>> {
        self.segments[..self.len]
            .iter()
            .map(|segment| segment.as_ref().expect("segment slot must be initialized"))
    }
}

impl<'a, const N: usize> std::ops::Index<usize> for SegmentList<'a, N> {
    type Output = ControlSegment<'a>;

    fn index(&self, index: usize) -> &Self::Output {
        self.get(index)
    }
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn control_box_width<const N: usize>(segments: &SegmentList<'_, N>) -> usize {
    if segments.is_empty() {
        return 0;
    }
    // ╭ ... ╮ (or ╰ ... ╯): 2 corners + (n-1) separators + sum(widths)
    2usize
        .saturating_add(segments.len().saturating_sub(1))
        .saturating_add(segments.iter().map(|seg| seg.width).sum::<usize>())
}

fn draw_control_box_top<const N: usize>(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    segments: &SegmentList<'_, N>,
    border_style: Style,
) {
    if segments.is_empty() {
        return;
    }

    let mut col = x;
    set_cell(buf, col, y, '╭', border_style);
    col = col.saturating_add(1);

    for (idx, seg) in segments.iter().enumerate() {
        if idx > 0 {
            set_cell(buf, col, y, '┬', border_style);
            col = col.saturating_add(1);
        }
        fill_cells(buf, col, y, seg.width as u16, '─', border_style);
        col = col.saturating_add(seg.width as u16);
    }

    set_cell(buf, col, y, '╮', border_style);
}

fn draw_control_box_mid<const N: usize>(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    segments: &SegmentList<'_, N>,
    border_style: Style,
) {
    if segments.is_empty() {
        return;
    }

    let mut col = x;
    set_cell(buf, col, y, '┤', border_style);
    col = col.saturating_add(1);

    for (idx, seg) in segments.iter().enumerate() {
        if idx > 0 {
            set_cell(buf, col, y, '│', border_style);
            col = col.saturating_add(1);
        }

        let content_width = width_of(seg.content);
        let total_pad = seg.width.saturating_sub(content_width);
        let pad_left = total_pad / 2;
        let pad_right = total_pad - pad_left;

        fill_cells(buf, col, y, pad_left as u16, ' ', seg.style);
        col = col.saturating_add(pad_left as u16);

        col = buf.set_stringn(col, y, seg.content, seg.width, seg.style).0;

        fill_cells(buf, col, y, pad_right as u16, ' ', seg.style);
        col = col.saturating_add(pad_right as u16);
    }

    set_cell(buf, col, y, '├', border_style);
}

fn draw_control_box_bottom<const N: usize>(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    segments: &SegmentList<'_, N>,
    border_style: Style,
) {
    if segments.is_empty() {
        return;
    }

    let mut col = x;
    set_cell(buf, col, y, '╰', border_style);
    col = col.saturating_add(1);

    for (idx, seg) in segments.iter().enumerate() {
        if idx > 0 {
            set_cell(buf, col, y, '┴', border_style);
            col = col.saturating_add(1);
        }
        fill_cells(buf, col, y, seg.width as u16, '─', border_style);
        col = col.saturating_add(seg.width as u16);
    }

    set_cell(buf, col, y, '╯', border_style);
}

fn push_agent_display_name(out: &mut String, agent: &AgentChoice) {
    if let Some(name) = agent.display_name.as_deref() {
        out.push_str(name);
    } else {
        // Match AgentChoice::display_name() without allocating an intermediate String.
        let _ = write!(out, "{:?} {}", agent.agent.software, agent.model);
    }
}

fn build_repository_segment_content(card: &TaskEntryViewModel, out: &mut String) {
    out.clear();
    out.push(' ');
    if card.repository_catalog_missing {
        out.push_str("[!] ");
    }
    if card.repository.is_empty() {
        out.push_str("📁 Repository");
    } else {
        let repo_name = std::path::Path::new(&card.repository)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(card.repository.as_str());
        out.push_str("📁 ");
        out.push_str(repo_name);
    }
    out.push(' ');
}

fn build_branch_segment_content(card: &TaskEntryViewModel, out: &mut String) {
    out.clear();
    out.push(' ');
    if card.branch.is_empty() {
        // Keep placeholder behavior from branch enhancements.
        out.push_str("* Branch");
    } else {
        out.push(card.branch_icon.as_char());
        out.push(' ');
        if card.branch_missing {
            out.push_str("[!] ");
        }
        out.push_str(card.branch.as_str());
        if card.working_tree_dirty {
            out.push_str(" *");
        }
        if let Some(ahead_behind) = card.branch_ahead_behind.as_deref() {
            if !ahead_behind.is_empty() {
                out.push(' ');
                out.push_str(ahead_behind);
            }
        }
    }
    out.push(' ');
}

fn build_models_segment_content(card: &TaskEntryViewModel, out: &mut String) {
    out.clear();
    out.push(' ');
    if card.selected_agents.is_empty() {
        out.push_str("🤖 AGENTS");
    } else {
        out.push_str("🤖 ");
        for (idx, agent) in card.selected_agents.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            push_agent_display_name(out, agent);
            if agent.count > 1 {
                out.push_str(" x");
                let _ = write!(out, "{}", agent.count);
            }
        }
    }
    out.push(' ');
}

fn build_primary_segment_content(card: &TaskEntryViewModel, out: &mut String) {
    out.clear();
    out.push(' ');
    if let Some(agent) = card.selected_agents.first() {
        out.push_str("🤖 ");
        push_agent_display_name(out, agent);
    } else {
        out.push_str("🤖 PRIMARY");
    }
    out.push(' ');
}

fn build_opponent_segment_content(card: &TaskEntryViewModel, out: &mut String) {
    out.clear();
    out.push(' ');
    if let Some(agent) = card.selected_agents.get(1).or(card.arena_opponent.as_ref()) {
        out.push_str("🆚 ");
        push_agent_display_name(out, agent);
    } else {
        out.push_str("🆚 OPPONENT");
    }
    out.push(' ');
}

fn build_left_segments<'a>(
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    show_branch_selector: bool,
    scratch: &'a mut DraftCardLeftScratch,
) -> (
    SegmentList<'a, 5>,
    usize,
    Option<usize>,
    Option<usize>,
    usize,
    Option<usize>,
) {
    let has_enumerators =
        card.repositories_enumerator.is_some() && card.branches_enumerator.is_some();

    let mut segments = SegmentList::<5>::new();
    let arena_idx = segments.len();
    let mut repo_idx = None;
    let mut branch_idx = None;
    let mut opponent_model_idx = None;

    let arena_style = {
        let base_color = if !card.arena_mode_available {
            theme.dim_text
        } else if card.arena_mode_enabled {
            theme.accent
        } else {
            theme.primary
        };

        if is_selected && matches!(card.focus_element, CardFocusElement::ArenaModeButton) {
            Style::default().fg(brighten_color(base_color)).add_modifier(Modifier::BOLD)
        } else {
            let mut style = Style::default().fg(base_color);
            if BOLD_UNSELECTED_BUTTONS {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        }
    };
    segments.push(ControlSegment::new(" ⚔ ARENA ", arena_style));

    if has_enumerators {
        build_repository_segment_content(card, &mut scratch.repository_label);
        let repo_style =
            if is_selected && matches!(card.focus_element, CardFocusElement::RepositorySelector) {
                // Use brightened version of primary color when selected
                Style::default().fg(brighten_color(theme.primary)).add_modifier(Modifier::BOLD)
            } else {
                // Non-selected state: optionally bold based on constant
                let mut style = Style::default().fg(theme.primary);
                if BOLD_UNSELECTED_BUTTONS {
                    style = style.add_modifier(Modifier::BOLD);
                }
                style
            };
        repo_idx = Some(segments.push(ControlSegment::new(
            scratch.repository_label.as_str(),
            repo_style,
        )));

        if show_branch_selector {
            build_branch_segment_content(card, &mut scratch.branch_label);
            let branch_style =
                if is_selected && matches!(card.focus_element, CardFocusElement::BranchSelector) {
                    // Use brightened version of primary color when selected
                    Style::default().fg(brighten_color(theme.primary)).add_modifier(Modifier::BOLD)
                } else {
                    // Non-selected state: optionally bold based on constant
                    let mut style = Style::default().fg(theme.primary);
                    if BOLD_UNSELECTED_BUTTONS {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    style
                };
            branch_idx = Some(segments.push(ControlSegment::new(
                scratch.branch_label.as_str(),
                branch_style,
            )));
        }
    }

    let model_idx = segments.len();
    if card.arena_mode_enabled {
        build_primary_segment_content(card, &mut scratch.primary_label);
        let primary_style =
            if is_selected && matches!(card.focus_element, CardFocusElement::ModelSelector) {
                Style::default().fg(brighten_color(theme.primary)).add_modifier(Modifier::BOLD)
            } else {
                let mut style = Style::default().fg(theme.primary);
                if BOLD_UNSELECTED_BUTTONS {
                    style = style.add_modifier(Modifier::BOLD);
                }
                style
            };
        segments.push(ControlSegment::new(
            scratch.primary_label.as_str(),
            primary_style,
        ));

        build_opponent_segment_content(card, &mut scratch.opponent_label);
        let opponent_style = if is_selected
            && matches!(
                card.focus_element,
                CardFocusElement::ArenaOpponentModelSelector
            ) {
            Style::default().fg(brighten_color(theme.primary)).add_modifier(Modifier::BOLD)
        } else {
            let mut style = Style::default().fg(theme.primary);
            if BOLD_UNSELECTED_BUTTONS {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        };
        opponent_model_idx = Some(segments.push(ControlSegment::new(
            scratch.opponent_label.as_str(),
            opponent_style,
        )));
    } else {
        build_models_segment_content(card, &mut scratch.models_label);
        let model_style =
            if is_selected && matches!(card.focus_element, CardFocusElement::ModelSelector) {
                Style::default().fg(brighten_color(theme.primary)).add_modifier(Modifier::BOLD)
            } else {
                let mut style = Style::default().fg(theme.primary);
                if BOLD_UNSELECTED_BUTTONS {
                    style = style.add_modifier(Modifier::BOLD);
                }
                style
            };
        segments.push(ControlSegment::new(
            scratch.models_label.as_str(),
            model_style,
        ));
    }

    (
        segments,
        arena_idx,
        repo_idx,
        branch_idx,
        model_idx,
        opponent_model_idx,
    )
}

/// Spinner frames for animated spinner indicator during submission.
/// These are Unicode characters that create a spinning animation when cycled.
const SPINNER_FRAMES: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Get the current spinner frame based on time.
/// Returns a single character that changes every 100ms to create animation effect.
fn get_spinner_frame() -> char {
    // Use current time to select a spinner frame
    // This creates a smooth animation at ~10 FPS
    let frame_index = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        / 100) as usize
        % SPINNER_FRAMES.len();
    SPINNER_FRAMES[frame_index]
}

fn build_right_segments<'a>(
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    _show_advanced_options_button: bool,
    scratch: &'a mut DraftCardRightScratch,
) -> SegmentList<'a, 2> {
    let mut segments = SegmentList::<2>::new();

    // Determine whether to show GO or STOP button based on agent processing state
    if card.is_agent_processing {
        // Agent is processing - show STOP button with error color
        let stop_style = if is_selected && matches!(card.focus_element, CardFocusElement::GoButton)
        {
            // Use brightened error color when selected (STOP is red/error colored)
            Style::default().fg(brighten_color(theme.error)).add_modifier(Modifier::BOLD)
        } else {
            // Non-selected state: use error color for STOP button
            let mut style = Style::default().fg(theme.error);
            if BOLD_UNSELECTED_BUTTONS {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        };
        // Use black square (■) as STOP indicator, matching the running tool card pattern
        segments.push(ControlSegment::new(" ■ STOP ", stop_style));
    } else if card.should_show_spinner() {
        // Submission in progress - show spinner with GO text (spinner replaces return symbol)
        let spinner_style =
            if is_selected && matches!(card.focus_element, CardFocusElement::GoButton) {
                Style::default().fg(brighten_color(theme.accent)).add_modifier(Modifier::BOLD)
            } else {
                let mut style = Style::default().fg(theme.accent);
                if BOLD_UNSELECTED_BUTTONS {
                    style = style.add_modifier(Modifier::BOLD);
                }
                style
            };
        let spinner_char = get_spinner_frame();
        scratch.spinner_label.clear();
        scratch.spinner_label.push(' ');
        scratch.spinner_label.push(spinner_char);
        scratch.spinner_label.push_str(" GO ");
        segments.push(ControlSegment::new(
            scratch.spinner_label.as_str(),
            spinner_style,
        ));
    } else {
        // Normal state - show GO button with accent color
        let go_style = if is_selected && matches!(card.focus_element, CardFocusElement::GoButton) {
            // Use brightened version of accent color when selected (no underline)
            Style::default().fg(brighten_color(theme.accent)).add_modifier(Modifier::BOLD)
        } else {
            // Non-selected state: optionally bold based on constant
            let mut style = Style::default().fg(theme.accent);
            if BOLD_UNSELECTED_BUTTONS {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        };
        segments.push(ControlSegment::new(" ⏎ GO ", go_style));
    }

    // OPTIONS button (always shown)
    let options_style =
        if is_selected && matches!(card.focus_element, CardFocusElement::AdvancedOptionsButton) {
            // Use brightened version of primary color when selected
            Style::default().fg(brighten_color(theme.primary)).add_modifier(Modifier::BOLD)
        } else {
            // Non-selected state: optionally bold based on constant
            let mut style = Style::default().fg(theme.primary);
            if BOLD_UNSELECTED_BUTTONS {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        };
    segments.push(ControlSegment::new(" ≡ OPTIONS ", options_style));

    segments
}

/// Render a draft card using the shared floating-box treatment.
pub fn render_draft_card(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
) -> DraftCardLayout {
    render_draft_card_with_visibility(frame, area, card, theme, is_selected, true, true)
}

/// Render a draft card with optional visibility for branch/options controls.
pub fn render_draft_card_with_visibility(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    show_branch_selector: bool,
    show_advanced_options_button: bool,
) -> DraftCardLayout {
    let visibility = DraftCardVisibility {
        show_branch_selector,
        show_advanced_options_button,
    };
    let mut scratch = DraftCardRenderScratch::default();
    render_draft_card_with_visibility_impl(
        frame,
        area,
        card,
        theme,
        is_selected,
        visibility,
        &mut scratch,
    )
}

/// Render a draft card with reusable scratch buffers from `ViewCache`.
pub fn render_draft_card_with_visibility_cached(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    visibility: DraftCardVisibility,
    cache: &mut ViewCache,
) -> DraftCardLayout {
    render_draft_card_with_visibility_impl(
        frame,
        area,
        card,
        theme,
        is_selected,
        visibility,
        cache.draft_card_scratch_mut(),
    )
}

fn render_draft_card_with_visibility_impl(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    visibility: DraftCardVisibility,
    scratch: &mut DraftCardRenderScratch,
) -> DraftCardLayout {
    let min_height = TASK_ENTRY_TOP_BORDER_HEIGHT
        + TASK_ENTRY_BOTTOM_STACK_HEIGHT
        + MIN_TEXTAREA_VISIBLE_LINES as u16;
    if area.height < min_height {
        return DraftCardLayout {
            textarea: area,
            arena_mode_button: Rect::default(),
            repository_button: Rect::default(),
            branch_button: Rect::default(),
            model_button: Rect::default(),
            opponent_model_button: Rect::default(),
            go_button: Rect::default(),
            advanced_options_button: Rect::default(),
        };
    }

    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

    let border_color = if is_selected {
        theme.primary
    } else {
        theme.dim_border
    };
    let border_style = Style::default().fg(border_color);
    let pad_style = Style::default().bg(theme.bg);

    let w = area.width as usize;
    let pad_left = CARD_HORIZONTAL_PADDING as usize;
    let pad_right = CARD_HORIZONTAL_PADDING as usize;

    // Render top border with integrated title box in single pass (three lines)
    // This follows the pattern from agent_session_view.rs to avoid overwrites
    let top_y = area.y;
    let main_y = area.y + 1;
    let bottom_y = area.y + 2;
    let border_fg = border_color;

    let mut x = area.x + pad_left as u16;

    // 1) Leading corner fragment
    // Top: "  "
    // Mid: "╭─"
    // Bot: "│ "
    {
        let buf = frame.buffer_mut();
        draw_text(buf, x, top_y, "  ", border_style);
        draw_text(buf, x, main_y, "╭─", border_style);
        draw_text(buf, x, bottom_y, "│ ", border_style);
    }
    x = x.saturating_add(2);

    // 2) Title box ("New Task")
    let title_label = "New Task";
    let title_width = super::title_box::render_title_box_three_lines(
        frame,
        x,
        top_y,
        title_label,
        border_fg,
        theme.text,
    );
    x += title_width;

    // 3) Rest of top border to the right edge
    let remaining = w.saturating_sub((x - area.x) as usize).saturating_sub(pad_right + 1);
    {
        let buf = frame.buffer_mut();
        fill_cells(buf, x, top_y, remaining as u16, ' ', border_style);
        fill_cells(buf, x, main_y, remaining as u16, '─', border_style);
        fill_cells(buf, x, bottom_y, remaining as u16, ' ', border_style);
    }
    x = x.saturating_add(remaining as u16);

    // 4) Closing corner
    // Top: " "
    // Mid: "╮"
    // Bot: "│"
    {
        let buf = frame.buffer_mut();
        draw_text(buf, x, top_y, " ", border_style);
        draw_text(buf, x, main_y, "╮", border_style);
        draw_text(buf, x, bottom_y, "│", border_style);
    }

    // Body area (textarea)
    let body_height = area
        .height
        .saturating_sub(TASK_ENTRY_TOP_BORDER_HEIGHT + TASK_ENTRY_BOTTOM_STACK_HEIGHT);
    let body_area = Rect {
        x: area.x + pad_left as u16,
        y: area.y + TASK_ENTRY_TOP_BORDER_HEIGHT,
        width: area.width.saturating_sub((pad_left + pad_right) as u16),
        height: body_height,
    };

    frame.render_widget(
        Block::default()
            .borders(Borders::LEFT | Borders::RIGHT)
            .border_style(border_style)
            .style(Style::default().bg(theme.bg)),
        body_area,
    );

    let content_area = Rect {
        x: body_area.x + 2, // border + inner padding
        y: body_area.y,
        width: body_area.width.saturating_sub(4),
        height: body_area.height,
    };
    if card.description.is_empty() && !card.description.placeholder_text().is_empty() {
        // Avoid per-frame `tui_textarea` allocations when the draft is empty.
        // This preserves the visible placeholder text (including the leading cursor-space) but
        // skips Paragraph/Text/Span construction in the widget render path.
        if content_area.width > 0 && content_area.height > 0 {
            let style =
                card.description.placeholder_style().unwrap_or_else(|| card.description.style());
            let y = content_area.y;
            let right = content_area.x.saturating_add(content_area.width);
            let buf = frame.buffer_mut();
            let mut x = content_area.x;

            let mut write = |text: &str| {
                if x >= right {
                    return;
                }
                let avail = right.saturating_sub(x) as usize;
                x = buf.set_stringn(x, y, text, avail, style).0;
            };

            // Mirror tui-textarea's placeholder_widget(): leading cursor-space + placeholder text.
            write(" ");
            write(card.description.placeholder_text());
        }
    } else {
        frame.render_widget(&card.description, content_area);
    }

    // Floating control boxes
    let (left_scratch, right_scratch) = (&mut scratch.left, &mut scratch.right);
    let (left_segments, arena_idx, repo_idx, branch_idx, model_idx, opponent_model_idx) =
        build_left_segments(
            card,
            theme,
            is_selected,
            visibility.show_branch_selector,
            left_scratch,
        );

    let right_segments = build_right_segments(
        card,
        theme,
        is_selected,
        visibility.show_advanced_options_button,
        right_scratch,
    );

    let inner_w = w.saturating_sub(pad_left + pad_right + 2); // inside borders
    let left_box_width = control_box_width(&left_segments);
    let right_box_width = control_box_width(&right_segments);
    let spacer_len = inner_w.saturating_sub(left_box_width + right_box_width + 2);

    let bottom_area = Rect {
        x: area.x,
        y: area.y + TASK_ENTRY_TOP_BORDER_HEIGHT + body_height,
        width: area.width,
        height: TASK_ENTRY_BOTTOM_STACK_HEIGHT,
    };
    {
        let buf = frame.buffer_mut();

        let base_x = area.x + pad_left as u16;
        let left_box_x = base_x.saturating_add(2);
        let right_box_x = left_box_x
            .saturating_add(left_box_width as u16)
            .saturating_add(spacer_len as u16);

        let line0_y = bottom_area.y;
        let line1_y = bottom_area.y.saturating_add(1);
        let line2_y = bottom_area.y.saturating_add(2);

        // Line 0: top caps of buttons (inside body): "│ " + left_box.top + spacer + right_box.top + " │"
        if pad_left > 0 {
            fill_cells(buf, area.x, line0_y, pad_left as u16, ' ', pad_style);
        }
        draw_text(buf, base_x, line0_y, "│ ", border_style);
        draw_control_box_top(buf, left_box_x, line0_y, &left_segments, border_style);
        fill_cells(
            buf,
            left_box_x.saturating_add(left_box_width as u16),
            line0_y,
            spacer_len as u16,
            ' ',
            pad_style,
        );
        draw_control_box_top(buf, right_box_x, line0_y, &right_segments, border_style);
        draw_text(
            buf,
            right_box_x.saturating_add(right_box_width as u16),
            line0_y,
            " │",
            border_style,
        );
        if pad_right > 0 {
            fill_cells(
                buf,
                area.x + area.width.saturating_sub(pad_right as u16),
                line0_y,
                pad_right as u16,
                ' ',
                pad_style,
            );
        }

        // Line 1: border with buttons: "╰─" + left_box.mid + "─"*spacer + right_box.mid + "─╯"
        if pad_left > 0 {
            fill_cells(buf, area.x, line1_y, pad_left as u16, ' ', pad_style);
        }
        draw_text(buf, base_x, line1_y, "╰─", border_style);
        draw_control_box_mid(buf, left_box_x, line1_y, &left_segments, border_style);
        fill_cells(
            buf,
            left_box_x.saturating_add(left_box_width as u16),
            line1_y,
            spacer_len as u16,
            '─',
            border_style,
        );
        draw_control_box_mid(buf, right_box_x, line1_y, &right_segments, border_style);
        draw_text(
            buf,
            right_box_x.saturating_add(right_box_width as u16),
            line1_y,
            "─╯",
            border_style,
        );
        if pad_right > 0 {
            fill_cells(
                buf,
                area.x + area.width.saturating_sub(pad_right as u16),
                line1_y,
                pad_right as u16,
                ' ',
                pad_style,
            );
        }

        // Line 2: bottom caps (outside): "  " + left_box.bottom + spacer + right_box.bottom + "  "
        if pad_left > 0 {
            fill_cells(buf, area.x, line2_y, pad_left as u16, ' ', pad_style);
        }
        fill_cells(buf, base_x, line2_y, 2, ' ', pad_style);
        draw_control_box_bottom(buf, left_box_x, line2_y, &left_segments, border_style);
        fill_cells(
            buf,
            left_box_x.saturating_add(left_box_width as u16),
            line2_y,
            spacer_len as u16,
            ' ',
            pad_style,
        );
        draw_control_box_bottom(buf, right_box_x, line2_y, &right_segments, border_style);
        fill_cells(
            buf,
            right_box_x.saturating_add(right_box_width as u16),
            line2_y,
            2,
            ' ',
            pad_style,
        );
        if pad_right > 0 {
            fill_cells(
                buf,
                area.x + area.width.saturating_sub(pad_right as u16),
                line2_y,
                pad_right as u16,
                ' ',
                pad_style,
            );
        }
    }

    // Hit-test rectangles (middle line of the stack)
    let buttons_y = bottom_area.y + 1;
    let left_box_start_x = area.x + pad_left as u16 + 2; // after "╰─"

    let (arena_offset, repo_offset, branch_offset, model_offset, opponent_offset) = {
        let mut cursor = 1u16; // after the leading "┤"
        let mut arena_offset = cursor;
        let mut repo_offset = None;
        let mut branch_offset = None;
        let mut model_offset = cursor;
        let mut opponent_offset = None;

        for (idx, seg) in left_segments.iter().enumerate() {
            if idx > 0 {
                cursor = cursor.saturating_add(1);
            }

            if idx == arena_idx {
                arena_offset = cursor;
            }
            if repo_idx == Some(idx) {
                repo_offset = Some(cursor);
            }
            if branch_idx == Some(idx) {
                branch_offset = Some(cursor);
            }
            if idx == model_idx {
                model_offset = cursor;
            }
            if opponent_model_idx == Some(idx) {
                opponent_offset = Some(cursor);
            }

            cursor = cursor.saturating_add(seg.width as u16);
        }

        (
            arena_offset,
            repo_offset,
            branch_offset,
            model_offset,
            opponent_offset,
        )
    };

    let arena_mode_button = Rect {
        x: left_box_start_x + arena_offset,
        y: buttons_y,
        width: left_segments[arena_idx].width as u16,
        height: 1,
    };

    let repository_button = repo_idx
        .zip(repo_offset)
        .map(|(idx, offset)| Rect {
            x: left_box_start_x + offset,
            y: buttons_y,
            width: left_segments[idx].width as u16,
            height: 1,
        })
        .unwrap_or_default();

    let branch_button = branch_idx
        .zip(branch_offset)
        .map(|(idx, offset)| Rect {
            x: left_box_start_x + offset,
            y: buttons_y,
            width: left_segments[idx].width as u16,
            height: 1,
        })
        .unwrap_or_default();

    let model_button = Rect {
        x: left_box_start_x + model_offset,
        y: buttons_y,
        width: left_segments[model_idx].width as u16,
        height: 1,
    };

    let opponent_model_button = opponent_model_idx
        .zip(opponent_offset)
        .map(|(idx, offset)| Rect {
            x: left_box_start_x + offset,
            y: buttons_y,
            width: left_segments[idx].width as u16,
            height: 1,
        })
        .unwrap_or_default();

    let right_box_start_x = left_box_start_x + left_box_width as u16 + spacer_len as u16;

    let (go_offset, options_offset) = {
        let mut cursor = 1u16; // after the leading "┤"
        let mut go_offset = cursor;
        let mut options_offset = None;

        for (idx, seg) in right_segments.iter().enumerate() {
            if idx > 0 {
                cursor = cursor.saturating_add(1);
            }

            if idx == 0 {
                go_offset = cursor;
            }
            if idx == 1 {
                options_offset = Some(cursor);
            }

            cursor = cursor.saturating_add(seg.width as u16);
        }

        (go_offset, options_offset)
    };

    let go_button = Rect {
        x: right_box_start_x + go_offset,
        y: buttons_y,
        width: right_segments[0].width as u16,
        height: 1,
    };

    let advanced_options_button = options_offset
        .filter(|_| right_segments.len() > 1)
        .map(|offset| Rect {
            x: right_box_start_x + offset,
            y: buttons_y,
            width: right_segments[1].width as u16,
            height: 1,
        })
        .unwrap_or_default();

    DraftCardLayout {
        textarea: content_area,
        arena_mode_button,
        repository_button,
        branch_button,
        model_button,
        opponent_model_button,
        go_button,
        advanced_options_button,
    }
}
