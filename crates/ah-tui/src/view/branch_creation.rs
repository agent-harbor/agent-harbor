// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch Creation Dialog View
//!
//! This module provides the view layer for the branch creation dialog,
//! part of the multi-repository support feature (Phase 4.5: Branch Management).
//!
//! ## Features
//!
//! - Branch name input field with validation feedback
//! - Base branch dropdown selector
//! - Checkout after creation toggle
//! - Create and Cancel buttons
//! - Keyboard navigation hints
//!
//! ## Styling
//!
//! This modal uses the same styling as other TUI modals:
//! - Rounded borders with focused border color
//! - Shadow effect
//! - Title with delimiters (┤ Title ├)
//! - Centered keyboard hints in footer

use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};

use super::Theme;
use crate::view::HitTestRegistry;
use crate::view_model::MouseAction;
use crate::view_model::branch_creation_model::{
    BranchCreationFocus, BranchCreationViewModel, BranchNameValidation,
};

/// Render the branch creation dialog
///
/// This renders a centered modal overlay with the branch creation form,
/// validation feedback, and action buttons.
pub fn render_branch_creation_dialog(
    frame: &mut Frame,
    view_model: &BranchCreationViewModel,
    area: Rect,
    theme: &Theme,
    _hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Calculate modal dimensions - larger to accommodate dropdown
    let modal_width = 70.min(area.width - 4);
    let modal_height = 22.min(area.height - 4);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
        width: modal_width,
        height: modal_height,
    };

    // Shadow effect
    let mut shadow_area = modal_area;
    shadow_area.x += 1;
    shadow_area.y += 1;
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal with title
    let title_text = view_model.get_title();
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(format!(" {} ", title_text))
            .style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
        Span::raw("├").fg(theme.primary),
    ]);

    let modal_block = Block::default()
        .title(title_line)
        .title_alignment(Alignment::Left)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(1, 1, 0, 0))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, modal_area);
    let inner_area = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    // Split into sections
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Branch name input section (with bottom border)
            Constraint::Length(1), // Validation message
            Constraint::Length(1), // Spacer between validation and base branch
            Constraint::Length(1), // Base branch label
            Constraint::Length(5), // Base branch dropdown list (shows 5 branches)
            Constraint::Length(2), // Checkout toggle
            Constraint::Length(3), // Buttons
            Constraint::Min(1),    // Flexible space to push footer to bottom
            Constraint::Length(1), // Footer hints
        ])
        .split(inner_area);

    // Branch name input (search-style with bottom border)
    render_branch_name_input(frame, view_model, layout[0], theme);

    // Validation message
    render_validation_message(frame, view_model, layout[1], theme);

    // layout[2] is spacer

    // Base branch label
    render_base_branch_label(frame, view_model, layout[3], theme);

    // Base branch dropdown list
    render_base_branch_dropdown(frame, view_model, layout[4], theme);

    // Checkout toggle
    render_checkout_toggle(frame, view_model, layout[5], theme);

    // Buttons
    render_buttons(frame, view_model, layout[6], theme);

    // layout[7] is flexible spacer

    // Footer with keyboard hints (at the very bottom)
    render_footer_hints(frame, layout[8], theme);
}

