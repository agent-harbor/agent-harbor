// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! M3 verification tests: remote command execution + `PtySource::Remote`.
//!
//! These are **Layer-2** tests: a real `ah-remote-session-daemon` command-exec
//! service (and, for the FS-sharing test, the embedded AgentHarborFS FS service) runs
//! over loopback Unix sockets — no SSH — while the *local* passthrough recorder
//! consumes the remote `PtyEvent` stream via
//! `PassthroughRecorder::from_remote_command_exec`. The local
//! `PtySource::Spawned` run is the parity oracle.
//!
//! @tag ah-remote-session-daemon ssh-remote-sessions m3
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(all(unix, not(target_os = "windows")))]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use ah_remote_session_daemon::READY_LINE_PREFIX;
use ah_remote_session_daemon::command_exec::{LoopbackFsEnv, serve_command_exec_connection};
use tokio::net::{UnixListener, UnixStream};

const DAEMON_BIN: &str = env!("CARGO_BIN_EXE_ah-remote-session-daemon");

struct RunningDaemon {
    child: Child,
    command_exec_socket: PathBuf,
    _scratch: tempfile::TempDir,
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_ready_line(line: &str) -> (PathBuf, PathBuf) {
    let mut fs = None;
    let mut cmd = None;
    assert!(
        line.starts_with(READY_LINE_PREFIX),
        "ready line does not start with the expected prefix: {line:?}"
    );
    for part in line.split_whitespace() {
        if let Some(rest) = part.strip_prefix("fs=") {
            fs = Some(PathBuf::from(rest));
        } else if let Some(rest) = part.strip_prefix("command-exec=") {
            cmd = Some(PathBuf::from(rest));
        }
    }
    (
        fs.expect("ready line missing fs= token"),
        cmd.expect("ready line missing command-exec= token"),
    )
}

fn start_real_daemon() -> RunningDaemon {
    let scratch = tempfile::tempdir().expect("create scratch tempdir");
    let fs_socket = scratch.path().join("fs.sock");
    let cmd_socket = scratch.path().join("command-exec.sock");
    let workdir = scratch.path().join("workdir");
    std::fs::create_dir(&workdir).expect("create daemon workdir");

    let mut child = Command::new(DAEMON_BIN)
        .arg(&fs_socket)
        .arg("--command-exec-socket")
        .arg(&cmd_socket)
        .arg("--workdir")
        .arg(&workdir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah-remote-session-daemon");

    let stdout = child.stdout.take().expect("daemon stdout piped");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read daemon stdout");
        if n == 0 {
            panic!("daemon exited before printing a ready line");
        }
        if line.starts_with(READY_LINE_PREFIX) {
            break;
        }
        assert!(
            std::time::Instant::now() <= deadline,
            "timed out waiting for daemon ready line; last line: {line:?}"
        );
    }

    let (parsed_fs, parsed_cmd) = parse_ready_line(line.trim_end());
    assert_eq!(parsed_fs, fs_socket, "ready line fs path mismatch");
    assert_eq!(
        parsed_cmd, cmd_socket,
        "ready line command-exec path mismatch"
    );

    RunningDaemon {
        child,
        command_exec_socket: cmd_socket,
        _scratch: scratch,
    }
}

/// Spawn a loopback command-exec service on a fresh Unix socket and return its
/// path plus the accept-loop join handle. The service serves exactly one
/// connection (sufficient for one recording).
async fn start_command_exec_service(
    socket_path: &Path,
    loopback: LoopbackFsEnv,
) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(socket_path).expect("bind command-exec socket");
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            serve_command_exec_connection(stream, loopback).await;
        }
    })
}

/// Run a command through the remote command-exec service and capture the
/// recorded output buffer + exit code.
async fn run_remote(
    config_command: &str,
    config_args: Vec<String>,
    out_file: Option<PathBuf>,
    session_socket: Option<PathBuf>,
    loopback: LoopbackFsEnv,
) -> (Option<u32>, Vec<u8>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cmd_socket = tmp.path().join("command-exec.sock");
    let service = start_command_exec_service(&cmd_socket, loopback).await;

    let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config = PassthroughRecorderConfig {
        command: config_command.to_string(),
        args: config_args,
        pty_cols: 80,
        pty_rows: 24,
        out_file,
        session_socket_path: session_socket,
        session_socket_grace_period_ms: 0,
        output_buffer: Some(Arc::clone(&output_buffer)),
        ..Default::default()
    };

    let stream = UnixStream::connect(&cmd_socket).await.expect("connect command-exec");
    let mut recorder = PassthroughRecorder::from_remote_command_exec(stream, config)
        .await
        .expect("start remote recorder");
    let result = recorder.run().await.expect("run remote recorder");
    let _ = tokio::time::timeout(Duration::from_secs(5), service).await;

    let bytes = output_buffer.lock().unwrap().clone();
    (result.exit_status.code, bytes)
}

