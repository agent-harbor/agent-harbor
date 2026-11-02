// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Viewer View Layer
//!
//! This module contains the Ratatui rendering functions for the session viewer
//! interface. It follows the same separation principles as the dashboard view,
//! keeping all presentation logic isolated from event handling and state
//! updates.

use crate::view::draft_card::render_draft_card;
use crate::view::{HitTestRegistry, Theme};
use crate::view_model::TaskEntryViewModel;
use crate::view_model::session_viewer_model::{
    GutterConfig, GutterPosition, SearchState, SessionViewerFocusState, SessionViewerMode,
    SessionViewerMouseAction, SessionViewerViewModel, TerminalOutputSpan,
};
use ah_recorder::{LineIndex, ScreenLineIndex, TerminalState};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
// tracing::debug not currently used in this module
use vt100;

/// Convert ANSI bytes to Ratatui spans using manual ANSI parsing.
///
/// `default_bg` is the theme background color used when a cell has `vt100::Color::Default`
/// as its background. This prevents cells from falling back to `Color::Reset` (terminal
/// native background, usually black) which would create dark patches in themed viewports.
fn ansi_bytes_to_spans(bytes: &[u8], default_bg: Color) -> Vec<Span<'static>> {
    if bytes.is_empty() {
        return vec![Span::raw("")];
    }

    // Convert the raw bytes to owned string (lossy is fine for arbitrary bytes)
    let s = String::from_utf8_lossy(bytes).into_owned();

    // Use the existing manual ANSI parsing
    ansi_content_to_spans(&s, default_bg)
}

/// Convert VT100 ANSI content to Ratatui spans with proper styling.
///
/// `default_bg` is substituted for `vt100::Color::Default` on background colors so that
/// cells without an explicit background inherit the TUI theme rather than `Color::Reset`.
fn ansi_content_to_spans(content: &str, default_bg: Color) -> Vec<Span<'static>> {
    if content.is_empty() {
        return vec![Span::raw(String::new())];
    }

    // Parse the ANSI content to recreate VT100 styling
    let mut parser = vt100::Parser::new(1, 1000, 0); // 1 row, wide enough for content
    parser.process(content.as_bytes());

    let screen = parser.screen();
    let mut spans = Vec::new();
    let mut current_style = Style::default();
    let mut current_text = String::new();

    // Process each cell in the first row
    let (_rows, cols) = screen.size();
    for col in 0..cols {
        if let Some(cell) = screen.cell(0, col) {
            let ch = match cell.contents().chars().next() {
                Some(c) if !c.is_control() => c,
                _ => ' ',
            };

            // Build the style for this cell
            let mut cell_style = Style::default();

            // Foreground color: Default → Reset is fine; the terminal picks the
            // correct foreground from the parent widget style.
            let fg = cell.fgcolor();
            cell_style = cell_style.fg(map_vt100_fg_color(fg));

            // Background color: Default → theme background so cells don't fall back
            // to the terminal's native black.
            let bg = cell.bgcolor();
            cell_style = cell_style.bg(map_vt100_bg_color(bg, default_bg));

            // Text modifiers
            if cell.bold() {
                cell_style = cell_style.add_modifier(Modifier::BOLD);
            }
            if cell.italic() {
                cell_style = cell_style.add_modifier(Modifier::ITALIC);
            }
            if cell.underline() {
                cell_style = cell_style.add_modifier(Modifier::UNDERLINED);
            }
            if cell.inverse() {
                cell_style = cell_style.add_modifier(Modifier::REVERSED);
            }

            // If style changed, flush current text as a span
            if cell_style != current_style && !current_text.is_empty() {
                spans.push(Span::styled(current_text, current_style));
                current_text = String::new();
            }

            current_style = cell_style;
            current_text.push(ch);

            // Handle wide characters
            let (_rows, cols) = screen.size();
            if cell.is_wide() && col + 1 < cols {
                // Skip the next cell as it's part of this wide character
                // The VT100 parser should handle this properly
            }
        }
    }

    // Flush remaining text
    if !current_text.is_empty() {
        spans.push(Span::styled(current_text, current_style));
    }

    if spans.is_empty() {
        vec![Span::raw(String::new())]
    } else {
        spans
    }
}

