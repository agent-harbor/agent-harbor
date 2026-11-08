// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer shows a moment's task entry in a pane too short for it
//! (issues/2026-11-03-the-session-viewer-panics-when-a-moments-task-entry-is-taller-than-the-viewer.org),
//! and at the bottom of the pane for every moment, the newest ones included
//! (issues/2026-11-04-the-session-viewer-draws-no-task-entry-for-a-moment-near-the-newest-output.org).
//!
//! `get_display_structure` subtracted the task entry's height from the
//! viewport's without checking that the entry fits, so a jump to a moment in a
//! 10-row viewer (whose entry needs 11 rows) panicked with "attempt to
//! subtract with overflow" in a debug build and wrapped in a release build.
//! The entry was drawn inline at the moment's line, the placement
//! `specs/ah-agent-record.md` §6.0.1 retired, and so not at all for a moment
//! within the newest screen of output; it is now drawn at the bottom, with the
//! moment's line, the branch point, right above it.
//!
//! Layers (per `docs/contributors/Designing-Automated-Tests.md`): the view
//! model (`get_display_structure` after a jump to a moment) and the rendered
//! view through a ratatui `TestBackend`: the entry's title and the row the
//! user types into are drawn, and the text cursor is on that row.
//!
//! @tag tui session-viewer
//! @spec specs/ah-agent-record.md

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_mux_ah::cursor::FrameCursor;
use ah_recorder::{AhrSnapshot, TerminalState};
use ah_tui::theme::Theme;
use ah_tui::view::HitTestRegistry;
use ah_tui::view::session_viewer::{apply_frame_cursor, render_session_viewer_frame};
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    SessionViewerFocusState, SessionViewerMode, SessionViewerMouseAction, SessionViewerMsg,
    SessionViewerViewModel,
};
use ah_tui::view_model::task_entry::TASK_ENTRY_TOP_BORDER_HEIGHT;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

const WIDTH: u16 = 60;
/// Lines the recorder keeps above the screen: enough that nothing drops.
const SCROLLBACK: usize = 100;
/// The text the moment's task entry opens with (the view model's own).
const ENTRY_TEXT: &str = "Continue from snapshot at line";

/// A viewer `viewer_rows` tall (its last row is the status row) over a
/// recorder whose PTY fills the rest.
fn make_view_model(viewer_rows: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: ah_tui::settings::Settings::default(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "tall-task-entry",
        None,
        &Theme::default(),
    );
    let pty_rows = viewer_rows - 1;
    let terminal_state = TerminalState::new_with_scrollback(pty_rows, WIDTH, SCROLLBACK);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        WIDTH,
        viewer_rows,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

fn feed(vm: &mut SessionViewerViewModel, bytes: &[u8]) {
    vm.recording_terminal_state.borrow_mut().process_data(bytes);
}

fn record_moment(vm: &mut SessionViewerViewModel, label: &str) -> usize {
    vm.recording_terminal_state
        .borrow_mut()
        .record_snapshot(AhrSnapshot::new(1_000).with_label(label.to_string()))
        .line
        .as_usize()
}

/// A viewer holding `line 1` .. `line 40` with a moment after `line 3`, early
/// in the output, and one at the shell prompt, the newest line.
fn view_model_with_an_early_and_a_newest_moment(viewer_rows: u16) -> SessionViewerViewModel {
    let mut vm = make_view_model(viewer_rows);
    feed(&mut vm, b"line 1\r\nline 2\r\nline 3\r\n");
    record_moment(&mut vm, "early");
    for n in 4..=40 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    feed(&mut vm, b"$ ");
    record_moment(&mut vm, "newest");
    vm
}

/// Render the viewer with the task entry focused, returning the drawn frame and
/// its hardware cursor.
fn render(vm: &mut SessionViewerViewModel, viewer_rows: u16) -> (Buffer, FrameCursor) {
    vm.focus_element = SessionViewerFocusState::TaskEntry;
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, viewer_rows)).expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    let mut cursor = FrameCursor::default();
    terminal
        .draw(|f| {
            cursor = render_session_viewer_frame(f, vm, &mut hits, &Theme::default());
            apply_frame_cursor(f, cursor);
        })
        .expect("render");
    (terminal.backend().buffer().clone(), cursor)
}

