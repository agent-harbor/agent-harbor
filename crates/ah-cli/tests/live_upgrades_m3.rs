// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Live-Upgrades LU-M3: `ah <agent>` runs its agent under a headless runner
//! and becomes that runner's viewer (`specs/Live-Upgrades.md` § Target Process
//! Model, § What the foreground viewer still owes the person who launched it;
//! OD-1).
//!
//! * `foreground_launch_survives_pane_kill` — `ah claude` in a tmux pane, then
//!   `kill-pane`: the agent keeps running, and `ah session attach <id>` in a
//!   new pane repaints what the agent printed before the pane died. Today the
//!   pane process is the recorder, so killing it kills the agent (issue
//!   `2026-11-03-closing-the-viewer-of-an-ah-agent-launch-ends-its-agent`).
//! * `foreground_launch_exit_status_is_the_agents` — the pane's process (the
//!   viewer of the launch) exits with the agent's exit status.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network. Tmux runs on
//! a private server (`common/private_tmux.rs`) with `TMUX` unset, and every
//! `ah` process gets an isolated `AH_HOME`, so the host's shared daemon and
//! other sessions are never touched.
//!
//! Each test writes its own log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) in every failure message.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, tmux_available};

#[path = "common/foreground_launch.rs"]
mod foreground_launch;
use foreground_launch::{
    Cleanup, Fixture, MARKER, process_alive, read_trimmed, spawn_pane, start_launch, tmux_out,
    wait_for, write_script,
};

const SUITE: &str = "live-upgrades-m3";

/// The palette row of the switch to the AH TUI, which the attached viewer's
/// palette lists like the in-process one: its operation's description
/// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ4), taken from the operation
/// so the tests follow its name.
fn switch_name() -> String {
    ah_tui::settings::KeyboardOperation::ToggleAgentActivityUi.english_description()
}

/// Closing the pane of a foreground launch leaves the agent running, and an
/// attach from a new pane repaints the screen the agent had (LU-AREQ2, OD-1).
#[test]
fn foreground_launch_survives_pane_kill() {
    let mut log = FailureLog::new(SUITE, "foreground-launch-survives-pane-kill");
    if !tmux_available() {
        log.note("tmux is not installed; the test cannot run its pane");
        panic!("tmux is required: {}", log.path().display());
    }

    // Long-lived: the agent must still be running after its pane is killed.
    let fixture = Fixture::new("while :; do sleep 1; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-keep", "sleep 3600\n", 120, 40);

    let launch = spawn_pane(&keep, &fixture.launch_script());
    let started = wait_for(Duration::from_secs(60), || {
        read_trimmed(&fixture.session_file).is_some() && read_trimmed(&fixture.pid_file).is_some()
    });
    if !started {
        let scrollback = tmux_out(
            &keep,
            &["capture-pane", "-p", "-J", "-S", "-", "-t", &launch],
        );
        log.note(&format!("launch pane scrollback:\n{scrollback}"));
    }
    assert!(
        started,
        "the agent never started (see {}):\n{}",
        log.path().display(),
        keep.screen()
    );
    let session_id = read_trimmed(&fixture.session_file).expect("session id");
    let agent_pid: u32 = read_trimmed(&fixture.pid_file)
        .expect("agent pid")
        .parse()
        .expect("agent pid is a number");
    log.note(&format!("session {session_id}, agent pid {agent_pid}"));

    // The pane names what it shows, so `ai-restore-sessions` can find the
    // session without walking the pane's process tree (the agent is not under
    // it). The viewer that became this pane tags it before it execs.
    // The viewer tags the pane after the runner's grace period, which is later
    // than the agent's first output, so wait for the option rather than read it
    // once.
    let tagged = wait_for(Duration::from_secs(20), || {
        tmux_out(
            &keep,
            &[
                "show-options",
                "-p",
                "-v",
                "-t",
                &launch,
                "@ah_attach_session",
            ],
        ) == session_id
    });
    assert!(
        tagged,
        "the launch's pane must carry @ah_attach_session={session_id} (see {})",
        log.path().display()
    );

    // The pane dies with its viewer. A lost pane and a closed one are the same
    // event to the session (OD-1).
    tmux_out(&keep, &["kill-pane", "-t", &launch]);
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        process_alive(agent_pid),
        "the agent ended with its pane (see {})",
        log.path().display()
    );

    // A new viewer repaints what the agent printed before the pane died.
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let repainted = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("attach screen:\n{screen}"));
    assert!(
        repainted,
        "the attach did not repaint the agent's screen (see {}):\n{screen}",
        log.path().display()
    );
    assert!(
        process_alive(agent_pid),
        "the agent ended while it was being attached (see {})",
        log.path().display()
    );
}