/// Map a VT100 foreground color to a Ratatui color.
///
/// `Default` maps to `Color::Reset` which lets Ratatui inherit the foreground from the
/// parent widget style — this is the correct behaviour for foreground text.
fn map_vt100_fg_color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Map a VT100 background color to a Ratatui color.
///
/// `Default` maps to `default_bg` (the TUI theme background) instead of `Color::Reset`.
/// `Color::Reset` would resolve to the terminal's native background (usually black) which
/// creates dark patches in themed viewports — particularly visible with Codex, which emits
/// many cells with `vt100::Color::Default` backgrounds.
fn map_vt100_bg_color(c: vt100::Color, default_bg: Color) -> Color {
    match c {
        vt100::Color::Default => default_bg,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Render the session viewer interface
pub fn render_session_viewer(
    frame: &mut Frame<'_>,
    view_model: &mut SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) {
    let area = frame.area();
    // Paint the full viewport with the app background so no terminal pixels bleed through.
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

    let status_height = 1u16;

    // Check if task entry should be positioned inline (at a specific line)
    let inline_task_entry =
        view_model.task_entry_visible && view_model.current_snapshot_index.is_some();

    if inline_task_entry {
        // Inline positioning: task entry is inserted between terminal lines
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(status_height)])
            .split(area);

        let (terminal_area, status_area) = (chunks[0], chunks[1]);

        render_terminal_content(frame, terminal_area, view_model, hit_registry, theme);

        if let Some(search) = &view_model.search_state {
            render_search_overlay(frame, search, theme);
        }

        render_status_bar(frame, status_area, view_model, hit_registry, theme);
    } else {
        // Bottom positioning: task entry at bottom (legacy behavior or replay mode)
        let overlay_height = if view_model.task_entry_visible {
            Some(view_model.task_entry.full_height())
        } else {
            None
        };
        let has_overlay = overlay_height.is_some();

        let chunks = if let Some(overlay) = overlay_height {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(1),
                    Constraint::Length(overlay),
                    Constraint::Length(status_height),
                ])
                .split(area)
        } else {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(status_height)])
                .split(area)
        };

        let (terminal_area, draft_card_area, status_area) = if has_overlay {
            (chunks[0], Some(chunks[1]), chunks[2])
        } else {
            (chunks[0], None, chunks[1])
        };

        render_terminal_content(frame, terminal_area, view_model, hit_registry, theme);

        if let Some(task_entry_area) = draft_card_area {
            if view_model.task_entry_visible {
                frame.render_widget(Clear, task_entry_area);
                render_instruction_entry(frame, task_entry_area, &view_model.task_entry, theme);
            }
        }

        if let Some(search) = &view_model.search_state {
            render_search_overlay(frame, search, theme);
        }

        render_status_bar(frame, status_area, view_model, hit_registry, theme);
    }

    // The recorded-changes management modal renders on top of everything.
    if let Some(modal) = &view_model.changes_modal {
        render_changes_modal(frame, area, modal, theme);
    }

    // The `?` keyboard-shortcut help modal (shared with the Agent Activity view)
    // renders as the topmost overlay, with key labels sourced from the keymap.
    if view_model.show_shortcut_help() {
        // The native SessionViewer resolves keys against the default keymap, so
        // the help labels are sourced from the same default keymap here.
        let settings = crate::settings::Settings::default();
        let entries = crate::view::dialogs::build_session_viewer_shortcuts(&settings);
        crate::view::dialogs::render_shortcut_help_entries(frame, area, &entries, theme);
    }
}

/// Render the recorded-changes management modal
/// (`specs/Agent-Activity-TUI-PRD.md` §Snapshot Management Modal).
fn render_changes_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    modal: &crate::view_model::changes_modal::ChangesModalViewModel,
    theme: &Theme,
) {
    let width = area.width.saturating_sub(8).clamp(20, 84);
    let height = (modal.rows.len() as u16 + 6).min(area.height.saturating_sub(2)).max(6);
    // Positioning shared with every other centered modal (M3 consolidation).
    let modal_area = ah_mux_ah::overlay::centered_overlay_rect(area, width, height);

    let total_mb = modal.total_bytes() / (1024 * 1024);
    let reclaimable_mb = modal.total_reclaimable_bytes() / (1024 * 1024);
    let snap_count = modal.rows.len();
    let title = format!(
        " Snapshots — {snap_count} snaps · {total_mb} MB   reclaimable: {reclaimable_mb} MB "
    );
    // Draw the modal box (Clear + bordered titled block) through the shared
    // overlay-box primitive so the overlay mechanics live once (M3); the
    // snapshot rows are drawn into the returned inner rect as before.
    let box_spec = ah_mux_ah::overlay::OverlayBoxSpec {
        border_style: Some(Style::default().fg(theme.border)),
        background: Style::default().bg(theme.bg),
        title: Some(Line::from(title)),
        ..ah_mux_ah::overlay::OverlayBoxSpec::new(modal_area)
    };
    let inner = ah_mux_ah::overlay::render_overlay_box(&box_spec, frame.buffer_mut());

    let mut lines: Vec<Line> = Vec::new();
    for (idx, row) in modal.rows.iter().enumerate() {
        let checkbox = if row.pinned {
            "[·]"
        } else if row.selected {
            "[x]"
        } else {
            "[ ]"
        };
        let size_mb = row.nominal_bytes / (1024 * 1024);
        let detail = if row.pinned {
            let reason = row.pinned_reason.as_deref().unwrap_or("pinned");
            format!("— {reason}")
        } else if row.reportability == "reclaimable" {
            let recl_mb = row.effective_reclaimable() / (1024 * 1024);
            format!("{size_mb} MB  ({recl_mb} MB reclaimable)")
        } else {
            format!("{size_mb} MB")
        };
        let time_label = &row.time_label;
        let label = &row.label;
        let text = format!("{checkbox} {time_label}  {label}  {detail}");
        let mut style = if row.pinned {
            Style::default().fg(theme.muted)
        } else {
            Style::default().fg(theme.text)
        };
        if idx == modal.focus {
            style = style.add_modifier(Modifier::REVERSED);
        }
        lines.push(Line::from(Span::styled(text, style)));
    }

    // Footer: selection summary and destructive action.
    let footer = if modal.confirming {
        let sel = modal.selected_count();
        Line::from(Span::styled(
            format!("Delete {sel} snapshot(s)? Enter = confirm · Esc = cancel"),
            Style::default().fg(theme.error),
        ))
    } else {
        let sel = modal.selected_count();
        let frees_mb = modal.selected_reclaimable_bytes() / (1024 * 1024);
        Line::from(vec![
            Span::styled(
                format!("Selected: {sel} · frees {frees_mb} MB"),
                Style::default().fg(theme.text),
            ),
            Span::raw("   "),
            Span::styled(
                "[ Delete Selected ] [Esc]",
                Style::default().fg(theme.error),
            ),
        ])
    };
    lines.push(Line::from(""));
    lines.push(footer);

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.bg)),
        inner,
    );
}

