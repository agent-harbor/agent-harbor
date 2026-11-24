// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version popup's rows, from real sources
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ12, § Version popup).
//!
//! Layer: the real `SwitchableSession` the live recorder builds, its popup
//! opened by the leader and `v` and drawn on ratatui's `TestBackend`. Every
//! value comes from a real source:
//!
//! - the local version from the version line an `ah` binary hands the
//!   viewer, in the form `crates/ah-cli/src/version.rs` prints it;
//! - the hubs from a real daemon control socket: the daemon's own connection
//!   loop (`serve_daemon_control_socket`) over a real upstream connection
//!   pool, found through a PID file as the viewer finds the real daemon
//!   (`tests/support/version_daemon.rs`);
//! - each hub's version from a real `ah-rest-server` on loopback (its real
//!   `GET /api/v1/version` handler, asked with no credential), from a port
//!   nothing listens on (a stopped hub), and from the same real server under
//!   a path it does not serve (a hub answering `404`);
//! - the agent CLI's version as the launch recorded it (the value the
//!   launcher's probe hands the recorder), and the model of the last main
//!   request from a usage record fed as the recorder feeds them;
//! - in the `.ahr` replay viewer, the agent and the model from a recording
//!   the recorder's writer produced (its `session_metadata` event and a
//!   usage record), replayed by `replay.rs` into the viewer
//!   (`tests/support/replay_fixture.rs`).
//!
//! # The one mock, and why
//!
//! A loopback listener that accepts connections and never answers
//! ([`SilentListener`]) stands in for a slow hub, and, on a Unix socket, for a
//! daemon that does not answer. A real server cannot be made to hold its
//! answer on demand, and these are the only way to observe the rows while an
//! answer is awaited (`checking…`) and the 5-second limit that turns them
//! into `unknown`. Nothing they would answer is ever shown: every version
//! shown comes from a real server, a real control socket or a real launch's
//! record.
//!
//! Vacuity guards: the first hub's row must equal the `version` the test
//! reads from the same server's endpoint itself, and the agent fixture's
//! version (`9.8.7-fixture`) is a value no default produces.

#[path = "support/version_daemon.rs"]
mod version_daemon;

#[path = "support/replay_fixture.rs"]
mod replay_fixture;

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_recorder::TerminalState;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent, TokenUsage};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_tui::settings::Settings;
use ah_tui::switchable::{SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui::view_model::version_popup::{LocalVersion, VersionSources};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use version_daemon::{TestDaemon, write_pid_file};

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

/// A screen tall enough for the whole popup.
const WIDTH: u16 = 120;
const HEIGHT: u16 = 60;
/// The popup's content width: 64 columns less the border and the padding.
const CONTENT: usize = 60;

const DEV_LINE: &str =
    "0.6.17-dev+a1b2c3d.status-bar (debug, 2026-11-15, channel dev, checkout 0123456789ab)";
const AGENT_VERSION: &str = "9.8.7-fixture";
const MODEL: &str = "claude-opus-5-5";

fn make_native(settings: &Settings) -> SessionViewerViewModel {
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
        "status-row-version-popup",
        None,
        &Theme::default(),
    );
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            HEIGHT, WIDTH, 1_000,
        ))),
        WIDTH,
        HEIGHT,
        deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

/// The live recorder's session over `sources`.
fn live_session(sources: VersionSources) -> SwitchableSession {
    let settings = Settings::default();
    let activity = AgentSessionViewModel::new(
        "status-row-version-popup",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::for_live_recording(
        make_native(&settings),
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
    session.set_version_sources(sources);
    session
}

/// Sources with the fixture's local and agent versions, asking the daemon of
/// `pid_file`.
fn sources(pid_file: PathBuf) -> VersionSources {
    VersionSources {
        local: Some(LocalVersion::from_version_line(DEV_LINE)),
        daemon_pid_file: Some(pid_file),
        agent_software: Some(ah_domain_types::AgentSoftware::Claude),
        agent_version: Some(AGENT_VERSION.to_string()),
        ..VersionSources::default()
    }
}

/// The wire usage record of one main-conversation request (LRC-AREQ1).
fn main_request(id: &str, model: &str) -> SessionEvent {
    let completed = 1_794_312_000_000;
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: b"main".to_vec(),
        model: model.as_bytes().to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(1_000),
            cache_read_input_tokens: Some(20_000),
            cache_creation_input_tokens: Some(3_000),
            cache_creation_ephemeral_5m_input_tokens: Some(3_000),
            cache_creation_ephemeral_1h_input_tokens: Some(0),
            output_tokens: Some(800),
            ..TokenUsage::default()
        })),
        source: b"remote-proxy".to_vec(),
        account: Some(b"work-api".to_vec()),
        started_at_ms: completed - 20_000,
        completed_at_ms: completed,
        ..Default::default()
    })
}

