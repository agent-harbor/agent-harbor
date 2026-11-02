// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The native session viewer's terminal area and its moments, rendered
//! through the real view with a `TestBackend` (`specs/ah-agent-record.md` §6).
//!
//! * `live_viewer_draws_the_agent_terminal_edge_to_edge`: the agent's
//!   terminal gets the viewer's whole width, and nothing is drawn beside it,
//!   not even at a recorded snapshot: the snapshot-indicator gutter is
//!   retired
//!   (`issues/2026-10-31-the-session-viewer-reserves-a-gutter-column-for-retired-snapshot-indicators.org`).
//! * `navigating_to_an_earlier_moment_restores_the_agents_screen`: §6.0.1
//!   requires the viewer to show the agent's screen as it was at a moment the
//!   user navigates to. That is not built, so the case is a **known
//!   failure**: [`known_failure`] runs the spec's assertions, requires them
//!   to fail, and requires today's failure to be the one
//!   [`RESTORE_ISSUE`] records, so the reproduction cannot rot unnoticed.
//!   When the restore lands and the spec's assertions pass, the case fails
//!   as an unexpected pass: drop its `known_failure` wrapper and it is the
//!   regression test.
//!
//! @tag tui
//! @spec specs/ah-agent-record.md#6-sessionviewer-ui

mod common;

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use ah_recorder::{AhrSnapshot, TerminalState};
use ah_tui::theme::Theme;
use ah_tui::view::HitTestRegistry;
use ah_tui::view::session_viewer::render_session_viewer;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    SessionViewerMode, SessionViewerMouseAction, SessionViewerMsg, SessionViewerViewModel,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

/// The follow-up issue the known failure reproduces.
const RESTORE_ISSUE: &str =
    "issues/2026-11-02-navigating-to-an-earlier-moment-does-not-restore-the-agents-screen.org";

/// `keys:move-to-previous-snapshot` (default Ctrl+Shift+Up): in the live
/// viewer it opens the instruction entry at the latest moment.
static PREVIOUS_MOMENT_KEY: LazyLock<KeyEvent> = LazyLock::new(|| KeyEvent {
    code: KeyCode::Up,
    modifiers: KeyModifiers::SHIFT | KeyModifiers::CONTROL,
    kind: KeyEventKind::Press,
    state: KeyEventState::empty(),
});

