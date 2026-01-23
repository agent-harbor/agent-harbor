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

use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, Padding, Paragraph};

use super::Theme;
use crate::view::HitTestRegistry;
use crate::view_model::{
    MouseAction, RepositoryDisplayItem, RepositoryIcon, RepositorySelectorViewModel,
};

/// Render the repository selector modal
///
/// This renders a centered modal overlay with the repository list,
/// search input, and navigation hints.
pub fn render_repository_selector(
    frame: &mut Frame,
    view_model: &RepositorySelectorViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Calculate modal dimensions (centered, responsive to terminal size)
    let modal_width = (area.width as f32 * 0.7).clamp(40.0, 80.0) as u16;
    let modal_height = (area.height as f32 * 0.7).clamp(10.0, 30.0) as u16;

    let modal_x = (area.width.saturating_sub(modal_width)) / 2;
    let modal_y = (area.height.saturating_sub(modal_height)) / 2;

    let modal_area = Rect::new(modal_x, modal_y, modal_width, modal_height);

    // Clear the modal area
    frame.render_widget(Clear, modal_area);

    // Render modal container
    let modal_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .title(" Select Repository ")
        .title_style(Style::default().fg(theme.primary).add_modifier(Modifier::BOLD))
        .padding(Padding::horizontal(1));

    let inner_area = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    // Layout: search input at top, list in middle, hints at bottom
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Search input
            Constraint::Min(3),    // Repository list
            Constraint::Length(2), // Status/hints
        ])
        .split(inner_area);

    // Render search input
    render_search_input(frame, view_model, chunks[0], theme);

    // Render repository list
    render_repository_list(frame, view_model, chunks[1], theme, hit_registry);

    // Render status/hints bar
    render_hints_bar(frame, view_model, chunks[2], theme);
}

/// Render the search input field
fn render_search_input(
    frame: &mut Frame,
    view_model: &RepositorySelectorViewModel,
    area: Rect,
    theme: &Theme,
) {
    let search_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .title(" 🔍 Search ");

    let inner = search_block.inner(area);
    frame.render_widget(search_block, area);

    let search_text = if view_model.search_query.is_empty() {
        Span::styled("Type to search...", Style::default().fg(theme.muted))
    } else {
        Span::styled(&view_model.search_query, Style::default().fg(theme.text))
    };

    let search_paragraph = Paragraph::new(search_text);
    frame.render_widget(search_paragraph, inner);
}

/// Render the repository list with virtual scrolling
fn render_repository_list(
    frame: &mut Frame,
    view_model: &RepositorySelectorViewModel,
    area: Rect,
    theme: &Theme,
    _hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    if view_model.is_loading {
        let loading = Paragraph::new("Loading repositories...")
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Center);
        frame.render_widget(loading, area);
        return;
    }

    if view_model.filtered_repositories.is_empty() {
        let empty_msg = if view_model.all_repositories.is_empty() {
            "No repositories in catalog. Use 'ah repo scan' to discover repositories."
        } else {
            "No repositories match your search."
        };
        let empty = Paragraph::new(empty_msg)
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Center);
        frame.render_widget(empty, area);
        return;
    }

    // Build list items for visible range
    let visible_items = view_model.get_visible_items();
    let list_items: Vec<ListItem> = visible_items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let actual_index = view_model.scroll_offset + i;
            let is_selected = actual_index == view_model.selected_index;
            render_repository_item(item, is_selected, theme)
        })
        .collect();

    let list = List::new(list_items);
    frame.render_widget(list, area);

    // Render scrollbar indicator if needed
    if view_model.filtered_repositories.len() > view_model.visible_count {
        render_scrollbar(frame, view_model, area, theme);
    }
}

/// Render a single repository list item
fn render_repository_item(
    item: &RepositoryDisplayItem,
    is_selected: bool,
    theme: &Theme,
) -> ListItem<'static> {
    // Icon with appropriate styling
    let icon_char = item.icon.as_char();
    let icon_style = match item.icon {
        RepositoryIcon::Local => Style::default().fg(Color::Green),
        RepositoryIcon::Remote => Style::default().fg(Color::Blue),
        RepositoryIcon::Dirty => Style::default().fg(Color::Yellow),
        RepositoryIcon::Inaccessible => Style::default().fg(Color::Red),
        RepositoryIcon::Pinned => Style::default().fg(Color::Magenta),
        RepositoryIcon::Unknown => Style::default().fg(Color::Gray),
    };

    // Build name with optional match highlighting
    let name_spans = if item.match_ranges.is_empty() {
        vec![Span::styled(
            item.name.clone(),
            if is_selected {
                Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text)
            },
        )]
    } else {
        highlight_matches(&item.name, &item.match_ranges, is_selected, theme)
    };

    // Branch indicator
    let branch_text = item.branch.as_ref().map(|b| format!(" ({})", b)).unwrap_or_default();

    // Compose the line
    let mut spans = vec![Span::styled(format!("{} ", icon_char), icon_style)];
    spans.extend(name_spans);
    spans.push(Span::styled(branch_text, Style::default().fg(theme.muted)));

    // Add selection indicator
    let prefix = if is_selected { "▸ " } else { "  " };

    let line_style = if is_selected {
        Style::default().bg(theme.surface)
    } else {
        Style::default()
    };

    let mut final_spans = vec![Span::styled(prefix, line_style)];
    final_spans.extend(spans);

    ListItem::new(Line::from(final_spans)).style(line_style)
}

