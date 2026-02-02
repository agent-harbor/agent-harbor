// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! View Layer - Pure Rendering and Presentation
//!
//! This module contains the Ratatui rendering code that transforms
//! ViewModel state into terminal widgets. The View layer is the final
//! step in the MVVM pipeline and should contain zero business logic.
//!
//! ## What Belongs Here:
//!
//! ✅ **Rendering Logic**: Ratatui widget creation and layout
//! ✅ **Visual Styling**: Colors, borders, spacing, typography
//! ✅ **Widget Composition**: Combining ViewModel data into UI layouts
//! ✅ **Terminal Drawing**: Converting widgets to terminal output
//! ✅ **Pure Functions**: ViewModel → Ratatui widgets transformations
//!
//! ## What Does NOT Belong Here:
//!
//! ❌ **Business Logic**: Any application behavior or state changes
//! ❌ **UI Events**: Key handling, mouse processing, input validation
//! ❌ **UI State**: Selection management, focus tracking, modal states
//! ❌ **Domain Logic**: Task operations, business rules, calculations
//!
//! ## Architecture Role:
//!
//! The View is the final, pure transformation layer:
//! 1. **Receives ViewModel** - Already prepared presentation data
//! 2. **Creates Ratatui widgets** - Terminal UI components
//! 3. **Handles layout** - Positioning, sizing, responsive design
//! 4. **Applies styling** - Colors, borders, visual hierarchy
//! 5. **Renders to terminal** - Final pixel output
//!
//! ## Design Principles:
//!
//! - **Pure Functions Only**: View functions should be deterministic and side-effect free
//! - **No State Mutations**: View never modifies ViewModel or Model state
//! - **Presentation Only**: Focus on visual appearance and user experience
//! - **Testable**: Rendering logic can be tested independently

use crate::view::autocomplete::{render_autocomplete, render_autocomplete_ghost};
use crate::view::colors::brighten_color;
use crate::view::draft_card;
use crate::view::header::render_agent_harbor_ascii_logo;
use crate::view::text_utils::sanitize_single_line;
use crate::view::{HitTestRegistry, Theme, ViewCache};
use crate::view_model::AgentActivityRow;
use crate::view_model::{DashboardFocusState, TaskCardType};
use crate::view_model::{
    DraftSaveState, TaskEntryViewModel, TaskExecutionFocusState, TaskExecutionViewModel,
};
use crate::view_model::{MouseAction, TaskCardTypeEnum, ViewModel};
// (no ah_core items needed at module scope)
use ah_domain_types::TaskState;
use ah_domain_types::task::ToolStatus;
use ratatui::{prelude::*, widgets::*};
use ratatui_image::StatefulImage;
use tracing::{debug, trace, warn};

// ============================================================================
// CONTROL CONSTANTS
// ============================================================================

/// Controls empty lines before/after filter bar
const DRAW_FILTER_BAR_SPACING: bool = true;
/// Controls whether to draw top/bottom caps on filter bar
const DRAW_FILTER_CAPS: bool = false;
/// Controls empty lines above/below caps (only effective when DRAW_FILTER_CAPS=true)
const DRAW_CAP_PADDING: bool = false;
/// Controls whether non-selected buttons use bold text
const BOLD_UNSELECTED_BUTTONS: bool = false;

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

/// Display item types (exact same as main.rs)
#[derive(Debug, Clone)]
enum DisplayItem {
    Task(String), // Task ID
    FilterBar,
    Spacer,
}

/// Button areas returned from render_task_card for hit testing
#[derive(Debug, Default)]
struct TaskCardButtons {
    pub info_button: Option<Rect>,
    pub stop_button: Option<Rect>,
    pub keep_button: Option<Rect>,
}

/// Helper to draw a string at a specific position with color
fn draw_string_at(frame: &mut Frame, x: u16, y: u16, s: &str, color: ratatui::style::Color) {
    for (i, ch) in s.chars().enumerate() {
        if let Some(cell) = frame.buffer_mut().cell_mut((x + i as u16, y)) {
            cell.set_char(ch);
            cell.set_fg(color);
        }
    }
}

fn render_header(
    frame: &mut Frame<'_>,
    area: Rect,
    _theme: &Theme,
    _view_model: &mut ViewModel,
    cache: &mut ViewCache,
    _hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Create padded content area within the header
    let content_area = if area.width >= 6 && area.height >= 4 {
        // Add padding: 1 line top/bottom, 2 columns left/right
        let vertical_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // Top padding
                Constraint::Min(1),    // Content area
                Constraint::Length(1), // Bottom padding
            ])
            .split(area);

        let middle_area = vertical_chunks[1];

        let horizontal_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(2), // Left padding
                Constraint::Min(1),    // Content area
                Constraint::Length(2), // Right padding
            ])
            .split(middle_area);

        horizontal_chunks[1]
    } else {
        // If area is too small, use the full area (no padding)
        area
    };

    // Try to render the logo as an image first using persisted protocol
    if let Some(protocol) = cache.logo_protocol.as_mut() {
        // Render the logo image using StatefulImage widget in the padded area
        let image_widget = StatefulImage::default();
        frame.render_stateful_widget(image_widget, content_area, protocol);

        // Check for encoding errors and log them (don't fail the whole UI)
        if let Some(Err(e)) = protocol.last_encoding_result() {
            // If image rendering fails, fall through to ASCII
            tracing::warn!("Image logo rendering failed: {}", e);
        } else {
            // Image rendered successfully, we're done
            return;
        }
    }

    // Fallback to ASCII logo
    render_agent_harbor_ascii_logo(frame, content_area);
}