/// The pane's rows above the status row, each trimmed.
fn content_rows(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area().height - 1)
        .map(|y| {
            let mut s = String::new();
            for x in 0..buffer.area().width {
                s.push_str(buffer[(x, y)].symbol());
            }
            s.trim_end().to_string()
        })
        .collect()
}

/// The entry's row that holds its title, one below the title box's top cap.
const TITLE_ROW: usize = 1;
/// The entry's first textarea row: the row the user types into.
const TYPING_ROW: usize = TASK_ENTRY_TOP_BORDER_HEIGHT as usize;
/// The title the draft card draws in its top border.
const ENTRY_TITLE: &str = "New Task";
/// The text the moment's line is drawn with: the branch point.
const BRANCH_INDICATOR: &str = "The agent session will be branched here";
/// The action bar's row, counted up from the entry's bottom row (the middle
/// row of its three-row bottom stack), and the button it always shows.
const ACTION_BAR_ROW_FROM_BOTTOM: usize = 2;
const ACTION_BAR_GO: &str = "GO";

/// The entry, drawn at the bottom, takes every row above the status row: no
/// terminal lines are shown beside it (`specs/ah-agent-record.md` §6.0.1).
fn assert_no_terminal_lines_beside_the_entry(vm: &mut SessionViewerViewModel) {
    assert_eq!(vm.display_rows(), 0, "the entry takes every row");
    let structure = vm.get_display_structure();
    assert!(
        structure.terminal_output.is_empty()
            && structure.before_task_entry.is_empty()
            && structure.after_task_entry.is_empty(),
        "no terminal lines fit beside the entry: {structure:?}"
    );
}

/// The rendered frame shows the entry whose top row is the pane's row
/// `entry_top`: its title, and the moment's text on the row the user types
/// into, with the text cursor shown on that row.
fn assert_entry_drawn_from(buffer: &Buffer, cursor: FrameCursor, entry_top: usize) {
    let rows = content_rows(buffer);
    assert!(
        rows[entry_top + TITLE_ROW].contains(ENTRY_TITLE),
        "the entry's title row is drawn at pane row {}: {rows:#?}",
        entry_top + TITLE_ROW
    );
    assert!(
        rows[entry_top + TYPING_ROW].contains(ENTRY_TEXT),
        "the row the user types into shows the entry's text: {rows:#?}"
    );
    let shown = cursor.shown_at().expect("the text cursor is shown");
    assert_eq!(
        shown.y as usize,
        entry_top + TYPING_ROW,
        "the text cursor is on the row the user types into: {rows:#?}"
    );
}

/// A 10-row viewer (9 rows above the status row) jumps to a moment whose
/// task entry needs 11 rows: the entry is shown from its top, clipped at the
/// bottom of the pane, and the pane renders.
#[test]
fn jump_to_a_moment_whose_task_entry_is_taller_than_the_viewer() {
    const VIEWER_ROWS: u16 = 10;
    for index in [0, 1] {
        let mut vm = view_model_with_an_early_and_a_newest_moment(VIEWER_ROWS);
        let pane_rows = vm.display_rows() as usize;
        vm.show_task_entry_at_snapshot_index(index);
        assert!(
            vm.task_entry.full_height() as usize > pane_rows,
            "the entry ({} rows) is taller than the pane ({pane_rows} rows)",
            vm.task_entry.full_height()
        );

        assert_no_terminal_lines_beside_the_entry(&mut vm);
        let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
        assert_entry_drawn_from(&buffer, cursor, 0);
    }
}

