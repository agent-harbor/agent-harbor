// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Renders draft task cards (Task Entry) using the floating button style shared
//! with the Agent Activity TUI.

use ratatui::{prelude::*, widgets::*};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::Theme;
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

/// Helper to draw a string at a specific position with color.
///
/// Advances the column cursor by the **display width** of each character
/// (via `UnicodeWidthChar`), not by 1 per `char`. This correctly positions
/// cells after wide characters (CJK, emoji, box-drawing with ambiguous width).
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

#[derive(Debug, Clone)]
struct ControlSegment {
    content: String,
    style: Style,
    width: usize,
}

impl ControlSegment {
    fn new(content: impl Into<String>, style: Style) -> Self {
        let content = content.into();
        let width = width_of(&content).max(MIN_SEGMENT_WIDTH);
        Self {
            content,
            style,
            width,
        }
    }
}

#[derive(Debug, Clone)]
struct ControlBoxLines {
    top: String,
    mid: Vec<Span<'static>>,
    bottom: String,
    width: usize,
    segment_offsets: Vec<usize>,
    segment_widths: Vec<usize>,
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn build_control_box(segments: &[ControlSegment], border_style: Style) -> ControlBoxLines {
    let widths: Vec<usize> = segments.iter().map(|s| s.width).collect();
    let mut top = String::from("╭");
    let mut bottom = String::from("╰");
    let mut segment_offsets = Vec::new();
    let mut cursor = 1; // after the leading corner

    for (idx, width) in widths.iter().enumerate() {
        if idx > 0 {
            top.push('┬');
            bottom.push('┴');
            cursor += 1;
        }
        top.push_str(&"─".repeat(*width));
        bottom.push_str(&"─".repeat(*width));
        segment_offsets.push(cursor);
        cursor += *width;
    }
    top.push('╮');
    bottom.push('╯');

    let mut mid = Vec::new();
    mid.push(Span::styled("┤", border_style));
    for (idx, seg) in segments.iter().enumerate() {
        let content_width = width_of(&seg.content);
        let total_pad = seg.width.saturating_sub(content_width);
        let pad_left = total_pad / 2;
        let pad_right = total_pad - pad_left;
        let padded = format!(
            "{}{}{}",
            " ".repeat(pad_left),
            seg.content,
            " ".repeat(pad_right)
        );

        mid.push(Span::styled(padded, seg.style));
        if idx + 1 != segments.len() {
            mid.push(Span::styled("│", border_style));
        }
    }
    mid.push(Span::styled("├", border_style));

    let total_width = width_of(&top);
    ControlBoxLines {
        top,
        mid,
        bottom,
        width: total_width,
        segment_offsets,
        segment_widths: widths,
    }
}

fn build_models_label(card: &TaskEntryViewModel) -> String {
    if card.selected_agents.is_empty() {
        "🤖 AGENTS".to_string()
    } else {
        let parts: Vec<String> = card
            .selected_agents
            .iter()
            .map(|model| {
                if model.count > 1 {
                    format!("{} x{}", model.display_name(), model.count)
                } else {
                    model.display_name()
                }
            })
            .collect();
        format!("🤖 {}", parts.join(", "))
    }
}

fn build_left_segments(
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    show_branch_selector: bool,
) -> (
    Vec<ControlSegment>,
    usize,
    Option<usize>,
    Option<usize>,
    usize,
    Option<usize>,
) {
    let has_enumerators =
        card.repositories_enumerator.is_some() && card.branches_enumerator.is_some();

    let mut segments = Vec::new();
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
        let repo_label = if card.repository.is_empty() {
            "📁 Repository".to_string()
        } else {
            let repo_name = std::path::Path::new(&card.repository)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&card.repository);
            format!("📁 {}", repo_name)
        };
        repo_idx = Some(segments.len());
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
        segments.push(ControlSegment::new(format!(" {} ", repo_label), repo_style));

