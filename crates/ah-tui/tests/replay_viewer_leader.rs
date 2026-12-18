// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `.ahr` replay viewer's leader (`specs/ah-agent-record.md` §6.0.5
//! LRK-AREQ9; `specs/Session-Viewer-Status-Bar.md` § Layout, § Leader mode,
//! § The version item, § Click targets and mouse).
//!
//! Layer: the replay viewer's real key and mouse routing (`ReplayViewer`,
//! which `ViewerEventLoop` drives on the real terminal) over a recording the
//! recorder's writer produced and `replay_ahr_file` read back, built by the
//! functions `ah agent replay --viewer` runs and drawn on ratatui's
//! `TestBackend` (`tests/support/replay_fixture.rs`). The keys are the
//! events crossterm reports for each spelling of the leader, as
//! `live_recorder_leader_decoding.rs` decodes them from a real
//! pseudo-terminal. The version popup's daemon is a PID file path where none
//! exists, so opening it asks no daemon of this host.
//!
//! One double: the `tools` chips' test gives the viewer `RecordingTools`, a
//! fake of the `WorkspaceTools` port (`ah_tui::workspace_tools`), which is
//! the boundary between the viewer and how a tool is started (the
//! `[workspace-tools]` configuration and `ah session run`, the TUI Workspace
//! Tools plan's M3). It answers which tools are configured and records the
//! openings asked of it; what is checked is the viewer's side: the chips it
//! draws and what a click or a key asks the port for.
//!
//! Vacuity guards: every test asserts that leader mode is off and the
//! ordinary row (with its caption) is drawn before the leader, then the
//! exact row text after it; each popup case asserts its title in the drawn
//! frame.

#[path = "support/replay_fixture.rs"]
mod replay_fixture;

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_tui::live_keys::LeaderForm;
use ah_tui::settings::Settings;
use ah_tui::view::status_bar::{Gutter, GutterSetting};
use ah_tui::view::status_popup::StatusPopupKind;
use ah_tui::workspace_tools::{ToolOpening, WorkspaceTool, WorkspaceToolError, WorkspaceTools};
use ah_tui::{ReplayKeyOutcome, ReplayViewer};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use replay_fixture::{DEV_ITEM, DEV_LINE, Recording, record_args, write_recording};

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

/// The frame's height: the recording's 24 rows and the status row.
const HEIGHT: u16 = 25;

/// The leader caption: the `{leader}` widget and the default template's text
/// after it (SVSB-AREQ20).
const CAPTION: &str = "Ctrl+6 then";
const ROW_FOLLOWERS: &str = "c Context   $ Cost   Esc Cancel";

/// A replay viewer over a recording of 200 lines of output (more than the
/// screen holds, so the view scrolls) from a `claude` launch, with the
/// status-row gutter `gutter`.
struct Fixture {
    viewer: ReplayViewer,
    config: ah_tui::ViewerConfig,
    _dir: tempfile::TempDir,
}

