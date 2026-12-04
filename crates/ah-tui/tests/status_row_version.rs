// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version item at the right end of the live recorder's leader-mode row,
//! and the routes to the version popup (`specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ12, § Leader mode, § The version item, § Click targets and mouse;
//! `specs/ah-agent-record.md` §6.0.5 LRK-AREQ2, the `v` follower).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`), driven through its real key and
//! mouse routers and drawn on ratatui's `TestBackend`. Nothing is mocked: the
//! stand-ins are the terminal (`TestBackend`) and the terminal-mode switch
//! (`NoSwitch`; the live recorder never changes modes). The version popup's
//! daemon is a PID file that names no daemon, so opening the popup asks
//! nothing of the developer's real daemon; its content is tested in
//! `status_row_version_popup.rs`.
//!
//! Vacuity guards: every width asserts the whole row's text, worked out here
//! from the gutter, the follower list the spec gives and the item's forms,
//! and the item's first column; every route asserts that leader mode is off
//! and that the popup's title `Versions` is drawn.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::TerminalState;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, LiveKeyOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::status_bar::{Gutter, GutterSetting};
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui::view_model::version_popup::{LocalVersion, VersionSources};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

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
            let _ = writeln!(io::stderr(), "log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// The live recorder never changes terminal modes.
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

const HEIGHT: u16 = 30;

/// A development build's version line, as `ah --version` prints it.
const DEV_LINE: &str =
    "0.6.17-dev+a1b2c3d.status-bar (debug, 2026-11-15, channel dev, checkout 0123456789ab)";

/// The followers the leader-mode row lists, in order, with the default keymap
/// (§ Leader mode).
const FOLLOWERS: [&str; 8] = [
    "h All commands",
    "Tab Switch to AH TUI",
    "c Context",
    "$ Cost",
    "F10 Close session",
    "F6 Views",
    "PgUp/PgDn Scroll",
    "Esc Cancel",
];

fn make_native(settings: &Settings, width: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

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
        "status-row-version",
        None,
        &Theme::default(),
    );
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            HEIGHT, width, 1_000,
        ))),
        width,
        HEIGHT,
        deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

/// A live recorder session with a fixed gutter of `gutter` at both ends,
/// handed the version line `line`, whose popup asks a daemon that does not
/// run (`no_daemon`, a PID file that does not exist).
fn live_session(gutter: u16, line: &str, no_daemon: &tempfile::TempDir) -> SwitchableSession {
    let settings = Settings {
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(gutter))),
        ..Settings::default()
    };
    let activity = AgentSessionViewModel::new(
        "status-row-version",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::for_live_recording(
        make_native(&settings, 120),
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
    );
    session.set_version_sources(VersionSources {
        local: Some(LocalVersion::from_version_line(line)),
        daemon_pid_file: Some(no_daemon.path().join("server.pid")),
        agent_software: Some(ah_domain_types::AgentSoftware::Claude),
        agent_version: Some("2.1.312".to_string()),
        ..VersionSources::default()
    });
    session
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// What crossterm reports for byte 0x1E (`Ctrl+^` / `Ctrl+6`), the leader.
fn leader() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

fn press(session: &mut SwitchableSession, key: KeyEvent) -> LiveKeyOutcome {
    session.handle_live_key(key, false, &mut NoSwitch).expect("key")
}

fn click(session: &mut SwitchableSession, column: u16, row: u16) {
    session
        .handle_live_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
            ah_tui::live_mouse::AgentMouseTracking::default(),
            &mut NoSwitch,
        )
        .expect("mouse");
}

fn draw(session: &mut SwitchableSession, width: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    terminal.backend().buffer().clone()
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect()
}

fn status_row(session: &mut SwitchableSession, width: u16) -> String {
    row_text(&draw(session, width), HEIGHT - 1)
}