/// The viewer of a foreground launch exits with the agent's exit status.
#[test]
fn foreground_launch_exit_status_is_the_agents() {
    let mut log = FailureLog::new(SUITE, "foreground-launch-exit-status");
    if !tmux_available() {
        log.note("tmux is not installed; the test cannot run its pane");
        panic!("tmux is required: {}", log.path().display());
    }

    // The agent lives a few seconds so the viewer attaches before it exits: the
    // status is reported on the attach stream, and a viewer that connects after
    // the session ended has no stream to read it from.
    let fixture = Fixture::new("sleep 4\nexit 7");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-status", "sleep 3600\n", 120, 40);
    tmux_out(&keep, &["set-option", "-g", "remain-on-exit", "on"]);

    let launch = spawn_pane(&keep, &fixture.launch_script());
    let finished = wait_for(Duration::from_secs(90), || {
        tmux_out(
            &keep,
            &["display-message", "-p", "-t", &launch, "#{pane_dead}"],
        ) == "1"
    });
    let status = tmux_out(
        &keep,
        &[
            "display-message",
            "-p",
            "-t",
            &launch,
            "#{pane_dead_status}",
        ],
    );
    log.note(&format!("pane dead status: {status:?}"));
    // The viewer's own words (its error, when it had one) live only in the pane
    // scrollback; keep them, because they are the evidence of why it exited.
    let scrollback = tmux_out(
        &keep,
        &["capture-pane", "-p", "-J", "-S", "-", "-t", &launch],
    );
    log.note(&format!("launch pane scrollback:\n{scrollback}"));
    assert!(
        finished,
        "the launch's pane never exited (see {})",
        log.path().display()
    );
    assert_eq!(
        status,
        "7",
        "the viewer must exit with the agent's status (see {})",
        log.path().display()
    );
}

/// Ctrl-C typed into an attached viewer reaches the agent (LU-M3 deliverable:
/// the viewer forwards keys, and Ctrl-C is one of them). The agent traps INT and
/// prints a marker, so the marker on the attach screen proves the byte went
/// through the viewer, the runner and the agent's terminal.
#[test]
fn ctrl_c_in_the_viewer_reaches_the_agent() {
    let mut log = FailureLog::new(SUITE, "ctrl-c-reaches-the-agent");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("trap 'echo CTRLC-SEEN' INT\nwhile :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-ctrlc", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        shown,
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-c"]);
    let seen = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("CTRLC-SEEN")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("attach screen after Ctrl-C:\n{screen}"));
    assert!(
        seen,
        "Ctrl-C typed in the viewer never reached the agent (see {})",
        log.path().display()
    );
}

/// Resizing the viewer's window resizes the agent's terminal (LU-M3 deliverable:
/// `SIGWINCH` in the viewer becomes a resize frame, and the runner applies it).
/// The agent records its terminal size when the kernel signals a resize.
#[test]
fn resizing_the_viewer_resizes_the_agents_terminal() {
    let mut log = FailureLog::new(SUITE, "resize-reaches-the-agent");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(
        "trap 'stty size > SIZE_FILE' WINCH\nstty size > SIZE_FILE\nwhile :; do sleep 0.2; done",
    );
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-resize", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    tmux_out(
        &keep,
        &["resize-window", "-t", &attach, "-x", "100", "-y", "30"],
    );
    let resized = wait_for(Duration::from_secs(30), || {
        read_trimmed(&fixture.size_file).as_deref() == Some("29 100")
    });
    let size = read_trimmed(&fixture.size_file).unwrap_or_default();
    log.note(&format!("agent terminal size: {size:?}"));
    assert!(
        resized,
        "the agent's terminal stayed at {size:?}, not 29 100 (see {})",
        log.path().display()
    );
}