fn render_instruction_entry(
    frame: &mut Frame<'_>,
    area: Rect,
    task_entry: &TaskEntryViewModel,
    theme: &Theme,
) {
    let layout = render_draft_card(frame, area, task_entry, theme, true);

    // Position cursor in the textarea
    let (cursor_row, cursor_col) = task_entry.description.cursor();
    let inner_rect = task_entry
        .description
        .block()
        .map(|block| block.inner(layout.textarea))
        .unwrap_or(layout.textarea);
    let cursor_x = inner_rect.x + cursor_col as u16;
    let cursor_y = inner_rect.y + cursor_row as u16;
    frame.set_cursor_position((cursor_x, cursor_y));
}

/// Helper function to render a span of terminal lines with optional snapshot suppression
/// Renders all lines within the given TerminalOutputSpan, handling both gutter and terminal content
/// If suppress_snapshot_line is provided, the snapshot indicator will be suppressed for that line
/// If focus_element is Terminal, positions the cursor on the line where the terminal cursor is located
#[allow(clippy::too_many_arguments)] // High-arity kept: rendering needs parallel data slices & context objects; future refactor may introduce a struct param.
fn render_terminal_lines_span_with_snapshot_suppression(
    frame: &mut Frame<'_>,
    span: &TerminalOutputSpan,
    terminal_area: Rect,
    gutter_area: Option<Rect>,
    start_row: u16,
    gutter_config: &GutterConfig,
    recording_state: &TerminalState,
    suppress_snapshot_line: Option<LineIndex>,
    focus_element: SessionViewerFocusState,
    selected_snapshot_line: Option<LineIndex>,
    theme: &Theme,
) -> u16 {
    let mut current_row = start_row;
    let mut current_line_idx = span.first_line.as_usize();
    let parser = recording_state.parser();
    let screen = parser.screen();
    let (cursor_row, cursor_col) = screen.cursor_position();
    // Only compute cursor position if the agent hasn't hidden the cursor.
    // TUI agents (Codex, Claude Code) hide the cursor during full-screen redraws
    // via CSI ?25l (DECTCEM reset) and show it again at their prompt.
    let cursor_line_index = if screen.hide_cursor() {
        None
    } else {
        Some(recording_state.get_visible_line_absolute_index(ScreenLineIndex(cursor_row as usize)))
    };

    for _ in 0..span.len() {
        // Calculate terminal chunk for this line
        let terminal_chunk = Rect {
            x: terminal_area.x,
            y: terminal_area.y + current_row,
            width: terminal_area.width,
            height: 1,
        };

        // Calculate gutter chunk for this line
        let gutter_chunk = gutter_area.map(|area| Rect {
            x: area.x,
            y: area.y + current_row,
            width: area.width,
            height: 1,
        });

        // Determine if this line is at or after the selected snapshot (branch point)
        let is_selected_snapshot_line = selected_snapshot_line
            .map(|line_idx| line_idx == LineIndex(current_line_idx))
            .unwrap_or(false);
        let is_after_branch_point = selected_snapshot_line
            .map(|line_idx| LineIndex(current_line_idx) > line_idx)
            .unwrap_or(false);

        // Render gutter entry
        if let Some(gutter_chunk) = gutter_chunk {
            let suppress_snapshot = suppress_snapshot_line
                .map(|line_idx| line_idx == LineIndex(current_line_idx))
                .unwrap_or(false);

            render_gutter_item_for_line_with_suppression(
                frame,
                gutter_chunk,
                LineIndex(current_line_idx),
                gutter_config,
                recording_state,
                suppress_snapshot,
                is_selected_snapshot_line,
                theme,
            );
        }

        // Render branch indicator line at the selected snapshot position
        if is_selected_snapshot_line {
            // Render the branch indicator across the full terminal width
            render_branch_indicator_line(frame, terminal_chunk, theme);
        } else {
            // Check if we should position the cursor on this line (only when terminal is focused
            // and the agent hasn't hidden the cursor via DECTCEM)
            if matches!(focus_element, SessionViewerFocusState::Terminal)
                && cursor_line_index == Some(LineIndex(current_line_idx))
            {
                // Cursor is on this line - position it
                let cursor_x = terminal_chunk.x + cursor_col;
                let cursor_y = terminal_chunk.y;
                frame.set_cursor_position((cursor_x, cursor_y));
            }

            // Render terminal content
            let line_content_formatted = recording_state
                .line_content_by_line_index_formatted(LineIndex(current_line_idx))
                .unwrap_or_default();

            // Convert ANSI bytes to spans using manual ANSI parsing.
            // Pass theme.bg so cells with default background use the TUI theme color.
            let spans = ansi_bytes_to_spans(&line_content_formatted, theme.bg);
            let mut line = Line::from(spans);

            // Dim lines after the branch point
            if is_after_branch_point {
                line = line.patch_style(Style::default().add_modifier(Modifier::DIM));
            }

            frame.render_widget(line, terminal_chunk);
        }

        current_row += 1;
        current_line_idx += 1;
    }

    current_row
}

