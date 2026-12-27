// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Viewer-UI-Extensions M5 — click-to-open-file in the terminal
//! SessionViewer.
//!
//! Layers exercised (per `docs/contributors/Designing-Automated-Tests.md`):
//! - **Lowest-layer unit** — the pure editor-command / placement assembly
//!   (`ah_tui::click_to_open`).
//! - **Higher layer** — the real `SwitchableSession` (the production struct the
//!   `run_agent_activity_loop_sync` loop drives): a rendered `TestBackend` frame
//!   registers file-path hit zones, and a real `handle_mouse_click` at the link
//!   cell drives the full click → open path (external mux vs in-viewer split vs
//!   disambiguation popup).

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_domain_types::SplitMode;
use ah_recorder::TerminalState;
use ah_rest_api_contract::{LinkSpan, LinkTarget};
use ah_tui::click_to_open::{
    self, EditorPlacement, OpenAction, OpenContext, build_open_command, default_open_command,
};
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, LastOpen, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const TEST_EDITOR_OPEN_COMMAND: &str = "printf CTO-DEFAULT-EDITOR";

struct TestDiagnostics {
    path: PathBuf,
}

impl TestDiagnostics {
    fn new(test_name: &str) -> Self {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-tui/click-to-open");
        fs::create_dir_all(&log_dir).expect("create click-to-open test log directory");
        let path = log_dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::write(&path, format!("test={test_name}\n"))
            .expect("initialize unique click-to-open test log");
        Self { path }
    }