/// A live viewer of `width` x `height`, over an agent terminal of the size
/// the recorder gives the agent's PTY: the viewer's width, and its height
/// but the status bar's row.
fn live_view_model(width: u16, height: u16) -> SessionViewerViewModel {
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
        "test",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height - 1, width, 10_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

fn feed(vm: &mut SessionViewerViewModel, bytes: &[u8]) {
    vm.recording_terminal_state.borrow_mut().process_data(bytes);
    let _ = vm.update(SessionViewerMsg::Tick);
}

fn record_moment(vm: &mut SessionViewerViewModel, ts_ns: u64, label: &str) {
    vm.recording_terminal_state
        .borrow_mut()
        .record_snapshot(AhrSnapshot::new(ts_ns).with_label(label.to_string()));
}

fn render(vm: &mut SessionViewerViewModel, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|frame| render_session_viewer(frame, vm, &mut hits, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

/// The rows of `buffer`, each with its trailing blanks removed.
fn rows(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area().height)
        .map(|y| {
            (0..buffer.area().width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// The agent's lines start at the viewer's first column, a line as wide as
/// the viewer is drawn whole, and no snapshot marker is drawn, including
/// beside the line a snapshot was recorded at.
#[test]
fn live_viewer_draws_the_agent_terminal_edge_to_edge() {
    const WIDTH: u16 = 60;
    const HEIGHT: u16 = 12;
    let (mut log, log_path) =
        common::create_test_log("live_viewer_draws_the_agent_terminal_edge_to_edge");
    let mut vm = live_view_model(WIDTH, HEIGHT);
    let full_width_line = "W".repeat(WIDTH as usize);

    feed(&mut vm, b"AGENT-LINE before the moment\r\n");
    record_moment(&mut vm, 1_000, "tool");
    feed(&mut vm, b"AGENT-LINE at the moment\r\n");
    feed(&mut vm, format!("{full_width_line}\r\n").as_bytes());

    let rows = rows(&render(&mut vm, WIDTH, HEIGHT));
    writeln!(
        log,
        "display_cols={}\n{}",
        vm.display_cols(),
        rows.join("\n")
    )
    .unwrap();
    let hint = common::format_log_hint(&log_path, &mut log);

    assert_eq!(
        vm.display_cols(),
        WIDTH,
        "the agent's terminal is as wide as the viewer; {hint}"
    );
    for text in ["AGENT-LINE before the moment", "AGENT-LINE at the moment"] {
        assert!(
            rows.iter().any(|row| row.starts_with(text)),
            "{text:?} starts at the first column; {hint}"
        );
    }
    assert!(
        rows.iter().any(|row| row == &full_width_line),
        "a line as wide as the viewer is drawn whole; {hint}"
    );
    assert!(
        rows.iter().all(|row| !row.contains('▶')),
        "no snapshot marker is drawn; {hint}"
    );
}

/// Run the spec's assertions for a case that does not hold yet.
///
/// `violations` are the spec's assertions that fail; `today` checks that
/// the viewer failed the way [`RESTORE_ISSUE`] records (an `Err` when it did
/// not). The case passes while both hold. It fails when the spec's
/// assertions pass (the restore is built: remove this wrapper so the case
/// asserts the spec alone) and when today's failure changed (find out why
/// before touching the test).
fn known_failure(
    log: &mut std::fs::File,
    log_path: &std::path::Path,
    violations: Vec<String>,
    today: Result<(), String>,
) {
    writeln!(
        log,
        "spec violations (expected, {RESTORE_ISSUE}): {violations:#?}"
    )
    .unwrap();
    writeln!(log, "today's failure as recorded: {today:?}").unwrap();
    let hint = common::format_log_hint(log_path, log);
    assert!(
        !violations.is_empty(),
        "UNEXPECTED PASS: navigating to a moment now restores the agent's screen. Remove the \
         known_failure wrapper so this case is the regression test, and close {RESTORE_ISSUE}; \
         {hint}"
    );
    if let Err(changed) = today {
        panic!(
            "the known failure changed: {changed}. The case still violates the spec \
             ({violations:?}), but not the way {RESTORE_ISSUE} records; {hint}"
        );
    }
}

/// A full-screen agent draws a screen, a moment is recorded, and the agent
/// then redraws its whole screen. When the user navigates to that moment
/// (`keys:move-to-previous-snapshot`), §6.0.1 requires the viewer to show
/// the agent's screen as it was at the moment, ready to fork from there:
/// every row of the moment's screen, in order, and nothing the agent drew
/// after it.
///
/// Today the viewer scrolls its line history to the moment's line instead:
/// it shows the later screen, dimmed, under the branch banner.
#[test]
fn navigating_to_an_earlier_moment_restores_the_agents_screen() {
    const WIDTH: u16 = 60;
    const HEIGHT: u16 = 30;
    let (mut log, log_path) =
        common::create_test_log("navigating_to_an_earlier_moment_restores_the_agents_screen");
    let mut vm = live_view_model(WIDTH, HEIGHT);

    // The moment's screen: the agent on the alternate screen, drawn from the
    // top. Its expected contents come from a parser of their own.
    let mut moment_screen = b"\x1b[?1049h\x1b[H\x1b[2J".to_vec();
    for row in 0..5 {
        moment_screen.extend_from_slice(format!("MOMENT-ONE row {row}\r\n").as_bytes());
    }
    let mut parser = vt100::Parser::new(HEIGHT - 1, WIDTH, 0);
    parser.process(&moment_screen);
    let expected: Vec<String> =
        parser.screen().rows(0, WIDTH).map(|row| row.trim_end().to_owned()).collect();

    feed(&mut vm, &moment_screen);
    record_moment(&mut vm, 1_000, "tool");
    let mut later_screen = b"\x1b[H\x1b[2J".to_vec();
    for row in 0..5 {
        later_screen.extend_from_slice(format!("MOMENT-TWO row {row}\r\n").as_bytes());
    }
    feed(&mut vm, &later_screen);

    let _ = vm.update(SessionViewerMsg::Key(*PREVIOUS_MOMENT_KEY));
    let shown = rows(&render(&mut vm, WIDTH, HEIGHT));
    writeln!(
        log,
        "current_snapshot_index={:?}\nexpected moment screen:\n{}\nshown:\n{}",
        vm.current_snapshot_index,
        expected.join("\n"),
        shown.join("\n")
    )
    .unwrap();
    assert_eq!(
        vm.current_snapshot_index,
        Some(0),
        "the key navigates to the moment; {}",
        common::format_log_hint(&log_path, &mut log)
    );

    // The moment's screen down to its last drawn row; the rows under it are
    // blank on the agent's screen, and the instructions box may cover them.
    let drawn = expected.iter().rposition(|row| !row.is_empty()).map_or(0, |last| last + 1);
    let mut violations = Vec::new();
    if shown.len() < drawn || shown[..drawn] != expected[..drawn] {
        violations.push(format!(
            "the viewer does not show the moment's screen (its {drawn} drawn rows) from its \
             top row"
        ));
    }
    if shown.iter().any(|row| row.contains("MOMENT-TWO")) {
        violations.push("the viewer shows what the agent drew after the moment".to_owned());
    }

    let today = if shown.iter().any(|row| row.contains("The agent session will be branched here"))
        && shown.iter().any(|row| row.contains("MOMENT-TWO"))
    {
        Ok(())
    } else {
        Err("the viewer no longer shows the later screen under the branch banner".to_owned())
    };
    known_failure(&mut log, &log_path, violations, today);
}