/// Render the branch name input field (search-style with bottom border separator)
fn render_branch_name_input(
    frame: &mut Frame,
    view_model: &BranchCreationViewModel,
    area: Rect,
    theme: &Theme,
) {
    let is_focused = view_model.focus == BranchCreationFocus::BranchName;

    // Input section with separator (same style as branch selector search)
    let border_color = if is_focused {
        theme.border_focused
    } else {
        theme.border
    };
    let input_block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(border_color));
    frame.render_widget(input_block, area);

    // Label on the left
    let label_style = if is_focused {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };
    let label = Paragraph::new("Branch Name: ").style(label_style);
    let label_width = 13u16; // "Branch Name: " length

    let label_area = Rect {
        x: area.x,
        y: area.y + 1,
        width: label_width,
        height: 1,
    };
    frame.render_widget(label, label_area);

    // Input area (after the label)
    let input_area = Rect {
        x: area.x + label_width,
        y: area.y + 1,
        width: area.width.saturating_sub(label_width),
        height: 1,
    };

    // Render input with placeholder text when empty
    let input_text = if view_model.branch_name.is_empty() {
        Span::styled(
            "e.g., feature/my-new-feature",
            Style::default().fg(theme.muted),
        )
    } else {
        Span::styled(
            view_model.branch_name.as_str(),
            Style::default().fg(theme.text),
        )
    };
    let input_paragraph = Paragraph::new(input_text);
    frame.render_widget(input_paragraph, input_area);

    // Set cursor position at the cursor position in the input
    if is_focused {
        let cursor_x = input_area.x + view_model.cursor_position as u16;
        let cursor_y = input_area.y;
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

/// Render the validation message
fn render_validation_message(
    frame: &mut Frame,
    view_model: &BranchCreationViewModel,
    area: Rect,
    theme: &Theme,
) {
    // Show creation error if present, otherwise show validation message
    let (message, style) = if let Some(ref error) = view_model.creation_error {
        (error.as_str(), Style::default().fg(theme.error))
    } else {
        match &view_model.validation {
            BranchNameValidation::Valid => {
                ("✓ Valid branch name", Style::default().fg(theme.success))
            }
            BranchNameValidation::Empty => ("", Style::default().fg(theme.muted)),
            BranchNameValidation::InvalidCharacters(msg) => {
                (msg.as_str(), Style::default().fg(theme.error))
            }
            BranchNameValidation::AlreadyExists => {
                ("✗ Branch already exists", Style::default().fg(theme.error))
            }
            BranchNameValidation::ProtectedPattern(msg) => {
                (msg.as_str(), Style::default().fg(theme.warning))
            }
        }
    };

    let validation_text = Paragraph::new(message).style(style);
    frame.render_widget(validation_text, area);
}

/// Render the base branch label
fn render_base_branch_label(
    frame: &mut Frame,
    view_model: &BranchCreationViewModel,
    area: Rect,
    theme: &Theme,
) {
    let is_focused = view_model.focus == BranchCreationFocus::BaseBranch;

    // Label with count
    let branch_count = view_model.available_branches.len();
    let label_text = format!("Base Branch ({} available):", branch_count);

    let label_style = if is_focused {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };
    let label = Paragraph::new(label_text).style(label_style);
    frame.render_widget(label, area);
}

/// Render the base branch selector as a dropdown list (like branch selector)
fn render_base_branch_dropdown(
    frame: &mut Frame,
    view_model: &BranchCreationViewModel,
    area: Rect,
    theme: &Theme,
) {
    let is_focused = view_model.focus == BranchCreationFocus::BaseBranch;

    if view_model.available_branches.is_empty() {
        // No branches available
        let empty_msg = Paragraph::new("No branches available")
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Center);
        frame.render_widget(empty_msg, area);
        return;
    }

    // Calculate visible range - show branches around the selected one
    let total_items = view_model.available_branches.len();
    let available_height = area.height as usize;

    let (start_index, end_index) = if total_items <= available_height {
        // All items fit, show them all
        (0, total_items)
    } else {
        // Need to scroll - ensure selected item is visible
        let half_window = available_height / 2;
        let start = view_model.base_branch_index.saturating_sub(half_window);
        let end = (start + available_height).min(total_items);

        // Adjust start if we're near the end
        let start = if end == total_items {
            end.saturating_sub(available_height)
        } else {
            start
        };

        (start, end)
    };

    // Render visible branches
    for (i, global_idx) in (start_index..end_index).enumerate() {
        let y = area.y + i as u16;
        let is_selected = global_idx == view_model.base_branch_index;

        if let Some(branch) = view_model.available_branches.get(global_idx) {
            // Check if this is the current branch
            let is_current = view_model
                .current_branch_name
                .as_ref()
                .map(|c| c == &branch.name)
                .unwrap_or(false);

            // Base style for selected/unselected state
            let base_style = if is_selected && is_focused {
                Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
            } else if is_selected {
                Style::default().fg(theme.text).bg(theme.border)
            } else {
                Style::default().fg(theme.text)
            };

            // Icon - use simple branch icon
            let icon_char = if is_current { "●" } else { "○" };
            let icon_color = if is_current {
                Color::Green
            } else {
                Color::Gray
            };
            let icon_style = if is_selected && is_focused {
                base_style
            } else {
                Style::default().fg(icon_color)
            };
            let icon_span = Span::styled(format!("{} ", icon_char), icon_style);

            // Branch name
            let name_span = Span::styled(branch.name.clone(), base_style);

            // Current branch indicator
            let current_indicator = if is_current { " (current)" } else { "" };
            let current_style = if is_selected && is_focused {
                base_style
            } else {
                Style::default().fg(Color::Green)
            };

            // Compose the line
            let mut spans = vec![icon_span, name_span];
            if !current_indicator.is_empty() {
                spans.push(Span::styled(current_indicator, current_style));
            }

            // Pad to full width for consistent selection highlighting
            let current_len: usize = spans.iter().map(|s| s.content.len()).sum();
            let padding_needed = (area.width as usize).saturating_sub(current_len);
            if padding_needed > 0 {
                spans.push(Span::styled(" ".repeat(padding_needed), base_style));
            }

            let line = Line::from(spans);
            let rect = Rect {
                x: area.x,
                y,
                width: area.width,
                height: 1,
            };
            frame.render_widget(Paragraph::new(line), rect);
        }
    }
}

