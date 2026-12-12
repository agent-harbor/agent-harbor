// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe, the screen-only checks (Live-Upgrades.md § Versions no
//! declaration covers, OD-20): the agent in a terminal quits, a resume shows the
//! earlier reply, and a turn ends at the measured idle prompt.
//!
//! No mocks: tmux is real, on a private socket, and the "agent" is a real shell
//! script that draws a Claude-Code-shaped prompt, answers the first prompt with the
//! scenario's reply and prints a resume hint when it quits. A script stands in
//! for an agent here because the five real agents, the scenario mock and their
//! provider endpoints are the lab's (`probe_lab_agents.rs`, run on a host that
//! has them, `AH_PROBE_LAB=1`); this file checks the driver's own logic: what it
//! types, what it waits for, how it reads the screen, and that it reports each
//! way a build can fail the checks as that check failing.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use ah_test_process_tree::write_executable;
use std::path::PathBuf;
use std::time::Duration;

use ah_agent_activity::{
    LabSession, PrivateTmux, PromptFrame, QuitSteps, RequestLog, ScreenObservation, TurnEndMarker,
    run_screen_checks,
};

/// A fake agent: the prompt is `❯ `, the first prompt is answered with `Lab reply.`, the
/// second with `Lab reply two.`, each model request is logged as the mock logs it, and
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
  # What the agent sends the model after a resume: `forget` and `shows` (which
  # draws the earlier reply but does not send the earlier turn) drop the history.
  case "$MODE" in forget|shows) rm -f "$FAKE_HOME/prompts" ;; esac
fi
# One model request, logged as the mock logs it: the body holds every earlier
# prompt the agent remembers and this one.
ask() {
  earlier=$(tr '\n' ' ' < "$FAKE_HOME/prompts" 2>/dev/null)
  printf '{"type":"request","body":{"messages":"%s%s"}}\n' "$earlier" "$1" >> "$REQUEST_LOG"
  echo "$1" >> "$FAKE_HOME/prompts"
}
[ "$MODE" = "sigint" ] && trap 'hint; exit 0' INT
while :; do
  printf '\n────────\n❯ '
  read -r line || exit 0
  case "$line" in
  "probe turn one")
    ask "$line"
    echo "agent turn-boundary started" >> "$TURN_MARKER"
    if [ "$MODE" = "dialog" ]; then
      # The reply is on the screen, but a dialog has replaced the prompt.
      echo "Lab reply."
      printf '\nDo you want to proceed?\n 1. Yes\n 2. Yes, and do not ask again\n 3. No\n 4. No, and tell me why\n Esc to cancel\n'
      sleep 600
    fi
    echo "Lab reply." | tee -a "$state"
    [ "$MODE" = "nohook" ] || echo "agent turn-boundary ended" >> "$TURN_MARKER"
    ;;
  "probe turn two")
    ask "$line"
    echo "Lab reply two."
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
    // Written in a child process, so no process another test thread spawns
    // can inherit a write descriptor and make its exec fail with ETXTBSY.
    write_executable(&agent, FAKE_AGENT).unwrap();
    std::fs::create_dir(dir.path().join("work")).unwrap();
    Fixture { dir, agent }
}

fn request_log(fixture: &Fixture) -> PathBuf {
    fixture.dir.path().join("requests.log")
}

fn marker(fixture: &Fixture) -> PathBuf {
    fixture.dir.path().join("turn-end.marker")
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
            (
                "REQUEST_LOG".into(),
                request_log(fixture).display().to_string(),
            ),
            ("TURN_MARKER".into(), marker(fixture).display().to_string()),
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ],
        cwd: fixture.dir.path().join("work"),
        executable: fixture.agent.clone(),
        idle_prompt: "❯ ".to_string(),
        prompt_frame: PromptFrame::Bare,
        quit: QuitSteps::Text("/exit".into()),
        reply: "Lab reply.".to_string(),
        request_log: Some(RequestLog::new(request_log(fixture))),
        turn_end: Some(TurnEndMarker {
            path: marker(fixture),
            expect: "turn-boundary ended".to_string(),
        }),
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
            resume_history_sent: Some(true),
            turn_end_fired: Some(true),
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
    write_executable(&copy, FAKE_AGENT).unwrap();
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

/// The terminal's exit status once it is known, or `None` after `timeout`.
fn exit_status_within(terminal: &PrivateTmux, timeout: Duration) -> Option<i32> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let status = terminal.exit_status().unwrap();
        if status.is_some() || std::time::Instant::now() >= deadline {
            return status;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// tmux marks a pane dead when the program's terminal closes, which can be
/// before the server has reaped the program and learned how it ended. Read
/// in that window, a clean exit showed as a signal's `-1`. A program that
/// closes its terminal (ignoring the hangup that follows) two seconds before
/// it exits holds the window open: its own status is read, once tmux knows
/// it.
#[test]
fn an_exit_status_is_not_read_before_tmux_knows_it() {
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
            "trap '' HUP; exec 0<&- 1>&- 2>&-; sleep 2; exit 3".into(),
        ],
    )
    .expect("tmux starts");
    assert_eq!(
        exit_status_within(&terminal, Duration::from_secs(10)),
        Some(3)
    );
}