/// Main rendering function - transforms ViewModel to Ratatui widgets
#[allow(clippy::needless_borrow)]
pub fn render(
    frame: &mut Frame<'_>,
    view_model: &mut ViewModel,
    cache: &mut ViewCache,
    hit_registry: &mut HitTestRegistry<MouseAction>,
    theme: &Theme,
) {
    let size = frame.area();

    // Clear interactive areas before rendering
    hit_registry.clear();

    // Sync cursor style from ViewModel to terminal
    cache.sync_cursor_style(view_model.cursor_style).unwrap_or_else(|e| {
        warn!("Failed to sync cursor style: {}", e);
    });

    // Background fill with theme color
    let bg = Paragraph::new("").style(Style::default().bg(theme.bg));
    frame.render_widget(bg, size);

    // Main layout (adaptive to terminal size)
    let min_header_height = 9;
    let min_tasks_height = 5;
    let footer_height = 1;
    let padding_height = 1;
    let min_total_height = min_header_height + min_tasks_height + footer_height + padding_height;

    let (header_height, tasks_height, footer_y, padding_y) = if size.height >= min_total_height {
        // Enough space for full layout
        (
            min_header_height,
            size.height - min_header_height - footer_height - padding_height,
            size.height - footer_height - padding_height,
            size.height - padding_height,
        )
    } else if size.height >= 10 {
        // Minimum viable layout
        let available = size.height - footer_height - padding_height;
        let header_actual = (available * 3 / 5).max(3); // 60% for header minimum 3
        let tasks_actual = available - header_actual;
        (
            header_actual,
            tasks_actual,
            size.height - footer_height - padding_height,
            size.height - padding_height,
        )
    } else {
        // Emergency layout for very small terminals
        (
            size.height.saturating_sub(2),
            0,
            size.height.saturating_sub(1),
            size.height,
        )
    };

    let main_layout = if size.height >= 3 {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(header_height),
                Constraint::Length(tasks_height),
                Constraint::Length(footer_height),
                Constraint::Length(padding_height),
            ])
            .split(size)
    } else {
        // Fallback for extremely small terminals
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(0),
                Constraint::Length(0),
                Constraint::Length(0),
            ])
            .split(size)
    };

    // Render header
    render_header(
        frame,
        main_layout[0],
        &theme,
        view_model,
        cache,
        hit_registry,
    );

    // Render tasks with screen edge padding (exact same as main.rs)
    let tasks_area_unpadded = main_layout[1];
    let tasks_area = if tasks_area_unpadded.width >= 6 {
        let horizontal_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(2), // Left padding
                Constraint::Min(1),    // Content area
                Constraint::Length(2), // Right padding
            ])
            .split(tasks_area_unpadded);
        horizontal_chunks[1]
    } else {
        tasks_area_unpadded
    };

    // Calculate filter bar height based on control variables
    let filter_bar_height = {
        let mut height = 1; // Middle line always present
        if DRAW_FILTER_CAPS {
            height += 2; // Top and bottom caps
        }
        if DRAW_CAP_PADDING && DRAW_FILTER_CAPS {
            height += 2; // Empty lines above and below
        }
        height
    };
    // === FIXED SECTION: Draft cards and filter bar (no scrolling) ===
    let mut fixed_items: Vec<(DisplayItem, Rect)> = Vec::new();
    let mut current_y = tasks_area.y;

    // Add draft cards to fixed section
    for card in &view_model.draft_cards {
        let item_height = card.height;
        if current_y.saturating_add(item_height) <= tasks_area.y.saturating_add(tasks_area.height) {
            let rect = Rect {
                x: tasks_area.x,
                y: current_y,
                width: tasks_area.width,
                height: item_height,
            };
            fixed_items.push((DisplayItem::Task(card.id.clone()), rect));
            current_y = current_y.saturating_add(item_height);

            // Add spacer after draft card
            if DRAW_FILTER_BAR_SPACING {
                let spacer_rect = Rect {
                    x: tasks_area.x,
                    y: current_y,
                    width: tasks_area.width,
                    height: 1,
                };
                fixed_items.push((DisplayItem::Spacer, spacer_rect));
                current_y = current_y.saturating_add(1);
            }
        }
    }

    // Add filter bar to fixed section
    if current_y.saturating_add(filter_bar_height) <= tasks_area.y.saturating_add(tasks_area.height)
    {
        let filter_rect = Rect {
            x: tasks_area.x,
            y: current_y,
            width: tasks_area.width,
            height: filter_bar_height,
        };
        fixed_items.push((DisplayItem::FilterBar, filter_rect));
        current_y = current_y.saturating_add(filter_bar_height);

        // Add spacer after filter bar
        if DRAW_FILTER_BAR_SPACING {
            let spacer_rect = Rect {
                x: tasks_area.x,
                y: current_y,
                width: tasks_area.width,
                height: 1,
            };
            fixed_items.push((DisplayItem::Spacer, spacer_rect));
            current_y = current_y.saturating_add(1);
        }
    }

    // === SCROLLABLE SECTION: Task cards only ===
    // The scrollable area starts after the fixed items
    let scrollable_area_y = current_y;
    let scrollable_area_height =
        tasks_area.y.saturating_add(tasks_area.height).saturating_sub(scrollable_area_y);

    // Update visible area height for scroll calculation (only the scrollable portion)
    view_model.visible_area_height = scrollable_area_height;

    // Always recalculate scroll offset to ensure focused item is visible
    // This handles both initial render and navigation
    view_model.update_scroll_offset();

    tracing::debug!(
        "Render: scrollable_area_y={}, scrollable_area_height={}, scroll_offset={}, focus={:?}",
        scrollable_area_y,
        scrollable_area_height,
        view_model.scroll_offset,
        view_model.focus_element
    );

    // Build scrollable task card items
    let mut scrollable_items: Vec<(DisplayItem, Rect)> = Vec::new();
    let mut content_y = 0u16; // Virtual Y position in scrollable content
    let scroll_offset = view_model.scroll_offset;
    let task_count = view_model.task_cards.len();

    for (idx, card) in view_model.task_cards.iter().enumerate() {
        if let Ok(card_guard) = card.lock() {
            let item_height = calculate_task_card_height(&card_guard);

            // Only render items that start at or after the scroll offset
            // (skip items that are partially or fully above the visible area)
            if content_y >= scroll_offset {
                // Calculate screen Y position within the scrollable area
                let relative_y = content_y.saturating_sub(scroll_offset);
                let screen_y = scrollable_area_y.saturating_add(relative_y);

                // Only add items that fit completely within the scrollable area bounds
                let scrollable_area_bottom =
                    scrollable_area_y.saturating_add(scrollable_area_height);
                if screen_y.saturating_add(item_height) <= scrollable_area_bottom {
                    let rect = Rect {
                        x: tasks_area.x,
                        y: screen_y,
                        width: tasks_area.width,
                        height: item_height,
                    };
                    scrollable_items.push((DisplayItem::Task(card_guard.task.id.clone()), rect));
                }
            }

            content_y = content_y.saturating_add(item_height);

            // Add spacer height (but don't render spacers that are scrolled past)
            if idx < task_count - 1 {
                if content_y >= scroll_offset {
                    let relative_y = content_y.saturating_sub(scroll_offset);
                    let screen_y = scrollable_area_y.saturating_add(relative_y);
                    let scrollable_area_bottom =
                        scrollable_area_y.saturating_add(scrollable_area_height);
                    if screen_y.saturating_add(1) <= scrollable_area_bottom {
                        let spacer_rect = Rect {
                            x: tasks_area.x,
                            y: screen_y,
                            width: tasks_area.width,
                            height: 1,
                        };
                        scrollable_items.push((DisplayItem::Spacer, spacer_rect));
                    }
                }
                content_y = content_y.saturating_add(1);
            }
        }
    }

    // Combine fixed and scrollable items for rendering
    let item_rects: Vec<(DisplayItem, Rect)> =
        fixed_items.into_iter().chain(scrollable_items).collect();

    // Render display items
    for (item, rect) in item_rects {
        match item {
            DisplayItem::Spacer => {
                frame.render_widget(
                    Paragraph::new("").style(Style::default().bg(theme.bg)),
                    rect,
                );
            }
            DisplayItem::FilterBar => {
                render_filter_bar(frame, rect, view_model, &theme, cache, hit_registry);
            }
            DisplayItem::Task(id) => {
                // Find and render the card using fast lookup
                if let Some(card_info) = view_model.find_task_card_info(id.as_str()) {
                    let (card_index, draft_layout, task_buttons) = match card_info.card_type {
                        TaskCardTypeEnum::Draft => {
                            let card = &view_model.draft_cards[card_info.index];
                            let is_selected = matches!(view_model.focus_element, DashboardFocusState::DraftTask(idx) if idx == card_info.index);
                            let layout = draft_card::render_draft_card(
                                frame,
                                rect,
                                card,
                                &theme,
                                is_selected,
                            );

                            // Update focused textarea rect for cursor positioning
                            if is_selected && card.focus_element == crate::view_model::task_entry::CardFocusElement::TaskDescription {
                                cache.update_focused_textarea_rect(layout.textarea);
                            }

                            // Store textarea area for autocomplete positioning
                            view_model.last_textarea_area = Some(layout.textarea);
                            (0, Some(layout), None) // Draft card is always at index 0
                        }
                        TaskCardTypeEnum::Task => {
                            if let Ok(card_guard) = view_model.task_cards[card_info.index].lock() {
                                let is_selected = matches!(view_model.focus_element, DashboardFocusState::ExistingTask(idx) if idx == card_info.index);
                                let buttons = render_task_card(
                                    frame,
                                    rect,
                                    &card_guard,
                                    &theme,
                                    is_selected,
                                    hit_registry,
                                    card_info.index,
                                );

                                (card_info.index + 1, None, Some(buttons)) // Task cards start at index 1 (after draft), return buttons for later registration
                            } else {
                                (card_info.index + 1, None, None)
                            }
                        }
                    };

                    // Add interactive area for the card (registered first so textarea/buttons can override)
                    hit_registry.register(rect, MouseAction::SelectCard(card_index));

                    // For task cards, register button hit areas AFTER SelectCard so they take precedence
                    if let Some(buttons) = task_buttons {
                        if let Some(info_area) = buttons.info_button {
                            // debug!(
                            //     "Registering INFO button hit area for task {} AFTER SelectCard: {:?}",
                            //     card_info.index, info_area
                            // );
                            hit_registry
                                .register(info_area, MouseAction::OpenTaskInfo(card_info.index));
                        }
                        if let Some(keep_area) = buttons.keep_button {
                            // debug!(
                            //     "Registering KEEP button hit area for task {} AFTER SelectCard: {:?}",
                            //     card_info.index, keep_area
                            // );
                            hit_registry
                                .register(keep_area, MouseAction::KeepTask(card_info.index));
                        }
                        if let Some(stop_area) = buttons.stop_button {
                            debug!(
                                "Registering STOP button hit area for task {} AFTER SelectCard: {:?}",
                                card_info.index, stop_area
                            );
                            hit_registry
                                .register(stop_area, MouseAction::StopTask(card_info.index));
                        }
                    }

                    // For draft cards, register textarea after card selection so it takes precedence
                    if let Some(layout) = draft_layout {
                        hit_registry.register(
                            layout.textarea,
                            MouseAction::FocusDraftTextarea(card_info.index),
                        );

                        // Register button hit regions after card and textarea so they take precedence
                        hit_registry.register(
                            layout.repository_button,
                            MouseAction::ActivateRepositoryModal,
                        );
                        hit_registry
                            .register(layout.branch_button, MouseAction::ActivateBranchModal);
                        hit_registry.register(layout.model_button, MouseAction::ActivateModelModal);
                        hit_registry.register(layout.go_button, MouseAction::LaunchTask);
                        hit_registry.register(
                            layout.advanced_options_button,
                            MouseAction::ActivateAdvancedOptionsModal,
                        );
                        // Debug: log registered hit regions
                        trace!("Registered button hit regions:");
                        trace!("  Repository: {:?}", layout.repository_button);
                        trace!("  Branch: {:?}", layout.branch_button);
                        trace!("  Model: {:?}", layout.model_button);
                        trace!("  Go: {:?}", layout.go_button);
                        trace!("  Advanced Options: {:?}", layout.advanced_options_button);
                    }
                }
            }
        }
    }

    // Render footer (only when no modal is open)
    if footer_y < size.height && view_model.modal_state == crate::view_model::ModalState::None {
        let footer_area = Rect {
            x: 0,
            y: footer_y,
            width: size.width,
            height: 1,
        };
        render_footer(frame, footer_area, view_model, &theme);
    }

    // Render bottom padding
    if padding_y < size.height {
        let padding_area = Rect {
            x: 0,
            y: padding_y,
            width: size.width,
            height: size.height - padding_y,
        };
        let padding = Paragraph::new("").style(Style::default().bg(theme.bg));
        frame.render_widget(padding, padding_area);
    }

    // Render autocomplete menu if textarea area is available
    if let (Some(area), Some(card)) = (
        view_model.last_textarea_area,
        view_model.draft_cards.first(),
    ) {
        if let Some(ghost) = view_model.autocomplete.ghost_state() {
            render_autocomplete_ghost(frame, area, &card.description, ghost, &theme);
        }
        render_autocomplete(
            view_model.autocomplete.menu_state(),
            frame,
            area,
            &card.description,
            &theme,
            theme.surface,
            hit_registry,
        );
    }

    // Set cursor position for focused textarea (Ratatui hides cursor by default each frame)
    use crate::view_model::DashboardFocusState;
    use crate::view_model::task_entry::CardFocusElement;

    // Check if a textarea is currently focused
    let textarea_focused = if let DashboardFocusState::DraftTask(idx) = view_model.focus_element {
        view_model
            .draft_cards
            .get(idx)
            .is_some_and(|card| card.focus_element == CardFocusElement::TaskDescription)
    } else {
        false
    };

    if textarea_focused {
        if let (Some(textarea_rect), Some(card)) = (
            cache.focused_textarea_rect,
            view_model.get_focused_draft_card(),
        ) {
            let (cursor_row, cursor_col) = card.description.cursor();

            // Calculate absolute screen position within the textarea
            // Account for any block borders/padding
            let inner_rect = card
                .description
                .block()
                .map(|block| block.inner(textarea_rect))
                .unwrap_or(textarea_rect);

            let cursor_x = inner_rect.x + cursor_col as u16;
            let cursor_y = inner_rect.y + cursor_row as u16;

            // Tell Ratatui to show the cursor at this position
            frame.set_cursor_position((cursor_x, cursor_y));
        }
    }
    // If no textarea is focused, Ratatui will hide the cursor by default
}

