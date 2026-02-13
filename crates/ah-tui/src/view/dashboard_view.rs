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
use crate::view::{HitTestRegistry, Theme, ViewCache};
use crate::view_model::AgentActivityRow;
use crate::view_model::task_execution::{
    ArenaOutcome, format_elapsed, format_elapsed_into, format_tokens, format_tokens_into,
};
use crate::view_model::{DashboardFocusState, TaskCardType};
use crate::view_model::{
    DraftSaveState, TaskEntryViewModel, TaskExecutionFocusState, TaskExecutionViewModel,
};
use crate::view_model::{MouseAction, ViewModel};
// (no ah_core items needed at module scope)
use ah_domain_types::TaskState;
use ratatui::{prelude::*, widgets::*};
use ratatui_image::StatefulImage;
use unicode_width::UnicodeWidthStr;

// ============================================================================
// CONTROL CONSTANTS
// ============================================================================

/// Controls empty lines before/after filter bar
const DRAW_FILTER_BAR_SPACING: bool = false;
/// Controls whether to draw top/bottom caps on filter bar
const DRAW_FILTER_CAPS: bool = false;
/// Controls empty lines above/below caps (only effective when DRAW_FILTER_CAPS=true)
const DRAW_CAP_PADDING: bool = false;
/// Controls whether non-selected buttons use bold text
const BOLD_UNSELECTED_BUTTONS: bool = false;

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

