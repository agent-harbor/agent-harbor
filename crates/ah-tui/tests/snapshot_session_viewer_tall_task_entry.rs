// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer shows a moment's inline task entry in a pane too short
//! for it
//! (issues/2026-11-03-the-session-viewer-panics-when-a-moments-task-entry-is-taller-than-the-viewer.org).
//!
//! `get_display_structure` subtracted the task entry's height from the
//! viewport's without checking that the entry fits, so a jump to a moment in a
//! 10-row viewer (whose entry needs 11 rows) panicked with "attempt to
//! subtract with overflow" in a debug build and wrapped in a release build.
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
    DisplayStructure, SessionViewerFocusState, SessionViewerMode, SessionViewerMouseAction,
    SessionViewerViewModel,
};
use ah_tui::view_model::task_entry::TASK_ENTRY_TOP_BORDER_HEIGHT;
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

/// The entry fills the pane from its top row: no terminal lines above it, the
/// row the user types into inside the pane, and the rows add up to the pane.
fn assert_entry_fills_the_pane_from_its_top(structure: &DisplayStructure, display_rows: usize) {
    assert!(
        structure.before_task_entry.is_empty(),
        "the entry's top row is the pane's top row: {structure:?}"
    );
    assert_eq!(
        structure.task_entry_height, display_rows,
        "the entry takes the whole pane: {structure:?}"
    );
    assert!(
        structure.after_task_entry.is_empty(),
        "no terminal lines fit beside the entry: {structure:?}"
    );
    assert!(
        TYPING_ROW < structure.task_entry_height,
        "the row the user types into is in the pane: {structure:?}"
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
/// inline task entry needs 11 rows: the entry is shown from its top, clipped
/// at the bottom of the pane, and the pane renders.
#[test]
fn jump_to_a_moment_whose_task_entry_is_taller_than_the_viewer() {
    const VIEWER_ROWS: u16 = 10;
    for index in [0, 1] {
        let mut vm = view_model_with_an_early_and_a_newest_moment(VIEWER_ROWS);
        let display_rows = vm.display_rows() as usize;
        vm.show_task_entry_at_snapshot_index(index);
        assert!(
            vm.task_entry.full_height() as usize > display_rows,
            "the entry ({} rows) is taller than the pane ({display_rows} rows)",
            vm.task_entry.full_height()
        );

        let structure = vm.get_display_structure();
        assert_entry_fills_the_pane_from_its_top(&structure, display_rows);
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
        let display_rows = vm.display_rows() as usize;
        vm.show_task_entry_at_snapshot_index(index);
        assert_eq!(vm.task_entry.full_height() as usize, display_rows);

        let structure = vm.get_display_structure();
        assert_entry_fills_the_pane_from_its_top(&structure, display_rows);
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
    let display_rows = vm.display_rows() as usize;
    vm.show_task_entry_at_snapshot_index(0);
    let lines: Vec<String> = std::iter::once(format!("{ENTRY_TEXT} 4"))
        .chain((2..=10).map(|n| format!("instruction line {n}")))
        .collect();
    vm.task_entry.description = tui_textarea::TextArea::from(lines);
    assert!(
        vm.task_entry.full_height() as usize > display_rows,
        "the entry ({} rows) is taller than the pane ({display_rows} rows)",
        vm.task_entry.full_height()
    );

    let structure = vm.get_display_structure();
    assert_entry_fills_the_pane_from_its_top(&structure, display_rows);
    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    assert_entry_drawn_from(&buffer, cursor, 0);
    let rows = content_rows(&buffer);
    assert!(
        rows[display_rows - ACTION_BAR_ROW_FROM_BOTTOM].contains(ACTION_BAR_GO),
        "the entry's action bar is drawn on its own row: {rows:#?}"
    );
}

/// The inline task entry is drawn above the moment's line, which shows below
/// it as the branch point. A jump to a moment from a window where the entry
/// would end on the pane's last row, pushing that line out, scrolls so the
/// line shows; landing there unscrolled left the entry undrawn.
#[test]
fn jump_scrolls_when_the_moments_line_would_fall_below_the_pane() {
    const VIEWER_ROWS: u16 = 16;
    let mut vm = make_view_model(VIEWER_ROWS);
    for n in 1..=10 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    let moment = record_moment(&mut vm, "middle");
    for n in 11..=40 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    let display_rows = vm.display_rows() as usize;
    vm.show_task_entry_at_snapshot_index(0);
    let entry_rows = vm.task_entry.full_height() as usize;
    assert!(
        entry_rows < display_rows,
        "the entry fits beside terminal lines"
    );

    // Scroll so that the entry's last row is the pane's last row and the
    // moment's line is just below the pane, then jump to the moment again.
    let flush_start = moment + entry_rows - display_rows;
    let landed = vm.scroll_offset.as_usize();
    assert!(landed > flush_start, "the jump left room below the entry");
    vm.scroll_up(landed - flush_start);
    assert_eq!(vm.scroll_offset.as_usize(), flush_start);
    vm.show_task_entry_at_snapshot_index(0);

    let structure = vm.get_display_structure();
    assert_eq!(
        structure.task_entry_height, entry_rows,
        "the entry is shown: {structure:?}"
    );
    assert_eq!(
        structure.after_task_entry.first_line.as_usize(),
        moment,
        "the moment's line shows right below the entry: {structure:?}"
    );

    let entry_top = structure.before_task_entry.len();
    let (buffer, cursor) = render(&mut vm, VIEWER_ROWS);
    assert_entry_drawn_from(&buffer, cursor, entry_top);
    let rows = content_rows(&buffer);
    assert!(
        rows[entry_top + entry_rows].contains(BRANCH_INDICATOR),
        "the moment's line is drawn right below the entry, as the branch point: {rows:#?}"
    );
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