// Helper function to find the textarea area for a given card (needed for cursor positioning).
// Currently unused in production rendering; kept for forthcoming precise caret tracking work.
#[allow(dead_code)]
fn find_textarea_area_for_card(
    _view_model: &ViewModel,
    _card: &TaskEntryViewModel,
    tasks_area: Rect,
) -> Option<Rect> {
    // For draft cards, the textarea is positioned with left/right padding of 1
    // and starts after the top border + top padding
    // This is a simplified calculation - in a full implementation you'd track exact positions
    Some(Rect::new(
        tasks_area.x + 1,                   // Left padding
        tasks_area.y + 1,                   // Top border + top padding
        tasks_area.width.saturating_sub(2), // Left + right padding
        5, // Approximate visible lines - should match actual calculation
    ))
}

fn render_task_card(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskExecutionViewModel,
    theme: &Theme,
    is_selected: bool,
    _hit_registry: &mut HitTestRegistry<MouseAction>,
    _task_index: usize,
) -> TaskCardButtons {
    // Clear the area and set background
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

    let display_title = match card.card_type {
        TaskCardType::Active { .. } => {
            // Active cards just show the title
            if card.title.len() > 40 {
                format!("{}...", &card.title[..37])
            } else {
                card.title.clone()
            }
        }
        TaskCardType::Completed { .. } | TaskCardType::Merged { .. } => {
            // Completed/merged cards show checkmark + title
            let title = if card.title.len() > 35 {
                // Leave space for checkmark
                format!("{}...", &card.title[..32])
            } else {
                card.title.clone()
            };
            format!("✓ {}", title)
        }
    };

    let border_color = if is_selected {
        theme.primary
    } else {
        theme.dim_border
    };
    let border_style = Style::default().fg(border_color);

    // Render top border with integrated title box in single pass (three lines)
    // This follows the pattern from draft_card.rs to avoid overwrites
    let top_y = area.y;
    let main_y = area.y + 1;
    let bottom_y = area.y + 2;
    let border_fg = border_color;

    let mut x = area.x;

    // 1) Leading corner fragment
    // Top: "  "
    // Mid: "╭─"
    // Bot: "│ "
    draw_string_at(frame, x, top_y, "  ", border_fg);
    draw_string_at(frame, x, main_y, "╭─", border_fg);
    draw_string_at(frame, x, bottom_y, "│ ", border_fg);
    x += 2;

    // 2) Title box
    let title_width = crate::view::title_box::render_title_box_three_lines(
        frame,
        x,
        top_y,
        &display_title,
        border_fg,
        theme.text,
    );
    x += title_width;

    // 3) For active cards, render Stop button box on the right
    let is_active = matches!(
        card.task.state,
        TaskState::Queued
            | TaskState::Provisioning
            | TaskState::Running
            | TaskState::Pausing
            | TaskState::Paused
            | TaskState::Resuming
            | TaskState::Stopping
            | TaskState::Stopped
    );

    let mut buttons = TaskCardButtons::default();

    if is_active {
        // Build Info, Keep and Stop button control boxes
        let info_label = " Info ";
        let info_width = info_label.len();
        let info_box_width = info_width + 2; // top/bottom: ╭──────╮

        let keep_label = " Keep ";
        let keep_width = keep_label.len();
        let keep_box_width = keep_width + 2; // top/bottom: ╭──────╮

        // DEMO HACK: Stop button removed for completed tasks demo
        // let stop_label = " Stop ";
        // let stop_width = stop_label.len();
        // let stop_box_width = stop_width + 2; // top/bottom: ╭──────╮

        // Calculate remaining space between title and buttons
        // Need space for: info box + keep box + connectors + closing corner (Stop removed for demo)
        let total_buttons_width = info_box_width + keep_box_width + 2; // +2 for connectors (no Stop)
        let total_remaining =
            (area.width as usize).saturating_sub((x - area.x) as usize).saturating_sub(1);
        let separator_width = total_remaining.saturating_sub(total_buttons_width);

        // Render separator
        draw_string_at(frame, x, top_y, &" ".repeat(separator_width), border_fg);
        draw_string_at(frame, x, main_y, &"─".repeat(separator_width), border_fg);
        draw_string_at(frame, x, bottom_y, &" ".repeat(separator_width), border_fg);
        x += separator_width as u16;

        // Render Info button box (3 lines)
        let info_button_x = x;
        let info_style = Style::default().fg(theme.primary).add_modifier(Modifier::BOLD);

        // Top: ╭──────╮
        let info_top_cap = format!("╭{}╮", "─".repeat(info_width));
        draw_string_at(frame, x, top_y, &info_top_cap, border_fg);

        // Mid: ┤ Info ├
        draw_string_at(frame, x, main_y, "┤", border_fg);
        // Render Info label with styling
        for (i, ch) in info_label.chars().enumerate() {
            if let Some(cell) = frame.buffer_mut().cell_mut((x + 1 + i as u16, main_y)) {
                cell.set_char(ch);
                cell.set_style(info_style);
            }
        }
        draw_string_at(frame, x + 1 + info_width as u16, main_y, "├", border_fg);

        // Bot: ╰──────╯
        let info_bot_cap = format!("╰{}╯", "─".repeat(info_width));
        draw_string_at(frame, x, bottom_y, &info_bot_cap, border_fg);

        // Store Info button area for hit testing
        let info_rect = Rect {
            x: info_button_x,
            y: top_y,
            width: info_box_width as u16,
            height: 3,
        };
        // debug!("Created INFO button rect: {:?}", info_rect);
        buttons.info_button = Some(info_rect);

        x += info_box_width as u16;

        // Add connector between Info and Keep buttons
        draw_string_at(frame, x, main_y, "─", border_fg);
        x += 1;

        // Render Keep button box (3 lines)
        let keep_button_x = x;
        let keep_style = if matches!(card.focus_element, TaskExecutionFocusState::KeepButton) {
            Style::default().fg(theme.bg).bg(theme.success).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.success).add_modifier(Modifier::BOLD)
        };

        // Top: ╭──────╮
        let keep_top_cap = format!("╭{}╮", "─".repeat(keep_width));
        draw_string_at(frame, x, top_y, &keep_top_cap, border_fg);

        // Mid: ┤ Keep ├
        draw_string_at(frame, x, main_y, "┤", border_fg);
        // Render Keep label with styling
        for (i, ch) in keep_label.chars().enumerate() {
            if let Some(cell) = frame.buffer_mut().cell_mut((x + 1 + i as u16, main_y)) {
                cell.set_char(ch);
                cell.set_style(keep_style);
            }
        }
        draw_string_at(frame, x + 1 + keep_width as u16, main_y, "├", border_fg);

        // Bot: ╰──────╯
        let keep_bot_cap = format!("╰{}╯", "─".repeat(keep_width));
        draw_string_at(frame, x, bottom_y, &keep_bot_cap, border_fg);

        // Store Keep button area for hit testing
        let keep_rect = Rect {
            x: keep_button_x,
            y: top_y,
            width: keep_box_width as u16,
            height: 3,
        };
        // debug!("Created KEEP button rect: {:?}", keep_rect);
        buttons.keep_button = Some(keep_rect);

        x += keep_box_width as u16;

        // DEMO HACK: Stop button removed for completed tasks demo
        // Add connecting line to closing corner (directly after Keep button)
        draw_string_at(frame, x, main_y, "─", border_fg);
        x += 1;
    } else {
        // Not active - just render separator to the right edge
        let remaining =
            (area.width as usize).saturating_sub((x - area.x) as usize).saturating_sub(1);
        draw_string_at(frame, x, top_y, &" ".repeat(remaining), border_fg);
        draw_string_at(frame, x, main_y, &"─".repeat(remaining), border_fg);
        draw_string_at(frame, x, bottom_y, &" ".repeat(remaining), border_fg);
        x += remaining as u16;
    }

    // 4) Closing corner
    // Top: " "
    // Mid: "╮"
    // Bot: "│"
    draw_string_at(frame, x, top_y, " ", border_fg);
    draw_string_at(frame, x, main_y, "╮", border_fg);
    draw_string_at(frame, x, bottom_y, "│", border_fg);

    // Body area (content)
    let card_height = calculate_task_card_height(card);
    let body_height = card_height.saturating_sub(4); // 3 for top, 1 for bottom border
    let body_area = Rect {
        x: area.x,
        y: area.y + 3,
        width: area.width,
        height: body_height,
    };

    frame.render_widget(
        Block::default()
            .borders(Borders::LEFT | Borders::RIGHT)
            .border_style(border_style)
            .style(Style::default().bg(theme.bg)),
        body_area,
    );

    // Inner area with padding (1 column left/right, 1 row bottom)
    // body_area already has left/right borders, so we add padding inside those
    let inner_area = Rect {
        x: body_area.x + 1 + 1, // border + padding
        y: body_area.y,
        width: body_area.width.saturating_sub(2 + 2), // borders + padding
        height: body_area.height.saturating_sub(1),   // bottom padding
    };

    // Render card content based on state
    match card.task.state {
        // Map running/intermediate states to active card rendering
        TaskState::Queued
        | TaskState::Provisioning
        | TaskState::Running
        | TaskState::Pausing
        | TaskState::Paused
        | TaskState::Resuming
        | TaskState::Stopping
        | TaskState::Stopped => render_active_task_card(frame, inner_area, card, theme),
        // Map final states to completed card rendering
        TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
            render_completed_task_card(frame, inner_area, card, theme)
        }
        TaskState::Merged => render_completed_task_card(frame, inner_area, card, theme),
        TaskState::Draft => {} // Should not happen for task cards
    }

    // Bottom border
    let bottom_y = area.y + 3 + body_height;
    draw_string_at(frame, area.x, bottom_y, "╰", border_fg);
    draw_string_at(
        frame,
        area.x + 1,
        bottom_y,
        &"─".repeat(area.width.saturating_sub(2) as usize),
        border_fg,
    );
    draw_string_at(frame, area.x + area.width - 1, bottom_y, "╯", border_fg);

    buttons
}

