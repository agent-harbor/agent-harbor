// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot (ratatui `TestBackend`) for the SessionViewer status bar
//! (Session-Analytics M3). Verifies that the status bar renders the
//! halts-prevented and changes-recorded indicators, and that scrollable
//! content adds no scroll position to the row
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ2).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::{AhrSnapshot, TerminalState};
use ah_rest_api_contract::types::SessionSnapshotFootprint;
use ah_tui::theme::Theme;
use ah_tui::view::HitTestRegistry;
use ah_tui::view::session_viewer::render_session_viewer;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    LiveStatusRow, SessionViewerMode, SessionViewerMouseAction, SessionViewerMsg,
    SessionViewerViewModel,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

const MIB: u64 = 1024 * 1024;
const WIDTH: u16 = 100;
const HEIGHT: u16 = 12;

fn make_view_model() -> SessionViewerViewModel {
    make_view_model_sized(WIDTH, HEIGHT)
}

fn make_view_model_sized(width: u16, height: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let settings = ah_tui::settings::Settings::from_config()
        .unwrap_or_else(|_| ah_tui::settings::Settings::default());
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings,
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "test",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height, width, 10_000);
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

fn render(vm: &mut SessionViewerViewModel) -> Buffer {
    render_sized(vm, WIDTH, HEIGHT)
}

fn render_sized(vm: &mut SessionViewerViewModel, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|f| render_session_viewer(f, vm, &mut hits, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

fn status_row(buffer: &Buffer) -> String {
    let y = buffer.area().height - 1;
    let mut s = String::new();
    for x in 0..buffer.area().width {
        s.push_str(buffer[(x, y)].symbol());
    }
    s.trim_end().to_string()
}

fn seed_footprint(vm: &mut SessionViewerViewModel) {
    vm.set_halts_prevented(3);
    vm.set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 5,
        total_nominal_bytes: 412 * MIB,
        total_reclaimable_bytes: 268 * MIB,
        reclaimable_reportable: true,
    });
}

/// Status bar with content that fits: no scroll indicator.
#[test]
fn snapshot_session_viewer_status_bar_no_scroll() {
    let mut vm = make_view_model();
    seed_footprint(&mut vm);
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        ts.process_data(b"a single line of output\n");
    }
    let buffer = render(&mut vm);
    insta::assert_snapshot!("status_bar_no_scroll", status_row(&buffer));
}

/// Status bar with scrollable content: the same row as without, no scroll
/// position (SVSB-AREQ2).
#[test]
fn snapshot_session_viewer_status_bar_scrollable() {
    let mut vm = make_view_model();
    seed_footprint(&mut vm);
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        for i in 0..80 {
            ts.process_data(format!("output line {i}\n").as_bytes());
        }
        let snap = AhrSnapshot::new(1_000).with_label("snap".to_string());
        ts.record_snapshot(snap);
    }
    let _ = vm.update(SessionViewerMsg::Tick);
    let buffer = render(&mut vm);
    insta::assert_snapshot!("status_bar_scrollable", status_row(&buffer));
}

/// The terminal width the narrow-terminal issue was observed at.
const NARROW_WIDTH: u16 = 60;
const NARROW_HEIGHT: u16 = 24;

/// Give `vm` the live recorder's native status row as
/// `SwitchableSession::for_live_recording` sets it up: the leader caption in
/// its three forms (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ5) and no
/// switch affordance (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ4), even
/// though the session has a native view to switch from.
fn set_live_recorder_row(vm: &mut SessionViewerViewModel) {
    let keymap = ah_tui::settings::Settings::default().keymap();
    vm.show_switch_affordance = true;
    vm.switch_affordance_label = ah_tui::switchable::switch_label_to_activity(Some("F4"));
    vm.switch_affordance_short = ah_tui::switchable::switch_label_to_activity_short();
    vm.live_status = Some(LiveStatusRow {
        leader_caption: ah_tui::live_keys::leader_caption(
            &keymap,
            ah_tui::live_keys::LeaderForm::Plain,
        ),
        leader_caption_short: ah_tui::live_keys::leader_caption_short(
            &keymap,
            ah_tui::live_keys::LeaderForm::Plain,
        ),
        leader_key: ah_tui::live_keys::leader_caption_key(
            &keymap,
            ah_tui::live_keys::LeaderForm::Plain,
        ),
        ..LiveStatusRow::default()
    });
}

