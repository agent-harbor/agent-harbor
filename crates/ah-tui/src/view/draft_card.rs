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

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DraftCardVisibility {
    pub show_branch_selector: bool,
    pub show_advanced_options_button: bool,
}

impl DraftCardVisibility {
    pub const ALL: Self = Self {
        show_branch_selector: true,
        show_advanced_options_button: true,
    };
}

fn control_box_width_from_widths(segments: &[usize]) -> usize {
    if segments.is_empty() {
        return 0;
    }
    // ╭ ... ╮ (or ╰ ... ╯): 2 corners + (n-1) separators + sum(widths)
    2usize
        .saturating_add(segments.len().saturating_sub(1))
        .saturating_add(segments.iter().copied().sum::<usize>())
}

fn draw_control_box_top_from_widths(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    segments: &[usize],
    border_style: Style,
) {
    if segments.is_empty() {
        return;
    }

    let mut col = x;
    set_cell(buf, col, y, '╭', border_style);
    col = col.saturating_add(1);

    for (idx, seg_width) in segments.iter().enumerate() {
        if idx > 0 {
            set_cell(buf, col, y, '┬', border_style);
            col = col.saturating_add(1);
        }
        fill_cells(buf, col, y, *seg_width as u16, '─', border_style);
        col = col.saturating_add(*seg_width as u16);
    }

    set_cell(buf, col, y, '╮', border_style);
}

fn draw_control_box_mid_from_widths(
    buf: &mut ratatui::buffer::Buffer,
    pos: (u16, u16),
    segments: &[usize],
    segment_styles: &[Style],
    border_style: Style,
    scratch: &mut String,
    mut write_segment_content: impl FnMut(usize, &mut String),
) {
    if segments.is_empty() || segments.len() != segment_styles.len() {
        return;
    }

    let (x, y) = pos;
    let mut col = x;
    set_cell(buf, col, y, '┤', border_style);
    col = col.saturating_add(1);

    for (idx, seg_width) in segments.iter().enumerate() {
        if idx > 0 {
            set_cell(buf, col, y, '│', border_style);
            col = col.saturating_add(1);
        }

        scratch.clear();
        write_segment_content(idx, scratch);

        let style = segment_styles[idx];
        let content_width = width_of(scratch.as_str());
        let total_pad = seg_width.saturating_sub(content_width);
        let pad_left = total_pad / 2;
        let pad_right = total_pad - pad_left;

        fill_cells(buf, col, y, pad_left as u16, ' ', style);
        col = col.saturating_add(pad_left as u16);

        col = buf.set_stringn(col, y, scratch.as_str(), *seg_width, style).0;

        fill_cells(buf, col, y, pad_right as u16, ' ', style);
        col = col.saturating_add(pad_right as u16);
    }

    set_cell(buf, col, y, '├', border_style);
}

