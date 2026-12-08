// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9i: a session popup link from the operating system that asks first
//! (`intents.from-links.session-popup = "ask"`) shows its confirmation in the
//! session viewer that will open the popup (`specs/Intents.md` § Deciding,
//! "Asking"; `specs/Handling-AH-URL-Scheme.md` § Intent delivery to session
//! viewers, "Confirmations from `os`").
//!
//! The daemon delivers such a popup as [`ViewerIntent::AskFirst`]. The viewer
//! shows Agent Harbor's own confirmation, which names the origin and the popup
//! and nothing taken from the link; Cancel is the default (`Enter`); the
//! confirm action (`o`, or a click on its row) does nothing for the first
//! 500 ms; an unanswered confirmation is cancelled after 60 s; while one is
//! open a second link is refused. Nothing opens before a confirmation.
//!
//! What is real: the live viewer's `SwitchableSession` and its key and mouse
//! routers, drawn into a ratatui test backend. The clock is pinned, so the
//! 500 ms and 60 s rules are checked without waiting; the gate's own timing
//! is `ah_intents::confirm`, tested there.

use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_core::dashboard_wire::{ViewerIntent, ViewerPopup};
use ah_recorder::TerminalState;
use ah_tui::live_mouse::{AgentMouseEncoding, AgentMouseMode, AgentMouseTracking};
use ah_tui::settings::Settings;
use ah_tui::switchable::{LiveKeyOutcome, LiveMouseOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

struct NoSwitch;

impl TerminalModeSwitch for NoSwitch {
    fn set_alternate_screen(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
}

/// The agent asks for every mouse event, so a click the viewer did not take
/// would be forwarded to it.
const TRACKING: AgentMouseTracking = AgentMouseTracking {
    mode: AgentMouseMode::AnyMotion,
    encoding: AgentMouseEncoding::Sgr,
};

fn live_session() -> SwitchableSession {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let settings = Settings::default();
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &deps,
        "link-confirmation",
        None,
        &Theme::default(),
    );
    let native = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            HEIGHT, WIDTH, 1_000,
        ))),
        WIDTH,
        HEIGHT,
        deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    let activity = AgentSessionViewModel::new(
        "link-confirmation",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    SwitchableSession::for_live_recording(
        native,
        activity,
        TerminalConfig {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: true,
            ..TerminalConfig::minimal()
        },
        settings,
        Theme::default(),
        Some("Claude".to_string()),
    )
}

fn draw(session: &mut SwitchableSession) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    terminal.backend().buffer().clone()
}

