// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for interactive subprocess listing and bidirectional
//! WebSocket terminal bridging:
//!
//! - `GET /api/v1/sessions/{id}/subprocesses`
//! - `GET /api/v1/sessions/{id}/subprocesses/{commandId}/terminal` (JSON and `?framing=binary`)
//!
//! Spins up a real `ah-rest-server` (`RestHarness`) and a real
//! `ah_background_proc::ControlEndpoint` backed by `BackgroundProcessManager`
//! with a live interactive child process so the full WebSocket <-> control
//! socket <-> `TerminalSession` pipeline is exercised end-to-end.

#![cfg(unix)]

mod common;

use std::os::fd::{FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_background_proc::control::{
    BackgroundControl, ControlAnswer, ControlEndpoint, ControlOp, TerminalWatch,
};
use ah_background_proc::{BackgroundProcessManager, TerminalSession};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_server::handlers::sessions::{decode_framed_for_test, framed_bytes_for_test};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

struct ManagedControl {
    session_id: String,
    manager: Mutex<BackgroundProcessManager>,
}

impl ManagedControl {
    fn new(session_id: String, manager: BackgroundProcessManager) -> Self {
        Self {
            session_id,
            manager: Mutex::new(manager),
        }
    }
}

impl BackgroundControl for ManagedControl {
    fn answer(&self, op: ControlOp) -> ControlAnswer {
        self.manager
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .answer_control(&self.session_id, op)
    }

    fn watch(&self, id: String) -> Result<TerminalWatch, Box<ControlAnswer>> {
        self.manager
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .watch_control(&id)
    }
}

/// Spawn a small interactive shell subprocess attached to a real Unix
/// pseudo-terminal (`openpty`) wrapped in `TerminalSession::new`: prints a
/// prompt, reads one line, echoes `CONFIRMED:<line>`, and exits cleanly.
fn spawn_interactive_subprocess(prompt: &str) -> (std::process::Child, u32, TerminalSession) {
    let mut master_raw: libc::c_int = -1;
    let mut slave_raw: libc::c_int = -1;
    // `mut` only for the pointer below: the libc crate declares openpty's
    // `winp` as `*const winsize` on Linux (src/unix/linux_like) and as
    // `*mut winsize` on macOS (src/unix/bsd/apple), and a `*mut` pointer
    // satisfies both, where `&ws` compiles on Linux only.
    let mut ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: valid out-pointers and winsize struct for openpty.
    let rc = unsafe {
        libc::openpty(
            &raw mut master_raw,
            &raw mut slave_raw,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut ws,
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
    // SAFETY: master_raw and slave_raw are valid open fds returned by openpty.
    let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
    let slave_stdin = unsafe { OwnedFd::from_raw_fd(slave_raw) };
    let slave_stdout = slave_stdin.try_clone().expect("clone pty slave for stdout");
    let slave_stderr = slave_stdin.try_clone().expect("clone pty slave for stderr");

    let script =
        format!("printf '%s' '{prompt}'; IFS= read -r ans; printf 'CONFIRMED:%s\\n' \"$ans\"");
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::from(slave_stdin))
        .stdout(Stdio::from(slave_stdout))
        .stderr(Stdio::from(slave_stderr))
        .spawn()
        .expect("spawn interactive sh subprocess on PTY");
    let pid = child.id();
    let terminal =
        TerminalSession::new(master_fd, 80, 24, b"").expect("create PTY-backed TerminalSession");
    (child, pid, terminal)
}

async fn next_json<S>(ws: &mut S) -> Value
where
    S: futures::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("timed out waiting for subprocess terminal WS frame")
            .expect("subprocess terminal WS stream ended")
            .expect("subprocess terminal WS frame error");
        match msg {
            WsMessage::Text(text) => {
                return serde_json::from_str(&text).expect("frame is valid JSON");
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
            other => panic!("unexpected non-text WS frame: {other:?}"),
        }
    }
}

#[tokio::test]
async fn test_list_subprocesses_and_json_ws_terminal_bridge() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller).await;
    let session_id = harness.create_session().await;

    let (mut child, pid, terminal) = spawn_interactive_subprocess("Proceed? [y/N]: ");
    let mut manager = BackgroundProcessManager::default();
    manager
        .take_over_as(
            pid,
            "npx prisma migrate reset".to_string(),
            "cmd-subproc-json",
            Some(terminal),
        )
        .expect("take over interactive subprocess");
    manager
        .ask_user("cmd-subproc-json", &session_id, None)
        .expect("hand over subprocess to person");

    let handler = Arc::new(ManagedControl::new(session_id.clone(), manager));
    let _endpoint =
        ControlEndpoint::bind(&session_id, handler.clone()).expect("bind control endpoint");

    // 1. Verify GET /api/v1/sessions/{id}/subprocesses lists the live subprocess.
    let list_url = format!(
        "{}/api/v1/sessions/{session_id}/subprocesses",
        harness.rest_url
    );
    let resp = reqwest::get(&list_url).await.expect("GET subprocesses request");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("parse subprocesses JSON");
    assert_eq!(body["sessionId"].as_str(), Some(session_id.as_str()));
    assert_eq!(body["recorderAvailable"].as_bool(), Some(true));
    let processes = body["subprocesses"].as_array().expect("subprocesses array present");
    assert_eq!(processes.len(), 1);
    assert_eq!(processes[0]["id"].as_str(), Some("cmd-subproc-json"));
    assert_eq!(processes[0]["pid"].as_u64(), Some(u64::from(pid)));
    assert_eq!(processes[0]["hasTerminal"].as_bool(), Some(true));
    assert!(processes[0]["withPersonSinceMs"].as_u64().is_some());

    // 2. Connect to GET /api/v1/sessions/{id}/subprocesses/{commandId}/terminal (JSON mode).
    let ws_base = harness.rest_url.replacen("http://", "ws://", 1);
    let ws_url =
        format!("{ws_base}/api/v1/sessions/{session_id}/subprocesses/cmd-subproc-json/terminal");
    let (mut ws, _resp) = connect_async(&ws_url).await.expect("connect subprocess terminal WS");

    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"].as_str(), Some("hello"));
    assert_eq!(hello["mode"].as_str(), Some("rw"));

    let resize = next_json(&mut ws).await;
    assert_eq!(resize["type"].as_str(), Some("resize"));
    assert_eq!(resize["cols"].as_u64(), Some(80));
    assert_eq!(resize["rows"].as_u64(), Some(24));

    // Resize the subprocess terminal and type `y\n` to answer the prompt.
    ws.send(WsMessage::Text(
        json!({ "type": "resize", "cols": 100, "rows": 32 }).to_string(),
    ))
    .await
    .expect("send resize frame");
    ws.send(WsMessage::Text(
        json!({ "type": "input", "encoding": "base64", "data": B64.encode(b"y\n") }).to_string(),
    ))
    .await
    .expect("send input frame");

    // Collect PTY output until the subprocess finishes and sends `exit`.
    let mut output = Vec::new();
    let mut saw_exit = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let frame = next_json(&mut ws).await;
        match frame["type"].as_str() {
            Some("pty") => {
                let data = frame["data"].as_str().expect("pty data field");
                output.extend(B64.decode(data).expect("valid base64 pty payload"));
            }
            Some("exit") => {
                saw_exit = true;
                break;
            }
            _ => {}
        }
    }

    let rendered = String::from_utf8_lossy(&output);
    assert!(
        rendered.contains("CONFIRMED:y"),
        "expected subprocess echo in WS PTY stream, got: {rendered:?}"
    );
    assert!(saw_exit, "expected exit frame after subprocess terminated");

    let _ = child.wait();
    harness.shutdown();
}

