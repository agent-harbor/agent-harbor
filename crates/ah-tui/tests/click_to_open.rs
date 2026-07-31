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
use ah_tui::view_model::session_viewer_model::{
    GutterConfig, SessionViewerMode, SessionViewerViewModel,
};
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
        vec!["nvim", "+42", "src/foo.rs"]
    );
    // Column-aware template (VS Code-style) keeps file:line:col.
    assert_eq!(
        build_open_command("code -g {file}:{line}:{col}", "a/b.rs", Some(3), Some(9)),
        vec!["code", "-g", "a/b.rs:3:9"]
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
                assert_eq!(command, vec!["nvim", "+42", "src/foo.rs"]);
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
                &vec!["nvim".to_string(), "src/foo.rs".to_string()],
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
    use std::time::{Duration, Instant};

    const MARKER: &str = "CTO-EDITOR-PTY-MARKER";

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

    // Pump the pane's PTY until the spawned command's marker output is folded into
    // its terminal state — proof the editor command really ran inside the pane.
    //
    // This budget covers a real process spawn, not just the pump loop: the editor
    // stand-in has to be fork/exec'd into the pane's PTY before it can emit
    // anything. On macOS that path goes through the SIP-protected shell, whose
    // exec incurs code-signature validation, and this binary is NOT in nextest's
    // `host-interactive-e2e` group (its sibling `e2e_click_to_open` is), so it
    // runs at full workspace parallelism. Under a saturated runner the spawn
    // alone can outlast a 5s budget — that is what failed here, at 10.5s wall
    // with the old value, while the same test passes in 0.55s in isolation.
    //
    // 20s absorbs that scheduling latency and still leaves wide margin under
    // nextest's 60s hard kill for this profile (30s slow-timeout x 2), so a real
    // regression — the editor never spawning, or spawning without a PTY — still
    // fails here on the assertion below rather than as an opaque termination.
    // Lengthening it cannot mask a defect: the marker is emitted only by the
    // spawned process, so no amount of waiting invents one.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut pane_text = String::new();
    let mut found = false;
    while Instant::now() < deadline {
        session.pump_interactive_panes();
        pane_text = hosted_pane_text(&session, &id);
        if pane_text.contains(MARKER) {
            found = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        found,
        "spawned editor's output must appear in the pane's PTY; pane was:\n{pane_text}"
    );

    // And it renders through the hosted full-screen view onto the frame.
    let terminal = render(&mut session);
    let screen = buffer_text(terminal.backend());
    assert!(
        screen.contains(MARKER),
        "editor output must render in the hosted view; screen was:\n{screen}"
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
    use sysinfo::{Pid as SysPid, ProcessStatus, System};

    #[derive(Clone, Copy)]
    struct Identity {
        pid: i32,
        start_time: u64,
    }

    fn capture_identity(pid: i32) -> Option<Identity> {
        let system = System::new_all();
        let process = system.process(SysPid::from_u32(pid.try_into().ok()?))?;
        Some(Identity {
            pid,
            start_time: process.start_time(),
        })
    }

    fn identity_alive(identity: Identity) -> bool {
        let system = System::new_all();
        system.process(SysPid::from_u32(identity.pid as u32)).is_some_and(|process| {
            process.start_time() == identity.start_time && process.status() != ProcessStatus::Zombie
        })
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
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         printf '%s\\n' \"$$\" > '{}'\n\
         setsid sh -c 'trap \"\" TERM HUP INT; printf \"%s\\n\" \"$$\" > \"{}\"; while :; do sleep 30; done' &\n\
         trap '' TERM HUP INT\n\
         wait\n",
        root_pid_path.display(),
        descendant_pid_path.display()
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