    fn record(&self, message: impl std::fmt::Display) {
        writeln!(
            OpenOptions::new()
                .append(true)
                .open(&self.path)
                .expect("open click-to-open test log"),
            "{message}"
        )
        .expect("append click-to-open test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

// ---------------------------------------------------------------------------
// Detached-descendant editor fixture
// ---------------------------------------------------------------------------
//
// `test_click_to_open_drop_terminates_editor_and_detached_descendant` needs an
// "editor" that spawns a helper which
//
//   1. leaves the editor's SESSION and process group (`setsid(2)`), and
//   2. ignores SIGTERM/SIGHUP/SIGINT.
//
// Real language servers do exactly this, and both properties are load-bearing:
// `AhPane::kill` deliberately does NOT use `killpg`. It snapshots the root's
// process tree by recursive PPID walk BEFORE signalling (once the editor exits,
// daemonized helpers are reparented and can no longer be found), then escalates
// SIGTERM -> SIGKILL -> `waitpid`. Property (1) is what makes a `killpg`-based
// implementation fail this test; property (2) is what forces the SIGKILL
// escalation. Remove either and the test silently degrades into a check that a
// far weaker implementation would also pass.
//
// The original fixture obtained (1) by shelling out to `setsid(1)`, a
// util-linux program that does not exist on macOS (nor in this repo's Nix dev
// shell), so the fixture never published its descendant PID there and the test
// failed on macOS and nowhere else. The escape is now performed by
// `libc::setsid()` in a `pre_exec` hook instead: same kernel call, no external
// program, portable to every unix.
//
// To get a Rust `pre_exec` into the middle of the process tree without adding a
// helper crate or a second build artifact, this test binary re-enters ITSELF.
// `detached_editor_fixture_process` below is an ordinary `#[test]` that is a
// no-op during a normal suite run and only becomes the fixture when
// `AH_TUI_CTO_FIXTURE_ROLE` is set, which happens only in the process tree the
// test under test spawns.

/// Role this process plays in the editor-teardown fixture.
///
/// Unset during a normal test run, which is what makes
/// [`detached_editor_fixture_process`] a no-op there.
#[cfg(unix)]
const CTO_FIXTURE_ROLE_ENV: &str = "AH_TUI_CTO_FIXTURE_ROLE";

/// Path this fixture process must publish its own PID to.
#[cfg(unix)]
const CTO_FIXTURE_PID_FILE_ENV: &str = "AH_TUI_CTO_FIXTURE_PID_FILE";

/// Path the editor role hands down to the descendant role as *its* PID file.
///
/// Cleared in the descendant's environment so a descendant can never re-enter
/// the editor role and fork-bomb the host.
#[cfg(unix)]
const CTO_FIXTURE_DESCENDANT_PID_FILE_ENV: &str = "AH_TUI_CTO_FIXTURE_DESCENDANT_PID_FILE";

/// libtest name of the fixture entry point, used to re-enter this binary.
#[cfg(unix)]
const CTO_FIXTURE_TEST_NAME: &str = "detached_editor_fixture_process";

/// Publish this process's PID where the test is waiting for it.
///
/// Written to a sibling temporary path and renamed, so the polling test can
/// never observe (and fail to parse) a half-written PID.
#[cfg(unix)]
fn publish_fixture_pid() {
    let path = PathBuf::from(
        std::env::var_os(CTO_FIXTURE_PID_FILE_ENV)
            .unwrap_or_else(|| panic!("{CTO_FIXTURE_PID_FILE_ENV} must name the fixture PID file")),
    );
    let staging = path.with_extension("pid.tmp");
    fs::write(&staging, format!("{}\n", std::process::id())).expect("stage fixture pid");
    fs::rename(&staging, &path).expect("publish fixture pid");
}

/// Make this process survive the graceful half of `AhPane::kill`'s escalation.
///
/// The fixture must reach the SIGKILL stage, otherwise the test would pass
/// against an implementation that only ever sends SIGTERM.
#[cfg(unix)]
fn ignore_graceful_termination_signals() {
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        // SAFETY: installing SIG_IGN for a catchable signal is always valid and
        // touches no memory owned by this process.
        let previous = unsafe { libc::signal(signal, libc::SIG_IGN) };
        assert_ne!(previous, libc::SIG_ERR, "ignore signal {signal}");
    }
}

/// Block forever; the fixture may only ever be removed by SIGKILL.
#[cfg(unix)]
fn park_fixture_forever() -> ! {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}

/// The "editor" the pane launches: spawns the session-escaping descendant, then
/// hangs while ignoring graceful signals.
///
/// `clippy::zombie_processes` is allowed deliberately: reaping the descendant is
/// exactly what a daemonized language server's launcher does NOT do, and it is
/// what the test under test has to cope with. Calling `wait()` here would block
/// forever anyway (the descendant never exits on its own), and this process is
/// itself destined for SIGKILL, at which point the descendant is reparented to
/// init and reaped there.
#[cfg(unix)]
#[allow(clippy::zombie_processes)]
fn run_fixture_editor_role() -> ! {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let descendant_pid_file = PathBuf::from(
        std::env::var_os(CTO_FIXTURE_DESCENDANT_PID_FILE_ENV).unwrap_or_else(|| {
            panic!("{CTO_FIXTURE_DESCENDANT_PID_FILE_ENV} must name the descendant PID file")
        }),
    );
    // Keep the descendant's own diagnostics: its stdio must not stay on the
    // pane PTY (a real daemonized helper closes it), but silently discarding a
    // panic would turn any future breakage into an unexplained readiness
    // timeout.
    let descendant_log = descendant_pid_file.with_extension("pid.log");
    let descendant_stderr =
        fs::File::create(&descendant_log).expect("create descendant fixture log");
    let exe = std::env::current_exe().expect("resolve the click-to-open test binary");

    let mut command = Command::new(&exe);
    command
        .arg("--exact")
        .arg(CTO_FIXTURE_TEST_NAME)
        .arg("--test-threads=1")
        // Without this libtest swallows the helper's panic output into its
        // capture buffer, which is never flushed because the helper never exits.
        .arg("--nocapture")
        .env(CTO_FIXTURE_ROLE_ENV, "descendant")
        .env(CTO_FIXTURE_PID_FILE_ENV, &descendant_pid_file)
        .env_remove(CTO_FIXTURE_DESCENDANT_PID_FILE_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(descendant_stderr));

    // THIS IS THE POINT OF THE FIXTURE. `libc::setsid()` puts the descendant in
    // a brand-new session and process group, so it is unreachable from any
    // `killpg` aimed at the editor. Doing it in `pre_exec` (rather than in the
    // descendant's own `main`) also guarantees it succeeds: a freshly forked
    // child is never already a process-group leader, the one condition under
    // which `setsid` fails with EPERM.
    //
    // Do not "simplify" this away. Without the session escape a `killpg`-based
    // `AhPane::kill` would pass this test, which is precisely the regression
    // the test exists to catch.
    //
    // SAFETY: between fork and exec the closure calls only the
    // async-signal-safe `setsid(2)` and `signal(2)`, allocates nothing, and
    // touches no parent-process locks.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // SIG_IGN dispositions survive `exec`, so the descendant ignores
            // the graceful signals from its very first instruction rather than
            // racing the test's teardown.
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                if libc::signal(signal, libc::SIG_IGN) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command.spawn().expect("spawn the session-escaping fixture descendant");

    ignore_graceful_termination_signals();
    publish_fixture_pid();
    park_fixture_forever()
}

/// The "language server": already in its own session courtesy of the editor's
/// `pre_exec`, ignores graceful signals, and never exits on its own.
#[cfg(unix)]
fn run_fixture_descendant_role() -> ! {
    // Re-asserted (the editor's `pre_exec` already installed SIG_IGN) so the
    // invariant is visible locally and holds even if the spawn path changes.
    ignore_graceful_termination_signals();
    publish_fixture_pid();
    park_fixture_forever()
}

/// Fixture entry point re-entered by
/// `test_click_to_open_drop_terminates_editor_and_detached_descendant`.
///
/// During an ordinary suite run `AH_TUI_CTO_FIXTURE_ROLE` is unset and this
/// returns immediately — it exists purely so the test binary can be re-executed
/// as its own fixture, which is how the fixture gets a Rust `pre_exec` (and
/// therefore `libc::setsid()`) without depending on the util-linux `setsid(1)`
/// program that macOS does not ship.
#[cfg(unix)]
#[test]
fn detached_editor_fixture_process() {
    let Some(role) = std::env::var_os(CTO_FIXTURE_ROLE_ENV) else {
        return;
    };
    match role.to_str() {
        Some("editor") => run_fixture_editor_role(),
        Some("descendant") => run_fixture_descendant_role(),
        _ => panic!("unrecognised {CTO_FIXTURE_ROLE_ENV}={role:?}"),
    }
}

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
        "cto-native",
        None,
        &Theme::default(),
    );
    // LiveRecording mode hides the task entry so the terminal grid fills the
    // content area from row 0 — deterministic geometry for hit zones.
    let terminal_state = TerminalState::new_with_scrollback(height, width, 100_000);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

/// Build a switchable session configured for click-to-open with `backend`,
/// `placement`, `split_mode`, and an instance-local editor command, its native
/// terminal seeded with `content` and one terminal link `span`.
fn make_cto_session(
    backend: &str,
    placement: EditorPlacement,
    split_mode: SplitMode,
    editor_open_command: &str,
    content: &str,
    span: LinkSpan,
) -> SwitchableSession {
    let native = make_native(100, 30);
    let activity = AgentSessionViewModel::new(
        "cto-session",
        Vec::new(),
        20,
        Settings::default(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::new(
        ActiveUi::Native,
        native,
        activity,
        native_config(),
        activity_config(),
        Settings::default(),
        Theme::default(),
        true,
    );
    session.set_click_to_open(true);
    session.set_outer_backend(backend);
    session.set_editor_placement(placement);
    session.set_file_open_split_mode(split_mode);
    session.set_editor_program("nvim");
    session.set_editor_open_command(editor_open_command);
    session.set_workspace_root(std::env::current_dir().unwrap());
    // Seed the native terminal, pin the view to the top, and load the span.
    session.feed_pty_bytes(content.as_bytes());
    {
        let n = session.native_mut();
        n.auto_follow = false;
        n.scroll_offset = ah_recorder::LineIndex(0);
    }
    session.set_terminal_link_spans(vec![span]);
    session
}

fn render(session: &mut SwitchableSession) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    session.render(&mut terminal).unwrap();
    terminal
}

/// Compute the screen cell in the middle of the first loaded link span, from the
/// geometry recorded during the most recent render.
fn link_cell(session: &SwitchableSession) -> (u16, u16) {
    let span = &session.native().link_spans[0];
    let area = session.native().last_terminal_area;
    let top = session.native().last_scroll_top as u32;
    let row = area.y + (span.line - top) as u16;
    let col = area.x + span.start as u16 + 1;
    (col, row)
}

fn terminal_span(start: u32, end: u32, targets: Vec<LinkTarget>) -> LinkSpan {
    LinkSpan::terminal(0, start, end, 0, targets)
}

/// The visible vt100 screen text of a hosted pane (for asserting a spawned
/// editor's PTY output).
#[cfg(unix)]
fn hosted_pane_text(session: &SwitchableSession, id: &str) -> String {
    session
        .compositor()
        .hosted_pane(id)
        .map(|p| p.terminal_state().parser().screen().contents())
        .unwrap_or_default()
}

/// Wait for a real PTY readiness event, then fold available bytes into the
/// hosted terminal. This avoids assuming that a fork/exec will finish within a
/// fixed scheduling sleep under a saturated workspace run.
#[cfg(unix)]
fn wait_for_hosted_text(
    session: &mut SwitchableSession,
    id: &str,
    expected: &str,
    diagnostics: &TestDiagnostics,
) -> String {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        session.pump_interactive_panes();
        let pane_text = hosted_pane_text(session, id);
        if pane_text.contains(expected) {
            diagnostics.record(format!("observed={expected:?}\npane={pane_text:?}"));
            return pane_text;
        }

        let Some(pane) = session.compositor().hosted_pane(id) else {
            diagnostics.record("hosted pane disappeared before expected output");
            return pane_text;
        };
        if !pane.is_running() || Instant::now() >= deadline {
            diagnostics.record(format!("state={:?}\npane={pane_text:?}", pane.state()));
            return pane_text;
        }
        let Some(fd) = pane.master_fd() else {
            diagnostics.record("running hosted pane has no PTY master descriptor");
            return pane_text;
        };

        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        };
        // SAFETY: `descriptor` points to one initialized pollfd and `fd` remains
        // owned by the hosted pane for the duration of this call.
        let result = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            diagnostics.record(format!("PTY poll failed: {error}"));
            return pane_text;
        }
    }
}