async fn run_remote_on_socket(
    cmd_socket: PathBuf,
    config_command: &str,
    config_args: Vec<String>,
) -> (Option<u32>, Vec<u8>) {
    let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config = PassthroughRecorderConfig {
        command: config_command.to_string(),
        args: config_args,
        pty_cols: 80,
        pty_rows: 24,
        session_socket_grace_period_ms: 0,
        output_buffer: Some(Arc::clone(&output_buffer)),
        ..Default::default()
    };

    let stream = UnixStream::connect(&cmd_socket).await.expect("connect command-exec");
    let mut recorder = PassthroughRecorder::from_remote_command_exec(stream, config)
        .await
        .expect("start remote recorder");
    let result = recorder.run().await.expect("run remote recorder");
    let bytes = output_buffer.lock().unwrap().clone();
    (result.exit_status.code, bytes)
}

/// Run a command locally under `PtySource::Spawned` (the parity oracle).
async fn run_local(config_command: &str, config_args: Vec<String>) -> (Option<u32>, Vec<u8>) {
    let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config = PassthroughRecorderConfig {
        command: config_command.to_string(),
        args: config_args,
        pty_cols: 80,
        pty_rows: 24,
        session_socket_grace_period_ms: 0,
        output_buffer: Some(Arc::clone(&output_buffer)),
        ..Default::default()
    };
    let mut recorder = PassthroughRecorder::start(config).await.expect("start local recorder");
    let result = recorder.run().await.expect("run local recorder");
    let bytes = output_buffer.lock().unwrap().clone();
    (result.exit_status.code, bytes)
}

fn no_fs_loopback() -> LoopbackFsEnv {
    LoopbackFsEnv {
        fs_socket: Some(PathBuf::from("/nonexistent-unused.sock")),
        fs_shim_path: None,
    }
}

/// Strip volatile bytes (carriage returns) so we compare stable PTY content.
fn normalize(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().copied().filter(|&b| b != b'\r').collect()
}

/// A fixed command run remotely produces session output matching the local
/// passthrough oracle (modulo timing / CR normalization), proving the remote
/// PtyEvent stream is recorded identically.
///
/// @tag ah-remote-session-daemon ssh-remote-sessions m3
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_command_pty_stream_parity() {
    let args = vec![
        "-c".to_string(),
        "printf 'parity-line-1\\nparity-line-2\\n'".to_string(),
    ];

    let tmp = tempfile::tempdir().expect("tempdir");
    let ahr = tmp.path().join("remote.ahr");
    let (remote_code, remote_out) = run_remote(
        "/bin/sh",
        args.clone(),
        Some(ahr.clone()),
        None,
        no_fs_loopback(),
    )
    .await;
    let (local_code, local_out) = run_local("/bin/sh", args).await;

    assert_eq!(remote_code, local_code, "exit codes must match the oracle");
    assert_eq!(
        normalize(&remote_out),
        normalize(&local_out),
        "remote PTY output must match local passthrough oracle (modulo CR/timing)"
    );

    // The remote run also wrote a real .ahr containing the output bytes.
    let mut reader = ah_recorder::AhrReader::new(&ahr).expect("open ahr");
    let events = reader.read_all_events().expect("read ahr events");
    let saw = events.iter().any(|e| match e {
        ah_recorder::AhrEvent::Data { data, .. } => data.windows(13).any(|w| w == b"parity-line-1"),
        _ => false,
    });
    assert!(saw, "remote .ahr must contain the command output");
}

/// A remote command exiting non-zero reports the correct status locally.
///
/// @tag ah-remote-session-daemon ssh-remote-sessions m3
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_command_exit_code_propagated() {
    let (code, _out) = run_remote(
        "/bin/sh",
        vec!["-c".to_string(), "exit 3".to_string()],
        None,
        None,
        no_fs_loopback(),
    )
    .await;
    assert_eq!(
        code,
        Some(3),
        "non-zero remote exit code must propagate locally"
    );

    // And a zero exit propagates as 0.
    let (code0, _) = run_remote(
        "/bin/sh",
        vec!["-c".to_string(), "exit 0".to_string()],
        None,
        None,
        no_fs_loopback(),
    )
    .await;
    assert_eq!(
        code0,
        Some(0),
        "zero remote exit code must propagate locally"
    );
}

