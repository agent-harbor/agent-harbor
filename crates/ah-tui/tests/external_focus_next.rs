// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Next in inbox under an external multiplexer
//! (`specs/Agent-Activity-TUI-PRD.md` § "What Next does to the screen", the
//! 2026-11-19 amendment; `specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md`
//! § External focus commands).
//!
//! Layer: the real `SwitchableSession` the live recorder builds, its real
//! key router, the real `PaneNavigator` and a real child process. The stand-ins
//! are the inbox (a fake source that records what it was asked) and the
//! user's focus command, a shell script this test writes: it records its argv
//! and exits 0 (the pane is in front) or 1 (it could not focus it, saying so
//! on stderr). No local multiplexer is consulted (`NoLocalFocus`): the
//! command is the only way to focus.

// Unix-only by construction: every case's command stand-in is a `#!/bin/sh`
// script made executable with `PermissionsExt::from_mode`, and one case
// stops a leftover process with `libc::kill`. Windows runs no script by its
// shebang.
#![cfg(unix)]

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use ah_recorder::TerminalState;
use ah_tui::external_focus::{
    MultiplexerNavigation, NavigationTarget, NoLocalFocus, PaneNavigator, PaneRecord,
};
use ah_tui::settings::Settings;
use ah_tui::switchable::{
    InboxSource, InboxStep, LiveKeyOutcome, SwitchableSession, TerminalModeSwitch,
};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const WIDTH: u16 = 200;
const HEIGHT: u16 = 20;

#[derive(Default)]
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

/// What the fake inbox was asked: the steps it followed in this window and
/// the ones it only advanced past (their pane was focused).
#[derive(Default)]
struct Asked {
    followed: Vec<InboxStep>,
    advanced: Vec<InboxStep>,
}

/// An inbox of one waiting session, `s-1`, whose pane record is `pane`.
struct FakeInbox {
    pane: PaneRecord,
    asked: Arc<Mutex<Asked>>,
}

impl InboxSource for FakeInbox {
    fn count(&self) -> usize {
        1
    }
    fn step(&mut self, step: InboxStep) {
        self.asked.lock().unwrap().followed.push(step);
    }
    fn target(&self, _step: InboxStep) -> Option<NavigationTarget> {
        Some(NavigationTarget {
            session_id: "s-1".to_string(),
            session_name: Some("fix login".to_string()),
            pane: self.pane.clone(),
        })
    }
    fn advance(&mut self, step: InboxStep) {
        self.asked.lock().unwrap().advanced.push(step);
    }
}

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
    let task_entry =
        SessionViewerViewModel::build_task_entry_view_model(&deps, "next", None, &Theme::default());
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
        "next",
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

/// A focus command that writes its arguments, one per line, to `argv` in
/// `dir` and exits `code`; on a failure it says why on stderr.
fn fake_focus_command(dir: &Path, code: i32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("focus-pane");
    let argv = dir.join("argv");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nif [ {code} -ne 0 ]; then echo 'no such pane' >&2; fi\nexit {code}\n",
            argv.display()
        ),
    )
    .expect("write the focus command");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    script
}

/// The session with the inbox and a navigator whose focus command is the
/// fake one exiting `code`: `[<script>, --host={host}, {window_id}, {pane},
/// {mux_session}, {session_id}, {local_host}]`.
fn session_with(code: i32, dir: &Path) -> (SwitchableSession, Arc<Mutex<Asked>>) {
    let mut session = live_session();
    let asked = Arc::new(Mutex::new(Asked::default()));
    session.set_inbox_source(Some(Box::new(FakeInbox {
        pane: PaneRecord {
            host: Some("build-host".to_string()),
            multiplexer: Some("tmux".to_string()),
            window_id: Some("@3".to_string()),
            pane: Some("%7".to_string()),
            ..PaneRecord::default()
        },
        asked: Arc::clone(&asked),
    })));
    let script = fake_focus_command(dir, code);
    let commands = MultiplexerNavigation {
        focus_command: Some(
            [
                script.to_str().expect("utf-8 path"),
                "--host={host}",
                "{window_id}",
                "{pane}",
                "{mux_session}",
                "{session_id}",
                "{local_host}",
            ]
            .map(str::to_string)
            .to_vec(),
        ),
        locate_command: None,
        command_timeout: Some(5),
    };
    session.set_pane_navigator(Some(PaneNavigator::new(
        Box::new(NoLocalFocus),
        commands,
        Some("viewer-host".to_string()),
    )));
    (session, asked)
}

fn next(session: &mut SwitchableSession) -> LiveKeyOutcome {
    session
        .handle_live_key(
            KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT),
            false,
            &mut NoSwitch,
        )
        .expect("Alt+]")
}

fn status_row(session: &mut SwitchableSession) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..WIDTH).map(|x| buffer[(x, HEIGHT - 1)].symbol()).collect()
}

/// Exit 0: the focus command received the substituted argv (the element
/// whose placeholder has no value, `{mux_session}`, left out, not passed
/// empty), the inbox advanced past the item without following it, so this
/// window keeps its session, and no notice is shown.
#[test]
fn next_focuses_the_targets_pane_and_the_window_keeps_its_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut session, asked) = session_with(0, dir.path());
    assert!(matches!(
        next(&mut session),
        LiveKeyOutcome::Inbox(InboxStep::Next)
    ));
    let argv = std::fs::read_to_string(dir.path().join("argv")).expect("the command ran");
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        ["--host=build-host", "@3", "%7", "s-1", "viewer-host"]
    );
    let asked = asked.lock().unwrap();
    assert_eq!(asked.advanced, [InboxStep::Next]);
    assert!(asked.followed.is_empty(), "the window keeps its session");
    drop(asked);
    assert!(!status_row(&mut session).contains("focus-command"));
}

