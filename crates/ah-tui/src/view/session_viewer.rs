// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Viewer View Layer
//!
//! This module contains the Ratatui rendering functions for the session viewer
//! interface. It follows the same separation principles as the dashboard view,
//! keeping all presentation logic isolated from event handling and state
//! updates.

use crate::view::draft_card::{DRAFT_CARD_MIN_HEIGHT, render_draft_card_in};
use crate::view::{HitTestRegistry, Theme};
use crate::view_model::TaskEntryViewModel;
use crate::view_model::session_viewer_model::{
    SearchState, SessionViewerFocusState, SessionViewerMode, SessionViewerMouseAction,
    SessionViewerViewModel, TerminalOutputSpan,
};
use ah_mux_ah::cursor::{CursorShape, FrameCursor, OverlayCursor, PaneCursor, PaneViewport};
use ah_plugin_protocol::compositor::{cell_modifiers, cell_symbol};
use ah_recorder::{LineIndex, ScreenLineIndex, TerminalState};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Position, Rect};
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
/// `row_cols` is the column count the recorder formatted the line at
/// ([`TerminalState::line_formatted_cols`]).
fn ansi_bytes_to_spans(bytes: &[u8], row_cols: u16, default_bg: Color) -> Vec<Span<'static>> {
    if bytes.is_empty() {
        return vec![Span::raw("")];
    }

    // Convert the raw bytes to owned string (lossy is fine for arbitrary bytes)
    let s = String::from_utf8_lossy(bytes).into_owned();

    // Use the existing manual ANSI parsing
    ansi_content_to_spans(&s, row_cols, default_bg)
}

/// The fewest columns [`ansi_content_to_spans`] parses a line in.
const LINE_PARSER_MIN_COLS: u16 = 1000;

