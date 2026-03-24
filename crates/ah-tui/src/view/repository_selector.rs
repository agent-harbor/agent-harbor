// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository Selector View
//!
//! This module provides the view layer for the repository selector widget,
//! part of the multi-repository support feature (Phase 4: TUI Integration).
//!
//! ## Features
//!
//! - Virtual scrolling for large repository lists
//! - State icons (local, remote, dirty, inaccessible)
//! - Fuzzy search match highlighting
//! - Responsive layout for various terminal sizes
//! - Keyboard hint display
//!
//! ## Styling
//!
//! This modal uses the same styling as the Agent Selection modal:
//! - Rounded borders with focused border color
//! - Shadow effect
//! - Title with delimiters (┤ Title ├)
//! - Centered keyboard hints in footer

use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};

use super::Theme;
use crate::view::HitTestRegistry;
use crate::view_model::{
    MouseAction, RepositoryDisplayItem, RepositoryIcon, RepositorySelectorViewModel,
};

const REPOSITORY_PATH_HINT_MESSAGE: &str = "Tip: type any directory path and press Enter to use it";

/// Render the repository selector modal
///
/// This renders a centered modal overlay with the repository list,
/// search input, and navigation hints. Styled to match the Agent Selection modal.
pub fn render_repository_selector(
    frame: &mut Frame,
    view_model: &RepositorySelectorViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Calculate modal dimensions - match agent selection modal sizing
    let modal_width = 70.min(area.width - 4);
    let modal_height = 20.min(area.height - 4);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
        width: modal_width,
        height: modal_height,
    };

    // Shadow effect (same as agent selection modal)
    let mut shadow_area = modal_area;
    shadow_area.x += 1;
    shadow_area.y += 1;
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal with title formatted like agent selection (┤ Title ├)
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(" Select Repository ")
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

    // Split into sections: input, separator, options, footer (same layout as agent selection)
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Input area with separator
            Constraint::Length(1), // Hint or error line
            Constraint::Min(0),    // Options area
            Constraint::Length(2), // Footer for keyboard shortcuts
        ])
        .split(inner_area);

    // Input section with separator (same as agent selection)
    let input_block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border));
    frame.render_widget(input_block, layout[0]);

    let input_area = Rect {
        x: layout[0].x,
        y: layout[0].y + 1,
        width: layout[0].width.saturating_sub(2),
        height: 1,
    };

    // Render input with placeholder text when empty (same style as agent selection)
    let input_text = if view_model.search_query.is_empty() {
        Span::styled(
            "Type to search repositories...",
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

    let message_text = view_model.error_message.as_deref().unwrap_or(REPOSITORY_PATH_HINT_MESSAGE);
    let message_style = if view_model.error_message.is_some() {
        Style::default().fg(theme.error)
    } else {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    };
    frame.render_widget(Paragraph::new(message_text).style(message_style), layout[1]);

    // Options section
    let options_area = layout[2];

    // Show loading message if repositories are being loaded
    if view_model.is_loading {
        let loading_text = "Loading repositories...";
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
    } else if view_model.filtered_repositories.is_empty() {
        let empty_msg = if view_model.all_repositories.is_empty() {
            "No repositories in catalog."
        } else {
            "No repositories match your search."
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
        // Render repository list without scrollbar (same as agent selection)
        render_repository_list(frame, view_model, options_area, theme, hit_registry);
    }

    // Render keyboard shortcuts footer (same style as agent selection)
    let footer_area = layout[3];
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

/// Render the repository list with virtual scrolling (no scrollbar, matching agent selection style)
fn render_repository_list(
    frame: &mut Frame,
    view_model: &RepositorySelectorViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Calculate visible range - show all items if they fit, otherwise scroll to keep selected visible
    let total_items = view_model.filtered_repositories.len();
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

    let visible_items: Vec<(usize, &RepositoryDisplayItem)> = view_model
        .filtered_repositories
        .iter()
        .enumerate()
        .skip(start_index)
        .take(end_index - start_index)
        .collect();

    for (i, (global_idx, item)) in visible_items.into_iter().enumerate() {
        let y = area.y + i as u16;
        let is_selected = global_idx == view_model.selected_index;

        render_repository_row(frame, item, is_selected, area.x, y, area.width, theme);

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

/// Render a single repository row (matching agent selection item style)
fn render_repository_row(
    frame: &mut Frame,
    item: &RepositoryDisplayItem,
    is_selected: bool,
    x: u16,
    y: u16,
    width: u16,
    theme: &Theme,
) {
    // Icon with appropriate styling
    let icon_char = item.icon.as_char();
    let icon_color = match item.icon {
        RepositoryIcon::Local => Color::Green,
        RepositoryIcon::Remote => Color::Blue,
        RepositoryIcon::Dirty => Color::Yellow,
        RepositoryIcon::Inaccessible => Color::Red,
        RepositoryIcon::Pinned => Color::Magenta,
        RepositoryIcon::Unknown => Color::Gray,
    };

    // Base style for selected/unselected state (matching agent selection)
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

    // Repository name with optional match highlighting
    let name_spans = if item.match_ranges.is_empty() || is_selected {
        vec![Span::styled(item.name.clone(), base_style)]
    } else {
        highlight_matches(&item.name, &item.match_ranges, theme)
    };

    // Branch indicator
    let branch_text = item.branch.as_ref().map(|b| format!(" ({})", b)).unwrap_or_default();
    let branch_style = if is_selected {
        base_style
    } else {
        Style::default().fg(theme.muted)
    };

    // Compose the line
    let mut spans = vec![icon_span];
    spans.extend(name_spans);
    spans.push(Span::styled(branch_text, branch_style));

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
        // (match_ranges may have been computed on a different field like path or url)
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
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::SystemTime;

    fn make_test_item(name: &str, _pinned: bool) -> RepositoryDisplayItem {
        RepositoryDisplayItem {
            id: name.to_string(),
            name: name.to_string(),
            path: format!("/path/to/{}", name),
            full_path: format!("/home/user/repos/{}", name),
            branch: Some("main".to_string()),
            remote_url: None,
            icon: RepositoryIcon::Local,
            is_selected: false,
            match_ranges: Vec::new(),
            last_accessed: SystemTime::now(),
            is_pinned: false,
        }
    }

    fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
        let area = buffer.area();
        (0..area.height)
            .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn test_highlight_matches_single_range() {
        let theme = Theme::default();
        let spans = highlight_matches("hello world", &[(6, 11)], &theme);
        assert_eq!(spans.len(), 2); // "hello " + "world"
    }

    #[test]
    fn test_highlight_matches_multiple_ranges() {
        let theme = Theme::default();
        let spans = highlight_matches("abc", &[(0, 1), (2, 3)], &theme);
        assert_eq!(spans.len(), 3); // "a" + "b" + "c"
    }

    #[test]
    fn test_make_test_item() {
        // Verify test helper works correctly
        let item = make_test_item("test-repo", false);
        assert_eq!(item.name, "test-repo");
        assert_eq!(item.branch, Some("main".to_string()));
    }

    #[test]
    fn repository_selector_renders_path_hint_message() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::default();
        let mut hit_registry = HitTestRegistry::new();
        let view_model = RepositorySelectorViewModel::default();

        terminal
            .draw(|frame| {
                let area = frame.area();
                render_repository_selector(frame, &view_model, area, &theme, &mut hit_registry);
            })
            .expect("draw repository selector");

        let rendered = buffer_text(terminal.backend().buffer());
        assert!(
            rendered.contains(REPOSITORY_PATH_HINT_MESSAGE),
            "expected repository selector hint in rendered buffer, got:\n{rendered}"
        );
    }

    #[test]
    fn repository_selector_renders_error_message_inline() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::default();
        let mut hit_registry = HitTestRegistry::new();
        let view_model = RepositorySelectorViewModel {
            error_message: Some("Repository path does not exist".to_string()),
            ..RepositorySelectorViewModel::default()
        };

        terminal
            .draw(|frame| {
                let area = frame.area();
                render_repository_selector(frame, &view_model, area, &theme, &mut hit_registry);
            })
            .expect("draw repository selector");

        let rendered = buffer_text(terminal.backend().buffer());
        assert!(
            rendered.contains("Repository path does not exist"),
            "expected repository selector error in rendered buffer, got:\n{rendered}"
        );
    }
}