fn render_header(
    frame: &mut Frame<'_>,
    area: Rect,
    _theme: &Theme,
    _view_model: &mut ViewModel,
    cache: &mut ViewCache,
    _hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }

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

    // Clear derived per-frame layout state.
    view_model.last_textarea_area = None;
    view_model.last_rendered_task_card_areas.clear();
    cache.clear_focused_textarea_rect();

    // NOTE: sync_cursor_style is intentionally NOT called here. It writes
    // directly to stdout, which would bypass ratatui's double-buffer diff
    // mechanism inside terminal.draw(). The cursor style is synced in
    // refresh_ui() *after* terminal.draw() completes but still inside the
    // synchronized update window.

    // Clear all cell content AND style first. The `Clear` widget calls
    // `cell.reset()` on every cell, wiping both the character and the style.
    // A plain `Paragraph::new("")` only sets the background style without
    // clearing existing cell content, which causes stale characters from
    // previous frames to bleed through (screen tearing).
    frame.render_widget(Clear, size);
    // Re-apply the background color on top of the cleared cells.
    let bg = Block::default().style(Style::default().bg(theme.bg));
    frame.render_widget(bg, size);

    // Main layout (adaptive to terminal size)
    let min_header_height = 0;
    let min_tasks_height = 5;
    let footer_height = 1;
    let padding_height = 0;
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
    // Render tasks (draft + filter bar + grid of existing tasks).
    let tasks_area = main_layout[1];
    render_tasks_grid(frame, tasks_area, view_model, cache, hit_registry, theme);

    // Render footer (only when no modal is open)
    if footer_y < size.height && view_model.modal_state == crate::view_model::ModalState::None {
        let footer_area = Rect {
            x: 0,
            y: footer_y,
            width: size.width,
            height: 1,
        };
        render_footer(frame, footer_area, view_model, &theme, cache);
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

// =============================================================================
// GRID TASKS LAYOUT
// =============================================================================

#[derive(Debug, Clone, Copy)]
struct GridGeometry {
    columns: u16,
    rows: u16,
    card_widths: [u16; 4],
    card_height: u16,
    h_gap: u16,
    v_gap: u16,
}

fn compute_task_grid_geometry(area: Rect) -> GridGeometry {
    // UX: full-screen 2×4 grid — up to eight agent cards fill the entire viewport.
    // Scrolling/paging shows additional tasks beyond the visible page.
    const MAX_COLUMNS: u16 = 2;
    const MAX_ROWS: u16 = 4;
    const MIN_CARD_WIDTH: u16 = 34;
    const H_GAP: u16 = 2;
    const V_GAP: u16 = 1;

    let mut columns = 1;
    for candidate in 2..=MAX_COLUMNS {
        let required = candidate
            .saturating_mul(MIN_CARD_WIDTH)
            .saturating_add((candidate - 1).saturating_mul(H_GAP));
        if required <= area.width {
            columns = candidate;
        }
    }

    let columns = columns.clamp(1, MAX_COLUMNS);
    let total_gap = (columns - 1).saturating_mul(H_GAP);
    let available = area.width.saturating_sub(total_gap);
    let base = available / columns;
    let remainder = available % columns;

    let mut widths = [0u16; 4];
    for col in 0..columns {
        widths[col as usize] = base + if col < remainder { 1 } else { 0 };
    }

    // Card height is computed dynamically so up to four rows plus gaps
    // fill the entire available height. A minimum of 4 ensures there is at
    // least room for the border + header + one content line.
    const MIN_CARD_HEIGHT: u16 = 4;
    let total_v_gaps = MAX_ROWS.saturating_sub(1).saturating_mul(V_GAP);
    let card_height = (area.height.saturating_sub(total_v_gaps) / MAX_ROWS).max(MIN_CARD_HEIGHT);

    let rows = if card_height == 0 {
        0
    } else {
        // Max rows such that rows*card_height + (rows-1)*V_GAP <= area.height.
        area.height.saturating_add(V_GAP) / (card_height.saturating_add(V_GAP))
    };
    let rows = rows.min(MAX_ROWS);

    GridGeometry {
        columns,
        rows,
        card_widths: widths,
        card_height,
        h_gap: H_GAP,
        v_gap: V_GAP,
    }
}

fn grid_cell_rect(area: Rect, geom: GridGeometry, row: u16, col: u16) -> Rect {
    let mut x = area.x;
    for i in 0..col {
        x = x.saturating_add(geom.card_widths[i as usize]);
        x = x.saturating_add(geom.h_gap);
    }

    let y = area
        .y
        .saturating_add(row.saturating_mul(geom.card_height.saturating_add(geom.v_gap)));

    Rect {
        x,
        y,
        width: geom.card_widths[col as usize],
        height: geom.card_height,
    }
}

fn render_tasks_grid(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &mut ViewModel,
    cache: &mut ViewCache,
    hit_registry: &mut HitTestRegistry<MouseAction>,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    // Clear the entire tasks area before rendering to prevent stale content
    // in gap regions (H_GAP, V_GAP) and cells left over from layout
    // transitions (e.g., draft card visibility toggling). Each card renders
    // its own content on top, so this clear is purely preventive.
    frame.render_widget(Clear, area);
    let area_bg = Block::default().style(Style::default().bg(theme.bg));
    frame.render_widget(area_bg, area);

    // Layout:
    // - Optional draft cards.
    // - Filter bar (always, if there is space).
    // - Grid of existing task cards.
    let has_tasks = !view_model.task_cards.is_empty();
    let max_y = area.y.saturating_add(area.height);
    let focused_task_idx = match view_model.focus_element {
        DashboardFocusState::ExistingTask(idx) | DashboardFocusState::TaskCard(idx) => Some(idx),
        _ => None,
    };

    // Keep the draft section visible while navigating "at the top" of the dashboard.
    // Once the focused task would require a grid row scroll, we collapse drafts so the
    // task list can take the full viewport.
    let keep_drafts_for_task_focus = focused_task_idx.is_some_and(|task_idx| {
        let mut preview_cursor_y = area.y;
        for card in &view_model.draft_cards {
            if preview_cursor_y >= max_y {
                break;
            }
            let height = card.height.min(max_y.saturating_sub(preview_cursor_y));
            preview_cursor_y = preview_cursor_y.saturating_add(height);
            if DRAW_FILTER_BAR_SPACING {
                preview_cursor_y = preview_cursor_y.saturating_add(1);
            }
        }

        if preview_cursor_y < max_y {
            preview_cursor_y = preview_cursor_y.saturating_add(1);
            if DRAW_FILTER_BAR_SPACING {
                preview_cursor_y = preview_cursor_y.saturating_add(1);
            }
        }

        let preview_grid = Rect {
            x: area.x,
            y: preview_cursor_y,
            width: area.width,
            height: max_y.saturating_sub(preview_cursor_y),
        };
        let preview_geom = compute_task_grid_geometry(preview_grid);
        let preview_columns = preview_geom.columns.max(1) as usize;
        let preview_rows = preview_geom.rows as usize;
        preview_rows > 0 && (task_idx / preview_columns) < preview_rows
    });

    let keep_drafts_visible_at_top = has_tasks
        && view_model.scroll_offset == 0
        && match view_model.focus_element {
            DashboardFocusState::FilterBarSeparator
            | DashboardFocusState::FilterBarLine
            | DashboardFocusState::Filter(_) => true,
            DashboardFocusState::ExistingTask(_) | DashboardFocusState::TaskCard(_) => {
                keep_drafts_for_task_focus
            }
            _ => false,
        };
    let show_drafts = !has_tasks
        || matches!(
            view_model.focus_element,
            DashboardFocusState::DraftTask(_)
                | DashboardFocusState::RepositoryButton
                | DashboardFocusState::BranchButton
                | DashboardFocusState::ModelButton
        )
        || keep_drafts_visible_at_top;

    let mut cursor_y = area.y;

    if show_drafts {
        for (draft_idx, card) in view_model.draft_cards.iter().enumerate() {
            if cursor_y >= max_y {
                break;
            }

            let height = card.height.min(max_y.saturating_sub(cursor_y));
            let rect = Rect {
                x: area.x,
                y: cursor_y,
                width: area.width,
                height,
            };

            let is_selected = matches!(view_model.focus_element, DashboardFocusState::DraftTask(idx) if idx == draft_idx);
            let layout = draft_card::render_draft_card_with_visibility(
                frame,
                rect,
                card,
                theme,
                is_selected,
                view_model.branch_modal_entry_enabled(),
                view_model.advanced_options_modal_entry_enabled(),
            );

            if is_selected
                && card.focus_element
                    == crate::view_model::task_entry::CardFocusElement::TaskDescription
            {
                cache.update_focused_textarea_rect(layout.textarea);
            }
            view_model.last_textarea_area = Some(layout.textarea);

            // Keep mouse selection semantics consistent with ViewModel::perform_mouse_action:
            // index 0 selects the primary draft card; tasks are offset by +1.
            hit_registry.register(rect, MouseAction::SelectCard(0));
            hit_registry.register(layout.textarea, MouseAction::FocusDraftTextarea(draft_idx));
            hit_registry.register(layout.arena_mode_button, MouseAction::ToggleArenaMode);
            hit_registry.register(
                layout.repository_button,
                MouseAction::ActivateRepositoryModal,
            );
            if view_model.branch_modal_entry_enabled() {
                hit_registry.register(layout.branch_button, MouseAction::ActivateBranchModal);
            }
            hit_registry.register(layout.model_button, MouseAction::ActivateModelModal);
            hit_registry.register(
                layout.opponent_model_button,
                MouseAction::ActivateOpponentModelModal,
            );
            hit_registry.register(layout.go_button, MouseAction::LaunchTask);
            if view_model.advanced_options_modal_entry_enabled() {
                hit_registry.register(
                    layout.advanced_options_button,
                    MouseAction::ActivateAdvancedOptionsModal,
                );
            }

            cursor_y = cursor_y.saturating_add(height);
            if DRAW_FILTER_BAR_SPACING {
                cursor_y = cursor_y.saturating_add(1);
            }
        }
    }

    // Render filter bar (1 line).
    if cursor_y < max_y {
        let filter_rect = Rect {
            x: area.x,
            y: cursor_y,
            width: area.width,
            height: 1,
        };
        render_filter_bar(frame, filter_rect, view_model, theme, cache, hit_registry);
        cursor_y = cursor_y.saturating_add(1);
        if DRAW_FILTER_BAR_SPACING {
            cursor_y = cursor_y.saturating_add(1);
        }
    }

    let grid_area = Rect {
        x: area.x,
        y: cursor_y,
        width: area.width,
        height: max_y.saturating_sub(cursor_y),
    };

    let geom = compute_task_grid_geometry(grid_area);
    view_model.task_grid_columns = geom.columns.max(1);
    let capacity = (geom.columns as usize).saturating_mul(geom.rows as usize);

    // Update layout hints for the ViewModel (used for debugging and future scrollbars).
    view_model.visible_area_height = grid_area.height;

    if capacity == 0 || view_model.task_cards.is_empty() {
        view_model.total_content_height = 0;
        view_model.needs_scrollbar = false;
        view_model.scroll_offset = 0;
        view_model.task_list_max_row_offset = 0;
        return;
    }

    let focused_task_idx = match view_model.focus_element {
        DashboardFocusState::ExistingTask(idx) | DashboardFocusState::TaskCard(idx) => Some(idx),
        _ => None,
    };

    let total_tasks = view_model.task_cards.len();
    let columns = geom.columns.max(1) as usize;
    let rows = geom.rows as usize;

    let total_rows = total_tasks.div_ceil(columns);
    let max_row_offset = total_rows.saturating_sub(rows);
    view_model.task_list_max_row_offset = u16::try_from(max_row_offset).unwrap_or(u16::MAX);

    // `scroll_offset` is a row offset (not a task index) so we can scroll smoothly by row in the grid.
    let mut row_offset = (view_model.scroll_offset as usize).min(max_row_offset);

    if view_model.task_list_follow_focus {
        if let Some(focused_task_idx) = focused_task_idx {
            let focused_row = focused_task_idx / columns;
            if focused_row < row_offset {
                row_offset = focused_row;
            } else if focused_row >= row_offset.saturating_add(rows) && rows > 0 {
                row_offset = focused_row.saturating_sub(rows.saturating_sub(1));
            }
            row_offset = row_offset.min(max_row_offset);
        }
    }

    view_model.scroll_offset = u16::try_from(row_offset).unwrap_or(u16::MAX);

    let total_rows_u16 = u16::try_from(total_rows).unwrap_or(u16::MAX);
    view_model.total_content_height = total_rows_u16
        .saturating_mul(geom.card_height)
        .saturating_add(total_rows_u16.saturating_sub(1).saturating_mul(geom.v_gap));
    view_model.needs_scrollbar = max_row_offset > 0;

    let start = row_offset.saturating_mul(columns);
    let end = (start + capacity).min(total_tasks);
    for (cell_index, task_idx) in (start..end).enumerate() {
        let row = (cell_index / geom.columns as usize) as u16;
        let col = (cell_index % geom.columns as usize) as u16;

        if row >= geom.rows {
            break;
        }

        let rect = grid_cell_rect(grid_area, geom, row, col);
        if rect.height == 0 || rect.width == 0 {
            continue;
        }
        view_model.last_rendered_task_card_areas.push(rect);

        let Ok(card_guard) = view_model.task_cards[task_idx].lock() else {
            continue;
        };

        let is_selected = matches!(
            view_model.focus_element,
            DashboardFocusState::ExistingTask(idx) if idx == task_idx
        );

        let (hit_zones, task_state) =
            render_compact_task_card(frame, rect, &card_guard, theme, is_selected, cache);

        // Keep mouse selection semantics consistent with ViewModel::perform_mouse_action:
        // index 0 selects the primary draft card; tasks are offset by +1.
        hit_registry.register(rect, MouseAction::SelectCard(task_idx.saturating_add(1)));

        if let Some(stop_rect) = hit_zones.stop_rect {
            let action = match task_state {
                TaskState::Stopped
                | TaskState::Completed
                | TaskState::Failed
                | TaskState::Cancelled
                | TaskState::Merged => MouseAction::DeleteTask(task_idx),
                _ => MouseAction::StopTask(task_idx),
            };
            hit_registry.register(stop_rect, action);
        }

        if let Some(info_rect) = hit_zones.info_rect {
            hit_registry.register(info_rect, MouseAction::OpenTaskInfo(task_idx));
        }
        if let Some(logs_rect) = hit_zones.logs_rect {
            hit_registry.register(logs_rect, MouseAction::ToggleLogs(task_idx));
        }
        if let Some(open_rect) = hit_zones.open_rect {
            hit_registry.register(open_rect, MouseAction::OpenTaskWindow(task_idx));
        }

        if let Some(keep_left) = hit_zones.arena_keep_left {
            hit_registry.register(keep_left, MouseAction::ArenaKeepLeft(task_idx));
        }
        if let Some(keep_right) = hit_zones.arena_keep_right {
            hit_registry.register(keep_right, MouseAction::ArenaKeepRight(task_idx));
        }
    }
}

/// Truncate `text` so its **display width** (not char count) fits within
/// `max_width` terminal columns.  Wide characters (emoji, CJK) occupy 2
/// columns each, so a naïve `chars().count()` check would undercount and
/// allow content to overflow the intended cell width.
///
/// Returns `Cow::Borrowed` when the text already fits (zero allocation),
/// or `Cow::Owned` when truncation is needed.
///
/// When truncation is needed the last visible position is replaced with `…`
/// (1 column wide).
fn truncate_to_width(text: &str, max_width: usize) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    use unicode_width::UnicodeWidthChar;

    if max_width == 0 {
        return Cow::Borrowed("");
    }

    // Fast path: measure the full string's display width first.
    let total_width: usize = text.chars().map(|ch| ch.width().unwrap_or(0)).sum();
    if total_width <= max_width {
        // Text fits — borrow without allocating.
        return Cow::Borrowed(text);
    }

    if max_width <= 1 {
        return Cow::Owned("…".to_string());
    }

    // Reserve 1 column for the ellipsis character.
    let budget = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    Cow::Owned(out)
}