/// Highlight matched characters in text
fn highlight_matches(
    text: &str,
    ranges: &[(usize, usize)],
    is_selected: bool,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut last_end = 0;

    let normal_style = if is_selected {
        Style::default().fg(theme.primary)
    } else {
        Style::default().fg(theme.text)
    };

    let highlight_style = Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD);

    for &(start, end) in ranges {
        // Add non-matched text before this range
        if start > last_end {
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
    if last_end < text.len() {
        spans.push(Span::styled(text[last_end..].to_string(), normal_style));
    }

    spans
}

/// Render a simple scrollbar indicator
fn render_scrollbar(
    frame: &mut Frame,
    view_model: &RepositorySelectorViewModel,
    area: Rect,
    theme: &Theme,
) {
    let total = view_model.filtered_repositories.len();
    let visible = view_model.visible_count;
    let offset = view_model.scroll_offset;

    if total <= visible || area.height < 3 {
        return;
    }

    // Calculate scrollbar position
    let scrollbar_height = area.height.saturating_sub(2) as usize;
    let thumb_height = ((visible as f32 / total as f32) * scrollbar_height as f32)
        .max(1.0)
        .min(scrollbar_height as f32) as usize;
    let thumb_pos = ((offset as f32 / (total - visible) as f32)
        * (scrollbar_height - thumb_height) as f32) as usize;

    // Render scrollbar track on the right edge
    let scrollbar_x = area.x + area.width.saturating_sub(1);

    for i in 0..scrollbar_height {
        let y = area.y + 1 + i as u16;
        let char = if i >= thumb_pos && i < thumb_pos + thumb_height {
            "█"
        } else {
            "░"
        };
        let style = Style::default().fg(theme.muted);

        if y < area.y + area.height {
            frame.render_widget(
                Paragraph::new(char).style(style),
                Rect::new(scrollbar_x, y, 1, 1),
            );
        }
    }
}

/// Render the hints/status bar at the bottom
fn render_hints_bar(
    frame: &mut Frame,
    view_model: &RepositorySelectorViewModel,
    area: Rect,
    theme: &Theme,
) {
    let count_text = format!(
        "{}/{} repositories",
        view_model.filtered_count(),
        view_model.total_count()
    );

    let hints = [
        ("↑↓", "Navigate"),
        ("Enter", "Select"),
        ("Esc", "Cancel"),
        ("F5", "Refresh"),
    ];

    let hints_text: String =
        hints.iter().map(|(key, action)| format!("{}: {} ", key, action)).collect();

    let layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);

    // Left: count
    let count = Paragraph::new(count_text)
        .style(Style::default().fg(theme.muted))
        .alignment(Alignment::Left);
    frame.render_widget(count, layout[0]);

    // Right: hints
    let hints_widget = Paragraph::new(hints_text)
        .style(Style::default().fg(theme.muted))
        .alignment(Alignment::Right);
    frame.render_widget(hints_widget, layout[1]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn make_test_item(name: &str, pinned: bool) -> RepositoryDisplayItem {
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
            is_pinned: pinned,
        }
    }

    #[test]
    fn test_highlight_matches_single_range() {
        let theme = Theme::default();
        let spans = highlight_matches("hello world", &[(6, 11)], false, &theme);
        assert_eq!(spans.len(), 2); // "hello " + "world"
    }

    #[test]
    fn test_highlight_matches_multiple_ranges() {
        let theme = Theme::default();
        let spans = highlight_matches("abc", &[(0, 1), (2, 3)], false, &theme);
        assert_eq!(spans.len(), 3); // "a" + "b" + "c"
    }

    #[test]
    fn test_render_repository_item_basic() {
        let theme = Theme::default();
        let item = make_test_item("test-repo", false);
        let list_item = render_repository_item(&item, false, &theme);
        // Verify rendering completes without panic and returns a valid ListItem
        // The ListItem type doesn't expose its internal state for inspection,
        // so we verify by ensuring the function completes successfully
        let _ = list_item;
    }

    #[test]
    fn test_render_repository_item_selected() {
        let theme = Theme::default();
        let item = make_test_item("test-repo", false);
        let list_item = render_repository_item(&item, true, &theme);
        // Verify rendering with selection state completes without panic
        // Selected items should have different styling (handled internally)
        let _ = list_item;
    }
}