/// A tmux that lost the `SIGCHLD` of its pane's program, as one before 3.6
/// built with utempter can: the pane is dead, and how the program ended is
/// known only once the server reaps it on a later `SIGCHLD`. This stand-in's
/// server learns the program's status (0) on the first `SIGCHLD` it gets, and
/// never otherwise; it fills in each `-F` format it is given.
const LOST_SIGCHLD_TMUX: &str = r##"#!/bin/sh
state=$(dirname "$0")
case " $* " in
*" new-session "*)
  sh -c 'trap "kill \$! 2>/dev/null; exit 0" TERM
trap "kill \$! 2>/dev/null; echo 0 > \"\$0\"; exit 0" CHLD
sleep 60 & wait' "$state/status" </dev/null >/dev/null 2>&1 &
  echo $! > "$state/server" ;;
*" list-panes "*)
  for format; do :; done
  status=$(cat "$state/status" 2>/dev/null)
  printf '%s\n' "$format" | sed -e 's/#{pane_dead}/1/g' \
    -e "s/#{pane_dead_status}/$status/g" -e 's/#{pane_dead_signal}//g' \
    -e "s/#{pid}/$(cat "$state/server")/g" ;;
*" kill-server "*)
  kill "$(cat "$state/server")" 2>/dev/null ;;
esac
"##;

/// The probe's quits failed now and then because tmux lost the `SIGCHLD` of
/// the agent that quit: the agent stayed an unreaped zombie, its pane dead
/// with no status, and `quit_exits` waited out the whole timeout. While the
/// end is unknown the server is sent a `SIGCHLD`, so it reaps.
#[test]
fn a_program_whose_sigchld_tmux_lost_is_reaped_and_its_status_read() {
    let dir = tempfile::tempdir().unwrap();
    write_executable(dir.path().join("tmux"), LOST_SIGCHLD_TMUX).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let env = vec![(
        "PATH".to_string(),
        format!("{}:{path}", dir.path().display()),
    )];
    let terminal =
        PrivateTmux::start(dir.path(), &env, &["agent".into()]).expect("the stand-in starts");
    assert_eq!(
        exit_status_within(&terminal, Duration::from_secs(5)),
        Some(0)
    );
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
        .reliable_output()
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

/// The screen shows the earlier reply but the resumed agent does not send the
/// earlier turn to the model: the history was drawn, not restored.
#[test]
fn a_resume_that_draws_the_history_but_does_not_send_it_fails_that_check_only() {
    let fixture = fixture();
    let observed = run_screen_checks(&session(&fixture, "shows")).expect("tmux runs");
    assert!(observed.resume_shows_reply);
    assert_eq!(observed.resume_history_sent, Some(false));
}

#[test]
fn a_resume_that_shows_nothing_leaves_the_history_check_unmade() {
    let fixture = fixture();
    let observed = run_screen_checks(&session(&fixture, "forget")).expect("tmux runs");
    assert!(!observed.resume_shows_reply);
    // No second turn is typed into a resume that did not show the first.
    assert_eq!(observed.resume_history_sent, None);
}

/// Without a request log the check is not made, which is not a failure.
#[test]
fn a_session_with_no_request_log_leaves_the_history_check_unmade() {
    let fixture = fixture();
    let session = LabSession {
        request_log: None,
        ..session(&fixture, "ok")
    };
    let observed = run_screen_checks(&session).expect("tmux runs");
    assert!(observed.resume_shows_reply);
    assert_eq!(observed.resume_history_sent, None);
}

/// The agent's own turn-end signal is what the marker records: an agent whose
/// hook does not fire fails that check, and nothing else.
#[test]
fn an_agent_whose_turn_end_hook_does_not_fire_fails_that_check_only() {
    let fixture = fixture();
    let session = LabSession {
        ready_timeout: Duration::from_secs(3),
        ..session(&fixture, "nohook")
    };
    let observed = run_screen_checks(&session).expect("tmux runs");
    assert!(observed.turn_ends_at_idle && observed.quit_exits && observed.resume_shows_reply);
    assert_eq!(observed.turn_end_fired, Some(false));
}

#[test]
fn a_session_with_no_turn_end_marker_leaves_that_check_unmade() {
    let fixture = fixture();
    let session = LabSession {
        turn_end: None,
        ..session(&fixture, "ok")
    };
    let observed = run_screen_checks(&session).expect("tmux runs");
    assert_eq!(observed.turn_end_fired, None);
}

/// Only a line with what the agent's signal says counts: a line from another
/// edge (a start) is not the turn's end.
#[test]
fn a_marker_with_only_other_lines_is_not_a_turn_end() {
    let dir = tempfile::tempdir().unwrap();
    let marker = TurnEndMarker {
        path: dir.path().join("marker"),
        expect: "turn-boundary ended".to_string(),
    };
    assert!(!marker.fired(), "no file yet");
    std::fs::write(&marker.path, "agent turn-boundary started\n").unwrap();
    assert!(!marker.fired());
    std::fs::write(
        &marker.path,
        "agent turn-boundary started\nagent turn-boundary ended\n",
    )
    .unwrap();
    assert!(marker.fired());
}