/// Open the version popup the keyboard way: the leader, then `v`.
fn open(session: &mut SwitchableSession) {
    for key in [
        KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
    ] {
        session.handle_live_key(key, false, &mut NoSwitch).expect("key");
    }
    assert!(
        session.version_popup_open(),
        "leader v opened the version popup"
    );
}

/// The popup's content rows as the screen draws them, trimmed at the end;
/// the popup's title is checked first.
fn content(session: &mut SwitchableSession) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer().clone();
    let layout = session.status_popup().and_then(|p| p.layout()).expect("the popup is drawn");
    let r = layout.rect;
    let title: String = (r.x + 1..r.x + 11).map(|x| buffer[(x, r.y)].symbol()).collect();
    assert_eq!(title, " Versions ", "the popup's title");
    assert_eq!(r.width, 64, "the popup's width");
    assert_eq!(
        layout.shown_rows, layout.total_rows,
        "the screen shows the whole content"
    );
    let body = layout.body.expect("a content box");
    (body.y..body.y + layout.shown_rows as u16)
        .map(|y| {
            (body.x..body.x + body.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// Draw until `done` holds for the content, or `limit` passes.
async fn content_until(
    session: &mut SwitchableSession,
    limit: Duration,
    done: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    let deadline = Instant::now() + limit;
    loop {
        let rows = content(session);
        if done(&rows) || Instant::now() >= deadline {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn settled(rows: &[String]) -> bool {
    !rows.iter().any(|row| row.contains("checking\u{2026}"))
}

/// A figure row: `label`, its value right-aligned to the content's edge.
fn figure(label: &str, value: &str) -> String {
    format!(
        "{label}{}{value}",
        " ".repeat(CONTENT - label.len() - value.chars().count())
    )
}

/// The rows of the first and last groups, around `hubs`.
fn expected(hubs: &[String], agent: &str, model: &str) -> Vec<String> {
    let mut rows = vec![
        "Agent Harbor".to_string(),
        figure("This machine", "0.6.17-dev+a1b2c3d.status-bar"),
        "debug, 2026-11-15, channel dev, checkout 0123456789ab".to_string(),
        "Hubs".to_string(),
    ];
    rows.extend(hubs.iter().cloned());
    rows.extend([
        "Agentic software".to_string(),
        figure("Claude Code", agent),
        figure("Model", model),
    ]);
    rows
}

/// A note `url`, then the hub's connection state when it is not online, then
/// `reason`: whether `note` is one, for any state.
fn is_note(note: &str, url: &str, reason: Option<&str>) -> bool {
    let Some(rest) = note.strip_prefix(url) else {
        return false;
    };
    let rest = match reason {
        Some(reason) => match rest.strip_suffix(&format!(" \u{b7} {reason}")) {
            Some(rest) => rest,
            None => return false,
        },
        None => rest,
    };
    matches!(rest, "" | " \u{b7} offline" | " \u{b7} connecting")
}

/// A loopback listener that accepts connections and never answers: a slow
/// hub (see the header for why it is the one mock). The connections are
/// held open until the listener is dropped.
struct SilentListener {
    task: tokio::task::JoinHandle<()>,
}

impl SilentListener {
    fn tcp() -> (Self, String) {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let addr = std_listener.local_addr().expect("address");
        let listener = tokio::net::TcpListener::from_std(std_listener).expect("tokio listener");
        let task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        (Self { task }, format!("http://{addr}"))
    }

    fn unix(path: &std::path::Path) -> Self {
        // The daemon's control endpoint: a Unix socket, a named pipe on
        // Windows (`ah_ipc`).
        let mut listener = ah_ipc::IpcListener::bind(path).expect("bind");
        let task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok(stream) = listener.accept().await {
                held.push(stream);
            }
        });
        Self { task }
    }
}

impl Drop for SilentListener {
    fn drop(&mut self) {
        self.task.abort();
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
// The groups
// ---------------------------------------------------------------------------

/// The rows in order: the local version and its details; two hubs listed by
/// a real daemon, the first a real `ah-rest-server` whose version is its
/// endpoint's, the second stopped (`unknown`, noted `no answer`); the agent
/// CLI's recorded version and the last main request's model.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_popup_lists_the_local_version_the_hubs_and_the_agentic_software() {
    let mut log =
        TestLog::new("the_popup_lists_the_local_version_the_hubs_and_the_agentic_software");
    let hub = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let stopped = stopped_hub_url();
    // The version the hub's own endpoint answers, asked without a credential.
    let answer: serde_json::Value = reqwest::get(format!("{}/api/v1/version", hub.rest_url))
        .await
        .expect("the hub answers")
        .json()
        .await
        .expect("a JSON answer");
    let hub_version = answer["version"].as_str().expect("a string version").to_string();
    assert!(
        hub_version.starts_with(env!("CARGO_PKG_VERSION")),
        "{hub_version}"
    );
    let daemon = TestDaemon::start(&[("alpha", &hub.rest_url), ("beta", &stopped)]);

    let mut session = live_session(sources(daemon.pid_file.clone()));
    session.feed_contract_session_event(main_request("req-1", MODEL));
    open(&mut session);
    let rows = content_until(&mut session, Duration::from_secs(20), settled).await;
    log.line(format!("{rows:#?}"));
    assert!(settled(&rows), "an answer never arrived: {rows:#?}");

    assert_eq!(rows.len(), 11, "{rows:#?}");
    assert_eq!(rows[4], figure("alpha", &hub_version), "{rows:#?}");
    assert!(is_note(&rows[5], &hub.rest_url, None), "{rows:#?}");
    assert_eq!(rows[6], figure("beta", "unknown"), "{rows:#?}");
    assert!(is_note(&rows[7], &stopped, Some("no answer")), "{rows:#?}");
    let hubs = rows[4..8].to_vec();
    assert_eq!(rows, expected(&hubs, AGENT_VERSION, MODEL));
    assert_eq!(session.version_popup().asks(), 1);
    hub.shutdown();
}

/// While a hub holds its answer back its value is `checking…`; after 5
/// seconds it is `unknown`, noted `no answer`. Frames drawn meanwhile ask
/// nothing again; reopening asks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_hub_reads_checking_then_unknown_after_five_seconds() {
    let mut log = TestLog::new("a_slow_hub_reads_checking_then_unknown_after_five_seconds");
    let (_slow, url) = SilentListener::tcp();
    let daemon = TestDaemon::start(&[("slow", &url)]);
    let mut session = live_session(sources(daemon.pid_file.clone()));
    let opened = Instant::now();
    open(&mut session);
    let listed = content_until(&mut session, Duration::from_secs(4), |rows| {
        rows.iter().any(|row| row.starts_with("slow "))
    })
    .await;
    log.line(format!("listed after {:?}: {listed:#?}", opened.elapsed()));
    assert_eq!(listed[4], figure("slow", "checking\u{2026}"), "{listed:#?}");
    assert!(is_note(&listed[5], &url, None), "{listed:#?}");

    let done = content_until(&mut session, Duration::from_secs(15), settled).await;
    let elapsed = opened.elapsed();
    log.line(format!("settled after {elapsed:?}: {done:#?}"));
    assert_eq!(done[4], figure("slow", "unknown"), "{done:#?}");
    assert!(is_note(&done[5], &url, Some("no answer")), "{done:#?}");
    assert!(
        elapsed >= Duration::from_millis(4_900) && elapsed < Duration::from_secs(10),
        "the limit is 5 seconds: settled after {elapsed:?}"
    );
    assert_eq!(session.version_popup().asks(), 1, "drawing asked again");

    session
        .handle_live_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            false,
            &mut NoSwitch,
        )
        .expect("Esc");
    assert!(session.status_popup().is_none());
    assert_eq!(session.version_popup().asks(), 1, "closing asked again");
    open(&mut session);
    let reopened = content(&mut session);
    assert!(
        !settled(&reopened),
        "reopening shows the new requests: {reopened:#?}"
    );
    assert_eq!(session.version_popup().asks(), 2, "reopening asks again");
}

/// A hub answering `404` reads `unknown`, noted `HTTP 404`, never a version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_answering_404_reads_unknown() {
    let hub = RestHarness::start(Arc::new(TestTaskController::new())).await;
    // The real server under a path it does not serve.
    let url = format!("{}/not-a-hub", hub.rest_url);
    let daemon = TestDaemon::start(&[("wrong", &url)]);
    let mut session = live_session(sources(daemon.pid_file.clone()));
    open(&mut session);
    let rows = content_until(&mut session, Duration::from_secs(20), settled).await;
    assert_eq!(rows[4], figure("wrong", "unknown"), "{rows:#?}");
    assert!(is_note(&rows[5], &url, Some("HTTP 404")), "{rows:#?}");
    hub.shutdown();
}

/// With no daemon running the group is one note and no hub is asked; a
/// daemon with no enabled server lists none; a daemon whose socket refuses
/// the connection, or that holds its answer for more than 5 seconds, did not
/// answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_daemon_no_hub_and_a_daemon_that_does_not_answer() {
    let mut log = TestLog::new("no_daemon_no_hub_and_a_daemon_that_does_not_answer");
    let dir = tempfile::tempdir().expect("tempdir");
    let agentic = |rows: &[String]| rows[rows.len() - 3..].to_vec();

    // No daemon: no PID file.
    let mut session = live_session(sources(dir.path().join("absent.pid")));
    open(&mut session);
    let rows = content_until(&mut session, Duration::from_secs(5), settled).await;
    log.line(format!("no daemon: {rows:#?}"));
    let no_daemon = vec!["no daemon is running, so no hub is connected".to_string()];
    assert_eq!(rows, expected(&no_daemon, AGENT_VERSION, "unknown"));
    assert_eq!(agentic(&rows)[0], "Agentic software");

    // A daemon with no enabled server.
    let empty = TestDaemon::start(&[]);
    let mut session = live_session(sources(empty.pid_file.clone()));
    open(&mut session);
    let rows = content_until(&mut session, Duration::from_secs(10), |rows| {
        settled(rows) && rows.iter().any(|r| r.contains("no hub"))
    })
    .await;
    log.line(format!("no hub: {rows:#?}"));
    assert_eq!(
        rows,
        expected(
            &["no hub is connected".to_string()],
            AGENT_VERSION,
            "unknown"
        )
    );

    let did_not_answer = vec![
        figure("Hubs", "unknown"),
        "the daemon did not answer".to_string(),
    ];
    // A live daemon process whose control socket refuses the connection.
    let refused = dir.path().join("refused.pid");
    write_pid_file(&refused, &dir.path().join("no-such.sock"));
    let mut session = live_session(sources(refused));
    open(&mut session);
    let rows = content_until(&mut session, Duration::from_secs(10), |rows| {
        rows.iter().any(|r| r.contains("did not answer"))
    })
    .await;
    log.line(format!("refused: {rows:#?}"));
    assert_eq!(rows, expected(&did_not_answer, AGENT_VERSION, "unknown"));

    // A daemon that takes the connection and holds its answer.
    let silent_sock = dir.path().join("silent.sock");
    let _silent = SilentListener::unix(&silent_sock);
    let silent = dir.path().join("silent.pid");
    write_pid_file(&silent, &silent_sock);
    let mut session = live_session(sources(silent));
    let opened = Instant::now();
    open(&mut session);
    let waiting = content(&mut session);
    log.line(format!("silent, waiting: {waiting:#?}"));
    assert_eq!(
        waiting,
        expected(
            &[figure("Hubs", "checking\u{2026}")],
            AGENT_VERSION,
            "unknown"
        )
    );
    let rows = content_until(&mut session, Duration::from_secs(15), |rows| {
        rows.iter().any(|r| r.contains("did not answer"))
    })
    .await;
    let elapsed = opened.elapsed();
    log.line(format!("silent, after {elapsed:?}: {rows:#?}"));
    assert_eq!(rows, expected(&did_not_answer, AGENT_VERSION, "unknown"));
    assert!(
        elapsed >= Duration::from_millis(4_900) && elapsed < Duration::from_secs(10),
        "the daemon's limit is 5 seconds: {elapsed:?}"
    );
}

/// The agent CLI's version recorded at launch; `unknown` for a launch
/// recorded with a stand-in (`latest`, `default`, `unknown`), an empty one,
/// or one whose probe failed (no version handed over); `Agent` labels the
/// row when the launch names no agent. The model reads `unknown` before the
/// first main request and the request's model after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_version_is_the_recorded_one_or_unknown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rows_of = |agent_software, agent_version: Option<&str>| {
        let mut session = live_session(VersionSources {
            agent_software,
            agent_version: agent_version.map(str::to_string),
            ..sources(dir.path().join("absent.pid"))
        });
        open(&mut session);
        let rows = content(&mut session);
        rows[rows.len() - 2..].to_vec()
    };
    let claude = Some(ah_domain_types::AgentSoftware::Claude);
    assert_eq!(
        rows_of(claude, Some(AGENT_VERSION)),
        vec![
            figure("Claude Code", AGENT_VERSION),
            figure("Model", "unknown")
        ]
    );
    for stand_in in [
        Some("latest"),
        Some("default"),
        Some("unknown"),
        Some("  "),
        None,
    ] {
        assert_eq!(
            rows_of(claude, stand_in)[0],
            figure("Claude Code", "unknown"),
            "{stand_in:?}"
        );
    }
    assert_eq!(
        rows_of(Some(ah_domain_types::AgentSoftware::Codex), Some("0.40.0"))[0],
        figure("Codex", "0.40.0")
    );
    assert_eq!(rows_of(None, Some("1.0.0"))[0], figure("Agent", "1.0.0"));

    // The model follows the last main request.
    let mut session = live_session(sources(dir.path().join("absent.pid")));
    open(&mut session);
    let before = content(&mut session);
    assert_eq!(before.last().unwrap(), &figure("Model", "unknown"));
    session.feed_contract_session_event(main_request("req-1", MODEL));
    let after = content(&mut session);
    assert_eq!(after.last().unwrap(), &figure("Model", MODEL));
    session.feed_contract_session_event(main_request("req-2", "claude-sonnet-5"));
    let later = content(&mut session);
    assert_eq!(later.last().unwrap(), &figure("Model", "claude-sonnet-5"));
}

