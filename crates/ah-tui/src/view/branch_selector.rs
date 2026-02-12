// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch Selector View
//!
//! This module provides the view layer for the branch selector widget,
//! part of the multi-repository support feature (Phase 4.5: Branch Management).
//!
//! ## Features
//!
//! - Virtual scrolling for large branch lists
//! - State icons (* current, ○ active, ✓ merged, ! stale)
//! - Fuzzy search match highlighting
//! - Ahead/behind count display
//! - Responsive layout for various terminal sizes
//! - Keyboard hint display
//!
//! ## Styling
//!
//! This modal uses the same styling as the Repository Selection modal:
//! - Rounded borders with focused border color
//! - Shadow effect
//! - Title with delimiters (┤ Title ├)
//! - Centered keyboard hints in footer

use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};

use super::Theme;
use crate::view::HitTestRegistry;
use crate::view_model::{BranchDisplayItem, BranchIcon, BranchSelectorViewModel, MouseAction};

/// Render the branch selector modal
///
/// This renders a centered modal overlay with the branch list,
/// search input, and navigation hints. Styled to match the Repository Selection modal.
pub fn render_branch_selector(
    frame: &mut Frame,
    view_model: &BranchSelectorViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Calculate modal dimensions - match repository selection modal sizing
    let modal_width = 70.min(area.width - 4);
    let modal_height = 20.min(area.height - 4);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
        width: modal_width,
        height: modal_height,
    };

    // Shadow effect (same as repository selection modal)
    let mut shadow_area = modal_area;
    shadow_area.x += 1;
    shadow_area.y += 1;
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal with title formatted like repository selection (┤ Title ├)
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

    // Split into sections: input, separator, options, footer (same layout as repository selection)
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Input area with separator
            Constraint::Min(0),    // Options area
            Constraint::Length(2), // Footer for keyboard shortcuts
        ])
        .split(inner_area);

    // Input section with separator (same as repository selection)
    let input_block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border));
    frame.render_widget(input_block, layout[0]);

    // Calculate button width for "+ New" button
    let button_text = " + New ";
    let button_width = button_text.len() as u16;

    // Input area (leave space for the button on the right)
    let input_area = Rect {
        x: layout[0].x,
        y: layout[0].y + 1,
        width: layout[0].width.saturating_sub(button_width + 3),
        height: 1,
    };

    // Button area (positioned to the right of the input)
    let button_area = Rect {
        x: layout[0].x + layout[0].width.saturating_sub(button_width + 1),
        y: layout[0].y + 1,
        width: button_width,
        height: 1,
    };

    // Render the "+ New" button
    let button_style = Style::default()
        .fg(theme.surface)
        .bg(theme.primary)
        .add_modifier(Modifier::BOLD);
    let button = Paragraph::new(button_text).style(button_style);
    frame.render_widget(button, button_area);

    // Register hit area for the button
    hit_registry.register(button_area, MouseAction::CreateNewBranch);

    // Render input with placeholder text when empty (same style as repository selection)
    let input_text = if view_model.search_query.is_empty() {
        Span::styled(
            "Type to search branches...",
            Style::default().fg(theme.muted),
        )
    } else {
        Span::styled(
            view_model.search_query.as_str(),
            Style::default().fg(theme.text),
        )
    };
    let input_paragraph = Paragraph::new(input_text);
    frame.render_widget(input_paragraph, input_area);

    // Set cursor position at the end of the input text
    let cursor_x = input_area.x + view_model.search_query.len() as u16;
    let cursor_y = input_area.y;
    frame.set_cursor_position((cursor_x, cursor_y));

    // Options section
    let options_area = layout[1];

    // Handle in-place mode restriction - show special message with current branch only
    if view_model.is_in_place_restricted {
        render_in_place_restriction(frame, view_model, options_area, theme, hit_registry);
    } else if view_model.is_loading {
        // Show loading message if branches are being loaded
        let loading_text = "Loading branches...";
        let loading_paragraph = Paragraph::new(loading_text)
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Center);
        let loading_rect = Rect {
            x: options_area.x,
            y: options_area.y + (options_area.height / 2),
            width: options_area.width,
            height: 1,
        };
        frame.render_widget(loading_paragraph, loading_rect);
    } else if view_model.filtered_branches.is_empty() {
        let empty_msg = if view_model.all_branches.is_empty() {
            "No branches found."
        } else {
            "No branches match your search."
        };
        let empty_paragraph = Paragraph::new(empty_msg)
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Center);
        let empty_rect = Rect {
            x: options_area.x,
            y: options_area.y + (options_area.height / 2),
            width: options_area.width,
            height: 1,
        };
        frame.render_widget(empty_paragraph, empty_rect);
    } else {
        // Render branch list without scrollbar (same as repository selection)
        render_branch_list(frame, view_model, options_area, theme, hit_registry);
    }

    // Render keyboard shortcuts footer (same style as repository selection)
    let footer_area = layout[2];
    let footer_text = Line::from(vec![
        Span::styled(
            "↑/↓",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" Navigate  ", Style::default().fg(theme.text)),
        Span::styled(
            "Enter",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" Select  ", Style::default().fg(theme.text)),
        Span::styled(
            "Ctrl+N",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" New  ", Style::default().fg(theme.text)),
        Span::styled(
            "Esc",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" Cancel", Style::default().fg(theme.text)),
    ]);
    let footer_paragraph = Paragraph::new(footer_text).alignment(Alignment::Center);
    let footer_rect = Rect {
        x: footer_area.x,
        y: footer_area.y + 1,
        width: footer_area.width,
        height: 1,
    };
    frame.render_widget(footer_paragraph, footer_rect);
}

