// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live session viewer keeps following the agent once the recorder's
//! scrollback passes its cap
//! (issues/2026-11-03-the-session-viewer-freezes-for-good-once-its-scrollback-passes-its-cap.org).
//!
//! The recorder holds at most `scrollback` lines above the screen; older lines
//! drop off the top. The viewer used to pick its window from the count of lines
//! still held and then read that number back as an absolute line index, so once
//! lines started dropping the window stayed where the cap was hit and the pane
//! stopped repainting for good. These tests drive a viewer over a
//! `TerminalState` with a 10-line scrollback past its cap and render it through
//! a ratatui `TestBackend`, so the 1,000,000-line production cap is exercised
//! with a few dozen lines.
//!
//! Layers (per `docs/contributors/Designing-Automated-Tests.md`): the view
//! model (`get_display_structure`, the status-bar indicators, scrolling
//! operations) and the rendered view, plus a golden snapshot of the frame.
//!
//! @tag tui session-viewer
//! @spec specs/ah-agent-record.md

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::{AhrSnapshot, TerminalState};
use ah_tui::settings::KeyboardOperation;
use ah_tui::theme::Theme;
use ah_tui::view::HitTestRegistry;
use ah_tui::view::session_viewer::render_session_viewer;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    SessionViewerMode, SessionViewerMouseAction, SessionViewerMsg, SessionViewerViewModel,
};
use ah_tui::viewer::{ViewerConfig, update_row_metadata_with_autofollow};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

/// The viewer's width, which is also the agent's PTY width.
const WIDTH: u16 = 40;
/// The agent's PTY height. The viewer is one row taller for its status row,
/// as the live recorder sizes the PTY to the viewer's display area.
const PTY_ROWS: u16 = 5;
const VIEWER_ROWS: u16 = PTY_ROWS + 1;
/// Lines the recorder keeps above the screen before dropping the oldest.
const SCROLLBACK: usize = 10;

const MARKER: &str = "MARKER-PAST-CAP";
const PROMPT: &str = "$ ";

fn make_view_model() -> SessionViewerViewModel {
    make_view_model_with_pty_rows(PTY_ROWS)
}

/// A viewer over a recorder whose PTY is `pty_rows` tall, with the 10-line
/// scrollback.
fn make_view_model_with_pty_rows(pty_rows: u16) -> SessionViewerViewModel {
    make_view_model_sized(pty_rows, WIDTH)
}