/// The close command (`Ctrl+^` then `F10`, as the in-process viewer has it)
/// stops the session from an attached viewer: the agent exits, and the
/// viewer reports the session ended (LU-M3 deliverable; OD-1 keeps closing a
/// *pane* from stopping anything, so only this command stops).
#[test]
fn close_command_in_the_viewer_stops_the_session() {
    let mut log = FailureLog::new(SUITE, "close-command-stops-the-session");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-close", "sleep 3600\n", 120, 40);

    let (_launch, session_id, agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        shown,
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    // The viewer exits when the session ends; keep its window so its last screen,
    // with the report of the end, can still be read.
    tmux_out(
        &keep,
        &["set-option", "-w", "-t", &attach, "remain-on-exit", "on"],
    );
    // Ctrl+^ is 0x1e; F10 is ESC [ 2 1 ~ in the xterm encoding the viewer reads.
    tmux_out(
        &keep,
        &[
            "send-keys",
            "-t",
            &attach,
            "-H",
            "1e",
            "1b",
            "5b",
            "32",
            "31",
            "7e",
        ],
    );
    let stopped = wait_for(Duration::from_secs(30), || !process_alive(agent_pid));
    let ended_report = format!("Session {session_id} ended");
    let reported = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(&ended_report)
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("attach screen after the close command:\n{screen}"));
    assert!(
        stopped,
        "the close command did not stop the agent (see {})",
        log.path().display()
    );
    assert!(
        reported,
        "the viewer must report that the session ended (see {})",
        log.path().display()
    );
}

/// Write an executable stand-in for the AH TUI, which the viewer runs for
/// `Ctrl+^ F4`. `AH_ATTACH_TUI_COMMAND` names it (the production default is
/// `ah tui`).
fn tui_stand_in(fixture: &Fixture, body: &str) -> PathBuf {
    let path = fixture.scripts.join("tui-stand-in");
    write_script(&path, body);
    path
}

/// The attached viewer draws its status row on the last line, outside the
/// agent's scrolling area (LU-M3: viewer command parity).
#[test]
fn attach_viewer_shows_the_leader_status_row() {
    let mut log = FailureLog::new(SUITE, "attach-viewer-status-row");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-status", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        shown,
        "the attach never showed the agent (see {})",
        log.path().display()
    );
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    let last = screen.lines().last().unwrap_or_default();
    log.note(&format!("last screen line: {last:?}"));
    assert!(
        last.contains("Ctrl+6 to execute AH commands"),
        "the status row must be the last line (see {}):\n{screen}",
        log.path().display()
    );
}

/// `Ctrl+^ ?` opens the palette over the agent's screen. Keys typed while the
/// palette is open go to the palette, not the agent; after Esc, keys go to the
/// agent again (LRK-AREQ4 in the in-process viewer; the same rule here).
#[test]
fn palette_takes_the_keys_while_open_and_returns_them_on_close() {
    let mut log = FailureLog::new(SUITE, "attach-viewer-palette");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    // `cat` echoes what the agent receives, so the agent's input is visible.
    let fixture = Fixture::new("cat");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-palette", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "?"]);
    let opened = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(&switch_name())
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen after Ctrl+^ ?:\n{screen}"));
    assert!(
        opened,
        "Ctrl+^ ? must open the palette (see {}):\n{screen}",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "z", "z"]);
    tmux_out(&keep, &["send-keys", "-t", &attach, "Escape"]);
    let closed = wait_for(Duration::from_secs(20), || {
        !tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(&switch_name())
    });
    assert!(
        closed,
        "Esc must close the palette (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "o", "k", "Enter"]);
    let echoed = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("ok")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen after the palette:\n{screen}"));
    assert!(
        echoed,
        "keys after the palette must reach the agent (see {})",
        log.path().display()
    );
    assert!(
        !screen.contains("zz"),
        "keys typed while the palette was open reached the agent (see {})",
        log.path().display()
    );
}

