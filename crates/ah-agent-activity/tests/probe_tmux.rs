// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe, the screen-only checks (Live-Upgrades.md § Versions no
//! declaration covers, OD-20): the agent in a terminal quits, a resume shows the
//! earlier reply, and a turn ends at the measured idle prompt.
//!
//! No mocks: tmux is real, on a private socket, and the "agent" is a real shell
//! script that draws a Claude-Code-shaped prompt, answers `say hi` with the
//! scenario's reply and prints a resume hint when it quits. A script stands in
//! for an agent here because the five real agents, the scenario mock and their
//! provider endpoints are the lab's (`probe_lab_agents.rs`, run on a host that
//! has them, `AH_PROBE_LAB=1`); this file checks the driver's own logic: what it
//! types, what it waits for, how it reads the screen, and that it reports each
//! way a build can fail the checks as that check failing.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use ah_agent_activity::{
    LabSession, PrivateTmux, PromptFrame, QuitSteps, ScreenObservation, run_screen_checks,
};

/// A fake agent: the prompt is `❯ `, `say hi` is answered with `Lab reply.`, and
/// `QUIT_WORD` quits with a resume hint. `MODE` makes it misbehave in one way.
const FAKE_AGENT: &str = r#"#!/bin/sh
# usage: fake-agent [--resume ID]
# The conversation id is made on the first run and must be given back to resume.
state="$FAKE_HOME/history"
[ -f "$FAKE_HOME/id" ] || echo "conv-$$-0123456789" > "$FAKE_HOME/id"
id=$(cat "$FAKE_HOME/id")
hint() {
  echo "Resume this session with:"
  echo "fake --resume $id"
}
echo "fake agent v1"
[ "$MODE" = "tip" ] && echo "tip: use --resume to continue a conversation"
if [ "$1" = "--resume" ]; then
  echo "$2" >> "$FAKE_HOME/resumed"
  if [ "$2" != "$id" ]; then echo "no such conversation: $2"; exit 1; fi
  [ "$MODE" = "forget" ] || cat "$state" 2>/dev/null
fi
[ "$MODE" = "sigint" ] && trap 'hint; exit 0' INT
while :; do
  printf '\n────────\n❯ '
  read -r line || exit 0
  case "$line" in
  "say hi")
    if [ "$MODE" = "dialog" ]; then
      # The reply is on the screen, but a dialog has replaced the prompt.
      echo "Lab reply."
      printf '\nDo you want to proceed?\n 1. Yes\n 2. Yes, and do not ask again\n 3. No\n 4. No, and tell me why\n Esc to cancel\n'
      sleep 600
    fi
    echo "Lab reply." | tee -a "$state"
    ;;
  "$QUIT_WORD")
    [ "$MODE" = "stay" ] && continue
    [ "$MODE" = "tip" ] || hint
    [ "$MODE" = "crash" ] && exit 1
    exit 0
    ;;
  esac
done
"#;

struct Fixture {
    dir: tempfile::TempDir,
    agent: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("fake-agent");
    std::fs::write(&agent, FAKE_AGENT).unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir(dir.path().join("work")).unwrap();
    Fixture { dir, agent }
}

fn session(fixture: &Fixture, mode: &str) -> LabSession {
    LabSession {
        launch: vec![fixture.agent.display().to_string()],
        resume_template: "{exe} --resume {id}".to_string(),
        resume_id_after: "--resume ".to_string(),
        env: vec![
            ("MODE".into(), mode.into()),
            ("QUIT_WORD".into(), "/exit".into()),
            ("FAKE_HOME".into(), fixture.dir.path().display().to_string()),
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ],
        cwd: fixture.dir.path().join("work"),
        executable: fixture.agent.clone(),
        idle_prompt: "❯ ".to_string(),
        prompt_frame: PromptFrame::Bare,
        quit: QuitSteps::Text("/exit".into()),
        reply: "Lab reply.".to_string(),
        ready_timeout: Duration::from_secs(10),
    }
}

#[test]
fn a_healthy_agent_passes_every_screen_check() {
    let fixture = fixture();
    let observed = run_screen_checks(&session(&fixture, "ok")).expect("tmux runs");
    assert_eq!(
        observed,
        ScreenObservation {
            turn_ends_at_idle: true,
            quit_exits: true,
            resume_shows_reply: true,
        }
    );
    // The resume was made with the id the first run printed, and only once.
    let id = std::fs::read_to_string(fixture.dir.path().join("id")).unwrap();
    let resumed = std::fs::read_to_string(fixture.dir.path().join("resumed")).unwrap();
    assert_eq!(resumed.trim(), id.trim());
}

#[test]
fn an_agent_that_exits_with_an_error_on_quit_fails_quit_exits_at_once() {
    let fixture = fixture();
    let started = std::time::Instant::now();
    let observed = run_screen_checks(&session(&fixture, "crash")).expect("tmux runs");
    assert!(observed.turn_ends_at_idle);
    assert!(!observed.quit_exits, "status 1 is not a clean quit");
    assert!(!observed.resume_shows_reply);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "a crash does not wait for the quit timeout"
    );
}

