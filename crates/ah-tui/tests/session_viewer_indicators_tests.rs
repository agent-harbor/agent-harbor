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
//!   `e2e_session_viewer_scroll_indicator_docked`,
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
use ah_tui::view_model::session_indicators::{DockEdge, SessionIndicatorsViewModel};
use ah_tui::view_model::session_viewer_model::{
    GutterConfig, SessionViewerMode, SessionViewerMouseAction, SessionViewerViewModel,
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
        GutterConfig::default(),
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

/// Column (0-based) of the first occurrence of `needle` in row `y`, if present.
fn col_of(buffer: &Buffer, y: u16, needle: &str) -> Option<usize> {
    row_text(buffer, y).find(needle).map(|byte_idx| {
        // Translate byte index to a column count (char index).
        row_text(buffer, y)[..byte_idx].chars().count()
    })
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
    // Content fits: no scroll indicator.
    let fits = SessionIndicatorsViewModel::derive(3, 5, 412 * MIB, 10, 10, 24);
    assert_eq!(fits.halts_prevented, 3);
    assert_eq!(fits.changes_recorded, 5);
    assert_eq!(fits.disk_mb(), 412);
    assert_eq!(fits.halts_label(), "\u{26E8} 3 halts prevented");
    assert_eq!(
        fits.changes_label(),
        "\u{25F3} 5 changes recorded \u{00B7} 412 MB"
    );
    assert_eq!(fits.health_dock, DockEdge::Left);
    assert!(
        fits.scroll.is_none(),
        "scroll indicator hidden when content fits"
    );

    // Content exceeds the viewport: scroll indicator present, docked opposite.
    let scrollable = SessionIndicatorsViewModel::derive(3, 5, 412 * MIB, 42, 61, 24);
    let scroll = scrollable.scroll.expect("scroll indicator present when scrollable");
    assert_eq!(scroll.current, 42);
    assert_eq!(scroll.total, 61);
    assert_eq!(scroll.dock, DockEdge::Right);
    assert_eq!(scroll.dock, scrollable.health_dock.opposite());
    assert_eq!(scroll.label(), "42/61 \u{2195}");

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
        ind.scroll.is_some(),
        "200 lines of content in a 23-row viewport must be scrollable"
    );
    assert_eq!(ind.scroll.unwrap().dock, DockEdge::Right);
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
fn e2e_session_viewer_scroll_indicator_docked() {
    let width = 120u16;
    let height = 24u16;

    // Case 1: content fits — no scroll indicator.
    let mut fits = make_view_model(width, height);
    fits.set_halts_prevented(3);
    fits.set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 2,
        total_nominal_bytes: 10 * MIB,
        total_reclaimable_bytes: 0,
        reclaimable_reportable: false,
    });
    {
        let mut ts = fits.recording_terminal_state.borrow_mut();
        ts.process_data(b"only one line\n");
    }
    let buffer_fits = render_to_buffer(&mut fits, width, height);
    let status_y = height - 1;
    let halts_col_fits = col_of(&buffer_fits, status_y, "halts prevented")
        .expect("halts indicator present when content fits");
    assert!(
        col_of(&buffer_fits, status_y, "\u{2195}").is_none(),
        "no scroll indicator when the content fits:\n{}",
        row_text(&buffer_fits, status_y)
    );

    // Case 2: content overflows — scroll indicator appears, docked to the right,
    // without shifting the halts indicator.
    let mut scrolled = make_view_model(width, height);
    scrolled.set_halts_prevented(3);
    scrolled.set_snapshot_footprint(SessionSnapshotFootprint {
        snapshot_count: 2,
        total_nominal_bytes: 10 * MIB,
        total_reclaimable_bytes: 0,
        reclaimable_reportable: false,
    });
    feed_lines(&mut scrolled, 200);
    let _ = scrolled.update(ah_tui::view_model::session_viewer_model::SessionViewerMsg::Tick);
    let buffer_scroll = render_to_buffer(&mut scrolled, width, height);
    let halts_col_scroll = col_of(&buffer_scroll, status_y, "halts prevented")
        .expect("halts indicator present when scrollable");
    let scroll_col = col_of(&buffer_scroll, status_y, "\u{2195}")
        .expect("scroll indicator present when content overflows");

    assert_eq!(
        halts_col_fits, halts_col_scroll,
        "the halts indicator must not shift when the scroll indicator appears"
    );
    // The scroll indicator is docked to the right, well past the health group.
    assert!(
        scroll_col > halts_col_scroll,
        "scroll indicator is docked to the opposite (right) edge"
    );
    assert!(
        scroll_col as u16 > width / 2,
        "scroll indicator sits in the right half of the bar (col {scroll_col} of {width})"
    );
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