fn draw_text_line(frame: &mut Frame<'_>, area: Rect, text: &str, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    // Use ratatui's buffer writer to correctly handle wide graphemes and reset
    // the hidden trailing cells for 2-column symbols (emoji, CJK).
    frame.buffer_mut().set_stringn(area.x, area.y, text, area.width as usize, style);
}

#[derive(Debug, Default, Clone, Copy)]
struct TaskCardHitZones {
    info_rect: Option<Rect>,
    logs_rect: Option<Rect>,
    open_rect: Option<Rect>,
    stop_rect: Option<Rect>,
    arena_keep_left: Option<Rect>,
    arena_keep_right: Option<Rect>,
}

fn render_compact_task_card(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskExecutionViewModel,
    theme: &Theme,
    is_selected: bool,
    cache: &mut ViewCache,
) -> (TaskCardHitZones, TaskState) {
    frame.render_widget(Clear, area);

    let mut hit_zones = TaskCardHitZones::default();

    let state = card.task.state;
    let is_battle_complete = card.battle_complete;
    let is_reprompt_state = state == TaskState::Paused;
    let is_completion_state = matches!(state, TaskState::Completed | TaskState::Merged);
    let border_color = if is_selected {
        theme.primary
    } else if is_reprompt_state {
        // Strong visual cue: idle == needs reprompt.
        theme.warning
    } else if is_battle_complete {
        // Distinct border for non-interactive arena battles that finished.
        theme.primary
    } else if is_completion_state {
        // Strong visual cue: completed/merged cards should be immediately noticeable.
        theme.success
    } else {
        theme.dim_border
    };
    let card_bg = if is_reprompt_state || is_completion_state || is_battle_complete {
        theme.surface
    } else {
        theme.bg
    };

    let title_prefix = match state {
        TaskState::Completed if is_battle_complete => "⚔ ",
        TaskState::Completed => "✓ [DONE] ",
        TaskState::Failed if is_battle_complete => "⚔ ",
        TaskState::Merged => "✓ [MERGED] ",
        TaskState::Failed => "✗ ",
        TaskState::Cancelled => "⏸ ",
        TaskState::Paused => "⏸ [IDLE] ",
        _ => "",
    };
    let title_style = if is_reprompt_state || is_completion_state || is_battle_complete {
        let color = if is_reprompt_state {
            theme.warning
        } else if is_battle_complete {
            theme.primary
        } else {
            theme.success
        };
        Style::default().fg(color).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
    };

    let inner = {
        let scratch = cache.scratch_line_mut();
        scratch.clear();
        scratch.push_str(title_prefix);
        scratch.push_str(&card.title);
        let title = truncate_to_width(scratch.as_str(), area.width.saturating_sub(4) as usize);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color))
            .style(Style::default().bg(card_bg))
            .title(Span::styled(title, title_style));

        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    };
    if inner.height == 0 || inner.width == 0 {
        return (hit_zones, state);
    }

    let repo_name = std::path::Path::new(&card.metadata.repository)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&card.metadata.repository);

    let (state_icon, state_color, state_label) = match state {
        TaskState::Queued | TaskState::Provisioning => ("◌", theme.warning, "Queued"),
        TaskState::Paused => ("⏸", theme.warning, "Idle"),
        TaskState::Running | TaskState::Pausing | TaskState::Resuming => {
            ("●", theme.warning, "Running")
        }
        TaskState::Stopping => ("●", theme.warning, "Stopping"),
        TaskState::Stopped => ("■", theme.muted, "Stopped"),
        TaskState::Completed if is_battle_complete => ("⚔", theme.primary, "Battle Complete"),
        TaskState::Completed => ("✓", theme.success, "Completed"),
        TaskState::Merged => ("✓", theme.success, "Merged"),
        TaskState::Failed if is_battle_complete => ("⚔", theme.primary, "Battle Complete"),
        TaskState::Failed => ("✗", theme.error, "Failed"),
        TaskState::Cancelled => ("⏸", theme.warning, "Cancelled"),
        TaskState::Draft => ("◌", theme.muted, "Draft"),
    };

    let status_style = if is_reprompt_state || is_completion_state || is_battle_complete {
        Style::default().fg(state_color).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(state_color).add_modifier(Modifier::DIM)
    };

    let action_label = if matches!(
        state,
        TaskState::Queued
            | TaskState::Provisioning
            | TaskState::Running
            | TaskState::Pausing
            | TaskState::Resuming
            | TaskState::Stopping
    ) {
        Some("Interrupt")
    } else if state == TaskState::Paused {
        Some("Kill")
    } else if matches!(
        state,
        TaskState::Stopped
            | TaskState::Completed
            | TaskState::Failed
            | TaskState::Cancelled
            | TaskState::Merged
    ) {
        Some("Clear")
    } else {
        None
    };

    let action_style = if matches!(card.focus_element, TaskExecutionFocusState::StopButton) {
        let bg = if matches!(action_label, Some("Interrupt" | "Kill")) {
            theme.error
        } else {
            theme.primary
        };
        Style::default().fg(theme.bg).bg(bg).add_modifier(Modifier::BOLD)
    } else if matches!(action_label, Some("Interrupt" | "Kill")) {
        Style::default().fg(theme.error).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    };

    // Row 0: repo/branch
    if inner.height >= 1 {
        let row0 = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        };
        let repo_branch = {
            let scratch = cache.scratch_line_mut();
            scratch.clear();
            scratch.push_str(repo_name);
            scratch.push_str(" • ");
            scratch.push_str(&card.metadata.branch);
            truncate_to_width(scratch.as_str(), row0.width as usize)
        };
        draw_text_line(
            frame,
            row0,
            repo_branch.as_ref(),
            Style::default().fg(theme.muted),
        );
    }

    // Row 1: status + action button (right aligned)
    let status_row = Rect {
        x: inner.x,
        y: inner.y.saturating_add(1),
        width: inner.width,
        height: 1,
    };

    let info_label = "Info";
    let logs_label = if card.arena_originated {
        "Logs" // Arena-originated cards always show metrics; Logs toggle is disabled.
    } else if card.show_logs {
        "Logs*"
    } else {
        "Logs"
    };
    let open_label = "Open";
    let info_style = Style::default().fg(theme.primary).add_modifier(Modifier::BOLD);
    let open_style = info_style;
    // Highlight the Logs button when toggled on so the active state is visible.
    // For arena-originated cards, dim the button to indicate the toggle is disabled.
    let logs_style = if card.arena_originated {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    } else if card.show_logs {
        Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    };

    let mut info_rect = None;
    let mut logs_rect: Option<Rect> = None;
    let mut open_rect = None;
    let mut stop_rect = None;
    if inner.height >= 2 {
        let status_left = {
            let scratch = cache.scratch_line_mut();
            scratch.clear();
            scratch.push_str(state_icon);
            scratch.push(' ');
            scratch.push_str(state_label);
            scratch.push_str(" • ");
            scratch.push_str(&card.metadata.timestamp);
            scratch.as_str()
        };

        let info_width = UnicodeWidthStr::width(info_label) as u16;
        let logs_width = UnicodeWidthStr::width(logs_label) as u16;
        let open_width = UnicodeWidthStr::width(open_label) as u16;

        if let Some(action) = action_label {
            let action_width = UnicodeWidthStr::width(action) as u16;
            // Full layout: Info Logs Open Action
            let full_buttons_width = info_width
                .saturating_add(1)
                .saturating_add(logs_width)
                .saturating_add(1)
                .saturating_add(open_width)
                .saturating_add(1)
                .saturating_add(action_width);
            // Fallback 1: Logs Open Action
            let logs_open_action_width = logs_width
                .saturating_add(1)
                .saturating_add(open_width)
                .saturating_add(1)
                .saturating_add(action_width);
            // Fallback 2: Open Action
            let open_action_width = open_width.saturating_add(1).saturating_add(action_width);

            if action_width > 0
                && status_row.width > action_width.saturating_add(1)
                && status_row.width > full_buttons_width.saturating_add(1)
            {
                // Full layout: Info Logs Open Action
                let left_width = status_row.width - full_buttons_width - 1;
                let left_area = Rect {
                    x: status_row.x,
                    y: status_row.y,
                    width: left_width,
                    height: 1,
                };
                let buttons_x = status_row.x + status_row.width - full_buttons_width;
                let info_area = Rect {
                    x: buttons_x,
                    y: status_row.y,
                    width: info_width,
                    height: 1,
                };
                let logs_area = Rect {
                    x: buttons_x + info_width + 1,
                    y: status_row.y,
                    width: logs_width,
                    height: 1,
                };
                let open_area = Rect {
                    x: logs_area.x + logs_width + 1,
                    y: status_row.y,
                    width: open_width,
                    height: 1,
                };
                let action_area = Rect {
                    x: open_area.x + open_width + 1,
                    y: status_row.y,
                    width: action_width,
                    height: 1,
                };

                let status_left = truncate_to_width(status_left, left_width as usize);
                draw_text_line(frame, left_area, status_left.as_ref(), status_style);
                draw_text_line(frame, info_area, info_label, info_style);
                draw_text_line(frame, logs_area, logs_label, logs_style);
                draw_text_line(frame, open_area, open_label, open_style);
                draw_text_line(frame, action_area, action, action_style);

                info_rect = Some(info_area);
                logs_rect = Some(logs_area);
                open_rect = Some(open_area);
                stop_rect = Some(action_area);
            } else if action_width > 0
                && status_row.width > action_width.saturating_add(1)
                && status_row.width > logs_open_action_width.saturating_add(1)
            {
                // Fallback 1: Logs Open Action (no Info)
                let left_width = status_row.width - logs_open_action_width - 1;
                let left_area = Rect {
                    x: status_row.x,
                    y: status_row.y,
                    width: left_width,
                    height: 1,
                };
                let buttons_x = status_row.x + status_row.width - logs_open_action_width;
                let logs_area = Rect {
                    x: buttons_x,
                    y: status_row.y,
                    width: logs_width,
                    height: 1,
                };
                let open_area = Rect {
                    x: buttons_x + logs_width + 1,
                    y: status_row.y,
                    width: open_width,
                    height: 1,
                };
                let action_area = Rect {
                    x: open_area.x + open_width + 1,
                    y: status_row.y,
                    width: action_width,
                    height: 1,
                };

                let status_left = truncate_to_width(status_left, left_width as usize);
                draw_text_line(frame, left_area, status_left.as_ref(), status_style);
                draw_text_line(frame, logs_area, logs_label, logs_style);
                draw_text_line(frame, open_area, open_label, open_style);
                draw_text_line(frame, action_area, action, action_style);

                logs_rect = Some(logs_area);
                open_rect = Some(open_area);
                stop_rect = Some(action_area);
            } else if action_width > 0
                && status_row.width > action_width.saturating_add(1)
                && status_row.width > open_action_width.saturating_add(1)
            {
                // Fallback 2: Open Action (no Info or Logs)
                let left_width = status_row.width - open_action_width - 1;
                let left_area = Rect {
                    x: status_row.x,
                    y: status_row.y,
                    width: left_width,
                    height: 1,
                };
                let buttons_x = status_row.x + status_row.width - open_action_width;
                let open_area = Rect {
                    x: buttons_x,
                    y: status_row.y,
                    width: open_width,
                    height: 1,
                };
                let action_area = Rect {
                    x: open_area.x + open_width + 1,
                    y: status_row.y,
                    width: action_width,
                    height: 1,
                };

                let status_left = truncate_to_width(status_left, left_width as usize);
                draw_text_line(frame, left_area, status_left.as_ref(), status_style);
                draw_text_line(frame, open_area, open_label, open_style);
                draw_text_line(frame, action_area, action, action_style);

                open_rect = Some(open_area);
                stop_rect = Some(action_area);
            } else if action_width > 0 && status_row.width > action_width.saturating_add(1) {
                // Fallback 3: Action only
                let left_width = status_row.width - action_width - 1;
                let left_area = Rect {
                    x: status_row.x,
                    y: status_row.y,
                    width: left_width,
                    height: 1,
                };
                let right_area = Rect {
                    x: status_row.x + status_row.width - action_width,
                    y: status_row.y,
                    width: action_width,
                    height: 1,
                };
                let status_left = truncate_to_width(status_left, left_width as usize);
                draw_text_line(frame, left_area, status_left.as_ref(), status_style);
                draw_text_line(frame, right_area, action, action_style);
                stop_rect = Some(right_area);
            } else {
                let status_left = truncate_to_width(status_left, status_row.width as usize);
                draw_text_line(frame, status_row, status_left.as_ref(), status_style);
            }
        } else if open_width > 0 && status_row.width > open_width.saturating_add(1) {
            let left_width = status_row.width - open_width - 1;
            let left_area = Rect {
                x: status_row.x,
                y: status_row.y,
                width: left_width,
                height: 1,
            };
            let right_area = Rect {
                x: status_row.x + status_row.width - open_width,
                y: status_row.y,
                width: open_width,
                height: 1,
            };
            let status_left = truncate_to_width(status_left, left_width as usize);
            draw_text_line(frame, left_area, status_left.as_ref(), status_style);
            draw_text_line(frame, right_area, open_label, open_style);
            open_rect = Some(right_area);
        } else if info_width > 0 && status_row.width > info_width.saturating_add(1) {
            let left_width = status_row.width - info_width - 1;
            let left_area = Rect {
                x: status_row.x,
                y: status_row.y,
                width: left_width,
                height: 1,
            };
            let right_area = Rect {
                x: status_row.x + status_row.width - info_width,
                y: status_row.y,
                width: info_width,
                height: 1,
            };
            let status_left = truncate_to_width(status_left, left_width as usize);
            draw_text_line(frame, left_area, status_left.as_ref(), status_style);
            draw_text_line(frame, right_area, info_label, info_style);
            info_rect = Some(right_area);
        } else {
            let status_left = truncate_to_width(status_left, status_row.width as usize);
            draw_text_line(frame, status_row, status_left.as_ref(), status_style);
        }
    }

    if let Some(arena) = &card.arena {
        // Row 2+: arena panes
        if inner.height >= 3 {
            let arena_area = Rect {
                x: inner.x,
                y: inner.y.saturating_add(2),
                width: inner.width,
                height: inner.height.saturating_sub(2),
            };
            let (keep_left, keep_right) =
                render_arena_task_contents(frame, arena_area, arena, theme, card_bg);
            hit_zones.arena_keep_left = keep_left;
            hit_zones.arena_keep_right = keep_right;
        }
    } else if inner.height >= 3 {
        // Row 2+: default shows metrics summary; toggle to activity logs via show_logs.
        let max_lines = inner.height.saturating_sub(2) as usize;
        if max_lines > 0 {
            match &card.card_type {
                TaskCardType::Active {
                    activity_entries, ..
                } => {
                    if card.show_logs && !card.arena_originated {
                        // Toggled on: show activity log entries (previous default)
                        let start = activity_entries.len().saturating_sub(max_lines);
                        for (idx, entry) in activity_entries[start..].iter().enumerate() {
                            let area = Rect {
                                x: inner.x,
                                y: inner.y.saturating_add(2 + idx as u16),
                                width: inner.width,
                                height: 1,
                            };

                            let line = {
                                let scratch = cache.scratch_line_mut();
                                scratch.clear();
                                match entry {
                                    AgentActivityRow::AgentThought { thought } => {
                                        scratch.push_str("💭 ");
                                        scratch.push_str(thought);
                                    }
                                    AgentActivityRow::AgentEdit { file_path, .. } => {
                                        scratch.push_str("📝 ");
                                        scratch.push_str(file_path);
                                    }
                                    AgentActivityRow::AgentRead { file_path, .. } => {
                                        scratch.push_str("📖 ");
                                        scratch.push_str(file_path);
                                    }
                                    AgentActivityRow::AgentDeleted { file_path, .. } => {
                                        scratch.push_str("🗑 ");
                                        scratch.push_str(file_path);
                                    }
                                    AgentActivityRow::UserInput { author, .. } => {
                                        scratch.push_str("👤 ");
                                        scratch.push_str(author);
                                    }
                                    AgentActivityRow::ToolUse { tool_name, .. } => {
                                        scratch.push_str("🔧 ");
                                        scratch.push_str(tool_name);
                                    }
                                    AgentActivityRow::Plan {
                                        entries, is_update, ..
                                    } => {
                                        let done = entries
                                            .iter()
                                            .filter(|e| {
                                                e.status
                                                    == crate::view_model::task_execution::PlanStatusVM::Completed
                                            })
                                            .count();
                                        let total = entries.len();
                                        scratch.push_str("📋 ");
                                        scratch.push_str(if *is_update { "Updated" } else { "Plan" });
                                        scratch.push_str(" (");
                                        scratch.push_str(&done.to_string());
                                        scratch.push('/');
                                        scratch.push_str(&total.to_string());
                                        scratch.push(')');
                                    }
                                }
                                truncate_to_width(scratch.as_str(), inner.width as usize)
                            };

                            draw_text_line(
                                frame,
                                area,
                                line.as_ref(),
                                Style::default().fg(theme.text),
                            );
                        }
                    } else {
                        // Default: show agent name + elapsed time + token counts
                        let agent_name = card
                            .task
                            .agents
                            .first()
                            .and_then(|a| a.display_name.as_deref())
                            .unwrap_or_else(|| {
                                card.task
                                    .agents
                                    .first()
                                    .map(|a| a.model.as_str())
                                    .unwrap_or("Agent")
                            });

                        if max_lines >= 1 {
                            let area = Rect {
                                x: inner.x,
                                y: inner.y.saturating_add(2),
                                width: inner.width,
                                height: 1,
                            };
                            let agent_name = truncate_to_width(agent_name, inner.width as usize);
                            draw_text_line(
                                frame,
                                area,
                                agent_name.as_ref(),
                                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                            );
                        }

                        if max_lines >= 2 {
                            let area = Rect {
                                x: inner.x,
                                y: inner.y.saturating_add(3),
                                width: inner.width,
                                height: 1,
                            };
                            let now = chrono::Utc::now();
                            let metrics_line = {
                                let scratch = cache.scratch_line_mut();
                                scratch.clear();
                                scratch.push_str("⏱ ");
                                if let Some(duration) = card.elapsed(now) {
                                    format_elapsed_into(scratch, duration);
                                } else {
                                    scratch.push('—');
                                }
                                scratch.push_str("  ↑");
                                format_tokens_into(scratch, card.estimated_input_tokens);
                                scratch.push_str(" ↓");
                                format_tokens_into(scratch, card.estimated_output_tokens);
                                truncate_to_width(scratch.as_str(), inner.width as usize)
                            };
                            draw_text_line(
                                frame,
                                area,
                                metrics_line.as_ref(),
                                Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                            );
                        }
                    }
                }
                TaskCardType::Completed {
                    delivery_indicators,
                }
                | TaskCardType::Merged {
                    delivery_indicators,
                } => {
                    let mut row = 0usize;
                    if !delivery_indicators.is_empty() && row < max_lines {
                        let area = Rect {
                            x: inner.x,
                            y: inner.y.saturating_add(2 + row as u16),
                            width: inner.width,
                            height: 1,
                        };
                        let line = truncate_to_width(delivery_indicators, inner.width as usize);
                        draw_text_line(frame, area, line.as_ref(), Style::default().fg(theme.text));
                        row += 1;
                    }

                    // Also show final metrics for completed/merged cards
                    if row < max_lines {
                        let area = Rect {
                            x: inner.x,
                            y: inner.y.saturating_add(2 + row as u16),
                            width: inner.width,
                            height: 1,
                        };
                        let now = chrono::Utc::now();
                        let metrics_line = {
                            let scratch = cache.scratch_line_mut();
                            scratch.clear();
                            scratch.push_str("⏱ ");
                            if let Some(duration) = card.elapsed(now) {
                                format_elapsed_into(scratch, duration);
                            } else {
                                scratch.push('—');
                            }
                            scratch.push_str("  ↑");
                            format_tokens_into(scratch, card.estimated_input_tokens);
                            scratch.push_str(" ↓");
                            format_tokens_into(scratch, card.estimated_output_tokens);
                            truncate_to_width(scratch.as_str(), inner.width as usize)
                        };
                        draw_text_line(
                            frame,
                            area,
                            metrics_line.as_ref(),
                            Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                        );
                    }
                }
            }
        }
    }

    hit_zones.info_rect = info_rect;
    hit_zones.logs_rect = logs_rect;
    hit_zones.open_rect = open_rect;
    hit_zones.stop_rect = stop_rect;
    (hit_zones, state)
}