/// A viewer whose pane is exactly as tall as the moment's task entry shows the
/// whole entry, with no terminal lines beside it.
#[test]
fn jump_to_a_moment_whose_task_entry_is_exactly_the_viewer_height() {
    let probe = make_view_model(20);
    let entry_rows = probe.task_entry.full_height();
    let viewer_rows = entry_rows + 1;
    for index in [0, 1] {
        let mut vm = view_model_with_an_early_and_a_newest_moment(viewer_rows);
        let pane_rows = vm.display_rows() as usize;
        vm.show_task_entry_at_snapshot_index(index);
        assert_eq!(vm.task_entry.full_height() as usize, pane_rows);

        assert_no_terminal_lines_beside_the_entry(&mut vm);
        let (buffer, cursor) = render(&mut vm, viewer_rows);
        assert_entry_drawn_from(&buffer, cursor, 0);
    }
}

/// A multi-line task entry taller than the pane, in a pane with room for the
/// draft card's shortest layout, takes that squeezed layout rather than being
/// cut off: its title, the row the user types into and its action bar all
/// show.
#[test]
fn a_multi_line_task_entry_taller_than_the_viewer_keeps_its_action_bar() {
    const VIEWER_ROWS: u16 = 16;
    let mut vm = view_model_with_an_early_and_a_newest_moment(VIEWER_ROWS);
    let pane_rows = vm.display_rows() as usize;
    vm.show_task_entry_at_snapshot_index(0);
    let lines: Vec<String> = std::iter::once(format!("{ENTRY_TEXT} 4"))
        .chain((2..=10).map(|n| format!("instruction line {n}")))
        .collect();
    vm.task_entry.description = tui_textarea::TextArea::from(lines);
    assert!(
        vm.task_entry.full_height() as usize > pane_rows,
        "the entry ({} rows) is taller than the pane ({pane_rows} rows)",
        vm.task_entry.full_height()
    );

    assert_no_terminal_lines_beside_the_entry(&mut vm);
    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    assert_entry_drawn_from(&buffer, cursor, 0);
    let rows = content_rows(&buffer);
    assert!(
        rows[pane_rows - ACTION_BAR_ROW_FROM_BOTTOM].contains(ACTION_BAR_GO),
        "the entry's action bar is drawn on its own row: {rows:#?}"
    );
}

/// A jump to a moment after the window was scrolled away from it positions the
/// window on the moment again: its line, drawn as the branch point, is right
/// above the task entry at the bottom.
#[test]
fn jump_after_scrolling_away_puts_the_moment_back_above_the_entry() {
    const VIEWER_ROWS: u16 = 16;
    let mut vm = make_view_model(VIEWER_ROWS);
    for n in 1..=10 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    let moment = record_moment(&mut vm, "middle");
    for n in 11..=40 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    vm.show_task_entry_at_snapshot_index(0);
    let window_rows = vm.display_rows() as usize;
    assert!(window_rows > 1, "the entry fits beside terminal lines");

    // Scroll one line on, so that the moment's line is no longer right above
    // the entry, then jump to the moment again.
    let landed = vm.scroll_offset.as_usize();
    vm.scroll_down(1, window_rows);
    assert_eq!(vm.scroll_offset.as_usize(), landed + 1);
    vm.show_task_entry_at_snapshot_index(0);
    assert_eq!(
        vm.scroll_offset.as_usize(),
        landed,
        "the jump lands where it did"
    );

    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    let entry_top = assert_entry_at_the_bottom(&vm, &buffer, cursor);
    assert_moment_right_above_the_entry(&mut vm, &buffer, entry_top, moment, "line 10");
}

/// `keys:move-to-previous-snapshot` / `keys:move-to-next-snapshot` (default
/// Ctrl+Shift+Up / Ctrl+Shift+Down).
fn moment_key(code: KeyCode) -> SessionViewerMsg {
    SessionViewerMsg::Key(KeyEvent {
        code,
        modifiers: KeyModifiers::SHIFT | KeyModifiers::CONTROL,
        kind: KeyEventKind::Press,
        state: KeyEventState::empty(),
    })
}