/// Render active task card content (metadata and activity)
///
/// FOR DEMO: Now shows "working on [user's prompt]" instead of activity logs
fn render_active_task_card(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskExecutionViewModel,
    theme: &Theme,
) {
    // First line: metadata with running indicator
    let agents_text = if card.metadata.models.is_empty() {
        "No agents".to_string()
    } else if card.metadata.models.len() == 1 {
        format!(
            "{:?} (x{})",
            card.metadata.models[0].agent.software, card.metadata.models[0].count
        )
    } else {
        let agent_strings: Vec<String> = card
            .metadata
            .models
            .iter()
            .map(|model| format!("{:?} (x{})", model.agent.software, model.count))
            .collect();
        agent_strings.join(", ")
    };

    let title_line = Line::from(vec![
        Span::styled(
            "● ",
            Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
        ),
        Span::styled(&card.metadata.repository, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&card.metadata.branch, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&agents_text, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&card.metadata.timestamp, Style::default().fg(theme.muted)),
    ]);

    // FOR DEMO: Show "<task name> Completed" instead of working on
    let working_line = if let Some(description) = &card.description {
        // Sanitize and truncate the description to fit nicely in the card
        let clean_description = sanitize_single_line(description, Some(200));
        Line::from(vec![
            Span::styled("✅ ", Style::default().fg(theme.success)),
            Span::styled(
                clean_description,
                Style::default().fg(theme.text).add_modifier(Modifier::ITALIC),
            ),
            Span::styled(
                " Completed",
                Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled("✅ ", Style::default().fg(theme.success)),
            Span::styled(
                "Task Completed",
                Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
            ),
        ])
    };

    // DEMO HACK: Show completion status instead of cycling thoughts
    let thought_line_1 = Line::from(vec![
        Span::raw("   "), // Indent to align
        Span::styled("✓ ", Style::default().fg(theme.success)),
        Span::styled(
            "Build completed successfully",
            Style::default().fg(theme.muted),
        ),
    ]);
    let thought_line_2 = Line::from(vec![
        Span::raw("   "), // Indent to align
        Span::styled("✓ ", Style::default().fg(theme.success)),
        Span::styled("Test suite passed", Style::default().fg(theme.muted)),
    ]);
    let thought_line_3 = Line::from(vec![
        Span::raw("   "), // Indent to align
        Span::styled("✓ ", Style::default().fg(theme.success)),
        Span::styled(
            "Changes committed to repository",
            Style::default().fg(theme.muted),
        ),
    ]);

    // Build all_lines: title + separator + working message + 3 thoughts + padding to fill inner area
    let mut all_lines = vec![
        title_line,
        Line::from(""), // Empty separator line
        working_line,
        thought_line_1, // Add the cycling thought lines
        thought_line_2,
        thought_line_3,
        Line::from(""), // Spacing after thought lines
    ];

    // Pad with empty lines to fill the inner area (7 lines total)
    while all_lines.len() < 7 {
        all_lines.push(Line::from(""));
    }

    // Render all lines (7 lines to fill inner area)
    for (i, line) in all_lines.iter().enumerate() {
        let line_area = Rect {
            x: area.x,
            y: area.y + i as u16,
            width: area.width,
            height: 1,
        };
        let para = Paragraph::new(line.clone());
        frame.render_widget(para, line_area);
    }
}

/// Render active task card content with full activity logs (ORIGINAL VERSION - KEPT FOR REFERENCE)
///
/// This is the old implementation that showed agent logs and activity.
/// Commented out for demo purposes but kept for future use.
#[allow(dead_code)]
fn render_active_task_card_with_logs(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskExecutionViewModel,
    theme: &Theme,
) {
    // First line: metadata with running indicator
    let agents_text = if card.metadata.models.is_empty() {
        "No agents".to_string()
    } else if card.metadata.models.len() == 1 {
        format!(
            "{:?} (x{})",
            card.metadata.models[0].agent.software, card.metadata.models[0].count
        )
    } else {
        let agent_strings: Vec<String> = card
            .metadata
            .models
            .iter()
            .map(|model| format!("{:?} (x{})", model.agent.software, model.count))
            .collect();
        agent_strings.join(", ")
    };

    let title_line = Line::from(vec![
        Span::styled(
            "● ",
            Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
        ),
        Span::styled(&card.metadata.repository, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&card.metadata.branch, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&agents_text, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&card.metadata.timestamp, Style::default().fg(theme.muted)),
    ]);

    // Activity lines - display activity entries
    let activity_lines: Vec<Line> = if let TaskCardType::Active {
        activity_entries, ..
    } = &card.card_type
    {
        // Convert the activity entries to display lines (may be multiple lines per entry)
        let mut all_lines = Vec::new();

        // Debug: log the number of activity entries
        if !activity_entries.is_empty() {
            tracing::debug!(
                "Processing {} activity entries for task card",
                activity_entries.len()
            );
        }

        for entry in activity_entries.iter().rev().take(3).rev() {
            match entry {
                AgentActivityRow::AgentThought { thought } => {
                    // Debug: log raw thought before sanitization
                    // Use Unicode-aware character truncation to avoid panics on multi-byte chars
                    let thought_preview: String = thought.chars().take(100).collect();
                    tracing::trace!(
                        "AgentThought before sanitization (len={}): {:?}",
                        thought.len(),
                        thought_preview
                    );

                    // Sanitize thought text to remove escape sequences and control characters
                    // Use higher limit and only sanitize, don't truncate unless really long
                    let sanitized_thought = sanitize_single_line(thought, Some(500));

                    // Debug: log after sanitization
                    // Use Unicode-aware character truncation to avoid panics on multi-byte chars
                    let sanitized_preview: String = sanitized_thought.chars().take(100).collect();
                    tracing::trace!(
                        "AgentThought after sanitization (len={}): {:?}",
                        sanitized_thought.len(),
                        sanitized_preview
                    );

                    // Skip if sanitization resulted in empty/whitespace-only content
                    if sanitized_thought.trim().is_empty() {
                        tracing::warn!(
                            "Skipping AgentThought after sanitization resulted in empty content. Original length: {}",
                            thought.len()
                        );
                        continue;
                    }

                    all_lines.push(Line::from(vec![
                        Span::styled("💭", Style::default().fg(theme.muted)),
                        Span::raw(" "),
                        Span::styled(sanitized_thought, Style::default().fg(theme.text)),
                    ]));
                }
                AgentActivityRow::AgentEdit {
                    file_path,
                    lines_added,
                    lines_removed,
                    description,
                } => {
                    let desc = if let Some(desc) = description.as_ref() {
                        // Sanitize description that may contain escape sequences
                        // Keep full description, only truncate if extremely long
                        sanitize_single_line(desc, Some(300))
                    } else {
                        // Sanitize file path that may contain special characters
                        let clean_path = sanitize_single_line(file_path, Some(150));
                        format!(
                            "Modified {} (+{}, -{})",
                            clean_path, lines_added, lines_removed
                        )
                    };
                    all_lines.push(Line::from(vec![
                        Span::styled("📝", Style::default().fg(theme.accent)),
                        Span::raw(" "),
                        Span::styled(desc, Style::default().fg(theme.text)),
                    ]));
                }
                AgentActivityRow::ToolUse {
                    tool_name,
                    last_line,
                    completed,
                    status,
                    ..
                } => {
                    if *completed {
                        // Completed tool: show final result
                        let status_icon = match status {
                            ToolStatus::Completed => "✅",
                            ToolStatus::Failed => "❌",
                            ToolStatus::Started => "⚠", // Shouldn't happen for completed tools
                        };
                        let result_text = if let Some(line) = last_line.as_ref() {
                            // Sanitize tool output that may contain escape sequences
                            sanitize_single_line(line, Some(150))
                        } else {
                            "Completed".to_string()
                        };
                        // Sanitize tool name as well
                        let clean_tool_name = sanitize_single_line(tool_name, Some(50));
                        all_lines.push(Line::from(vec![
                            Span::styled(
                                status_icon,
                                Style::default().fg(match status {
                                    ToolStatus::Completed => theme.success,
                                    ToolStatus::Failed => theme.error,
                                    ToolStatus::Started => theme.warning,
                                }),
                            ),
                            Span::raw(" "),
                            Span::styled(
                                format!("{}: {}", clean_tool_name, result_text),
                                Style::default().fg(theme.text),
                            ),
                        ]));
                    } else if let Some(line) = last_line {
                        // Tool with output: show tool name + indented output (two lines)
                        let clean_tool_name = sanitize_single_line(tool_name, Some(50));
                        all_lines.push(Line::from(vec![
                            Span::styled("🔧", Style::default().fg(theme.primary)),
                            Span::raw(" "),
                            Span::styled(
                                format!("Tool usage: {}", clean_tool_name),
                                Style::default().fg(theme.text),
                            ),
                        ]));
                        // Sanitize tool output
                        let clean_output = sanitize_single_line(line, Some(150));
                        all_lines.push(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(clean_output, Style::default().fg(theme.text)),
                        ]));
                    } else {
                        // Tool just started: show tool name only
                        let clean_tool_name = sanitize_single_line(tool_name, Some(50));
                        all_lines.push(Line::from(vec![
                            Span::styled("🔧", Style::default().fg(theme.primary)),
                            Span::raw(" "),
                            Span::styled(
                                format!("Tool usage: {}", clean_tool_name),
                                Style::default().fg(theme.text),
                            ),
                        ]));
                    }
                }
                AgentActivityRow::AgentRead { file_path, range } => {
                    // Sanitize file path and range
                    let clean_path = sanitize_single_line(file_path, Some(80));
                    let desc = range
                        .as_ref()
                        .map(|r| {
                            let clean_range = sanitize_single_line(r, Some(30));
                            format!("Read {} ({})", clean_path, clean_range)
                        })
                        .unwrap_or_else(|| format!("Read {}", clean_path));
                    all_lines.push(Line::from(vec![
                        Span::styled("📖", Style::default().fg(theme.accent)),
                        Span::raw(" "),
                        Span::styled(desc, Style::default().fg(theme.text)),
                    ]));
                }
                AgentActivityRow::AgentDeleted {
                    file_path,
                    lines_removed,
                } => {
                    // Sanitize file path
                    let clean_path = sanitize_single_line(file_path, Some(80));
                    let desc = format!("Deleted {} (-{})", clean_path, lines_removed);
                    all_lines.push(Line::from(vec![
                        Span::styled("🗑", Style::default().fg(theme.error)),
                        Span::raw(" "),
                        Span::styled(desc, Style::default().fg(theme.text)),
                    ]));
                }
                AgentActivityRow::UserInput {
                    author, content, ..
                } => {
                    // Sanitize author and content
                    let clean_author = sanitize_single_line(author, Some(30));
                    let clean_content = sanitize_single_line(content, Some(120));
                    all_lines.push(Line::from(vec![
                        Span::styled("👤", Style::default().fg(theme.primary)),
                        Span::raw(" "),
                        Span::styled(
                            format!("{}: {}", clean_author, clean_content),
                            Style::default().fg(theme.text),
                        ),
                    ]));
                }
            }
        }
        all_lines
    } else {
        // Fallback for non-active cards (shouldn't happen)
        vec![Line::from(vec![
            Span::styled("❓", Style::default().fg(theme.muted)),
            Span::raw(" "),
            Span::styled("No activity data", Style::default().fg(theme.text)),
        ])]
    };

    // Build all_lines: title + separator + activity lines + spacing + padding to fill inner area
    let mut all_lines = vec![title_line, Line::from("")]; // Title + empty separator line

    // Add activity lines (up to 3)
    let activity_count = activity_lines.len().min(3);
    for line in activity_lines.iter().take(activity_count) {
        all_lines.push(line.clone());
    }

    // Add spacing line
    all_lines.push(Line::from(""));

    // Pad with empty lines to fill the inner area (9 - 2 = 7 lines total)
    while all_lines.len() < 7 {
        all_lines.push(Line::from(""));
    }

    // Render all lines (7 lines to fill inner area)
    for (i, line) in all_lines.iter().enumerate() {
        let line_area = Rect {
            x: area.x, // ACTIVE_TASK_LEFT_PADDING = 0
            y: area.y + i as u16,
            width: area.width,
            height: 1,
        };
        let para = Paragraph::new(line.clone());
        frame.render_widget(para, line_area);
    }
}

