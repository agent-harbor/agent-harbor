// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot (ratatui `TestBackend`) for the SessionViewer status bar
//! (Session-Analytics M3). Verifies that the status bar renders the
//! halts-prevented and changes-recorded indicators, and that a docked scroll
//! indicator appears on the opposite edge only when the content is scrollable —
//! without shifting the health indicators.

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
    GutterConfig, SessionViewerMode, SessionViewerMouseAction, SessionViewerMsg,
    SessionViewerViewModel,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

const MIB: u64 = 1024 * 1024;
const WIDTH: u16 = 100;
const HEIGHT: u16 = 12;

fn make_view_model() -> SessionViewerViewModel {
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
    let terminal_state = TerminalState::new_with_scrollback(HEIGHT, WIDTH, 10_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        GutterConfig::default(),
        WIDTH,
        HEIGHT,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

fn render(vm: &mut SessionViewerViewModel) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|f| render_session_viewer(f, vm, &mut hits, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

fn status_row(buffer: &Buffer) -> String {
    let y = HEIGHT - 1;
    let mut s = String::new();
    for x in 0..WIDTH {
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

/// Status bar with scrollable content: docked scroll indicator on the right,
/// health indicators unchanged.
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