/// A viewer no `ah` binary handed its version reads `unknown` in the popup's
/// first row and in the version item.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_local_version_reads_unknown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut session = live_session(VersionSources {
        local: None,
        ..sources(dir.path().join("absent.pid"))
    });
    session
        .handle_live_key(
            KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL),
            false,
            &mut NoSwitch,
        )
        .expect("leader");
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer().clone();
    let row: String = (0..WIDTH).map(|x| buffer[(x, HEIGHT - 1)].symbol()).collect();
    assert!(row.trim_end().ends_with("Agent Harbor unknown"), "{row:?}");
    session
        .handle_live_key(
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
            false,
            &mut NoSwitch,
        )
        .expect("v");
    let rows = content(&mut session);
    assert_eq!(rows[1], figure("This machine", "unknown"));
    assert_eq!(rows[2], "Hubs");
}

// ---------------------------------------------------------------------------
// In a replay
// ---------------------------------------------------------------------------

/// The replay viewer's popup content rows as the screen draws them, trimmed
/// at the end; the popup's title is checked first.
fn replay_content(viewer: &mut ah_tui::ReplayViewer) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    terminal.draw(|frame| viewer.render(frame)).expect("draw");
    let buffer = terminal.backend().buffer().clone();
    let layout = viewer.status_popup().and_then(|p| p.layout()).expect("the popup is drawn");
    let r = layout.rect;
    let title: String = (r.x + 1..r.x + 11).map(|x| buffer[(x, r.y)].symbol()).collect();
    assert_eq!(title, " Versions ", "the popup's title");
    assert_eq!(
        layout.shown_rows, layout.total_rows,
        "the screen shows the whole content"
    );
    let body = layout.body.expect("a content box");
    (body.y..body.y + layout.shown_rows as u16)
        .map(|y| {
            (body.x..body.x + body.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// A replay viewer over a recording of `launch` with `events`, its popup
/// opened by the leader then `v`, the hubs those of the daemon of `pid_file`.
async fn replay_popup(
    path: &std::path::Path,
    launch: Option<&ah_tui::record::RecordArgs>,
    events: &[SessionEvent],
    pid_file: PathBuf,
) -> ah_tui::ReplayViewer {
    replay_fixture::write_recording(
        path,
        &replay_fixture::Recording {
            lines: 3,
            launch,
            events,
        },
    );
    let (mut viewer, _config) =
        replay_fixture::replay_viewer(path, &Settings::default(), Some(DEV_LINE), pid_file).await;
    replay_fixture::close_startup_overlay(&mut viewer);
    for key in [
        KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
    ] {
        viewer.handle_key(key);
    }
    assert!(
        viewer.context().version_popup_open(),
        "leader v opened the version popup"
    );
    viewer
}

/// In a replay the popup opens with the note saying where its values come
/// from, then lists the version handed in `ReplayArgs::ah_version`, the hubs
/// of a real daemon, the agent and version the recording's
/// `session_metadata` event names, and the model of its last main request.
/// Negative controls: a recording whose event carries the `latest`
/// stand-in, one without the event, one without usage records, and the live
/// recorder's popup, which has no note.
///
/// The body runs on the stack `ah` gives its entrypoint
/// (`ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES`), not on the 2 MiB
/// test thread `#[tokio::test]` would `block_on` it on, which its future
/// overflows in a debug build on Windows (the overflow is on that thread, not
/// on a worker). The runtime's workers keep tokio's default stack, as `ah`'s
/// own do.
#[test]
fn the_replay_popup_reads_the_recorded_agent_version() {
    ah_core::async_entrypoint::run_on_entrypoint_stack("replay-popup-test", || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build the test's tokio runtime")
            .block_on(replay_popup_reads_the_recorded_agent_version())
    })
    .expect("spawn the thread the test runs on");
}

async fn replay_popup_reads_the_recorded_agent_version() {
    let mut log = TestLog::new("the_replay_popup_reads_the_recorded_agent_version");
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let answer: serde_json::Value = reqwest::get(format!("{}/api/v1/version", hub.rest_url))
        .await
        .expect("the hub answers")
        .json()
        .await
        .expect("a JSON answer");
    let hub_version = answer["version"].as_str().expect("a string version").to_string();
    let daemon = TestDaemon::start(&[("alpha", &hub.rest_url)]);

    let launch = replay_fixture::record_args("claude", Some(AGENT_VERSION));
    let mut viewer = replay_popup(
        &dir.path().join("recorded.ahr"),
        Some(&launch),
        &[main_request("req-1", MODEL)],
        daemon.pid_file.clone(),
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(20);
    let rows = loop {
        let rows = replay_content(&mut viewer);
        if settled(&rows) || Instant::now() >= deadline {
            break rows;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    log.line(format!("{rows:#?}"));
    assert!(settled(&rows), "an answer never arrived: {rows:#?}");
    assert_eq!(
        rows[0],
        "Agent and model: as recorded. Agent Harbor and hubs: now."
    );
    assert!(is_note(&rows[6], &hub.rest_url, None), "{rows:#?}");
    let hubs = vec![figure("alpha", &hub_version), rows[6].clone()];
    let mut want = vec![ah_tui::view_model::version_popup::REPLAY_NOTE.to_string()];
    want.extend(expected(&hubs, AGENT_VERSION, MODEL));
    assert_eq!(rows, want);
    hub.shutdown();

    let absent = || dir.path().join("absent.pid");
    let agentic = |rows: &[String]| rows[rows.len() - 2..].to_vec();
    // The `latest` stand-in the recorder writes when the probe found none.
    let stand_in = replay_fixture::record_args("claude", None);
    let mut viewer = replay_popup(
        &dir.path().join("stand-in.ahr"),
        Some(&stand_in),
        &[main_request("req-1", MODEL)],
        absent(),
    )
    .await;
    let rows = replay_content(&mut viewer);
    log.line(format!("stand-in: {rows:#?}"));
    assert_eq!(
        agentic(&rows),
        vec![figure("Claude Code", "unknown"), figure("Model", MODEL)]
    );
    // No `session_metadata` event, and no usage records.
    let mut viewer = replay_popup(&dir.path().join("bare.ahr"), None, &[], absent()).await;
    let rows = replay_content(&mut viewer);
    log.line(format!("no event, no usage: {rows:#?}"));
    assert_eq!(rows[0], ah_tui::view_model::version_popup::REPLAY_NOTE);
    assert_eq!(
        agentic(&rows),
        vec![figure("Agent", "unknown"), figure("Model", "unknown")]
    );
    // The live recorder's popup has no note.
    let mut session = live_session(sources(absent()));
    open(&mut session);
    let live = content(&mut session);
    assert_eq!(live[0], "Agent Harbor", "{live:#?}");
}