/// Calculate the summary of changes from activity entries
fn calculate_change_summary(activity: &[String]) -> String {
    // Simulate realistic file change summaries based on activity count
    match activity.len() {
        0 => "0 files changed".to_string(),
        1 => "1 file changed (+5 -2)".to_string(),
        2 => "2 files changed (+12 -3)".to_string(),
        3 => "3 files changed (+25 -8)".to_string(),
        4 => "4 files changed (+42 -15)".to_string(),
        5.. => "6 files changed (+78 -23)".to_string(),
    }
}

/// Calculate the appropriate height for a task card based on its content
fn calculate_task_card_height(card: &TaskExecutionViewModel) -> u16 {
    match card.card_type {
        TaskCardType::Active { .. } => 9, // Title + separator + 3 activity lines + 1 spacing + borders/padding
        TaskCardType::Completed { .. } => {
            // Add extra height if PR info is present
            // Card structure: 3 top rows (title box) + body rows + 1 bottom border
            // Body needs: metadata line (1) + optional PR line (1) + padding (1)
            if card.pr_info.is_some() {
                7 // 3 top + 2 content lines + 1 padding + 1 bottom = 7
            } else {
                5 // 3 top + 1 content line + 1 bottom = 5
            }
        }
        TaskCardType::Merged { .. } => 5, // Title + metadata + borders/padding
    }
}