/// Render the in-place mode restriction view.
///
/// When working copy mode is set to "in-place", the agent works directly on the
/// repository without creating an isolated copy. This means the user can only
/// work on the currently checked-out branch.
///
/// This function renders:
/// 1. The current branch (the only available option)
/// 2. A message explaining why branch selection is restricted
/// 3. A hint on how to enable branch selection by changing the working copy mode
fn render_in_place_restriction(
    frame: &mut Frame,
    view_model: &BranchSelectorViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Layout: current branch row, spacing, info message, hint text
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Current branch
            Constraint::Length(1), // Spacing
            Constraint::Length(2), // "Branch selection unavailable" message
            Constraint::Length(1), // Spacing
            Constraint::Min(0),    // Hint message (multi-line, word-wrapped)
        ])
        .split(area);

    // Render the current branch row (if available)
    if let Some(branch) = view_model.filtered_branches.first() {
        render_branch_row(
            frame,
            branch,
            true,
            layout[0].x,
            layout[0].y,
            layout[0].width,
            theme,
        );
        hit_registry.register(layout[0], MouseAction::ModalSelectOption(0));
    } else {
        // No current branch found - show placeholder
        let no_branch_text = "(current branch unknown)";
        let no_branch_paragraph = Paragraph::new(no_branch_text)
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Left);
        frame.render_widget(no_branch_paragraph, layout[0]);
    }

    // Render restriction message with warning icon
    let restriction_line_1 = Line::from(vec![
        Span::styled("⚠ ", Style::default().fg(theme.warning)),
        Span::styled(
            "Branch selection unavailable",
            Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
        ),
    ]);
    let restriction_line_2 = Line::from(vec![Span::styled(
        "  In-place mode works directly on your repository.",
        Style::default().fg(theme.muted),
    )]);
    let restriction_paragraph =
        Paragraph::new(vec![restriction_line_1, restriction_line_2]).alignment(Alignment::Left);
    frame.render_widget(restriction_paragraph, layout[2]);

    // Render hint message (word-wrapped)
    if let Some(hint) = &view_model.restriction_hint {
        let hint_lines: Vec<Line> = wrap_text(hint, layout[4].width as usize)
            .into_iter()
            .map(|line| Line::from(Span::styled(line, Style::default().fg(theme.primary))))
            .collect();
        let hint_paragraph = Paragraph::new(hint_lines).alignment(Alignment::Left);
        frame.render_widget(hint_paragraph, layout[4]);
    }
}

/// Simple word-wrapping utility for hint messages.
/// Splits text into lines that fit within the specified width.
fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![text.to_string()];
    }

    let mut lines = Vec::new();
    let mut current_line = String::new();

    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        let current_len = current_line.chars().count();

        if current_len == 0 {
            // First word on the line
            current_line = word.to_string();
        } else if current_len + 1 + word_len <= max_width {
            // Word fits on current line with a space
            current_line.push(' ');
            current_line.push_str(word);
        } else {
            // Word doesn't fit, start a new line
            lines.push(current_line);
            current_line = word.to_string();
        }
    }

    // Don't forget the last line
    if !current_line.is_empty() {
        lines.push(current_line);
    }

    lines
}