/// A viewer `width` columns wide over a recorder whose PTY is `pty_rows` tall,
/// with the 10-line scrollback.
fn make_view_model_sized(pty_rows: u16, width: u16) -> SessionViewerViewModel {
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
        "scrollback-cap",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(pty_rows, width, SCROLLBACK);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        pty_rows + 1,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

fn viewer_config(width: u16, rows: u16) -> ViewerConfig {
    ViewerConfig {
        terminal_cols: width,
        terminal_rows: rows,
        scrollback: SCROLLBACK,
        is_replay_mode: false,
    }
}

fn feed(vm: &mut SessionViewerViewModel, bytes: &[u8]) {
    vm.recording_terminal_state.borrow_mut().process_data(bytes);
}

/// Feed lines `line 1` .. `line 30`, the marker and a shell prompt: far more
/// than the 5 screen rows plus the 10 lines of scrollback the recorder keeps,
/// so 21 lines have dropped off the top.
fn feed_past_the_cap(vm: &mut SessionViewerViewModel) {
    for n in 1..=30 {
        feed(vm, format!("line {n}\r\n").as_bytes());
    }
    feed(vm, format!("{MARKER}\r\n{PROMPT}").as_bytes());
    let ts = vm.recording_terminal_state.borrow();
    assert!(
        ts.total_output_lines() > ts.total_output_lines_in_memory(),
        "the scenario must push lines off the top of the scrollback"
    );
}

/// One live-loop frame: the recorder's per-frame follow step, then a render.
fn frame(vm: &mut SessionViewerViewModel) -> Buffer {
    frame_sized(vm, WIDTH, VIEWER_ROWS)
}

/// One live-loop frame of a viewer `width` columns by `rows` rows.
fn frame_sized(vm: &mut SessionViewerViewModel, width: u16, rows: u16) -> Buffer {
    update_row_metadata_with_autofollow(vm, &viewer_config(width, rows));
    let mut terminal = Terminal::new(TestBackend::new(width, rows)).expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|f| render_session_viewer(f, vm, &mut hits, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

/// The bottom (status) row of a frame with its non-ASCII glyphs (the warning
/// sign, separators) dropped, so notice text compares plainly.
fn status_row(buffer: &Buffer) -> String {
    let y = buffer.area().height - 1;
    let mut s = String::new();
    for x in 0..buffer.area().width {
        s.push_str(buffer[(x, y)].symbol());
    }
    s.chars().filter(char::is_ascii).collect::<String>().trim().to_string()
}

/// The terminal content rows of a frame (the status row left out), trimmed.
/// The numbered lines, marker and prompt are plain ASCII.
fn content_rows(buffer: &Buffer) -> Vec<String> {
    (0..PTY_ROWS)
        .map(|y| {
            let mut s = String::new();
            for x in 0..buffer.area().width {
                s.push_str(buffer[(x, y)].symbol());
            }
            s.trim_end().to_string()
        })
        .collect()
}

/// The newest output (the marker and the prompt under it) paints at the
/// bottom of the pane after the scrollback cap is passed, and the next line
/// the agent writes changes the frame.
#[test]
fn viewer_keeps_following_past_the_scrollback_cap() {
    let mut vm = make_view_model();
    feed_past_the_cap(&mut vm);
    let _ = vm.update(SessionViewerMsg::Tick);

    let rows = content_rows(&frame(&mut vm));
    assert_eq!(
        rows,
        ["line 28", "line 29", "line 30", MARKER, PROMPT.trim_end()],
        "the pane shows the agent's screen past the cap"
    );

    let before = rows;
    feed(&mut vm, b"echo next\r\nNEXT-LINE\r\n$ ");
    let after = content_rows(&frame(&mut vm));
    assert_ne!(after, before, "new output repaints the pane past the cap");
    assert_eq!(
        after,
        ["line 30", MARKER, "$ echo next", "NEXT-LINE", "$"],
        "the pane follows the new output"
    );
}

/// The view model's window is in the recorder's absolute line numbering: its
/// last line is the last line the recorder has output, not the count of lines
/// it still holds.
#[test]
fn display_structure_ends_at_the_newest_absolute_line_past_the_cap() {
    let mut vm = make_view_model();
    feed_past_the_cap(&mut vm);

    let structure = vm.get_display_structure();
    let ts = vm.recording_terminal_state.borrow();
    let total = ts.total_output_lines();
    assert_eq!(
        structure.terminal_output.last_line.as_usize(),
        total - 1,
        "the window ends at the newest line"
    );
    assert_eq!(
        structure.terminal_output.first_line.as_usize(),
        total - PTY_ROWS as usize,
        "the window is one screen tall"
    );
}

/// Scrolling up past the cap shows older lines the recorder still holds, Home
/// lands on the oldest held line, and End and typing to the agent come back to
/// the live screen.
#[test]
fn scrolling_up_and_back_to_the_bottom_past_the_cap() {
    let mut vm = make_view_model();
    feed_past_the_cap(&mut vm);
    let live = content_rows(&frame(&mut vm));

    let _ = vm.run_operation(KeyboardOperation::ScrollUpOneScreen);
    let up = content_rows(&frame(&mut vm));
    assert_eq!(
        up,
        ["line 23", "line 24", "line 25", "line 26", "line 27"],
        "one screen up shows the five lines above the live screen"
    );

    let _ = vm.run_operation(KeyboardOperation::MoveToBeginningOfDocument);
    let top = content_rows(&frame(&mut vm));
    assert_eq!(
        top,
        ["line 18", "line 19", "line 20", "line 21", "line 22"],
        "Home shows the oldest lines still held (10 of scrollback above the screen)"
    );

    let _ = vm.run_operation(KeyboardOperation::MoveToEndOfDocument);
    assert_eq!(
        content_rows(&frame(&mut vm)),
        live,
        "End returns to the live screen"
    );

    let _ = vm.run_operation(KeyboardOperation::ScrollUpOneScreen);
    vm.refocus_on_agent_input();
    feed(&mut vm, b"x");
    let refocused = content_rows(&frame(&mut vm));
    assert_eq!(
        refocused.last().map(String::as_str),
        Some("$ x"),
        "typing to the agent refocuses on its prompt past the cap"
    );
}

/// The 1-based absolute number of the last line the viewer drew, from the
/// first line of its last frame (`last_scroll_top`, absolute, §7.7).
fn last_drawn_line(vm: &SessionViewerViewModel) -> usize {
    vm.last_scroll_top + PTY_ROWS as usize
}

/// The absolute line numbering counts every line the session has output, so
/// it keeps counting past the cap instead of stopping at the number of lines
/// still held, and the viewport is placed in it (`specs/ah-agent-record.md`
/// §7.7). The status row no longer shows it as an `N/N` counter
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ2).
#[test]
fn absolute_line_numbering_keeps_counting_past_the_cap() {
    let mut vm = make_view_model();
    feed_past_the_cap(&mut vm);
    let _ = frame(&mut vm);

    let total = vm.recording_terminal_state.borrow().total_output_lines();
    assert_eq!(
        last_drawn_line(&vm),
        total,
        "following: the last drawn line is the newest of all output"
    );

    feed(&mut vm, b"\r\none more\r\n$ ");
    let _ = frame(&mut vm);
    assert_eq!(
        vm.recording_terminal_state.borrow().total_output_lines(),
        total + 2,
        "the numbering advances with each new line past the cap"
    );
    assert_eq!(last_drawn_line(&vm), total + 2);

    let _ = vm.run_operation(KeyboardOperation::ScrollUpOneScreen);
    let _ = frame(&mut vm);
    assert_eq!(
        last_drawn_line(&vm),
        total + 2 - PTY_ROWS as usize,
        "scrolled up one screen: the viewport is placed at its absolute line"
    );
}

/// A moment recorded past the cap is landed on: opening the task entry at it
/// brings the line the moment was taken on into the window. The PTY is taller
/// here so terminal lines fit above the task entry at the bottom.
#[test]
fn moment_recorded_past_the_cap_is_shown() {
    let mut vm = make_view_model_with_pty_rows(15);
    feed_past_the_cap(&mut vm);
    let moment = vm
        .recording_terminal_state
        .borrow_mut()
        .record_snapshot(AhrSnapshot::new(1_000).with_label("past-cap".to_string()));
    vm.show_task_entry_at_snapshot_index(0);

    let structure = vm.get_display_structure();
    let line = moment.line.as_usize();
    assert!(
        structure.terminal_output.first_line.as_usize() <= line
            && line <= structure.terminal_output.last_line.as_usize(),
        "the moment's line {line} is in the window {:?}",
        structure.terminal_output
    );
}

/// Golden snapshot of the pane past the cap, after one more line.
#[test]
fn snapshot_session_viewer_past_the_scrollback_cap() {
    let mut vm = make_view_model();
    feed_past_the_cap(&mut vm);
    let _ = frame(&mut vm);
    feed(&mut vm, b"echo next\r\nNEXT-LINE\r\n$ ");
    insta::assert_snapshot!(
        "session_viewer_past_the_scrollback_cap",
        content_rows(&frame(&mut vm)).join("\n")
    );
}

/// The step from a full scrollback to the first dropped line: with 14 lines
/// output the 10 lines of scrollback are exactly full and nothing has dropped
/// yet; the 15th line drops the oldest. The pane shows the newest lines on both
/// sides of that step.
#[test]
fn viewer_follows_across_the_first_dropped_line() {
    let mut vm = make_view_model();
    for n in 1..=14 {
        feed(&mut vm, format!("line {n}\r\n").as_bytes());
    }
    {
        let ts = vm.recording_terminal_state.borrow();
        assert_eq!(ts.total_output_lines(), ts.total_output_lines_in_memory());
        assert_eq!(
            ts.total_output_lines_in_memory(),
            SCROLLBACK + PTY_ROWS as usize
        );
    }
    assert_eq!(
        content_rows(&frame(&mut vm)),
        ["line 11", "line 12", "line 13", "line 14", ""],
        "scrollback exactly full: the pane shows the newest lines"
    );

    feed(&mut vm, b"line 15\r\n");
    {
        let ts = vm.recording_terminal_state.borrow();
        assert_eq!(
            ts.total_output_lines(),
            ts.total_output_lines_in_memory() + 1,
            "the 15th line drops the oldest"
        );
    }
    assert_eq!(
        content_rows(&frame(&mut vm)),
        ["line 12", "line 13", "line 14", "line 15", ""],
        "one line dropped: the pane still shows the newest lines"
    );
}

/// A moment whose line has dropped off the top of the scrollback lands the
/// window on the oldest line still held, never above it, with the task entry
/// at the bottom of the pane, not between terminal lines
/// (`specs/ah-agent-record.md` sections 6.0.1 and 7.7). The PTY is tall
/// enough for terminal lines to show above the entry.
#[test]
fn moment_that_dropped_off_lands_on_the_oldest_held_line() {
    let mut vm = make_view_model_with_pty_rows(TALL_PTY_ROWS);
    feed(&mut vm, b"line 1\r\nline 2\r\n");
    let moment = vm
        .recording_terminal_state
        .borrow_mut()
        .record_snapshot(AhrSnapshot::new(1_000).with_label("dropped".to_string()));
    feed_past_the_cap(&mut vm);
    let first_held = vm.first_held_line();
    assert!(
        moment.line.as_usize() < first_held,
        "the moment's line {} has dropped off (oldest held: {first_held})",
        moment.line.as_usize()
    );

    vm.show_task_entry_at_snapshot_index(0);
    assert_eq!(vm.scroll_offset.as_usize(), first_held);
    let structure = vm.get_display_structure();
    assert_eq!(
        structure.terminal_output.first_line.as_usize(),
        first_held,
        "the window starts at the oldest held line"
    );
    assert_eq!(
        structure.task_entry_height, 0,
        "no task entry is drawn between terminal lines"
    );

    // Rendered, the box is at the bottom, its last row just above the status
    // row, and the terminal lines above it show no branch marker: the line it
    // would mark is gone.
    let buffer = frame_sized(&mut vm, WIDTH, TALL_PTY_ROWS + 1);
    let rows: Vec<String> = (0..TALL_PTY_ROWS)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    let entry_top = (TALL_PTY_ROWS - vm.task_entry.full_height()) as usize;
    assert!(
        rows[entry_top + 1].contains("New Task"),
        "the box's title is on its second row, at the bottom of the pane: {rows:#?}"
    );
    assert!(
        rows.iter().all(|row| !row.contains("branched here")),
        "no branch marker is drawn for a line that is gone: {rows:#?}"
    );
}

/// What a jump to a dropped-off moment says (`specs/ah-agent-record.md`
/// section 7.7).
const DROPPED_MOMENT_NOTICE: &str =
    "this moment's output is no longer held; showing the oldest line kept";

/// A viewer wide enough for the dropped-moment notice on its status row.
const WIDE: u16 = 100;
/// A PTY tall enough for terminal lines to fit above the task entry
/// at a held moment (as in `moment_recorded_past_the_cap_is_shown`).
const TALL_PTY_ROWS: u16 = 15;

/// A wide viewer holding two moments: moment 0, recorded on `line 2`, which
/// then drops off the top of the scrollback, and moment 1, recorded past the
/// cap and still held.
fn wide_view_model_with_a_dropped_and_a_held_moment() -> SessionViewerViewModel {
    let mut vm = make_view_model_sized(TALL_PTY_ROWS, WIDE);
    feed(&mut vm, b"line 1\r\nline 2\r\n");
    let dropped = vm
        .recording_terminal_state
        .borrow_mut()
        .record_snapshot(AhrSnapshot::new(1_000).with_label("dropped".to_string()));
    feed_past_the_cap(&mut vm);
    let held = vm
        .recording_terminal_state
        .borrow_mut()
        .record_snapshot(AhrSnapshot::new(2_000).with_label("held".to_string()));
    let first_held = vm.first_held_line();
    assert!(
        dropped.line.as_usize() < first_held && held.line.as_usize() >= first_held,
        "moment 0 (line {}) has dropped off and moment 1 (line {}) is held (oldest held: {first_held})",
        dropped.line.as_usize(),
        held.line.as_usize()
    );
    vm
}

fn wide_status_row(vm: &mut SessionViewerViewModel) -> String {
    status_row(&frame_sized(vm, WIDE, TALL_PTY_ROWS + 1))
}

/// The moment-navigation key (`Ctrl+Shift+Up` / `Ctrl+Shift+Down`).
fn moment_key(code: KeyCode) -> SessionViewerMsg {
    SessionViewerMsg::Key(KeyEvent::new(
        code,
        KeyModifiers::SHIFT | KeyModifiers::CONTROL,
    ))
}

/// Whether the dropped-moment notice is up, at both layers: the view model
/// holds it and the rendered status row shows it.
fn notice_shown(vm: &mut SessionViewerViewModel) -> bool {
    let row = wide_status_row(vm);
    let in_row = row.contains(DROPPED_MOMENT_NOTICE);
    assert_eq!(
        vm.moment_notice().is_some(),
        in_row,
        "the view model and the status row agree on the notice: {row:?}"
    );
    in_row
}

/// A jump to a moment whose line has dropped off the top of the scrollback
/// says so on the status row instead of landing silently on the oldest held
/// line
/// (issues/2026-11-03-a-jump-to-a-moment-whose-output-has-dropped-off-lands-silently.org).
#[test]
fn jump_to_a_dropped_moment_says_its_output_is_no_longer_held() {
    let mut vm = wide_view_model_with_a_dropped_and_a_held_moment();
    let _ = vm.update(SessionViewerMsg::Tick);
    vm.show_task_entry_at_snapshot_index(0);
    assert_eq!(
        vm.get_display_structure().terminal_output.first_line.as_usize(),
        vm.first_held_line(),
        "the window starts at the oldest held line"
    );
    assert_eq!(vm.moment_notice(), Some(DROPPED_MOMENT_NOTICE));

    let row = wide_status_row(&mut vm);
    assert!(
        row.contains(DROPPED_MOMENT_NOTICE),
        "the status row names the dropped moment: {row:?}"
    );
}

/// A jump to a moment still held lands on it with no dropped-moment notice.
#[test]
fn jump_to_a_held_moment_shows_no_dropped_notice() {
    let mut vm = wide_view_model_with_a_dropped_and_a_held_moment();
    let _ = vm.update(SessionViewerMsg::Tick);
    vm.show_task_entry_at_snapshot_index(1);
    let line = vm.recording_terminal_state.borrow().snapshot_line_index(1).as_usize();
    let window = vm.get_display_structure().terminal_output;
    assert!(
        window.first_line.as_usize() <= line && line <= window.last_line.as_usize(),
        "the held moment's line {line} is in the window {window:?}"
    );
    assert!(
        !notice_shown(&mut vm),
        "a held moment lands without the notice"
    );
}

/// The notice is transient, like the viewer's exit confirmation: stepping to
/// a held moment replaces it, stepping back to the dropped one raises it
/// again, and the next key or wheel scroll clears it.
#[test]
fn dropped_moment_notice_lasts_until_the_next_key() {
    let mut vm = wide_view_model_with_a_dropped_and_a_held_moment();
    vm.show_task_entry_at_snapshot_index(0);
    assert!(
        notice_shown(&mut vm),
        "the jump to the dropped moment says so"
    );

    let _ = vm.update(moment_key(KeyCode::Down));
    assert!(
        !notice_shown(&mut vm),
        "stepping to the held moment clears the notice"
    );

    let _ = vm.update(moment_key(KeyCode::Up));
    assert!(
        notice_shown(&mut vm),
        "stepping back to the dropped moment raises it again"
    );

    let _ = vm.update(SessionViewerMsg::MouseScrollDown);
    assert!(!notice_shown(&mut vm), "a wheel scroll clears the notice");

    let _ = vm.update(moment_key(KeyCode::Down));
    let _ = vm.update(moment_key(KeyCode::Up));
    assert!(
        notice_shown(&mut vm),
        "the dropped moment raises it once more"
    );

    let _ = vm.update(SessionViewerMsg::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert!(!notice_shown(&mut vm), "the next key clears the notice");
}

/// The live recorder routes keys around `update` (`src/record.rs`): a command
/// after the leader runs through `run_operation`, a key while the instruction
/// overlay is open goes to `handle_instruction_key`, its `Esc` to
/// `cancel_instruction_overlay`, and every other key is written to the agent
/// after `refocus_on_agent_input`. Each is "the next key" and clears the
/// notice; the notice used to stay up for the rest of the session while the
/// user typed to the agent.
#[test]
fn dropped_moment_notice_clears_on_the_live_recorders_keys() {
    let mut vm = wide_view_model_with_a_dropped_and_a_held_moment();
    // The leader's previous-moment command: the latest (held) moment first,
    // then the dropped one.
    let previous_moment = |vm: &mut SessionViewerViewModel| {
        let _ = vm.run_operation(KeyboardOperation::MoveToPreviousSnapshot);
    };
    previous_moment(&mut vm);
    assert!(
        !notice_shown(&mut vm),
        "the held latest moment lands without it"
    );
    previous_moment(&mut vm);
    assert!(
        notice_shown(&mut vm),
        "the leader's jump to the dropped moment says so"
    );

    assert!(vm.handle_instruction_key(&KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)));
    assert!(
        !notice_shown(&mut vm),
        "a key typed into the instruction overlay clears it"
    );

    // The leader's next and previous moment commands while the overlay is open.
    let _ = vm.run_operation(KeyboardOperation::MoveToNextSnapshot);
    assert!(
        !notice_shown(&mut vm),
        "stepping to the held moment clears it"
    );
    previous_moment(&mut vm);
    assert!(
        notice_shown(&mut vm),
        "stepping back to the dropped moment raises it again"
    );

    // Leader `PgUp`: any other viewer command clears it.
    let _ = vm.run_operation(KeyboardOperation::ScrollUpOneScreen);
    assert!(!notice_shown(&mut vm), "another viewer command clears it");

    // `Esc` closes the overlay, and the keys after it are the agent's.
    vm.cancel_instruction_overlay();
    previous_moment(&mut vm);
    previous_moment(&mut vm);
    assert!(
        notice_shown(&mut vm),
        "the dropped moment raises it once more"
    );
    vm.cancel_instruction_overlay();
    assert!(!notice_shown(&mut vm), "Esc closing the overlay clears it");

    previous_moment(&mut vm);
    previous_moment(&mut vm);
    assert!(notice_shown(&mut vm));
    vm.refocus_on_agent_input();
    assert!(
        !notice_shown(&mut vm),
        "a key written to the agent clears it"
    );
}

/// A full-screen agent's frames (captured into the recorder's frame
/// scrollback on the alternate screen) are the session's oldest lines: the
/// viewer reaches them with Home until the main scrollback passes its cap,
/// and then they are the first lines discarded, so Home lands on the oldest
/// held main line and the absolute numbering still counts the frame lines
/// (`specs/ah-agent-record.md` section 7.7).
#[test]
fn full_screen_agent_frames_are_discarded_first_past_the_cap() {
    let mut vm = make_view_model();
    feed(&mut vm, b"\x1b[?1049h");
    for n in 0..3 {
        feed(
            &mut vm,
            format!("\x1b[H\x1b[2Jframe {n} line A\r\nframe {n} line B").as_bytes(),
        );
    }
    feed(&mut vm, b"\x1b[?1049l");
    let frame_lines = vm.recording_terminal_state.borrow().frame_scrollback_line_count();
    assert_eq!(frame_lines, 6, "three frames of two lines were captured");

    let _ = vm.run_operation(KeyboardOperation::MoveToBeginningOfDocument);
    let top = content_rows(&frame(&mut vm));
    assert_eq!(
        top.first().map(String::as_str),
        Some("frame 0 line A"),
        "below the cap, Home shows the agent's first frame"
    );
    let _ = vm.run_operation(KeyboardOperation::MoveToEndOfDocument);

    feed_past_the_cap(&mut vm);
    let live = content_rows(&frame(&mut vm));
    assert_eq!(
        live,
        ["line 28", "line 29", "line 30", MARKER, PROMPT.trim_end()],
        "the pane follows the agent's main screen past the cap"
    );

    let _ = vm.run_operation(KeyboardOperation::MoveToBeginningOfDocument);
    assert_eq!(
        content_rows(&frame(&mut vm)),
        ["line 18", "line 19", "line 20", "line 21", "line 22"],
        "past the cap the frames are gone first: Home shows the oldest held main lines"
    );

    let _ = vm.run_operation(KeyboardOperation::MoveToEndOfDocument);
    let _ = frame(&mut vm);
    assert_eq!(
        vm.recording_terminal_state.borrow().total_output_lines(),
        frame_lines + 32,
        "the numbering counts the discarded frame lines, the 30 numbered lines, the \
         marker and the prompt"
    );
}

/// A full reset (`ESC c`) from the agent clears the pane but not the output
/// recorded before it: Home still reaches the first line, the moment taken
/// before the reset still shows its own line, and the absolute numbering keeps counting
/// the lines before the reset, the screen rows at it included
/// (`specs/ah-agent-record.md` section 7.7). Fails if the reset empties the
/// viewer's scrollback and restarts its numbering.
#[test]
fn full_reset_keeps_the_output_before_it_scrollable() {
    let mut vm = make_view_model();
    feed(&mut vm, b"before 1\r\nbefore 2\r\nbefore 3\r\nbefore 4");
    let moment = vm
        .recording_terminal_state
        .borrow_mut()
        .record_snapshot(AhrSnapshot::new(1_000).with_label("before-reset".to_string()));
    feed(&mut vm, b"\x1bcafter\r\n$ ");

    let live = content_rows(&frame(&mut vm));
    assert_eq!(
        live[..2],
        ["after", "$"],
        "the pane shows the agent's screen after the reset"
    );
    assert_eq!(
        vm.recording_terminal_state.borrow().total_output_lines(),
        usize::from(PTY_ROWS) * 2,
        "the numbering counts the five screen rows before the reset and the five after it"
    );

    let _ = vm.run_operation(KeyboardOperation::MoveToBeginningOfDocument);
    assert_eq!(
        content_rows(&frame(&mut vm))[..4],
        ["before 1", "before 2", "before 3", "before 4"],
        "Home reaches the output from before the reset"
    );
    assert_eq!(
        vm.recording_terminal_state
            .borrow()
            .line_content_by_line_index(moment.line)
            .as_deref()
            .map(str::trim_end),
        Some("before 4"),
        "the moment taken before the reset keeps its line"
    );
}