#[tokio::test]
async fn test_subprocess_terminal_ws_binary_framing_and_pid_resolution() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller).await;
    let session_id = harness.create_session().await;

    let (mut child, pid, terminal) = spawn_interactive_subprocess("Token: ");
    let mut manager = BackgroundProcessManager::default();
    manager
        .take_over_as(
            pid,
            "gh auth login".to_string(),
            "cmd-subproc-bin",
            Some(terminal),
        )
        .expect("take over interactive subprocess");

    let handler = Arc::new(ManagedControl::new(session_id.clone(), manager));
    let _endpoint =
        ControlEndpoint::bind(&session_id, handler.clone()).expect("bind control endpoint");

    // Address the subprocess by OS PID and request `?framing=binary`.
    let ws_base = harness.rest_url.replacen("http://", "ws://", 1);
    let ws_url = format!(
        "{ws_base}/api/v1/sessions/{session_id}/subprocesses/{pid}/terminal?framing=binary"
    );
    let (mut ws, _resp) =
        connect_async(&ws_url).await.expect("connect binary subprocess terminal WS");

    // First binary frame should be the initial PtyResize.
    let first = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("timeout waiting for initial binary frame")
        .expect("binary WS open")
        .expect("binary frame ok");
    let WsMessage::Binary(first_bytes) = first else {
        panic!("expected binary frame, got {first:?}");
    };
    assert!(matches!(
        decode_framed_for_test(&first_bytes),
        Some(TaskManagerMessage::PtyResize((80, 24)))
    ));

    // Send input using length-prefixed SSZ TaskManagerMessage::InjectInput.
    let inject = framed_bytes_for_test(&TaskManagerMessage::InjectInput(b"ok-token\n".to_vec()));
    ws.send(WsMessage::Binary(inject)).await.expect("send binary InjectInput");

    let mut collected = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let Some(frame) = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("timeout reading binary WS stream")
        else {
            break;
        };
        match frame.expect("binary WS frame ok") {
            WsMessage::Binary(bytes) => {
                if let Some(TaskManagerMessage::PtyData(data)) = decode_framed_for_test(&bytes) {
                    collected.extend(data);
                    if String::from_utf8_lossy(&collected).contains("CONFIRMED:ok-token") {
                        break;
                    }
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }

    let rendered = String::from_utf8_lossy(&collected);
    assert!(
        rendered.contains("CONFIRMED:ok-token"),
        "expected echoed binary PTY output, got: {rendered:?}"
    );

    let _ = child.wait();
    harness.shutdown();
}
