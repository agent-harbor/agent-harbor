// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared status-row popup (`specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ11, § The shared status-row popup), tested once against every
//! status-row popup in every view that opens it.
//!
//! One table of cases runs over every (view, popup) pair: the context
//! breakdown, the cost popup, a contributed widget's panel popup and the
//! version popup, each in the live recorder's native view, its Agent
//! Activity view and the `.ahr` replay viewer (`ReplayViewer`, whose leader
//! and leader-mode row open the version popup:
//! `specs/ah-agent-record.md` §6.0.5 LRK-AREQ9). The account popup does not
//! exist yet (M7).
//! Each case builds its own view,
//! opens the popup through its real routes (a click on its segment, its
//! leader follower, the command palette), draws it on ratatui's
//! `TestBackend` and checks what the spec says of every popup: the frame,
//! the placement and its clamping, the anchor of a popup whose item is not
//! drawn, `Esc`, a click outside and inside, keyboard scrolling with its
//! markers, a resize, a screen too small to draw it, and that nothing reaches
//! the agent while it is open.
//!
//! The production chain runs end to end: the views are the real
//! `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`) and the real replay viewer
//! with its key and mouse routing, fed usage records as the recorder feeds them (the replay
//! viewer reads them from a real `.ahr` recording), and the panel popup's
//! widget comes from the real plugin host (`PluginHostSupervisor` running
//! `js-libs/plugin-host` with the `ci-status` fixture plugin) through the
//! server's `GET /api/v1/plugin/tui-frames` stream, as in
//! `status_row_contributed_widgets.rs`. The version popup's hubs are listed
//! by a real daemon control socket (`tests/support/version_daemon.rs`) whose
//! two hubs are ports nothing listens on, so their rows settle at once and
//! the content is taller than the 12-row screen. Nothing is mocked. The
//! stand-ins are
//! the terminal (a `TestBackend` instead of a TTY), the terminal-mode switch
//! (`NoSwitch`: the live recorder never changes modes) and the agent's PTY:
//! the live recorder's loop writes exactly the bytes its key and mouse
//! routers return as `Forward`, so the suite keeps every such byte as "what
//! the agent's PTY received" and reads it back.
//!
//! Vacuity guards: every case asserts the popup's title in the drawn frame,
//! so none passes on another popup or on none; each scrolling popup's
//! content is checked to be taller than the 12-row screen; and the suite
//! asserts by name that it ran every case for every (view, popup) pair.
//! Failures are collected rather than raised one at a time, so a mutation
//! of the shared popup shows exactly which cases it breaks (the negative
//! controls recorded with M15a).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use ah_recorder::TerminalState;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent, TokenUsage};
use ah_rest_server::plugin_frames::routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_tui::live_mouse::{AgentMouseEncoding, AgentMouseMode, AgentMouseTracking};
use ah_tui::settings::Settings;
use ah_tui::status_widgets::StatusWidgetHost;
use ah_tui::switchable::{
    ActiveUi, LiveKeyOutcome, LiveMouseOutcome, SwitchableSession, TerminalModeSwitch,
};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::plugin_feed::StatusWidgetFeed;
use ah_tui::view::status_bar::{Gutter, GutterSetting, StatusBarLayout};
use ah_tui::view::status_popup::{
    MORE_ABOVE_MARKER, MORE_BELOW_MARKER, PopupLayout, StatusPopup, StatusPopupKind,
};
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui::view_model::version_popup::{LocalVersion, VersionSources};
use ah_tui::{ReplayKeyOutcome, ReplayViewer};
use axum::Router;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use tokio::net::TcpListener;

#[path = "support/version_daemon.rs"]
mod version_daemon;
#[path = "support/viewer_dependencies.rs"]
mod viewer_dependencies;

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
// The table: views, popups, cases
// ---------------------------------------------------------------------------

/// The screen most cases draw on: wide enough for every segment, and 12 rows
/// tall, so every scrolling popup's content is taller than it.
const WIDTH: u16 = 120;
const HEIGHT: u16 = 12;
/// A screen tall enough to show every popup's whole content.
const TALL: u16 = 60;
/// A fixed "now": 2026-11-10 12:00:00 UTC, so the spending rate and its
/// sparkline do not move between frames.
const NOW_MS: u64 = 1_794_312_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum View {
    /// The live recorder's native view (the agent's terminal).
    LiveNative,
    /// The live recorder's Agent Activity view.
    LiveActivity,
    /// The `.ahr` replay viewer (`ReplayViewer`).
    Replay,
}

const VIEWS: [View; 3] = [View::LiveNative, View::LiveActivity, View::Replay];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Popup {
    Context,
    Cost,
    Panel,
    Version,
}

const POPUPS: [Popup; 4] = [Popup::Context, Popup::Cost, Popup::Panel, Popup::Version];

