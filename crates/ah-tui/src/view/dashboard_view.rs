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

use crate::l10n::msg::tui;
use crate::l10n::tr;
use crate::view::autocomplete::{render_autocomplete, render_autocomplete_ghost};
use crate::view::draft_card;
use crate::view::header::render_agent_harbor_ascii_logo;
use crate::view::{HitTestRegistry, Theme, ViewCache};
use crate::view_model::AgentActivityRow;
use crate::view_model::dashboard_inbox::{CardInboxView, WarmthTone, priority_chip};
use crate::view_model::task_execution::{
    ArenaOutcome, ArenaSide, format_elapsed, format_time_breakdown, format_tokens,
};
use crate::view_model::{DashboardFocusState, TaskCardType};
use crate::view_model::{
    DraftSaveState, TaskEntryViewModel, TaskExecutionFocusState, TaskExecutionViewModel,
};
use crate::view_model::{MouseAction, ViewModel};
use ah_domain_types::SessionPriority;
// (no ah_core items needed at module scope)
use ah_domain_types::TaskState;
use ah_l10n::{t, tn};
use ratatui::{prelude::*, widgets::*};
use ratatui_image::StatefulImage;
use unicode_width::UnicodeWidthStr;

// ============================================================================
// CONTROL CONSTANTS
// ============================================================================

/// Controls empty lines before/after filter bar
const DRAW_FILTER_BAR_SPACING: bool = false;

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

fn render_header(
    frame: &mut Frame<'_>,
    area: Rect,
    theme: &Theme,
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
    render_agent_harbor_ascii_logo(frame, content_area, theme);
}