fn render_arena_task_contents(
    frame: &mut Frame<'_>,
    area: Rect,
    arena: &crate::view_model::task_execution::ArenaTaskViewModel,
    theme: &Theme,
    background: Color,
) -> (Option<Rect>, Option<Rect>) {
    if area.width == 0 || area.height == 0 {
        return (None, None);
    }

    // Split into two side-by-side panes with a 1-column gap when possible.
    let gap = if area.width >= 7 { 1 } else { 0 };
    let chunks = if gap == 1 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(50),
                Constraint::Length(1),
                Constraint::Percentage(50),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area)
    };

    let (left_area, right_area) = if gap == 1 {
        (chunks[0], chunks[2])
    } else {
        (chunks[0], chunks[1])
    };

    // Explicitly clear the 1-column gap between left and right arena panes.
    // Without this, the gap column accumulates stale content from previous
    // frames because ratatui's diff mechanism only updates cells that are
    // rendered by widgets — the gap column is never rendered by either side.
    if gap == 1 {
        frame.render_widget(Clear, chunks[1]);
        let gap_bg = Block::default().style(Style::default().bg(background));
        frame.render_widget(gap_bg, chunks[1]);
    }

    let keep_left = render_arena_side(frame, left_area, &arena.left, arena, theme, background);
    let keep_right = render_arena_side(frame, right_area, &arena.right, arena, theme, background);

    (keep_left, keep_right)
}