/// Flatten a rendered `TestBackend` buffer into text (row-major).
#[cfg(unix)]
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

// ---------------------------------------------------------------------------
// test_click_to_open_builds_editor_command_per_placement
// ---------------------------------------------------------------------------

/// The editor-launch command is assembled correctly for existing / new-pane /
/// new-window / split placements with file / line / col substitution.
#[test]
fn test_click_to_open_builds_editor_command_per_placement() {
    // Pure command assembly with the default nvim template.
    let tmpl = default_open_command("nvim");
    assert_eq!(
        build_open_command(&tmpl, "src/foo.rs", Some(42), None),
        vec!["nvim", "+42", "--", "./src/foo.rs"]
    );
    // Column-aware template (VS Code-style) keeps file:line:col.
    assert_eq!(
        build_open_command("code -g {file}:{line}:{col}", "a/b.rs", Some(3), Some(9)),
        vec!["code", "-g", "./a/b.rs:3:9"]
    );

    // Every placement resolves to an ExternalMux action (under an external mux)
    // carrying the assembled command + the requested placement.
    let target = {
        let mut t = LinkTarget::new("src/foo.rs", true);
        t.line = 42;
        t
    };
    for placement in [
        EditorPlacement::Existing,
        EditorPlacement::NewPane,
        EditorPlacement::NewWindow,
        EditorPlacement::SplitHorizontal,
        EditorPlacement::SplitVertical,
    ] {
        let ctx = OpenContext {
            backend: "tmux".to_string(),
            placement,
            split_mode: SplitMode::None,
            open_command: String::new(),
            editor: "nvim".to_string(),
        };
        match click_to_open::open_action_for_target(&ctx, &target) {
            OpenAction::ExternalMux {
                placement: p,
                command,
                ..
            } => {
                assert_eq!(p, placement, "placement preserved");
                assert_eq!(command, vec!["nvim", "+42", "--", "./src/foo.rs"]);
            }
            other => panic!("expected ExternalMux for {placement:?}, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// test_click_to_open_uses_external_mux_when_present
// ---------------------------------------------------------------------------

/// Under an external multiplexer the file opens via that backend (a pending
/// external launch), not the in-viewer split; under the built-in `ah` mux it
/// opens in-viewer. Drives the real `SwitchableSession` click path.
#[test]
fn test_click_to_open_uses_external_mux_when_present() {
    let diagnostics = TestDiagnostics::new("external-mux-routing");
    let target = LinkTarget::new("src/foo.rs", true);

    // Under tmux: a click routes to the external multiplexer.
    let mut session = make_cto_session(
        "tmux",
        EditorPlacement::NewPane,
        SplitMode::Vertical,
        "nvim {file}",
        "see src/foo.rs here",
        terminal_span(4, 14, vec![target.clone()]),
    );
    render(&mut session);
    let (col, row) = link_cell(&session);
    let mut switch = RecordingSwitch;
    session
        .handle_mouse_click(col, row, &mut switch)
        .unwrap_or_else(|error| panic!("external click failed: {error}; {}", diagnostics.hint()));

    match session.last_open() {
        Some(LastOpen::External {
            backend, command, ..
        }) => {
            diagnostics.record(format!("external_backend={backend:?} command={command:?}"));
            assert_eq!(backend, "tmux");
            assert_eq!(
                command,
                &vec!["nvim".to_string(), "./src/foo.rs".to_string()],
                "the explicitly injected external editor command must be preserved; {}",
                diagnostics.hint()
            );
        }
        other => panic!(
            "expected External open, got {other:?}; {}",
            diagnostics.hint()
        ),
    }
    let pending = session
        .take_pending_external_open()
        .unwrap_or_else(|| panic!("missing pending external launch; {}", diagnostics.hint()));
    assert_eq!(pending.backend, "tmux");
    // No in-viewer view was hosted for the external-mux path.
    assert_eq!(session.compositor().hosted_len(), 0);

    // Under the built-in `ah` mux: the same click opens in-viewer instead.
    let mut ah_session = make_cto_session(
        "ah",
        EditorPlacement::NewPane,
        SplitMode::Vertical,
        TEST_EDITOR_OPEN_COMMAND,
        "see src/foo.rs here",
        terminal_span(4, 14, vec![target]),
    );
    render(&mut ah_session);
    let (col, row) = link_cell(&ah_session);
    ah_session
        .handle_mouse_click(col, row, &mut switch)
        .unwrap_or_else(|error| panic!("in-viewer click failed: {error}; {}", diagnostics.hint()));
    diagnostics.record(format!("in_viewer_last_open={:?}", ah_session.last_open()));
    assert!(
        matches!(ah_session.last_open(), Some(LastOpen::InViewer { .. })),
        "built-in ah mux opens in-viewer"
    );
    assert!(ah_session.take_pending_external_open().is_none());
    assert_eq!(ah_session.compositor().hosted_len(), 1);
}

// ---------------------------------------------------------------------------
// test_click_to_open_in_viewer_respects_file_open_split_mode
// ---------------------------------------------------------------------------

/// With no external multiplexer, the file opens per `file-open-split-mode`: a
/// split (auto/horizontal/vertical) or a full-screen view (`none`) reachable via
/// the status-bar switcher.
#[test]
fn test_click_to_open_in_viewer_respects_file_open_split_mode() {
    let target = LinkTarget::new("src/foo.rs", true);

    // Split modes host the file as a co-visible split beside the primary.
    for mode in [SplitMode::Horizontal, SplitMode::Vertical, SplitMode::Auto] {
        let mut session = make_cto_session(
            "ah",
            EditorPlacement::NewPane,
            mode,
            TEST_EDITOR_OPEN_COMMAND,
            "see src/foo.rs here",
            terminal_span(4, 14, vec![target.clone()]),
        );
        render(&mut session);
        let (col, row) = link_cell(&session);
        let mut switch = RecordingSwitch;
        session.handle_mouse_click(col, row, &mut switch).unwrap();

        assert!(
            session.compositor().has_split(),
            "{mode:?} opens a split view"
        );
        assert!(!session.compositor().has_full_screen_front());
        // Reachable via the status-bar view switcher (grew past the 2 primaries).
        assert!(
            session.switcher().len() > 2,
            "opened file joins the switcher"
        );
    }

    // `none` opens a full-screen view; the switcher cycles to it.
    let mut session = make_cto_session(
        "ah",
        EditorPlacement::NewPane,
        SplitMode::None,
        TEST_EDITOR_OPEN_COMMAND,
        "see src/foo.rs here",
        terminal_span(4, 14, vec![target]),
    );
    render(&mut session);
    let (col, row) = link_cell(&session);
    let mut switch = RecordingSwitch;
    session.handle_mouse_click(col, row, &mut switch).unwrap();

    assert!(
        session.compositor().has_full_screen_front(),
        "none opens a full-screen view"
    );
    assert!(!session.compositor().has_split());
    assert!(session.switcher().len() > 2);
}

// ---------------------------------------------------------------------------
// test_click_to_open_in_viewer_spawns_editor_command_in_pane_pty
// ---------------------------------------------------------------------------

/// The in-viewer open **hosts a live editor process in the pane's PTY** (spec
/// §"Editor launching and placement": "running the editor command in a new
/// pane's PTY"), not a read-only static file dump. We point
/// `editor.open-command` at a deterministic stand-in that emits a unique marker,
/// click the link, pump the pane's PTY, and assert the marker — produced by the
/// spawned process — appears both in the pane's terminal state and in the
/// rendered hosted view.
#[cfg(unix)]
#[test]
fn test_click_to_open_in_viewer_spawns_editor_command_in_pane_pty() {
    const MARKER: &str = "CTO-EDITOR-PTY-MARKER";
    let diagnostics = TestDiagnostics::new("in-viewer-editor-pty");

    let target = LinkTarget::new("src/foo.rs", true);
    let editor_open_command = format!("printf {MARKER}");
    let mut session = make_cto_session(
        "ah",
        EditorPlacement::NewPane,
        SplitMode::None,
        &editor_open_command,
        "see src/foo.rs here",
        terminal_span(4, 14, vec![target]),
    );

    render(&mut session);
    let (col, row) = link_cell(&session);
    let mut switch = RecordingSwitch;
    session.handle_mouse_click(col, row, &mut switch).unwrap();

    // The click hosted an in-viewer editor pane full-screen (`none`).
    assert!(
        session.compositor().has_full_screen_front(),
        "none opens a full-screen editor view"
    );
    let id = match session.last_open() {
        Some(LastOpen::InViewer { id, .. }) => id.clone(),
        other => panic!("expected in-viewer open, got {other:?}"),
    };

    // PTY readability is the readiness handshake proving that the spawned
    // command produced output; no scheduler-delay assumption is involved.
    let pane_text = wait_for_hosted_text(&mut session, &id, MARKER, &diagnostics);
    assert!(
        pane_text.contains(MARKER),
        "spawned editor's output must appear in the pane's PTY; pane was:\n{pane_text}; {}",
        diagnostics.hint(),
    );

    // And it renders through the hosted full-screen view onto the frame.
    let terminal = render(&mut session);
    let screen = buffer_text(terminal.backend());
    assert!(
        screen.contains(MARKER),
        "editor output must render in the hosted view; screen was:\n{screen}"
    );
}

/// A short-lived editor must remain hosted until the compositor has rendered the
/// terminal state containing its final PTY bytes. This covers the production
/// pump/reap path, where draining and immediate removal in one tick used to make
/// fast editor output impossible to observe.
#[cfg(unix)]
#[test]
fn test_click_to_open_renders_final_pty_frame_before_reaping_view() {
    const MARKER: &str = "CTO-FINAL-FRAME-MARKER";
    let diagnostics = TestDiagnostics::new("final-pty-frame-before-reap");
    let target = LinkTarget::new("src/foo.rs", true);
    let mut session = make_cto_session(
        "ah",
        EditorPlacement::NewPane,
        SplitMode::None,
        &format!("printf {MARKER}"),
        "see src/foo.rs here",
        terminal_span(4, 14, vec![target]),
    );

    render(&mut session);
    let (col, row) = link_cell(&session);
    session
        .handle_mouse_click(col, row, &mut RecordingSwitch)
        .expect("open short-lived editor");
    let id = match session.last_open() {
        Some(LastOpen::InViewer { id, .. }) => id.clone(),
        other => panic!(
            "expected in-viewer open, got {other:?}; {}",
            diagnostics.hint()
        ),
    };

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !hosted_pane_text(&session, &id).contains(MARKER) && std::time::Instant::now() < deadline
    {
        session.pump_and_reap_editors();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let pane_text = hosted_pane_text(&session, &id);
    diagnostics.record(format!("before_render={pane_text:?}"));
    assert!(
        pane_text.contains(MARKER),
        "final PTY output was not drained; pane={pane_text:?}; {}",
        diagnostics.hint()
    );

    for _ in 0..3 {
        session.pump_and_reap_editors();
    }
    assert!(
        session.compositor().hosted_pane(&id).is_some(),
        "exited view was reaped before any frame presented it; {}",
        diagnostics.hint()
    );

    let terminal = render(&mut session);
    let screen = buffer_text(terminal.backend());
    diagnostics.record(format!("final_screen={screen:?}"));
    assert!(
        screen.contains(MARKER),
        "final PTY output did not reach the composed frame; {}",
        diagnostics.hint()
    );

    assert!(
        session.pump_and_reap_editors(),
        "rendered exited view should be reaped"
    );
    assert!(
        session.compositor().hosted_pane(&id).is_none(),
        "rendered exited view remained hosted; {}",
        diagnostics.hint()
    );
}

/// Workspace file names are arguments, never shell source. A repository can
/// contain shell metacharacters, and clicking such a path must not execute them.
#[cfg(unix)]
#[test]
fn test_click_to_open_in_viewer_treats_file_name_as_literal_argv() {
    const MALICIOUS_FILE: &str = "$(touch${IFS}CTO-SHELL-INJECTION)";
    const EXPECTED: &str = "SAFE:./$(touch${IFS}CTO-SHELL-INJECTION)";

    let diagnostics = TestDiagnostics::new("in-viewer-literal-file-argv");
    let workspace = tempfile::tempdir().expect("create literal argv workspace");
    fs::write(workspace.path().join(MALICIOUS_FILE), "fixture\n")
        .expect("create metacharacter file name");

    let target = LinkTarget::new(MALICIOUS_FILE, true);
    let mut session = make_cto_session(
        "ah",
        EditorPlacement::NewPane,
        SplitMode::None,
        "printf SAFE:%s {file}",
        MALICIOUS_FILE,
        terminal_span(0, MALICIOUS_FILE.len() as u32, vec![target]),
    );
    session.set_workspace_root(workspace.path());

    render(&mut session);
    let (col, row) = link_cell(&session);
    let mut switch = RecordingSwitch;
    session
        .handle_mouse_click(col, row, &mut switch)
        .expect("open metacharacter path");
    let id = match session.last_open() {
        Some(LastOpen::InViewer { id, .. }) => id.clone(),
        other => panic!(
            "expected in-viewer open, got {other:?}; {}",
            diagnostics.hint()
        ),
    };
    let pane_text = wait_for_hosted_text(&mut session, &id, EXPECTED, &diagnostics);
    let injected_marker = workspace.path().join("CTO-SHELL-INJECTION");

    assert!(
        pane_text.contains(EXPECTED),
        "editor did not receive the literal file argument; pane={pane_text:?}; {}",
        diagnostics.hint(),
    );
    assert!(
        !injected_marker.exists(),
        "repository-controlled file name executed as shell source; {}",
        diagnostics.hint(),
    );
}

// ---------------------------------------------------------------------------
// test_click_to_open_ambiguous_opens_disambiguation_popup
// ---------------------------------------------------------------------------

/// An ambiguous resolution (a span with more than one target) opens the
/// candidate popup, and selecting one opens that file.
#[test]
fn test_click_to_open_ambiguous_opens_disambiguation_popup() {
    let targets = vec![
        LinkTarget::new("src/foo.rs", true),
        LinkTarget::new("tests/foo.rs", true),
    ];
    let mut session = make_cto_session(
        "ah",
        EditorPlacement::NewPane,
        SplitMode::None,
        TEST_EDITOR_OPEN_COMMAND,
        "open foo.rs now",
        terminal_span(5, 11, targets),
    );
    render(&mut session);
    let (col, row) = link_cell(&session);
    let mut switch = RecordingSwitch;

    // The click raises the disambiguation popup instead of opening anything.
    session.handle_mouse_click(col, row, &mut switch).unwrap();
    assert!(
        session.disambiguation_open(),
        "ambiguous click opens the disambiguation popup"
    );
    assert!(session.last_open().is_none());
    assert_eq!(session.compositor().hosted_len(), 0);

    // Arrow-down selects the second candidate, Enter opens it.
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    session
        .handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::empty()),
            &mut switch,
        )
        .unwrap();
    session
        .handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
            &mut switch,
        )
        .unwrap();

    assert!(
        !session.disambiguation_open(),
        "popup dismissed after selection"
    );
    match session.last_open() {
        Some(LastOpen::InViewer { path, .. }) => assert_eq!(path, "tests/foo.rs"),
        other => panic!("expected the selected file to open in-viewer, got {other:?}"),
    }
    assert_eq!(session.compositor().hosted_len(), 1);
}

/// Dropping a viewer owns the editor PTY all the way through descendants that
/// create their own session (language servers commonly do this). The fixture
/// ignores graceful signals so this also proves bounded force-kill escalation.
#[cfg(unix)]
#[test]
fn test_click_to_open_drop_terminates_editor_and_detached_descendant() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

    #[derive(Clone, Copy)]
    struct Identity {
        pid: i32,
        start_time: u64,
    }

    /// Read one process's base record, refreshing only that pid.
    ///
    /// Deliberately not `System::new_all()`, which reads /proc for EVERY
    /// process on the machine — executable path, command line, environment,
    /// cwd, cpu and memory — and then throws all of it away: the probes below
    /// consult nothing but start time and status. This test performs six of
    /// them, so a full scan each time makes its cost a function of how busy the
    /// machine is rather than of what it is testing. On an idle box that is
    /// about two seconds; inside the full suite, where thousands of processes
    /// exist and the disk is contended, it is what pushed the test past its 60s
    /// budget while doing a fraction of a second of real work. PID, start time
    /// and status are part of the base record, so a targeted
    /// `ProcessRefreshKind::new()` yields everything these probes read.
    fn probe_identity<T>(pid: i32, read: impl FnOnce(&sysinfo::Process) -> T) -> Option<T> {
        let pid = SysPid::from_u32(pid.try_into().ok()?);
        let mut system = System::new();
        // Test: reads the process's status as well as its identity (RA-M6).
        #[allow(clippy::disallowed_methods)]
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::new(),
        );
        system.process(pid).map(read)
    }

    fn capture_identity(pid: i32) -> Option<Identity> {
        probe_identity(pid, |process| Identity {
            pid,
            start_time: process.start_time(),
        })
    }

    fn identity_alive(identity: Identity) -> bool {
        probe_identity(identity.pid, |process| {
            process.start_time() == identity.start_time && process.status() != ProcessStatus::Zombie
        })
        .unwrap_or(false)
    }

    fn kill_identity(identity: Identity) {
        if identity.pid > 1 && identity.pid != std::process::id() as i32 && identity_alive(identity)
        {
            unsafe {
                libc::kill(identity.pid, libc::SIGKILL);
            }
        }
    }

    let diagnostics = TestDiagnostics::new("editor-tree-cleanup");

    let temp = tempfile::TempDir::new().expect("create editor fixture directory");
    let root_pid_path = temp.path().join("editor.pid");
    let descendant_pid_path = temp.path().join("language-server.pid");
    let script_path = temp.path().join("editor-fixture.sh");
    let editor_log_path = temp.path().join("editor.log");
    let fixture_binary =
        std::env::current_exe().expect("resolve the click-to-open test binary for re-entry");
    // `AhPane::spawn` runs this through `$SHELL -c <path>`, so the entry point
    // has to be a file the user's login shell can execute — it must not assume
    // POSIX `VAR=x cmd` prefix syntax, which `fish` does not accept. A `#!/bin/sh`
    // script keeps that contract while `exec` makes the editor process the pane's
    // direct child, so `child_pid()` and the PID this fixture publishes agree.
    //
    // stderr goes to a log rather than the PTY so a fixture panic is readable
    // after the fact; stdout stays on the PTY slave, matching what a real editor
    // would hold open.
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         {role}=editor\n\
         {pid_file}='{root_pid}'\n\
         {descendant_pid_file}='{descendant_pid}'\n\
         export {role} {pid_file} {descendant_pid_file}\n\
         exec '{binary}' --exact {test_name} --test-threads=1 --nocapture 2>'{log}'\n",
        role = CTO_FIXTURE_ROLE_ENV,
        pid_file = CTO_FIXTURE_PID_FILE_ENV,
        descendant_pid_file = CTO_FIXTURE_DESCENDANT_PID_FILE_ENV,
        root_pid = root_pid_path.display(),
        descendant_pid = descendant_pid_path.display(),
        binary = fixture_binary.display(),
        test_name = CTO_FIXTURE_TEST_NAME,
        log = editor_log_path.display(),
    );
    fs::write(&script_path, script).expect("write editor fixture");
    let mut permissions =
        fs::metadata(&script_path).expect("editor fixture metadata").permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(&script_path, permissions).expect("make editor fixture executable");
    let editor_open_command = script_path.display().to_string();

    let target = LinkTarget::new("src/foo.rs", true);
    let mut session = make_cto_session(
        "ah",
        EditorPlacement::NewPane,
        SplitMode::None,
        &editor_open_command,
        "see src/foo.rs here",
        terminal_span(4, 14, vec![target]),
    );
    render(&mut session);
    let (col, row) = link_cell(&session);
    let mut switch = RecordingSwitch;
    session.handle_mouse_click(col, row, &mut switch).unwrap();

    let ready_deadline = Instant::now() + Duration::from_secs(5);
    while (!root_pid_path.exists() || !descendant_pid_path.exists())
        && Instant::now() < ready_deadline
    {
        session.pump_interactive_panes();
        std::thread::sleep(Duration::from_millis(10));
    }
    if !root_pid_path.exists() || !descendant_pid_path.exists() {
        // Fold the fixture's own stderr into the test log: a readiness timeout
        // is otherwise indistinguishable between "the fixture failed to start"
        // and "the fixture started but never published".
        for (label, path) in [
            ("editor", editor_log_path.clone()),
            ("descendant", descendant_pid_path.with_extension("pid.log")),
        ] {
            diagnostics.record(format!(
                "--- {label} fixture stderr ({}) ---\n{}",
                path.display(),
                fs::read_to_string(&path).unwrap_or_else(|error| format!("<unreadable: {error}>"))
            ));
        }
    }
    assert!(
        root_pid_path.exists() && descendant_pid_path.exists(),
        "editor fixture did not publish both process identities; {}",
        diagnostics.hint()
    );

    let root_pid = fs::read_to_string(&root_pid_path)
        .expect("read editor pid")
        .trim()
        .parse::<i32>()
        .expect("parse editor pid");
    let descendant_pid = fs::read_to_string(&descendant_pid_path)
        .expect("read language-server pid")
        .trim()
        .parse::<i32>()
        .expect("parse language-server pid");
    diagnostics.record(format!(
        "editor_pid={root_pid}\ndescendant_pid={descendant_pid}"
    ));
    let root_identity = capture_identity(root_pid).expect("capture editor process identity");
    let descendant_identity =
        capture_identity(descendant_pid).expect("capture language-server process identity");
    assert!(
        identity_alive(root_identity),
        "editor fixture exited before teardown; {}",
        diagnostics.hint()
    );
    assert!(
        identity_alive(descendant_identity),
        "detached descendant exited before teardown; {}",
        diagnostics.hint()
    );

    drop(session);

    let leaked = [root_identity, descendant_identity]
        .into_iter()
        .filter(|identity| identity_alive(*identity))
        .collect::<Vec<_>>();
    for identity in &leaked {
        kill_identity(*identity);
    }
    let leaked_pids = leaked.iter().map(|identity| identity.pid).collect::<Vec<_>>();
    diagnostics.record(format!("survivors_after_drop={leaked_pids:?}"));
    assert!(
        leaked.is_empty(),
        "viewer drop leaked editor processes {leaked_pids:?}; {}",
        diagnostics.hint()
    );
}

