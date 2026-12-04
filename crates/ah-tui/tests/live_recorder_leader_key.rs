// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Leader key, command palette and inbox keys of the live recorder's native
//! view (`specs/ah-agent-record.md` §6.0.5, LRK-AREQ1..7;
//! `specs/TUI-Keyboard-Shortcuts.md` "The Leader Key in the Live Recorder").
//!
//! Layer: the real `SwitchableSession` the live `ah agent record` viewer
//! builds (`SwitchableSession::for_live_recording`), driven with key events
//! and rendered into a `TestBackend`, no TTY. The real binary in tmux is
//! covered by `ah-cli`'s `recorder_terminal_input_e2e` (`recorder_leader_*`).
//!
//! # The API these tests expect (written before the implementation)
//!
//! In `ah_tui::settings`:
//! - `KeyboardOperation::AhLeader` (config name `ah-leader`), default binding
//!   `Ctrl+^`; `KeyBinding::from_string("Ctrl+^")` and `"Ctrl+6"` both parse
//!   and match the key crossterm reports for byte 0x1E
//!   (`KeyCode::Char('6')` + `CONTROL`). The matcher's `Display` is `Ctrl+^`;
//!   the status row and the palette name it `Ctrl+6` (or `Ctrl+Shift+6`,
//!   `ah_tui::live_keys::LeaderForm`).
//! - `KeymapConfig::ah_leader: Option<Vec<KeyMatcher>>` (override).
//! - `KeyboardOperation::InboxNext` / `InboxPrev` (`inbox-next` `Alt+]`,
//!   `inbox-prev` `Alt+[`).
//!
//! In `ah_tui::switchable`:
//! ```ignore
//! pub enum LiveKeyOutcome {
//!     /// Write these bytes to the agent's PTY.
//!     Forward(Vec<u8>),
//!     /// Native ⇄ Agent Activity flipped.
//!     Toggled,
//!     /// An Agent Harbor command the recorder loop performs (close session,
//!     /// focus dashboard, scrolling, search, ...), reached by leader + key or
//!     /// from the palette.
//!     Operation(KeyboardOperation),
//!     /// Inbox navigation ran on the attached source (no leader needed).
//!     Inbox(InboxStep),
//!     /// The key drove the Agent Activity view.
//!     Activity(AgentSessionMsg),
//!     /// The recorder took the key and nothing else happens: the leader
//!     /// itself, Esc in leader mode, a discarded follower, palette editing.
//!     Consumed,
//! }
//! pub enum InboxStep { Next, Prev }                 // Debug, Clone, Copy, PartialEq, Eq
//! pub trait InboxSource: Send {
//!     fn count(&self) -> usize;                     // the `N` of `‹ N ›`
//!     fn step(&mut self, step: InboxStep);
//! }
//! pub struct PaletteEntry {                         // Debug, Clone
//!     pub operation: KeyboardOperation,
//!     pub name: String,   // the operation's description
//!     pub keys: String,   // full sequence: "Ctrl+6 Tab"; inbox: "Alt+]"
//! }
//! pub struct CommandPalette { .. }
//! impl CommandPalette {
//!     pub fn query(&self) -> &str;
//!     pub fn entries(&self) -> Vec<&PaletteEntry>;  // filtered, palette order
//!     pub fn selected(&self) -> Option<&PaletteEntry>;
//! }
//! impl SwitchableSession {
//!     /// The live recorder's key router. `app_cursor` is the agent's DECCKM
//!     /// (`TermFeatures::app_cursor_1`), used to encode forwarded keys with
//!     /// `terminal::key_event_to_bytes_with_features`.
//!     pub fn handle_live_key<S: TerminalModeSwitch>(
//!         &mut self, key: KeyEvent, app_cursor: bool, switch: &mut S,
//!     ) -> io::Result<LiveKeyOutcome>;
//!     pub fn leader_pending(&self) -> bool;
//!     pub fn palette(&self) -> Option<&CommandPalette>;
//!     pub fn set_inbox_source(&mut self, source: Option<Box<dyn InboxSource>>);
//! }
//! ```
//! The native footer of a `for_live_recording` session renders the leader
//! caption (`Ctrl+6 then key`) itself; the recorder no longer
//! sets `close_session_hint`. A click on the footer's `‹` / `›` (through the
//! existing `handle_mouse_click`) steps the inbox source.
//!
//! The workspace tools (`specs/TUI-PRD.md` § Task Window and Workspace Tools,
//! TWT-AREQ2): leader `t`, `g` and `e` and the palette's "Open another …" call
//! the `WorkspaceTools` port (`ah_tui::workspace_tools`), and the switch to
//! the AH TUI is leader `Tab` (or `F4`).
//!
//! # Test doubles
//!
//! `RecordingTools` is a fake of the `WorkspaceTools` port. The port exists
//! so that the session TUI's keys can be separated from how a tool is
//! started (the `[workspace-tools]` configuration, `ah session run` and the
//! multiplexer placement, a later milestone's implementation); what these
//! tests check is exactly the TUI's side of that boundary: which tool and
//! which kind of opening each key asks for, that nothing reaches the agent,
//! and what the status row says about the configured tools. The fake records
//! the calls and answers which tools are configured; it replaces nothing the
//! TUI itself does. `RecordingSwitch` and `FakeInbox` stand in for the
//! terminal and for the inbox source, which no production viewer attaches
//! yet (LRK-AREQ7).
//!
//! `MarkingMux` is a fake multiplexer under the production port
//! (`SessionWorkspaceTools`), for the one test of a tool whose pane opened
//! but could not be marked. No real backend can be made to fail `tag_pane`
//! on demand once its pane exists, and what is tested is the viewer's side:
//! that the port's answer reaches the status row. The real placement and
//! marking are driven end to end in `ah-cli`'s `workspace_tools_e2e`.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use ah_recorder::TerminalState;
use ah_tui::settings::{KeyBinding, KeyboardOperation, KeymapConfig, Settings};
use ah_tui::switchable::{
    InboxSource, InboxStep, LiveKeyOutcome, SwitchableSession, TerminalModeSwitch,
};
use ah_tui::terminal::{TerminalConfig, key_event_to_bytes_with_features};
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui::workspace_tools::{ToolOpening, WorkspaceTool, WorkspaceTools};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

// ---------------------------------------------------------------------------
// Logging (AGENTS.md "Test writing guidelines")
// ---------------------------------------------------------------------------

/// A per-test log file; on a panic its path and size are printed.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_tui_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingSwitch {
    ops: Vec<(&'static str, bool)>,
}

impl TerminalModeSwitch for RecordingSwitch {
    fn set_alternate_screen(&mut self, on: bool) -> io::Result<()> {
        self.ops.push(("alt", on));
        Ok(())
    }
    fn set_mouse_capture(&mut self, on: bool) -> io::Result<()> {
        self.ops.push(("mouse", on));
        Ok(())
    }
    fn set_bracketed_paste(&mut self, on: bool) -> io::Result<()> {
        self.ops.push(("paste", on));
        Ok(())
    }
}

const WIDTH: u16 = 160;
const HEIGHT: u16 = 30;