/// The leader-mode row the spec gives for a `width`-column screen with a
/// gutter of `gutter` at both ends and the version item's version `version`
/// (§ The version item): the item laid out first, `Agent Harbor <version>`
/// or `<version>` or nothing, its last column before the right gutter; the
/// followers from the left gutter to three columns before it, cut at whole
/// items. Returns the row and the item's first column (`None` when not
/// drawn).
fn expected_row(width: usize, gutter: usize, version: &str) -> (String, Option<usize>) {
    let room = width - 2 * gutter;
    let full = format!("Agent Harbor {version}");
    let item = [full.as_str(), version].into_iter().find(|form| form.chars().count() <= room);
    let item_width = item.map_or(0, |form| form.chars().count());
    let follower_room = match item {
        Some(_) => room.saturating_sub(item_width + 3),
        None => room,
    };
    let mut followers = String::new();
    for follower in FOLLOWERS {
        let candidate = if followers.is_empty() {
            follower.to_string()
        } else {
            format!("{followers}   {follower}")
        };
        if candidate.chars().count() > follower_room {
            break;
        }
        followers = candidate;
    }
    let pad = room - followers.chars().count() - item_width;
    let row = format!(
        "{g}{followers}{pad}{item}{g}",
        g = " ".repeat(gutter),
        pad = " ".repeat(pad),
        item = item.unwrap_or("")
    );
    (row, item.map(|_| gutter + room - item_width))
}