fn draw_control_box_bottom_from_widths(
    buf: &mut ratatui::buffer::Buffer,
    x: u16,
    y: u16,
    segments: &[usize],
    border_style: Style,
) {
    if segments.is_empty() {
        return;
    }

    let mut col = x;
    set_cell(buf, col, y, '╰', border_style);
    col = col.saturating_add(1);

    for (idx, seg_width) in segments.iter().enumerate() {
        if idx > 0 {
            set_cell(buf, col, y, '┴', border_style);
            col = col.saturating_add(1);
        }
        fill_cells(buf, col, y, *seg_width as u16, '─', border_style);
        col = col.saturating_add(*seg_width as u16);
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

fn write_repository_segment_content(out: &mut String, card: &TaskEntryViewModel) {
    out.push(' ');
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

fn write_branch_segment_content(out: &mut String, card: &TaskEntryViewModel) {
    out.push(' ');
    if card.branch.is_empty() {
        out.push_str("🌿 Branch");
    } else {
        out.push_str("🌿 ");
        out.push_str(card.branch.as_str());
    }
    out.push(' ');
}

fn write_models_segment_content(out: &mut String, card: &TaskEntryViewModel) {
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

fn write_primary_segment_content(out: &mut String, card: &TaskEntryViewModel) {
    out.push(' ');
    if let Some(agent) = card.selected_agents.first() {
        out.push_str("🤖 ");
        push_agent_display_name(out, agent);
    } else {
        out.push_str("🤖 PRIMARY");
    }
    out.push(' ');
}

fn write_opponent_segment_content(out: &mut String, card: &TaskEntryViewModel) {
    out.push(' ');
    if let Some(agent) = card.selected_agents.get(1).or(card.arena_opponent.as_ref()) {
        out.push_str("🆚 ");
        push_agent_display_name(out, agent);
    } else {
        out.push_str("🆚 OPPONENT");
    }
    out.push(' ');
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftSegmentKind {
    Arena,
    Repository,
    Branch,
    Models,
    Primary,
    Opponent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightSegmentKind {
    Go,
    Options,
}

/// Render a draft card using the shared floating-box treatment.
pub fn render_draft_card(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    cache: &mut ViewCache,
) -> DraftCardLayout {
    render_draft_card_with_visibility(
        frame,
        area,
        card,
        theme,
        is_selected,
        DraftCardVisibility::ALL,
        cache,
    )
}

/// Render a draft card with optional visibility for branch/options controls.
pub fn render_draft_card_with_visibility(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    visibility: DraftCardVisibility,
    cache: &mut ViewCache,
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

    // Floating control boxes.
    //
    // This section is intentionally allocation-free in steady state:
    // - Segment labels are written into a shared scratch String (`ViewCache`) and rendered directly.
    // - Segment widths/styles are kept in fixed-size arrays (no Vec allocations).
    let has_enumerators =
        card.repositories_enumerator.is_some() && card.branches_enumerator.is_some();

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

    let segment_style = |focused: CardFocusElement, base_color: Color| {
        if is_selected && card.focus_element == focused {
            Style::default().fg(brighten_color(base_color)).add_modifier(Modifier::BOLD)
        } else {
            let mut style = Style::default().fg(base_color);
            if BOLD_UNSELECTED_BUTTONS {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        }
    };

    let mut left_kinds = [LeftSegmentKind::Arena; 5];
    let mut left_widths = [0usize; 5];
    let mut left_styles = [Style::default(); 5];
    let mut left_len = 0usize;

    let arena_idx = left_len;
    left_kinds[left_len] = LeftSegmentKind::Arena;
    left_styles[left_len] = arena_style;
    left_len += 1;

    let mut repo_idx = None;
    let mut branch_idx = None;
    if has_enumerators {
        repo_idx = Some(left_len);
        left_kinds[left_len] = LeftSegmentKind::Repository;
        left_styles[left_len] = segment_style(CardFocusElement::RepositorySelector, theme.primary);
        left_len += 1;

        if visibility.show_branch_selector {
            branch_idx = Some(left_len);
            left_kinds[left_len] = LeftSegmentKind::Branch;
            left_styles[left_len] = segment_style(CardFocusElement::BranchSelector, theme.primary);
            left_len += 1;
        }
    }

    let model_idx = left_len;
    let mut opponent_model_idx = None;
    if card.arena_mode_enabled {
        left_kinds[left_len] = LeftSegmentKind::Primary;
        left_styles[left_len] = segment_style(CardFocusElement::ModelSelector, theme.primary);
        left_len += 1;

        opponent_model_idx = Some(left_len);
        left_kinds[left_len] = LeftSegmentKind::Opponent;
        left_styles[left_len] =
            segment_style(CardFocusElement::ArenaOpponentModelSelector, theme.primary);
        left_len += 1;
    } else {
        left_kinds[left_len] = LeftSegmentKind::Models;
        left_styles[left_len] = segment_style(CardFocusElement::ModelSelector, theme.primary);
        left_len += 1;
    }

    let mut right_kinds = [RightSegmentKind::Go; 2];
    let mut right_widths = [0usize; 2];
    let mut right_styles = [Style::default(); 2];
    let mut right_len = 0usize;

    right_kinds[right_len] = RightSegmentKind::Go;
    right_styles[right_len] = segment_style(CardFocusElement::GoButton, theme.accent);
    right_len += 1;

    if visibility.show_advanced_options_button {
        right_kinds[right_len] = RightSegmentKind::Options;
        right_styles[right_len] =
            segment_style(CardFocusElement::AdvancedOptionsButton, theme.primary);
        right_len += 1;
    }

    let scratch = cache.scratch_line_mut();
    for idx in 0..left_len {
        scratch.clear();
        match left_kinds[idx] {
            LeftSegmentKind::Arena => scratch.push_str(" ⚔ ARENA "),
            LeftSegmentKind::Repository => write_repository_segment_content(scratch, card),
            LeftSegmentKind::Branch => write_branch_segment_content(scratch, card),
            LeftSegmentKind::Models => write_models_segment_content(scratch, card),
            LeftSegmentKind::Primary => write_primary_segment_content(scratch, card),
            LeftSegmentKind::Opponent => write_opponent_segment_content(scratch, card),
        }
        left_widths[idx] = width_of(scratch.as_str()).max(MIN_SEGMENT_WIDTH);
    }

    for idx in 0..right_len {
        scratch.clear();
        match right_kinds[idx] {
            RightSegmentKind::Go => scratch.push_str(" ⏎ GO "),
            RightSegmentKind::Options => scratch.push_str(" ≡ OPTIONS "),
        }
        right_widths[idx] = width_of(scratch.as_str()).max(MIN_SEGMENT_WIDTH);
    }

    let inner_w = w.saturating_sub(pad_left + pad_right + 2); // inside borders
    let left_box_width = control_box_width_from_widths(&left_widths[..left_len]);
    let right_box_width = control_box_width_from_widths(&right_widths[..right_len]);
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
        draw_control_box_top_from_widths(
            buf,
            left_box_x,
            line0_y,
            &left_widths[..left_len],
            border_style,
        );
        fill_cells(
            buf,
            left_box_x.saturating_add(left_box_width as u16),
            line0_y,
            spacer_len as u16,
            ' ',
            pad_style,
        );
        draw_control_box_top_from_widths(
            buf,
            right_box_x,
            line0_y,
            &right_widths[..right_len],
            border_style,
        );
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
        draw_control_box_mid_from_widths(
            buf,
            (left_box_x, line1_y),
            &left_widths[..left_len],
            &left_styles[..left_len],
            border_style,
            scratch,
            |idx, out| match left_kinds[idx] {
                LeftSegmentKind::Arena => out.push_str(" ⚔ ARENA "),
                LeftSegmentKind::Repository => write_repository_segment_content(out, card),
                LeftSegmentKind::Branch => write_branch_segment_content(out, card),
                LeftSegmentKind::Models => write_models_segment_content(out, card),
                LeftSegmentKind::Primary => write_primary_segment_content(out, card),
                LeftSegmentKind::Opponent => write_opponent_segment_content(out, card),
            },
        );
        fill_cells(
            buf,
            left_box_x.saturating_add(left_box_width as u16),
            line1_y,
            spacer_len as u16,
            '─',
            border_style,
        );
        draw_control_box_mid_from_widths(
            buf,
            (right_box_x, line1_y),
            &right_widths[..right_len],
            &right_styles[..right_len],
            border_style,
            scratch,
            |idx, out| match right_kinds[idx] {
                RightSegmentKind::Go => out.push_str(" ⏎ GO "),
                RightSegmentKind::Options => out.push_str(" ≡ OPTIONS "),
            },
        );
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
        draw_control_box_bottom_from_widths(
            buf,
            left_box_x,
            line2_y,
            &left_widths[..left_len],
            border_style,
        );
        fill_cells(
            buf,
            left_box_x.saturating_add(left_box_width as u16),
            line2_y,
            spacer_len as u16,
            ' ',
            pad_style,
        );
        draw_control_box_bottom_from_widths(
            buf,
            right_box_x,
            line2_y,
            &right_widths[..right_len],
            border_style,
        );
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

        for (idx, seg_width) in left_widths.iter().enumerate().take(left_len) {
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

            cursor = cursor.saturating_add(*seg_width as u16);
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
        width: left_widths[arena_idx] as u16,
        height: 1,
    };

    let repository_button = repo_idx
        .zip(repo_offset)
        .map(|(idx, offset)| Rect {
            x: left_box_start_x + offset,
            y: buttons_y,
            width: left_widths[idx] as u16,
            height: 1,
        })
        .unwrap_or_default();

    let branch_button = branch_idx
        .zip(branch_offset)
        .map(|(idx, offset)| Rect {
            x: left_box_start_x + offset,
            y: buttons_y,
            width: left_widths[idx] as u16,
            height: 1,
        })
        .unwrap_or_default();

    let model_button = Rect {
        x: left_box_start_x + model_offset,
        y: buttons_y,
        width: left_widths[model_idx] as u16,
        height: 1,
    };

    let opponent_model_button = opponent_model_idx
        .zip(opponent_offset)
        .map(|(idx, offset)| Rect {
            x: left_box_start_x + offset,
            y: buttons_y,
            width: left_widths[idx] as u16,
            height: 1,
        })
        .unwrap_or_default();

    let right_box_start_x = left_box_start_x + left_box_width as u16 + spacer_len as u16;

    let (go_offset, options_offset) = {
        let mut cursor = 1u16; // after the leading "┤"
        let mut go_offset = cursor;
        let mut options_offset = None;

        for (idx, seg_width) in right_widths.iter().enumerate().take(right_len) {
            if idx > 0 {
                cursor = cursor.saturating_add(1);
            }

            if idx == 0 {
                go_offset = cursor;
            }
            if idx == 1 {
                options_offset = Some(cursor);
            }

            cursor = cursor.saturating_add(*seg_width as u16);
        }

        (go_offset, options_offset)
    };

    let go_button = Rect {
        x: right_box_start_x + go_offset,
        y: buttons_y,
        width: right_widths[0] as u16,
        height: 1,
    };

    let advanced_options_button = options_offset
        .filter(|_| right_len > 1)
        .map(|offset| Rect {
            x: right_box_start_x + offset,
            y: buttons_y,
            width: right_widths[1] as u16,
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