/// A viewer holding `line 1` .. `line 40` with moments after `line 3`, after
/// `line 20` (the middle of the scrollback) and at the shell prompt (the
/// newest line).
fn view_model_with_three_moments(viewer_rows: u16) -> SessionViewerViewModel {
    let mut vm = make_view_model(viewer_rows);
    feed(&mut vm, b"line 1\r\nline 2\r\nline 3\r\n");
    record_moment(&mut vm, "early");
    for n in 4..=20 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    record_moment(&mut vm, "middle");
    for n in 21..=40 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    feed(&mut vm, b"$ ");
    record_moment(&mut vm, "newest");
    vm
}

/// The instructions box is drawn at the bottom of the pane, its last row just
/// above the status row, whichever moment is selected
/// (`specs/ah-agent-record.md` §6.0.1): its title, the moment's text on the
/// row the user types into, and the text cursor on that row. Returns the
/// pane row of the box's top.
fn assert_entry_at_the_bottom(
    vm: &SessionViewerViewModel,
    buffer: &Buffer,
    cursor: FrameCursor,
) -> usize {
    let rows = content_rows(buffer);
    let entry_rows = vm.task_entry.full_height() as usize;
    assert!(
        entry_rows < rows.len(),
        "the box fits beside terminal lines"
    );
    let entry_top = rows.len() - entry_rows;
    assert_entry_drawn_from(buffer, cursor, entry_top);
    assert!(
        rows[..entry_top].iter().all(|row| !row.contains(ENTRY_TITLE)),
        "the box is drawn only at the bottom: {rows:#?}"
    );
    entry_top
}

/// The selected moment's restored context sits right above the bottom box:
/// the branch marker on the row just above the box, in place of the moment's
/// line, and the window's last terminal line is the moment's line, with the
/// line before it (`context`) on the row above the marker.
fn assert_moment_right_above_the_entry(
    vm: &mut SessionViewerViewModel,
    buffer: &Buffer,
    entry_top: usize,
    moment_line: usize,
    context: &str,
) {
    let structure = vm.get_display_structure();
    assert_eq!(
        structure.terminal_output.last_line.as_usize(),
        moment_line,
        "the moment's line is the last terminal line shown: {structure:?}"
    );
    let rows = content_rows(buffer);
    assert!(
        rows[entry_top - 1].contains(BRANCH_INDICATOR),
        "the branch marker is directly above the box: {rows:#?}"
    );
    assert_eq!(
        rows[entry_top - 2],
        context,
        "the moment's context is drawn above the marker: {rows:#?}"
    );
}

/// The newest moment, on the last line of the output, opens its instructions
/// box at the bottom of the pane like any other moment, with the branch
/// marker right above it. Drawn inline at the moment's line, the box had no
/// room below the newest full screen and was not drawn at all
/// (issues/2026-11-04-the-session-viewer-draws-no-task-entry-for-a-moment-near-the-newest-output.org).
#[test]
fn jump_to_the_newest_moment_draws_the_entry_at_the_bottom() {
    const VIEWER_ROWS: u16 = 20;
    let mut vm = view_model_with_three_moments(VIEWER_ROWS);
    let _ = vm.update(moment_key(KeyCode::Up));
    assert_eq!(
        vm.current_snapshot_index,
        Some(2),
        "the jump lands on the newest moment"
    );
    let moment_line = vm.recording_terminal_state.borrow().snapshot_line_index(2).as_usize();

    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    let entry_top = assert_entry_at_the_bottom(&vm, &buffer, cursor);
    assert_moment_right_above_the_entry(&mut vm, &buffer, entry_top, moment_line, "line 40");
}

/// A moment in the middle of the scrollback opens its box at the bottom too,
/// not inline at its line, and the view is positioned so that the moment's
/// line, drawn as the branch marker, sits right above the box.
#[test]
fn jump_to_a_moment_in_the_middle_draws_the_entry_at_the_bottom() {
    const VIEWER_ROWS: u16 = 20;
    let mut vm = view_model_with_three_moments(VIEWER_ROWS);
    vm.show_task_entry_at_snapshot_index(1);
    let moment_line = vm.recording_terminal_state.borrow().snapshot_line_index(1).as_usize();

    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    let entry_top = assert_entry_at_the_bottom(&vm, &buffer, cursor);
    assert_moment_right_above_the_entry(&mut vm, &buffer, entry_top, moment_line, "line 20");
}