/// The "Limits" header button (milestone AL43; `specs/TUI-PRD.md`
/// § Simplified Task-Centric Layout): the top-right corner of the dashboard,
/// the header row beside the draft card's tab, with the key that opens the
/// page. Drawn only when the dashboard has an account limits source, so a
/// dashboard without one shows no button that would do nothing.
fn render_limits_button(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &ViewModel,
    hit_registry: &mut HitTestRegistry<MouseAction>,
    theme: &Theme,
) {
    if !view_model.account_limits_available() || area.height == 0 {
        return;
    }
    let key = view_model
        .settings
        .keymap()
        .get_bindings_display(crate::settings::KeyboardOperation::OpenAccountLimits)
        .into_iter()
        .next();
    let label = match key {
        Some(key) => format!(" {} {key} ", tr(&tui::label_limits())),
        None => format!(" {} ", tr(&tui::label_limits())),
    };
    let width = label.width() as u16;
    if area.width < width + 4 {
        return;
    }
    let rect = Rect {
        x: area.x + area.width - width - 2,
        y: area.y,
        width,
        height: 1,
    };
    frame.render_widget(
        Paragraph::new(label).style(
            Style::default()
                .fg(theme.primary)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        ),
        rect,
    );
    hit_registry.register(rect, MouseAction::OpenAccountLimits);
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
    view_model.last_arena_output_areas.clear();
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

    // Session-Analytics M5: when the Analytics screen is open it takes over the
    // whole viewport (opened from the header action or a SessionViewer
    // deep-link). Render it and return before the dashboard layout runs.
    if let Some(analytics) = view_model.analytics_screen.as_mut() {
        crate::view::analytics_view::render_analytics_screen(frame, analytics, size, theme);
        return;
    }

    // AL43: the account limits page, when open, takes over the viewport the
    // same way; it draws its last projection (the tick pumps it).
    if let Some(page) = view_model.account_limits_page.as_ref() {
        crate::account_limits::view::render_page(page.view(), size, frame.buffer_mut(), theme);
        return;
    }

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
    render_limits_button(frame, size, view_model, hit_registry, theme);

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

// UX: two-column grid with a fixed row cap.  Scrolling/paging handles
// tasks beyond the visible page.
const MAX_COLUMNS: u16 = 2;
const MIN_CARD_WIDTH: u16 = 34;
const MIN_CARD_HEIGHT: u16 = 4;
const DEFAULT_MAX_ROWS: u16 = 4;
const H_GAP: u16 = 1;
const V_GAP: u16 = 0;
// Arena cards need more vertical room to show both agent panes.
const ARENA_MIN_CARD_HEIGHT: u16 = 5;

fn compute_task_grid_geometry(area: Rect, max_rows: u16) -> GridGeometry {
    let max_rows = max_rows.clamp(1, DEFAULT_MAX_ROWS);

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
    let total_v_gaps = max_rows.saturating_sub(1).saturating_mul(V_GAP);
    let card_height = (area.height.saturating_sub(total_v_gaps) / max_rows).max(MIN_CARD_HEIGHT);

    let rows = if card_height == 0 {
        0
    } else {
        // Max rows such that rows*card_height + (rows-1)*V_GAP <= area.height.
        area.height.saturating_add(V_GAP) / (card_height.saturating_add(V_GAP))
    };
    let rows = rows.min(max_rows);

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

fn pick_max_rows_for_area(area: Rect, has_arena_cards: bool) -> u16 {
    let min_height = if has_arena_cards {
        ARENA_MIN_CARD_HEIGHT
    } else {
        MIN_CARD_HEIGHT
    };

    let usable = area.height as u32;
    let per_row = (min_height as u32).saturating_add(V_GAP as u32);
    if per_row == 0 || usable == 0 {
        return 1;
    }
    // Rows that *could* fit at minimum height, but clamped to
    // DEFAULT_MAX_ROWS by compute_task_grid_geometry.
    let max_fit = (usable.saturating_add(V_GAP as u32)) / per_row;
    (max_fit as u16).max(1)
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

    // Ensure filtered indices are in sync with the actual task_cards vec.
    // External code (tests, direct mutations) may replace task_cards without
    // rebuilding the search filter, leaving the index stale.
    view_model.sync_task_filter_if_stale();

    let filtered_task_indices: Vec<usize> = view_model.filtered_task_indices().to_vec();
    let has_tasks = !filtered_task_indices.is_empty();
    let max_y = area.y.saturating_add(area.height);
    let focused_task_idx = match view_model.focus_element {
        DashboardFocusState::ExistingTask(idx) | DashboardFocusState::TaskCard(idx) => Some(idx),
        _ => None,
    };
    let focused_task_pos = focused_task_idx.and_then(|idx| view_model.filtered_task_position(idx));

    // Keep the draft section visible while navigating "at the top" of the dashboard.
    // Once the focused task would require a grid row scroll, we collapse drafts so the
    // task list can take the full viewport.
    let has_arena_cards = filtered_task_indices.iter().any(|idx| {
        view_model
            .task_cards
            .get(*idx)
            .and_then(|card| card.lock().ok())
            .is_some_and(|card| card.arena.is_some())
    });

    let keep_drafts_for_task_focus = focused_task_pos.is_some_and(|task_pos| {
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
        let preview_max_rows = pick_max_rows_for_area(preview_grid, has_arena_cards);
        let preview_geom = compute_task_grid_geometry(preview_grid, preview_max_rows);
        let preview_columns = preview_geom.columns.max(1) as usize;
        let preview_rows = preview_geom.rows as usize;
        preview_rows > 0 && (task_pos / preview_columns) < preview_rows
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
                | DashboardFocusState::ModalElement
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

    let grid_pad_x = 1u16;
    let grid_pad_y = 1u16;
    let grid_area = Rect {
        x: grid_area.x.saturating_add(grid_pad_x),
        y: grid_area.y.saturating_add(grid_pad_y),
        width: grid_area.width.saturating_sub(grid_pad_x.saturating_mul(2)),
        height: grid_area.height.saturating_sub(grid_pad_y.saturating_mul(2)),
    };

    let max_rows = pick_max_rows_for_area(grid_area, has_arena_cards);

    let geom = compute_task_grid_geometry(grid_area, max_rows);
    view_model.task_grid_columns = geom.columns.max(1);
    let capacity = (geom.columns as usize).saturating_mul(geom.rows as usize);

    // Update layout hints for the ViewModel (used for debugging and future scrollbars).
    view_model.visible_area_height = grid_area.height;

    if capacity == 0 || filtered_task_indices.is_empty() {
        view_model.total_content_height = 0;
        view_model.needs_scrollbar = false;
        view_model.scroll_offset = 0;
        view_model.task_list_max_row_offset = 0;

        // Show a placeholder so that large viewports are not left blank
        // when the filter matches no tasks.
        if !view_model.task_cards.is_empty() && grid_area.height >= 3 && grid_area.width >= 20 {
            let msg = if !view_model.task_search_query.is_empty() {
                tr(&t!("No tasks match the current filter"))
            } else {
                tr(&t!("No tasks"))
            };
            let placeholder = Paragraph::new(msg)
                .alignment(ratatui::layout::Alignment::Center)
                .style(Style::default().fg(theme.muted));
            let y = grid_area.y.saturating_add(grid_area.height / 2);
            let placeholder_area = Rect {
                x: grid_area.x,
                y,
                width: grid_area.width,
                height: 1,
            };
            frame.render_widget(placeholder, placeholder_area);
        }
        return;
    }

    let focused_task_idx = match view_model.focus_element {
        DashboardFocusState::ExistingTask(idx) | DashboardFocusState::TaskCard(idx) => Some(idx),
        _ => None,
    };

    let focused_task_pos = focused_task_idx.and_then(|idx| view_model.filtered_task_position(idx));
    let total_tasks = filtered_task_indices.len();
    let columns = geom.columns.max(1) as usize;
    let rows = geom.rows as usize;

    let total_rows = total_tasks.div_ceil(columns);
    let max_row_offset = total_rows.saturating_sub(rows);
    view_model.task_list_max_row_offset = u16::try_from(max_row_offset).unwrap_or(u16::MAX);

    // `scroll_offset` is a row offset (not a task index) so we can scroll smoothly by row in the grid.
    let mut row_offset = (view_model.scroll_offset as usize).min(max_row_offset);

    if view_model.task_list_follow_focus {
        if let Some(focused_task_pos) = focused_task_pos {
            let focused_row = focused_task_pos / columns;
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
    for (cell_index, filtered_pos) in (start..end).enumerate() {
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

        let task_idx = filtered_task_indices[filtered_pos];
        let Ok(card_guard) = view_model.task_cards[task_idx].lock() else {
            continue;
        };

        let is_selected = matches!(
            view_model.focus_element,
            DashboardFocusState::ExistingTask(idx) if idx == task_idx
        );

        let inbox_view = view_model.card_inbox_view(&card_guard);
        let (hit_zones, task_state) = render_compact_task_card(
            frame,
            rect,
            &card_guard,
            inbox_view.as_ref(),
            theme,
            is_selected,
        );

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

        // Record arena output areas for mouse-scroll hit testing so the
        // ViewModel can route scroll events to the correct arena pane.
        if let Some(out_left) = hit_zones.arena_output_left {
            view_model.last_arena_output_areas.push((task_idx, ArenaSide::Left, out_left));
        }
        if let Some(out_right) = hit_zones.arena_output_right {
            view_model.last_arena_output_areas.push((task_idx, ArenaSide::Right, out_right));
        }
    }
}

/// Truncate `text` so its **display width** (not char count) fits within
/// `max_width` terminal columns.  Wide characters (emoji, CJK) occupy 2
/// columns each, so a naïve `chars().count()` check would undercount and
/// allow content to overflow the intended cell width.
///
/// When truncation is needed the last visible position is replaced with `…`
/// (1 column wide).
fn truncate_to_width(text: &str, max_width: usize) -> String {
    use unicode_width::UnicodeWidthChar;

    if max_width == 0 {
        return String::new();
    }

    // Fast path: measure the full string's display width first.
    let total_width: usize = text.chars().map(|ch| ch.width().unwrap_or(0)).sum();
    if total_width <= max_width {
        return text.to_string();
    }

    if max_width <= 1 {
        return "…".to_string();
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
    out
}

#[derive(Debug, Default, Clone, Copy)]
struct TaskCardHitZones {
    info_rect: Option<Rect>,
    logs_rect: Option<Rect>,
    open_rect: Option<Rect>,
    stop_rect: Option<Rect>,
    arena_keep_left: Option<Rect>,
    arena_keep_right: Option<Rect>,
    arena_output_left: Option<Rect>,
    arena_output_right: Option<Rect>,
}

fn render_compact_task_card(
    frame: &mut Frame<'_>,
    area: Rect,
    card: &TaskExecutionViewModel,
    inbox: Option<&CardInboxView>,
    theme: &Theme,
    is_selected: bool,
) -> (TaskCardHitZones, TaskState) {
    frame.render_widget(Clear, area);

    let mut hit_zones = TaskCardHitZones::default();

    let state = card.task.state;
    let is_battle_complete = card.battle_complete;
    let is_reprompt_state = state == TaskState::Paused;
    let is_completion_state = matches!(state, TaskState::Completed | TaskState::Merged);
    let is_failed_state = state == TaskState::Failed;
    let is_cancelled_state = state == TaskState::Cancelled;
    let border_color = if is_selected {
        theme.border_focused
    } else {
        theme.border
    };
    let card_bg = theme.bg;

    let title_prefix = match state {
        TaskState::Completed if is_battle_complete => "⚔ ".to_string(),
        TaskState::Completed => format!("✓ [{}] ", tr(&t!("DONE", ctx = "task card title tag"))),
        TaskState::Failed if is_battle_complete => "⚔ ".to_string(),
        TaskState::Merged => format!("✓ [{}] ", tr(&t!("MERGED", ctx = "task card title tag"))),
        TaskState::Failed => "✗ ".to_string(),
        TaskState::Cancelled => "✗ ".to_string(),
        _ => String::new(),
    };
    let title = format!("{}{}", title_prefix, card.title);
    let title_style = if is_reprompt_state {
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
    } else if is_completion_state || is_battle_complete {
        Style::default().fg(theme.success).add_modifier(Modifier::BOLD)
    } else if is_failed_state || is_cancelled_state {
        Style::default().fg(theme.error).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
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
        Some((tr(&t!("Interrupt", ctx = "task card action")), true))
    } else if state == TaskState::Paused {
        Some((tr(&t!("Kill", ctx = "task card action")), true))
    } else if matches!(
        state,
        TaskState::Stopped
            | TaskState::Completed
            | TaskState::Failed
            | TaskState::Cancelled
            | TaskState::Merged
    ) {
        Some((tr(&t!("Clear", ctx = "task card action")), false))
    } else {
        None
    };
    let action_is_destructive = matches!(action_label, Some((_, true)));

    let action_style = if matches!(card.focus_element, TaskExecutionFocusState::StopButton) {
        let bg = if action_is_destructive {
            theme.error
        } else {
            theme.primary
        };
        Style::default().fg(theme.bg).bg(bg).add_modifier(Modifier::BOLD)
    } else if action_is_destructive {
        Style::default().fg(theme.error).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    };

    let (bottom_line, bottom_hit_zones) = if is_selected {
        let info_label = tr(&t!("Info", ctx = "task card action"));
        let logs = tr(&t!("Logs", ctx = "task card action"));
        // The `*` marks the logs pane as shown; it is a marker, not text.
        let logs_label = if !card.arena_originated && card.show_logs {
            format!("{logs}*")
        } else {
            logs
        };
        let open_label = tr(&t!("Open", ctx = "task card action"));

        let info_style = Style::default().fg(theme.primary).add_modifier(Modifier::BOLD);
        let open_style = info_style;
        let logs_style = if card.arena_originated {
            Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
        } else if card.show_logs {
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
        };

        let mut segments: Vec<(&str, String, Style)> = vec![
            ("info", info_label, info_style),
            ("logs", logs_label, logs_style),
            ("open", open_label, open_style),
        ];
        if let Some((action, _)) = action_label {
            segments.push(("action", action, action_style));
        }

        let mut spans: Vec<Span> = Vec::new();
        for (idx, (_, label, style)) in segments.iter().enumerate() {
            spans.push(Span::styled(label.clone(), *style));
            if idx + 1 < segments.len() {
                spans.push(Span::raw(" "));
            }
        }

        let line = Line::from(spans).right_aligned();
        let titles_area = Rect {
            x: area.x.saturating_add(1),
            y: area.y + area.height.saturating_sub(1),
            width: area.width.saturating_sub(2),
            height: 1,
        };
        let line_width = line.width() as u16;
        let mut cursor_x =
            titles_area.x.saturating_add(titles_area.width.saturating_sub(line_width));

        let mut zones = TaskCardHitZones::default();
        for (idx, (key, label, _)) in segments.iter().enumerate() {
            let width = UnicodeWidthStr::width(label.as_str()) as u16;
            let rect = Rect::new(cursor_x, titles_area.y, width, 1);
            match *key {
                "info" => zones.info_rect = Some(rect),
                "logs" => zones.logs_rect = Some(rect),
                "open" => zones.open_rect = Some(rect),
                "action" => zones.stop_rect = Some(rect),
                _ => {}
            }
            cursor_x = cursor_x.saturating_add(width);
            if idx + 1 < segments.len() {
                cursor_x = cursor_x.saturating_add(1);
            }
        }

        (Some(line), zones)
    } else {
        (None, TaskCardHitZones::default())
    };

    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme.bg))
        .title(Span::styled(
            truncate_to_width(&title, area.width.saturating_sub(4) as usize),
            title_style,
        ));
    if let Some(line) = bottom_line {
        block = block.title_bottom(line);
    }

    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height > 0 && inner.width > 0 {
        frame.render_widget(Block::default().style(Style::default().bg(card_bg)), inner);
    }
    if inner.height == 0 || inner.width == 0 {
        return (hit_zones, state);
    }

    let repo_name = std::path::Path::new(&card.metadata.repository)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&card.metadata.repository);

    let repo_branch = format!("{} • {}", repo_name, card.metadata.branch);
    let repo_branch = truncate_to_width(&repo_branch, inner.width as usize);

    let idle_icon = if let Some(spinner) = theme.spinners.get("idle_pause") {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        spinner.current_frame(now).text.clone()
    } else {
        "⏸".to_string()
    };

    let (state_icon, state_color, state_label) = match state {
        TaskState::Queued | TaskState::Provisioning => (
            "◌".to_string(),
            theme.warning,
            tr(&t!("Queued", ctx = "task state")),
        ),
        TaskState::Paused => (
            idle_icon,
            theme.warning,
            tr(&t!("Idle", ctx = "task state")),
        ),
        TaskState::Running | TaskState::Pausing | TaskState::Resuming => (
            "●".to_string(),
            theme.accent,
            tr(&t!("Running", ctx = "task state")),
        ),
        TaskState::Stopping => (
            "●".to_string(),
            theme.warning,
            tr(&t!("Stopping", ctx = "task state")),
        ),
        TaskState::Stopped => (
            "■".to_string(),
            theme.muted,
            tr(&t!("Stopped", ctx = "task state")),
        ),
        TaskState::Completed if is_battle_complete => (
            "⚔".to_string(),
            theme.success,
            tr(&t!("Battle Complete", ctx = "task state")),
        ),
        TaskState::Completed => (
            "✓".to_string(),
            theme.success,
            tr(&t!("Completed", ctx = "task state")),
        ),
        TaskState::Merged => (
            "✓".to_string(),
            theme.success,
            tr(&t!("Merged", ctx = "task state")),
        ),
        TaskState::Failed if is_battle_complete => (
            "⚔".to_string(),
            theme.error,
            tr(&t!("Battle Failed", ctx = "task state")),
        ),
        TaskState::Failed => (
            "✗".to_string(),
            theme.error,
            tr(&t!("Failed", ctx = "task state")),
        ),
        TaskState::Cancelled => (
            "✗".to_string(),
            theme.error,
            tr(&t!("Cancelled", ctx = "task state")),
        ),
        TaskState::Draft => (
            "◌".to_string(),
            theme.muted,
            tr(&t!("Draft", ctx = "task state")),
        ),
    };

    let status_left = format!(
        "{} {} • {}",
        state_icon, state_label, card.metadata.timestamp
    );

    let is_active_state = matches!(
        state,
        TaskState::Queued
            | TaskState::Provisioning
            | TaskState::Running
            | TaskState::Pausing
            | TaskState::Resuming
            | TaskState::Stopping
    );
    let status_style = if is_reprompt_state
        || is_completion_state
        || is_battle_complete
        || is_failed_state
        || is_cancelled_state
    {
        Style::default().fg(state_color).add_modifier(Modifier::BOLD)
    } else if is_active_state {
        Style::default().fg(state_color)
    } else {
        Style::default().fg(state_color).add_modifier(Modifier::DIM)
    };

    let is_arena_card = card.arena.is_some();
    let content_pad_x = 1u16;
    let content_pad_y = if is_arena_card { 0u16 } else { 1u16 };
    let content_x = inner.x.saturating_add(content_pad_x);
    let content_y = inner.y.saturating_add(content_pad_y);
    let content_width = inner.width.saturating_sub(content_pad_x.saturating_mul(2));
    let content_height = inner.height.saturating_sub(content_pad_y.saturating_mul(2));

    // A waiting session's card leads with why it is where it is in the inbox
    // (`specs/Inbox-Prioritization.md` § "TUI dashboard"), on the row above
    // its content, which a compact card otherwise leaves blank.
    if let Some(inbox) = inbox.filter(|_| content_pad_y > 0 && content_width > 0) {
        frame.render_widget(
            Paragraph::new(truncate_to_width(
                &inbox.explanation,
                content_width as usize,
            ))
            .style(Style::default().fg(theme.text)),
            Rect {
                x: content_x,
                y: inner.y,
                width: content_width,
                height: 1,
            },
        );
    }

    let show_arena_metadata = !is_arena_card || content_height >= ARENA_MIN_CARD_HEIGHT;
    if show_arena_metadata {
        // Row 0: repo/branch
        if content_height >= 1 && content_width > 0 {
            frame.render_widget(
                Paragraph::new(repo_branch).style(Style::default().fg(theme.muted)),
                Rect {
                    x: content_x,
                    y: content_y,
                    width: content_width,
                    height: 1,
                },
            );
        }

        // Row 1: status + action button (right aligned)
        let status_row = Rect {
            x: content_x,
            y: content_y.saturating_add(1),
            width: content_width,
            height: 1,
        };

        if inner.height >= 2 {
            frame.render_widget(
                Paragraph::new(truncate_to_width(&status_left, status_row.width as usize))
                    .style(status_style),
                status_row,
            );
            // A waiting session's priority chip and warmth indicator, at the
            // row's right; the status keeps its place on the left.
            if let Some(chips) = inbox.and_then(|inbox| inbox_chips_line(inbox, theme)) {
                let chips_width = chips.width() as u16;
                let status_width = UnicodeWidthStr::width(status_left.as_str()) as u16;
                if status_width.saturating_add(chips_width).saturating_add(1) <= status_row.width {
                    frame.render_widget(Paragraph::new(chips.right_aligned()), status_row);
                }
            }
        }
    }

    if let Some(arena) = &card.arena {
        // Row 2+: arena panes
        let arena_area = if show_arena_metadata {
            Rect {
                x: content_x,
                y: content_y.saturating_add(2),
                width: content_width,
                height: content_height.saturating_sub(2),
            }
        } else {
            Rect {
                x: content_x,
                y: content_y,
                width: content_width,
                height: content_height,
            }
        };
        if arena_area.height >= 3 {
            let arena_zones = render_arena_task_contents(frame, arena_area, arena, theme, card_bg);
            hit_zones.arena_keep_left = arena_zones.keep_left;
            hit_zones.arena_keep_right = arena_zones.keep_right;
            hit_zones.arena_output_left = arena_zones.output_left;
            hit_zones.arena_output_right = arena_zones.output_right;
        }
    } else if content_height >= 3 {
        // Row 2+: default shows metrics summary; toggle to activity logs via show_logs.
        let max_lines = content_height.saturating_sub(2) as usize;
        if max_lines > 0 {
            let mut lines: Vec<(String, Style)> = Vec::new();
            match &card.card_type {
                TaskCardType::Active {
                    activity_entries, ..
                } => {
                    if card.show_logs && !card.arena_originated {
                        // Toggled on: show activity log entries (previous default)
                        let mut selected: Vec<&AgentActivityRow> =
                            activity_entries.iter().rev().take(max_lines).collect();
                        selected.reverse();
                        for entry in selected {
                            let line = match entry {
                                AgentActivityRow::AgentThought { thought } => {
                                    format!("💭 {}", thought)
                                }
                                AgentActivityRow::AgentEdit { file_path, .. } => {
                                    format!("📝 {}", file_path)
                                }
                                AgentActivityRow::AgentRead { file_path, .. } => {
                                    format!("📖 {}", file_path)
                                }
                                AgentActivityRow::AgentDeleted { file_path, .. } => {
                                    format!("🗑 {}", file_path)
                                }
                                AgentActivityRow::UserInput { author, .. } => {
                                    format!("👤 {}", author)
                                }
                                AgentActivityRow::ToolUse { tool_name, .. } => {
                                    format!("🔧 {}", tool_name)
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
                                    let summary = if *is_update {
                                        t!("Updated ({$done}/{$total})", ctx = "plan summary")
                                    } else {
                                        t!("Plan ({$done}/{$total})", ctx = "plan summary")
                                    };
                                    format!("📋 {}", tr(&summary))
                                }
                                AgentActivityRow::AgentQuestion(q) => {
                                    // Blocked marker in the dashboard card's
                                    // compact activity log (inbox-on-stop cue).
                                    let icon = if q.is_unanswered() { "❓" } else { "✅" };
                                    format!("{icon} {}", q.prompt)
                                }
                            };
                            lines.push((line, Style::default().fg(theme.text)));
                        }
                    } else {
                        // Default: show agent name + elapsed time + token counts
                        let agent_name = card
                            .task
                            .agents
                            .first()
                            .and_then(|a| a.display_name.as_deref())
                            .or_else(|| card.task.agents.first().map(|a| a.model.as_str()))
                            .map(str::to_string)
                            .unwrap_or_else(|| tr(&t!("Agent")));
                        lines.push((
                            agent_name,
                            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                        ));

                        let now = chrono::Utc::now();
                        let time_str = if let Some(total) = card.elapsed(now) {
                            let running = card.running_duration(now);
                            format_time_breakdown(total, running, false)
                        } else {
                            "—".to_string()
                        };
                        let out_tokens = format_tokens(card.estimated_output_tokens);
                        let metrics_line = format!("⏱ {}  ↓{}", time_str, out_tokens);
                        lines.push((
                            metrics_line,
                            Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                        ));
                    }
                }
                TaskCardType::Completed {
                    delivery_indicators,
                }
                | TaskCardType::Merged {
                    delivery_indicators,
                } => {
                    if !delivery_indicators.is_empty() {
                        lines.push((delivery_indicators.clone(), Style::default().fg(theme.text)));
                    }
                    // Also show final metrics for completed/merged cards
                    let now = chrono::Utc::now();
                    let time_str = if let Some(total) = card.elapsed(now) {
                        let running = card.running_duration(now);
                        format_time_breakdown(total, running, false)
                    } else {
                        "—".to_string()
                    };
                    let out_tokens = format_tokens(card.estimated_output_tokens);
                    let metrics_line = format!("⏱ {}  ↓{}", time_str, out_tokens);
                    lines.push((
                        metrics_line,
                        Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                    ));
                }
            }

            for (idx, (line, style)) in lines.into_iter().take(max_lines).enumerate() {
                frame.render_widget(
                    Paragraph::new(truncate_to_width(&line, content_width as usize)).style(style),
                    Rect {
                        x: content_x,
                        y: content_y.saturating_add(2 + idx as u16),
                        width: content_width,
                        height: 1,
                    },
                );
            }
        }
    }

    hit_zones.info_rect = bottom_hit_zones.info_rect;
    hit_zones.logs_rect = bottom_hit_zones.logs_rect;
    hit_zones.open_rect = bottom_hit_zones.open_rect;
    hit_zones.stop_rect = bottom_hit_zones.stop_rect;
    (hit_zones, state)
}

/// The priority chip (none for `normal`) and the compact warmth indicator of
/// a waiting session's card, joined by " · "; `None` when it has neither.
fn inbox_chips_line(inbox: &CardInboxView, theme: &Theme) -> Option<Line<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    if let Some((level, label)) = inbox
        .priority
        .and_then(|level| priority_chip(level).map(|label| (level, label)))
    {
        let color = match level {
            SessionPriority::Urgent => theme.error,
            SessionPriority::High => theme.warning,
            SessionPriority::Normal | SessionPriority::Low => theme.muted,
        };
        spans.push(Span::styled(
            label,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(warmth) = &inbox.warmth {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", Style::default().fg(theme.muted)));
        }
        let color = match warmth.tone {
            WarmthTone::Warm => theme.success,
            WarmthTone::Expiring => theme.warning,
            WarmthTone::Cold => theme.muted,
        };
        spans.push(Span::styled(
            warmth.label.clone(),
            Style::default().fg(color),
        ));
    }
    (!spans.is_empty()).then(|| Line::from(spans))
}

/// Hit zones returned by arena task rendering — keep buttons for winner
/// selection and output areas for mouse-scroll routing.
#[derive(Debug, Default, Clone, Copy)]
struct ArenaContentHitZones {
    keep_left: Option<Rect>,
    keep_right: Option<Rect>,
    output_left: Option<Rect>,
    output_right: Option<Rect>,
}

fn render_arena_task_contents(
    frame: &mut Frame<'_>,
    area: Rect,
    arena: &crate::view_model::task_execution::ArenaTaskViewModel,
    theme: &Theme,
    background: Color,
) -> ArenaContentHitZones {
    if area.width == 0 || area.height == 0 {
        return ArenaContentHitZones::default();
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

    let (keep_left, output_left) =
        render_arena_side(frame, left_area, &arena.left, arena, theme, background);
    let (keep_right, output_right) =
        render_arena_side(frame, right_area, &arena.right, arena, theme, background);

    ArenaContentHitZones {
        keep_left,
        keep_right,
        output_left,
        output_right,
    }
}

/// Render one side of an arena card. Returns (keep_button_rect, output_area_rect).
fn render_arena_side(
    frame: &mut Frame<'_>,
    area: Rect,
    side: &crate::view_model::task_execution::ArenaSideViewModel,
    arena: &crate::view_model::task_execution::ArenaTaskViewModel,
    theme: &Theme,
    background: Color,
) -> (Option<Rect>, Option<Rect>) {
    if area.width == 0 || area.height == 0 {
        return (None, None);
    }

    let (border_color, label, label_style, is_keep_action) = match side.outcome {
        ArenaOutcome::Winner => (
            theme.success,
            tr(&t!("Winner", ctx = "arena outcome")),
            Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
            false,
        ),
        ArenaOutcome::Loser => (
            theme.error,
            tr(&t!("Loser", ctx = "arena outcome")),
            Style::default().fg(theme.error).add_modifier(Modifier::BOLD),
            false,
        ),
        ArenaOutcome::Running => {
            if arena.is_finalized() {
                (
                    theme.dim_border,
                    String::new(),
                    Style::default().fg(theme.muted),
                    false,
                )
            } else {
                // Use neutral borders for all running sides until a winner is
                // picked.  Colored borders before the decision are distracting
                // and visually suggest a verdict that hasn't happened yet.
                (
                    theme.border,
                    tr(&t!("Keep", ctx = "arena action")),
                    Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
                    true,
                )
            }
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(background));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return (None, None);
    }

    // Header row: agent name (left) + Keep/Winner/Loser label (right).
    let header = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    let agent_name = side.agent.display_name();
    // Prefix agent name with a state indicator icon for visual hierarchy.
    let (state_icon, _icon_color) = match side.state {
        TaskState::Completed | TaskState::Merged => ("✓ ", theme.success),
        TaskState::Failed | TaskState::Cancelled => ("✗ ", theme.error),
        TaskState::Running | TaskState::Pausing | TaskState::Resuming | TaskState::Stopping => {
            ("● ", theme.warning)
        }
        TaskState::Queued | TaskState::Provisioning => ("◌ ", theme.muted),
        _ => ("", theme.muted),
    };
    let agent_label = format!("{}{}", state_icon, agent_name);
    let show_metrics_inline = inner.height <= 1;
    let left_text = if show_metrics_inline {
        // Compact metrics inline when the arena side pane is too short for a
        // separate metrics row. Shows "AgentName | 1m23s 123out" instead
        // of the last log line, because token counts are more informative than
        // a truncated output snippet.
        let now = chrono::Utc::now();
        let time_str = side.elapsed(now).map(format_elapsed).unwrap_or_else(|| "—".to_string());
        let out_tokens = format_tokens(side.estimated_output_tokens);
        let metrics = tr(&t!(
            "{$time_str} {$out_tokens}out",
            ctx = "elapsed time, output tokens"
        ));
        format!("{} | {}", agent_label, metrics)
    } else {
        agent_label
    };
    let action_width = UnicodeWidthStr::width(label.as_str()) as u16;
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
        frame.render_widget(
            Paragraph::new(label.as_str()).style(label_style),
            right_area,
        );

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
        let time_str = if let Some(total) = side.elapsed(now) {
            let running = side.running_duration(now);
            format_time_breakdown(total, running, true)
        } else {
            "—".to_string()
        };
        let out_tokens = format_tokens(side.estimated_output_tokens);
        let metrics_text = format!(
            "{} | {}",
            time_str,
            tr(&t!("{$out_tokens}out", ctx = "output tokens"))
        );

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

    // Thin separator line between metrics and output for visual hierarchy.
    let has_separator = inner.height >= 4;
    if has_separator {
        let sep_y = inner.y.saturating_add(2);
        let separator = "─".repeat(inner.width as usize);
        frame.render_widget(
            Paragraph::new(truncate_to_width(&separator, inner.width as usize))
                .style(Style::default().fg(theme.dim_border)),
            Rect {
                x: inner.x,
                y: sep_y,
                width: inner.width,
                height: 1,
            },
        );
    }

    // Render recent output lines below the metrics/separator row so the user
    // can see agent responses in the arena panes (especially non-interactive mode).
    let output_rows_needed = if has_separator { 4 } else { 3 };
    let mut output_area_rect = None;
    if inner.height >= output_rows_needed {
        let output_start_y = inner.y.saturating_add(if has_separator { 3 } else { 2 });
        let max_output_lines =
            (inner.height.saturating_sub(if has_separator { 3 } else { 2 })) as usize;

        // Record the output area rectangle for mouse-scroll hit testing.
        let out_rect = Rect {
            x: inner.x,
            y: output_start_y,
            width: inner.width,
            height: max_output_lines as u16,
        };
        output_area_rect = Some(out_rect);

        if side.recent_output.is_empty() {
            // Show a placeholder when no output has arrived yet.
            let placeholder = match side.state {
                TaskState::Running => tr(&t!("Waiting for response...")),
                TaskState::Queued | TaskState::Provisioning => tr(&t!("Queued...")),
                _ => String::new(),
            };
            if !placeholder.is_empty() {
                frame.render_widget(
                    Paragraph::new(truncate_to_width(&placeholder, inner.width as usize))
                        .style(Style::default().fg(theme.muted).add_modifier(Modifier::DIM)),
                    Rect {
                        x: inner.x,
                        y: output_start_y,
                        width: inner.width,
                        height: 1,
                    },
                );
            }
        } else {
            // Window into the output buffer respecting scroll_offset.
            // scroll_offset=0 means auto-follow at the tail (most recent lines).
            // Positive scroll_offset means the user scrolled back.
            let is_scrolled = side.scroll_offset > 0;

            // Reserve one line for the scroll indicator BEFORE calculating the
            // data window. Without this, the visible content shifts by one line
            // when the indicator appears/disappears, causing visual jitter.
            let indicator_line_count = if is_scrolled { 1_usize } else { 0 };
            let data_lines = max_output_lines.saturating_sub(indicator_line_count);

            let total = side.recent_output.len();
            let end = total.saturating_sub(side.scroll_offset);
            let start = end.saturating_sub(data_lines);

            // Render visible data lines from the buffer window.
            // VecDeque is not contiguous, so iterate via `.iter().skip().take()`.
            for (idx, line) in side.recent_output.iter().skip(start).take(end - start).enumerate() {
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

            // Render scroll-back indicator on the last line when scrolled.
            if is_scrolled && max_output_lines > 0 {
                let lines = side.scroll_offset;
                let indicator = format!(
                    "↑ {} ↑",
                    tr(&tn!(
                        "{$lines} line above",
                        "{$lines} lines above",
                        lines = lines
                    ))
                );
                let indicator_y = output_start_y + (max_output_lines as u16).saturating_sub(1);
                frame.render_widget(
                    Paragraph::new(truncate_to_width(&indicator, inner.width as usize))
                        .style(Style::default().fg(theme.muted).add_modifier(Modifier::DIM)),
                    Rect {
                        x: inner.x,
                        y: indicator_y,
                        width: inner.width,
                        height: 1,
                    },
                );
            }
        }
    }

    (keep_rect, output_area_rect)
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
    use crate::view_model::FilterControl;

    let repo_label = tr(&t!("repo: all", ctx = "task filter")); // TODO: bind to view_model
    let status_label = tr(&t!("status: all", ctx = "task filter")); // TODO: bind to view_model
    let creator_label = tr(&t!("creator: all", ctx = "task filter")); // TODO: bind to view_model

    let is_separator_focused = matches!(
        view_model.focus_element,
        DashboardFocusState::FilterBarSeparator
            | DashboardFocusState::FilterBarLine
            | DashboardFocusState::Filter(_)
    );
    let border_color = if is_separator_focused {
        theme.border_focused
    } else {
        theme.dim_border
    };
    let line_style = Style::default().fg(border_color);
    let label_style = Style::default().fg(theme.muted).add_modifier(Modifier::BOLD);
    let filter_style = Style::default().fg(theme.muted);

    let label_text = tr(&t!("TASKS", ctx = "task list heading"));
    let mut filters_text = format!("{}  {}  {}", repo_label, status_label, creator_label);

    let label_width = UnicodeWidthStr::width(label_text.as_str());
    let mut filters_width = UnicodeWidthStr::width(filters_text.as_str());

    let separators_width = 0;
    let total_fixed = label_width + filters_width + separators_width;
    let available = area.width as usize;

    if total_fixed > available {
        let budget = available.saturating_sub(label_width + separators_width);
        filters_text = truncate_to_width(&filters_text, budget);
        filters_width = UnicodeWidthStr::width(filters_text.as_str());
    }

    let remaining = available.saturating_sub(label_width + filters_width + separators_width);
    let left_line = remaining / 2;
    let mid_line = remaining - left_line;

    let line1_spans = vec![
        Span::styled("─".repeat(left_line), line_style),
        Span::styled(label_text, label_style),
        Span::styled("─".repeat(mid_line), line_style),
        Span::styled(filters_text, filter_style),
    ];

    frame.render_widget(Paragraph::new(Line::from(line1_spans)), area);

    // Register individual hit zones for each filter button so they're clickable
    // independently. The filter buttons sit on the single rendered line.
    let filter_line_y = area.y;

    let right_edge = area.x + area.width;
    let filters_start_x = right_edge.saturating_sub(1).saturating_sub(filters_width as u16);
    let mut cursor_x = filters_start_x;

    hit_registry.register(
        Rect::new(cursor_x, filter_line_y, repo_label.len() as u16 + 2, 1),
        MouseAction::EditFilter(FilterControl::Repository),
    );
    cursor_x = cursor_x.saturating_add(repo_label.len() as u16 + 2 + 2);
    hit_registry.register(
        Rect::new(cursor_x, filter_line_y, status_label.len() as u16 + 2, 1),
        MouseAction::EditFilter(FilterControl::Status),
    );
    cursor_x = cursor_x.saturating_add(status_label.len() as u16 + 2 + 2);
    hit_registry.register(
        Rect::new(cursor_x, filter_line_y, creator_label.len() as u16 + 2, 1),
        MouseAction::EditFilter(FilterControl::Creator),
    );

    // Register the rest of the filter bar area for general focus (clicking the label area).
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

    // Build the right-aligned token summary (only shown when there are tokens).
    let token_summary = if view_model.footer.session_output_tokens > 0 {
        let tokens = format_tokens(view_model.footer.session_output_tokens);
        format!(
            "↓ {}",
            tr(&t!("{$tokens} total out", ctx = "output tokens"))
        )
    } else {
        String::new()
    };
    let token_width = UnicodeWidthStr::width(token_summary.as_str()) as u16;

    // Split footer area: [shortcuts | spacer | token_summary | 2px right pad]
    let (shortcuts_area, token_area) =
        if !token_summary.is_empty() && footer_area.width > token_width + 4 {
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(1), Constraint::Length(token_width + 2)])
                .split(footer_area);
            (chunks[0], Some(chunks[1]))
        } else {
            (footer_area, None)
        };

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
            crate::l10n::tr(&shortcut.operation.description()),
            style,
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        shortcuts_area,
    );

    // Render right-aligned token summary if there's room.
    if let Some(token_rect) = token_area {
        frame.render_widget(
            Paragraph::new(token_summary)
                .style(Style::default().fg(theme.muted).bg(theme.bg))
                .alignment(ratatui::layout::Alignment::Right),
            token_rect,
        );
    }
}

/// Format a DraftSaveState for display.
/// Currently unused; retained for future status footer enhancements.
#[allow(dead_code)]
fn format_save_state(state: &DraftSaveState) -> String {
    match state {
        DraftSaveState::Unsaved => tr(&t!("Unsaved", ctx = "draft save state")),
        DraftSaveState::Saving => tr(&t!("Saving...", ctx = "draft save state")),
        DraftSaveState::Saved => tr(&t!("Saved", ctx = "draft save state")),
        DraftSaveState::Error => tr(&t!("Error", ctx = "draft save state")),
    }
}