fn screen(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first cell of the first row that shows `text`.
fn find(buffer: &Buffer, text: &str) -> Option<(u16, u16)> {
    (0..buffer.area.height).find_map(|y| {
        let row: String = (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect();
        row.find(text).map(|byte| (row[..byte].chars().count() as u16, y))
    })
}

/// A key through the live router; the bytes the agent would receive.
fn press(session: &mut SwitchableSession, code: KeyCode) -> Vec<u8> {
    match session
        .handle_live_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            false,
            &mut NoSwitch,
        )
        .expect("key")
    {
        LiveKeyOutcome::Forward(bytes) => bytes,
        _ => Vec::new(),
    }
}

/// A left click through the live router; whether it was forwarded to the agent.
fn click(session: &mut SwitchableSession, (column, row): (u16, u16)) -> bool {
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    matches!(
        session.handle_live_mouse(event, TRACKING, &mut NoSwitch).expect("mouse"),
        LiveMouseOutcome::Forward(_)
    )
}

const ORIGIN: &str = "A link from a browser or another app";

fn ask(popup: ViewerPopup) -> ViewerIntent {
    ViewerIntent::AskFirst { popup }
}

/// The confirmation is shown, names the origin and the popup, and opens
/// nothing yet; the session is at `t0`.
fn asked(popup: ViewerPopup, words: &str) -> (SwitchableSession, Instant) {
    let mut session = live_session();
    let t0 = Instant::now();
    session.pin_instant(Some(t0));
    session.apply_viewer_intent(ask(popup));
    assert!(session.link_confirmation_open(), "the link asks first");
    let shown = screen(&draw(&mut session));
    assert!(
        shown.contains(ORIGIN),
        "the confirmation names the origin:\n{shown}"
    );
    assert!(
        shown.contains(words),
        "it names the popup ({words}):\n{shown}"
    );
    assert!(!session.cost_popup_open() && !session.account_popup_open());
    (session, t0)
}

/// The control: a popup link that does not ask opens the popup at once.
#[test]
fn m9i_a_popup_that_does_not_ask_opens_at_once() {
    let mut session = live_session();
    session.apply_viewer_intent(ViewerIntent::Popup {
        popup: ViewerPopup::Cost,
    });
    assert!(session.cost_popup_open());
    assert!(!session.link_confirmation_open());
}

/// Confirm opens the popup, but only after the 500 ms arming; a key meant for
/// something else in the first 500 ms confirms nothing and does not reach the
/// agent.
#[test]
fn m9i_confirm_opens_the_popup_only_after_the_arming_delay() {
    let (mut session, t0) = asked(ViewerPopup::Cost, "cost popup");
    session.pin_instant(Some(t0 + Duration::from_millis(100)));
    assert!(
        press(&mut session, KeyCode::Char('o')).is_empty(),
        "the viewer takes the key"
    );
    assert!(session.link_confirmation_open(), "too early: still asking");
    assert!(!session.cost_popup_open());

    session.pin_instant(Some(t0 + Duration::from_millis(600)));
    press(&mut session, KeyCode::Char('o'));
    assert!(!session.link_confirmation_open());
    assert!(session.cost_popup_open(), "confirmed: the cost popup opens");
}

/// Cancel is the default: `Enter` cancels, and so does `Esc`; nothing opens,
/// and the next link may ask again.
#[test]
fn m9i_enter_and_esc_cancel_and_open_nothing() {
    for key in [KeyCode::Enter, KeyCode::Esc] {
        let (mut session, t0) = asked(ViewerPopup::Context, "context");
        session.pin_instant(Some(t0 + Duration::from_secs(1)));
        assert!(press(&mut session, key).is_empty());
        assert!(!session.link_confirmation_open(), "{key:?} cancels");
        assert!(session.status_popup().is_none(), "{key:?} opens nothing");
        session.apply_viewer_intent(ask(ViewerPopup::Cost));
        assert!(
            session.link_confirmation_open(),
            "the gate is free again after {key:?}"
        );
    }
}

/// An unanswered confirmation is cancelled after 60 s, and a late confirm does
/// nothing.
#[test]
fn m9i_an_unanswered_confirmation_is_cancelled_after_60_seconds() {
    let (mut session, t0) = asked(ViewerPopup::Account, "account popup");
    session.pin_instant(Some(t0 + Duration::from_secs(59)));
    assert!(!session.tick_link_confirmation(), "not yet");
    assert!(session.link_confirmation_open());
    session.pin_instant(Some(t0 + Duration::from_secs(60)));
    assert!(session.tick_link_confirmation(), "the timeout redraws");
    assert!(!session.link_confirmation_open());
    press(&mut session, KeyCode::Char('o'));
    assert!(
        session.status_popup().is_none(),
        "a late confirm opens nothing"
    );
    assert!(!session.account_popup_open());
}

/// One confirmation at a time: a second link while one is open is refused, so
/// a page cannot stack them; confirming the first opens the first popup.
#[test]
fn m9i_a_second_link_while_one_asks_is_refused() {
    let (mut session, t0) = asked(ViewerPopup::Cost, "cost popup");
    session.apply_viewer_intent(ask(ViewerPopup::Context));
    session.apply_viewer_intent(ViewerIntent::Popup {
        popup: ViewerPopup::Version,
    });
    let shown = screen(&draw(&mut session));
    assert!(shown.contains("cost popup"), "still the first:\n{shown}");
    session.pin_instant(Some(t0 + Duration::from_secs(1)));
    press(&mut session, KeyCode::Char('o'));
    assert!(session.cost_popup_open(), "the first link's popup opens");
}

/// A click on the confirm row confirms after the arming delay and is taken by
/// the viewer, not forwarded; a click on Cancel cancels.
#[test]
fn m9i_a_click_on_open_confirms_and_on_cancel_cancels() {
    let (mut session, t0) = asked(ViewerPopup::Cost, "cost popup");
    session.pin_instant(Some(t0 + Duration::from_secs(1)));
    let buffer = draw(&mut session);
    let open = find(&buffer, "Open the cost popup").expect("the confirm row");
    assert!(!click(&mut session, open), "the viewer takes the click");
    assert!(session.cost_popup_open());

    let (mut session, t0) = asked(ViewerPopup::Cost, "cost popup");
    session.pin_instant(Some(t0 + Duration::from_secs(1)));
    let buffer = draw(&mut session);
    let cancel = find(&buffer, "Cancel").expect("the cancel row");
    click(&mut session, cancel);
    assert!(!session.link_confirmation_open());
    assert!(session.status_popup().is_none());
}