/// A live recording at 60 columns with the live recorder's status row and
/// scrollable output: the configuration in which the status row used to read
/// `... 0 changes recor F10 Close session`.
fn narrow_live_recording() -> Buffer {
    let mut vm = make_view_model_sized(NARROW_WIDTH, NARROW_HEIGHT);
    seed_footprint(&mut vm);
    set_live_recorder_row(&mut vm);
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        for i in 0..80 {
            ts.process_data(format!("output line {i}\n").as_bytes());
        }
    }
    let _ = vm.update(SessionViewerMsg::Tick);
    render_sized(&mut vm, NARROW_WIDTH, NARROW_HEIGHT)
}

/// At 60 columns the row keeps the leader caption at its right edge in its
/// short form (LRK-AREQ5), shows no switch affordance (SVSB-AREQ4), and
/// switches the health group to its compact labels instead of cutting a word
/// (`specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow").
#[test]
fn session_viewer_status_bar_at_60_columns_degrades_by_whole_segments() {
    let row = status_row(&narrow_live_recording());
    let words = row.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(
        words, "\u{26E8} 3 \u{2022} \u{25F3} 5 \u{00B7} 412 MB Ctrl+6 AH commands",
        "compact health labels and the short caption, no switch affordance"
    );
    assert!(
        row.ends_with("Ctrl+6 AH commands"),
        "the leader caption stays docked at the right edge: {row:?}"
    );
}

/// Golden snapshot of the 60-column row (compact labels and the live
/// recorder's short caption).
#[test]
fn snapshot_session_viewer_status_bar_narrow_live_recorder() {
    insta::assert_snapshot!(
        "status_bar_60_cols_live_recorder",
        status_row(&narrow_live_recording())
    );
}

/// The status row of a session whose first ESC armed the exit confirmation,
/// rendered at `width` columns (words only, runs of spaces collapsed).
fn exit_confirmation_row(width: u16) -> String {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut vm = make_view_model_sized(width, NARROW_HEIGHT);
    seed_footprint(&mut vm);
    let _ = vm.update(SessionViewerMsg::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert!(
        vm.exit_confirmation_armed,
        "the first ESC arms the exit confirmation"
    );
    let row = status_row(&render_sized(&mut vm, width, NARROW_HEIGHT));
    row.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The exit-confirmation prompt replaces the bar with the health group and the
/// "Press Esc again to quit" prompt. On a narrow row the health group gives up
/// whole segments so the prompt stays whole
/// (`specs/Session-Viewer-Status-Bar.md` § Overlays that replace the row).
#[test]
fn session_viewer_exit_confirmation_keeps_its_prompt_whole_on_a_narrow_row() {
    let cases: &[(u16, &str)] = &[
        (
            100,
            "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} 412 MB \
             \u{2022} Press Esc again to quit",
        ),
        (
            60,
            "\u{26E8} 3 \u{2022} \u{25F3} 5 \u{00B7} 412 MB \u{2022} Press Esc again to quit",
        ),
        (
            40,
            "\u{26E8} 3 \u{2022} \u{25F3} 5 \u{2022} Press Esc again to quit",
        ),
        (34, "\u{26E8} 3 \u{2022} Press Esc again to quit"),
        (28, "Press Esc again to quit"),
        (24, "Press Esc again to quit"),
    ];
    for &(width, expected) in cases {
        assert_eq!(exit_confirmation_row(width), expected, "width {width}");
    }
}