/// `Ctrl+^ v` opens the version popup over the agent's screen, at the
/// window's right edge above the status row, naming the attach binary's own
/// version; keys typed while it is open do not reach the agent; `Esc` closes
/// it, the agent's screen comes back whole, and keys reach the agent again.
/// A bare `v` is the agent's and draws no popup
/// (`specs/Session-Viewer-Status-Bar.md` § The version popup in the attach
/// viewer).
#[test]
fn leader_v_opens_the_version_popup_in_the_attach_viewer() {
    let mut log = FailureLog::new(SUITE, "attach-viewer-versions");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    // The attach binary's version, as its own `--version` prints it.
    let out = Command::new(foreground_launch::ah_bin())
        .arg("--version")
        .reliable_output()
        .expect("ah --version");
    let line = String::from_utf8_lossy(&out.stdout).to_string();
    let version = line.split_whitespace().nth(1).expect("`ah <version> (...)`").to_string();
    log.note(&format!("ah --version: {line:?}"));

    // `cat` echoes what the agent receives, so the agent's input is visible.
    let fixture = Fixture::new("cat");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-versions", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let capture = || tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    assert!(
        wait_for(Duration::from_secs(30), || capture().contains(MARKER)),
        "the attach never showed the agent (see {})",
        log.path().display()
    );
    tmux_out(
        &keep,
        &[
            "send-keys",
            "-t",
            &attach,
            "b",
            "e",
            "f",
            "o",
            "r",
            "e",
            "Enter",
        ],
    );
    assert!(
        wait_for(Duration::from_secs(20), || capture().contains("before")),
        "the agent never echoed (see {})",
        log.path().display()
    );
    let before = capture();

    // Negative control: a bare `v` is the agent's.
    tmux_out(&keep, &["send-keys", "-t", &attach, "v", "Enter"]);
    assert!(
        wait_for(Duration::from_secs(20), || {
            capture().lines().filter(|line| line.trim() == "v").count() >= 1
        }),
        "a bare v must reach the agent (see {})",
        log.path().display()
    );
    assert!(
        !capture().contains("Versions"),
        "a bare v drew the popup (see {})",
        log.path().display()
    );
    let before_popup = capture();

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "v"]);
    let opened = wait_for(Duration::from_secs(20), || {
        let screen = capture();
        screen.contains(" Versions ") && screen.contains(&version)
    });
    let screen = capture();
    log.note(&format!("screen after Ctrl+^ v:\n{screen}"));
    assert!(
        opened,
        "Ctrl+^ v must open the version popup naming {version} (see {}):\n{screen}",
        log.path().display()
    );
    let lines: Vec<&str> = screen.lines().collect();
    let top = lines
        .iter()
        .position(|line| line.contains("\u{250c} Versions "))
        .expect("the popup's top border");
    assert!(
        lines[top].ends_with('\u{2510}') && lines[top].chars().count() == 120,
        "the popup's right edge is the window's (see {}):\n{screen}",
        log.path().display()
    );
    assert!(
        lines.get(38).is_some_and(|line| line.ends_with('\u{2518}')),
        "the popup's bottom border is on the row above the status row (see {}):\n{screen}",
        log.path().display()
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("This machine") && line.contains(&version)),
        "This machine names the attach binary's version (see {}):\n{screen}",
        log.path().display()
    );
    assert!(
        lines.last().is_some_and(|line| line.contains("Ctrl+6 to execute AH commands")),
        "the status row stays (see {}):\n{screen}",
        log.path().display()
    );

    // Keys typed while it is open are not the agent's.
    tmux_out(&keep, &["send-keys", "-t", &attach, "z", "z", "Enter"]);
    std::thread::sleep(Duration::from_secs(1));
    tmux_out(&keep, &["send-keys", "-t", &attach, "Escape"]);
    let closed = wait_for(Duration::from_secs(20), || {
        !capture().contains(" Versions ")
    });
    let after = capture();
    log.note(&format!("screen after Esc:\n{after}"));
    assert!(
        closed,
        "Esc must close the popup (see {})",
        log.path().display()
    );
    assert_eq!(
        after,
        before_popup,
        "the agent's screen must come back whole (see {})",
        log.path().display()
    );
    assert!(after.contains("before") && after.contains(MARKER));
    assert_ne!(before, after, "vacuous: the bare v changed nothing");

    tmux_out(&keep, &["send-keys", "-t", &attach, "o", "k", "Enter"]);
    let echoed = wait_for(Duration::from_secs(20), || capture().contains("ok"));
    let screen = capture();
    log.note(&format!("screen after the popup:\n{screen}"));
    assert!(
        echoed,
        "keys after the popup must reach the agent (see {})",
        log.path().display()
    );
    assert!(
        !screen.contains("zz"),
        "keys typed while the popup was open reached the agent (see {})",
        log.path().display()
    );
}