fn render_arena_side(
    frame: &mut Frame<'_>,
    area: Rect,
    side: &crate::view_model::task_execution::ArenaSideViewModel,
    arena: &crate::view_model::task_execution::ArenaTaskViewModel,
    theme: &Theme,
    background: Color,
) -> Option<Rect> {
    if area.width == 0 || area.height == 0 {
        return None;
    }

    let (border_color, label, label_style, is_keep_action) = match side.outcome {
        ArenaOutcome::Winner => (
            theme.success,
            "Winner",
            Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
            false,
        ),
        ArenaOutcome::Loser => (
            theme.error,
            "Loser",
            Style::default().fg(theme.error).add_modifier(Modifier::BOLD),
            false,
        ),
        ArenaOutcome::Running => {
            if arena.is_finalized() {
                (
                    theme.dim_border,
                    "",
                    Style::default().fg(theme.muted),
                    false,
                )
            } else {
                (
                    theme.border,
                    "Keep",
                    Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
                    true,
                )
            }
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(background));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    // Header row: agent name (left) + Keep/Winner/Loser label (right).
    let header = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    let agent_label = side.agent.display_name();
    let show_metrics_inline = inner.height <= 1;
    let left_text = if show_metrics_inline {
        // Compact metrics inline when the arena side pane is too short for a
        // separate metrics row. Shows "AgentName | 1m23s 0in 123out" instead
        // of the last log line, because token counts are more informative than
        // a truncated output snippet.
        let now = chrono::Utc::now();
        let elapsed_str = side.elapsed(now).map(format_elapsed).unwrap_or_else(|| "—".to_string());
        let in_tokens = format_tokens(side.estimated_input_tokens);
        let out_tokens = format_tokens(side.estimated_output_tokens);
        format!(
            "{} | {} {}in {}out",
            agent_label, elapsed_str, in_tokens, out_tokens
        )
    } else {
        agent_label
    };
    let action_width = UnicodeWidthStr::width(label) as u16;
    let mut keep_rect = None;

    if !label.is_empty() && header.width > action_width.saturating_add(1) {
        let left_width = header.width - action_width - 1;
        let left_area = Rect {
            x: header.x,
            y: header.y,
            width: left_width,
            height: 1,
        };
        let right_area = Rect {
            x: header.x + header.width - action_width,
            y: header.y,
            width: action_width,
            height: 1,
        };

        frame.render_widget(
            Paragraph::new(truncate_to_width(&left_text, left_width as usize))
                .style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
            left_area,
        );
        frame.render_widget(Paragraph::new(label).style(label_style), right_area);

        if is_keep_action {
            keep_rect = Some(right_area);
        }
    } else {
        frame.render_widget(
            Paragraph::new(truncate_to_width(&left_text, header.width as usize))
                .style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
            header,
        );
    }

    // Metrics row: elapsed time + token counts.
    // Row 0 is the header, row 1 is metrics — only 2 rows needed total.
    // Using >= 3 would hide metrics on compact terminals (≤35 rows) where
    // the 2x4 grid gives each card only ~7 rows, leaving inner height ≤ 2
    // after borders, title, and status rows.
    if inner.height >= 2 {
        let metrics_y = inner.y.saturating_add(1);
        let now = chrono::Utc::now();
        let elapsed_str = side.elapsed(now).map(format_elapsed).unwrap_or_else(|| "—".to_string());
        let in_tokens = format_tokens(side.estimated_input_tokens);
        let out_tokens = format_tokens(side.estimated_output_tokens);
        let metrics_text = format!("{} | {}in {}out", elapsed_str, in_tokens, out_tokens);

        let metrics_row = Rect {
            x: inner.x,
            y: metrics_y,
            width: inner.width,
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(truncate_to_width(&metrics_text, metrics_row.width as usize))
                .style(Style::default().fg(theme.muted).add_modifier(Modifier::DIM)),
            metrics_row,
        );
    }

    // Render recent output lines below the metrics row so the user can see
    // agent responses in the arena panes (especially important in non-interactive mode).
    if inner.height >= 3 {
        let output_start_y = inner.y.saturating_add(2);
        let max_output_lines = (inner.height.saturating_sub(2)) as usize;
        // Take the most recent lines, preserving chronological order.
        let output_lines: Vec<&str> = side
            .recent_output
            .iter()
            .rev()
            .take(max_output_lines)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|s| s.as_str())
            .collect();
        for (idx, line) in output_lines.into_iter().enumerate() {
            frame.render_widget(
                Paragraph::new(truncate_to_width(line, inner.width as usize))
                    .style(Style::default().fg(theme.muted)),
                Rect {
                    x: inner.x,
                    y: output_start_y + idx as u16,
                    width: inner.width,
                    height: 1,
                },
            );
        }
    }

    keep_rect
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

fn render_filter_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &ViewModel,
    theme: &Theme,
    _cache: &mut ViewCache,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let repo_label = "Repo: All"; // TODO: bind to view_model
    let status_label = "Status: All"; // TODO: bind to view_model
    let creator_label = "Creator: All"; // TODO: bind to view_model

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

    // Build filter boxes with inner padding (1 char on each side).
    // Returns: (padded_width, label_style)
    let build_box = |label: &str, is_active: bool| -> (usize, Style) {
        let content_width = UnicodeWidthStr::width(label);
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

        (padded_width, label_style)
    };

    // Determine which filter is active
    use crate::view_model::FilterControl;
    let active_filter = if let DashboardFocusState::Filter(filter) = view_model.focus_element {
        Some(filter)
    } else {
        None
    };

    let (repo_w, repo_style) =
        build_box(repo_label, active_filter == Some(FilterControl::Repository));
    let (status_w, status_style) =
        build_box(status_label, active_filter == Some(FilterControl::Status));
    let (creator_w, creator_style) =
        build_box(creator_label, active_filter == Some(FilterControl::Creator));

    // Draw a single-line filter bar directly into the buffer to avoid per-frame
    // Paragraph/Text/Span allocations.
    //
    // Layout (total columns):
    //   "──" + "┤" + label + "├" + ("─" * mid) + "┤" + repo + "│" + status + "│" + creator + "├" + "──"
    // Where repo/status/creator are padded with spaces on both sides.
    let label_text = " Existing Tasks ";
    let label_width = UnicodeWidthStr::width(label_text);

    // Fixed width of all segments except the middle "─" run.
    // (2)── + (1)┤ + label + (1)├ + (1)┤ + repo + (1)│ + status + (1)│ + creator + (1)├ + (2)──
    let fixed_width = 10usize
        .saturating_add(label_width)
        .saturating_add(repo_w)
        .saturating_add(status_w)
        .saturating_add(creator_w);
    let mid_len = (area.width as usize).saturating_sub(fixed_width);

    let y = area.y;
    let right = area.x.saturating_add(area.width);

    let buf = frame.buffer_mut();
    let mut x = area.x;

    fn write_segment(
        buf: &mut ratatui::buffer::Buffer,
        x: &mut u16,
        right: u16,
        y: u16,
        text: &str,
        style: Style,
    ) {
        if *x >= right {
            return;
        }
        let avail = right.saturating_sub(*x) as usize;
        *x = buf.set_stringn(*x, y, text, avail, style).0;
    }

    fn fill_segment(
        buf: &mut ratatui::buffer::Buffer,
        x: &mut u16,
        right: u16,
        y: u16,
        count: usize,
        ch: char,
        style: Style,
    ) {
        if *x >= right {
            return;
        }
        let avail = right.saturating_sub(*x) as usize;
        let n = count.min(avail);
        for dx in 0..n {
            if let Some(cell) = buf.cell_mut((x.saturating_add(dx as u16), y)) {
                cell.set_char(ch);
                cell.set_style(style);
            }
        }
        *x = x.saturating_add(n as u16);
    }

    // Left: label.
    write_segment(buf, &mut x, right, y, "──", border_style);
    write_segment(buf, &mut x, right, y, "┤", border_style);
    write_segment(
        buf,
        &mut x,
        right,
        y,
        label_text,
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
    );
    write_segment(buf, &mut x, right, y, "├", border_style);

    // Middle: separator to right-aligned filters.
    fill_segment(buf, &mut x, right, y, mid_len, '─', border_style);

    // Right: filter boxes.
    write_segment(buf, &mut x, right, y, "┤", border_style);
    write_segment(buf, &mut x, right, y, " ", repo_style);
    write_segment(buf, &mut x, right, y, repo_label, repo_style);
    write_segment(buf, &mut x, right, y, " ", repo_style);
    write_segment(buf, &mut x, right, y, "│", border_style);
    write_segment(buf, &mut x, right, y, " ", status_style);
    write_segment(buf, &mut x, right, y, status_label, status_style);
    write_segment(buf, &mut x, right, y, " ", status_style);
    write_segment(buf, &mut x, right, y, "│", border_style);
    write_segment(buf, &mut x, right, y, " ", creator_style);
    write_segment(buf, &mut x, right, y, creator_label, creator_style);
    write_segment(buf, &mut x, right, y, " ", creator_style);
    write_segment(buf, &mut x, right, y, "├", border_style);
    write_segment(buf, &mut x, right, y, "──", border_style);

    // Register individual hit zones for each filter button so they're clickable
    // independently. The filter buttons sit on the main content line (line1_spans),
    // which is the first rendered line when DRAW_FILTER_CAPS is false, or the second
    // line (after the top cap) when true.
    let filter_line_y = if DRAW_FILTER_CAPS {
        area.y + if DRAW_CAP_PADDING { 2 } else { 1 }
    } else {
        area.y + if DRAW_CAP_PADDING { 1 } else { 0 }
    };

    // Filters are right-aligned. The layout ends with: ┤repo│status│creator├──
    // Working backwards from the right edge:
    //   "──" (2) + "├" (1) + creator_w + "│" (1) + status_w + "│" (1) + repo_w + "┤" (1)
    // So repo starts at: area.right() - 2 - 1 - creator_w - 1 - status_w - 1 - repo_w
    let right_edge = area.x + area.width;
    let creator_x = right_edge - 2 - 1 - creator_w as u16;
    let status_x = creator_x - 1 - status_w as u16;
    let repo_x = status_x - 1 - repo_w as u16;

    hit_registry.register(
        Rect::new(repo_x, filter_line_y, repo_w as u16, 1),
        MouseAction::EditFilter(FilterControl::Repository),
    );
    hit_registry.register(
        Rect::new(status_x, filter_line_y, status_w as u16, 1),
        MouseAction::EditFilter(FilterControl::Status),
    );
    hit_registry.register(
        Rect::new(creator_x, filter_line_y, creator_w as u16, 1),
        MouseAction::EditFilter(FilterControl::Creator),
    );

    // Register the rest of the filter bar area for general focus (clicking the label area).
    hit_registry.register(area, MouseAction::SelectFilterBarLine);
}

