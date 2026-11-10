// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M3 — the consolidated view-composition layer.
//!
//! Layers exercised (per `docs/contributors/Designing-Automated-Tests.md`):
//! - **Lowest-layer unit** — the pure `SplitMode` → placement mapping
//!   (`view_placement_for_split_mode`), the status-bar view-switcher state
//!   machine (`ViewSwitcher`), and the backend-selection precedence
//!   (`ah_mux::select_backend`).
//! - **Higher layer** — the real `SwitchableSession` co-owning both primary view
//!   models AND the `ViewCompositor`: hosting an in-viewer `ah-mux-ah` split
//!   pane beside the active UI and restoring layout on close, and hosting a
//!   tool-execution follower pane plus a floating overlay through the **one**
//!   shared compositor code path, rendered to a `TestBackend`.
//!
//! **M5 boundary (disambiguation).** M3 delivers the building blocks + switcher +
//! layered pass and migrates the follower panes. The click-to-open
//! *disambiguation* popup is an **M5** feature that will be built on this exact
//! compositor (it does not exist yet — no click-to-open, no path resolution at
//! M3). `test_follower_and_disambiguation_use_shared_compositor` therefore
//! asserts the *shared-compositor* path that exists today: the follower pane AND
//! a generic floating overlay (the same `FloatingOverlay` building block the M5
//! disambiguation popup will reuse) are hosted by the one compositor. The
//! disambiguation-*specific* assertion is deferred to M5.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_domain_types::SplitMode;
use ah_mux_ah::overlay::FloatingOverlay;
use ah_mux_ah::pane::AhPane;
use ah_mux_core::SplitDirection;
use ah_recorder::TerminalState;
use ah_tui::compositor::{ViewCompositor, ViewRef, ViewSwitcher};
use ah_tui::settings::Settings;
use ah_tui::switchable::{
    ActiveUi, SwitchKeyOutcome, SwitchMouseOutcome, SwitchableSession, TerminalModeSwitch,
};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui_multiplexer::{ViewPlacement, view_placement_for_split_mode};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

// ---------------------------------------------------------------------------
// Helpers (mirrors crates/ah-tui/tests/runtime_ui_switch.rs)
// ---------------------------------------------------------------------------

fn native_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: true,
        mouse_capture: true,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn activity_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn make_native(width: u16, height: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let settings = Settings::default();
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
        "composition-native",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height, width, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::SessionReview,
        Theme::default(),
    )
}

fn make_session(active: ActiveUi) -> SwitchableSession {
    let native = make_native(100, 30);
    let activity = AgentSessionViewModel::new(
        "composition-session",
        Vec::new(),
        20,
        Settings::default(),
        None,
        Theme::default(),
    );
    SwitchableSession::new(
        active,
        native,
        activity,
        native_config(),
        activity_config(),
        Settings::default(),
        Theme::default(),
        true,
    )
}

fn buffer_string(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let area = buffer.area();
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            out.push(buffer.cell((x, y)).unwrap().symbol().chars().next().unwrap_or(' '));
        }
        out.push('\n');
    }
    out
}

/// Build an `ah-mux-ah` pane pre-filled with recognizable content.
fn pane_with_text(id: &str, cols: u16, rows: u16, text: &str) -> AhPane {
    let mut pane = AhPane::new(id.to_string(), cols, rows);
    pane.terminal_state_mut().process_data(text.as_bytes());
    pane
}

