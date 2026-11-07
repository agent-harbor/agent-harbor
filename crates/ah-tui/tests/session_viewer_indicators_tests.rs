// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics M3 — SessionViewer status-bar indicators and the
//! recorded-changes management modal.
//!
//! Layers exercised (per `docs/contributors/Designing-Automated-Tests.md`):
//! - **ViewModel unit** (`test_status_bar_viewmodel_indicators`,
//!   `test_changes_modal_viewmodel_selection_and_pins`): pure derivations in
//!   `crates/ah-tui/src/view_model/`.
//! - **E2E (rendered)** (`e2e_session_viewer_shows_halts_prevented`,
//!   `e2e_session_viewer_shows_no_scroll_position`,
//!   `e2e_session_viewer_without_snapshots_offers_no_recorded_changes`,
//!   `e2e_changes_modal_reclaims_disk`): render through the real view with a
//!   `TestBackend` and drive the modal reclaim seam; only the network boundary
//!   (the REST reclaim response) is mocked.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::{AhrSnapshot, TerminalState};
use ah_rest_api_contract::types::{
    ReclaimSessionFsSnapshotsResponse, SessionFsSnapshot, SessionFsSnapshotRef,
    SessionSnapshotFootprint,
};
use ah_tui::theme::Theme;
use ah_tui::view::HitTestRegistry;
use ah_tui::view::session_viewer::render_session_viewer;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::changes_modal::ChangesModalViewModel;
use ah_tui::view_model::session_indicators::{FsSnapshotMode, SessionIndicatorsViewModel};
use ah_tui::view_model::session_viewer_model::{
    SessionViewerMode, SessionViewerMouseAction, SessionViewerViewModel,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const MIB: u64 = 1024 * 1024;

fn make_view_model(width: u16, height: u16) -> SessionViewerViewModel {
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

/// Feed `count` lines of terminal output so the content becomes scrollable.
fn feed_lines(vm: &mut SessionViewerViewModel, count: usize) {
    {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        for i in 0..count {
            ts.process_data(format!("output line {i}\n").as_bytes());
        }
    }
    // Record a couple of snapshots so the recorder reflects "changes".
    for i in 0..3 {
        let mut ts = vm.recording_terminal_state.borrow_mut();
        let snap = AhrSnapshot::new(1_000 + i).with_label(format!("snap {i}"));
        ts.record_snapshot(snap);
    }
}

fn render_to_buffer(vm: &mut SessionViewerViewModel, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|f| render_session_viewer(f, vm, &mut hits, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

/// Concatenate a buffer row into a `String`, preserving unicode symbols.
fn row_text(buffer: &Buffer, y: u16) -> String {
    let width = buffer.area().width;
    let mut s = String::new();
    for x in 0..width {
        s.push_str(buffer[(x, y)].symbol());
    }
    s
}

fn full_text(buffer: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buffer.area().height {
        out.push_str(row_text(buffer, y).trim_end());
        out.push('\n');
    }
    out
}

fn fs_snapshot(
    id: &str,
    nominal_mib: u64,
    reclaimable_mib: Option<u64>,
    reportability: &str,
    pinned: bool,
) -> SessionFsSnapshot {
    SessionFsSnapshot {
        id: id.to_string(),
        ts: 0.0,
        label: id.to_string(),
        provider: "zfs".to_string(),
        snapshot: SessionFsSnapshotRef {
            id: id.to_string(),
            content_id: format!("ah1s:{id}"),
            mount: None,
            size_bytes: nominal_mib * MIB,
            created_at: chrono::Utc::now(),
        },
        nominal_bytes: nominal_mib * MIB,
        reclaimable_bytes: reclaimable_mib.map(|m| m * MIB),
        reportability: reportability.to_string(),
        pinned,
        pinned_reason: pinned.then(|| "activeSnapshot".to_string()),
        branchable: true,
        used_in_branches: vec![],
        description: None,
        kind: None,
        moment_id: None,
        event_index: None,
        event_timestamp: None,
    }
}

// ---------------------------------------------------------------------------
// ViewModel unit tests (lowest layer)
// ---------------------------------------------------------------------------

#[test]
fn test_status_bar_viewmodel_indicators() {
    let on = SessionIndicatorsViewModel::derive(3, 5, 412 * MIB, FsSnapshotMode::Enabled);
    assert_eq!(on.halts_prevented, 3);
    assert_eq!(on.changes_recorded, 5);
    assert_eq!(on.disk_mb(), 412);
    assert_eq!(on.halts_label(), "\u{26E8} 3 halts prevented");
    assert_eq!(
        on.changes_label(),
        "\u{25F3} 5 changes recorded \u{00B7} 412 MB"
    );
    assert!(
        on.shows_changes(),
        "snapshots on: the changes segment shows"
    );
    // SVSB-AREQ1: the segment follows the snapshot mode, not the count.
    let off = SessionIndicatorsViewModel::derive(3, 0, 0, FsSnapshotMode::Disabled);
    assert!(!off.shows_changes(), "snapshots off: no changes segment");
    let on_at_zero = SessionIndicatorsViewModel::derive(3, 0, 0, FsSnapshotMode::Enabled);
    assert!(
        on_at_zero.shows_changes(),
        "snapshots on at 0 changes: shown"
    );

    // Derived from real model state.
    let mut vm = make_view_model(80, 24);
    vm.set_halts_prevented(7);
    vm.set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 4,
        total_nominal_bytes: 128 * MIB,
        total_reclaimable_bytes: 64 * MIB,
        reclaimable_reportable: true,
    });
    feed_lines(&mut vm, 200);
    let _ = vm.update(ah_tui::view_model::session_viewer_model::SessionViewerMsg::Tick);
    let ind = vm.status_bar_indicators();
    assert_eq!(ind.halts_prevented, 7);
    assert_eq!(ind.changes_recorded, 4);
    assert_eq!(ind.disk_mb(), 128);
    assert!(
        ind.shows_changes(),
        "a session's mode defaults to taking snapshots"
    );
    vm.set_fs_snapshot_mode(FsSnapshotMode::Disabled);
    assert!(!vm.status_bar_indicators().shows_changes());
}

#[test]
fn test_changes_modal_viewmodel_selection_and_pins() {
    let snaps = vec![
        fs_snapshot("baseline", 88, Some(40), "reclaimable", false),
        fs_snapshot("after-build", 156, Some(156), "reclaimable", false),
        fs_snapshot("pre-test", 72, Some(72), "reclaimable", false),
        fs_snapshot("current", 96, Some(96), "reclaimable", true), // active — pinned
        fs_snapshot("branch-point", 0, None, "reclaimable", true), // pinned
    ];
    let footprint = SessionSnapshotFootprint {
        snapshot_count: 5,
        total_nominal_bytes: (88 + 156 + 72 + 96) * MIB,
        total_reclaimable_bytes: (40 + 156 + 72) * MIB,
        reclaimable_reportable: true,
    };
    let mut modal = ChangesModalViewModel::from_snapshots(&snaps, footprint);

    // Pinned rows are non-selectable.
    assert!(!modal.rows[3].selectable());
    assert!(!modal.rows[4].selectable());
    assert!(
        !modal.toggle(3),
        "cannot select the active (pinned) snapshot"
    );
    assert!(!modal.toggle(4), "cannot select a pinned branch point");
    assert_eq!(modal.selected_count(), 0);

    // Multi-select of non-pinned rows.
    assert!(modal.toggle(1));
    assert!(modal.toggle(2));
    assert_eq!(modal.selected_count(), 2);
    assert_eq!(
        modal.selected_ids(),
        vec!["after-build".to_string(), "pre-test".to_string()]
    );

    // Byte accounting.
    assert_eq!(modal.total_bytes(), (88 + 156 + 72 + 96) * MIB);
    // Reclaimable total is over non-pinned rows only.
    assert_eq!(modal.total_reclaimable_bytes(), (40 + 156 + 72) * MIB);
    assert_eq!(modal.selected_reclaimable_bytes(), (156 + 72) * MIB);
}

// ---------------------------------------------------------------------------
// E2E (rendered) tests
// ---------------------------------------------------------------------------

#[test]
fn e2e_session_viewer_shows_halts_prevented() {
    let mut vm = make_view_model(120, 24);
    vm.set_halts_prevented(3);
    vm.set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 5,
        total_nominal_bytes: 412 * MIB,
        total_reclaimable_bytes: 268 * MIB,
        reclaimable_reportable: true,
    });
    feed_lines(&mut vm, 5);

    let buffer = render_to_buffer(&mut vm, 120, 24);
    let text = full_text(&buffer);

    assert!(
        text.contains("3 halts prevented"),
        "status bar must show the halts-prevented indicator; got:\n{text}"
    );
    assert!(
        text.contains("5 changes recorded"),
        "status bar must show the changes-recorded indicator; got:\n{text}"
    );
    assert!(
        text.contains("412 MB"),
        "status bar must show the disk footprint; got:\n{text}"
    );
    assert!(
        !text.contains("Snapshots:"),
        "the raw snapshot count must be replaced; got:\n{text}"
    );
}