fn make_native(settings: &Settings) -> SessionViewerViewModel {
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
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "live-leader",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(HEIGHT, WIDTH, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        WIDTH,
        HEIGHT,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

fn live_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

/// The session the live recorder builds (`record.rs`
/// `build_live_switchable_session`), without the close hint the recorder set
/// before §6.0.5.
fn live_session(settings: Settings) -> SwitchableSession {
    let native = make_native(&settings);
    let activity = AgentSessionViewModel::new(
        "live-leader",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    SwitchableSession::for_live_recording(
        native,
        activity,
        live_config(),
        settings,
        Theme::default(),
        Some("Claude".to_string()),
    )
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// What crossterm reports for byte 0x1E (Ctrl+^ / Ctrl+6).
fn leader() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

fn alt(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}

fn bytes_of(key: KeyEvent, app_cursor: bool) -> Vec<u8> {
    key_event_to_bytes_with_features(&key, app_cursor).expect("key has an encoding")
}

fn press(
    log: &mut TestLog,
    session: &mut SwitchableSession,
    switch: &mut RecordingSwitch,
    key: KeyEvent,
) -> LiveKeyOutcome {
    let outcome = session.handle_live_key(key, false, switch).expect("handle_live_key");
    log.line(format!(
        "{key:?} -> {outcome:?} (active={:?}, leader={}, palette={})",
        session.active(),
        session.leader_pending(),
        session.palette().is_some()
    ));
    outcome
}

fn type_text(
    log: &mut TestLog,
    session: &mut SwitchableSession,
    switch: &mut RecordingSwitch,
    text: &str,
) {
    for c in text.chars() {
        let outcome = press(log, session, switch, key(KeyCode::Char(c)));
        assert!(
            matches!(outcome, LiveKeyOutcome::Consumed),
            "typing {c:?} into the palette must not reach the agent: {outcome:?}"
        );
    }
}

fn render(session: &mut SwitchableSession) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
    session.render(&mut terminal).unwrap();
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            out.push_str(buffer.cell((x, y)).unwrap().symbol());
        }
        out.push('\n');
    }
    out
}

fn footer(session: &mut SwitchableSession) -> String {
    render(session).lines().last().unwrap_or_default().trim_end().to_string()
}

fn forwarded(outcome: &LiveKeyOutcome) -> Option<&[u8]> {
    match outcome {
        LiveKeyOutcome::Forward(bytes) => Some(bytes),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// LRK-AREQ2: the leader binding
// ---------------------------------------------------------------------------

/// `keys:ah-leader` defaults to Ctrl+^, which is the key crossterm reports for
/// 0x1E (Ctrl+6); both spellings parse to it, and it displays as `Ctrl+^`.
#[test]
fn lrk_leader_defaults_to_ctrl_caret_in_both_spellings() {
    let mut log = TestLog::new("lrk_leader_defaults_to_ctrl_caret_in_both_spellings");
    let keymap = KeymapConfig::default();
    assert!(
        keymap.matches(KeyboardOperation::AhLeader, &leader()),
        "the default leader matches Ctrl+6 (0x1E)"
    );
    let shown = keymap.get_bindings_display(KeyboardOperation::AhLeader);
    log.line(format!("display: {shown:?}"));
    assert_eq!(shown.first().map(String::as_str), Some("Ctrl+^"));
    for spelling in ["Ctrl+^", "Ctrl+6"] {
        let matcher = KeyBinding::from_string(spelling)
            .unwrap_or_else(|e| panic!("{spelling} parses: {e:?}"))
            .to_matcher()
            .unwrap_or_else(|e| panic!("{spelling} has a matcher: {e:?}"));
        assert!(matcher.matches(&leader()), "{spelling} matches 0x1E");
    }
}

// ---------------------------------------------------------------------------
// LRK-AREQ1 / LRK-AREQ3 / LRK-AREQ6: key routing in the native view
// ---------------------------------------------------------------------------

/// Bare keys are the agent's, `?` and F4 included; the leader is not written
/// and the key after it is resolved as an Agent Harbor command; leader leader
/// writes one 0x1E; leader + an unbound key writes nothing.
#[test]
fn lrk_native_view_routes_bare_keys_to_the_agent_and_followers_to_ah() {
    let mut log = TestLog::new("lrk_native_view_routes_bare_keys_to_the_agent_and_followers_to_ah");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    assert!(session.active().is_native());

    // Bare keys reach the agent, encoded as the recorder encodes every key.
    for bare in [
        key(KeyCode::Char('?')),
        key(KeyCode::F(4)),
        key(KeyCode::F(10)),
        key(KeyCode::F(6)),
        key(KeyCode::F(1)),
        key(KeyCode::PageUp),
        KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        key(KeyCode::Char('a')),
    ] {
        let outcome = press(&mut log, &mut session, &mut sw, bare);
        assert_eq!(
            forwarded(&outcome),
            Some(bytes_of(bare, false).as_slice()),
            "bare {bare:?} must be written to the agent: {outcome:?}"
        );
        assert!(
            session.active().is_native(),
            "{bare:?} must not switch views"
        );
        assert!(session.palette().is_none() && !session.native().show_shortcut_help());
    }
    // The agent's DECCKM decides the encoding.
    let up = key(KeyCode::Up);
    let outcome = session.handle_live_key(up, true, &mut sw).unwrap();
    assert_eq!(forwarded(&outcome), Some(&b"\x1bOA"[..]), "{outcome:?}");

    // Leader, then F4: switch to the Activity view; neither key is written.
    let outcome = press(&mut log, &mut session, &mut sw, leader());
    assert!(matches!(outcome, LiveKeyOutcome::Consumed), "{outcome:?}");
    assert!(session.leader_pending(), "the leader enters leader mode");
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(4)));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(session.active().is_activity());
    assert!(!session.leader_pending());

    // In the Activity view a bare F4 returns (keys are Agent Harbor's there).
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(4)));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(session.active().is_native());
    // ... and so does leader F4.
    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::F(4)));
    assert!(session.active().is_activity());
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(4)));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(session.active().is_native());

    // Leader, then ?: the command palette, not the shortcut help.
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    assert!(matches!(outcome, LiveKeyOutcome::Consumed), "{outcome:?}");
    assert!(session.palette().is_some(), "leader ? opens the palette");
    assert!(!session.native().show_shortcut_help());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Esc));
    assert!(matches!(outcome, LiveKeyOutcome::Consumed), "{outcome:?}");
    assert!(session.palette().is_none(), "Esc closes the palette");

    // Leader, leader: one 0x1E for the agent.
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, leader());
    assert_eq!(forwarded(&outcome), Some(&[0x1e_u8][..]), "{outcome:?}");
    assert!(!session.leader_pending());

    // Leader, then an unbound key: discarded, never the agent's.
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('x')));
    assert!(matches!(outcome, LiveKeyOutcome::Consumed), "{outcome:?}");
    assert!(!session.leader_pending(), "any key leaves leader mode");
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('x')));
    assert_eq!(
        forwarded(&outcome),
        Some(&b"x"[..]),
        "a second x is the agent's"
    );

    // Leader, then Esc: leader mode ends, Esc is not written.
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Esc));
    assert!(matches!(outcome, LiveKeyOutcome::Consumed), "{outcome:?}");
    assert!(!session.leader_pending());

    // Leader, then F10: the close command for the recorder loop.
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(10)));
    assert!(
        matches!(
            outcome,
            LiveKeyOutcome::Operation(KeyboardOperation::CloseSessionToDashboard)
        ),
        "{outcome:?}"
    );

    // No view switch reconfigured the terminal.
    assert!(sw.ops.is_empty(), "{:?}", sw.ops);
}

// ---------------------------------------------------------------------------
// LRK-AREQ5: the status row names the leader
// ---------------------------------------------------------------------------

/// The native row starts with `Ctrl+6 then key` (SVSB-AREQ14), with no switch affordance
/// named by its post-leader key (`Tab Switch to AH TUI`: both views of the live
/// recorder show the same row, `specs/Session-Viewer-Status-Bar.md`
/// SVSB-AREQ1); leader mode lists the followers in order, the switch among
/// them.
#[test]
fn lrk_status_row_names_the_leader_and_lists_followers_in_leader_mode() {
    let mut log =
        TestLog::new("lrk_status_row_names_the_leader_and_lists_followers_in_leader_mode");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();

    let idle = footer(&mut session);
    log.line(format!("idle: {idle:?}"));
    assert!(
        idle.trim_start().starts_with("Ctrl+6 then key"),
        "the native row starts with the leader caption (SVSB-AREQ14): {idle:?}"
    );
    // No switch in the row (SVSB-AREQ4); the leader-mode row names it.
    assert!(!idle.contains("Switch to AH TUI"), "{idle:?}");
    assert!(!idle.contains("F10 Close session"), "{idle:?}");

    press(&mut log, &mut session, &mut sw, leader());
    let leader_row = footer(&mut session);
    log.line(format!("leader: {leader_row:?}"));
    let followers = [
        "h All commands",
        "Tab Switch to AH TUI",
        "c Context",
        "$ Cost",
        "F10 Close session",
        "F6 Views",
        "PgUp/PgDn Scroll",
        "Esc Cancel",
    ];
    let mut at = 0;
    for follower in followers {
        let found = leader_row[at..]
            .find(follower)
            .unwrap_or_else(|| panic!("leader row lists `{follower}` in order: {leader_row:?}"));
        at += found + follower.len();
    }

    press(&mut log, &mut session, &mut sw, key(KeyCode::Esc));
    let back = footer(&mut session);
    assert!(back.trim_start().starts_with("Ctrl+6 then key"), "{back:?}");
    assert!(!back.contains("h All commands"), "{back:?}");
}

/// An overridden `ah-leader` (and toggle) shows its own keys, and the old
/// default is the agent's again.
#[test]
fn lrk_status_row_follows_a_leader_override() {
    let mut log = TestLog::new("lrk_status_row_follows_a_leader_override");
    let matcher = |s: &str| KeyBinding::from_string(s).unwrap().to_matcher().unwrap();
    let keymap = KeymapConfig {
        ah_leader: Some(vec![matcher("F12")]),
        toggle_agent_activity_ui: Some(vec![matcher("F7")]),
        ..KeymapConfig::default()
    };
    let settings = Settings {
        keymap: Some(keymap),
        ..Settings::default()
    };
    let mut session = live_session(settings);
    let mut sw = RecordingSwitch::default();

    let idle = footer(&mut session);
    log.line(format!("idle: {idle:?}"));
    assert!(idle.trim_start().starts_with("F12 then key"), "{idle:?}");
    assert!(!idle.contains("Ctrl+6"), "{idle:?}");

    let outcome = press(&mut log, &mut session, &mut sw, leader());
    assert_eq!(
        forwarded(&outcome),
        Some(&[0x1e_u8][..]),
        "Ctrl+^ is no longer the leader, so it is the agent's: {outcome:?}"
    );

    press(&mut log, &mut session, &mut sw, key(KeyCode::F(12)));
    assert!(session.leader_pending());
    let leader_row = footer(&mut session);
    log.line(format!("leader: {leader_row:?}"));
    // The row names the switch by its mnemonic follower; the overridden
    // toggle key still reaches it after the leader.
    assert!(
        leader_row.contains("Tab Switch to AH TUI"),
        "{leader_row:?}"
    );
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(7)));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
}