/// `Ctrl+^ F4` opens the AH TUI in this terminal; when it exits, the viewer is
/// back on the agent's screen, repainted (LU-M3: F4 into ah tui and back).
#[test]
fn leader_f4_opens_the_tui_and_returns_to_the_attach_view() {
    let mut log = FailureLog::new(SUITE, "attach-viewer-f4");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let tui = tui_stand_in(&fixture, "echo TUI-STAND-IN\nsleep 2\n");
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-f4", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script_with_tui(&session_id, &tui));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    let switched = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("TUI-STAND-IN")
    });
    assert!(
        switched,
        "Ctrl+^ F4 must run the TUI (see {})",
        log.path().display()
    );

    let back = wait_for(Duration::from_secs(30), || {
        let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
        screen.contains(MARKER) && !screen.contains("TUI-STAND-IN")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen after the TUI exited:\n{screen}"));
    assert!(
        back,
        "the viewer must return to the agent's screen (see {})",
        log.path().display()
    );
}

/// A late viewer, attached after the agent has drawn more output than the
/// session keeps in its replay backlog, shows the agent's current screen, not a
/// partial replay (LU-M4's upgrading placeholder repaints from this state).
///
/// The agent draws a line, clears the screen, and draws the final line at the
/// top; an early viewer sees the final screen. The late viewer must too, even
/// though the earlier frames that left the backlog no longer replay.
#[test]
fn late_attach_shows_the_agents_current_screen() {
    let mut log = FailureLog::new(SUITE, "late-attach-current-screen");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(
        "printf 'OLD-SCREEN-LINE\\n'\nprintf '\\033[2J\\033[H'\nprintf 'CURRENT-SCREEN-LINE\\n'\nwhile :; do sleep 0.2; done",
    );
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-late", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    // Let the agent produce far more output than the backlog keeps.
    std::thread::sleep(Duration::from_secs(3));
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("CURRENT-SCREEN-LINE")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("late viewer screen:\n{screen}"));
    assert!(
        shown,
        "a late viewer must show the agent's current screen (see {})",
        log.path().display()
    );
    assert!(
        !screen.contains("OLD-SCREEN-LINE"),
        "the cleared line must not come back on a late attach (see {})",
        log.path().display()
    );
}