/// Convert VT100 ANSI content to Ratatui spans with proper styling.
///
/// `default_bg` is substituted for `vt100::Color::Default` on background colors so that
/// cells without an explicit background inherit the TUI theme rather than `Color::Reset`.
/// `row_cols` is the column count the recorder formatted the line at: the line is
/// parsed at least that wide, and below [`LINE_PARSER_MIN_COLS`] wider, so its last
/// column need not be the last one here.
fn ansi_content_to_spans(content: &str, row_cols: u16, default_bg: Color) -> Vec<Span<'static>> {
    if content.is_empty() {
        return vec![Span::raw(String::new())];
    }

    // Parse the ANSI content to recreate VT100 styling, in one row at least
    // as wide as the line was formatted at, so the line does not wrap in it:
    // a wrap would scroll the line's start out of the row
    // (`issues/2026-11-09-the-session-viewers-line-parser-panics-on-a-row-wider-than-1000-columns.org`).
    // A line of the frame scrollback keeps the width the agent's terminal
    // had when it was captured, which can be wider than now.
    let mut parser = vt100::Parser::new(1, row_cols.max(LINE_PARSER_MIN_COLS), 0);
    parser.process(content.as_bytes());

    let screen = parser.screen();
    let mut spans = Vec::new();
    let mut current_style = Style::default();
    let mut current_text = String::new();

    // Process each cell in the first row
    let (_rows, cols) = screen.size();
    for col in 0..cols {
        if let Some(cell) = screen.cell(0, col) {
            // The second cell of a wide character (CJK, most emoji) holds
            // nothing: the character drawn in the first cell covers it, as
            // ratatui's buffer does. Drawing a space for it would push every
            // later cell of the line one column right of the agent's grid,
            // and of its cursor (`specs/ah-agent-record.md` §6.0.6).
            if cell.is_wide_continuation() {
                continue;
            }
            // A wide cell holding more than one character (a character the
            // parser made wide with VARIATION SELECTOR-16, or an emoji
            // cluster it put in one cell, `specs/ah-agent-record.md` § 7.2,
            // "Where the parser follows xterm") is drawn whole, over the
            // cell and its continuation (cell_symbol). When the program
            // writes over the continuation, the parser clears the cell, and
            // it is drawn as a blank. In the last column of the agent's row
            // the recorder's parser kept the cell one column wide; this
            // wider parser widened it again from the formatted line, so its
            // first character is drawn there, one column wide, as it is
            // there. A narrow cell can still hold a character with VS16 that
            // `unicode-width` measures two columns wide only in this
            // parser's last column, where it is drawn one column wide too:
            // every other one this parser reads, the recorder's last-column
            // one included, it has made a wide cell.
            let symbol = cell_symbol(cell, col + 1 >= row_cols);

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

            // Text attributes, dim included: Claude Code draws its prompt
            // placeholder and post-turn suggestion dim, and without it they
            // read as text the user typed.
            cell_style = cell_style.add_modifier(cell_modifiers(cell));

            // If style changed, flush current text as a span
            if cell_style != current_style && !current_text.is_empty() {
                spans.push(Span::styled(current_text, current_style));
                current_text = String::new();
            }

            current_style = cell_style;
            current_text.push_str(symbol);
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

/// Render the session viewer interface, with the hardware cursor where
/// [`render_session_viewer_frame`] puts it.
pub fn render_session_viewer(
    frame: &mut Frame<'_>,
    view_model: &mut SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) {
    let cursor = render_session_viewer_frame(frame, view_model, hit_registry, theme);
    apply_frame_cursor(frame, cursor);
}

/// Show the frame's hardware cursor where `cursor` puts it, when it is
/// visible. ratatui hides the cursor of a frame that sets no position; moving
/// a hidden cursor to its cell ([`FrameCursor::hidden_placement`]) is left to
/// the caller that writes the frame to the terminal.
pub fn apply_frame_cursor(frame: &mut Frame<'_>, cursor: FrameCursor) {
    if let Some(position) = cursor.shown_at() {
        frame.set_cursor_position(position);
    }
}

/// Render the session viewer interface and decide its hardware cursor
/// (`specs/ah-agent-record.md` §6.0.6): the agent's cursor while its terminal
/// has the focus, translated to the screen (CUR-AREQ2, CUR-AREQ4), unless an
/// overlay of the viewer's own owns it (CUR-AREQ3). The caller applies it
/// ([`apply_frame_cursor`]) once it has drawn anything of its own over the
/// frame, and mirrors its shape onto the terminal.
pub fn render_session_viewer_frame(
    frame: &mut Frame<'_>,
    view_model: &mut SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) -> FrameCursor {
    // The topmost overlay of the viewer's own that takes the keys owns the
    // cursor: each one considered below is drawn above the ones before it.
    let mut overlay_cursor: Option<OverlayCursor> = None;
    let task_entry_focused = view_model.task_entry_visible
        && view_model.focus_element == SessionViewerFocusState::TaskEntry;
    let area = frame.area();
    // Paint the full viewport with the app background so no terminal pixels bleed through.
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

    let status_height = 1u16;

    // The task entry is drawn at the bottom, between the terminal lines and
    // the status row, with or without a selected moment
    // (`specs/ah-agent-record.md` §6.0.1). A pane too short for it gives it
    // every row above the status row, as `display_rows` leaves none for
    // terminal lines.
    let overlay_height = if view_model.task_entry_visible {
        Some(
            view_model
                .task_entry
                .full_height()
                .min(area.height.saturating_sub(status_height)),
        )
    } else {
        None
    };
    let has_overlay = overlay_height.is_some();

    let chunks = if let Some(overlay) = overlay_height {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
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

    let content = render_terminal_content(frame, terminal_area, view_model, hit_registry, theme);

    if let Some(task_entry_area) = draft_card_area {
        if view_model.task_entry_visible {
            frame.render_widget(Clear, task_entry_area);
            let entry_cursor = render_clipped_instruction_entry(
                frame,
                task_entry_area,
                &view_model.task_entry,
                theme,
            );
            if task_entry_focused {
                overlay_cursor =
                    Some(entry_cursor.map_or_else(OverlayCursor::hidden, OverlayCursor::at));
            }
        }
    }

    render_status_bar(frame, status_area, view_model, hit_registry, theme);
    let pane_cursor = content.pane_cursor;

    // The incremental search field is drawn over the status row, so it is
    // drawn after it (drawn before it, the status bar hid it).
    if let Some(search) = &view_model.search_state {
        overlay_cursor = Some(render_search_overlay(frame, search, theme));
    }

    // The recorded-changes management modal renders on top of everything.
    if let Some(modal) = &view_model.changes_modal {
        render_changes_modal(frame, area, modal, theme);
        overlay_cursor = Some(OverlayCursor::hidden());
    }

    // The `?` keyboard-shortcut help modal (shared with the Agent Activity view)
    // renders as the topmost overlay, with key labels sourced from the keymap.
    if view_model.show_shortcut_help() {
        // The native SessionViewer resolves keys against the default keymap, so
        // the help labels are sourced from the same default keymap here.
        let settings = crate::settings::Settings::default();
        let entries = crate::view::dialogs::build_session_viewer_shortcuts(&settings);
        crate::view::dialogs::render_shortcut_help_entries(frame, area, &entries, theme);
        overlay_cursor = Some(OverlayCursor::hidden());
    }

    match overlay_cursor {
        Some(overlay) => FrameCursor::resolve(Some(overlay), None),
        None => pane_cursor,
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

/// Draw the instruction entry into `buf` and return where its text cursor is.
fn render_instruction_entry(
    buf: &mut Buffer,
    area: Rect,
    task_entry: &TaskEntryViewModel,
    theme: &Theme,
) -> Position {
    let layout = render_draft_card_in(buf, area, task_entry, theme, true);

    // Position cursor in the textarea
    let (cursor_row, cursor_col) = task_entry.description.cursor();
    let inner_rect = task_entry
        .description
        .block()
        .map(|block| block.inner(layout.textarea))
        .unwrap_or(layout.textarea);
    let cursor_x = inner_rect.x + cursor_col as u16;
    let cursor_y = inner_rect.y + cursor_row as u16;
    Position::new(cursor_x, cursor_y)
}

/// Draw the instruction entry into `area` and return where its text cursor
/// is, or `None` when the cursor is in rows the area cuts off.
///
/// An area shorter than the entry (a pane too short for it,
/// `specs/ah-agent-record.md` §6.0.1) gets the draft card's own squeezed
/// layout, a shorter text area above the action bar, down to the card's
/// minimum height. The card draws nothing in an area below that, so there the
/// entry is drawn at its minimum height into a scratch buffer and its top
/// `area.height` rows are copied into the frame: its title and the row the
/// user types into stay, and the rest is cut off.
fn render_clipped_instruction_entry(
    frame: &mut Frame<'_>,
    area: Rect,
    task_entry: &TaskEntryViewModel,
    theme: &Theme,
) -> Option<Position> {
    if area.height >= DRAFT_CARD_MIN_HEIGHT {
        return Some(render_instruction_entry(
            frame.buffer_mut(),
            area,
            task_entry,
            theme,
        ));
    }
    if area.is_empty() {
        return None;
    }

    let card_area = Rect::new(0, 0, area.width, DRAFT_CARD_MIN_HEIGHT);
    let mut scratch = Buffer::empty(card_area);
    let cursor = render_instruction_entry(&mut scratch, card_area, task_entry, theme);
    let target = frame.buffer_mut();
    for y in 0..area.height {
        for x in 0..area.width {
            if let Some(cell) = target.cell_mut((area.x + x, area.y + y)) {
                cell.clone_from(&scratch[(x, y)]);
            }
        }
    }
    (cursor.y < area.height).then(|| Position::new(area.x + cursor.x, area.y + cursor.y))
}

/// Render a span of terminal lines, one per row, starting at `start_row` of
/// `terminal_area`, and return the row after the last one drawn.
///
/// The line at `selected_snapshot_line` (the moment the user navigated to) is
/// replaced by the branch indicator, and the lines after it are dimmed.
fn render_terminal_lines_span(
    frame: &mut Frame<'_>,
    span: &TerminalOutputSpan,
    terminal_area: Rect,
    start_row: u16,
    recording_state: &TerminalState,
    selected_snapshot_line: Option<LineIndex>,
    theme: &Theme,
) -> u16 {
    let mut current_row = start_row;
    let mut current_line_idx = span.first_line.as_usize();

    for _ in 0..span.len() {
        // Calculate terminal chunk for this line
        let terminal_chunk = Rect {
            x: terminal_area.x,
            y: terminal_area.y + current_row,
            width: terminal_area.width,
            height: 1,
        };

        // Determine if this line is at or after the selected snapshot (branch point)
        let is_selected_snapshot_line = selected_snapshot_line
            .map(|line_idx| line_idx == LineIndex(current_line_idx))
            .unwrap_or(false);
        let is_after_branch_point = selected_snapshot_line
            .map(|line_idx| LineIndex(current_line_idx) > line_idx)
            .unwrap_or(false);

        // Render branch indicator line at the selected snapshot position
        if is_selected_snapshot_line {
            // Render the branch indicator across the full terminal width
            render_branch_indicator_line(frame, terminal_chunk, theme);
        } else {
            // Render terminal content
            let line_content_formatted = recording_state
                .line_content_by_line_index_formatted(LineIndex(current_line_idx))
                .unwrap_or_default();

            // Convert ANSI bytes to spans using manual ANSI parsing, at the
            // width the line was formatted at.
            // Pass theme.bg so cells with default background use the TUI theme color.
            let row_cols = recording_state
                .line_formatted_cols_by_line_index(LineIndex(current_line_idx))
                .unwrap_or_else(|| recording_state.parser().screen().size().1);
            let spans = ansi_bytes_to_spans(&line_content_formatted, row_cols, theme.bg);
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

/// The cursors [`render_terminal_content`] found while drawing.
#[derive(Debug, Default)]
struct TerminalContentCursors {
    /// The agent's cursor translated to the screen
    /// (`specs/ah-agent-record.md` §6.0.6 CUR-AREQ2, CUR-AREQ4), when the
    /// agent's terminal has the focus; hidden otherwise.
    pane_cursor: FrameCursor,
}

/// The agent's cursor, as its program last set it.
fn agent_pane_cursor(recording_state: &TerminalState) -> PaneCursor {
    let program = recording_state.program_cursor();
    PaneCursor {
        row: program.row,
        col: program.col,
        visible: program.visible,
        shape: CursorShape::from_decscusr(program.shape).unwrap_or_default(),
    }
}

/// Where the agent's cursor is on screen, given the spans of terminal lines
/// drawn (each with the screen row it starts on): each span is a viewport
/// onto the agent's grid, whose top row is the absolute line
/// `grid_top_line`. The cursor is not placed on the branch indicator that
/// replaces the line of a selected moment.
fn place_agent_cursor(
    cursor: PaneCursor,
    grid_top_line: LineIndex,
    terminal_area: Rect,
    spans: &[(&TerminalOutputSpan, u16)],
    selected_snapshot_line: Option<LineIndex>,
) -> FrameCursor {
    if selected_snapshot_line == Some(LineIndex(grid_top_line.as_usize() + cursor.row as usize)) {
        return FrameCursor {
            shape: cursor.shape,
            ..FrameCursor::default()
        };
    }
    let mut placed = FrameCursor {
        shape: cursor.shape,
        ..FrameCursor::default()
    };
    for (span, start_row) in spans {
        if span.is_empty() {
            continue;
        }
        let viewport = PaneViewport {
            area: Rect {
                x: terminal_area.x,
                y: terminal_area.y + start_row,
                width: terminal_area.width,
                height: (span.len() as u16).min(terminal_area.height.saturating_sub(*start_row)),
            },
            top_grid_row: span.first_line.as_usize() as i64 - grid_top_line.as_usize() as i64,
        };
        let candidate = FrameCursor::resolve(None, Some((cursor, viewport)));
        if candidate.position.is_some() {
            placed = candidate;
            break;
        }
    }
    placed
}

fn render_terminal_content(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &mut SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) -> TerminalContentCursors {
    let mut cursors = TerminalContentCursors::default();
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
        return cursors;
    }

    let recorded_cols = view_model.display_cols();
    let recorded_rows = view_model.display_rows();

    // A review of a recording whose terminal does not fill this area keeps the
    // recorded grid inside a frame (§6 "Terminal viewport preservation"); a
    // terminal that fills it is drawn edge to edge, with nothing beside it.
    let show_frame = matches!(view_model.session_mode, SessionViewerMode::SessionReview)
        && (recorded_cols != area.width || recorded_rows != area.height);

    // Apply frame around entire terminal area if needed
    let terminal_area = if show_frame {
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

    // Snap each snapshot's line to its tool-marker boundary, so the branch
    // indicator of a selected moment lands on a clean line rather than
    // mid-output. This is idempotent and skips work when already computed.
    view_model.recording_terminal_state.borrow_mut().compute_indicator_lines();

    // Render content starting from row 0.
    let mut current_row = 0;

    // Compute the selected snapshot line index for branch indicator rendering.
    // When a snapshot is selected, lines at the snapshot get a branch indicator
    // and lines after it are dimmed.
    let selected_snapshot_line = view_model
        .current_snapshot_index
        .map(|idx| view_model.recording_terminal_state.borrow().snapshot_line_index(idx));

    // Render before_task_entry lines
    let before_start_row = current_row;
    current_row = render_terminal_lines_span(
        frame,
        &display_structure.before_task_entry,
        terminal_area,
        current_row,
        &view_model.recording_terminal_state.borrow(),
        selected_snapshot_line,
        theme,
    );

    // Render after_task_entry lines
    let after_start_row = current_row;
    let _ = render_terminal_lines_span(
        frame,
        &display_structure.after_task_entry,
        terminal_area,
        current_row,
        &view_model.recording_terminal_state.borrow(),
        selected_snapshot_line,
        theme,
    );

    // The agent's cursor is the frame's while its terminal has the focus,
    // on the row that shows its grid row (§6.0.6 CUR-AREQ2): the spans are
    // the viewports, so the scroll position is accounted for, and a cursor
    // scrolled off is hidden.
    if view_model.focus_element == SessionViewerFocusState::Terminal {
        let state = view_model.recording_terminal_state.borrow();
        cursors.pane_cursor = place_agent_cursor(
            agent_pane_cursor(&state),
            state.get_visible_line_absolute_index(ScreenLineIndex(0)),
            terminal_area,
            &[
                (&display_structure.before_task_entry, before_start_row),
                (&display_structure.after_task_entry, after_start_row),
            ],
            selected_snapshot_line,
        );
    }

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
    cursors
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

/// Draw the incremental search field over the status row and return its
/// cursor, after the typed query (§6.0.6 CUR-AREQ3).
fn render_search_overlay(
    frame: &mut Frame<'_>,
    search: &SearchState,
    theme: &Theme,
) -> OverlayCursor {
    let area = frame.area();
    let overlay_area = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(1),
        width: area.width,
        height: 1,
    };

    let search_text = format!("/{}", search.query);
    let typed_width = ratatui::text::Line::from(search_text.as_str()).width() as u16;
    let search_widget =
        Paragraph::new(search_text).style(Style::default().bg(theme.primary).fg(theme.bg));

    // The field replaces the status row it is drawn over.
    frame.render_widget(Clear, overlay_area);
    frame.render_widget(search_widget, overlay_area);
    let cursor_x = overlay_area.x + typed_width.min(overlay_area.width.saturating_sub(1));
    OverlayCursor::at(Position::new(cursor_x, overlay_area.y))
}

fn render_status_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &SessionViewerViewModel,
    hit_registry: &mut HitTestRegistry<SessionViewerMouseAction>,
    theme: &Theme,
) {
    let indicators = view_model.status_bar_indicators();
    let gutter = view_model.status_row_gutter();

    // Special state: the exit-confirmation prompt replaces the row with its
    // left group and the "ESC again" message (in error color)
    // (`specs/Session-Viewer-Status-Bar.md` § Overlays that replace the row).
    if view_model.exit_confirmation_armed {
        render_exit_confirmation_footer(frame, area, &indicators, view_model, theme);
        return;
    }

    // The leader-mode row (the live recorder's, or the `.ahr` replay
    // viewer's) replaces the whole status row with the followers and, at its
    // right end, the version item (`specs/Session-Viewer-Status-Bar.md`
    // § Leader mode, § The version item).
    let leader_mode = match (&view_model.live_status, &view_model.replay_leader) {
        (Some(live), _) => live
            .leader_followers
            .as_deref()
            .map(|followers| (followers, live.version_item.as_deref())),
        (None, Some(replay)) => replay
            .leader_followers
            .as_deref()
            .map(|followers| (followers, replay.version_item.as_deref())),
        (None, None) => None,
    };
    if let Some((followers, version)) = leader_mode {
        let item = render_leader_followers(frame, area, followers, version, theme, gutter);
        if let Some(rect) = item {
            hit_registry.register(rect, SessionViewerMouseAction::OpenVersionPopup);
        }
        return;
    }

    // The live recorder's relay notice, while its relay is degraded, takes
    // the left edge (`specs/ah-agent-record.md` § "Relay guarantees"), and so
    // does the dropped-moment notice after a jump landed on the oldest held
    // line (§7.7). When both are up they are joined with ` · `, as the relay
    // joins its own two notices.
    // A rejected status row template is said once in the same place
    // (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8).
    let (template, template_notice) = view_model.status_template().resolve(
        view_model.status_view(),
        view_model.contributed_widgets(),
        std::time::Instant::now(),
    );
    let notices: Vec<&str> = [
        view_model.relay_notice.as_deref(),
        view_model.moment_notice(),
        template_notice.as_deref(),
        // A focus command's failure (§ External focus commands).
        view_model.navigation_notice.as_deref(),
        // A launch prompt the recorder did not type.
        view_model.launch_prompt_notice.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut area = area;
    if !notices.is_empty() {
        let notice = notices.join(" \u{b7} ");
        area =
            crate::view::status_bar::render_relay_notice(frame, area, &notice, theme, gutter.left);
    }

    let row = native_status_row(view_model, &indicators, theme, &template);
    let hits = crate::view::status_bar::render_status_row(frame, area, theme, &row);
    for (action, rect) in hits {
        hit_registry.register(rect, action);
    }
}

/// The native views' status row, laid out from `template`
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8, § Layout), with the
/// configured drop order. The view supplies the widgets it shows at the
/// moment; the template places them:
///
/// - the shortcut widgets the view offers ([`SessionViewerViewModel::status_shortcuts`],
///   SVSB-AREQ14): the bell and `Next in inbox` while an inbox source is
///   attached (LRK-AREQ7), New conversation, All shortcuts, the `tools`
///   chips of the configured workspace tools (SVSB-AREQ13), whose click
///   opens the tool, and, in a view with a leader, the leader caption
///   (LRK-AREQ5, LRK-AREQ9), whose click enters leader mode;
/// - the switch affordance where the view shows one;
/// - the model, the halts, the changes segment when the session takes
///   snapshots (SVSB-AREQ1), the cost and spending-rate segments while a
///   usage source is attached (SVSB-AREQ6, SVSB-AREQ10), `N% ctx`, and the
///   contributed widgets the template names (SVSB-AREQ9), and the runway
///   while the hub serves the session's account one (SVSB-AREQ7). The
///   shared widget is not built yet, so a template naming it shows nothing
///   in its place.
fn native_status_row(
    view_model: &SessionViewerViewModel,
    indicators: &crate::view_model::session_indicators::SessionIndicatorsViewModel,
    theme: &Theme,
    template: &crate::view::status_bar::StatusTemplate,
) -> crate::view::status_bar::StatusRow<SessionViewerMouseAction> {
    use crate::view::status_bar::{
        ShortcutHits, StatusRow, StatusWidget, contributed_status_widgets, shortcut_widgets,
    };

    let gutter = view_model.status_row_gutter();
    let mut available = vec![
        view_model.footer_model.as_deref().and_then(|model| {
            StatusWidget::model(model, theme, SessionViewerMouseAction::OpenCostPopup)
        }),
        Some(StatusWidget::halts(
            indicators,
            theme,
            Some(SessionViewerMouseAction::OpenHaltsPopup),
        )),
        StatusWidget::changes(indicators, theme),
        view_model.footer_cost().map(|segment| {
            StatusWidget::cost(segment, theme, SessionViewerMouseAction::OpenCostPopup)
        }),
        view_model.footer_cost().map(|segment| {
            StatusWidget::cost_rate(segment, theme, SessionViewerMouseAction::OpenCostPopup)
        }),
        view_model.footer_runway().map(|segment| {
            StatusWidget::runway(segment, theme, SessionViewerMouseAction::OpenAccountPopup)
        }),
        view_model.footer_context_percent().map(|percent| {
            StatusWidget::context(
                percent,
                theme,
                SessionViewerMouseAction::OpenContextBreakdown,
            )
        }),
        // Runtime UI-switch affordance (Session-Viewer-UI-Extensions M2): a
        // clickable switch segment docked at the right of the row. Native
        // sessions never carry a passive ACP label. The live recorder's
        // native view has none (SVSB-AREQ4; operator, 2026-11-21): the switch
        // stays reachable through the leader and the command palette.
        (view_model.show_switch_affordance && !view_model.switch_hidden_in_row)
            .then(|| {
                StatusWidget::switch(
                    &view_model.switch_affordance_label,
                    &view_model.switch_affordance_short,
                    theme,
                    SessionViewerMouseAction::SwitchUi,
                )
            })
            .flatten(),
    ];
    available.extend(shortcut_widgets(
        &view_model.status_shortcuts,
        theme,
        ShortcutHits {
            inbox: SessionViewerMouseAction::OpenInbox,
            next: SessionViewerMouseAction::InboxNext,
            new: SessionViewerMouseAction::NewConversation,
            help: SessionViewerMouseAction::ShowAllShortcuts,
            leader: SessionViewerMouseAction::EnterLeader,
            tool: SessionViewerMouseAction::OpenWorkspaceTool,
        },
    ));
    available.extend(contributed_status_widgets(
        template,
        view_model.contributed_widgets(),
        theme,
        SessionViewerMouseAction::ContributedWidget,
    ));
    // A built-in indicator whose fact the session's agent already shows on
    // its own screen, above this row, takes no space here, whatever the
    // template names (SVSB-AREQ16; the record is the capability model's,
    // ACM-AREQ2, never a case of this view's).
    let available = available.into_iter().map(|widget| {
        widget.filter(|widget| {
            widget.name().is_some()
                || !widget.kind().name().is_some_and(|name| view_model.agent_shows(name))
        })
    });
    StatusRow::from_template(gutter, template, available)
}

/// The leader-mode status row of the live recorder and of the `.ahr` replay
/// viewer (`specs/Session-Viewer-Status-Bar.md` § Leader mode, § The version
/// item), between the row's gutters:
///
/// 1. the version item is laid out first, its last column the one before the
///    right gutter: `Agent Harbor <version>` when that fits between the
///    gutters, else `<version>` alone when that fits, else nothing; the
///    version itself is never cut;
/// 2. the followers fill the columns from the left gutter to three columns
///    before the item (the whole row without it), in order, separated by
///    three blank columns and cut from the right at whole items.
///
/// Returns the cells the version item is drawn in, for its hit zone; `None`
/// when it is not drawn.
fn render_leader_followers(
    frame: &mut Frame<'_>,
    area: Rect,
    followers: &[String],
    version: Option<&str>,
    theme: &Theme,
    gutter: crate::view::status_bar::Gutter,
) -> Option<Rect> {
    use unicode_width::UnicodeWidthStr;
    let separator = "   ";
    let room =
        (area.width as usize).saturating_sub(usize::from(gutter.left) + usize::from(gutter.right));
    let item = version.and_then(|version| {
        crate::live_keys::version_item_forms(version)
            .into_iter()
            .find(|(prefix, version)| prefix.width() + version.width() <= room)
    });
    let item_width = item.as_ref().map_or(0, |(prefix, version)| prefix.width() + version.width());
    // The followers stop three columns before the item.
    let follower_room = match item {
        Some(_) => room.saturating_sub(item_width + separator.width()),
        None => room,
    };
    let mut spans = vec![Span::raw(" ".repeat(usize::from(gutter.left)))];
    let mut used = 0;
    for (index, follower) in followers.iter().enumerate() {
        let sep = if index == 0 { "" } else { separator };
        let width = sep.width() + follower.width();
        if used + width > follower_room {
            break;
        }
        used += width;
        spans.push(Span::styled(
            sep.to_string(),
            Style::default().fg(theme.border),
        ));
        // The key is accented, its label plain.
        let (key, label) = follower.split_once(' ').unwrap_or((follower.as_str(), ""));
        spans.push(Span::styled(
            key.to_string(),
            Style::default().fg(theme.accent),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(theme.text),
        ));
    }
    let zone = item.map(|(prefix, version)| {
        // Right-aligned: the blank columns between the followers and the item.
        spans.push(Span::raw(" ".repeat(room - used - item_width)));
        spans.push(Span::styled(prefix, Style::default().fg(theme.muted)));
        spans.push(Span::styled(version, Style::default().fg(theme.text)));
        Rect {
            x: area.x + gutter.left + (room - item_width) as u16,
            y: area.y,
            width: item_width as u16,
            height: 1,
        }
    });
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        area,
    );
    zone
}

/// Render the exit-confirmation footer special state: the row's left group
/// (the session-health indicators) followed by the "Press ESC again to exit"
/// prompt in error color.
///
/// The prompt has priority: on a narrow row the left group gives up whole
/// widgets in the row's order to leave it room, and only a row narrower than
/// the prompt itself clips it (`specs/Session-Viewer-Status-Bar.md`
/// § Overlays that replace the row).
fn render_exit_confirmation_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    indicators: &crate::view_model::session_indicators::SessionIndicatorsViewModel,
    view_model: &SessionViewerViewModel,
    theme: &Theme,
) {
    use crate::view::status_bar::StatusWidget;

    let gutter = view_model.status_row_gutter();
    let msg = view_model
        .status_bar
        .exit_confirmation_message
        .as_deref()
        .unwrap_or("Press ESC again to exit");
    let prompt = format!(" \u{2022} {msg}");
    // Both gutters and the prompt (with its separator) come off the row first.
    let health_budget = (area.width as usize).saturating_sub(
        usize::from(gutter.left)
            + usize::from(gutter.right)
            + unicode_width::UnicodeWidthStr::width(prompt.as_str()),
    );
    let left: Vec<StatusWidget<()>> = [
        Some(StatusWidget::halts(indicators, theme, None)),
        StatusWidget::changes(indicators, theme),
    ]
    .into_iter()
    .flatten()
    .collect();
    let health = crate::view::status_bar::fitted_left_group_spans(left, theme, health_budget);
    // Without a health group the prompt needs no leading separator.
    let prompt = if health.is_empty() {
        msg.to_string()
    } else {
        prompt
    };
    let mut spans = vec![Span::raw(" ".repeat(usize::from(gutter.left)))];
    spans.extend(health);
    spans.push(Span::styled(prompt, Style::default().fg(theme.error)));
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        area,
    );
}
