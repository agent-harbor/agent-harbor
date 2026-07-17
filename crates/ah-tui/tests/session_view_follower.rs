// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI-level tests for the `ah session view` interactive native session viewer
//! over a live in-process follower (Session-Sharing **M12**).
//!
//! These exercise the three seams the launch path relies on, headlessly:
//!
//! 1. **Live output → viewer render.** PTY bytes fed via
//!    `SwitchableSession::feed_pty_bytes` (the same call the loop's live-follower
//!    select arm makes) land in the native vt100 grid and render through the
//!    `TestBackend`, and `has_native_view()` stays `true` so the F4 switch to the
//!    Agent Activity view remains reachable.
//! 2. **Keystroke forwarding.** With a keystroke sink attached, keys pressed on
//!    the native view are encoded to terminal bytes and pushed to the sink (→ the
//!    follower's `Keystrokes` writer in production).
//! 3. **Share seam.** Ctrl+Alt+S opens the Share popup even though the native
//!    SessionViewer is the *initial* active UI (the state `ah session view`
//!    starts in), and `build_follower_session_view_deps` threads the REST client
//!    + session id in so the popup mints live.
//!
//! @tag session-sharing tui

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::TerminalState;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession, TerminalModeSwitch, encode_key_to_bytes};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    GutterConfig, SessionViewerMode, SessionViewerViewModel,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Default)]
struct RecordingSwitch;
impl TerminalModeSwitch for RecordingSwitch {
    fn set_alternate_screen(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
}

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
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: Settings::default(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "sv-native",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height, width, 100_000);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        GutterConfig::default(),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

fn make_session(initial: ActiveUi) -> SwitchableSession {
    let native = make_native(100, 30);
    let activity = AgentSessionViewModel::new(
        "sv-session",
        Vec::new(),
        20,
        Settings::default(),
        None,
        Theme::default(),
    );
    SwitchableSession::new(
        initial,
        native,
        activity,
        native_config(),
        activity_config(),
        Settings::default(),
        Theme::default(),
        true,
    )
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf.cell((x, y)).unwrap().symbol());
        }
        out.push('\n');
    }
    out
}

/// Seam 1: live PTY output fed into the viewer renders, and the native view
/// remains switchable.
#[test]
fn feed_pty_bytes_renders_and_keeps_native_view() {
    let mut session = make_session(ActiveUi::Native);
    assert!(
        session.has_native_view(),
        "record/replay path exposes a native view"
    );

    // The same call the loop's live-follower select arm makes for each PtyData
    // chunk decoded by the in-process follower.
    session.feed_pty_bytes(b"PROXIED-REMOTE-OUTPUT\r\n");
    {
        // Pin to the top so the seeded line is on-screen deterministically.
        let n = session.native_mut();
        n.auto_follow = false;
        n.scroll_offset = ah_recorder::LineIndex(0);
    }

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    session.render(&mut terminal).unwrap();
    let text = buffer_text(terminal.backend());
    assert!(
        text.contains("PROXIED-REMOTE-OUTPUT"),
        "native grid should show the proxied recorder output; got:\n{text}"
    );
}

/// Seam 2: with a keystroke sink attached, keys typed on the native view are
/// encoded and forwarded (interactive shared session).
#[test]
fn native_key_forwards_encoded_bytes_to_sink() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let mut session = make_session(ActiveUi::Native);
    session.set_keystroke_tx(tx);
    assert!(session.has_live_follower());

    let mut switch = RecordingSwitch;

    // A printable char forwards its UTF-8 byte.
    session
        .handle_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut switch,
        )
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), b"x".to_vec());

    // Enter forwards CR.
    session
        .handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut switch,
        )
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), b"\r".to_vec());

    // Up arrow forwards its ANSI sequence (agent prompt history), NOT a local
    // scroll, when a follower is attached.
    session
        .handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &mut switch)
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), b"\x1b[A".to_vec());

    // Ctrl+C forwards the ETX control byte.
    session
        .handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut switch,
        )
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), vec![0x03]);
}

/// The key encoder itself covers the common cases directly.
#[test]
fn encode_key_covers_printable_control_and_nav() {
    let enc = |code, mods| encode_key_to_bytes(&KeyEvent::new(code, mods));
    assert_eq!(
        enc(KeyCode::Char('A'), KeyModifiers::NONE),
        Some(b"A".to_vec())
    );
    assert_eq!(
        enc(KeyCode::Char('a'), KeyModifiers::CONTROL),
        Some(vec![0x01])
    );
    assert_eq!(enc(KeyCode::Tab, KeyModifiers::NONE), Some(b"\t".to_vec()));
    assert_eq!(
        enc(KeyCode::Backspace, KeyModifiers::NONE),
        Some(vec![0x7f])
    );
    assert_eq!(enc(KeyCode::Esc, KeyModifiers::NONE), Some(vec![0x1b]));
    assert_eq!(
        enc(KeyCode::Left, KeyModifiers::NONE),
        Some(b"\x1b[D".to_vec())
    );
    // A bare modifier / unmapped key yields nothing to forward.
    assert_eq!(enc(KeyCode::F(5), KeyModifiers::NONE), None);
}

/// Seam 3a: Ctrl+Alt+S opens the Share popup from the native-initial state that
/// `ah session view` starts in, surfacing the Activity UI so it renders.
#[test]
fn ctrl_alt_s_opens_share_from_native_initial_state() {
    let mut session = make_session(ActiveUi::Native);
    session.activity_mut().set_session_id("sess-view-42");
    assert!(session.activity().share_modal().is_none());

    let mut switch = RecordingSwitch;
    session
        .handle_key(
            KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
            &mut switch,
        )
        .unwrap();

    assert!(
        session.activity().share_modal().is_some(),
        "Ctrl+Alt+S must open the Share popup even when the native view is active"
    );
    assert_eq!(
        session.active(),
        ActiveUi::Activity,
        "opening Share surfaces the Activity UI so the popup renders"
    );
}