// ---------------------------------------------------------------------------
// LRK-AREQ4: the command palette
// ---------------------------------------------------------------------------

/// Leader ? lists every command with its full key sequence; typing filters by
/// name, Down/Up move, Enter runs the selection (the toggle flips views).
#[test]
fn lrk_palette_filters_by_name_and_enter_runs_the_toggle() {
    let mut log = TestLog::new("lrk_palette_filters_by_name_and_enter_runs_the_toggle");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    let palette = session.palette().expect("leader ? opens the palette");
    let all: Vec<_> = palette.entries().into_iter().cloned().collect();
    log.line(format!("all entries: {all:#?}"));
    let toggle = all
        .iter()
        .find(|e| e.operation == KeyboardOperation::ToggleAgentActivityUi)
        .expect("the palette lists the view toggle");
    assert_eq!(toggle.keys, "Ctrl+6 Tab");
    let close = all
        .iter()
        .find(|e| e.operation == KeyboardOperation::CloseSessionToDashboard)
        .expect("the palette lists close session");
    assert_eq!(close.keys, "Ctrl+6 F10");
    assert_eq!(
        palette.selected().map(|e| e.operation),
        all.first().map(|e| e.operation),
        "the selection starts on the first command"
    );
    let screen = render(&mut session);
    log.line(format!("palette open:\n{screen}"));
    assert!(screen.contains(&toggle.name) && screen.contains("Ctrl+6 Tab"));

    // Down / Up move the selection.
    press(&mut log, &mut session, &mut sw, key(KeyCode::Down));
    assert_eq!(
        session.palette().unwrap().selected().map(|e| e.operation),
        all.get(1).map(|e| e.operation)
    );
    press(&mut log, &mut session, &mut sw, key(KeyCode::Up));
    assert_eq!(
        session.palette().unwrap().selected().map(|e| e.operation),
        all.first().map(|e| e.operation)
    );

    // Typing narrows the list, case-insensitively, to names holding every word.
    type_text(&mut log, &mut session, &mut sw, "TUI");
    let palette = session.palette().unwrap();
    assert_eq!(palette.query(), "TUI");
    let narrowed: Vec<_> = palette.entries().into_iter().cloned().collect();
    log.line(format!("narrowed: {narrowed:#?}"));
    assert!(!narrowed.is_empty() && narrowed.len() < all.len());
    assert!(narrowed.iter().all(|e| e.name.to_lowercase().contains("tui")));
    assert_eq!(
        palette.selected().map(|e| e.operation),
        Some(KeyboardOperation::ToggleAgentActivityUi),
        "the selection stays on a listed command"
    );
    let screen = render(&mut session);
    log.line(format!("palette narrowed:\n{screen}"));
    assert!(screen.contains("TUI"), "the search field shows the query");
    assert!(
        !screen.contains(&close.name),
        "close session is filtered out"
    );

    // Backspace edits the search.
    press(&mut log, &mut session, &mut sw, key(KeyCode::Backspace));
    assert_eq!(session.palette().unwrap().query(), "TU");

    // Enter runs the toggle and closes the palette.
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Enter));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(session.palette().is_none());
    assert!(session.active().is_activity());
}

/// The selection follows the search, and Enter on "close" hands the close
/// command to the recorder loop; Esc closes the palette with no effect.
#[test]
fn lrk_palette_runs_close_session_and_esc_cancels() {
    let mut log = TestLog::new("lrk_palette_runs_close_session_and_esc_cancels");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Esc));
    assert!(matches!(outcome, LiveKeyOutcome::Consumed), "{outcome:?}");
    assert!(session.palette().is_none() && session.active().is_native());

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    type_text(&mut log, &mut session, &mut sw, "close session");
    assert_eq!(
        session.palette().unwrap().selected().map(|e| e.operation),
        Some(KeyboardOperation::CloseSessionToDashboard)
    );
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Enter));
    assert!(
        matches!(
            outcome,
            LiveKeyOutcome::Operation(KeyboardOperation::CloseSessionToDashboard)
        ),
        "{outcome:?}"
    );
    assert!(session.palette().is_none());
}

// ---------------------------------------------------------------------------
// LRK-AREQ7: inbox keys and buttons
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct FakeInbox {
    count: usize,
    steps: Arc<Mutex<Vec<InboxStep>>>,
    /// The items the list shows (kind, title).
    items: Vec<(&'static str, &'static str)>,
    /// The items shown from the list, by index.
    shown: Arc<Mutex<Vec<usize>>>,
}

impl InboxSource for FakeInbox {
    fn count(&self) -> usize {
        self.count
    }
    fn step(&mut self, step: InboxStep) {
        self.steps.lock().unwrap().push(step);
    }
    fn items(&self) -> Vec<ah_tui::live_keys::InboxListItem> {
        self.items
            .iter()
            .map(|(kind, title)| ah_tui::live_keys::InboxListItem {
                kind: kind.to_string(),
                title: title.to_string(),
            })
            .collect()
    }
    fn show(&mut self, index: usize) {
        self.shown.lock().unwrap().push(index);
    }
}

/// Without an inbox source Alt+] / Alt+[ are the agent's and the row has no
/// inbox segment; the palette does not list them.
#[test]
fn lrk_inbox_keys_are_the_agents_without_an_inbox_source() {
    let mut log = TestLog::new("lrk_inbox_keys_are_the_agents_without_an_inbox_source");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();

    for k in [alt(']'), alt('[')] {
        let outcome = press(&mut log, &mut session, &mut sw, k);
        assert_eq!(
            forwarded(&outcome),
            Some(bytes_of(k, false).as_slice()),
            "{outcome:?}"
        );
    }
    let row = footer(&mut session);
    log.line(format!("row: {row:?}"));
    assert!(
        !row.contains('\u{1f514}') && !row.contains("Next in inbox"),
        "{row:?}"
    );
    // The leader caption is there even so.
    assert!(row.trim_start().starts_with("Ctrl+6 then key"), "{row:?}");

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    let ops: Vec<_> = session.palette().unwrap().entries().iter().map(|e| e.operation).collect();
    assert!(!ops.contains(&KeyboardOperation::InboxNext), "{ops:?}");
}

/// With an inbox source attached, Alt+] / Alt+[ step it without the leader,
/// the row shows the bell `🔔 N` and `Alt+] Next in inbox`, a click on
/// `Next in inbox` steps it too (SVSB-AREQ14), and the palette lists the
/// inbox commands with their bare keys.
#[test]
fn lrk_inbox_keys_and_buttons_need_no_leader_with_a_source() {
    let mut log = TestLog::new("lrk_inbox_keys_and_buttons_need_no_leader_with_a_source");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    let inbox = FakeInbox {
        count: 3,
        ..FakeInbox::default()
    };
    let steps = Arc::clone(&inbox.steps);
    session.set_inbox_source(Some(Box::new(inbox)));

    let outcome = press(&mut log, &mut session, &mut sw, alt(']'));
    assert!(
        matches!(outcome, LiveKeyOutcome::Inbox(InboxStep::Next)),
        "{outcome:?}"
    );
    let outcome = press(&mut log, &mut session, &mut sw, alt('['));
    assert!(
        matches!(outcome, LiveKeyOutcome::Inbox(InboxStep::Prev)),
        "{outcome:?}"
    );
    assert_eq!(
        *steps.lock().unwrap(),
        vec![InboxStep::Next, InboxStep::Prev]
    );

    let screen = render(&mut session);
    let row = screen.lines().last().unwrap_or_default().to_string();
    log.line(format!("row: {row:?}"));
    // The bell is two columns wide: the row's text has one symbol per cell,
    // the bell's second cell blank.
    assert!(
        row.contains("\u{1f514}  3 \u{2022} Alt+] Next in inbox"),
        "the bell and Next in inbox: {row:?}"
    );
    let at = row.find("Next in inbox").expect("Next in inbox is drawn");
    let next_col = row[..at].chars().count() as u16;
    session.handle_mouse_click(next_col, HEIGHT - 1, &mut sw).unwrap();
    assert_eq!(
        *steps.lock().unwrap(),
        vec![InboxStep::Next, InboxStep::Prev, InboxStep::Next],
        "a click on Next in inbox steps to the next inbox item"
    );

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    let entries: Vec<_> = session.palette().unwrap().entries().into_iter().cloned().collect();
    let next = entries
        .iter()
        .find(|e| e.operation == KeyboardOperation::InboxNext)
        .expect("the palette lists inbox next while available");
    assert_eq!(next.keys, "Alt+]");
    assert!(session.active().is_native());
}