impl Fixture {
    /// The viewer as `ah agent replay --viewer` opens it.
    async fn opened(gutter: u16) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session.ahr");
        let launch = record_args("claude", Some("9.8.7-fixture"));
        write_recording(
            &path,
            &Recording {
                lines: 200,
                launch: Some(&launch),
                events: &[],
            },
        );
        let settings = Settings {
            status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(gutter))),
            ..Settings::default()
        };
        let (viewer, config) = replay_fixture::replay_viewer(
            &path,
            &settings,
            Some(DEV_LINE),
            dir.path().join("no-daemon.pid"),
        )
        .await;
        Self {
            viewer,
            config,
            _dir: dir,
        }
    }

    /// [`Self::opened`] with the instruction overlay the viewer opens with
    /// closed (`replay_fixture::close_startup_overlay`), so the leader and the
    /// bare keys reach the viewer.
    async fn new(gutter: u16) -> Self {
        let mut fixture = Self::opened(gutter).await;
        replay_fixture::close_startup_overlay(&mut fixture.viewer);
        // The loop's pass before its next frame: with the overlay closed the
        // view follows the recording's end.
        fixture.follow();
        fixture
    }

    /// What `ViewerEventLoop` does before every frame: keep the scroll
    /// position following the end while it does.
    fn follow(&mut self) {
        ah_tui::viewer::update_row_metadata_with_autofollow(
            self.viewer.view_model_mut(),
            &self.config,
        );
    }

    fn draw(&mut self, width: u16) -> Buffer {
        self.follow();
        let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
        terminal.draw(|frame| self.viewer.render(frame)).expect("draw");
        terminal.backend().buffer().clone()
    }

    fn status_row(&mut self, width: u16) -> String {
        row_text(&self.draw(width), HEIGHT - 1)
    }

    fn key(&mut self, key: KeyEvent) -> ReplayKeyOutcome {
        self.viewer.handle_key(key)
    }

    fn click(&mut self, column: u16, row: u16) {
        self.viewer.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    fn popup_kind(&self) -> Option<StatusPopupKind> {
        self.viewer.status_popup().map(|popup| popup.kind().clone())
    }

    /// The ordinary row with its caption is drawn and leader mode is off:
    /// every test starts from this.
    fn assert_ordinary(&mut self, width: u16) {
        assert!(!self.viewer.leader_pending(), "leader mode is off");
        let row = self.status_row(width);
        assert!(
            [CAPTION, "Ctrl+6 \u{2026}"]
                .iter()
                .any(|caption| row.trim_start().starts_with(caption)),
            "the ordinary row starts with the caption (SVSB-AREQ14): {row:?}"
        );
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn kind(event: KeyEvent, kind: KeyEventKind) -> KeyEvent {
    KeyEvent {
        kind,
        state: KeyEventState::NONE,
        ..event
    }
}

/// Every key event crossterm reports for the leader
/// (`live_recorder_leader_decoding.rs`): the raw byte 0x1E, `CSI 54;5u` and
/// `CSI 27;5;54~` as `Ctrl+6`; `CSI 54;6u` and `CSI 27;6;54~` as
/// `Ctrl+Shift+6`; `CSI 94;5u`, `CSI 54:94;6u` and `CSI 27;5;94~` as
/// `Ctrl+^`; and `Ctrl+Shift+^`, which a terminal reporting the shifted key
/// with its modifier sends.
fn leader_spellings() -> Vec<(&'static str, KeyEvent)> {
    let ctrl = KeyModifiers::CONTROL;
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    vec![
        ("Ctrl+6", with(KeyCode::Char('6'), ctrl)),
        ("Ctrl+Shift+6", with(KeyCode::Char('6'), ctrl_shift)),
        ("Ctrl+^", with(KeyCode::Char('^'), ctrl)),
        ("Ctrl+Shift+^", with(KeyCode::Char('^'), ctrl_shift)),
    ]
}

fn leader() -> KeyEvent {
    with(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect()
}

/// The popup's title, as the frame draws it in its top border.
fn drawn_title(fixture: &mut Fixture, width: u16) -> String {
    let buffer = fixture.draw(width);
    let layout = fixture
        .viewer
        .status_popup()
        .and_then(|popup| popup.layout())
        .expect("the popup is drawn");
    let rect = layout.rect;
    (rect.x + 1..rect.x + rect.width - 1)
        .map(|x| buffer[(x, rect.y)].symbol())
        .collect::<String>()
        .split('\u{2500}')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The leader-mode row a `width`-column screen with gutter `gutter` shows:
/// the followers from the left gutter, the version item ending in the column
/// before the right gutter.
fn expected_leader_row(width: u16, gutter: u16) -> String {
    let item = format!("Agent Harbor {DEV_ITEM}");
    let width = usize::from(width);
    let gutter = usize::from(gutter);
    let blank = width - 2 * gutter - ROW_FOLLOWERS.len() - item.len();
    format!(
        "{g}{ROW_FOLLOWERS}{}{item}{g}",
        " ".repeat(blank),
        g = " ".repeat(gutter)
    )
}

// ---------------------------------------------------------------------------
// The leader
// ---------------------------------------------------------------------------

/// Every spelling of the leader enters leader mode, and the row becomes the
/// replay viewer's leader-mode row.
#[tokio::test]
async fn each_leader_spelling_enters_leader_mode() {
    let mut log = TestLog::new("each_leader_spelling_enters_leader_mode");
    for (name, spelling) in leader_spellings() {
        let mut fx = Fixture::new(2).await;
        fx.assert_ordinary(120);
        assert_eq!(fx.key(spelling), ReplayKeyOutcome::Taken, "{name}");
        assert!(fx.viewer.leader_pending(), "{name} enters leader mode");
        let row = fx.status_row(120);
        log.line(format!("{name}: {row:?}"));
        assert_eq!(row, expected_leader_row(120, 2), "{name}");
    }
}

/// The leader-mode row reads `c Context   $ Cost   Esc Cancel` from the left
/// gutter and ends in `Agent Harbor <version>` in its last column before the
/// right gutter, at 120 and 80 columns with gutters 0, 2 and 4.
#[tokio::test]
async fn the_leader_mode_row_lists_context_cost_and_the_version_item() {
    let mut log = TestLog::new("the_leader_mode_row_lists_context_cost_and_the_version_item");
    for gutter in [0u16, 2, 4] {
        let mut fx = Fixture::new(gutter).await;
        for width in [120u16, 80] {
            fx.assert_ordinary(width);
            fx.key(leader());
            let row = fx.status_row(width);
            log.line(format!("{width} cols, gutter {gutter}: {row:?}"));
            assert_eq!(row, expected_leader_row(width, gutter));
            let item_column = row.find("Agent Harbor").expect("the version item");
            let item = format!("Agent Harbor {DEV_ITEM}");
            assert_eq!(
                item_column,
                usize::from(width) - usize::from(gutter) - item.len(),
                "the item's first column at {width} cols, gutter {gutter}"
            );
            assert_eq!(fx.key(key(KeyCode::Esc)), ReplayKeyOutcome::Taken);
        }
    }
}

/// `c`, `$` and `v` (`V` too, and `$` reported with Shift) after the leader
/// open the context breakdown, the cost popup and the version popup, and
/// end leader mode. A bare `c`, `$` or `v` opens nothing.
#[tokio::test]
async fn the_followers_open_their_popups() {
    let cases = [
        (
            key(KeyCode::Char('c')),
            StatusPopupKind::ContextBreakdown,
            "Context",
        ),
        (
            key(KeyCode::Char('$')),
            StatusPopupKind::Cost,
            "Session cost",
        ),
        (
            with(KeyCode::Char('$'), KeyModifiers::SHIFT),
            StatusPopupKind::Cost,
            "Session cost",
        ),
        (
            key(KeyCode::Char('v')),
            StatusPopupKind::Version,
            "Versions",
        ),
        (
            with(KeyCode::Char('V'), KeyModifiers::SHIFT),
            StatusPopupKind::Version,
            "Versions",
        ),
    ];
    for (follower, kind, title) in cases {
        let mut fx = Fixture::new(2).await;
        fx.assert_ordinary(120);
        // Bare, the follower opens nothing.
        assert_eq!(fx.key(follower), ReplayKeyOutcome::View, "{follower:?}");
        assert_eq!(fx.popup_kind(), None, "bare {follower:?} opened a popup");
        fx.key(leader());
        assert!(fx.viewer.leader_pending());
        assert_eq!(fx.key(follower), ReplayKeyOutcome::Taken, "{follower:?}");
        assert!(!fx.viewer.leader_pending(), "{follower:?} ends leader mode");
        assert_eq!(fx.popup_kind(), Some(kind), "{follower:?}");
        assert_eq!(drawn_title(&mut fx, 120), title, "{follower:?}");
    }
}

/// `Esc` leaves leader mode without arming the exit confirmation; the leader
/// again, the live recorder's other followers (`h`, `?`, `a`, `Tab`, `t`,
/// `g`, `e`) and commands, and the viewer's own keys leave it and are
/// discarded: leader `q` does not quit, leader `/` starts no search, leader
/// `i` opens no overlay.
#[tokio::test]
async fn esc_and_other_keys_leave_leader_mode() {
    let mut fx = Fixture::new(2).await;
    fx.assert_ordinary(120);
    fx.key(leader());
    assert_eq!(fx.key(key(KeyCode::Esc)), ReplayKeyOutcome::Taken);
    assert!(!fx.viewer.leader_pending());
    assert!(
        !fx.viewer.view_model().exit_confirmation_armed,
        "Esc after the leader armed the exit confirmation"
    );
    assert!(fx.status_row(120).trim_start().starts_with(CAPTION));

    let discarded = [
        leader(),
        key(KeyCode::Char('h')),
        key(KeyCode::Char('?')),
        key(KeyCode::Char('a')),
        // The switch to the AH TUI and the workspace tools' followers
        // (LRK-AREQ9): a replay opens no tool from the keyboard.
        key(KeyCode::Tab),
        key(KeyCode::Char('t')),
        key(KeyCode::Char('g')),
        key(KeyCode::Char('e')),
        key(KeyCode::F(4)),
        key(KeyCode::F(10)),
        key(KeyCode::F(6)),
        key(KeyCode::Char('q')),
        key(KeyCode::Char('/')),
        key(KeyCode::Char('i')),
        key(KeyCode::Up),
        key(KeyCode::PageUp),
    ];
    for other in discarded {
        let mut fx = Fixture::new(2).await;
        fx.assert_ordinary(120);
        let offset = fx.viewer.view_model().scroll_offset;
        fx.key(leader());
        assert_eq!(fx.key(other), ReplayKeyOutcome::Taken, "{other:?}");
        let vm = fx.viewer.view_model();
        assert!(!fx.viewer.leader_pending(), "{other:?} left leader mode");
        assert_eq!(fx.popup_kind(), None, "{other:?} opened a popup");
        assert!(vm.search_state.is_none(), "{other:?} started a search");
        assert!(!vm.task_entry_visible, "{other:?} opened the overlay");
        assert_eq!(vm.scroll_offset, offset, "{other:?} scrolled the view");
        assert!(!vm.exit_confirmation_armed);
        assert!(fx.status_row(120).trim_start().starts_with(CAPTION));
    }
}

/// The ordinary row starts with the caption naming the leader (SVSB-AREQ14), in its narrow
/// forms on a narrow row and as `Ctrl+Shift+6` where the host takes
/// `Ctrl+6`; a click on it enters leader mode, and a click on the version
/// item of the leader-mode row ends leader mode and opens the version popup.
#[tokio::test]
async fn the_caption_names_the_leader_and_a_click_enters_leader_mode() {
    let mut log = TestLog::new("the_caption_names_the_leader_and_a_click_enters_leader_mode");
    let mut fx = Fixture::new(2).await;
    let row = fx.status_row(120);
    assert!(row.starts_with(&format!("  {CAPTION} ")), "{row:?}");
    // The narrow forms, as the row narrows.
    let mut forms = Vec::new();
    for width in (10..=120).rev() {
        let row = fx.status_row(width);
        let form = [CAPTION, "Ctrl+6 \u{2026}"]
            .into_iter()
            .find(|form| row.trim_start().starts_with(form));
        if let Some(form) = form {
            if forms.last() != Some(&form) {
                log.line(format!("{width}: {row:?}"));
                forms.push(form);
            }
        }
    }
    assert_eq!(forms, [CAPTION, "Ctrl+6 \u{2026}"]);
    fx.viewer.set_leader_form(LeaderForm::Shifted);
    let shifted = fx.status_row(120);
    assert!(shifted.starts_with("  Ctrl+Shift+6 then "), "{shifted:?}");
    fx.viewer.set_leader_form(LeaderForm::Plain);

    // A click on the caption enters leader mode.
    let row = fx.status_row(120);
    let caption = row.find(CAPTION).expect("the caption") as u16;
    fx.click(caption + 3, HEIGHT - 1);
    assert!(fx.viewer.leader_pending(), "a click on the caption");
    let row = fx.status_row(120);
    assert_eq!(row, expected_leader_row(120, 2));

    // A click on the version item ends it and opens the version popup.
    let item = row.find("Agent Harbor").expect("the item") as u16;
    fx.click(item + 1, HEIGHT - 1);
    assert!(
        !fx.viewer.leader_pending(),
        "the item's click ends leader mode"
    );
    assert_eq!(fx.popup_kind(), Some(StatusPopupKind::Version));
    assert_eq!(drawn_title(&mut fx, 120), "Versions");

    // The followers in the leader-mode row are no click targets.
    fx.key(key(KeyCode::Esc));
    fx.key(leader());
    let row = fx.status_row(120);
    let context = row.find("c Context").expect("the follower") as u16;
    fx.click(context + 2, HEIGHT - 1);
    assert_eq!(fx.popup_kind(), None, "a follower took a click");
}

/// The instruction overlay, a search and an open popup take the leader like
/// any key: it enters no leader mode there. The viewer opens with its
/// instruction overlay focused, which takes the leader as well
/// (issues/2026-11-17-the-replay-viewer-opens-with-its-instruction-overlay-focused-so-its-leader-does-nothing-until-esc.org).
#[tokio::test]
async fn the_overlays_take_the_leader() {
    let mut opened = Fixture::opened(2).await;
    assert!(opened.viewer.view_model().task_entry_visible);
    assert_eq!(opened.key(leader()), ReplayKeyOutcome::View);
    assert!(
        !opened.viewer.leader_pending(),
        "the startup overlay took it"
    );

    let mut fx = Fixture::new(2).await;
    fx.assert_ordinary(120);
    fx.key(key(KeyCode::Char('/')));
    assert!(fx.viewer.view_model().search_state.is_some(), "a search");
    assert_eq!(fx.key(leader()), ReplayKeyOutcome::View);
    assert!(!fx.viewer.leader_pending(), "the search took the leader");
    fx.key(key(KeyCode::Esc));
    assert!(fx.viewer.view_model().search_state.is_none());

    fx.key(key(KeyCode::Char('i')));
    assert!(fx.viewer.view_model().task_entry_visible, "the overlay");
    assert_eq!(fx.key(leader()), ReplayKeyOutcome::View);
    assert!(!fx.viewer.leader_pending(), "the overlay took the leader");
    fx.key(key(KeyCode::Esc));
    assert!(!fx.viewer.view_model().task_entry_visible);

    fx.key(leader());
    fx.key(key(KeyCode::Char('c')));
    assert_eq!(fx.popup_kind(), Some(StatusPopupKind::ContextBreakdown));
    assert_eq!(fx.key(leader()), ReplayKeyOutcome::Taken);
    assert!(!fx.viewer.leader_pending(), "the popup took the leader");
    assert_eq!(fx.popup_kind(), Some(StatusPopupKind::ContextBreakdown));
}

/// A release and an auto-repeat of the leader, in each spelling, enter no
/// leader mode, and a `c` after them is a bare `c` that opens nothing. A
/// held leader's auto-repeat in leader mode keeps it.
#[tokio::test]
async fn a_leader_release_does_not_enter_leader_mode() {
    for (name, spelling) in leader_spellings() {
        // Vacuity guard: the press of the same event enters leader mode.
        let mut fx = Fixture::new(2).await;
        fx.assert_ordinary(120);
        fx.key(spelling);
        assert!(fx.viewer.leader_pending(), "{name}: the press");
        assert_eq!(
            fx.key(kind(spelling, KeyEventKind::Repeat)),
            ReplayKeyOutcome::Taken
        );
        assert!(fx.viewer.leader_pending(), "{name}: the repeat keeps it");
        fx.key(key(KeyCode::Char('c')));
        assert_eq!(fx.popup_kind(), Some(StatusPopupKind::ContextBreakdown));

        for event_kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            let mut fx = Fixture::new(2).await;
            fx.assert_ordinary(120);
            assert_eq!(
                fx.key(kind(spelling, event_kind)),
                ReplayKeyOutcome::Taken,
                "{name} {event_kind:?}"
            );
            assert!(!fx.viewer.leader_pending(), "{name} {event_kind:?}");
            assert_eq!(fx.key(key(KeyCode::Char('c'))), ReplayKeyOutcome::View);
            assert_eq!(fx.popup_kind(), None, "{name} {event_kind:?} then c");
        }
    }
}

/// With the leader in place the viewer's own keys act bare as before: `/`
/// starts a search, `[` and `]` step its results, `Up` and `PgUp` scroll
/// the view, `i` opens the instruction overlay, `Esc` arms the exit
/// confirmation and a second `Esc` quits, and `q` quits. After the leader
/// the same keys change none of that.
#[tokio::test]
async fn the_bare_keys_still_act_without_the_leader() {
    let mut fx = Fixture::new(2).await;
    fx.assert_ordinary(120);

    let bottom = fx.viewer.view_model().scroll_offset;
    assert_eq!(fx.key(key(KeyCode::Up)), ReplayKeyOutcome::View);
    let up = fx.viewer.view_model().scroll_offset;
    assert!(up < bottom, "Up scrolls: {up:?} from {bottom:?}");
    assert_eq!(fx.key(key(KeyCode::PageUp)), ReplayKeyOutcome::View);
    let page = fx.viewer.view_model().scroll_offset;
    assert!(page < up, "PgUp scrolls: {page:?} from {up:?}");

    assert_eq!(fx.key(key(KeyCode::Char('/'))), ReplayKeyOutcome::View);
    assert!(fx.viewer.view_model().search_state.is_some(), "/ searches");
    // The viewer finds no results itself yet (`update_search`), so the
    // search is given three to step through.
    if let Some(search) = fx.viewer.view_model_mut().search_state.as_mut() {
        search.results = vec![3, 7, 11];
    }
    let current = |fx: &Fixture| {
        fx.viewer.view_model().search_state.as_ref().map(|search| search.current_result)
    };
    fx.key(key(KeyCode::Char(']')));
    assert_eq!(current(&fx), Some(1), "] steps forward");
    fx.key(key(KeyCode::Char('[')));
    assert_eq!(current(&fx), Some(0), "[ steps back");
    fx.key(key(KeyCode::Esc));
    assert!(fx.viewer.view_model().search_state.is_none());

    assert_eq!(fx.key(key(KeyCode::Char('i'))), ReplayKeyOutcome::View);
    assert!(
        fx.viewer.view_model().task_entry_visible,
        "i opens the overlay"
    );
    fx.key(key(KeyCode::Esc));
    assert!(!fx.viewer.view_model().task_entry_visible);
    // Closing the overlay's Esc armed the exit confirmation, as before.
    fx.key(key(KeyCode::Char('x')));
    assert!(!fx.viewer.view_model().exit_confirmation_armed);

    assert_eq!(fx.key(key(KeyCode::Esc)), ReplayKeyOutcome::View);
    assert!(fx.viewer.view_model().exit_confirmation_armed, "Esc arms");
    assert_eq!(fx.key(key(KeyCode::Esc)), ReplayKeyOutcome::Quit);

    let mut fx = Fixture::new(2).await;
    assert_eq!(fx.key(key(KeyCode::Char('q'))), ReplayKeyOutcome::Quit);

    // Negative control: the same keys after the leader change nothing.
    let mut fx = Fixture::new(2).await;
    let offset = fx.viewer.view_model().scroll_offset;
    for code in [
        KeyCode::Up,
        KeyCode::PageUp,
        KeyCode::Char('/'),
        KeyCode::Char('i'),
        KeyCode::Esc,
        KeyCode::Char('q'),
    ] {
        fx.key(leader());
        assert_eq!(fx.key(key(code)), ReplayKeyOutcome::Taken, "{code:?}");
        let vm = fx.viewer.view_model();
        assert_eq!(vm.scroll_offset, offset, "leader {code:?}");
        assert!(vm.search_state.is_none(), "leader {code:?}");
        assert!(!vm.task_entry_visible, "leader {code:?}");
        assert!(!vm.exit_confirmation_armed, "leader {code:?}");
    }
}

// ---------------------------------------------------------------------------
// The `tools` chips (SVSB-AREQ13)
// ---------------------------------------------------------------------------

/// A recording fake of the `WorkspaceTools` port (justified in the header).
#[derive(Clone, Default)]
struct RecordingTools {
    configured: Vec<WorkspaceTool>,
    calls: Arc<Mutex<Vec<(WorkspaceTool, ToolOpening)>>>,
}

impl RecordingTools {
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
    ) -> Result<ah_tui::workspace_tools::ToolOpened, WorkspaceToolError> {
        self.calls.lock().unwrap().push((tool, opening));
        Ok(ah_tui::workspace_tools::ToolOpened::Placed)
    }
}

/// The replay viewer's leader opens only its popups (LRK-AREQ9), so its
/// `tools` chips carry no keys: the row's right group reads `Shell  Editor`
/// before the caption for the two configured tools (SVSB-AREQ13), and a
/// click on `Editor` opens (or focuses) the editor. Leader `e` still opens
/// nothing (LRK-AREQ9), and a click between the chips nothing either.
///
/// Negative control: before any tool is configured the row has no chip and
/// a click where `Editor` is drawn later asks for nothing.
#[tokio::test]
async fn the_tools_chips_carry_no_keys_and_a_click_opens_the_tool() {
    let mut log = TestLog::new("the_tools_chips_carry_no_keys_and_a_click_opens_the_tool");
    let mut fx = Fixture::new(2).await;
    fx.assert_ordinary(120);
    let bare = fx.status_row(120);
    log.line(format!("nothing configured: {bare:?}"));
    assert!(
        !bare.contains("Shell") && !bare.contains("Editor"),
        "{bare:?}"
    );

    let tools = RecordingTools {
        configured: vec![WorkspaceTool::Terminal, WorkspaceTool::Editor],
        ..RecordingTools::default()
    };
    fx.viewer.set_workspace_tools(Box::new(tools.clone()));
    let row = fx.status_row(120);
    log.line(format!("terminal and editor: {row:?}"));
    assert!(
        row.starts_with(&format!(
            "  {CAPTION} ? All shortcuts \u{2022} Shell  Editor "
        )),
        "the chips, keyless, after the caption and All shortcuts (SVSB-AREQ14): {row:?}"
    );
    assert!(
        !row.contains("t Shell") && !row.contains("e Editor"),
        "{row:?}"
    );

    // Columns, not byte offsets: the row holds multi-byte glyphs (`•`).
    let column_of = |needle: &str| -> u16 {
        let at = row.find(needle).unwrap_or_else(|| panic!("`{needle}` in {row:?}"));
        u16::try_from(row[..at].chars().count()).expect("a column")
    };
    let editor = column_of("Editor");

    // Leader `e` is discarded in a replay (LRK-AREQ9).
    fx.key(leader());
    fx.key(key(KeyCode::Char('e')));
    assert!(tools.calls().is_empty(), "leader e: {:?}", tools.calls());
    fx.assert_ordinary(120);

    // A click between the chips, then on `Editor`.
    let shell_end = column_of("Shell") + "Shell".len() as u16;
    for column in shell_end..editor {
        fx.click(column, HEIGHT - 1);
    }
    assert!(
        tools.calls().is_empty(),
        "between the chips: {:?}",
        tools.calls()
    );
    fx.click(editor + 1, HEIGHT - 1);
    assert_eq!(
        tools.calls(),
        vec![(WorkspaceTool::Editor, ToolOpening::OpenOrFocus)]
    );
    assert!(!fx.viewer.leader_pending());
    assert_eq!(fx.popup_kind(), None, "a chip opens no popup");
}