impl Popup {
    /// The title the spec gives it (the panel's from its manifest).
    fn title(self) -> &'static str {
        match self {
            Self::Context => "Context",
            Self::Cost => "Session cost",
            Self::Panel => "CI",
            Self::Version => "Versions",
        }
    }

    /// Its width, border included.
    fn width(self) -> u16 {
        match self {
            Self::Context => 48,
            Self::Cost => 56,
            Self::Panel => 60,
            Self::Version => 64,
        }
    }

    /// Whether the popup sits at the status row's right end once open: the
    /// version popup's item is drawn in leader mode only, which its click
    /// ends (§ The shared status-row popup, "The anchor").
    fn at_right_end(self) -> bool {
        self == Self::Version
    }

    /// Whether its content scrolls: the panel never does (§ Contributed
    /// widgets).
    fn scrolls(self) -> bool {
        self != Self::Panel
    }

    /// Its leader follower, when it has one.
    fn follower(self) -> Option<char> {
        match self {
            Self::Context => Some('c'),
            Self::Cost => Some('$'),
            Self::Panel => None,
            Self::Version => Some('v'),
        }
    }

    /// Its command palette entry, when it has one.
    fn palette_name(self) -> Option<&'static str> {
        match self {
            Self::Context => Some("Show the context breakdown"),
            Self::Cost => Some("Show the session cost"),
            Self::Panel => None,
            Self::Version => Some("Show the Agent Harbor versions"),
        }
    }

    fn is(self, kind: &StatusPopupKind) -> bool {
        matches!(
            (self, kind),
            (Self::Context, StatusPopupKind::ContextBreakdown)
                | (Self::Cost, StatusPopupKind::Cost)
                | (Self::Panel, StatusPopupKind::Panel { .. })
                | (Self::Version, StatusPopupKind::Version)
        )
    }

    /// Another popup's segment, for "a click outside opens nothing else".
    fn other(self) -> Self {
        match self {
            Self::Context => Self::Cost,
            Self::Cost | Self::Panel | Self::Version => Self::Context,
        }
    }

    /// The cells of its segment in the status row `row`: (first column,
    /// width), or `None` when the row does not draw it.
    fn segment(self, row: &str) -> Option<(u16, u16)> {
        let chars: Vec<char> = row.chars().collect();
        let tokens = tokens(&chars);
        let found = match self {
            Self::Context => tokens.iter().enumerate().find_map(|(index, (start, text))| {
                let next = tokens.get(index + 1).map(|(_, t)| t.as_str());
                (text.ends_with('%') && next == Some("ctx"))
                    .then(|| (*start, text.chars().count() + 4))
            }),
            Self::Cost => tokens.iter().find_map(|(start, text)| {
                ((text.starts_with('$') || text.starts_with("~$")) && !text.ends_with("/h"))
                    .then(|| (*start, text.chars().count()))
            }),
            // The widget in any of its forms: `CI 3 passed, 1 running`,
            // `CI 3/4` or `CI`.
            Self::Panel => tokens.iter().enumerate().find_map(|(index, (start, text))| {
                (text == "CI").then(|| {
                    let next = |n: usize| tokens.get(index + n).map(|(_, t)| t.as_str());
                    let last = match next(1) {
                        Some("3") if next(4) == Some("running") => index + 4,
                        Some("3/4") => index + 1,
                        _ => index,
                    };
                    let end = tokens[last].0 + tokens[last].1.chars().count();
                    (*start, end - start)
                })
            }),
            // The leader-mode row's version item: `Agent Harbor <version>`.
            Self::Version => tokens.iter().enumerate().find_map(|(index, (start, text))| {
                let next = |n: usize| tokens.get(index + n);
                (text == "Agent" && next(1).is_some_and(|(_, t)| t == "Harbor")).then(|| {
                    let (version_start, version) = next(2).expect("the version");
                    (*start, version_start + version.chars().count() - start)
                })
            }),
        };
        found.map(|(start, width)| (start as u16, width as u16))
    }
}

/// The words of a row with their first columns.
fn tokens(chars: &[char]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut current: Option<(usize, String)> = None;
    for (index, &c) in chars.iter().enumerate() {
        if c == ' ' || c == '\u{2022}' {
            if let Some(token) = current.take() {
                out.push(token);
            }
        } else {
            current.get_or_insert_with(|| (index, String::new())).1.push(c);
        }
    }
    out.extend(current);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Case {
    /// The popup opens through each of its routes.
    Routes,
    Frame,
    Placement,
    ClampRight,
    ClampLeft,
    AnchorNotDrawn,
    Esc,
    ClickOutside,
    ClickInside,
    Scroll,
    Resize,
    TooSmall,
    Focus,
}

const CASES: [Case; 13] = [
    Case::Routes,
    Case::Frame,
    Case::Placement,
    Case::ClampRight,
    Case::ClampLeft,
    Case::AnchorNotDrawn,
    Case::Esc,
    Case::ClickOutside,
    Case::ClickInside,
    Case::Scroll,
    Case::Resize,
    Case::TooSmall,
    Case::Focus,
];

type Outcome = Result<(), String>;

macro_rules! ensure {
    ($cond:expr, $($fmt:tt)+) => {
        if !$cond {
            return Err(format!($($fmt)+));
        }
    };
}

// ---------------------------------------------------------------------------
// The plugin host (as in `status_row_contributed_widgets.rs`)
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

fn host_config() -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: root.join("js-libs/plugin-host/tests/fixtures/plugins-status-widget"),
        tsx_bin: root.join("node_modules/.bin/tsx"),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_secs(60),
        backoff_max: Duration::from_secs(60),
    }
}

async fn spawn_routes() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", routes());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

// ---------------------------------------------------------------------------
// The views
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

/// Where the row puts the popups' segments: at its left end, or at its right
/// end (after the spacer), where a popup must be clamped to the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

fn settings(side: Side) -> Settings {
    let segments = "{cost} {cost-rate} {context} {ci-status.ci}";
    let template = |end: &str| match side {
        Side::Left => format!("{segments} {{spacer}} {end}"),
        Side::Right => format!("{end} {{spacer}} {segments}"),
    };
    Settings {
        status_bar_layout: StatusBarLayout {
            // The row's other widget gives up its space last (the highest
            // priority, SVSB-AREQ15), so a narrow row drops the popups'
            // segments while it still has room for a popup's title.
            template_native_live: Some(template("{leader:97}")),
            template_activity: Some(template("{switch:98}")),
            template_post_record: Some(template("{halts:99}")),
            ..StatusBarLayout::default()
        },
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(1))),
        ..Settings::default()
    }
}

fn make_native(settings: &Settings, mode: SessionViewerMode) -> SessionViewerViewModel {
    let deps = viewer_dependencies::viewer_dependencies(settings.clone());
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &deps,
        "status-row-popup",
        None,
        &Theme::default(),
    );
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            TALL, WIDTH, 1_000,
        ))),
        WIDTH,
        TALL,
        deps,
        mode,
        Theme::default(),
    )
}