        if show_branch_selector {
            let branch_label = if card.branch.is_empty() {
                "🌿 Branch".to_string()
            } else {
                format!("🌿 {}", card.branch)
            };
            branch_idx = Some(segments.len());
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
            segments.push(ControlSegment::new(
                format!(" {} ", branch_label),
                branch_style,
            ));
        }
    }

    let model_idx = segments.len();
    if card.arena_mode_enabled {
        let primary_label = card.selected_agents.first().map_or_else(
            || "🤖 PRIMARY".to_string(),
            |agent| format!("🤖 {}", agent.display_name()),
        );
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
            format!(" {} ", primary_label),
            primary_style,
        ));

        let opponent_label =
            card.selected_agents.get(1).or(card.arena_opponent.as_ref()).map_or_else(
                || "🆚 OPPONENT".to_string(),
                |agent| format!("🆚 {}", agent.display_name()),
            );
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
        opponent_model_idx = Some(segments.len());
        segments.push(ControlSegment::new(
            format!(" {} ", opponent_label),
            opponent_style,
        ));
    } else {
        let model_label = build_models_label(card);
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
            format!(" {} ", model_label),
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

fn build_right_segments(
    card: &TaskEntryViewModel,
    theme: &Theme,
    is_selected: bool,
    show_advanced_options_button: bool,
) -> Vec<ControlSegment> {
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

    let mut segments = vec![ControlSegment::new(" ⏎ GO ", go_style)];
    if show_advanced_options_button {
        segments.push(ControlSegment::new(" ≡ OPTIONS ", options_style));
    }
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
    draw_string_at(frame, x, top_y, "  ", border_fg);
    draw_string_at(frame, x, main_y, "╭─", border_fg);
    draw_string_at(frame, x, bottom_y, "│ ", border_fg);
    x += 2;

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
    draw_string_at(frame, x, top_y, &" ".repeat(remaining), border_fg);
    draw_string_at(frame, x, main_y, &"─".repeat(remaining), border_fg);
    draw_string_at(frame, x, bottom_y, &" ".repeat(remaining), border_fg);
    x += remaining as u16;

    // 4) Closing corner
    // Top: " "
    // Mid: "╮"
    // Bot: "│"
    draw_string_at(frame, x, top_y, " ", border_fg);
    draw_string_at(frame, x, main_y, "╮", border_fg);
    draw_string_at(frame, x, bottom_y, "│", border_fg);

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
    frame.render_widget(&card.description, content_area);

    // Floating control boxes
    let (left_segments, arena_idx, repo_idx, branch_idx, model_idx, opponent_model_idx) =
        build_left_segments(card, theme, is_selected, show_branch_selector);
    let left_box = build_control_box(&left_segments, border_style);

    let right_segments =
        build_right_segments(card, theme, is_selected, show_advanced_options_button);
    let right_box = build_control_box(&right_segments, border_style);

    let inner_w = w.saturating_sub(pad_left + pad_right + 2); // inside borders
    let spacer_len = inner_w.saturating_sub(left_box.width + right_box.width + 2);

    // Line 0: top caps of buttons (inside body)
    let line0 = vec![
        Span::styled(" ".repeat(pad_left), pad_style),
        Span::styled("│ ", border_style),
        Span::styled(left_box.top.clone(), border_style),
        Span::styled(" ".repeat(spacer_len), pad_style),
        Span::styled(right_box.top.clone(), border_style),
        Span::styled(" │", border_style),
        Span::styled(" ".repeat(pad_right), pad_style),
    ];

    // Line 1: border with buttons
    let mut line1 = vec![
        Span::styled(" ".repeat(pad_left), pad_style),
        Span::styled("╰─", border_style),
    ];
    line1.extend(left_box.mid.clone());
    line1.push(Span::styled("─".repeat(spacer_len), border_style));
    line1.extend(right_box.mid.clone());
    line1.push(Span::styled("─╯", border_style));
    line1.push(Span::styled(" ".repeat(pad_right), pad_style));

    // Line 2: bottom caps (outside)
    let line2 = vec![
        Span::styled(" ".repeat(pad_left), pad_style),
        Span::styled("  ", pad_style),
        Span::styled(left_box.bottom.clone(), border_style),
        Span::styled(" ".repeat(spacer_len), pad_style),
        Span::styled(right_box.bottom.clone(), border_style),
        Span::styled("  ", pad_style),
        Span::styled(" ".repeat(pad_right), pad_style),
    ];

    let bottom_area = Rect {
        x: area.x,
        y: area.y + TASK_ENTRY_TOP_BORDER_HEIGHT + body_height,
        width: area.width,
        height: TASK_ENTRY_BOTTOM_STACK_HEIGHT,
    };
    frame.render_widget(
        Paragraph::new(Text::from(vec![
            Line::from(line0),
            Line::from(line1),
            Line::from(line2),
        ]))
        .style(Style::default().bg(theme.bg)),
        bottom_area,
    );

    // Hit-test rectangles (middle line of the stack)
    let buttons_y = bottom_area.y + 1;
    let left_box_start_x = area.x + pad_left as u16 + 2; // after "╰─"

    let arena_mode_button = Rect {
        x: left_box_start_x + left_box.segment_offsets[arena_idx] as u16,
        y: buttons_y,
        width: left_box.segment_widths[arena_idx] as u16,
        height: 1,
    };

    let repository_button = repo_idx
        .map(|idx| Rect {
            x: left_box_start_x + left_box.segment_offsets[idx] as u16,
            y: buttons_y,
            width: left_box.segment_widths[idx] as u16,
            height: 1,
        })
        .unwrap_or_default();

    let branch_button = branch_idx
        .map(|idx| Rect {
            x: left_box_start_x + left_box.segment_offsets[idx] as u16,
            y: buttons_y,
            width: left_box.segment_widths[idx] as u16,
            height: 1,
        })
        .unwrap_or_default();

    let model_button = Rect {
        x: left_box_start_x + left_box.segment_offsets[model_idx] as u16,
        y: buttons_y,
        width: left_box.segment_widths[model_idx] as u16,
        height: 1,
    };

    let opponent_model_button = opponent_model_idx
        .map(|idx| Rect {
            x: left_box_start_x + left_box.segment_offsets[idx] as u16,
            y: buttons_y,
            width: left_box.segment_widths[idx] as u16,
            height: 1,
        })
        .unwrap_or_default();

    let right_box_start_x = left_box_start_x + left_box.width as u16 + spacer_len as u16;

    let go_button = Rect {
        x: right_box_start_x + right_box.segment_offsets[0] as u16,
        y: buttons_y,
        width: right_box.segment_widths[0] as u16,
        height: 1,
    };

    let advanced_options_button = if right_box.segment_widths.len() > 1 {
        Rect {
            x: right_box_start_x + right_box.segment_offsets[1] as u16,
            y: buttons_y,
            width: right_box.segment_widths[1] as u16,
            height: 1,
        }
    } else {
        Rect::default()
    };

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