/// Moving between moments with Ctrl+Shift+Up / Ctrl+Shift+Down keeps the box
/// at the bottom: each moment's branch marker is drawn above it, right above
/// it for every moment with a screen of output before it.
#[test]
fn moving_between_moments_keeps_the_entry_at_the_bottom() {
    const VIEWER_ROWS: u16 = 20;
    let mut vm = view_model_with_three_moments(VIEWER_ROWS);
    let steps = [
        (KeyCode::Up, 2, Some("line 40")),
        (KeyCode::Up, 1, Some("line 20")),
        (KeyCode::Up, 0, None),
        (KeyCode::Down, 1, Some("line 20")),
        (KeyCode::Down, 2, Some("line 40")),
    ];
    for (key, index, context) in steps {
        let _ = vm.update(moment_key(key));
        assert_eq!(
            vm.current_snapshot_index,
            Some(index),
            "{key:?} lands on moment {index}"
        );
        let moment_line =
            vm.recording_terminal_state.borrow().snapshot_line_index(index).as_usize();

        let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
        let entry_top = assert_entry_at_the_bottom(&vm, &buffer, cursor);
        match context {
            Some(context) => {
                assert_moment_right_above_the_entry(
                    &mut vm,
                    &buffer,
                    entry_top,
                    moment_line,
                    context,
                );
            }
            // The early moment has fewer lines before it than the pane has
            // rows: the window starts at the first line, and the marker is on
            // the moment's own row above the box.
            None => {
                let rows = content_rows(&buffer);
                assert!(
                    rows[moment_line].contains(BRANCH_INDICATOR),
                    "the branch marker is on the moment's row: {rows:#?}"
                );
            }
        }
    }
}

/// The task entry at the bottom of a pane too short for it (the bottom
/// positioning, with no moment selected) leaves no rows for terminal lines;
/// the viewer still renders the entry's title and the row the user types
/// into, with the text cursor on it.
#[test]
fn bottom_task_entry_taller_than_the_viewer_leaves_no_terminal_rows() {
    const VIEWER_ROWS: u16 = 10;
    let mut vm = make_view_model(VIEWER_ROWS);
    feed(&mut vm, b"line 1\r\nline 2\r\n$ ");
    vm.show_task_entry();
    assert_eq!(vm.display_rows(), 0, "the entry takes every row");

    let structure = vm.get_display_structure();
    assert!(
        structure.terminal_output.is_empty() && structure.before_task_entry.is_empty(),
        "no terminal lines are shown: {structure:?}"
    );

    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    let rows = content_rows(&buffer);
    let title_row = rows
        .iter()
        .position(|row| row.contains(ENTRY_TITLE))
        .unwrap_or_else(|| panic!("the entry's title is drawn: {rows:#?}"));
    let entry_top = title_row - TITLE_ROW;
    assert!(
        entry_top + TYPING_ROW < rows.len(),
        "the row the user types into is in the pane: {rows:#?}"
    );
    let shown = cursor.shown_at().expect("the text cursor is shown");
    assert_eq!(
        shown.y as usize,
        entry_top + TYPING_ROW,
        "the text cursor is on the row the user types into: {rows:#?}"
    );
}

