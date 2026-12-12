// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! `ah session view` ends (`specs/CLI/session.md` § "ah session view",
//! "Leaving the viewer"):
//!
//! * `session_view_exits_after_ctrl_alt_q`: Ctrl+Alt+Q, the live follower's
//!   only local quit (q, Esc and Ctrl-C go to the agent), ends the process
//!   promptly. The session stays up and quiet, so nothing the follower reads
//!   tells it the viewer has gone.
//! * `session_view_exits_when_the_session_ends`: the followed session's end
//!   (the runner's exit frame, which `ah session stop` produces) ends the
//!   viewer, while the stream itself stays open.
//!
//! The real `ah` runs in a pane of a private tmux server (its own socket and
//! `TMUX_TMPDIR`, `TMUX` unset, killed when the test ends), in a scratch home
//! and daemon namespace with no managed configuration. Its session socket is
//! a stand-in recorder in this test that speaks the follower protocol.

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/private_tmux.rs"]
mod private_tmux;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use std::path::Path;
use std::time::Duration;

use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use private_tmux::{PrivateTmux, shell_quote};
use scratch_home::ScratchWorld;

/// What the stand-in agent prints once the viewer is attached.
const READY: &str = "VIEWQ-AGENT-READY";
/// What the pane prints once `ah` has exited.
const EXITED: &str = "VIEWQ-VIEWER-EXITED";
/// How long the viewer may take to exit once it should. The bug this guards
/// against kept it running for minutes.
const EXIT_BOUND: Duration = Duration::from_secs(15);
/// How long the viewer may take to show the agent's output. With
/// [`EXIT_BOUND`] it stays inside the test's 60 s budget (nextest's
/// timeout), so a failure reports what the pane showed.
const READY_BOUND: Duration = Duration::from_secs(35);
/// The pane's size.
const PANE_COLS: u16 = 120;
const PANE_ROWS: u16 = 30;

/// A stand-in recorder on `socket`: for its one follower, it reads every
/// frame the follower sends, writes [`READY`] as the agent's output, then
/// waits for `end` and, when it fires, writes the runner's exit frame. The
/// connection stays open either way, as a live session's does.
fn spawn_recorder(
    rt: &tokio::runtime::Runtime,
    socket: &Path,
    end: tokio::sync::oneshot::Receiver<()>,
) {
    let listener = rt
        .block_on(async { tokio::net::UnixListener::bind(socket) })
        .expect("bind the stand-in session socket");
    rt.spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (mut reader, mut writer) = tokio::io::split(stream);
        tokio::spawn(
            async move { while FollowerToServer::read_from(&mut reader).await.is_ok() {} },
        );
        // As a runner does: the agent's grid, then its screen. The viewer
        // keeps the newest rows of that grid on screen, so the grid is the
        // pane's (less the status row).
        let screen = format!("\x1b[2J\x1b[H{READY}\r\n");
        for frame in [
            ServerToFollower::Resize {
                cols: PANE_COLS,
                rows: PANE_ROWS - 1,
            },
            ServerToFollower::PtyData(screen.into_bytes()),
        ] {
            if frame.write_to(&mut writer).await.is_err() {
                return;
            }
        }
        if end.await.is_ok() {
            let _ = ServerToFollower::ExitCode(0).write_to(&mut writer).await;
        }
        // A live session keeps its connection.
        std::future::pending::<()>().await;
    });
}

/// `ah session view` of the stand-in's session, in a private tmux pane. The
/// pane prints [`EXITED`] and `ah`'s exit status once `ah` exits.
fn start_viewer(world: &ScratchWorld, socket: &Path) -> PrivateTmux {
    // A REST server that refuses connections: the viewer's agent name, event
    // stream and moment index are best effort and must not hold it up.
    let refused_port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind a port")
        .local_addr()
        .expect("port")
        .port();
    let runtime_dir = world.path().join("run");
    std::fs::create_dir_all(&runtime_dir).expect("runtime dir");

    let command = world.command(env!("CARGO_BIN_EXE_ah"));
    let mut script = String::new();
    // Nothing of an enclosing agent session's `AH_*` reaches the viewer.
    script.push_str(
        "for v in $(env | sed -n 's/^\\(AH_[A-Za-z0-9_]*\\)=.*/\\1/p'); do unset \"$v\"; done\n",
    );
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            script.push_str(&format!(
                "export {}={}\n",
                key.to_string_lossy(),
                shell_quote(&value.to_string_lossy())
            ));
        }
    }
    script.push_str(&format!(
        "export XDG_RUNTIME_DIR={}\n",
        shell_quote(&runtime_dir.display().to_string())
    ));
    script.push_str(&format!(
        "{} session view --session-socket {} --remote-server http://127.0.0.1:{refused_port} \
         --predict never 0193f0c4-5d6e-7a8b-9c0d-1e2f3a4b5c6d 2> {}\n",
        shell_quote(env!("CARGO_BIN_EXE_ah")),
        shell_quote(&socket.display().to_string()),
        shell_quote(&world.path().join("viewer.stderr").display().to_string()),
    ));
    script.push_str(&format!("echo \"{EXITED} rc=$?\"\nsleep 3600\n"));
    PrivateTmux::start(
        &world.path().join("t"),
        "viewq",
        &script,
        PANE_COLS,
        PANE_ROWS,
    )
}