/// Render completed/merged task card (exact same as main.rs TaskCard::render_completed_card)
fn render_completed_task_card(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskExecutionViewModel,
    theme: &Theme,
) {
    // Parse delivery indicators and apply proper colors
    let delivery_spans = if card.metadata.delivery_indicators.is_empty() {
        vec![Span::styled("⎇ br", Style::default().fg(theme.primary))]
    } else {
        card.metadata
            .delivery_indicators
            .split_whitespace()
            .flat_map(|indicator| match indicator {
                "⎇" => vec![
                    Span::styled("⎇", Style::default().fg(Color::Cyan)),
                    Span::raw(" "),
                ],
                "⇄" => vec![
                    Span::styled("⇄", Style::default().fg(Color::Yellow)),
                    Span::raw(" "),
                ],
                "✓" => vec![
                    Span::styled("✓", Style::default().fg(Color::Green)),
                    Span::raw(" "),
                ],
                _ => vec![Span::raw(indicator), Span::raw(" ")],
            })
            .collect::<Vec<_>>()
    };

    let agents_text = if card.metadata.models.is_empty() {
        "No agents".to_string()
    } else if card.metadata.models.len() == 1 {
        format!(
            "{:?} (x{})",
            card.metadata.models[0].agent.software, card.metadata.models[0].count
        )
    } else {
        let agent_strings: Vec<String> = card
            .metadata
            .models
            .iter()
            .map(|model| format!("{:?} (x{})", model.agent.software, model.count))
            .collect();
        agent_strings.join(", ")
    };

    // Calculate summary of changes
    let change_summary = calculate_change_summary(&card.task.activity);

    let metadata_line = Line::from(vec![
        Span::styled(&card.metadata.repository, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&card.metadata.branch, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&agents_text, Style::default().fg(theme.muted)),
        Span::raw(" • "),
        Span::styled(&card.metadata.timestamp, Style::default().fg(theme.muted)),
        Span::raw(" • "),
    ]);

    // Add delivery indicators
    let mut metadata_spans = metadata_line.spans;
    if !delivery_spans.is_empty() {
        metadata_spans.push(Span::raw(" • "));
        metadata_spans.extend(delivery_spans);
    }

    // Add summary of changes
    metadata_spans.push(Span::raw(" • "));
    metadata_spans.push(Span::styled(
        change_summary,
        Style::default().fg(theme.muted),
    ));

    let metadata_line = Line::from(metadata_spans);

    // Build content lines
    let mut lines = vec![metadata_line];

    // Add PR info line if available
    if let Some(pr_info) = &card.pr_info {
        let pr_line = Line::from(vec![
            Span::styled("🔗 PR #", Style::default().fg(theme.muted)),
            Span::styled(
                pr_info.pr_number.to_string(),
                Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
            ),
            Span::styled(": ", Style::default().fg(theme.muted)),
            Span::styled(
                &pr_info.pr_url,
                Style::default().fg(theme.primary).add_modifier(Modifier::UNDERLINED),
            ),
        ]);
        lines.push(pr_line);
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: true });

    frame.render_widget(paragraph, area);
}