/// The open popup is the version popup and its title is drawn.
fn version_popup_drawn(session: &mut SwitchableSession, width: u16) -> Result<(), String> {
    if !session.version_popup_open() {
        return Err("the version popup is not open".to_string());
    }
    let buffer = draw(session, width);
    let layout = session
        .status_popup()
        .and_then(|popup| popup.layout())
        .ok_or("the popup was never drawn")?;
    let r = layout.rect;
    let title: String = (r.x + 1..r.x + 11).map(|x| buffer[(x, r.y)].symbol()).collect();
    if title != " Versions " {
        return Err(format!("the top border reads {title:?}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Place and truncation
// ---------------------------------------------------------------------------

/// At 120 and 80 columns, with gutters 0, 2 and 4, the leader-mode row ends
/// in `Agent Harbor 0.6.17-dev`, its last column the one before the right
/// gutter, and the followers are cut from the right before it. The build
/// metadata of `0.6.17-dev+a1b2c3d.status-bar` is not drawn.
#[test]
fn the_version_item_ends_the_leader_mode_row_at_the_right_gutter() {
    let mut log = TestLog::new("the_version_item_ends_the_leader_mode_row_at_the_right_gutter");
    let no_daemon = tempfile::tempdir().expect("tempdir");
    for gutter in [0u16, 2, 4] {
        let mut session = live_session(gutter, DEV_LINE, &no_daemon);
        assert_eq!(press(&mut session, leader()), LiveKeyOutcome::Consumed);
        assert!(session.leader_pending());
        for width in [120u16, 80] {
            let row = status_row(&mut session, width);
            log.line(format!("gutter {gutter}, width {width}: {row:?}"));
            let (expected, first) = expected_row(width.into(), gutter.into(), "0.6.17-dev");
            assert_eq!(row, expected, "gutter {gutter}, width {width}");
            let first = first.expect("the full form fits");
            assert_eq!(
                row.find("Agent Harbor 0.6.17-dev"),
                Some(first),
                "gutter {gutter}, width {width}: the item's first column"
            );
            assert_eq!(
                first + "Agent Harbor 0.6.17-dev".len(),
                usize::from(width - gutter)
            );
            assert!(!row.contains('+') && !row.contains("a1b2c3d"), "{row:?}");
            // Followers were cut to make room for it (vacuity: at 80 columns
            // not every follower fits beside the item).
            if width == 80 {
                assert!(!row.contains("Esc Cancel"), "{row:?}");
                assert!(row.contains("h All commands"), "{row:?}");
            }
        }
    }
}

/// The spec's own example: a release build at 80 columns with a gutter of 2
/// reads `h All commands   Tab Switch to AH TUI   c Context` and, at the right
/// end, `Agent Harbor 0.6.17`.
#[test]
fn the_specs_80_column_example() {
    let no_daemon = tempfile::tempdir().expect("tempdir");
    let mut session = live_session(2, "0.6.17 (channel release)", &no_daemon);
    press(&mut session, leader());
    let row = status_row(&mut session, 80);
    let left = "  h All commands   Tab Switch to AH TUI   c Context";
    let right = "Agent Harbor 0.6.17  ";
    assert_eq!(
        row,
        format!("{left}{}{right}", " ".repeat(80 - left.len() - right.len()))
    );
}

/// A row narrower than the full form with its gutters reads the bare
/// version; one narrower than that draws no item, and the followers fill the
/// row. The version is never cut.
#[test]
fn a_narrow_row_drops_the_prefix_then_the_whole_item() {
    let mut log = TestLog::new("a_narrow_row_drops_the_prefix_then_the_whole_item");
    let no_daemon = tempfile::tempdir().expect("tempdir");
    let mut session = live_session(2, DEV_LINE, &no_daemon);
    press(&mut session, leader());
    // `Agent Harbor 0.6.17-dev` with its gutters is 27 columns.
    let row = status_row(&mut session, 27);
    log.line(format!("27: {row:?}"));
    assert_eq!(row, "  Agent Harbor 0.6.17-dev  ");
    for width in [26u16, 20, 14] {
        let row = status_row(&mut session, width);
        log.line(format!("{width}: {row:?}"));
        let (expected, first) = expected_row(width.into(), 2, "0.6.17-dev");
        assert_eq!(row, expected, "width {width}");
        assert_eq!(first, Some(usize::from(width) - 2 - 10), "width {width}");
        assert!(row.ends_with("0.6.17-dev  ") && !row.contains("Agent Harbor"));
    }
    // Narrower than the bare version with its gutters: no item, no cut
    // version.
    let row = status_row(&mut session, 13);
    log.line(format!("13: {row:?}"));
    assert_eq!(row, " ".repeat(13));

    // A version too long for the row: the item is not drawn and the
    // followers fill the row from the left gutter.
    let long = "0.6.17-dev.with.a.very.long.prerelease.tag";
    let mut session = live_session(1, &format!("{long}+abc.main"), &no_daemon);
    press(&mut session, leader());
    let row = status_row(&mut session, 40);
    log.line(format!("long, 40: {row:?}"));
    let (expected, first) = expected_row(40, 1, long);
    assert_eq!(first, None);
    assert_eq!(row, expected);
    assert!(
        row.starts_with(" h All commands   Tab Switch to AH TUI"),
        "{row:?}"
    );
    assert!(!row.contains("0.6.17"), "the version is never cut: {row:?}");
}

/// The item is drawn only in leader mode, and leaving leader mode restores
/// the ordinary row.
#[test]
fn the_item_is_drawn_only_in_leader_mode() {
    let no_daemon = tempfile::tempdir().expect("tempdir");
    let mut session = live_session(2, DEV_LINE, &no_daemon);
    let idle = status_row(&mut session, 120);
    assert!(!idle.contains("Agent Harbor"), "{idle:?}");
    press(&mut session, leader());
    assert!(status_row(&mut session, 120).contains("Agent Harbor 0.6.17-dev"));
    press(&mut session, key(KeyCode::Esc));
    let back = status_row(&mut session, 120);
    assert!(!back.contains("Agent Harbor"), "{back:?}");
    // The ordinary row is back, the caption first (SVSB-AREQ14) in the form
    // its width allows.
    assert!(
        back.starts_with("  Ctrl+6 then key  ") || back.starts_with("  Ctrl+6 \u{2026}  "),
        "{back:?}"
    );
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// A click on the item's cells ends leader mode and opens the version popup;
/// a click on a follower's cells opens nothing.
#[tokio::test]
async fn a_click_on_the_item_ends_leader_mode_and_opens_the_popup() {
    let mut log = TestLog::new("a_click_on_the_item_ends_leader_mode_and_opens_the_popup");
    let no_daemon = tempfile::tempdir().expect("tempdir");
    let mut session = live_session(2, DEV_LINE, &no_daemon);

    // A follower's cells register no click target.
    press(&mut session, leader());
    let row = status_row(&mut session, 120);
    let follower = row.find("h All commands").expect("the palette follower") as u16;
    click(&mut session, follower + 2, HEIGHT - 1);
    assert!(
        session.status_popup().is_none(),
        "a follower's click opened a popup"
    );
    assert!(
        session.palette().is_none(),
        "a follower's click opened the palette"
    );

    // The item's first and last cells.
    for offset in [0u16, 22] {
        if !session.leader_pending() {
            press(&mut session, leader());
        }
        let row = status_row(&mut session, 120);
        let first = row.find("Agent Harbor").expect("the item") as u16;
        log.line(format!("click at {}: {row:?}", first + offset));
        click(&mut session, first + offset, HEIGHT - 1);
        assert!(
            !session.leader_pending(),
            "the click did not end leader mode"
        );
        version_popup_drawn(&mut session, 120).unwrap();
        press(&mut session, key(KeyCode::Esc));
        assert!(session.status_popup().is_none());
    }
    // One column right of the item is the gutter: nothing opens.
    press(&mut session, leader());
    let row = status_row(&mut session, 120);
    let first = row.find("Agent Harbor").expect("the item") as u16;
    click(&mut session, first + 23, HEIGHT - 1);
    assert!(
        session.status_popup().is_none(),
        "a click on the gutter opened a popup"
    );
}

/// The leader then `v` opens the popup in the native and in the Agent
/// Activity view; a bare `v` reaches the agent and opens nothing.
#[tokio::test]
async fn the_v_follower_opens_the_popup_in_either_view() {
    let no_daemon = tempfile::tempdir().expect("tempdir");
    let mut session = live_session(2, DEV_LINE, &no_daemon);
    assert_eq!(
        press(&mut session, key(KeyCode::Char('v'))),
        LiveKeyOutcome::Forward(b"v".to_vec()),
        "a bare v is the agent's"
    );
    assert!(session.status_popup().is_none());

    assert_eq!(press(&mut session, leader()), LiveKeyOutcome::Consumed);
    assert_eq!(
        press(&mut session, key(KeyCode::Char('v'))),
        LiveKeyOutcome::Consumed
    );
    assert!(!session.leader_pending());
    version_popup_drawn(&mut session, 120).unwrap();
    press(&mut session, key(KeyCode::Esc));

    session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("switch");
    // Leader mode changes no row in the Activity view: no item there.
    press(&mut session, leader());
    assert!(!status_row(&mut session, 120).contains("Agent Harbor"));
    press(&mut session, key(KeyCode::Char('v')));
    version_popup_drawn(&mut session, 120).unwrap();
}

/// The command palette lists "Show the Agent Harbor versions" with
/// `Ctrl+6 v`, and running it opens the popup.
#[tokio::test]
async fn the_palette_lists_and_opens_the_versions() {
    let no_daemon = tempfile::tempdir().expect("tempdir");
    let mut session = live_session(2, DEV_LINE, &no_daemon);
    press(&mut session, leader());
    press(&mut session, key(KeyCode::Char('h')));
    let palette = session.palette().expect("the palette is open");
    let entry = palette
        .entries()
        .into_iter()
        .find(|entry| entry.name == "Show the Agent Harbor versions")
        .expect("the palette lists the versions");
    assert_eq!(entry.keys, "Ctrl+6 v");
    for c in "Show the Agent Harbor versions".chars() {
        press(&mut session, key(KeyCode::Char(c)));
    }
    press(&mut session, key(KeyCode::Enter));
    assert!(session.palette().is_none());
    version_popup_drawn(&mut session, 120).unwrap();
}