/// Render the checkout toggle
fn render_checkout_toggle(
    frame: &mut Frame,
    view_model: &BranchCreationViewModel,
    area: Rect,
    theme: &Theme,
) {
    let is_focused = view_model.focus == BranchCreationFocus::CheckoutToggle;

    // Toggle checkbox style
    let (checkbox, checkbox_color) = if view_model.checkout_after_creation {
        ("[✓]", theme.success)
    } else {
        ("[ ]", theme.muted)
    };

    let toggle_style = if is_focused {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    };

    let checkbox_style = if is_focused {
        Style::default().fg(checkbox_color).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(checkbox_color)
    };

    let toggle_line = Line::from(vec![
        Span::styled(checkbox, checkbox_style),
        Span::styled(" Checkout after creation", toggle_style),
    ]);

    let toggle_paragraph = Paragraph::new(toggle_line);

    let toggle_area = Rect {
        x: area.x,
        y: area.y + 1,
        width: area.width,
        height: 1,
    };
    frame.render_widget(toggle_paragraph, toggle_area);
}

/// Render the Create and Cancel buttons
fn render_buttons(
    frame: &mut Frame,
    view_model: &BranchCreationViewModel,
    area: Rect,
    theme: &Theme,
) {
    let create_focused = view_model.focus == BranchCreationFocus::CreateButton;
    let cancel_focused = view_model.focus == BranchCreationFocus::CancelButton;
    let can_create = view_model.can_create();

    // Layout buttons side by side with some spacing
    let button_layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);

    // Create button area with border
    let create_area = Rect {
        x: button_layout[0].x + 2,
        y: button_layout[0].y,
        width: button_layout[0].width.saturating_sub(4),
        height: 3,
    };

    let create_border_style = if create_focused && can_create {
        Style::default().fg(theme.success)
    } else {
        Style::default().fg(theme.border)
    };

    let create_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(create_border_style);

    frame.render_widget(create_block.clone(), create_area);

    // Create button text
    let create_text = if view_model.is_creating {
        "Creating..."
    } else {
        "Create"
    };

    let create_style = if view_model.is_creating {
        Style::default().fg(theme.muted)
    } else if create_focused && can_create {
        Style::default().fg(theme.success).add_modifier(Modifier::BOLD)
    } else if can_create {
        Style::default().fg(theme.success)
    } else {
        Style::default().fg(theme.muted)
    };

    let create_inner = create_block.inner(create_area);
    let create_button =
        Paragraph::new(create_text).style(create_style).alignment(Alignment::Center);
    frame.render_widget(create_button, create_inner);

    // Cancel button area with border
    let cancel_area = Rect {
        x: button_layout[1].x + 2,
        y: button_layout[1].y,
        width: button_layout[1].width.saturating_sub(4),
        height: 3,
    };

    let cancel_border_style = if cancel_focused {
        Style::default().fg(theme.error)
    } else {
        Style::default().fg(theme.border)
    };

    let cancel_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(cancel_border_style);

    frame.render_widget(cancel_block.clone(), cancel_area);

    // Cancel button text
    let cancel_style = if cancel_focused {
        Style::default().fg(theme.error).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };

    let cancel_inner = cancel_block.inner(cancel_area);
    let cancel_button = Paragraph::new("Cancel").style(cancel_style).alignment(Alignment::Center);
    frame.render_widget(cancel_button, cancel_inner);
}

/// Render the footer with keyboard hints
fn render_footer_hints(frame: &mut Frame, area: Rect, theme: &Theme) {
    let hints = Line::from(vec![
        Span::styled("Tab", Style::default().fg(theme.primary)),
        Span::styled(" Next ", Style::default().fg(theme.muted)),
        Span::styled("│", Style::default().fg(theme.border)),
        Span::styled(" ↑↓", Style::default().fg(theme.primary)),
        Span::styled(" Branch ", Style::default().fg(theme.muted)),
        Span::styled("│", Style::default().fg(theme.border)),
        Span::styled(" Space", Style::default().fg(theme.primary)),
        Span::styled(" Toggle ", Style::default().fg(theme.muted)),
        Span::styled("│", Style::default().fg(theme.border)),
        Span::styled(" Enter", Style::default().fg(theme.primary)),
        Span::styled(" Create ", Style::default().fg(theme.muted)),
        Span::styled("│", Style::default().fg(theme.border)),
        Span::styled(" Esc", Style::default().fg(theme.primary)),
        Span::styled(" Cancel", Style::default().fg(theme.muted)),
    ]);

    let hints_paragraph = Paragraph::new(hints).alignment(Alignment::Center);
    frame.render_widget(hints_paragraph, area);
}