fn render_terminal_content(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &mut SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) {
    // Session-Sharing M14: when scrubbing landed on a moment older than the
    // follower's buffered passthrough window, the viewer is showing recorded
    // history fetched via the M13 seek RPC rather than the live grid. Render the
    // server-provided plain-text grid directly.
    if let Some(grid) = view_model.scrub_grid() {
        // Session-Sharing M16: render the follower seek-control timeline scrubber
        // as a header line above the server-fetched historical grid, so the user
        // can see where in the moment index the scrubber is landed.
        let mut lines: Vec<Line<'static>> = Vec::with_capacity(grid.len() + 1);
        if let Some(scrubber) = view_model.seek_scrubber() {
            let mut header = format!("⟲ Seek {}", scrubber.label());
            if let Some(fs_id) = view_model.current_fs_snapshot_id() {
                header.push_str(&format!("  fs:{fs_id}"));
            }
            lines.push(Line::from(Span::styled(
                header,
                Style::default().fg(theme.muted).bg(theme.bg),
            )));
        }
        lines.extend(grid.iter().map(|row| Line::from(Span::raw(row.clone()))));
        let paragraph = Paragraph::new(lines)
            .style(Style::default().bg(theme.bg))
            .wrap(Wrap { trim: false });
        frame.render_widget(paragraph, area);
        return;
    }

    let recorded_cols = view_model.display_cols();
    let recorded_rows = view_model.display_rows();
    let gutter_width = view_model.gutter_config.width();

    let show_frame = matches!(view_model.session_mode, SessionViewerMode::SessionReview)
        && (recorded_cols != area.width.saturating_sub(2 + gutter_width as u16)
            || recorded_rows != area.height.saturating_sub(2));

    // Apply frame around entire terminal area if needed
    let content_area = if show_frame {
        let block = Block::default()
            .borders(Borders::ALL)
            .title(format!("Terminal ({}x{})", recorded_cols, recorded_rows));
        let inner_area = block.inner(area);
        frame.render_widget(block, area);
        inner_area
    } else {
        area
    };

    // Get display structure from view model (includes scrolling logic)
    let display_structure = view_model.get_display_structure();

    // A terminal narrower than the gutter (a just-opened pty can report 0x0)
    // gets a clipped gutter and an empty terminal area, not an underflow panic.
    let gutter_width = (gutter_width as u16).min(content_area.width);
    let (gutter_area, terminal_area) = match view_model.gutter_config.position {
        GutterPosition::Left => {
            let gutter_rect = Rect {
                x: content_area.x,
                y: content_area.y,
                width: gutter_width,
                height: content_area.height,
            };
            let terminal_rect = Rect {
                x: content_area.x + gutter_width,
                y: content_area.y,
                width: content_area.width - gutter_width,
                height: content_area.height,
            };
            (Some(gutter_rect), terminal_rect)
        }
        GutterPosition::Right => {
            let terminal_rect = Rect {
                x: content_area.x,
                y: content_area.y,
                width: content_area.width - gutter_width,
                height: content_area.height,
            };
            let gutter_rect = Rect {
                x: content_area.x + content_area.width - gutter_width,
                y: content_area.y,
                width: gutter_width,
                height: content_area.height,
            };
            (Some(gutter_rect), terminal_rect)
        }
        GutterPosition::None => (None, content_area),
    };

    // Snap snapshot indicators to tool-marker boundaries so the `▶` gutter
    // symbol appears on a clean blank line rather than mid-output. This is
    // idempotent and skips work when already computed.
    view_model.recording_terminal_state.borrow_mut().compute_indicator_lines();

    // Render content starting from row 0.
    // Use the view model's actual focus state so the cursor is drawn on terminal
    // lines whenever the terminal is focused, regardless of whether the inline
    // task entry is also visible.
    let mut current_row = 0;
    let actual_focus = view_model.focus_element;

    // Compute the selected snapshot line index for branch indicator rendering.
    // When a snapshot is selected, lines at the snapshot get a branch indicator
    // and lines after it are dimmed.
    let selected_snapshot_line = view_model
        .current_snapshot_index
        .map(|idx| view_model.recording_terminal_state.borrow().snapshot_line_index(idx));

    // Render before_task_entry lines
    current_row = render_terminal_lines_span_with_snapshot_suppression(
        frame,
        &display_structure.before_task_entry,
        terminal_area,
        gutter_area,
        current_row,
        &view_model.gutter_config,
        &view_model.recording_terminal_state.borrow(),
        None, // No snapshot suppression for before_task_entry
        actual_focus,
        selected_snapshot_line,
        theme,
    );

    // Render task entry if visible
    if display_structure.task_entry_height > 0 {
        let task_entry_height = display_structure.task_entry_height as u16;

        // Calculate terminal chunk for task entry
        let terminal_chunk = Rect {
            x: terminal_area.x,
            y: terminal_area.y + current_row,
            width: terminal_area.width,
            height: task_entry_height,
        };

        // Calculate gutter chunk for task entry
        let gutter_chunk = gutter_area.map(|area| Rect {
            x: area.x,
            y: area.y + current_row,
            width: area.width,
            height: task_entry_height,
        });

        // Render gutter entry for task entry
        if let Some(gutter_chunk) = gutter_chunk {
            // Get the line index for the task entry if it's positioned at a snapshot
            let task_entry_line_idx = view_model
                .current_snapshot_index
                .map(|idx| view_model.recording_terminal_state.borrow().snapshot_line_index(idx));

            render_gutter_item_for_task_entry(
                frame,
                gutter_chunk,
                &view_model.gutter_config,
                &view_model.recording_terminal_state.borrow(),
                task_entry_line_idx,
                theme,
            );
        }

        // Render task entry
        frame.render_widget(Clear, terminal_chunk);
        render_instruction_entry(frame, terminal_chunk, &view_model.task_entry, theme);

        current_row += task_entry_height;
    }

    // Render after_task_entry lines
    // Suppress snapshot indicator on the first line after task entry since it's shown on the task entry itself
    let suppress_snapshot_line = view_model
        .current_snapshot_index
        .map(|idx| view_model.recording_terminal_state.borrow().snapshot_line_index(idx));

    let _ = render_terminal_lines_span_with_snapshot_suppression(
        frame,
        &display_structure.after_task_entry,
        terminal_area,
        gutter_area,
        current_row,
        &view_model.gutter_config,
        &view_model.recording_terminal_state.borrow(),
        suppress_snapshot_line,
        actual_focus,
        selected_snapshot_line,
        theme,
    );

    // M5 click-to-open: record the terminal geometry so a mouse cell can be
    // mapped back to an absolute vt100 line/column, then draw the clickable
    // file-path overlay (hover underline) and register hit zones. Gated on
    // `click_to_open_enabled`, so when the feature is off this pass is a no-op
    // and renders byte-identically to before.
    let scroll_top = if !display_structure.before_task_entry.is_empty() {
        display_structure.before_task_entry.first_line.as_usize()
    } else {
        display_structure.after_task_entry.first_line.as_usize()
    };
    view_model.last_terminal_area = terminal_area;
    view_model.last_scroll_top = scroll_top;
    if view_model.click_to_open_enabled && !view_model.link_spans.is_empty() {
        register_link_overlay(
            frame,
            terminal_area,
            scroll_top,
            view_model,
            hit_registry,
            theme,
        );
    }
}