/// The bell opens the inbox list (operator decision Q1 of 2026-11-21): a
/// click on `🔔 N` shows one row per item waiting on the operator, in the
/// source's order, the first highlighted; `Down` moves the highlight and
/// `Enter` goes to the highlighted item and closes the list; `Esc` closes it
/// without going anywhere; a click on a row goes to its item. Next and Prev
/// keep stepping item by item.
#[test]
fn the_bell_opens_the_inbox_list() {
    let mut log = TestLog::new("the_bell_opens_the_inbox_list");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    let inbox = FakeInbox {
        count: 3,
        items: vec![
            ("Question", "Fix the CI signing"),
            ("Approval", "Rotate the deploy keys"),
            ("Feedback", "Which login flow?"),
        ],
        ..FakeInbox::default()
    };
    let steps = Arc::clone(&inbox.steps);
    let shown = Arc::clone(&inbox.shown);
    session.set_inbox_source(Some(Box::new(inbox)));

    let click_bell = |session: &mut SwitchableSession, sw: &mut RecordingSwitch| {
        let screen = render(session);
        let row = screen.lines().last().unwrap_or_default().to_string();
        let at = row.find('\u{1f514}').expect("the bell is drawn");
        let col = row[..at].chars().count() as u16;
        session.handle_mouse_click(col, HEIGHT - 1, sw).unwrap();
    };
    click_bell(&mut session, &mut sw);
    assert!(
        session.inbox_list_open(),
        "a click on the bell opens the list"
    );
    assert!(
        steps.lock().unwrap().is_empty(),
        "the bell no longer steps to the next item"
    );
    let screen = render(&mut session);
    log.line(format!("list:\n{screen}"));
    let lines: Vec<&str> = screen.lines().collect();
    let row_of = |title: &str| {
        lines
            .iter()
            .position(|line| line.contains(title))
            .unwrap_or_else(|| panic!("`{title}` is listed:\n{screen}"))
    };
    assert!(screen.contains("Inbox (3)"), "{screen}");
    let (first, second, third) = (
        row_of("Question  Fix the CI signing"),
        row_of("Approval  Rotate the deploy keys"),
        row_of("Feedback  Which login flow?"),
    );
    assert!(
        first < second && second < third,
        "in the source's order:\n{screen}"
    );

    // Down, Enter: the second item, and the list closes.
    press(&mut log, &mut session, &mut sw, key(KeyCode::Down));
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Enter));
    assert!(matches!(outcome, LiveKeyOutcome::Consumed), "{outcome:?}");
    assert_eq!(*shown.lock().unwrap(), vec![1]);
    assert!(!session.inbox_list_open());

    // Esc closes it without going anywhere.
    click_bell(&mut session, &mut sw);
    assert!(session.inbox_list_open());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Esc));
    assert!(!session.inbox_list_open());
    assert_eq!(*shown.lock().unwrap(), vec![1]);

    // A click on a row goes to its item.
    click_bell(&mut session, &mut sw);
    let screen = render(&mut session);
    let lines: Vec<&str> = screen.lines().collect();
    let y = lines
        .iter()
        .position(|line| line.contains("Which login flow?"))
        .expect("the third row");
    let x = lines[y].find("Which").map(|at| lines[y][..at].chars().count()).unwrap() as u16;
    session.handle_mouse_click(x, y as u16, &mut sw).unwrap();
    assert_eq!(*shown.lock().unwrap(), vec![1, 2]);
    assert!(!session.inbox_list_open());

    // Next and Prev still step item by item.
    press(&mut log, &mut session, &mut sw, alt(']'));
    press(&mut log, &mut session, &mut sw, alt('['));
    assert_eq!(
        *steps.lock().unwrap(),
        vec![InboxStep::Next, InboxStep::Prev]
    );
}

// ---------------------------------------------------------------------------
// LRK-AREQ4: every command is in the palette and reachable after the leader
// ---------------------------------------------------------------------------

/// The recorded-changes modal (`keys:show-recorded-changes`, Ctrl+Shift+S) and
/// the three-line scrolls (`keys:scroll-up-three-lines` /
/// `keys:scroll-down-three-lines`, Ctrl+Up/Ctrl+Down) are keymap commands like
/// the others: bare, they are the agent's; after the leader they run; the
/// palette lists them; and the snapshot navigation on Ctrl+Shift+Up/Down is
/// not taken for a three-line scroll.
#[test]
fn lrk_recorded_changes_and_three_line_scrolls_are_palette_commands() {
    let mut log = TestLog::new("lrk_recorded_changes_and_three_line_scrolls_are_palette_commands");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    let ctrl = |code| KeyEvent::new(code, KeyModifiers::CONTROL);
    let ctrl_shift = |code| KeyEvent::new(code, KeyModifiers::CONTROL | KeyModifiers::SHIFT);

    let cases = [
        (
            ctrl_shift(KeyCode::Char('S')),
            KeyboardOperation::ShowRecordedChanges,
        ),
        (ctrl(KeyCode::Up), KeyboardOperation::ScrollUpThreeLines),
        (ctrl(KeyCode::Down), KeyboardOperation::ScrollDownThreeLines),
        (
            ctrl_shift(KeyCode::Up),
            KeyboardOperation::MoveToPreviousSnapshot,
        ),
        (
            ctrl_shift(KeyCode::Down),
            KeyboardOperation::MoveToNextSnapshot,
        ),
    ];
    for (k, operation) in cases {
        let outcome = press(&mut log, &mut session, &mut sw, k);
        assert!(
            matches!(outcome, LiveKeyOutcome::Forward(_)),
            "bare {k:?} is the agent's: {outcome:?}"
        );
        press(&mut log, &mut session, &mut sw, leader());
        let outcome = press(&mut log, &mut session, &mut sw, k);
        assert_eq!(
            outcome,
            LiveKeyOutcome::Operation(operation),
            "leader {k:?} runs {operation:?}"
        );
    }

    // The recorder loop runs the operation on the native view model: the
    // recorded-changes command opens the modal.
    assert!(!session.native().changes_modal_open());
    session.native_mut().run_operation(KeyboardOperation::ShowRecordedChanges);
    assert!(session.native().changes_modal_open());

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    let entries: Vec<_> = session.palette().unwrap().entries().into_iter().cloned().collect();
    log.line(format!("entries: {entries:#?}"));
    for (operation, keys) in [
        (
            KeyboardOperation::ShowRecordedChanges,
            "Ctrl+6 Ctrl+Shift+S",
        ),
        (KeyboardOperation::ScrollUpThreeLines, "Ctrl+6 Ctrl+Up"),
        (KeyboardOperation::ScrollDownThreeLines, "Ctrl+6 Ctrl+Down"),
    ] {
        let entry = entries
            .iter()
            .find(|e| e.operation == operation)
            .unwrap_or_else(|| panic!("the palette lists {operation:?}: {entries:#?}"));
        assert_eq!(entry.keys, keys, "{entry:?}");
    }
}

/// Every command the palette lists runs from it: Enter on each one yields the
/// command (or, for the session's own commands, its effect), never a key for
/// the agent.
#[test]
fn lrk_palette_runs_every_listed_command() {
    let mut log = TestLog::new("lrk_palette_runs_every_listed_command");
    let mut sw = RecordingSwitch::default();
    let listed: Vec<KeyboardOperation> = {
        let mut session = live_session(Settings::default());
        press(&mut log, &mut session, &mut sw, leader());
        press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
        session.palette().unwrap().entries().iter().map(|e| e.operation).collect()
    };
    for (index, operation) in listed.iter().enumerate() {
        let mut session = live_session(Settings::default());
        press(&mut log, &mut session, &mut sw, leader());
        press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
        for _ in 0..index {
            press(&mut log, &mut session, &mut sw, key(KeyCode::Down));
        }
        assert_eq!(
            session.palette().unwrap().selected().map(|e| e.operation),
            Some(*operation)
        );
        let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Enter));
        assert!(
            !matches!(outcome, LiveKeyOutcome::Forward(_)),
            "{operation:?} from the palette must not write to the agent: {outcome:?}"
        );
        assert!(
            session.palette().is_none(),
            "{operation:?} closes the palette"
        );
    }
}

// ---------------------------------------------------------------------------
// LRK-AREQ5: the status row's width budget
// ---------------------------------------------------------------------------

fn footer_at(session: &mut SwitchableSession, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
    session.render(&mut terminal).unwrap();
    let buffer = terminal.backend().buffer();
    let mut row = String::new();
    for x in 0..width {
        row.push_str(buffer.cell((x, HEIGHT - 1)).unwrap().symbol());
    }
    row.trim_end().to_string()
}

/// A live session whose status row carries every indicator: halts, recorded
/// changes and their disk use, and `N% ctx`. The agent printed more than
/// a screen, which adds no scroll position to the row
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ2).
fn busy_live_session() -> SwitchableSession {
    let mut session = live_session(Settings::default());
    for i in 0..300 {
        session.feed_pty_bytes(format!("line {i}\r\n").as_bytes());
    }
    session.native_mut().set_snapshot_count(3);
    session
}