/// A resume is made with the id the quit printed: the fake refuses any other,
/// so a driver that took the wrong text (a tip that mentions `--resume`) fails.
#[test]
fn a_tip_that_mentions_the_resume_flag_is_not_a_conversation_id() {
    let fixture = fixture();
    let observed = run_screen_checks(&session(&fixture, "tip")).expect("tmux runs");
    assert!(observed.quit_exits);
    assert!(!observed.resume_shows_reply);
    assert!(
        !fixture.dir.path().join("resumed").exists(),
        "no resume was attempted: the quit printed no id"
    );
}

/// The agent that quits on keys (`C-c`, as agy does) rather than a command.
#[test]
fn a_quit_by_keys_is_driven_and_its_resume_hint_read() {
    let fixture = fixture();
    let session = LabSession {
        quit: QuitSteps::Keys(vec!["C-c".into()]),
        ..session(&fixture, "sigint")
    };
    let observed = run_screen_checks(&session).expect("tmux runs");
    assert!(observed.quit_exits);
    assert!(observed.resume_shows_reply);
}

/// A path with a space and a `$` reaches the program intact: tmux would
/// otherwise run a one-word command through a shell.
#[test]
fn an_executable_in_an_awkward_path_is_started_as_given() {
    let fixture = fixture();
    let awkward = fixture.dir.path().join("a dir with $HOME");
    std::fs::create_dir(&awkward).unwrap();
    let copy = awkward.join("fake-agent");
    std::fs::copy(&fixture.agent, &copy).unwrap();
    let session = LabSession {
        launch: vec![copy.display().to_string()],
        executable: copy,
        ..session(&fixture, "ok")
    };
    let observed = run_screen_checks(&session).expect("tmux runs");
    assert!(observed.turn_ends_at_idle && observed.quit_exits && observed.resume_shows_reply);
}

#[test]
fn an_agent_that_does_not_quit_fails_quit_exits_and_has_no_resume() {
    let fixture = fixture();
    let session = LabSession {
        ready_timeout: Duration::from_secs(3),
        ..session(&fixture, "stay")
    };
    let observed = run_screen_checks(&session).expect("tmux runs");
    assert!(observed.turn_ends_at_idle);
    assert!(!observed.quit_exits);
    // A resume needs the id the quit printed: without it nothing was shown.
    assert!(!observed.resume_shows_reply);
}

#[test]
fn a_resume_that_forgets_the_earlier_reply_fails_that_check_only() {
    let fixture = fixture();
    let observed = run_screen_checks(&session(&fixture, "forget")).expect("tmux runs");
    assert!(observed.turn_ends_at_idle);
    assert!(observed.quit_exits);
    assert!(!observed.resume_shows_reply);
}

#[test]
fn a_turn_that_ends_in_a_dialog_does_not_end_at_the_idle_prompt() {
    let fixture = fixture();
    let session = LabSession {
        ready_timeout: Duration::from_secs(3),
        ..session(&fixture, "dialog")
    };
    let observed = run_screen_checks(&session).expect("tmux runs");
    assert!(!observed.turn_ends_at_idle);
}

/// The terminal wrapper on its own: a private socket per session, the screen as
/// text, typed keys, and the exit of the pane's process.
#[test]
fn the_terminal_shows_what_the_program_draws_and_reports_its_exit() {
    let dir = tempfile::tempdir().unwrap();
    let env = vec![(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    )];
    let terminal = PrivateTmux::start(
        dir.path(),
        &env,
        &[
            "sh".into(),
            "-c".into(),
            "echo ready; read x; echo got:$x; exit 3".into(),
        ],
    )
    .expect("tmux starts");
    wait_for(&terminal, |screen| screen.contains("ready"));
    assert_eq!(terminal.exit_status().unwrap(), None);
    terminal.send_text("abc").unwrap();
    terminal.send_key("Enter").unwrap();
    wait_for(&terminal, |screen| screen.contains("got:abc"));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while terminal.exit_status().unwrap().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(terminal.exit_status().unwrap(), Some(3));
}

#[test]
fn a_program_ended_by_a_signal_reports_minus_one() {
    let dir = tempfile::tempdir().unwrap();
    let env = vec![(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    )];
    let terminal = PrivateTmux::start(
        dir.path(),
        &env,
        &["sh".into(), "-c".into(), "kill -9 $$".into()],
    )
    .expect("tmux starts");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while terminal.exit_status().unwrap().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(terminal.exit_status().unwrap(), Some(-1));
}

#[test]
fn dropping_the_terminal_ends_its_server_and_what_it_ran() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("alive");
    let env = vec![(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    )];
    let socket;
    {
        let terminal = PrivateTmux::start(
            dir.path(),
            &env,
            &[
                "sh".into(),
                "-c".into(),
                format!("echo $$ > {}; sleep 600", marker.display()),
            ],
        )
        .expect("tmux starts");
        socket = terminal.socket().to_string();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(marker.exists(), "the program started");
    }
    let pid: i32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    // SAFETY: signal 0 only tests that the pid this test started exists.
    while unsafe { libc::kill(pid, 0) } == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_ne!(
        unsafe { libc::kill(pid, 0) },
        0,
        "the program is gone with its terminal"
    );
    let still_listed = std::process::Command::new("tmux")
        .args(["-L", &socket, "list-sessions"])
        .env_remove("TMUX")
        .output()
        .unwrap();
    assert!(!still_listed.status.success(), "the server is gone");
}

fn wait_for(terminal: &PrivateTmux, mut wanted: impl FnMut(&str) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let screen = terminal.screen().unwrap();
        if wanted(&screen) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "never showed what was expected: {screen}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