// ---------------------------------------------------------------------------
// Editor paths are always passed as file operands
// ---------------------------------------------------------------------------

/// Workspace file names that an editor would otherwise read as an option or a
/// startup command.
#[cfg(unix)]
const OPERAND_FILE_NAMES: [&str; 2] = ["-x", "+!touch X"];

/// The two launch routes of a click.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
enum OpenRoute {
    /// Under an external multiplexer: the pending launch is run the way a
    /// multiplexer runs its init command, `sh -c <command line>` in its cwd.
    ExternalMux,
    /// Under the built-in multiplexer: the editor runs in a hosted pane's PTY.
    InViewer,
}

/// Click the only link of a session showing `file` (at `line`) with the editor
/// command `template`, in `workspace`, on `route`, and wait for the editor to
/// finish (or to print `ready`).
#[cfg(unix)]
fn click_and_run_editor(
    route: OpenRoute,
    workspace: &std::path::Path,
    template: &str,
    file: &str,
    line: Option<u32>,
    ready: &str,
    diagnostics: &TestDiagnostics,
) {
    let backend = match route {
        OpenRoute::ExternalMux => "tmux",
        OpenRoute::InViewer => "ah",
    };
    let mut target = LinkTarget::new(file, true);
    if let Some(line) = line {
        target.line = line;
    }
    let mut session = make_cto_session(
        backend,
        EditorPlacement::NewPane,
        SplitMode::None,
        template,
        file,
        terminal_span(0, file.len() as u32, vec![target]),
    );
    session.set_workspace_root(workspace);
    render(&mut session);
    let (col, row) = link_cell(&session);
    session
        .handle_mouse_click(col, row, &mut RecordingSwitch)
        .unwrap_or_else(|error| panic!("{route:?} click failed: {error}; {}", diagnostics.hint()));

    match route {
        OpenRoute::ExternalMux => {
            use ah_process_output::ReliableOutput;

            let pending = session.take_pending_external_open().unwrap_or_else(|| {
                panic!("missing pending external launch; {}", diagnostics.hint())
            });
            assert_eq!(pending.cwd.as_deref(), Some(workspace));
            let command_line = shell_words::join(pending.command.iter().map(String::as_str));
            diagnostics.record(format!("external command={:?}", pending.command));
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(&command_line)
                .current_dir(workspace)
                .stdin(std::process::Stdio::null())
                .reliable_output()
                .expect("run the external launch command line");
            diagnostics.record(format!(
                "external status={:?} stdout={:?} stderr={:?}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        OpenRoute::InViewer => {
            let id = match session.last_open() {
                Some(LastOpen::InViewer { id, .. }) => id.clone(),
                other => panic!(
                    "expected in-viewer open, got {other:?}; {}",
                    diagnostics.hint()
                ),
            };
            wait_for_hosted_text(&mut session, &id, ready, diagnostics);
        }
    }
}

/// Write a stand-in editor that records its arguments, one per line, to
/// `<dir>/argv.log` and then prints `ARGV-RECORDED`.
#[cfg(unix)]
fn write_argv_recorder(dir: &std::path::Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("record-argv.sh");
    let log = dir.join("argv.log");
    let body = format!(
        "#!/bin/sh\nlog={}\n: > \"$log.tmp\"\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$log.tmp\"; done\nmv \"$log.tmp\" \"$log\"\nprintf 'ARGV-RECORDED\\n'\n",
        shell_words::quote(&log.display().to_string())
    );
    fs::write(&script, body).expect("write argv recorder");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
        .expect("make argv recorder executable");
    (script, log)
}

/// On both routes, the editor receives a workspace file name as a
/// `./`-prefixed file operand, after any location argument.
#[cfg(unix)]
#[test]
fn test_click_to_open_passes_file_names_as_operands_on_both_routes() {
    let diagnostics = TestDiagnostics::new("file-names-as-operands");
    let tools = tempfile::tempdir().expect("create recorder directory");
    let (recorder, log) = write_argv_recorder(tools.path());
    let template = format!(
        "{} +{{line}} {{file}}",
        shell_words::quote(&recorder.display().to_string())
    );

    for route in [OpenRoute::ExternalMux, OpenRoute::InViewer] {
        for name in OPERAND_FILE_NAMES {
            for line in [None, Some(7)] {
                let workspace = tempfile::tempdir().expect("create operand workspace");
                fs::write(workspace.path().join(name), "fixture\n").expect("create fixture file");
                let _ = fs::remove_file(&log);
                click_and_run_editor(
                    route,
                    workspace.path(),
                    &template,
                    name,
                    line,
                    "ARGV-RECORDED",
                    &diagnostics,
                );
                let recorded = fs::read_to_string(&log).unwrap_or_else(|error| {
                    panic!(
                        "{route:?} {name:?}: stand-in editor recorded no argv ({error}); {}",
                        diagnostics.hint()
                    )
                });
                diagnostics.record(format!("{route:?} {name:?} {line:?} argv={recorded:?}"));
                let mut expected: Vec<String> = line.map(|l| format!("+{l}")).into_iter().collect();
                expected.push(format!("./{name}"));
                assert_eq!(
                    recorded.lines().collect::<Vec<_>>(),
                    expected,
                    "{route:?}: file name {name:?} must reach the editor as a file operand; {}",
                    diagnostics.hint()
                );
                assert!(
                    workspace.path().join(format!("./{name}")).is_file(),
                    "the operand names the clicked file"
                );
            }
        }
    }
}

/// The `vim` and `nvim` binaries on `PATH`.
#[cfg(unix)]
fn vim_family_on_path() -> Vec<(String, PathBuf)> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    ["nvim", "vim"]
        .iter()
        .filter_map(|name| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
                .map(|found| (name.to_string(), found))
        })
        .collect()
}