/// At 160 columns, without the inbox segment, the status row shows every
/// indicator, `N% ctx` and the leader caption, and never a scroll position
/// (SVSB-AREQ2). Narrowing column by column follows
/// `specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow"
/// (SVSB-AREQ14): the caption shortens to `<leader> …` before any indicator
/// takes a compact form, and is shown exactly while a leader command (New
/// conversation, All shortcuts, the switch by its post-leader key) is: it drops with the last of them and does
/// not come back. The exact rows are pinned by `status_row_layout.rs`.
#[test]
fn lrk_status_row_keeps_every_indicator_at_160_columns() {
    let mut log = TestLog::new("lrk_status_row_keeps_every_indicator_at_160_columns");
    let mut session = busy_live_session();
    let indicators = ["halts prevented", "changes recorded", " MB", "% ctx"];
    let shows_indicators = |row: &str| indicators.iter().all(|i| row.contains(i));
    let row = footer_at(&mut session, 160);
    log.line(format!("160: {row:?}"));
    assert!(shows_indicators(&row), "160: {row:?}");
    assert!(
        row.trim_start().starts_with("Ctrl+6 then key"),
        "160: {row:?}"
    );

    let mut saw_short_caption = false;
    let mut caption_gone = false;
    for width in (30..=160).rev() {
        let row = footer_at(&mut session, width);
        log.line(format!("{width}: {row:?}"));
        for gone in ["\u{2195}", "/300"] {
            assert!(!row.contains(gone), "{width}: `{gone}` in {row:?}");
        }
        let full_caption = row.trim_start().starts_with("Ctrl+6 then key");
        let short_caption = row.trim_start().starts_with("Ctrl+6 \u{2026}");
        if full_caption {
            assert!(
                shows_indicators(&row) && !saw_short_caption,
                "{width}: nothing narrows before the caption: {row:?}"
            );
        }
        saw_short_caption |= short_caption;
        let leader_command = row.contains("New conversation")
            || row.contains("All shortcuts")
            || row.contains("AH TUI");
        assert_eq!(
            full_caption || short_caption,
            leader_command,
            "{width}: the caption is shown exactly while a leader command is: {row:?}"
        );
        if caption_gone {
            assert!(
                !leader_command,
                "{width}: the caption does not come back as the row narrows: {row:?}"
            );
        }
        caption_gone |= !leader_command;
    }
    assert!(saw_short_caption && caption_gone);
}

/// A session run with `--fs-snapshots disable` is not offered the
/// recorded-changes command (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1):
/// the palette does not list it, the leader followed by its key runs nothing
/// (and not the search, whose `Ctrl+S` the key also matches), and the row
/// shows no changes segment.
#[test]
fn lrk_recorded_changes_are_not_offered_without_snapshots() {
    use ah_tui::view_model::FsSnapshotMode;
    let mut log = TestLog::new("lrk_recorded_changes_are_not_offered_without_snapshots");
    let mut session = live_session(Settings::default());
    session.set_fs_snapshot_mode(FsSnapshotMode::Disabled);
    let mut sw = RecordingSwitch::default();

    let row = footer(&mut session);
    log.line(format!("row: {row:?}"));
    assert!(row.contains("halts prevented"), "{row:?}");
    assert!(!row.contains(" changes"), "{row:?}");

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(
        &mut log,
        &mut session,
        &mut sw,
        KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
    );
    assert_eq!(
        outcome,
        LiveKeyOutcome::Consumed,
        "leader Ctrl+Shift+S runs nothing"
    );

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    let ops: Vec<_> = session.palette().unwrap().entries().iter().map(|e| e.operation).collect();
    assert!(
        !ops.contains(&KeyboardOperation::ShowRecordedChanges),
        "{ops:?}"
    );
    assert!(
        ops.contains(&KeyboardOperation::IncrementalSearchForward),
        "{ops:?}"
    );

    // The recorder loop running the operation anyway opens nothing.
    session.native_mut().run_operation(KeyboardOperation::ShowRecordedChanges);
    assert!(!session.native().changes_modal_open());
}

/// A paste while the palette is open goes into its search, one after the
/// leader ends leader mode and is dropped; otherwise the recorder handles it
/// as before (it is the agent's).
#[test]
fn lrk_paste_goes_to_the_palette_search_or_is_dropped_after_the_leader() {
    let mut log =
        TestLog::new("lrk_paste_goes_to_the_palette_search_or_is_dropped_after_the_leader");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();

    assert!(
        !session.handle_live_paste("echo hi\n"),
        "no leader: the agent's"
    );

    press(&mut log, &mut session, &mut sw, leader());
    assert!(
        session.handle_live_paste("echo hi\n"),
        "after the leader: dropped"
    );
    assert!(!session.leader_pending(), "a paste ends leader mode");
    assert!(session.palette().is_none());

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    assert!(session.handle_live_paste("close\r\nsession"));
    let palette = session.palette().expect("the palette stays open");
    assert_eq!(palette.query(), "close  session");
    assert_eq!(
        palette.selected().map(|e| e.operation),
        Some(KeyboardOperation::CloseSessionToDashboard)
    );
}

/// In the Agent Activity view keys are Agent Harbor's already, so a follower
/// acts as the bare key does there (it drives the Activity view, not the
/// hidden native view), the leader twice writes nothing, leader F10 still
/// closes the session, and a native-view command run from the palette shows
/// the native view first.
#[test]
fn lrk_leader_in_the_activity_view_acts_as_the_bare_key() {
    let mut log = TestLog::new("lrk_leader_in_the_activity_view_acts_as_the_bare_key");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::F(4)));
    assert!(session.active().is_activity());

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::PageUp));
    assert!(
        !matches!(
            outcome,
            LiveKeyOutcome::Operation(_) | LiveKeyOutcome::Forward(_)
        ),
        "leader PgUp drives the Activity view: {outcome:?}"
    );
    assert!(session.active().is_activity());

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, leader());
    assert_eq!(
        outcome,
        LiveKeyOutcome::Consumed,
        "nothing reaches the agent"
    );

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(10)));
    assert_eq!(
        outcome,
        LiveKeyOutcome::Operation(KeyboardOperation::CloseSessionToDashboard)
    );

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    assert!(
        session.palette().is_some(),
        "leader ? opens the palette here too"
    );
    type_text(&mut log, &mut session, &mut sw, "recorded changes");
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Enter));
    assert_eq!(
        outcome,
        LiveKeyOutcome::Operation(KeyboardOperation::ShowRecordedChanges)
    );
    assert!(
        session.active().is_native(),
        "the native view's command shows the native view"
    );
    assert!(sw.ops.is_empty(), "{:?}", sw.ops);
}

// ---------------------------------------------------------------------------
// LRK-AREQ2: every spelling of the leader, presses only, mnemonic followers
// ---------------------------------------------------------------------------

/// A key event of `kind`.
fn key_of_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
    KeyEvent::new_with_kind(code, modifiers, kind)
}

/// Press `leader` in a fresh native live session and report whether it
/// entered leader mode without reaching the agent.
fn enters_leader_mode(log: &mut TestLog, leader: KeyEvent) -> bool {
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    let outcome = press(log, &mut session, &mut sw, leader);
    assert!(
        forwarded(&outcome).is_none(),
        "{leader:?} must not reach the agent: {outcome:?}"
    );
    session.leader_pending()
}

/// The legacy byte 0x1E, as crossterm decodes it: `Char('6')` with Control.
#[test]
fn lrk_leader_spelling_raw_byte_as_ctrl_6() {
    let mut log = TestLog::new("lrk_leader_spelling_raw_byte_as_ctrl_6");
    let leader = KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL);
    assert!(enters_leader_mode(&mut log, leader));
}

/// The kitty keyboard protocol's `Ctrl+^` (`CSI 94;5u`): `Char('^')` with
/// Control.
#[test]
fn lrk_leader_spelling_ctrl_caret() {
    let mut log = TestLog::new("lrk_leader_spelling_ctrl_caret");
    let leader = KeyEvent::new(KeyCode::Char('^'), KeyModifiers::CONTROL);
    assert!(enters_leader_mode(&mut log, leader));
}