/// Several command-exec clients can share one live daemon concurrently without
/// starving SpawnAck or corrupting per-command output. This keeps the
/// remote-session nextest serialization honest: if the shared daemon path has a
/// load bug, this focused test should catch it directly.
///
/// @tag ah-remote-session-daemon ssh-remote-sessions m3 concurrency
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn real_daemon_serves_concurrent_command_exec_clients() {
    let daemon = start_real_daemon();
    let tasks = (0..6).map(|index| {
        let cmd_socket = daemon.command_exec_socket.clone();
        async move {
            let marker = format!("remote-concurrent-{index}");
            let script = format!("printf '%s\\n' {marker}");
            let (code, out) =
                run_remote_on_socket(cmd_socket, "/bin/sh", vec!["-c".to_string(), script]).await;
            (index, marker, code, out)
        }
    });

    for (index, marker, code, out) in futures::future::join_all(tasks).await {
        assert_eq!(
            code,
            Some(0),
            "concurrent command {index} should exit cleanly"
        );
        let out = String::from_utf8_lossy(&normalize(&out)).to_string();
        assert!(
            out.contains(&marker),
            "concurrent command {index} output should contain {marker:?}; output was:\n{out}"
        );
    }
}

/// Follower keystrokes and a resize reach the remote PTY and affect the child:
/// the child reads a line from stdin (proving input forwarding) and reports its
/// window size via `stty size` (proving resize forwarding).
///
/// @tag ah-remote-session-daemon ssh-remote-sessions m3
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_command_stdin_and_resize_forwarded() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cmd_socket = tmp.path().join("command-exec.sock");
    let session_socket = tmp.path().join("session.sock");
    let service = start_command_exec_service(&cmd_socket, no_fs_loopback()).await;

    // The child waits for a line on stdin, echoes it back, then (after the
    // resize has been applied) prints the new terminal size and exits.
    let script = "read line; echo \"GOT:$line\"; sleep 0.5; \
                  echo \"SIZE:$(stty size < /dev/tty 2>/dev/null || stty size)\"";
    let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config = PassthroughRecorderConfig {
        command: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        pty_cols: 80,
        pty_rows: 24,
        session_socket_path: Some(session_socket.clone()),
        session_socket_grace_period_ms: 0,
        output_buffer: Some(Arc::clone(&output_buffer)),
        ..Default::default()
    };

    let stream = UnixStream::connect(&cmd_socket).await.expect("connect command-exec");
    let mut recorder = PassthroughRecorder::from_remote_command_exec(stream, config)
        .await
        .expect("start remote recorder");

    // Drive follower input + resize via the session socket.
    let session_socket_c = session_socket.clone();
    let follower_task = tokio::spawn(async move {
        // Give the recorder a moment to set up the session socket + the child a
        // moment to start its `read`.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let follower = UnixStream::connect(&session_socket_c).await.expect("follower connect");
        let (_r, mut w) = tokio::io::split(follower);
        use ah_passthrough_protocol::FollowerToServer;
        FollowerToServer::Keystrokes(b"hello-stdin\n".to_vec())
            .write_to(&mut w)
            .await
            .expect("send keystrokes");
        tokio::time::sleep(Duration::from_millis(150)).await;
        FollowerToServer::Resize {
            cols: 132,
            rows: 50,
        }
        .write_to(&mut w)
        .await
        .expect("send resize");
        use tokio::io::AsyncWriteExt;
        let _ = w.flush().await;
    });

    let result = recorder.run().await.expect("run remote recorder");
    let _ = follower_task.await;
    let _ = tokio::time::timeout(Duration::from_secs(5), service).await;

    let out = String::from_utf8_lossy(&output_buffer.lock().unwrap()).to_string();
    assert!(
        out.contains("GOT:hello-stdin"),
        "stdin keystrokes must reach the remote child; output was:\n{out}"
    );
    assert!(
        out.contains("SIZE:50 132"),
        "resize must reach the remote PTY (expected '50 132' from stty size); output was:\n{out}"
    );
    assert_eq!(result.exit_status.code, Some(0));
}