/// A [`TerminalModeSwitch`] double that records mode changes instead of touching
/// a real terminal (mirrors `runtime_ui_switch.rs`), so the production key
/// handlers can be driven headlessly.
#[derive(Default)]
struct RecordingSwitch {
    ops: Vec<(&'static str, bool)>,
}

impl TerminalModeSwitch for RecordingSwitch {
    fn set_alternate_screen(&mut self, on: bool) -> std::io::Result<()> {
        self.ops.push(("alt", on));
        Ok(())
    }
    fn set_mouse_capture(&mut self, on: bool) -> std::io::Result<()> {
        self.ops.push(("mouse", on));
        Ok(())
    }
    fn set_bracketed_paste(&mut self, on: bool) -> std::io::Result<()> {
        self.ops.push(("paste", on));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// test_view_composition_uses_ah_mux_building_blocks_not_trait
// ---------------------------------------------------------------------------

/// The session viewer builds its split/overlay directly from `ah-mux-ah`
/// building-block *types* — `AhPane` / `TerminalState` / the layout tree / the
/// render helpers — not by driving the AH-agnostic `Multiplexer` trait.
#[test]
fn test_view_composition_uses_ah_mux_building_blocks_not_trait() {
    let mut comp = ViewCompositor::new();

    // Host a view whose content lives in an ah-mux-ah `AhPane` (which owns an
    // ah-mux-ah `TerminalState`). No `Multiplexer` trait object is constructed
    // or used anywhere in the composition path.
    let pane = pane_with_text("editor", 40, 20, "COMPOSED-FROM-BLOCKS");
    let id = comp.host_view("editor", "editor", pane, SplitMode::Horizontal);

    // The hosted content is a concrete `AhPane` building block (type-checked).
    let hosted: &AhPane = comp.hosted_pane(&id).expect("hosted pane present");
    // …carrying an ah-mux-ah `TerminalState` (vt100 wrapper) with the content.
    let screen = hosted.terminal_state().parser().screen();
    let first_row = screen.row_by_global_index(0);
    assert!(
        first_row.contains("COMPOSED-FROM-BLOCKS"),
        "content lives in the ah-mux-ah TerminalState building block"
    );

    // The layout is computed with the ah-mux-ah layout tree (a split beside the
    // primary), and rendering goes through the ah-mux-ah render helpers.
    let area = Rect::new(0, 0, 80, 24);
    let layout = comp.compute_layout(area);
    assert!(layout.primary.is_some(), "primary keeps a real layout leaf");
    assert_eq!(
        layout.splits.len(),
        1,
        "one split view laid out beside primary"
    );

    let mut buf = ratatui::buffer::Buffer::empty(area);
    comp.render_layer(area, &mut buf, true);
    let rendered: String = (0..area.height)
        .flat_map(|y| (0..area.width).map(move |x| (x, y)))
        .map(|(x, y)| buf.cell((x, y)).unwrap().symbol().chars().next().unwrap_or(' '))
        .collect();
    assert!(
        rendered.contains("COMPOSED-FROM-BLOCKS"),
        "the render helpers drew the pane content into the split"
    );
}

// ---------------------------------------------------------------------------
// test_session_viewer_hosts_ah_mux_split_view
// ---------------------------------------------------------------------------

/// Adding an in-viewer split pane renders an additional view alongside the
/// active UI, and closing it restores the original full-screen layout.
#[test]
fn test_session_viewer_hosts_ah_mux_split_view() {
    let mut session = make_session(ActiveUi::Native);
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();

    // Establish `last_area` and a baseline (no hosted view → primary full).
    session.render(&mut terminal).unwrap();
    let area = Rect::new(0, 0, 100, 30);
    assert_eq!(
        session.compositor().compute_layout(area).primary,
        Some(area),
        "with nothing hosted the primary occupies the whole surface"
    );

    // Host an ah-mux-ah split view beside the active UI.
    let pane = pane_with_text("split", 46, 28, "HOSTED-SPLIT-VIEW");
    let id = session.host_view("split", "split", pane, SplitMode::Horizontal);
    assert_eq!(session.compositor().hosted_len(), 1);
    assert!(session.compositor().has_split());

    // The layout is now a split: primary shrinks, one hosted rect appears.
    let split_layout = session.compositor().compute_layout(area);
    assert!(split_layout.primary.is_some());
    assert_eq!(split_layout.splits.len(), 1);
    let (_, hosted_rect) = &split_layout.splits[0];
    assert!(
        hosted_rect.width > 0 && hosted_rect.x > 0,
        "hosted view sits beside the primary"
    );

    // Rendered, the additional view is visible alongside the active UI.
    session.render(&mut terminal).unwrap();
    assert!(
        buffer_string(&terminal).contains("HOSTED-SPLIT-VIEW"),
        "the hosted split view renders alongside the active UI"
    );

    // Close it → layout restores to the full-screen primary and the content
    // is gone.
    assert!(session.close_hosted_view(&id));
    assert_eq!(session.compositor().hosted_len(), 0);
    assert_eq!(
        session.compositor().compute_layout(area).primary,
        Some(area),
        "closing the split restores the original layout"
    );
    session.render(&mut terminal).unwrap();
    assert!(
        !buffer_string(&terminal).contains("HOSTED-SPLIT-VIEW"),
        "the closed view no longer renders"
    );
}

// ---------------------------------------------------------------------------
// test_file_open_reuses_splitmode_none_full_screen_and_splits
// ---------------------------------------------------------------------------

/// The file-open layout reuses the shared `SplitMode` algorithm: `none` =
/// full-screen window, `horizontal`/`vertical`/`auto` = split — the same
/// `session-launcher` mapping, not a parallel scheme. Verified both at the pure
/// mapping and through the compositor that consumes it.
#[test]
fn test_file_open_reuses_splitmode_none_full_screen_and_splits() {
    // Pure mapping (the shared session-launcher algorithm).
    assert_eq!(
        view_placement_for_split_mode(SplitMode::None),
        ViewPlacement::FullScreen
    );
    assert_eq!(
        view_placement_for_split_mode(SplitMode::Horizontal),
        ViewPlacement::Split(SplitDirection::Horizontal)
    );
    assert_eq!(
        view_placement_for_split_mode(SplitMode::Vertical),
        ViewPlacement::Split(SplitDirection::Vertical)
    );
    assert_eq!(
        view_placement_for_split_mode(SplitMode::Auto),
        ViewPlacement::Split(SplitDirection::Auto)
    );

    let area = Rect::new(0, 0, 80, 24);

    // `none` → full-screen window: the opened file covers the whole surface and
    // the primary is hidden underneath.
    let mut full = ViewCompositor::new();
    full.host_view(
        "a.rs",
        "a.rs",
        AhPane::new("a.rs".to_string(), 80, 24),
        SplitMode::None,
    );
    let full_layout = full.compute_layout(area);
    assert!(
        full_layout.primary.is_none(),
        "none = full-screen hides the primary"
    );
    let (_, fs_rect) = full_layout.full_screen_front.expect("full-screen front");
    assert_eq!(fs_rect, area, "full-screen view takes the whole surface");

    // horizontal → side-by-side split (two rects sharing the width).
    let mut horiz = ViewCompositor::new();
    horiz.host_view(
        "b.rs",
        "b.rs",
        AhPane::new("b.rs".to_string(), 40, 24),
        SplitMode::Horizontal,
    );
    let hz = horiz.compute_layout(area);
    let primary = hz.primary.expect("primary present in split");
    let (_, split_rect) = &hz.splits[0];
    assert_eq!(
        primary.height, area.height,
        "horizontal split keeps full height"
    );
    assert_eq!(split_rect.height, area.height);
    assert!(
        split_rect.x >= primary.x + primary.width - 1,
        "views are side by side"
    );

    // vertical → stacked split (two rects sharing the height).
    let mut vert = ViewCompositor::new();
    vert.host_view(
        "c.rs",
        "c.rs",
        AhPane::new("c.rs".to_string(), 80, 12),
        SplitMode::Vertical,
    );
    let vt = vert.compute_layout(area);
    let vprimary = vt.primary.expect("primary present in split");
    let (_, vsplit) = &vt.splits[0];
    assert_eq!(
        vprimary.width, area.width,
        "vertical split keeps full width"
    );
    assert!(
        vsplit.y >= vprimary.y + vprimary.height - 1,
        "views are stacked"
    );
}

// ---------------------------------------------------------------------------
// test_status_bar_view_switcher_cycles_and_selects_views
// ---------------------------------------------------------------------------

/// The status-bar view switcher shows the current view and cycles/selects among
/// the session's primary views and opened files (including full-screen views),
/// generalizing the M2 Native ⇄ Activity toggle.
#[test]
fn test_status_bar_view_switcher_cycles_and_selects_views() {
    // With no files open it is exactly the Native ⇄ Activity toggle.
    let mut sw = ViewSwitcher::primary(false);
    assert_eq!(sw.len(), 2);
    assert_eq!(sw.current_label(), "Native");
    assert_eq!(sw.current_view(), Some(&ViewRef::PrimaryNative));

    assert_eq!(sw.cycle_next(), Some(&ViewRef::PrimaryActivity));
    assert_eq!(sw.current_label(), "Activity");
    // Cycling wraps back to the first primary view.
    assert_eq!(sw.cycle_next(), Some(&ViewRef::PrimaryNative));

    // As files are opened (a full-screen view here) the switcher grows.
    sw.add_view("src/lib.rs", ViewRef::Hosted("src/lib.rs".to_string()));
    sw.add_view("follower e1", ViewRef::Hosted("follower:e1".to_string()));
    assert_eq!(sw.len(), 4, "primary views + two opened views");

    // Select an opened file by index brings it forward.
    assert!(sw.select(2));
    assert_eq!(sw.current_label(), "src/lib.rs");
    assert_eq!(
        sw.current_view(),
        Some(&ViewRef::Hosted("src/lib.rs".to_string()))
    );

    // Cycling continues across every view, including full-screen files.
    assert_eq!(
        sw.cycle_next(),
        Some(&ViewRef::Hosted("follower:e1".to_string()))
    );
    assert_eq!(
        sw.cycle_next(),
        Some(&ViewRef::PrimaryNative),
        "wraps to the front"
    );

    // The click-opened sub-menu popup lists every view, active one marked.
    let submenu = sw.build_submenu(Rect::new(0, 0, 40, 24));
    assert!(submenu.is_visible());
    assert_eq!(
        submenu.items.len(),
        4,
        "sub-menu lists all primary views and opened files"
    );
    assert_eq!(
        submenu.selected_index(),
        Some(sw.current_index()),
        "the active view is marked in the sub-menu"
    );

    // Closing an opened file drops it and keeps the selection in range.
    assert!(sw.remove_view(&ViewRef::Hosted("src/lib.rs".to_string())));
    assert_eq!(sw.len(), 3);
    assert!(sw.current_index() < sw.len());
}

// ---------------------------------------------------------------------------
// test_follower_and_disambiguation_use_shared_compositor
// ---------------------------------------------------------------------------

/// The tool-execution follower pane AND a generic floating overlay (the same
/// `FloatingOverlay` building block the M5 disambiguation popup will reuse) are
/// hosted by the **one** shared `ah-mux-ah` compositor — a single code path, not
/// bespoke per-feature overlays.
///
/// See the module header: the disambiguation-*specific* assertion is deferred to
/// M5 (which builds click-to-open on this exact compositor). Here we assert the
/// real shared-compositor path that exists today.
#[test]
fn test_follower_and_disambiguation_use_shared_compositor() {
    let mut session = make_session(ActiveUi::Native);
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    session.render(&mut terminal).unwrap();

    // Follower pane (`show-sandbox-execution` / `Ctrl+Shift+T`) hosted on the
    // shared compositor as an ah-mux-ah pane fed the recorded follower TTY.
    let follower_id =
        session.host_follower_pane("exec-42", b"FOLLOWER-TTY-OUTPUT", SplitMode::Vertical);
    assert_eq!(session.compositor().hosted_len(), 1);
    // It is a concrete ah-mux-ah `AhPane` on the shared compositor.
    let follower_pane: &AhPane =
        session.compositor().hosted_pane(&follower_id).expect("follower pane hosted");
    assert!(
        follower_pane
            .terminal_state()
            .parser()
            .screen()
            .row_by_global_index(0)
            .contains("FOLLOWER-TTY-OUTPUT"),
        "follower content lives in the shared compositor's pane"
    );

    // A generic floating overlay (the M5 disambiguation popup reuses this exact
    // building block) pushed onto the SAME compositor's overlay stack.
    let overlay = FloatingOverlay::menu(
        "generic-popup",
        Rect::new(10, 5, 30, 5),
        " Candidates ",
        [
            "candidate/one.rs".to_string(),
            "candidate/two.rs".to_string(),
        ],
        0,
    );
    session.push_overlay(overlay);
    assert!(session.compositor().has_visible_overlay());

    // One render pass composes BOTH through the shared compositor: the follower
    // pane content and the overlay both appear in the same frame.
    session.render(&mut terminal).unwrap();
    let frame = buffer_string(&terminal);
    assert!(
        frame.contains("FOLLOWER-TTY-OUTPUT"),
        "follower pane composed by the shared compositor"
    );
    assert!(
        frame.contains("candidate/one.rs"),
        "overlay composed by the same shared compositor (one code path)"
    );

    // keys:dismiss-overlay drops the overlay via the shared compositor; the
    // follower pane (a separate view) remains hosted.
    assert!(session.dismiss_top_overlay());
    session.render(&mut terminal).unwrap();
    let frame2 = buffer_string(&terminal);
    assert!(!frame2.contains("candidate/one.rs"), "overlay dismissed");
    assert!(
        frame2.contains("FOLLOWER-TTY-OUTPUT"),
        "follower view still hosted"
    );
}

// ---------------------------------------------------------------------------
// test_backend_selection_prefers_external_mux_then_config
// ---------------------------------------------------------------------------

/// Multiplexer backend selection prefers an already-active external mux, else
/// the configured `terminal-multiplexer` value, else the built-in `ah`.
#[test]
fn test_backend_selection_prefers_external_mux_then_config() {
    // 1. An already-active external mux wins over config.
    assert_eq!(ah_mux::select_backend(Some("tmux"), Some("ah")), "tmux");
    assert_eq!(
        ah_mux::select_backend(Some("zellij"), Some("kitty")),
        "zellij"
    );

    // 2. With no external mux, the config value decides.
    assert_eq!(ah_mux::select_backend(None, Some("kitty")), "kitty");

    // 3. With neither, the built-in `ah` multiplexer.
    assert_eq!(ah_mux::select_backend(None, None), "ah");
    assert_eq!(ah_mux::select_backend(None, Some("   ")), "ah");
    // A blank external signal is ignored and falls through to config.
    assert_eq!(ah_mux::select_backend(Some(""), Some("kitty")), "kitty");
}

// ---------------------------------------------------------------------------
// M3 regression guards: previously-bespoke surfaces now route through the
// SHARED compositor via the production key/mouse handlers (not test-only
// pokes). These fail if a future change bypasses the compositor.
// ---------------------------------------------------------------------------

use ratatui::backend::TestBackend as GuardBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The `show-sandbox-execution` follower key (`Ctrl+Shift+T`) hosts the follower
/// pane on the SHARED compositor and it renders through `render_layer`, and the
/// key toggles it closed again. A regression that stopped routing the follower
/// through the compositor (e.g. drew a bespoke overlay) would fail here because
/// `compositor().needs_layer()` / `hosted_len()` would not change.
#[test]
fn test_follower_key_hosts_pane_through_shared_compositor() {
    let mut session = make_session(ActiveUi::Native);
    let mut sw = RecordingSwitch::default();
    let backend = GuardBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    session.render(&mut terminal).unwrap();

    // Baseline: nothing hosted, the compositor has no layer to draw.
    assert!(!session.compositor().needs_layer());
    assert_eq!(session.compositor().hosted_len(), 0);

    // Ctrl+Shift+T is the production `ShowExecutionFollower` binding.
    let follower_key = KeyEvent::new(
        KeyCode::Char('T'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    let outcome = session.handle_key(follower_key, &mut sw).unwrap();
    assert!(
        matches!(outcome, SwitchKeyOutcome::Composited),
        "follower key must drive the composition layer, got {outcome:?}"
    );
    // The follower is now a hosted view on the shared compositor.
    assert!(session.has_follower_pane());
    assert_eq!(session.compositor().hosted_len(), 1);
    assert!(
        session.compositor().needs_layer(),
        "hosting the follower must make the compositor's layer pass active"
    );

    // Pressing again toggles the follower closed via the same compositor path.
    let outcome = session.handle_key(follower_key, &mut sw).unwrap();
    assert!(matches!(outcome, SwitchKeyOutcome::Composited));
    assert!(!session.has_follower_pane());
    assert_eq!(session.compositor().hosted_len(), 0);
    assert!(!session.compositor().needs_layer());
}

/// The status-bar view switcher key (`F6`) opens its sub-menu popup on the
/// SHARED compositor's overlay stack and it renders through the overlay pass;
/// `keys:dismiss-overlay` removes it through the same path. A regression that
/// drew the switcher popup outside the compositor would fail here.
#[test]
fn test_view_switcher_key_opens_submenu_through_shared_compositor() {
    let mut session = make_session(ActiveUi::Native);
    let mut sw = RecordingSwitch::default();
    let backend = GuardBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    session.render(&mut terminal).unwrap();

    // Host a full-screen file view so the switcher has more than the two
    // primary entries (and the status-bar switcher chrome becomes visible).
    let pane = pane_with_text("src/lib.rs", 90, 28, "OPENED-FILE-CONTENT");
    session.host_view("src/lib.rs", "src/lib.rs", pane, SplitMode::None);
    session.render(&mut terminal).unwrap();
    assert!(
        session.switcher_zone().is_some(),
        "switcher chrome must show once more than two views exist"
    );

    // F6 is the production `OpenViewSwitcher` binding.
    let f6 = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
    let outcome = session.handle_key(f6, &mut sw).unwrap();
    assert!(matches!(outcome, SwitchKeyOutcome::Composited));

    // The sub-menu popup is a floating overlay on the shared compositor.
    assert!(session.view_switcher_submenu_open());
    assert!(session.compositor().has_visible_overlay());
    assert!(session.compositor().needs_layer());

    // It renders through the compositor's overlay pass ("Views" title present).
    session.render(&mut terminal).unwrap();
    assert!(
        buffer_string(&terminal).contains("Views"),
        "the switcher sub-menu must render through the shared overlay pass"
    );

    // keys:dismiss-overlay removes it through the same compositor path.
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let outcome = session.handle_key(esc, &mut sw).unwrap();
    assert!(matches!(outcome, SwitchKeyOutcome::Composited));
    assert!(!session.view_switcher_submenu_open());
}

/// A click on the status-bar view-switcher zone opens the sub-menu popup through
/// the shared compositor (the footer HitTest → `open_view_switcher_submenu`
/// production wiring).
#[test]
fn test_view_switcher_footer_click_opens_submenu() {
    let mut session = make_session(ActiveUi::Native);
    let mut sw = RecordingSwitch::default();
    let backend = GuardBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();

    // Two primary views only → no switcher chrome, no clickable zone (parity).
    session.render(&mut terminal).unwrap();
    assert!(session.switcher_zone().is_none());

    // Open a follower pane so the switcher grows and its chrome/zone appears.
    session.host_follower_pane("exec-1", b"SANDBOX-TTY", SplitMode::Vertical);
    session.render(&mut terminal).unwrap();
    let zone = session.switcher_zone().expect("switcher zone present");

    let outcome = session.handle_mouse_click(zone.x + zone.width / 2, zone.y, &mut sw).unwrap();
    assert!(matches!(outcome, SwitchMouseOutcome::Composited));
    assert!(session.view_switcher_submenu_open());
    assert!(session.compositor().needs_layer());
}

/// The follower pane is seeded with a snapshot of the native view's recorded
/// terminal, replayed into a parser as wide as the terminal is now. Lines of
/// the frame scrollback captured wider than that are cut to it, as the viewer
/// draws them, so the pane has one row per held line and the screen's line
/// stays on the row after the frame. Before, a wider line wrapped into an
/// extra row and pushed the pane's rows down
/// (`issues/2026-11-09-the-terminal-snapshot-replays-wrap-a-frame-scrollback-line-wider-than-the-terminal-now.org`).
#[test]
fn the_follower_pane_cuts_a_frame_line_wider_than_the_terminal_now() {
    let mut session = make_session(ActiveUi::Native);
    {
        let mut state = session.native().recording_terminal_state.borrow_mut();
        // A 40-column frame, `中` across column 20 in the first line and
        // ending at it in the second, kept 40 columns wide by a full reset.
        state.resize(40, 3);
        state.process_data(
            format!(
                "{}\u{4e2d}{}\r\n{}\u{4e2d}{}\r\nshort",
                "a".repeat(19),
                "b".repeat(19),
                "c".repeat(18),
                "d".repeat(20)
            )
            .as_bytes(),
        );
        state.process_data(b"\x1bc");
        // Now 20 columns and one row: the frame's three lines and `after`.
        state.resize(20, 1);
        state.process_data(b"after");
        assert_eq!(state.total_output_lines_in_memory(), 4);
    }
    // Before any render the pane is 20 columns and 4 rows, one per line.
    assert!(session.toggle_follower_pane());
    let pane = session
        .compositor()
        .hosted_pane("follower:exec-1")
        .expect("follower pane hosted");
    let rows: Vec<String> = pane.terminal_state().parser().screen().rows(0, 20).collect();
    assert_eq!(
        rows,
        [
            "a".repeat(19),
            format!("{}\u{4e2d}", "c".repeat(18)),
            "short".to_string(),
            "after".to_string(),
        ],
        "one pane row per held line, cut to the terminal's width now"
    );
}