fn render_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &ViewModel,
    theme: &Theme,
    cache: &mut ViewCache,
) {
    let mut footer_area = area;
    if area.width >= 4 {
        let horizontal_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(2), Constraint::Min(1)])
            .split(area);
        footer_area = horizontal_chunks[1];
    }

    let bullet = " • ";

    if footer_area.width == 0 || footer_area.height == 0 {
        return;
    }

    // Render the footer directly into the buffer to avoid per-frame Paragraph/Span allocations.
    let y = footer_area.y;
    let right = footer_area.x.saturating_add(footer_area.width);
    let buf = frame.buffer_mut();
    let mut x = footer_area.x;

    fn write_segment(
        buf: &mut ratatui::buffer::Buffer,
        x: &mut u16,
        right: u16,
        y: u16,
        text: &str,
        style: Style,
    ) {
        if *x >= right {
            return;
        }
        let avail = right.saturating_sub(*x) as usize;
        *x = buf.set_stringn(*x, y, text, avail, style).0;
    }

    let scratch = cache.scratch_line_mut();
    for (index, shortcut) in view_model.footer.shortcuts.iter().enumerate() {
        if index > 0 {
            write_segment(
                buf,
                &mut x,
                right,
                y,
                bullet,
                Style::default().fg(theme.muted),
            );
        }

        // Display the first binding (the UI only has room for one key per operation).
        scratch.clear();
        if let Some(binding) = shortcut.bindings.first() {
            use std::fmt::Write as _;
            let _ = write!(scratch, "{}", binding);
        } else {
            scratch.push('?');
        }

        // Style based on operation type.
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

        write_segment(
            buf,
            &mut x,
            right,
            y,
            scratch.as_str(),
            theme.primary_style(),
        );
        write_segment(buf, &mut x, right, y, " ", Style::default());
        write_segment(
            buf,
            &mut x,
            right,
            y,
            shortcut.operation.english_description(),
            style,
        );

        if x >= right {
            break;
        }
    }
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