/// A moment on the recording's first line, before any output, opens its box
/// at the bottom too: the window starts at that line, which is drawn as the
/// branch marker on the pane's top row.
#[test]
fn jump_to_a_moment_on_the_first_line_draws_the_entry_at_the_bottom() {
    const VIEWER_ROWS: u16 = 20;
    let mut vm = make_view_model(VIEWER_ROWS);
    let moment = record_moment(&mut vm, "first");
    assert_eq!(moment, 0, "the moment is on the first line");
    for n in 1..=40 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    vm.show_task_entry_at_snapshot_index(0);
    assert_eq!(
        vm.scroll_offset.as_usize(),
        0,
        "the window starts at the first line"
    );

    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    let entry_top = assert_entry_at_the_bottom(&vm, &buffer, cursor);
    let rows = content_rows(&buffer);
    assert!(
        rows[0].contains(BRANCH_INDICATOR),
        "the branch marker is on the pane's top row: {rows:#?}"
    );
    assert_eq!(
        rows[1], "line 2",
        "the output after the moment follows it: {rows:#?}"
    );
    assert!(entry_top > 1, "the box is below them: {rows:#?}");
}

/// A pane one row taller than the box gives that row to the moment's line:
/// the branch marker is on the pane's top row, right above the box.
#[test]
fn a_pane_one_row_taller_than_the_entry_shows_the_branch_marker_above_it() {
    let probe = make_view_model(20);
    let viewer_rows = probe.task_entry.full_height() + 2;
    for index in [1, 2] {
        let mut vm = view_model_with_three_moments(viewer_rows);
        vm.show_task_entry_at_snapshot_index(index);
        assert_eq!(vm.display_rows(), 1, "one row is left for terminal lines");
        let moment_line =
            vm.recording_terminal_state.borrow().snapshot_line_index(index).as_usize();

        let (buffer, cursor) = render(&mut vm, viewer_rows);
        let entry_top = assert_entry_at_the_bottom(&vm, &buffer, cursor);
        assert_eq!(entry_top, 1, "the box starts on the pane's second row");
        let structure = vm.get_display_structure();
        assert_eq!(
            (
                structure.terminal_output.first_line.as_usize(),
                structure.terminal_output.last_line.as_usize()
            ),
            (moment_line, moment_line),
            "the one terminal line shown is the moment's: {structure:?}"
        );
        let rows = content_rows(&buffer);
        assert!(
            rows[0].contains(BRANCH_INDICATOR),
            "the branch marker is on the pane's top row: {rows:#?}"
        );
    }
}

/// Scrolling with the box open moves the terminal lines and leaves the box at
/// the bottom: scrolled on by three lines, the branch marker is three rows
/// higher, and the output after the moment fills the rows under it.
#[test]
fn scrolling_with_the_entry_open_keeps_it_at_the_bottom() {
    const VIEWER_ROWS: u16 = 20;
    let mut vm = view_model_with_three_moments(VIEWER_ROWS);
    vm.show_task_entry_at_snapshot_index(1);
    let window_rows = vm.display_rows() as usize;
    vm.scroll_down(3, window_rows);
    assert!(vm.task_entry_visible, "the box stays open");

    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    let entry_top = assert_entry_at_the_bottom(&vm, &buffer, cursor);
    let rows = content_rows(&buffer);
    assert!(
        rows[entry_top - 4].contains(BRANCH_INDICATOR),
        "the branch marker moved up three rows: {rows:#?}"
    );
    assert_eq!(
        rows[entry_top - 3..entry_top],
        ["line 22", "line 23", "line 24"],
        "the output after the moment is under the marker: {rows:#?}"
    );
}

/// Resizing the viewer with the box open keeps the box at the bottom of the
/// new pane, its last row just above the status row, taller or shorter.
#[test]
fn resizing_the_viewer_keeps_the_entry_at_the_bottom() {
    let mut vm = view_model_with_three_moments(20);
    vm.show_task_entry_at_snapshot_index(1);
    for viewer_rows in [30, 14, 20] {
        vm.terminal_rows = viewer_rows;
        let (buffer, cursor) = render(&mut vm, viewer_rows);
        assert_entry_at_the_bottom(&vm, &buffer, cursor);
        let structure = vm.get_display_structure();
        assert_eq!(
            structure.terminal_output.len(),
            vm.display_rows() as usize,
            "the terminal lines fill the rows above the box: {structure:?}"
        );
    }
}