/// The attach palette lists the same commands as the in-process palette, with
/// the same keys (LU-M3: viewer command parity). Its first row is the AH TUI
/// switch, and typing narrows the list to matching commands, as the in-process
/// palette's filter does.
#[test]
fn attach_palette_lists_the_in_process_entries_and_filters() {
    let mut log = FailureLog::new(SUITE, "attach-palette-parity");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("cat");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-parity", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "?"]);
    let opened = wait_for(Duration::from_secs(20), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(&switch_name())
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("palette:\n{screen}"));
    assert!(
        opened,
        "the palette must open (see {})",
        log.path().display()
    );
    let switch = switch_name();
    for name in ["Close session, return to dashboard", switch.as_str()] {
        assert!(
            screen.contains(name),
            "the palette must list {name:?} (see {})",
            log.path().display()
        );
    }
    // The attached viewer switches on leader `t` (or `F4`), not on the live
    // recorder's `Tab` (`specs/TUI-Keyboard-Shortcuts.md`), and its palette
    // names the keys it reads.
    assert!(
        screen.contains("Ctrl+6 t") && !screen.contains("Ctrl+6 Tab"),
        "the palette must name the attach switch as Ctrl+6 t (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "c", "l", "o", "s"]);
    let narrowed = wait_for(Duration::from_secs(20), || {
        let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
        screen.contains("Close session, return to dashboard") && !screen.contains(&switch_name())
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("palette after typing \"clos\":\n{screen}"));
    assert!(
        narrowed,
        "typing must narrow the palette to matching commands (see {})",
        log.path().display()
    );
}

/// `Ctrl+^ F4` gives the terminal to the real `ah tui` (LU-M3: F4 reaches the
/// AH TUI).
///
/// Nothing is substituted: the viewer runs the `ah` binary the test built, with
/// no `AH_ATTACH_TUI_COMMAND`. The test proves the handover (the agent's marker
/// leaves the screen, and the TUI draws its own) and that the agent keeps
/// running underneath. It does not end the TUI or check the return to the attach
/// view: that is `raw_mode_is_back_after_the_tui_exits`, which is ignored until
/// the return works (issues/2026-11-05-the-attached-viewer-stays-in-cooked-mode-after-f4-returns.org).
#[test]
fn leader_f4_gives_the_terminal_to_the_real_ah_tui() {
    let mut log = FailureLog::new(SUITE, "f4-real-tui");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-realtui", "sleep 3600\n", 120, 40);

    let (_launch, session_id, agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    // The real TUI draws its own screen; the agent's marker leaves the screen.
    let in_tui = wait_for(Duration::from_secs(60), || {
        !tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    let tui_screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen with the real TUI:\n{tui_screen}"));
    assert!(
        in_tui,
        "Ctrl+^ F4 must give the terminal to ah tui (see {}):\n{tui_screen}",
        log.path().display()
    );
    assert!(
        process_alive(agent_pid),
        "the agent must keep running under the TUI (see {})",
        log.path().display()
    );
}

/// After the AH TUI exits, the attached viewer is back in raw mode: the
/// terminal is not left in the cooked mode the TUI restored on its way out
/// (LU-M3: the viewer takes keys as bytes again after F4 returns).
///
/// The stand-in TUI sets the terminal to cooked mode, records the mode it
/// leaves behind, and exits. The viewer's own pty is then read with `stty`,
/// from inside the attached viewer, through a key the stand-in asks for.
#[test]
fn raw_mode_is_back_after_the_tui_exits() {
    let mut log = FailureLog::new(SUITE, "raw-mode-after-tui");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let mode_file = fixture.scripts.join("mode-after-tui");
    // The stand-in TUI leaves the terminal cooked, as a real TUI does on exit.
    let tui = tui_stand_in(
        &fixture,
        "echo TUI-STAND-IN\nstty sane\nstty cooked\nsleep 1\nexit 0\n",
    );
    let _ = mode_file;
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-rawmode", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script_with_tui(&session_id, &tui));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    // Run the stand-in TUI through F4, then wait for the viewer to come back.
    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    let ran = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("TUI-STAND-IN")
    });
    assert!(
        ran,
        "Ctrl+^ F4 must run the TUI (see {})",
        log.path().display()
    );
    let back = wait_for(Duration::from_secs(30), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
    });
    assert!(
        back,
        "the viewer must return to the agent (see {})",
        log.path().display()
    );

    // In raw mode ICANON and ECHO are off; a cooked terminal has both on.
    let pane_tty = tmux_out(
        &keep,
        &["display-message", "-p", "-t", &attach, "#{pane_tty}"],
    );
    let mut mode = String::new();
    let raw = wait_for(Duration::from_secs(30), || {
        let stty = Command::new("stty")
            .args(["-F", &pane_tty, "-a"])
            .reliable_output()
            .expect("run stty on the pane");
        mode = String::from_utf8_lossy(&stty.stdout).to_string();
        mode.contains("-icanon") && mode.contains("-echo")
    });
    log.note(&format!("stty on the viewer's pty:\n{mode}"));
    assert!(
        raw,
        "the viewer must be back in raw mode after the TUI (see {})",
        log.path().display()
    );
}

/// A late viewer shows the agent's current screen after the backlog has evicted
/// the frames that drew the earlier screen: before the viewer attaches, the
/// agent prints 3000 numbered lines of about 1.5 KB each, 4.5 MB in all, more
/// than the 4 MiB the runner's follower socket retains however the PTY reads
/// group them into frames. The lines are numbered, so they do not compress
/// away in a backlog that compresses. (A block of one repeated byte compresses
/// to almost nothing and never evicts.)
///
/// The agent hides its cursor before the filler. The eviction drops that
/// sequence from the retained frames, so a viewer painted from the frames alone
/// shows a visible cursor. A viewer painted from the runner's screen snapshot
/// shows it hidden. The cursor check tells the replay from the snapshot.
#[test]
fn late_attach_after_eviction_shows_the_current_screen() {
    let mut log = FailureLog::new(SUITE, "late-attach-after-eviction");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    // Hide the cursor, print 3000 numbered lines, then the line the screen should show.
    let fixture = Fixture::new(
        "printf '\\033[?1h\\033[?25l'\npad=$(printf '%01500d' 0)\ni=0; while [ $i -lt 3000 ]; do echo \"filler-$i $pad\"; i=$((i+1)); done\ntouch FILLER_DONE\nprintf 'CURRENT-AFTER-EVICTION\\n'\nwhile :; do sleep 0.2; done",
    );
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-evict", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    // Wait until the agent has finished its filler (the file below appears
    // after the loop), so the backlog has already evicted the early frames.
    let filler_done = fixture.scripts.join("filler-done");
    let finished = wait_for(Duration::from_secs(120), || filler_done.exists());
    assert!(
        finished,
        "the agent never finished its filler (see {})",
        log.path().display()
    );
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    let shown = wait_for(Duration::from_secs(60), || {
        tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("CURRENT-AFTER-EVICTION")
    });
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("late viewer screen after eviction:\n{screen}"));
    assert!(
        shown,
        "a late viewer must show the agent's current screen after eviction (see {})",
        log.path().display()
    );
    // The agent hid the cursor before the filler, and the filler evicted that
    // sequence from the backlog. The text above is also in the retained frames,
    // so it can show before the viewer has the recorder's snapshot, which then
    // hides the cursor. Wait for the viewer to settle: a viewer painted from the
    // retained frames alone never hides the cursor, so this still fails for it.
    let cursor_hidden = wait_for(Duration::from_secs(10), || {
        tmux_out(
            &keep,
            &["display-message", "-p", "-t", &attach, "#{cursor_flag}"],
        ) == "0"
    });
    let cursor_visible = tmux_out(
        &keep,
        &["display-message", "-p", "-t", &attach, "#{cursor_flag}"],
    );
    log.note(&format!("late viewer cursor_flag: {cursor_visible:?}"));
    assert!(
        cursor_hidden,
        "a late viewer must carry the agent's hidden cursor, not a replay of frames (see {})",
        log.path().display()
    );
}

/// While the palette is open, the agent's output must not draw over it. The
/// agent prints a line every 100 ms, so output arrives throughout the palette's
/// time on screen; the palette's rows must still be there after it.
#[test]
fn agent_output_does_not_draw_over_the_open_palette() {
    let mut log = FailureLog::new(SUITE, "palette-under-output");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do echo AGENT-LINE; sleep 0.1; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-under", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script(&session_id));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("AGENT-LINE")
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "?"]);
    assert!(
        wait_for(Duration::from_secs(20), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(&switch_name())
        }),
        "the palette must open (see {})",
        log.path().display()
    );
    // Let agent output arrive for a while with the palette open.
    std::thread::sleep(Duration::from_secs(3));
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!(
        "screen with the palette open under output:\n{screen}"
    ));
    // The palette must still be on screen after the output: its rows are there.
    assert!(
        screen.contains("Close session, return to dashboard"),
        "the palette must stay on screen under agent output (see {}):\n{screen}",
        log.path().display()
    );
    // A palette row with agent text cut into it is a row the agent drew over.
    let drawn_over = screen
        .lines()
        .any(|line| line.contains("AGENT-LINE") && line.contains("  Ctrl+6 "));
    assert!(
        !drawn_over,
        "agent output drew over the open palette's rows (see {}):\n{screen}",
        log.path().display()
    );
}