/// With a real vim-family editor, clicking a file named `+!touch X`
/// opens it as a file on both routes and runs nothing. The template, a user's
/// own `editor.open-command`, has no `--`, so only the file operand protects it.
/// Its `+!touch CONTROL` word proves the editor runs `+` commands here.
#[cfg(unix)]
#[test]
fn test_click_to_open_real_vim_runs_no_command_from_a_file_name() {
    let diagnostics = TestDiagnostics::new("real-vim-file-operand");
    let editors = vim_family_on_path();
    if editors.is_empty() {
        diagnostics.record("skipped: neither nvim nor vim is on PATH");
        ci_skip_tracker::skip_void!("neither nvim nor vim is on PATH");
    }
    let name = "+!touch X";
    for (editor, binary) in editors {
        let mode = if editor == "nvim" {
            "--headless"
        } else {
            "-Es"
        };
        let template = format!(
            "{} {mode} -u NONE -i NONE -n '+!touch CONTROL' +{{line}} {{file}} +qa!",
            shell_words::quote(&binary.display().to_string())
        );
        for route in [OpenRoute::ExternalMux, OpenRoute::InViewer] {
            let workspace = tempfile::tempdir().expect("create vim workspace");
            fs::write(workspace.path().join(name), "fixture\n").expect("create fixture file");
            click_and_run_editor(
                route,
                workspace.path(),
                &template,
                name,
                None,
                "\u{0}never printed",
                &diagnostics,
            );
            let control = workspace.path().join("CONTROL");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !control.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            diagnostics.record(format!(
                "{editor} {route:?}: CONTROL={} X={}",
                control.exists(),
                workspace.path().join("X").exists()
            ));
            assert!(
                control.exists(),
                "{editor} {route:?}: the control `+` command did not run, so the check proves nothing; {}",
                diagnostics.hint()
            );
            assert!(
                !workspace.path().join("X").exists(),
                "{editor} {route:?}: a file name ran as an editor command; {}",
                diagnostics.hint()
            );
        }
    }
}