/// Render the branch list with virtual scrolling (no scrollbar, matching repository selection style)
fn render_branch_list(
    frame: &mut Frame,
    view_model: &BranchSelectorViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Calculate visible range - show all items if they fit, otherwise scroll to keep selected visible
    let total_items = view_model.filtered_branches.len();
    let available_height = area.height as usize;

    let (start_index, end_index) = if total_items <= available_height {
        // All items fit, show them all
        (0, total_items)
    } else {
        // Need to scroll - ensure selected item is visible
        let half_window = available_height / 2;
        let start = view_model.selected_index.saturating_sub(half_window);
        let end = (start + available_height).min(total_items);

        // Adjust start if we're near the end
        let start = if end == total_items {
            end.saturating_sub(available_height)
        } else {
            start
        };

        (start, end)
    };

    let visible_items: Vec<(usize, &BranchDisplayItem)> = view_model
        .filtered_branches
        .iter()
        .enumerate()
        .skip(start_index)
        .take(end_index - start_index)
        .collect();

    for (i, (global_idx, item)) in visible_items.into_iter().enumerate() {
        let y = area.y + i as u16;
        let is_selected = global_idx == view_model.selected_index;

        render_branch_row(frame, item, is_selected, area.x, y, area.width, theme);

        // Register hit region for mouse selection
        let row_rect = Rect {
            x: area.x,
            y,
            width: area.width,
            height: 1,
        };
        hit_registry.register(row_rect, MouseAction::ModalSelectOption(global_idx));
    }
}

/// Render a single branch row (matching repository selection item style)
fn render_branch_row(
    frame: &mut Frame,
    item: &BranchDisplayItem,
    is_selected: bool,
    x: u16,
    y: u16,
    width: u16,
    theme: &Theme,
) {
    // Icon with appropriate styling
    let icon_char = item.icon.as_char();
    let icon_color = match item.icon {
        BranchIcon::Default => Color::Green,
        BranchIcon::Active => Color::Cyan,
        BranchIcon::Merged => Color::Magenta,
        BranchIcon::Stale => Color::Yellow,
        BranchIcon::Protected => Color::Blue,
        BranchIcon::Remote => Color::Gray,
        BranchIcon::Unknown => Color::Gray,
    };

    // Base style for selected/unselected state (matching repository selection)
    let base_style = if is_selected {
        Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    };

    // Icon style - use base colors unless selected
    let icon_style = if is_selected {
        base_style
    } else {
        Style::default().fg(icon_color)
    };

    // Build the row content
    let icon_span = Span::styled(format!("{} ", icon_char), icon_style);

    // Branch name with optional match highlighting
    let name_spans = if item.match_ranges.is_empty() || is_selected {
        vec![Span::styled(item.name.clone(), base_style)]
    } else {
        highlight_matches(&item.name, &item.match_ranges, theme)
    };

    // Current branch indicator
    let current_indicator = if item.is_current { " ✓" } else { "" };
    let current_style = if is_selected {
        base_style
    } else {
        Style::default().fg(Color::Green)
    };

    // Ahead/behind indicator
    let ahead_behind_text =
        item.ahead_behind.as_ref().map(|ab| format!(" {}", ab)).unwrap_or_default();
    let ahead_behind_style = if is_selected {
        base_style
    } else {
        Style::default().fg(theme.muted)
    };

    // Relative time indicator
    let time_text = BranchSelectorViewModel::format_relative_time(item.tip_commit_time);
    let time_display = if time_text.is_empty() {
        String::new()
    } else {
        format!(" ({})", time_text)
    };
    let time_style = if is_selected {
        base_style
    } else {
        Style::default().fg(theme.muted)
    };

    // Compose the line
    let mut spans = vec![icon_span];
    spans.extend(name_spans);
    spans.push(Span::styled(current_indicator, current_style));
    spans.push(Span::styled(ahead_behind_text, ahead_behind_style));
    spans.push(Span::styled(time_display, time_style));

    // Pad to full width for consistent selection highlighting
    let current_len: usize = spans.iter().map(|s| s.content.len()).sum();
    let padding_needed = (width as usize).saturating_sub(current_len);
    if padding_needed > 0 {
        spans.push(Span::styled(" ".repeat(padding_needed), base_style));
    }

    let line = Line::from(spans);
    let rect = Rect {
        x,
        y,
        width,
        height: 1,
    };
    frame.render_widget(Paragraph::new(line), rect);
}