/// The wire usage record of one Anthropic request (LRC-AREQ1).
fn usage(
    id: &str,
    role: &str,
    [input, read, write, output]: [u64; 4],
    completed: u64,
) -> SessionEvent {
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: role.as_bytes().to_vec(),
        model: b"claude-opus-5-5".to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(input),
            cache_read_input_tokens: Some(read),
            cache_creation_input_tokens: Some(write),
            cache_creation_ephemeral_5m_input_tokens: Some(write),
            cache_creation_ephemeral_1h_input_tokens: Some(0),
            output_tokens: Some(output),
            ..TokenUsage::default()
        })),
        source: b"remote-proxy".to_vec(),
        account: Some(b"work-api".to_vec()),
        started_at_ms: completed - 20_000,
        completed_at_ms: completed,
        ..Default::default()
    })
}

/// A session whose breakdown and cost have many rows: main turns with a
/// compaction after each pair, a subagent and an auxiliary call, so every
/// scrolling popup's content is taller than the 12-row screen.
fn usage_events() -> Vec<SessionEvent> {
    let start = NOW_MS - 20 * 60_000;
    let mut events = Vec::new();
    for n in 0..6u64 {
        let at = start + n * 3 * 60_000;
        events.push(usage(
            &format!("main-{n}a"),
            "main",
            [1_000, 20_000 + n * 9_000, 3_000, 800],
            at,
        ));
        events.push(usage(
            &format!("main-{n}b"),
            "main",
            [800, 30_000 + n * 9_000, 2_000, 600],
            at + 30_000,
        ));
        events.push(usage(
            &format!("compact-{n}"),
            "compaction",
            [300, 12_000, 0, 4_000],
            at + 60_000,
        ));
    }
    events.push(usage(
        "sub",
        "subagent",
        [3_000, 0, 9_000, 2_000],
        NOW_MS - 90_000,
    ));
    events.push(usage("aux", "auxiliary", [600, 0, 0, 20], NOW_MS - 60_000));
    events
}

/// Write a recording the way the recorder writes one: some terminal output,
/// then `events` as `AgentEvent` records.
fn write_recording(path: &Path, events: &[SessionEvent]) {
    use ah_recorder::format::{RecAgentEvent, RecData, Record, session_event_kind_tag};
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    let config = WriterConfig::default().with_brotli_quality(0);
    let mut writer = AhrWriter::create(path, config).expect("create the recording");
    writer
        .append_record(Record::Data(RecData::new(
            1,
            0,
            b"recorded output\r\n".to_vec(),
        )))
        .expect("data");
    for (index, event) in events.iter().enumerate() {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                2 + index as u64,
                index as u32,
                session_event_kind_tag(event),
                serde_json::to_vec(event).expect("event JSON"),
            )))
            .expect("agent event");
    }
    writer.finalize().expect("finalize the recording");
}

/// What the agent asks of the mouse in every live fixture: any motion, SGR,
/// so any event the recorder passed on would be forwarded.
const TRACKING: AgentMouseTracking = AgentMouseTracking {
    mode: AgentMouseMode::AnyMotion,
    encoding: AgentMouseEncoding::Sgr,
};

/// One view under test.
struct Fixture {
    live: Option<SwitchableSession>,
    replay: Option<ReplayViewer>,
    /// Every byte the live recorder would have written to the agent's PTY.
    agent: Vec<u8>,
    /// The size of the last frame.
    size: (u16, u16),
    _recording: Option<tempfile::TempDir>,
    /// The daemon the version popup lists hubs from.
    _daemon: Option<version_daemon::TestDaemon>,
}