/// Draw the click-to-open file-path overlay (M5) and register hit zones.
///
/// For each terminal `LinkSpan` on a currently-visible line, this underlines the
/// path token (brightening the hovered one) and registers a
/// [`SessionViewerMouseAction::OpenFileLink`] hit zone (a screen-cell `Rect`
/// carrying the span index) in the [`HitTestRegistry`]. A click is resolved by
/// the registry's rect hit-test to the `OpenFileLink(idx)` action; the span's
/// geometry here is derived the same way the shared `hit_test_terminal` maps a
/// (line, col) to a span, so the two agree.
fn register_link_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    scroll_top: usize,
    view_model: &SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) {
    use ratatui::style::Modifier;
    let top = scroll_top as u32;
    let bottom = top + area.height as u32;
    let max_x = area.x.saturating_add(area.width);
    let hover = view_model.hover_cell;
    for (idx, span) in view_model.link_spans.iter().enumerate() {
        if span.kind != ah_rest_api_contract::link_map::SPAN_TERMINAL {
            continue;
        }
        if span.line < top || span.line >= bottom {
            continue;
        }
        let row = area.y + (span.line - top) as u16;
        let x = area.x.saturating_add(span.start as u16).min(max_x);
        let x_end = area.x.saturating_add(span.end as u16).min(max_x);
        if x_end <= x {
            continue;
        }
        let rect = Rect {
            x,
            y: row,
            width: x_end - x,
            height: 1,
        };
        hit_registry.register(rect, SessionViewerMouseAction::OpenFileLink(idx));

        let hovered = hover.map(|(hc, hr)| hr == row && hc >= x && hc < x_end).unwrap_or(false);
        let buf = frame.buffer_mut();
        for cx in x..x_end {
            if let Some(cell) = buf.cell_mut((cx, row)) {
                let mut style = cell.style().add_modifier(Modifier::UNDERLINED);
                if hovered {
                    style = style.fg(theme.accent).add_modifier(Modifier::BOLD);
                }
                cell.set_style(style);
            }
        }
    }
}