/// The pid of the `ah` the pane runs (the pane shell's child), checked
/// against its command line.
fn viewer_pid(tmux: &PrivateTmux) -> Option<u32> {
    let output = tmux
        .command()
        .args(["display-message", "-p", "-t", "t", "#{pane_pid}"])
        .output()
        .ok()?;
    let pane_pid: u32 = String::from_utf8_lossy(&output.stdout).trim().parse().ok()?;
    let children =
        std::fs::read_to_string(format!("/proc/{pane_pid}/task/{pane_pid}/children")).ok()?;
    children
        .split_whitespace()
        .filter_map(|pid| pid.parse().ok())
        .find(|pid: &u32| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|cmdline| cmdline.windows(12).any(|w| w == b"session\0view"))
        })
}

/// Ends a viewer that is still running when the test ends (the failure this
/// file guards against): SIGKILL to the exact pid found by
/// [`viewer_pid`], before the tmux server goes.
struct KillViewerOnDrop<'a>(&'a PrivateTmux);

impl Drop for KillViewerOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(pid) = viewer_pid(self.0) {
            let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
        }
    }
}

/// The viewer's stderr and the tail of its log, for a failure message.
fn stderr_of(world: &ScratchWorld) -> String {
    let stderr = std::fs::read_to_string(world.path().join("viewer.stderr")).unwrap_or_default();
    let log = std::fs::read_to_string(world.ah_home().join("daemon.log")).unwrap_or_default();
    let tail: Vec<&str> = log.lines().rev().take(40).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    format!("{stderr}\nlog tail:\n{}", tail.join("\n"))
}

fn wait_for_ready(tmux: &PrivateTmux, world: &ScratchWorld) {
    if let Err(screen) = tmux.wait_until(READY_BOUND, |_| {}, |s| s.contains(READY)) {
        panic!(
            "the viewer never showed the agent's output.\nscreen:\n{screen}\nstderr:\n{}",
            stderr_of(world)
        );
    }
}

fn assert_exits(tmux: &PrivateTmux, world: &ScratchWorld, what: &str) -> String {
    match tmux.wait_until(EXIT_BOUND, |_| {}, |s| s.contains(EXITED)) {
        Ok(screen) => screen,
        Err(screen) => panic!(
            "`ah session view` was still running {EXIT_BOUND:?} after {what} (pid {:?}).\n\
             screen:\n{screen}\nstderr:\n{}",
            viewer_pid(tmux),
            stderr_of(world)
        ),
    }
}

#[test]
fn session_view_exits_after_ctrl_alt_q() {
    if !private_tmux::tmux_available() {
        eprintln!("skipping: tmux is not available");
        return;
    }
    let world = ScratchWorld::new("viewq").expect("scratch world");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let socket = world.path().join("s.sock");
    let (_end, end_rx) = tokio::sync::oneshot::channel();
    spawn_recorder(&rt, &socket, end_rx);

    let tmux = start_viewer(&world, &socket);
    let _kill = KillViewerOnDrop(&tmux);
    wait_for_ready(&tmux, &world);

    tmux.keys(&["C-M-q"]);
    let screen = assert_exits(&tmux, &world, "Ctrl+Alt+Q");
    assert!(
        screen.contains(&format!("{EXITED} rc=0")),
        "a detach is a clean exit:\n{screen}"
    );
}

#[test]
fn session_view_exits_when_the_session_ends() {
    if !private_tmux::tmux_available() {
        eprintln!("skipping: tmux is not available");
        return;
    }
    let world = ScratchWorld::new("viewq").expect("scratch world");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let socket = world.path().join("s.sock");
    let (end, end_rx) = tokio::sync::oneshot::channel();
    spawn_recorder(&rt, &socket, end_rx);

    let tmux = start_viewer(&world, &socket);
    let _kill = KillViewerOnDrop(&tmux);
    wait_for_ready(&tmux, &world);

    end.send(()).expect("the stand-in recorder is waiting");
    let screen = assert_exits(&tmux, &world, "the session ended");
    assert!(
        screen.contains(&format!("{EXITED} rc=0")),
        "a session's end is a clean exit:\n{screen}"
    );
}