/// Exit 1: the step falls through to following the item in this window, and
/// the command's stderr is the status row's notice.
#[test]
fn next_follows_in_the_window_when_the_focus_command_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut session, asked) = session_with(1, dir.path());
    assert!(matches!(
        next(&mut session),
        LiveKeyOutcome::Inbox(InboxStep::Next)
    ));
    assert!(dir.path().join("argv").exists(), "the command ran");
    let asked = asked.lock().unwrap();
    assert_eq!(asked.followed, [InboxStep::Next], "followed in this window");
    assert!(asked.advanced.is_empty());
    drop(asked);
    let row = status_row(&mut session);
    assert!(
        row.contains("\u{26a0} focus-command: no such pane"),
        "the notice: {row:?}"
    );
}

/// A command that runs past `command-timeout` is killed and the step
/// follows in the window; the notice says it timed out.
#[test]
fn a_focus_command_that_hangs_is_killed_at_its_timeout() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("hang");
    std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("write");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let navigator = PaneNavigator::new(
        Box::new(NoLocalFocus),
        MultiplexerNavigation {
            focus_command: Some(vec![script.to_str().unwrap().to_string()]),
            locate_command: None,
            command_timeout: Some(1),
        },
        None,
    );
    let started = std::time::Instant::now();
    let outcome = navigator.focus(&NavigationTarget {
        session_id: "s-1".to_string(),
        ..NavigationTarget::default()
    });
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(
        outcome,
        ah_tui::external_focus::FocusOutcome::NotFocused {
            notice: Some("focus-command timed out after 1s".to_string())
        }
    );
}

/// The locate command fills an incomplete record before the focus command
/// runs with it.
#[test]
fn the_locate_command_fills_an_incomplete_record() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let locate = dir.path().join("locate");
    std::fs::write(
        &locate,
        "#!/bin/sh\nprintf '{\"host\":\"h2\",\"window_id\":\"@9\",\"pane\":\"%%4\"}'\n",
    )
    .expect("write");
    std::fs::set_permissions(&locate, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let focus = fake_focus_command(dir.path(), 0);
    let navigator = PaneNavigator::new(
        Box::new(NoLocalFocus),
        MultiplexerNavigation {
            focus_command: Some(
                [focus.to_str().unwrap(), "{host}", "{window_id}", "{pane}"]
                    .map(str::to_string)
                    .to_vec(),
            ),
            locate_command: Some(vec![
                locate.to_str().unwrap().to_string(),
                "{session_id}".to_string(),
            ]),
            command_timeout: None,
        },
        None,
    );
    let outcome = navigator.focus(&NavigationTarget {
        session_id: "s-1".to_string(),
        ..NavigationTarget::default()
    });
    assert_eq!(outcome, ah_tui::external_focus::FocusOutcome::Focused);
    let argv = std::fs::read_to_string(dir.path().join("argv")).expect("the command ran");
    assert_eq!(argv.lines().collect::<Vec<_>>(), ["h2", "@9", "%4"]);
}

/// A focus command that exits 0 while a process it left behind keeps its
/// stdout and stderr open (as an `ssh` whose `ControlPersist` master lingers
/// does) has focused the pane: Next does not wait for that process, nor
/// until the timeout.
#[test]
fn a_command_whose_leftover_process_holds_its_pipes_is_done_when_it_exits() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("focus-and-linger");
    let pid_file = dir.path().join("lingering.pid");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nexit 0\n",
            pid_file.display()
        ),
    )
    .expect("write");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let navigator = PaneNavigator::new(
        Box::new(NoLocalFocus),
        MultiplexerNavigation {
            focus_command: Some(vec![script.to_str().unwrap().to_string()]),
            locate_command: None,
            command_timeout: Some(3),
        },
        None,
    );
    let started = std::time::Instant::now();
    let outcome = navigator.focus(&NavigationTarget {
        session_id: "s-1".to_string(),
        ..NavigationTarget::default()
    });
    let elapsed = started.elapsed();
    // The leftover `sleep` is this test's own grandchild: stop it by the pid
    // the script recorded.
    if let Some(pid) = std::fs::read_to_string(&pid_file)
        .ok()
        .and_then(|pid| pid.trim().parse::<i32>().ok())
    {
        // SAFETY: plain kill(2) of the pid this test's script started.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert_eq!(outcome, ah_tui::external_focus::FocusOutcome::Focused);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "Next waited {elapsed:?} for the leftover process"
    );
}

/// A command that times out after writing to stderr has that line in its
/// notice.
#[test]
fn a_timed_out_commands_stderr_is_in_its_notice() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("hang-loudly");
    std::fs::write(
        &script,
        "#!/bin/sh\necho 'waiting for the bastion' >&2\nexec sleep 30\n",
    )
    .expect("write");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let navigator = PaneNavigator::new(
        Box::new(NoLocalFocus),
        MultiplexerNavigation {
            focus_command: Some(vec![script.to_str().unwrap().to_string()]),
            locate_command: None,
            command_timeout: Some(1),
        },
        None,
    );
    let outcome = navigator.focus(&NavigationTarget {
        session_id: "s-1".to_string(),
        ..NavigationTarget::default()
    });
    assert_eq!(
        outcome,
        ah_tui::external_focus::FocusOutcome::NotFocused {
            notice: Some("focus-command timed out after 1s: waiting for the bastion".to_string())
        }
    );
}