/// Render gutter content for a terminal line with optional snapshot suppression
///
/// The gutter displays snapshot indicators for each terminal line. We query the terminal
/// state by absolute line number to determine if a gutter indicator (like snapshot marker)
/// should be displayed at a particular line. This ensures snapshot positioning remains consistent
/// and meaningful regardless of scrolling.
#[allow(clippy::too_many_arguments)]
fn render_gutter_item_for_line_with_suppression(
    frame: &mut Frame<'_>,
    area: Rect,
    line_idx: LineIndex,
    _gutter_config: &GutterConfig,
    recording_state: &TerminalState,
    suppress_snapshot: bool,
    is_selected_snapshot: bool,
    theme: &Theme,
) {
    let has_snapshot = recording_state.has_snapshot_at_line(line_idx) && !suppress_snapshot;

    // If this is the selected snapshot line, use the warning background for the entire gutter
    if is_selected_snapshot {
        let mut spans = Vec::new();
        let snapshot_char = if has_snapshot { "▶" } else { " " };
        spans.push(Span::styled(
            snapshot_char,
            Style::default().fg(theme.surface).bg(theme.warning),
        ));
        spans.push(Span::styled(" ", Style::default().bg(theme.warning)));

        let line = Line::from(spans);
        let gutter_widget = Paragraph::new(line)
            .style(Style::default().bg(theme.warning))
            .wrap(Wrap { trim: false });

        frame.render_widget(gutter_widget, area);
        return;
    }

    let mut spans = Vec::new();

    // Left space or snapshot indicator
    let snapshot_char = if has_snapshot { "▶" } else { " " };
    let style = if has_snapshot {
        Style::default().fg(theme.warning)
    } else {
        Style::default()
    };
    spans.push(Span::styled(snapshot_char, style));

    // Right space
    spans.push(Span::raw(" "));

    let line = Line::from(spans);
    let gutter_widget = Paragraph::new(line)
        .style(Style::default().bg(theme.surface))
        .wrap(Wrap { trim: false });

    frame.render_widget(gutter_widget, area);
}

/// Render the branch indicator line at the active snapshot position.
///
/// This renders a full-width highlighted line with the message
/// "The agent session will be branched here" at the position of the
/// currently selected snapshot. The line uses the warning theme color
/// as background with padding on both sides.
fn render_branch_indicator_line(frame: &mut Frame<'_>, area: Rect, theme: &Theme) {
    let message = " The agent session will be branched here ";
    let padding = " ".repeat(3);
    let text = format!("{}{}{}", padding, message, padding);

    let line = Line::from(Span::styled(
        text,
        Style::default().fg(theme.surface).bg(theme.warning),
    ));

    let widget = Paragraph::new(line)
        .style(Style::default().bg(theme.warning))
        .alignment(Alignment::Center);

    frame.render_widget(widget, area);
}

/// Render gutter content for a terminal line
///
/// The gutter displays snapshot indicators for each terminal line. We query the terminal
/// state by absolute line number to determine if a gutter indicator (like snapshot marker)
/// should be displayed at a particular line. This ensures snapshot positioning remains consistent
/// and meaningful regardless of scrolling.
#[allow(dead_code)] // Simple wrapper retained for potential gutter customization without suppression flag.
fn render_gutter_item_for_line(
    frame: &mut Frame<'_>,
    area: Rect,
    line_idx: LineIndex,
    _gutter_config: &GutterConfig,
    recording_state: &TerminalState,
    theme: &Theme,
) {
    render_gutter_item_for_line_with_suppression(
        frame,
        area,
        line_idx,
        _gutter_config,
        recording_state,
        false,
        false,
        theme,
    );
}