#[test]
fn e2e_session_viewer_shows_no_scroll_position() {
    // SVSB-AREQ2: the row shows no scroll position (formerly `42/61 ↕`), so
    // content that overflows the viewport renders the same row as content
    // that fits.
    let width = 120u16;
    let height = 24u16;
    let status_y = height - 1;
    let seeded = || {
        let mut vm = make_view_model(width, height);
        vm.set_halts_prevented(3);
        vm.set_snapshot_footprint(SessionSnapshotFootprint {
            snapshot_count: 5,
            total_nominal_bytes: 10 * MIB,
            total_reclaimable_bytes: 0,
            reclaimable_reportable: false,
        });
        vm
    };

    let mut fits = seeded();
    {
        let mut ts = fits.recording_terminal_state.borrow_mut();
        ts.process_data(b"only one line\n");
    }
    let fits_row = row_text(&render_to_buffer(&mut fits, width, height), status_y);

    let mut scrolled = seeded();
    feed_lines(&mut scrolled, 200);
    let _ = scrolled.update(ah_tui::view_model::session_viewer_model::SessionViewerMsg::Tick);
    let scrolled_row = row_text(&render_to_buffer(&mut scrolled, width, height), status_y);

    assert!(
        fits_row.contains("halts prevented"),
        "the row is drawn: {fits_row:?}"
    );
    assert!(
        !scrolled_row.contains('\u{2195}') && !scrolled_row.contains("/200"),
        "no scroll position in the row: {scrolled_row:?}"
    );
    assert_eq!(
        fits_row, scrolled_row,
        "scrolling changes nothing in the row"
    );
}