/// Highlight matched characters in text
fn highlight_matches(text: &str, ranges: &[(usize, usize)], theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut last_end = 0;

    let normal_style = Style::default().fg(theme.text);
    let highlight_style = Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD);

    let text_len = text.len();

    for &(start, end) in ranges {
        // Skip ranges that are out of bounds for this text
        // (match_ranges may have been computed on a different field)
        if start >= text_len || end > text_len || start >= end {
            continue;
        }

        // Ensure we don't slice in the middle of a UTF-8 character
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }

        // Add non-matched text before this range
        if start > last_end && last_end < text_len && text.is_char_boundary(last_end) {
            spans.push(Span::styled(
                text[last_end..start].to_string(),
                normal_style,
            ));
        }

        // Add matched text
        spans.push(Span::styled(text[start..end].to_string(), highlight_style));

        last_end = end;
    }

    // Add remaining text after last match
    if last_end < text_len && text.is_char_boundary(last_end) {
        spans.push(Span::styled(text[last_end..].to_string(), normal_style));
    }

    // If no valid ranges were processed, return the entire text unstyled
    if spans.is_empty() {
        spans.push(Span::styled(text.to_string(), normal_style));
    }

    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_model::BranchState;
    use std::time::SystemTime;

    fn make_test_item(name: &str, is_current: bool) -> BranchDisplayItem {
        BranchDisplayItem {
            name: name.to_string(),
            is_current,
            is_default: false,
            is_protected: false,
            icon: if is_current {
                BranchIcon::Active
            } else {
                BranchIcon::Default
            },
            state: BranchState::Active,
            ahead_behind: Some("+1 -2".to_string()),
            ahead_count: Some(1),
            behind_count: Some(2),
            is_remote: false,
            remote: None,
            tip_commit_time: Some(SystemTime::now()),
            tip_commit_message: None,
            match_ranges: Vec::new(),
        }
    }

    #[test]
    fn test_highlight_matches_single_range() {
        let theme = Theme::default();
        let spans = highlight_matches("feature/test", &[(8, 12)], &theme);
        assert_eq!(spans.len(), 2); // "feature/" + "test"
    }

    #[test]
    fn test_highlight_matches_multiple_ranges() {
        let theme = Theme::default();
        let spans = highlight_matches("abc", &[(0, 1), (2, 3)], &theme);
        assert_eq!(spans.len(), 3); // "a" + "b" + "c"
    }

    #[test]
    fn test_highlight_matches_empty_ranges() {
        let theme = Theme::default();
        let spans = highlight_matches("branch", &[], &theme);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].content, "branch");
    }

    #[test]
    fn test_make_test_item() {
        // Verify test helper works correctly
        let item = make_test_item("feature/new", true);
        assert_eq!(item.name, "feature/new");
        assert!(item.is_current);
        assert_eq!(item.ahead_behind, Some("+1 -2".to_string()));
    }

    #[test]
    fn test_icon_colors_assignment() {
        // Verify icon display characters are as expected per spec
        assert_eq!(BranchIcon::Default.as_char(), '*');
        assert_eq!(BranchIcon::Active.as_char(), '○');
        assert_eq!(BranchIcon::Merged.as_char(), '✓');
        assert_eq!(BranchIcon::Stale.as_char(), '!');
    }

    #[test]
    fn test_wrap_text_simple() {
        let result = wrap_text("hello world", 20);
        assert_eq!(result, vec!["hello world"]);
    }

    #[test]
    fn test_wrap_text_wraps_correctly() {
        let result = wrap_text("hello world how are you", 12);
        assert_eq!(result, vec!["hello world", "how are you"]);
    }

    #[test]
    fn test_wrap_text_long_word() {
        let result = wrap_text("superlongword short", 10);
        // Long words that exceed max_width are kept on their own line
        assert_eq!(result, vec!["superlongword", "short"]);
    }

    #[test]
    fn test_wrap_text_empty() {
        let result = wrap_text("", 20);
        assert!(result.is_empty());
    }

    #[test]
    fn test_wrap_text_zero_width() {
        // Zero width should return the text as-is (single line)
        let result = wrap_text("hello world", 0);
        assert_eq!(result, vec!["hello world"]);
    }
}