/// Render gutter content for the task entry
fn render_gutter_item_for_task_entry(
    frame: &mut Frame<'_>,
    area: Rect,
    _gutter_config: &GutterConfig,
    recording_state: &TerminalState,
    task_entry_line_idx: Option<LineIndex>,
    theme: &Theme,
) {
    let has_snapshot = task_entry_line_idx
        .map(|line_idx| recording_state.has_snapshot_at_line(line_idx))
        .unwrap_or(false);
    let mut spans = Vec::new();

    // Left space or snapshot indicator
    let snapshot_char = if has_snapshot { "▶" } else { " " };
    let style = if has_snapshot {
        Style::default().fg(theme.warning)
    } else {
        Style::default()
    };
    spans.push(Span::styled(snapshot_char, style));

    // Right space
    spans.push(Span::raw(" "));

    let line = Line::from(spans);
    let gutter_widget = Paragraph::new(line)
        .style(Style::default().bg(theme.surface))
        .wrap(Wrap { trim: false });

    frame.render_widget(gutter_widget, area);
}

fn render_search_overlay(frame: &mut Frame<'_>, search: &SearchState, theme: &Theme) {
    let area = frame.area();
    let overlay_area = Rect {
        x: 0,
        y: area.height - 1,
        width: area.width,
        height: 1,
    };

    let search_text = format!("/{}", search.query);
    let search_widget =
        Paragraph::new(search_text).style(Style::default().bg(theme.primary).fg(theme.bg));

    frame.render_widget(search_widget, overlay_area);
}

fn render_status_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) {
    let indicators = view_model.status_bar_indicators();

    // Special state: the exit-confirmation prompt replaces the Context%/affordance
    // spine with the health metrics + the "ESC again" message (in error color),
    // preserving today's behavior. The unified bar is the default/base state.
    if view_model.exit_confirmation_armed {
        render_exit_confirmation_footer(frame, area, &indicators, view_model, theme);
        return;
    }

    // The live recorder's leader-mode row replaces the whole status row with
    // the followers (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ5).
    if let Some(followers) = view_model
        .live_status
        .as_ref()
        .and_then(|live| live.leader_followers.as_deref())
    {
        render_leader_followers(frame, area, followers, theme);
        return;
    }

    // Runtime UI-switch affordance (Session-Viewer-UI-Extensions M2): a clickable
    // switch segment docked at the right of the status bar (left of the live
    // recorder's segments). Native sessions never carry a passive ACP label, so
    // the slot is only ever the interactive switch affordance.
    let slot_label = if view_model.show_switch_affordance {
        view_model.switch_affordance_label.as_str()
    } else {
        ""
    };
    let slot_hit = view_model.show_switch_affordance.then_some(SessionViewerMouseAction::SwitchUi);

    // The inbox segment's count, ` N ` (LRK-AREQ7).
    let inbox_label = view_model
        .live_status
        .as_ref()
        .and_then(|live| live.inbox_count)
        .map(|count| format!(" {count} "));
    let dock = match &view_model.live_status {
        Some(live) => live_status_dock(live, slot_label, slot_hit, inbox_label.as_deref(), theme),
        None => crate::view::status_bar::RightDock {
            forms: vec![
                crate::view::status_bar::DockedSegment::affordance_slot(
                    slot_label, theme, slot_hit,
                )
                .into_iter()
                .collect(),
            ],
            fallbacks: Vec::new(),
        },
    };
    let hits = crate::view::status_bar::render_docked_status_bar(
        frame,
        area,
        theme,
        &indicators,
        view_model.footer_context_percent(),
        &dock,
    );
    for (action, rect) in hits {
        hit_registry.register(rect, action);
    }
}