/// `Ctrl+Shift+6` where only the shifted form arrives (`CSI 54;6u`,
/// `CSI 27;6;54~`): `Char('6')` with Control and Shift.
#[test]
fn lrk_leader_spelling_ctrl_shift_6() {
    let mut log = TestLog::new("lrk_leader_spelling_ctrl_shift_6");
    let leader = KeyEvent::new(
        KeyCode::Char('6'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert!(enters_leader_mode(&mut log, leader));
}

/// The shifted key reported as the character it types (`CSI 27;6;94~`):
/// `Char('^')` with Control and Shift.
#[test]
fn lrk_leader_spelling_ctrl_shift_caret() {
    let mut log = TestLog::new("lrk_leader_spelling_ctrl_shift_caret");
    let leader = KeyEvent::new(
        KeyCode::Char('^'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert!(enters_leader_mode(&mut log, leader));
}

/// Negative controls: a bare `6` or `^`, or `Alt+6`, is not the leader and
/// reaches the agent.
#[test]
fn lrk_leader_spelling_needs_control() {
    let mut log = TestLog::new("lrk_leader_spelling_needs_control");
    for other in [
        key(KeyCode::Char('6')),
        key(KeyCode::Char('^')),
        KeyEvent::new(KeyCode::Char('6'), KeyModifiers::ALT),
    ] {
        let mut session = live_session(Settings::default());
        let mut sw = RecordingSwitch::default();
        let outcome = press(&mut log, &mut session, &mut sw, other);
        assert!(forwarded(&outcome).is_some(), "{other:?}: {outcome:?}");
        assert!(!session.leader_pending(), "{other:?}");
    }
}

/// LRK-AREQ2 negative control: the leader's release (the recorder enables
/// release reporting) does not enter leader mode, and neither does an
/// auto-repeat; a repeat while leader mode is on keeps it on and writes no
/// leader to the agent, so the next press is still the follower.
#[test]
fn lrk_leader_release_and_repeat_do_not_enter_leader_mode() {
    let mut log = TestLog::new("lrk_leader_release_and_repeat_do_not_enter_leader_mode");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    let leader_code = KeyCode::Char('6');
    let ctrl = KeyModifiers::CONTROL;

    let outcome = press(
        &mut log,
        &mut session,
        &mut sw,
        key_of_kind(leader_code, ctrl, KeyEventKind::Release),
    );
    assert_eq!(outcome, LiveKeyOutcome::Consumed);
    assert!(!session.leader_pending(), "a release enters no leader mode");

    let outcome = press(
        &mut log,
        &mut session,
        &mut sw,
        key_of_kind(leader_code, ctrl, KeyEventKind::Repeat),
    );
    assert_eq!(outcome, LiveKeyOutcome::Consumed, "a repeat reaches no one");
    assert!(!session.leader_pending(), "a repeat enters no leader mode");

    press(&mut log, &mut session, &mut sw, leader());
    assert!(session.leader_pending());
    let outcome = press(
        &mut log,
        &mut session,
        &mut sw,
        key_of_kind(leader_code, ctrl, KeyEventKind::Repeat),
    );
    assert_eq!(
        outcome,
        LiveKeyOutcome::Consumed,
        "a held leader writes no 0x1E to the agent"
    );
    assert!(session.leader_pending(), "leader mode stays on");
    press(
        &mut log,
        &mut session,
        &mut sw,
        key_of_kind(leader_code, ctrl, KeyEventKind::Release),
    );
    assert!(session.leader_pending(), "the release ends nothing");
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Tab));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
}

/// LRK-AREQ2: leader `h` opens the command palette, as leader `?` does; a
/// bare `h` is the agent's.
#[test]
fn lrk_follower_h_opens_the_command_palette() {
    let mut log = TestLog::new("lrk_follower_h_opens_the_command_palette");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('h')));
    assert_eq!(
        forwarded(&outcome),
        Some(&b"h"[..]),
        "a bare h is the agent's"
    );
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('h')));
    assert_eq!(outcome, LiveKeyOutcome::Consumed);
    assert!(session.palette().is_some(), "leader h opened the palette");
}

/// LRK-AREQ2, LRK-AREQ6: leader `Tab` switches to the AH TUI, and from the
/// Agent Activity view back to the agent's terminal; leader `F4` still does
/// the same. A bare `Tab` is the agent's, and leader `t` no longer switches
/// (it opens the workspace terminal).
#[test]
fn lrk_follower_tab_switches_to_the_ah_tui() {
    let mut log = TestLog::new("lrk_follower_tab_switches_to_the_ah_tui");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Tab));
    assert_eq!(
        forwarded(&outcome),
        Some(&b"\t"[..]),
        "a bare Tab is the agent's"
    );
    assert!(session.active().is_native());

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Tab));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(
        session.active().is_activity(),
        "leader Tab showed the AH TUI"
    );

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Tab));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(session.active().is_native(), "leader Tab returned");

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(4)));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(session.active().is_activity(), "leader F4 still switches");
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::F(4)));
    assert!(matches!(outcome, LiveKeyOutcome::Toggled), "{outcome:?}");
    assert!(session.active().is_native(), "leader F4 returned");

    // Negative control: leader `t` is the workspace terminal's now.
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('t')));
    assert_eq!(outcome, LiveKeyOutcome::Consumed);
    assert!(session.active().is_native(), "leader t does not switch");
    assert!(sw.ops.is_empty(), "{:?}", sw.ops);
}

/// LRK-AREQ3: in the Agent Activity view the mnemonic followers act as in
/// the native view: leader `c` and leader `$` open their popups, leader `h`
/// the palette.
#[test]
fn lrk_mnemonic_followers_act_in_the_activity_view() {
    let mut log = TestLog::new("lrk_mnemonic_followers_act_in_the_activity_view");
    let mut session = live_session(Settings::default());
    let mut sw = RecordingSwitch::default();
    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Tab));
    assert!(session.active().is_activity());

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('c')));
    assert!(
        session.context_popup_open(),
        "leader c over the Activity view"
    );
    press(&mut log, &mut session, &mut sw, key(KeyCode::Esc));

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('$')));
    assert!(session.cost_popup_open(), "leader $ over the Activity view");
    press(&mut log, &mut session, &mut sw, key(KeyCode::Esc));

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('h')));
    assert!(
        session.palette().is_some(),
        "leader h over the Activity view"
    );
    assert!(session.active().is_activity());
}

/// LRK-AREQ2 / SVSB § Segments: the caption and the palette name the form the
/// host delivers. The recorder passes `LeaderForm::detect()`; a host that
/// takes `Ctrl+6` for itself shows `Ctrl+Shift+6`, and both forms are the
/// leader everywhere.
#[test]
fn lrk_caption_names_the_hosts_leader_form() {
    use ah_tui::live_keys::LeaderForm;
    let mut log = TestLog::new("lrk_caption_names_the_hosts_leader_form");
    for (term_program, os, caption, palette_keys) in [
        (Some("tmux"), "linux", "Ctrl+6 then key", "Ctrl+6 Tab"),
        (
            Some("Apple_Terminal"),
            "macos",
            "Ctrl+Shift+6 then key",
            "Ctrl+Shift+6 Tab",
        ),
        (
            Some("vscode"),
            "linux",
            "Ctrl+Shift+6 then key",
            "Ctrl+Shift+6 Tab",
        ),
    ] {
        let mut session = live_session(Settings::default());
        let mut sw = RecordingSwitch::default();
        session.set_leader_form(LeaderForm::for_host(term_program, os));
        let idle = footer(&mut session);
        log.line(format!("{term_program:?} {os}: {idle:?}"));
        assert!(
            idle.trim_start().starts_with(caption),
            "{term_program:?} on {os}: {idle:?}"
        );
        let shifted = KeyEvent::new(
            KeyCode::Char('6'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        press(&mut log, &mut session, &mut sw, shifted);
        press(&mut log, &mut session, &mut sw, key(KeyCode::Char('h')));
        let toggle = session
            .palette()
            .expect("palette")
            .entries()
            .into_iter()
            .find(|e| e.operation == KeyboardOperation::ToggleAgentActivityUi)
            .map(|e| e.keys.clone());
        assert_eq!(toggle.as_deref(), Some(palette_keys));
    }
}

// ---------------------------------------------------------------------------
// TWT-AREQ2: the workspace tools behind the leader (`t`, `g`, `e`)
// ---------------------------------------------------------------------------

/// A recording fake of the `WorkspaceTools` port (justified in the header):
/// it says which tools are configured and records every call.
#[derive(Clone, Default)]
struct RecordingTools {
    configured: Vec<WorkspaceTool>,
    calls: Arc<Mutex<Vec<(WorkspaceTool, ToolOpening)>>>,
}

impl RecordingTools {
    fn with(configured: &[WorkspaceTool]) -> Self {
        Self {
            configured: configured.to_vec(),
            ..Self::default()
        }
    }

    fn calls(&self) -> Vec<(WorkspaceTool, ToolOpening)> {
        self.calls.lock().unwrap().clone()
    }
}

impl WorkspaceTools for RecordingTools {
    fn is_configured(&self, tool: WorkspaceTool) -> bool {
        self.configured.contains(&tool)
    }

    fn open(
        &mut self,
        tool: WorkspaceTool,
        opening: ToolOpening,
    ) -> Result<ah_tui::workspace_tools::ToolOpened, ah_tui::workspace_tools::WorkspaceToolError>
    {
        self.calls.lock().unwrap().push((tool, opening));
        Ok(ah_tui::workspace_tools::ToolOpened::Placed)
    }
}

/// A live session whose workspace tools are `tools`.
fn live_session_with_tools(tools: &RecordingTools) -> SwitchableSession {
    let mut session = live_session(Settings::default());
    session.set_workspace_tools(Box::new(tools.clone()));
    session
}

/// The follower keys of the three tools, with the tool each opens.
const TOOL_KEYS: [(char, WorkspaceTool); 3] = [
    ('t', WorkspaceTool::Terminal),
    ('g', WorkspaceTool::Changes),
    ('e', WorkspaceTool::Editor),
];

/// TWT-AREQ2, LRK-AREQ2: leader `t` (and `g`, `e`) asks the port to open, or
/// focus, the terminal (the changes viewer, the editor) and writes nothing to
/// the agent's PTY, over either view; the view does not change. Negative
/// control: a bare `t`, `g` or `e` reaches the agent and calls no tool.
#[test]
fn lrk_follower_t_opens_the_workspace_terminal() {
    let mut log = TestLog::new("lrk_follower_t_opens_the_workspace_terminal");
    let tools = RecordingTools::with(&WorkspaceTool::ALL);
    let mut session = live_session_with_tools(&tools);
    let mut sw = RecordingSwitch::default();

    // Negative control: bare keys are the agent's and open nothing.
    for (c, _) in TOOL_KEYS {
        let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char(c)));
        let mut typed = [0u8; 4];
        assert_eq!(
            forwarded(&outcome),
            Some(c.encode_utf8(&mut typed).as_bytes()),
            "a bare {c} is the agent's: {outcome:?}"
        );
    }
    assert!(tools.calls().is_empty(), "{:?}", tools.calls());

    let mut expected = Vec::new();
    for (c, tool) in TOOL_KEYS {
        press(&mut log, &mut session, &mut sw, leader());
        let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char(c)));
        assert_eq!(
            outcome,
            LiveKeyOutcome::Consumed,
            "leader {c} writes nothing to the agent"
        );
        assert!(!session.leader_pending());
        assert!(session.active().is_native(), "leader {c} keeps the view");
        expected.push((tool, ToolOpening::OpenOrFocus));
        assert_eq!(tools.calls(), expected, "leader {c}");
    }

    // The followers act the same over the Agent Activity view.
    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Tab));
    assert!(session.active().is_activity());
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('e')));
    assert_eq!(outcome, LiveKeyOutcome::Consumed);
    assert!(session.active().is_activity());
    expected.push((WorkspaceTool::Editor, ToolOpening::OpenOrFocus));
    assert_eq!(tools.calls(), expected);
    assert!(sw.ops.is_empty(), "{:?}", sw.ops);
}