impl Fixture {
    async fn new(view: View, side: Side, addr: std::net::SocketAddr) -> Self {
        let settings = settings(side);
        let feed = StatusWidgetHost::with_feed(StatusWidgetFeed::connect(addr, None));
        let mut fixture = match view {
            View::LiveNative | View::LiveActivity => {
                let activity = AgentSessionViewModel::new(
                    "status-row-popup",
                    Vec::new(),
                    20,
                    settings.clone(),
                    Some(viewer_dependencies::viewer_dependencies(settings.clone())),
                    Theme::default(),
                );
                let mut session = SwitchableSession::for_live_recording(
                    make_native(&settings, SessionViewerMode::LiveRecording),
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
                session.set_status_row_agent(Some(ah_domain_types::AgentSoftware::Claude));
                session.activity_mut().session_usage_mut().pin_now_ms(Some(NOW_MS));
                for event in usage_events() {
                    session.feed_contract_session_event(event);
                }
                session.set_status_widgets(feed);
                // The version popup: a development build's version line, a
                // real daemon with two stopped hubs (their rows settle at
                // once), the agent's recorded version.
                let daemon = version_daemon::TestDaemon::start(&[
                    ("hub-a", &stopped_hub_url()),
                    ("hub-b", &stopped_hub_url()),
                ]);
                session.set_version_sources(VersionSources {
                    local: Some(LocalVersion::from_version_line(
                        "0.6.17-dev+a1b2c3d.status-bar (debug, 2026-11-15, channel dev)",
                    )),
                    daemon_pid_file: Some(daemon.pid_file.clone()),
                    agent_software: Some(ah_domain_types::AgentSoftware::Claude),
                    agent_version: Some("9.8.7-fixture".to_string()),
                    ..VersionSources::default()
                });
                if view == View::LiveActivity {
                    session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("switch");
                }
                Self {
                    live: Some(session),
                    replay: None,
                    agent: Vec::new(),
                    size: (WIDTH, HEIGHT),
                    _recording: None,
                    _daemon: Some(daemon),
                }
            }
            View::Replay => {
                let dir = tempfile::tempdir().expect("tempdir");
                let path = dir.path().join("session.ahr");
                write_recording(&path, &usage_events());
                let recorded = ah_recorder::AhrReader::new(&path)
                    .and_then(|mut reader| reader.read_all_events())
                    .expect("read the recording");
                let mut usage = ah_tui::replay::recording_usage(&recorded);
                usage.pin_now_ms(Some(NOW_MS));
                let vm = make_native(&settings, SessionViewerMode::SessionReview);
                let mut viewer = ReplayViewer::new(vm, Theme::default());
                // The viewer opens with its instruction overlay focused, which
                // takes the leader; `Esc` closes it, and a key the viewer does
                // not use disarms the exit confirmation the `Esc` armed.
                viewer.handle_key(key(KeyCode::Esc));
                viewer.handle_key(key(KeyCode::Char('x')));
                assert!(!viewer.view_model().task_entry_visible);
                viewer.set_session_usage_with_settings(usage, &settings);
                viewer.context_mut().set_status_widgets(feed);
                // The version popup in a replay: the version handed to the
                // viewer, the same daemon with two stopped hubs, and the
                // recording's agent.
                let daemon = version_daemon::TestDaemon::start(&[
                    ("hub-a", &stopped_hub_url()),
                    ("hub-b", &stopped_hub_url()),
                ]);
                viewer.set_version_sources(VersionSources {
                    local: Some(LocalVersion::from_version_line(
                        "0.6.17-dev+a1b2c3d.status-bar (debug, 2026-11-15, channel dev)",
                    )),
                    daemon_pid_file: Some(daemon.pid_file.clone()),
                    agent_software: Some(ah_domain_types::AgentSoftware::Claude),
                    agent_version: Some("9.8.7-fixture".to_string()),
                    agent_pending: false,
                    replay: true,
                });
                Self {
                    live: None,
                    replay: Some(viewer),
                    agent: Vec::new(),
                    size: (WIDTH, HEIGHT),
                    _recording: Some(dir),
                    _daemon: Some(daemon),
                }
            }
        };
        // The widget's first upsert reaches the view: the row's layout does
        // not move under the cases.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            let row = fixture.status_row(WIDTH, HEIGHT);
            if Popup::Panel.segment(&row).is_some() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{view:?}: the contributed widget never showed: {row:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        fixture
    }

    /// Draw a frame of `width` x `height`.
    fn draw(&mut self, width: u16, height: u16) -> Buffer {
        self.size = (width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        if let Some(session) = self.live.as_mut() {
            session.render(&mut terminal).expect("render");
        } else if let Some(viewer) = self.replay.as_mut() {
            terminal.draw(|f| viewer.render(f)).expect("draw");
        }
        terminal.backend().buffer().clone()
    }

    fn status_row(&mut self, width: u16, height: u16) -> String {
        let buffer = self.draw(width, height);
        row_text(&buffer, height - 1)
    }

    fn popup(&self) -> Option<&StatusPopup> {
        match (&self.live, &self.replay) {
            (Some(session), _) => session.status_popup(),
            (None, Some(viewer)) => viewer.status_popup(),
            (None, None) => None,
        }
    }

    fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// A key press through the view's real key router; returns whether it
    /// reached the agent (in the replay viewer, which has none: whether it
    /// reached the view's own keys).
    fn key(&mut self, key: KeyEvent) -> bool {
        if let Some(session) = self.live.as_mut() {
            match session.handle_live_key(key, false, &mut NoSwitch).expect("key") {
                LiveKeyOutcome::Forward(bytes) => {
                    self.agent.extend_from_slice(&bytes);
                    true
                }
                _ => false,
            }
        } else if let Some(viewer) = self.replay.as_mut() {
            viewer.handle_key(key) != ReplayKeyOutcome::Taken
        } else {
            false
        }
    }

    /// A mouse event through the view's real mouse router.
    fn mouse(&mut self, event: MouseEvent) {
        if let Some(session) = self.live.as_mut() {
            if let LiveMouseOutcome::Forward(bytes) =
                session.handle_live_mouse(event, TRACKING, &mut NoSwitch).expect("mouse")
            {
                self.agent.extend_from_slice(&bytes);
            }
        } else if let Some(viewer) = self.replay.as_mut() {
            viewer.handle_mouse(event);
        }
    }

    fn click(&mut self, column: u16, row: u16) {
        self.mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
    }

    fn leader_pending(&self) -> bool {
        self.live.as_ref().is_some_and(SwitchableSession::leader_pending)
            || self.replay.as_ref().is_some_and(ReplayViewer::leader_pending)
    }

    /// Open `popup` by a click on its segment in a `width` x `height` frame.
    fn open_by_click(
        &mut self,
        popup: Popup,
        width: u16,
        height: u16,
    ) -> Result<(u16, u16), String> {
        // The version item is drawn in leader mode only.
        if popup == Popup::Version {
            self.key(leader());
        }
        let row = self.status_row(width, height);
        let (column, cells) = popup
            .segment(&row)
            .ok_or_else(|| format!("{popup:?}'s segment is not in the row {row:?}"))?;
        self.click(column, height - 1);
        Ok((column, cells))
    }

    /// Whether this view draws `popup`'s item, so a click can open it: the
    /// Agent Activity view's leader mode draws no version item (§ Leader
    /// mode).
    fn has_item(&self, popup: Popup) -> bool {
        !(popup == Popup::Version && self.live.as_ref().is_some_and(|s| s.active().is_activity()))
    }

    /// Open `popup` by its leader follower.
    fn open_by_follower(&mut self, popup: Popup) -> Outcome {
        let follower = popup.follower().ok_or("no follower")?;
        ensure!(!self.key(leader()), "the leader reached the agent");
        ensure!(
            !self.key(key(KeyCode::Char(follower))),
            "the follower reached the agent"
        );
        Ok(())
    }

    /// Open `popup` from the command palette.
    fn open_by_palette(&mut self, popup: Popup) -> Outcome {
        let name = popup.palette_name().ok_or("no palette entry")?;
        self.key(leader());
        self.key(key(KeyCode::Char('h')));
        for c in name.chars() {
            self.key(key(KeyCode::Char(c)));
        }
        self.key(key(KeyCode::Enter));
        ensure!(
            self.agent.is_empty(),
            "the palette's keys reached the agent"
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Reading a frame
// ---------------------------------------------------------------------------

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// What crossterm reports for byte 0x1E (`Ctrl+^` / `Ctrl+6`), the leader.
fn leader() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect()
}

fn screen_text(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area.height).map(|y| row_text(buffer, y)).collect()
}

fn cells(buffer: &Buffer, x: u16, y: u16, width: u16) -> String {
    (x..x + width).map(|x| buffer[(x, y)].symbol()).collect()
}

/// The open popup is `popup`, a frame has laid it out, and its title is
/// drawn in its top border after the first cell, one space on each side:
/// every case starts from this, so none passes on another popup or on none.
fn drawn(fixture: &Fixture, buffer: &Buffer, popup: Popup) -> Result<PopupLayout, String> {
    let open = fixture.popup().ok_or_else(|| format!("no popup is open; expected {popup:?}"))?;
    ensure!(
        popup.is(open.kind()),
        "{:?} is open, not {popup:?}",
        open.kind()
    );
    let layout = open.layout().ok_or("the popup was never drawn")?;
    let rect = layout.rect;
    let title = format!(" {} ", popup.title());
    let width = title.chars().count() as u16;
    ensure!(
        rect.height > 0 && rect.width > width,
        "no room for the title in {rect:?}"
    );
    let top = cells(buffer, rect.x + 1, rect.y, width);
    ensure!(
        top == title,
        "the top border reads {top:?}, not the title {title:?}"
    );
    Ok(layout)
}

/// The text of the content rows the popup shows, trimmed.
fn body_lines(buffer: &Buffer, layout: &PopupLayout) -> Vec<String> {
    let Some(body) = layout.body else {
        return Vec::new();
    };
    (body.y..body.y + layout.shown_rows as u16)
        .map(|y| cells(buffer, body.x, y, body.width).trim_end().to_string())
        .collect()
}

fn marker_cells(buffer: &Buffer, rect: Rect) -> (bool, bool) {
    let x = rect.x + rect.width - 2;
    (
        buffer[(x, rect.y)].symbol() == MORE_ABOVE_MARKER,
        buffer[(x, rect.y + rect.height - 1)].symbol() == MORE_BELOW_MARKER,
    )
}

/// The popup's whole content, as a screen tall enough for it shows it.
fn full_content(fixture: &mut Fixture, popup: Popup) -> Result<Vec<String>, String> {
    let buffer = fixture.draw(WIDTH, TALL);
    let layout = drawn(fixture, &buffer, popup)?;
    ensure!(
        layout.shown_rows == layout.total_rows,
        "{TALL} rows do not show the whole content: {layout:?}"
    );
    ensure!(
        marker_cells(&buffer, layout.rect) == (false, false),
        "content shorter than the screen draws a scroll marker"
    );
    Ok(body_lines(&buffer, &layout))
}

/// For the panel popup: draw until the plugin has rendered the panel for the
/// content box this frame lays out (it says `box: <w>x<h>`), so the screen
/// does not change under a case when its frame arrives. Other popups draw
/// their content at once.
async fn settle(fixture: &mut Fixture, popup: Popup, width: u16, height: u16) -> Outcome {
    if popup == Popup::Version {
        // Every hub has answered (its port refuses at once), so the content
        // no longer changes under a case.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let buffer = fixture.draw(WIDTH, TALL);
            let layout = drawn(fixture, &buffer, popup)?;
            let lines = body_lines(&buffer, &layout);
            if lines.iter().any(|line| line.contains("unknown"))
                && !lines.iter().any(|line| line.contains("checking\u{2026}"))
            {
                return Ok(());
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "the version popup's hubs never answered: {lines:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    if popup != Popup::Panel {
        return Ok(());
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        let buffer = fixture.draw(width, height);
        let layout = drawn(fixture, &buffer, popup)?;
        let body = layout.body.ok_or("no content box")?;
        let wanted = format!("box: {}x{}", body.width, body.height);
        if body_lines(&buffer, &layout).iter().any(|line| line.contains(&wanted)) {
            return Ok(());
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "the panel never rendered for its box ({wanted})"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Open `popup` in `fixture` the plain way: a click on its segment, or its
/// follower where the view draws no item for it (the version popup in the
/// Agent Activity view). Returns the clicked segment's cells, or where the
/// popup's left edge belongs when it opens at the row's right end. The
/// version popup's hubs have answered when this returns.
async fn open(
    fixture: &mut Fixture,
    popup: Popup,
    width: u16,
    height: u16,
) -> Result<(u16, u16), String> {
    let anchor = if fixture.has_item(popup) {
        fixture.open_by_click(popup, width, height)?
    } else {
        fixture.open_by_follower(popup)?;
        (width.saturating_sub(popup.width()), 0)
    };
    ensure!(
        fixture.popup().is_some_and(|open| popup.is(open.kind())),
        "opening {popup:?} opened {:?}",
        fixture.popup().map(StatusPopup::kind)
    );
    if popup == Popup::Version {
        settle(fixture, popup, width, height).await?;
    }
    Ok(anchor)
}

/// Where `popup`'s left edge belongs on a `width`-column screen when it was
/// opened from the segment at `column`: the segment's column, or the row's
/// right end for a popup whose item is not drawn once it is open.
fn expected_left(popup: Popup, column: u16, width: u16) -> u16 {
    if popup.at_right_end() {
        width.saturating_sub(popup.width())
    } else {
        column
    }
}

/// A port nothing listens on: bound, then released.
fn stopped_hub_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("address");
    drop(listener);
    format!("http://{addr}")
}

// ---------------------------------------------------------------------------
// The cases
// ---------------------------------------------------------------------------

async fn run_case(case: Case, view: View, popup: Popup, addr: std::net::SocketAddr) -> Outcome {
    let side = if case == Case::ClampRight {
        Side::Right
    } else {
        Side::Left
    };
    let mut fx = Fixture::new(view, side, addr).await;
    match case {
        Case::Routes => {
            // A click on its segment, then its follower and the palette where
            // the view has them.
            open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let buffer = fx.draw(WIDTH, HEIGHT);
            drawn(&fx, &buffer, popup)?;
            fx.key(key(KeyCode::Esc));
            ensure!(fx.popup().is_none(), "Esc did not close it");
            // The replay viewer's leader reaches its popups too
            // (LRK-AREQ9); it has no command palette.
            if popup.follower().is_some() {
                fx.open_by_follower(popup)?;
                let buffer = fx.draw(WIDTH, HEIGHT);
                drawn(&fx, &buffer, popup)?;
                fx.key(key(KeyCode::Esc));
                if fx.is_live() {
                    fx.open_by_palette(popup)?;
                    let buffer = fx.draw(WIDTH, HEIGHT);
                    drawn(&fx, &buffer, popup)?;
                }
            }
            Ok(())
        }
        Case::Frame => {
            open(&mut fx, popup, WIDTH, TALL).await?;
            settle(&mut fx, popup, WIDTH, TALL).await?;
            let buffer = fx.draw(WIDTH, TALL);
            let layout = drawn(&fx, &buffer, popup)?;
            let theme = Theme::default();
            let r = layout.rect;
            let (right, bottom) = (r.x + r.width - 1, r.y + r.height - 1);
            for (x, y, corner) in [
                (r.x, r.y, "┌"),
                (right, r.y, "┐"),
                (r.x, bottom, "└"),
                (right, bottom, "┘"),
            ] {
                ensure!(
                    buffer[(x, y)].symbol() == corner,
                    "corner ({x},{y}) is {:?}",
                    buffer[(x, y)].symbol()
                );
            }
            for x in r.x..=right {
                for y in [r.y, bottom] {
                    ensure!(
                        buffer[(x, y)].fg == theme.accent,
                        "border cell ({x},{y}) is not the accent color"
                    );
                }
            }
            for y in r.y..=bottom {
                for x in [r.x, right] {
                    ensure!(
                        buffer[(x, y)].fg == theme.accent,
                        "border cell ({x},{y}) is not the accent color"
                    );
                }
            }
            for x in r.x..=right {
                for y in r.y..=bottom {
                    ensure!(
                        buffer[(x, y)].bg == theme.bg,
                        "cell ({x},{y}) is not filled with the app surface"
                    );
                }
            }
            let body = layout.body.ok_or("no content box")?;
            ensure!(
                body.x == r.x + 2
                    && body.width == r.width - 4
                    && body.y == r.y + 1
                    && body.height == r.height - 2,
                "the content box {body:?} is not inside the border and one padding column on each side of {r:?}"
            );
            for y in body.y..body.y + body.height {
                for x in [r.x + 1, right - 1] {
                    ensure!(
                        buffer[(x, y)].symbol() == " ",
                        "padding cell ({x},{y}) is {:?}",
                        buffer[(x, y)].symbol()
                    );
                }
            }
            ensure!(
                body_lines(&buffer, &layout).iter().any(|line| !line.is_empty()),
                "the content is not drawn"
            );
            Ok(())
        }
        Case::Placement => {
            let before = fx.status_row(WIDTH, TALL);
            let (column, _) = open(&mut fx, popup, WIDTH, TALL).await?;
            let buffer = fx.draw(WIDTH, TALL);
            let layout = drawn(&fx, &buffer, popup)?;
            let r = layout.rect;
            let left = expected_left(popup, column, WIDTH);
            ensure!(r.x == left, "the left edge {} is not {left}", r.x);
            ensure!(
                r.y + r.height == TALL - 1,
                "the bottom border is not on the row above the status row: {r:?}"
            );
            ensure!(
                r.width == popup.width(),
                "the width {} is not {}",
                r.width,
                popup.width()
            );
            ensure!(
                row_text(&buffer, TALL - 1) == before,
                "the popup covers the status row"
            );
            Ok(())
        }
        Case::ClampRight => {
            if fx.has_item(popup) {
                if popup == Popup::Version {
                    fx.key(leader());
                }
                let row = fx.status_row(WIDTH, TALL);
                if popup == Popup::Version {
                    fx.key(key(KeyCode::Esc));
                }
                let (column, _) = popup.segment(&row).ok_or("no segment")?;
                ensure!(
                    column + popup.width() > WIDTH,
                    "vacuous: the segment at {column} leaves room for the popup"
                );
            }
            open(&mut fx, popup, WIDTH, TALL).await?;
            let buffer = fx.draw(WIDTH, TALL);
            let r = drawn(&fx, &buffer, popup)?.rect;
            ensure!(
                r.x + r.width == WIDTH && r.width == popup.width(),
                "not clamped at the right screen edge: {r:?}"
            );
            Ok(())
        }
        Case::ClampLeft => {
            open(&mut fx, popup, WIDTH, TALL).await?;
            let buffer = fx.draw(30, TALL);
            let r = drawn(&fx, &buffer, popup)?.rect;
            ensure!(
                r.x == 0 && r.width == 30,
                "not clamped to a 30-column screen: {r:?}"
            );
            Ok(())
        }
        Case::AnchorNotDrawn if popup.at_right_end() => {
            // The version item is drawn in leader mode only, and the popup's
            // opening ends leader mode: on every screen it is at the row's
            // right end, and stays there as the screen changes.
            open(&mut fx, popup, WIDTH, TALL).await?;
            for width in [WIDTH - 20, WIDTH] {
                let buffer = fx.draw(width, TALL);
                let r = drawn(&fx, &buffer, popup)?.rect;
                ensure!(
                    r.x + r.width == width && r.y + r.height == TALL - 1,
                    "not at the row's right end of a {width}-column screen: {r:?}"
                );
            }
            Ok(())
        }
        Case::AnchorNotDrawn => {
            // The widest screen whose row drops the segment (still wide
            // enough for the popup's title).
            let narrowest = popup.title().len() as u16 + 4;
            let narrow = (narrowest..WIDTH)
                .rev()
                .find(|&width| popup.segment(&fx.status_row(width, TALL)).is_none())
                .ok_or("the segment is never dropped")?;
            if fx.is_live() && popup.follower().is_some() {
                fx.open_by_follower(popup)?;
            } else {
                open(&mut fx, popup, WIDTH, TALL).await?;
            }
            let buffer = fx.draw(narrow, TALL);
            let r = drawn(&fx, &buffer, popup)?.rect;
            ensure!(
                r.x + r.width == narrow && r.y + r.height == TALL - 1,
                "not at the row's right end of a {narrow}-column screen: {r:?}"
            );
            // The anchor is found again in every frame.
            let row = fx.status_row(WIDTH, TALL);
            let (column, _) = popup.segment(&row).ok_or("no segment at full width")?;
            let buffer = fx.draw(WIDTH, TALL);
            let r = drawn(&fx, &buffer, popup)?.rect;
            ensure!(
                r.x == column.min(WIDTH - popup.width()),
                "the popup did not follow its segment back: {r:?}"
            );
            Ok(())
        }
        Case::Esc => {
            open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let buffer = fx.draw(WIDTH, HEIGHT);
            drawn(&fx, &buffer, popup)?;
            ensure!(!fx.key(key(KeyCode::Esc)), "Esc reached the agent");
            ensure!(fx.popup().is_none(), "Esc did not close it");
            let buffer = fx.draw(WIDTH, HEIGHT);
            let title = format!(" {} \u{2500}", popup.title());
            ensure!(
                !screen_text(&buffer).iter().any(|row| row.contains(&title)),
                "the popup is still drawn"
            );
            Ok(())
        }
        Case::ClickOutside => {
            // On another popup's segment: this one closes, that one does not
            // open.
            open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let buffer = fx.draw(WIDTH, HEIGHT);
            drawn(&fx, &buffer, popup)?;
            let row = row_text(&buffer, HEIGHT - 1);
            let (column, _) = popup.other().segment(&row).ok_or("no other segment")?;
            fx.click(column, HEIGHT - 1);
            ensure!(
                fx.popup().is_none(),
                "a click on {:?}'s segment left {:?} open",
                popup.other(),
                fx.popup().map(StatusPopup::kind)
            );
            // Over the agent's screen: closes it, and the agent, which
            // tracks the mouse, receives nothing.
            open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let buffer = fx.draw(WIDTH, HEIGHT);
            let r = drawn(&fx, &buffer, popup)?.rect;
            let (x, y) = if r.x > 0 { (0, 0) } else { (WIDTH - 1, 0) };
            ensure!(
                !r.contains((x, y).into()),
                "vacuous: ({x},{y}) is inside {r:?}"
            );
            fx.click(x, y);
            ensure!(fx.popup().is_none(), "a click outside did not close it");
            ensure!(
                fx.agent.is_empty(),
                "the click reached the agent: {:?}",
                fx.agent
            );
            Ok(())
        }
        Case::ClickInside => {
            open(&mut fx, popup, WIDTH, TALL).await?;
            settle(&mut fx, popup, WIDTH, TALL).await?;
            let before = fx.draw(WIDTH, TALL);
            let r = drawn(&fx, &before, popup)?.rect;
            // A click on the border is inside, on no target.
            fx.click(r.x, r.y + r.height - 1);
            let after = fx.draw(WIDTH, TALL);
            drawn(&fx, &after, popup)?;
            ensure!(
                screen_text(&before) == screen_text(&after),
                "a click on nothing changed the screen"
            );
            if popup == Popup::Cost {
                // The content's own target: the checkbox.
                let body = fx
                    .popup()
                    .and_then(StatusPopup::layout)
                    .and_then(|l| l.body)
                    .ok_or("no body")?;
                ensure!(
                    cells(&after, body.x, body.y, 3) == "[x]",
                    "the checkbox is not the first row"
                );
                fx.click(body.x + 1, body.y);
                let toggled = fx.draw(WIDTH, TALL);
                drawn(&fx, &toggled, popup)?;
                ensure!(
                    cells(&toggled, body.x, body.y, 3) == "[ ]",
                    "the checkbox's click did not toggle it"
                );
            }
            ensure!(fx.agent.is_empty(), "a click reached the agent");
            Ok(())
        }
        Case::Scroll => {
            open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let full = full_content(&mut fx, popup)?;
            let buffer = fx.draw(WIDTH, HEIGHT);
            let layout = drawn(&fx, &buffer, popup)?;
            let shown = layout.shown_rows;
            if !popup.scrolls() {
                for code in [KeyCode::Down, KeyCode::PageDown, KeyCode::End] {
                    fx.key(key(code));
                    let buffer = fx.draw(WIDTH, HEIGHT);
                    let layout = drawn(&fx, &buffer, popup)?;
                    ensure!(layout.first_row == 0, "{code:?} scrolled a panel");
                    ensure!(
                        marker_cells(&buffer, layout.rect) == (false, false),
                        "a panel draws a scroll marker"
                    );
                }
                return Ok(());
            }
            let total = full.len();
            ensure!(total > shown, "vacuous: {total} rows fit in {shown}");
            let max = total - shown;
            let page = shown - 1;
            let steps = [
                (None, 0),
                (Some(KeyCode::Up), 0),
                (Some(KeyCode::Down), 1),
                (Some(KeyCode::PageDown), (1 + page).min(max)),
                (Some(KeyCode::End), max),
                (Some(KeyCode::Down), max),
                (Some(KeyCode::PageUp), max.saturating_sub(page)),
                (Some(KeyCode::Home), 0),
            ];
            for (code, first) in steps {
                if let Some(code) = code {
                    ensure!(!fx.key(key(code)), "{code:?} reached the agent");
                }
                let buffer = fx.draw(WIDTH, HEIGHT);
                let layout = drawn(&fx, &buffer, popup)?;
                ensure!(
                    layout.first_row == first,
                    "after {code:?} the first row is {}, not {first}",
                    layout.first_row
                );
                ensure!(
                    body_lines(&buffer, &layout) == full[first..first + shown],
                    "after {code:?} the popup does not show rows {first}..{}",
                    first + shown
                );
                ensure!(
                    marker_cells(&buffer, layout.rect) == (first > 0, first < max),
                    "after {code:?} (first row {first} of {max}) the markers are {:?}",
                    marker_cells(&buffer, layout.rect)
                );
            }
            Ok(())
        }
        Case::Resize => {
            let (column, _) = open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let buffer = fx.draw(WIDTH, HEIGHT);
            let before = drawn(&fx, &buffer, popup)?;
            // Each resize keeps the position, moved up only as far as the new
            // screen needs.
            fx.key(key(KeyCode::End));
            let buffer = fx.draw(WIDTH, HEIGHT);
            let scrolled = drawn(&fx, &buffer, popup)?.first_row;
            ensure!(
                scrolled == before.total_rows - before.shown_rows,
                "End scrolled to {scrolled}"
            );
            let mut position = scrolled;
            for (width, height) in [(WIDTH - 10, HEIGHT + 4), (WIDTH, HEIGHT - 2)] {
                let buffer = fx.draw(width, height);
                let layout = drawn(&fx, &buffer, popup)?;
                let r = layout.rect;
                ensure!(
                    r.y + r.height == height - 1,
                    "not placed again on the {height}-row screen: {r:?}"
                );
                ensure!(
                    r.x == expected_left(popup, column, width),
                    "not anchored again on the {width}-column screen: {r:?}"
                );
                let max = layout.total_rows - layout.shown_rows;
                ensure!(
                    layout.first_row == position.min(max),
                    "the scroll position {} is not kept within the content ({position}, max {max})",
                    layout.first_row
                );
                position = layout.first_row;
            }
            Ok(())
        }
        Case::TooSmall => {
            open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let buffer = fx.draw(WIDTH, 2);
            let layout = drawn(&fx, &buffer, popup)?;
            ensure!(
                layout.body.is_none(),
                "content drawn without room: {layout:?}"
            );
            ensure!(
                layout.rect.height == 1,
                "not what fits of the border: {layout:?}"
            );
            ensure!(!fx.key(key(KeyCode::Down)), "a key reached the agent");
            let buffer = fx.draw(WIDTH, 2);
            drawn(&fx, &buffer, popup)?;
            fx.key(key(KeyCode::Esc));
            ensure!(fx.popup().is_none(), "its keys stopped working");
            Ok(())
        }
        Case::Focus => {
            open(&mut fx, popup, WIDTH, HEIGHT).await?;
            let buffer = fx.draw(WIDTH, HEIGHT);
            drawn(&fx, &buffer, popup)?;
            for k in [
                key(KeyCode::Char('x')),
                key(KeyCode::Char('q')),
                key(KeyCode::Tab),
                key(KeyCode::F(4)),
                leader(),
                key(KeyCode::Char('c')),
                key(KeyCode::Char('h')),
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            ] {
                ensure!(!fx.key(k), "{k:?} reached the agent");
                ensure!(!fx.leader_pending(), "{k:?} entered leader mode");
            }
            if let Some(session) = fx.live.as_mut() {
                ensure!(
                    session.handle_live_paste("echo hi\n"),
                    "a paste was not taken"
                );
                ensure!(
                    session.palette().is_none(),
                    "a second thing opened over the popup"
                );
            }
            for kind in [
                MouseEventKind::ScrollUp,
                MouseEventKind::ScrollDown,
                MouseEventKind::Moved,
                MouseEventKind::Down(MouseButton::Right),
                MouseEventKind::Drag(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                fx.mouse(mouse(kind, 2, 2));
            }
            ensure!(
                fx.agent.is_empty(),
                "the agent's PTY received {:?}",
                fx.agent
            );
            let buffer = fx.draw(WIDTH, HEIGHT);
            drawn(&fx, &buffer, popup)?;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// The suite
// ---------------------------------------------------------------------------

/// SVSB-AREQ11: every case of the shared popup's behaviour, for every popup
/// in `view`. Failures are collected and reported together, each named by
/// view, popup and case; the run also checks by name that it ran every one.
///
/// One test per view (M16b): each case waits on the plugin host's first
/// widget frame and the version popup's hubs, so all 156 cases in one test
/// took 47 s of nextest's 60-second limit even once no viewer indexed the
/// checkout. Each view's run starts its own routes and plugin host, as the
/// single suite did.
async fn run_suite(view: View, log: &mut TestLog) {
    assert!(VIEWS.contains(&view));
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    let addr = spawn_routes().await;
    let supervisor = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("the host is spawned when experimental.plugins is on");

    let mut ran = BTreeSet::new();
    let mut failures = Vec::new();
    for popup in POPUPS {
        for case in CASES {
            let outcome = run_case(case, view, popup, addr).await;
            log.line(format!("{view:?} {popup:?} {case:?}: {outcome:?}"));
            if let Err(error) = outcome {
                failures.push(format!("{view:?} / {popup:?} / {case:?}: {error}"));
            }
            ran.insert((popup, case));
        }
    }
    supervisor.shutdown().await;

    let expected: BTreeSet<_> = POPUPS
        .iter()
        .flat_map(|&popup| CASES.iter().map(move |&case| (popup, case)))
        .collect();
    assert_eq!(
        ran, expected,
        "{view:?}: the suite ran every case for every popup"
    );
    // Four popups in each view, the version popup among them (the replay
    // viewer's included).
    assert_eq!(ran.len(), 4 * CASES.len());
    assert!(
        CASES.iter().all(|&case| ran.contains(&(Popup::Version, case))),
        "{view:?}: the version popup ran every case"
    );
    assert!(
        failures.is_empty(),
        "{view:?}: {} of {} cases failed:\n{}",
        failures.len(),
        ran.len(),
        failures.join("\n")
    );
}

/// The suite in the live recorder's native view.
#[tokio::test]
async fn the_shared_popup_behaves_the_same_for_every_popup_in_the_live_native_view() {
    let mut log =
        TestLog::new("the_shared_popup_behaves_the_same_for_every_popup_in_the_live_native_view");
    run_suite(View::LiveNative, &mut log).await;
}

/// The suite in the live recorder's Agent Activity view.
#[tokio::test]
async fn the_shared_popup_behaves_the_same_for_every_popup_in_the_live_activity_view() {
    let mut log =
        TestLog::new("the_shared_popup_behaves_the_same_for_every_popup_in_the_live_activity_view");
    run_suite(View::LiveActivity, &mut log).await;
}

/// The suite in the `.ahr` replay viewer.
#[tokio::test]
async fn the_shared_popup_behaves_the_same_for_every_popup_in_the_replay_viewer() {
    let mut log =
        TestLog::new("the_shared_popup_behaves_the_same_for_every_popup_in_the_replay_viewer");
    run_suite(View::Replay, &mut log).await;
}