/// The live recorder's right dock (`specs/ah-agent-record.md` §6.0.5): the
/// switch affordance `slot_label`, the inbox segment `‹ N ›` (`inbox_label`
/// is its ` N `) while an inbox source is attached (LRK-AREQ7) and, at the
/// right edge, the leader caption (LRK-AREQ5), whose click enters leader mode.
///
/// When the row is too narrow for them beside every indicator, the caption
/// takes its short form `<leader> AH commands`, then the affordance its short
/// form `AH TUI`, and only then do the indicators degrade (LRK-AREQ5,
/// `specs/Agent-Activity-TUI-PRD.md` § Footer, "When the row is too narrow").
/// A row too narrow for the short forms with no indicator at all gives the
/// segments up in this order: the switch affordance (the leader still reaches
/// it), the inbox segment (its keys need no leader), then the caption.
fn live_status_dock<'a>(
    live: &'a crate::view_model::session_viewer_model::LiveStatusRow,
    slot_label: &'a str,
    slot_hit: Option<SessionViewerMouseAction>,
    inbox_label: Option<&'a str>,
    theme: &Theme,
) -> crate::view::status_bar::RightDock<'a, SessionViewerMouseAction> {
    use crate::view::status_bar::{DockedSegment, FOOTER_MARGIN_X, RightDock};

    let text = Style::default().fg(theme.text);
    let caption_segment = |caption: Option<&'a str>| {
        caption.map(|caption| DockedSegment {
            text: caption,
            style: Style::default().fg(theme.accent),
            gap: FOOTER_MARGIN_X,
            hit: Some(SessionViewerMouseAction::EnterLeader),
        })
    };
    // `‹`, the count and `›`, with two columns before the caption.
    let inbox: Vec<DockedSegment<'a, SessionViewerMouseAction>> = inbox_label
        .map(|count| {
            vec![
                DockedSegment {
                    text: "\u{2039}",
                    style: text,
                    gap: 0,
                    hit: Some(SessionViewerMouseAction::InboxPrev),
                },
                DockedSegment {
                    text: count,
                    style: text,
                    gap: 0,
                    hit: None,
                },
                DockedSegment {
                    text: "\u{203a}",
                    style: text,
                    gap: 2,
                    hit: Some(SessionViewerMouseAction::InboxNext),
                },
            ]
        })
        .unwrap_or_default();

    let full_caption = live.leader_caption.as_deref();
    let short_caption = live.leader_caption_short.as_deref().or(full_caption);
    let short_slot = if slot_label.is_empty() {
        slot_label
    } else {
        live.switch_affordance_short.as_deref().unwrap_or(slot_label)
    };
    let form = |slot: &'a str, with_inbox: bool, caption: Option<&'a str>| {
        let mut segments: Vec<_> = DockedSegment::affordance_slot(slot, theme, slot_hit.clone())
            .into_iter()
            .collect();
        if with_inbox {
            segments.extend(inbox.iter().cloned());
        }
        segments.extend(caption_segment(caption));
        segments
    };
    RightDock {
        forms: vec![
            form(slot_label, true, full_caption),
            form(slot_label, true, short_caption),
            form(short_slot, true, short_caption),
        ],
        fallbacks: vec![
            form("", true, short_caption),
            form("", false, short_caption),
        ],
    }
}

/// The live recorder's leader-mode status row: the followers in order,
/// truncated from the right at whole items to fit the row
/// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ5).
fn render_leader_followers(frame: &mut Frame<'_>, area: Rect, followers: &[String], theme: &Theme) {
    let margin = crate::view::status_bar::FOOTER_MARGIN_X as usize;
    let separator = "   ";
    let room = (area.width as usize).saturating_sub(2 * margin);
    let mut spans = vec![Span::raw(" ".repeat(margin))];
    let mut used = 0;
    for (index, item) in followers.iter().enumerate() {
        let sep = if index == 0 { "" } else { separator };
        let width = unicode_width::UnicodeWidthStr::width(sep)
            + unicode_width::UnicodeWidthStr::width(item.as_str());
        if used + width > room {
            break;
        }
        used += width;
        spans.push(Span::styled(
            sep.to_string(),
            Style::default().fg(theme.border),
        ));
        // The key is accented, its label plain.
        let (key, label) = item.split_once(' ').unwrap_or((item.as_str(), ""));
        spans.push(Span::styled(
            key.to_string(),
            Style::default().fg(theme.accent),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.text),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        area,
    );
}

/// Render the exit-confirmation footer special state: the session-health
/// indicators followed by the "Press ESC again to exit" prompt in error color.
///
/// The prompt has priority: on a narrow row the health group degrades by whole
/// segments to leave it room (`specs/Agent-Activity-TUI-PRD.md` § Footer, "When
/// the row is too narrow"), and only a row narrower than the prompt itself
/// clips it.
fn render_exit_confirmation_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    indicators: &crate::view_model::session_indicators::SessionIndicatorsViewModel,
    view_model: &SessionViewerViewModel,
    theme: &Theme,
) {
    let margin = crate::view::status_bar::FOOTER_MARGIN_X as usize;
    let msg = view_model
        .status_bar
        .exit_confirmation_message
        .as_deref()
        .unwrap_or("Press ESC again to exit");
    let prompt = format!(" \u{2022} {msg}");
    // Both gutters and the prompt (with its separator) come off the row first.
    let health_budget = (area.width as usize)
        .saturating_sub(2 * margin + unicode_width::UnicodeWidthStr::width(prompt.as_str()));
    let health = crate::view::status_bar::fitted_health_spans(indicators, theme, health_budget);
    // Without a health group the prompt needs no leading separator.
    let prompt = if health.is_empty() {
        msg.to_string()
    } else {
        prompt
    };
    let mut spans = vec![Span::raw(" ".repeat(margin))];
    spans.extend(health);
    spans.push(Span::styled(prompt, Style::default().fg(theme.error)));
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        area,
    );
}