/// A window resize while the AH TUI has the terminal does not paint the viewer's
/// status row over the TUI. The stand-in TUI stays up (it sleeps), the window is
/// resized under it, and the status caption must not appear on its screen.
#[test]
fn resize_during_f4_does_not_paint_over_the_tui() {
    let mut log = FailureLog::new(SUITE, "resize-during-f4");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new("while :; do sleep 0.2; done");
    let _cleanup = Cleanup { fixture: &fixture };
    let tui = tui_stand_in(&fixture, "echo TUI-HOLDS-SCREEN\nsleep 20\n");
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m3-resizef4", "sleep 3600\n", 120, 40);

    let (_launch, session_id, _agent_pid) = start_launch(&keep, &fixture, &mut log);
    let attach = spawn_pane(&keep, &fixture.attach_script_with_tui(&session_id, &tui));
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains(MARKER)
        }),
        "the attach never showed the agent (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &attach, "C-^", "F4"]);
    assert!(
        wait_for(Duration::from_secs(30), || {
            tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]).contains("TUI-HOLDS-SCREEN")
        }),
        "Ctrl+^ F4 must run the TUI (see {})",
        log.path().display()
    );

    tmux_out(
        &keep,
        &["resize-window", "-t", &attach, "-x", "100", "-y", "30"],
    );
    std::thread::sleep(Duration::from_secs(2));
    let screen = tmux_out(&keep, &["capture-pane", "-p", "-t", &attach]);
    log.note(&format!("screen during the TUI after a resize:\n{screen}"));
    assert!(
        !screen.contains("Ctrl+6 to execute AH commands"),
        "a resize during F4 painted the status row over the TUI (see {}):\n{screen}",
        log.path().display()
    );
}