/// TWT-AREQ2: a tool with no command configured is not handed to the port;
/// its key says it is not configured and names the key to set
/// (`workspace-tools.changes` for the changes viewer), in the status row.
#[test]
fn lrk_unconfigured_tool_reports_the_key_to_set() {
    let mut log = TestLog::new("lrk_unconfigured_tool_reports_the_key_to_set");
    let tools = RecordingTools::with(&[WorkspaceTool::Terminal, WorkspaceTool::Editor]);
    let mut session = live_session_with_tools(&tools);
    let mut sw = RecordingSwitch::default();

    let idle = footer(&mut session);
    log.line(format!("idle: {idle:?}"));
    assert!(!idle.contains("not configured"), "{idle:?}");

    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('g')));
    assert_eq!(
        outcome,
        LiveKeyOutcome::Consumed,
        "nothing reaches the agent"
    );
    assert!(tools.calls().is_empty(), "{:?}", tools.calls());
    let row = footer(&mut session);
    log.line(format!("after leader g: {row:?}"));
    assert!(
        row.contains("Changes viewer not configured: set workspace-tools.changes"),
        "{row:?}"
    );

    // A configured tool opens and reports nothing.
    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('t')));
    assert_eq!(
        tools.calls(),
        vec![(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus)]
    );

    // The live recorder's default port configures nothing: every tool says
    // so, the terminal's naming `workspace-tools.terminal`.
    let mut default = live_session(Settings::default());
    press(&mut log, &mut default, &mut sw, leader());
    press(&mut log, &mut default, &mut sw, key(KeyCode::Char('t')));
    let row = footer(&mut default);
    log.line(format!("default, after leader t: {row:?}"));
    assert!(
        row.contains("Terminal not configured: set workspace-tools.terminal"),
        "{row:?}"
    );
}

/// A multiplexer that opens windows and whose `tag_pane` fails or succeeds
/// as asked (justified in the header). It counts the windows it opened.
#[derive(Clone, Default)]
struct MarkingMux {
    marking_fails: bool,
    windows: Arc<Mutex<usize>>,
    tags: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl ah_mux_core::Multiplexer for MarkingMux {
    fn id(&self) -> &'static str {
        "marking-fake"
    }
    fn is_available(&self) -> bool {
        true
    }
    fn version(&self) -> Option<String> {
        None
    }
    fn open_window(
        &self,
        _opts: &ah_mux_core::WindowOptions,
    ) -> Result<ah_mux_core::WindowId, ah_mux_core::MuxError> {
        let mut windows = self.windows.lock().unwrap();
        *windows += 1;
        Ok(format!("w{windows}"))
    }
    fn split_pane(
        &self,
        _window: Option<&ah_mux_core::WindowId>,
        _target: Option<&ah_mux_core::PaneId>,
        _dir: ah_mux_core::SplitDirection,
        _percent: Option<u8>,
        _opts: &ah_mux_core::CommandOptions,
        _initial_cmd: Option<&str>,
    ) -> Result<ah_mux_core::PaneId, ah_mux_core::MuxError> {
        Err(ah_mux_core::MuxError::NotAvailable("marking-fake"))
    }
    fn run_command(
        &self,
        _: &ah_mux_core::PaneId,
        _: &str,
        _: &ah_mux_core::CommandOptions,
    ) -> Result<(), ah_mux_core::MuxError> {
        Ok(())
    }
    fn focus_window(&self, _: &ah_mux_core::WindowId) -> Result<(), ah_mux_core::MuxError> {
        Ok(())
    }
    fn focus_pane(&self, _: &ah_mux_core::PaneId) -> Result<(), ah_mux_core::MuxError> {
        Ok(())
    }
    fn list_windows(
        &self,
        _: Option<&str>,
    ) -> Result<Vec<ah_mux_core::WindowId>, ah_mux_core::MuxError> {
        Ok(Vec::new())
    }
    fn list_panes(
        &self,
        window: &ah_mux_core::WindowId,
    ) -> Result<Vec<ah_mux_core::PaneId>, ah_mux_core::MuxError> {
        Ok(vec![format!("{window}.0")])
    }
    fn tag_pane(
        &self,
        pane: &ah_mux_core::PaneId,
        key: &str,
        value: &str,
    ) -> Result<(), ah_mux_core::MuxError> {
        if self.marking_fails {
            return Err(ah_mux_core::MuxError::CommandFailed(
                "marking-fake: the pane option was refused".to_string(),
            ));
        }
        self.tags.lock().unwrap().push((pane.clone(), key.into(), value.into()));
        Ok(())
    }
    fn find_tagged_panes(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Vec<ah_mux_core::TaggedPane>, ah_mux_core::MuxError> {
        Ok(self
            .tags
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, k, v)| k == key && v == value)
            .map(|(pane, _, _)| ah_mux_core::TaggedPane {
                window: pane.split('.').next().unwrap_or_default().to_string(),
                pane: pane.clone(),
            })
            .collect())
    }
}

/// A live session whose port is the production `SessionWorkspaceTools`
/// placing tools in new windows of `mux`.
fn live_session_placing_in(mux: &MarkingMux) -> SwitchableSession {
    let keys: ah_config_types::workspace_tools::WorkspaceToolsKeys =
        serde_json::from_value(serde_json::json!({ "workspace-tools": { "terminal": "bash -l" } }))
            .expect("keys");
    let port = ah_tui::workspace_tools::SessionWorkspaceTools::new(
        keys.resolve("/bin/sh"),
        ah_tui::workspace_tools::ToolSession {
            session_id: "s-1".to_string(),
            workspace: PathBuf::from("/work"),
            editor: "vi".to_string(),
            ah: PathBuf::from("/opt/ah"),
        },
        ah_tui::workspace_tools::ToolTarget::Multiplexer(Box::new(mux.clone())),
        ah_domain_types::SplitMode::Auto,
    );
    let mut session = live_session(Settings::default());
    session.set_workspace_tools(Box::new(port));
    session
}

/// TWT-AREQ2 (operator decision 2026-12-03): a tool that opened but whose
/// pane could not be marked runs, and the status row says briefly that it
/// opened but cannot be refocused; its key then opens another. Negative
/// control: a pane that was marked says nothing, and the key focuses it.
#[test]
fn lrk_tool_whose_pane_cannot_be_marked_says_it_cannot_be_refocused() {
    let mut log = TestLog::new("lrk_tool_whose_pane_cannot_be_marked_says_it_cannot_be_refocused");
    let notice = "Terminal opened, but cannot be refocused";
    let mut sw = RecordingSwitch::default();

    let failing = MarkingMux {
        marking_fails: true,
        ..MarkingMux::default()
    };
    let mut session = live_session_placing_in(&failing);
    press(&mut log, &mut session, &mut sw, leader());
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('t')));
    assert_eq!(outcome, LiveKeyOutcome::Consumed);
    assert_eq!(*failing.windows.lock().unwrap(), 1, "the tool opened");
    let row = footer(&mut session);
    log.line(format!("marking failed: {row:?}"));
    assert!(row.contains(notice), "{row:?}");
    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('t')));
    assert_eq!(
        *failing.windows.lock().unwrap(),
        2,
        "the unmarked tool is not found again: the key opens another"
    );

    let marking = MarkingMux::default();
    let mut session = live_session_placing_in(&marking);
    for _ in 0..2 {
        press(&mut log, &mut session, &mut sw, leader());
        press(&mut log, &mut session, &mut sw, key(KeyCode::Char('t')));
    }
    assert_eq!(
        *marking.windows.lock().unwrap(),
        1,
        "a marked tool is focused, not opened again"
    );
    let row = footer(&mut session);
    log.line(format!("marked: {row:?}"));
    assert!(!row.contains("cannot be refocused"), "{row:?}");
}