/// SVSB-AREQ1: a session run with `--fs-snapshots disable` shows no changes
/// segment, and `keys:show-recorded-changes` does not open the
/// recorded-changes modal.
#[test]
fn e2e_session_viewer_without_snapshots_offers_no_recorded_changes() {
    let mut vm = make_view_model(120, 24);
    vm.set_halts_prevented(3);
    vm.set_fs_snapshot_mode(FsSnapshotMode::Disabled);
    feed_lines(&mut vm, 5);
    let row = row_text(&render_to_buffer(&mut vm, 120, 24), 23);
    assert!(row.contains("3 halts prevented"), "{row:?}");
    assert!(
        !row.contains("changes recorded") && !row.contains('\u{25F3}'),
        "no changes segment without snapshots: {row:?}"
    );

    let _ = vm.update(
        ah_tui::view_model::session_viewer_model::SessionViewerMsg::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        )),
    );
    assert!(
        !vm.changes_modal_open(),
        "the recorded-changes command is not offered without snapshots"
    );
    let _ = vm.run_operation(ah_tui::settings::KeyboardOperation::ShowRecordedChanges);
    assert!(
        !vm.changes_modal_open(),
        "not by its operation either (the palette and leader path)"
    );

    // The same session with snapshots on shows the segment at 0 changes and
    // opens the modal.
    vm.set_fs_snapshot_mode(FsSnapshotMode::Enabled);
    let row = row_text(&render_to_buffer(&mut vm, 120, 24), 23);
    assert!(row.contains("changes recorded"), "{row:?}");
    let _ = vm.run_operation(ah_tui::settings::KeyboardOperation::ShowRecordedChanges);
    assert!(vm.changes_modal_open());
}

#[test]
fn e2e_changes_modal_reclaims_disk() {
    let mut vm = make_view_model(120, 30);
    let snaps = vec![
        fs_snapshot("baseline", 88, Some(40), "reclaimable", false),
        fs_snapshot("after-build", 156, Some(156), "reclaimable", false),
        fs_snapshot("pre-test", 72, Some(72), "reclaimable", false),
        fs_snapshot("current", 96, Some(96), "reclaimable", true), // pinned/active
    ];
    let footprint = SessionSnapshotFootprint {
        snapshot_count: 4,
        total_nominal_bytes: (88 + 156 + 72 + 96) * MIB,
        total_reclaimable_bytes: (40 + 156 + 72) * MIB,
        reclaimable_reportable: true,
    };
    vm.set_snapshot_footprint(footprint.clone());
    vm.set_fs_snapshots(snaps.clone());

    // Ctrl+Shift+S opens the modal.
    let msgs = vm.update(
        ah_tui::view_model::session_viewer_model::SessionViewerMsg::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        )),
    );
    assert!(msgs.is_empty());
    assert!(vm.changes_modal_open(), "Ctrl+Shift+S opens the modal");

    // Select the two non-pinned rows to delete; attempt to select the pinned one.
    {
        let modal = vm.changes_modal.as_mut().unwrap();
        assert!(modal.toggle(1)); // after-build
        assert!(modal.toggle(2)); // pre-test
        assert!(!modal.toggle(3), "pinned/active row is not selectable");
        assert_eq!(
            modal.selected_ids(),
            vec!["after-build".to_string(), "pre-test".to_string()]
        );
    }

    // Mock the network boundary: the server deletes the non-pinned selection and
    // recomputes the footprint (pinned "current" is skipped).
    let remaining = (88 + 96) * MIB; // baseline + current survive
    let response = ReclaimSessionFsSnapshotsResponse {
        deleted: vec!["after-build".to_string(), "pre-test".to_string()],
        rejected: vec![],
        footprint: SessionSnapshotFootprint {
            snapshot_count: 2,
            total_nominal_bytes: remaining,
            total_reclaimable_bytes: 40 * MIB,
            reclaimable_reportable: true,
        },
    };
    vm.apply_reclaim_response(&response);

    // The modal dropped the deleted rows, kept the pinned one.
    let modal = vm.changes_modal.as_ref().unwrap();
    let ids: Vec<&str> = modal.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["baseline", "current"]);
    assert!(modal.rows.iter().any(|r| r.id == "current" && r.pinned));

    // The footprint indicator updates live.
    let ind = vm.status_bar_indicators();
    assert_eq!(ind.changes_recorded, 2);
    assert_eq!(ind.disk_mb(), remaining / MIB);
    assert_eq!(
        ind.changes_label(),
        "\u{25F3} 2 changes recorded \u{00B7} 184 MB"
    );
}