fn render_filter_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &ViewModel,
    theme: &Theme,
    _cache: &mut ViewCache,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    let repo_label = "Repo: All".to_string(); // TODO: bind to view_model
    let status_label = "Status: All".to_string(); // TODO: bind to view_model
    let creator_label = "Creator: All".to_string(); // TODO: bind to view_model

    let is_separator_focused = matches!(
        view_model.focus_element,
        DashboardFocusState::FilterBarSeparator
            | DashboardFocusState::FilterBarLine
            | DashboardFocusState::Filter(_)
    );
    let border_color = if is_separator_focused {
        theme.primary
    } else {
        theme.border
    };
    let border_style = Style::default().fg(border_color);

    // Build filter boxes with inner padding (1 char on each side)
    // Returns: (width, label_span)
    let build_box = |label: &str, is_active: bool| -> (usize, Span) {
        let content_width = label.chars().count();
        let padded_width = content_width + 2; // inner padding

        let label_style = if is_active {
            // Use brightened version of the base color when active
            Style::default().fg(brighten_color(theme.text)).add_modifier(Modifier::BOLD)
        } else {
            // Non-active state: optionally bold based on constant
            let mut style = Style::default().fg(theme.text);
            if BOLD_UNSELECTED_BUTTONS {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        };

        let label_span = Span::styled(format!(" {} ", label), label_style);
        (padded_width, label_span)
    };

    // Determine which filter is active
    use crate::view_model::FilterControl;
    let active_filter = if let DashboardFocusState::Filter(filter) = view_model.focus_element {
        Some(filter)
    } else {
        None
    };

    let (repo_w, repo_span) = build_box(
        &repo_label,
        active_filter == Some(FilterControl::Repository),
    );
    let (status_w, status_span) =
        build_box(&status_label, active_filter == Some(FilterControl::Status));
    let (creator_w, creator_span) = build_box(
        &creator_label,
        active_filter == Some(FilterControl::Creator),
    );

    // Calculate positions - filters are right-aligned
    // Total width includes the box contents plus the connectors (┤│││├)
    let filters_width = repo_w + status_w + creator_w + 4; // +4 for ┤ │ │ ├
    let left_space = (area.width as usize).saturating_sub(filters_width);

    let label_text = " Existing Tasks ";
    let sep_width = left_space.saturating_sub(label_text.len() + 2 + 2); // +2 for leading ──

    // Line 0: top caps for "Existing Tasks" box and filter boxes
    // "Existing Tasks" box starts at position 2, filter boxes align with line 1
    let label_box_top = format!("╭{}╮", "─".repeat(label_text.len()));
    // Filter boxes in line 1 start at: 2 + 1 + 17 + 1 + (sep_width - 2) + 1 = 20 + sep_width
    let space_between = sep_width.saturating_sub(2);
    let top_line = format!(
        "  {}{}╭{}┬{}┬{}╮",
        label_box_top,
        " ".repeat(space_between),
        "─".repeat(repo_w),
        "─".repeat(status_w),
        "─".repeat(creator_w)
    );

    // Line 1: separator with "Existing Tasks" label on left, filter boxes on right
    // Left side: separator starts at edge, then "Existing Tasks" label (aligned with title box)
    // With CARD_HORIZONTAL_PADDING = 0, cards start at position 0: ╭─┤ Title
    // So we want: ──┤ Existing Tasks ├─ to align the ┤ at position 2 (after ──)
    let line1_spans = vec![
        Span::styled("──", border_style), // Leading separator (2 chars)
        Span::styled("┤", border_style),
        Span::styled(
            label_text,
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled("├", border_style),
        // Middle: separator to filters (shortened to make room for trailing separator)
        Span::styled("─".repeat(sep_width.saturating_sub(2)), border_style), // -2 to make room for trailing separator
        // Right side: filter boxes with proper separators
        Span::styled("┤", border_style),
        repo_span,
        Span::styled("│", border_style),
        status_span,
        Span::styled("│", border_style),
        creator_span,
        Span::styled("├", border_style),
        // Trailing separator (3 chars)
        Span::styled("───", border_style),
    ];

    // Line 2: bottom caps for "Existing Tasks" box and filter boxes
    let label_box_bottom = format!("╰{}╯", "─".repeat(label_text.len()));
    let bottom_line = format!(
        "  {}{}╰{}┴{}┴{}╯",
        label_box_bottom,
        " ".repeat(space_between),
        "─".repeat(repo_w),
        "─".repeat(status_w),
        "─".repeat(creator_w)
    );

    // Build the lines based on control variables
    let mut lines = Vec::new();

    if DRAW_CAP_PADDING && DRAW_FILTER_CAPS {
        lines.push(Line::from("")); // Empty line above
    }

    if DRAW_FILTER_CAPS {
        lines.push(Line::from(Span::styled(top_line, border_style)));
    }

    lines.push(Line::from(line1_spans));

    if DRAW_FILTER_CAPS {
        lines.push(Line::from(Span::styled(bottom_line, border_style)));
    }

    if DRAW_CAP_PADDING && DRAW_FILTER_CAPS {
        lines.push(Line::from("")); // Empty line below
    }

    frame.render_widget(Paragraph::new(Text::from(lines)), area);

    hit_registry.register(area, MouseAction::SelectFilterBarLine);
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, view_model: &ViewModel, theme: &Theme) {
    let mut footer_area = area;
    if area.width >= 4 {
        let horizontal_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(2), Constraint::Min(1)])
            .split(area);
        footer_area = horizontal_chunks[1];
    }

    let mut spans: Vec<Span> = Vec::new();
    let bullet = " • ";

    // Get shortcuts from view_model and render them
    for (index, shortcut) in view_model.footer.shortcuts.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                bullet.to_string(),
                Style::default().fg(theme.muted),
            ));
        }

        // Get display strings for the shortcut
        let display_strings = shortcut.display_strings();
        let key_display = if display_strings.is_empty() {
            "?".to_string()
        } else {
            display_strings[0].clone()
        };

        // Style based on operation type
        let style = match shortcut.operation {
            crate::settings::KeyboardOperation::MoveToNextLine
            | crate::settings::KeyboardOperation::MoveToPreviousLine => theme.text_style(),
            crate::settings::KeyboardOperation::IndentOrComplete
            | crate::settings::KeyboardOperation::OpenNewLine
            | crate::settings::KeyboardOperation::ActivateCurrentItem => theme.success_style(),
            crate::settings::KeyboardOperation::DeleteCharacterBackward
            | crate::settings::KeyboardOperation::DeleteToBeginningOfLine => theme.error_style(),
            _ => theme.warning_style(),
        };

        spans.push(Span::styled(key_display, theme.primary_style()));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            shortcut.operation.english_description().to_string(),
            style,
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        footer_area,
    );
}

/// Format a DraftSaveState for display.
/// Currently unused; retained for future status footer enhancements.
#[allow(dead_code)]
fn format_save_state(state: &DraftSaveState) -> String {
    match state {
        DraftSaveState::Unsaved => "Unsaved".to_string(),
        DraftSaveState::Saving => "Saving...".to_string(),
        DraftSaveState::Saved => "Saved".to_string(),
        DraftSaveState::Error => "Error".to_string(),
    }
}