/// `specs/Session-Viewer-Status-Bar.md` § Leader mode: the leader-mode row
/// shows `Tab Switch to AH TUI` and, after `F6 Views`, the followers of the
/// configured tools only, in the spec's order (`t Shell`, `g Changes`,
/// `e Editor`), before `PgUp/PgDn Scroll` and `Esc Cancel`.
#[test]
fn lrk_leader_row_lists_configured_tools() {
    let mut log = TestLog::new("lrk_leader_row_lists_configured_tools");
    // Wide enough for every follower and the version item.
    const WIDE: u16 = 220;
    let in_order = |row: &str, items: &[&str]| {
        let mut at = 0;
        for item in items {
            let found = row[at..]
                .find(item)
                .unwrap_or_else(|| panic!("the row lists `{item}` in order: {row:?}"));
            at += found + item.len();
        }
    };
    let mut sw = RecordingSwitch::default();

    let cases: [(&[WorkspaceTool], &[&str], &[&str]); 3] = [
        (
            &[WorkspaceTool::Terminal, WorkspaceTool::Editor],
            &["t Shell", "e Editor"],
            &["g Changes"],
        ),
        (
            &WorkspaceTool::ALL,
            &["t Shell", "g Changes", "e Editor"],
            &[],
        ),
        (&[], &[], &["t Shell", "g Changes", "e Editor"]),
    ];
    for (configured, listed, absent) in cases {
        let tools = RecordingTools::with(configured);
        let mut session = live_session_with_tools(&tools);
        press(&mut log, &mut session, &mut sw, leader());
        let row = footer_at(&mut session, WIDE);
        log.line(format!("{configured:?}: {row:?}"));
        let mut items = vec![
            "h All commands",
            "Tab Switch to AH TUI",
            "c Context",
            "$ Cost",
            "F10 Close session",
            "F6 Views",
        ];
        items.extend_from_slice(listed);
        items.extend_from_slice(&["PgUp/PgDn Scroll", "Esc Cancel"]);
        in_order(&row, &items);
        for item in absent {
            assert!(!row.contains(item), "{configured:?}: `{item}` in {row:?}");
        }
        assert!(!row.contains("t Switch"), "{row:?}");
        assert!(tools.calls().is_empty(), "listing opens nothing");
    }
}

/// TWT-AREQ2, LRK-AREQ4: the palette lists each tool's open-or-focus command
/// by its follower and "Open another terminal" / "Open another changes
/// viewer" / "Open another editor" with no key; Enter on one of the latter
/// asks the port to open another instance.
#[test]
fn lrk_palette_lists_open_another_tool_commands() {
    let mut log = TestLog::new("lrk_palette_lists_open_another_tool_commands");
    let mut sw = RecordingSwitch::default();
    let cases = [
        (
            "Open another terminal",
            KeyboardOperation::OpenNewWorkspaceTerminal,
            WorkspaceTool::Terminal,
        ),
        (
            "Open another changes viewer",
            KeyboardOperation::OpenNewWorkspaceChanges,
            WorkspaceTool::Changes,
        ),
        (
            "Open another editor",
            KeyboardOperation::OpenNewWorkspaceEditor,
            WorkspaceTool::Editor,
        ),
    ];
    for (name, operation, tool) in cases {
        let tools = RecordingTools::with(&WorkspaceTool::ALL);
        let mut session = live_session_with_tools(&tools);
        press(&mut log, &mut session, &mut sw, leader());
        press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
        let entries: Vec<_> = session.palette().unwrap().entries().into_iter().cloned().collect();
        log.line(format!("entries: {entries:#?}"));
        let entry = entries
            .iter()
            .find(|e| e.operation == operation)
            .unwrap_or_else(|| panic!("the palette lists {name}: {entries:#?}"));
        assert_eq!(entry.name, name);
        assert_eq!(entry.keys, "", "{name} has no default key");
        let open = entries
            .iter()
            .find(|e| e.operation == tool.open_operation())
            .unwrap_or_else(|| panic!("the palette lists {tool:?}'s key: {entries:#?}"));
        let follower = TOOL_KEYS.iter().find(|(_, t)| *t == tool).map(|(c, _)| *c).unwrap();
        assert_eq!(open.keys, format!("Ctrl+6 {follower}"));
        let screen = render(&mut session);
        assert!(screen.contains(name), "{name} is drawn:\n{screen}");

        type_text(&mut log, &mut session, &mut sw, name);
        assert_eq!(
            session.palette().unwrap().selected().map(|e| e.operation),
            Some(operation),
            "the search selects {name}"
        );
        let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Enter));
        assert_eq!(
            outcome,
            LiveKeyOutcome::Consumed,
            "nothing reaches the agent"
        );
        assert!(session.palette().is_none(), "Enter closes the palette");
        assert_eq!(tools.calls(), vec![(tool, ToolOpening::OpenNew)], "{name}");
    }
}

/// A fake of the `WorkspaceTools` port that, like the real one without an
/// external multiplexer, asks the viewer to host every tool itself
/// (`ToolOpened::InViewer`), each a long `sleep` in the viewer's own pane, and
/// records the calls. A fake for the same reason as `RecordingTools`: what is
/// under test is the viewer's side (hosting, focusing, routing keys); the
/// port's own decision is pinned in `ah_tui::workspace_tools`'s unit tests.
#[derive(Clone, Default)]
struct HostingTools {
    calls: Arc<Mutex<Vec<(WorkspaceTool, ToolOpening)>>>,
}

impl WorkspaceTools for HostingTools {
    fn is_configured(&self, _tool: WorkspaceTool) -> bool {
        true
    }

    fn open(
        &mut self,
        tool: WorkspaceTool,
        opening: ToolOpening,
    ) -> Result<ah_tui::workspace_tools::ToolOpened, ah_tui::workspace_tools::WorkspaceToolError>
    {
        self.calls.lock().unwrap().push((tool, opening));
        Ok(ah_tui::workspace_tools::ToolOpened::InViewer(
            ah_tui::workspace_tools::HostedTool {
                tool,
                title: tool.label().to_string(),
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "exec sleep 60".to_string()],
                split_mode: ah_domain_types::SplitMode::None,
            },
        ))
    }
}

/// TWT-AREQ2 with no external multiplexer: leader `t` hosts the terminal as
/// a full-screen view of the viewer, listed by the view switcher and shown,
/// and the keys typed then are the tool's, not the agent's; leader `t` again
/// shows that view and asks the port for nothing; the palette's "Open
/// another terminal" asks the port again and hosts a second view.
///
/// Negative control: before any tool is open the same bare key is the
/// agent's.
#[test]
fn hosted_workspace_tool_is_focused_again_and_open_new_hosts_another() {
    let mut log = TestLog::new("hosted_workspace_tool_is_focused_again_and_open_new_hosts_another");
    let tools = HostingTools::default();
    let mut session = live_session(Settings::default());
    session.set_workspace_tools(Box::new(tools.clone()));
    let mut sw = RecordingSwitch::default();

    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('x')));
    assert_eq!(
        forwarded(&outcome),
        Some(&b"x"[..]),
        "no tool yet: the agent's"
    );
    let views = session.switcher().len();

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('t')));
    assert_eq!(
        *tools.calls.lock().unwrap(),
        vec![(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus)]
    );
    assert_eq!(
        session.switcher().len(),
        views + 1,
        "the tool is a view of its own"
    );
    assert_eq!(
        session.switcher().current_label(),
        "Shell",
        "and the one shown"
    );
    assert!(
        session.has_interactive_focus(),
        "its pane runs and has the keys"
    );
    let outcome = press(&mut log, &mut session, &mut sw, key(KeyCode::Char('x')));
    assert_eq!(outcome, LiveKeyOutcome::Consumed, "the key is the tool's");

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('t')));
    assert_eq!(
        tools.calls.lock().unwrap().len(),
        1,
        "the open tool is shown, not reopened"
    );
    assert_eq!(session.switcher().len(), views + 1);

    press(&mut log, &mut session, &mut sw, leader());
    press(&mut log, &mut session, &mut sw, key(KeyCode::Char('?')));
    type_text(&mut log, &mut session, &mut sw, "another terminal");
    press(&mut log, &mut session, &mut sw, key(KeyCode::Enter));
    assert_eq!(
        *tools.calls.lock().unwrap(),
        vec![
            (WorkspaceTool::Terminal, ToolOpening::OpenOrFocus),
            (WorkspaceTool::Terminal, ToolOpening::OpenNew)
        ]
    );
    assert_eq!(
        session.switcher().len(),
        views + 2,
        "a second hosted terminal"
    );
}
