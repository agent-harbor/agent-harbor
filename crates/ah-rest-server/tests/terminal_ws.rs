// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 — WebUI live terminal (xterm.js) WebSocket endpoint tests.
//!
//! Exercises the real `GET /api/v1/sessions/{id}/terminal` WebSocket against a
//! real bound `ah-rest-server` (via [`common::rest_harness::RestHarness`]) with
//! a [`TestTaskController`] standing in for the agent's PTY: the controller's
//! `TaskSocketHub` is the outbound backlog/broadcast source and its recorded
//! `InjectInput`/resize frames are the inbound "reaches the agent TTY" proof.
//!
//! The JSON framing opens with `hello` (the granted mode) and paints the
//! current screen from a snapshot of the hub's terminal model
//! (`specs/REST-Service/API.md` § "Attach Session Terminal"); the snapshot is
//! checked by what it paints on a fresh terminal, not byte for byte.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_recorder::screen_snapshot::ScreenModel;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use common::rest_harness::RestHarness;
use common::test_controller::{InjectedFrame, TestTaskController};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Read the next Text frame within a timeout and parse it as JSON.
async fn next_json<S>(ws: &mut S) -> Value
where
    S: futures::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("timed out waiting for a terminal WS frame")
            .expect("terminal WS stream ended")
            .expect("terminal WS frame error");
        match msg {
            WsMessage::Text(text) => {
                return serde_json::from_str(&text).expect("frame is JSON");
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
            other => panic!("unexpected non-text terminal WS frame: {other:?}"),
        }
    }
}

/// The first frame: `hello`, naming the granted mode.
async fn expect_hello<S>(ws: &mut S, mode: &str) -> Value
where
    S: futures::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let hello = next_json(ws).await;
    assert_eq!(
        hello.get("type").and_then(Value::as_str),
        Some("hello"),
        "{hello}"
    );
    assert_eq!(
        hello.get("mode").and_then(Value::as_str),
        Some(mode),
        "{hello}"
    );
    hello
}

/// The screen a snapshot frame paints on a fresh terminal of `cols`×`rows`.
fn paint(cols: u16, rows: u16, frame: &Value) -> ScreenModel {
    let mut terminal = ScreenModel::new(cols, rows);
    terminal.process(&decode_pty(frame));
    terminal
}

fn decode_pty(frame: &Value) -> Vec<u8> {
    assert_eq!(frame.get("type").and_then(Value::as_str), Some("pty"));
    let data = frame.get("data").and_then(Value::as_str).expect("pty frame has data");
    B64.decode(data).expect("pty data is base64")
}

/// The terminal WS delivers the backlog frames first, then live PtyData/PtyResize.
#[tokio::test]
async fn test_webui_terminal_ws_streams_backlog_then_live() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;

    // Seed backlog BEFORE connecting so it must be replayed on attach.
    controller.push(&session_id, TaskManagerMessage::PtyResize((80, 24))).await;
    controller
        .push(&session_id, TaskManagerMessage::PtyData(b"hello".to_vec()))
        .await;

    let url = harness.terminal_ws_url(&session_id, "");
    let (mut ws, _resp) = connect_async(&url).await.expect("terminal WS connects");

    // The granted mode, then the grid and the screen snapshot.
    expect_hello(&mut ws, "rw").await;
    let resize = next_json(&mut ws).await;
    assert_eq!(resize.get("type").and_then(Value::as_str), Some("resize"));
    assert_eq!(resize.get("cols").and_then(Value::as_u64), Some(80));
    assert_eq!(resize.get("rows").and_then(Value::as_u64), Some(24));

    let data = next_json(&mut ws).await;
    assert_eq!(paint(80, 24, &data).screen().contents().trim_end(), "hello");

    // Live frames pushed after attach must follow.
    controller
        .push(&session_id, TaskManagerMessage::PtyData(b"world".to_vec()))
        .await;
    let live = next_json(&mut ws).await;
    assert_eq!(decode_pty(&live), b"world");

    harness.shutdown();
}

/// Keystrokes and an explicit resize sent over the terminal WS reach the agent's
/// TTY via `inject_bytes` / `inject_resize` (InjectInput boundary).
#[tokio::test]
async fn test_webui_terminal_ws_forwards_input_and_resize() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;

    let url = harness.terminal_ws_url(&session_id, "");
    let (mut ws, _resp) = connect_async(&url).await.expect("terminal WS connects");

    // A base64 text input frame (the xterm client's keystroke encoding).
    ws.send(WsMessage::Text(
        json!({ "type": "input", "encoding": "base64", "data": B64.encode(b"ls\n") }).to_string(),
    ))
    .await
    .expect("send input frame");

    // A raw binary keystroke frame.
    ws.send(WsMessage::Binary(b"\x03".to_vec())).await.expect("send binary frame");

    // An explicit resize (the opt-in "resize agent to fit").
    ws.send(WsMessage::Text(
        json!({ "type": "resize", "cols": 100, "rows": 40 }).to_string(),
    ))
    .await
    .expect("send resize frame");

    // Poll until the controller has observed all three inbound frames.
    let frames = wait_for_frames(&controller, &session_id, 3).await;
    assert!(
        frames.contains(&InjectedFrame::Bytes(b"ls\n".to_vec())),
        "keystrokes should reach the agent TTY, got {frames:?}"
    );
    assert!(
        frames.contains(&InjectedFrame::Bytes(b"\x03".to_vec())),
        "binary keystrokes should reach the agent TTY, got {frames:?}"
    );
    assert!(
        frames.contains(&InjectedFrame::Resize(100, 40)),
        "resize should reach the agent TTY, got {frames:?}"
    );

    harness.shutdown();
}

/// An observer connection receives output but its input is dropped and never
/// reaches the agent.
#[tokio::test]
async fn test_webui_terminal_readonly_observer_cannot_inject() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;

    controller
        .push(
            &session_id,
            TaskManagerMessage::PtyData(b"visible".to_vec()),
        )
        .await;

    let url = harness.terminal_ws_url(&session_id, "mode=observer");
    let (mut ws, _resp) = connect_async(&url).await.expect("observer WS connects");

    // Observer still receives output. The recorder reported no size, so no
    // grid is claimed (the hub's model would only have its 80x24 default):
    // the snapshot follows the hello directly.
    expect_hello(&mut ws, "ro").await;
    let data = next_json(&mut ws).await;
    assert_eq!(
        data.get("type").and_then(Value::as_str),
        Some("pty"),
        "{data}"
    );
    assert!(paint(80, 24, &data).screen().contents().contains("visible"));

    // Observer attempts to inject — both encodings.
    ws.send(WsMessage::Text(
        json!({ "type": "input", "encoding": "base64", "data": B64.encode(b"rm -rf /\n") })
            .to_string(),
    ))
    .await
    .expect("send input frame");
    ws.send(WsMessage::Binary(b"hostile".to_vec()))
        .await
        .expect("send binary frame");
    ws.send(WsMessage::Text(
        json!({ "type": "resize", "cols": 5, "rows": 5 }).to_string(),
    ))
    .await
    .expect("send resize frame");

    // Give the server time to (not) forward anything.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let frames = controller.injected_frames(&session_id).await;
    assert!(
        frames.is_empty(),
        "observer input must not reach the agent, got {frames:?}"
    );

    harness.shutdown();
}

async fn wait_for_frames(
    controller: &TestTaskController,
    session_id: &str,
    want: usize,
) -> Vec<InjectedFrame> {
    for _ in 0..50 {
        let frames = controller.injected_frames(session_id).await;
        if frames.len() >= want {
            return frames;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    controller.injected_frames(session_id).await
}

/// A browser that attaches long after the session started — once the frames
/// that drew the screen and set the modes have left the in-memory backlog —
/// is painted the whole screen on the agent's grid, with those modes, and
/// then follows the live stream.
#[tokio::test]
async fn test_webui_terminal_ws_paints_a_late_follower_from_a_snapshot() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;

    controller.push(&session_id, TaskManagerMessage::BacklogFloor(0)).await;
    controller.push(&session_id, TaskManagerMessage::PtyResize((100, 30))).await;
    controller
        .push(
            &session_id,
            TaskManagerMessage::PtyData(
                b"\x1b[?2004h\x1b[?1h\x1b[?1049h\x1b[H\x1b[1mHEADER-DRAWN-ONCE\x1b[0m".to_vec(),
            ),
        )
        .await;
    // Far more frames than the backlog keeps, each an incremental redraw.
    for i in 0..3000 {
        controller
            .push(
                &session_id,
                TaskManagerMessage::PtyData(format!("\x1b[12;4Hstatus {i:05}").into_bytes()),
            )
            .await;
    }

    let url = harness.terminal_ws_url(&session_id, "mode=auto");
    let (mut ws, _resp) = connect_async(&url).await.expect("terminal WS connects");
    expect_hello(&mut ws, "rw").await;
    let grid = next_json(&mut ws).await;
    assert_eq!(grid.get("type").and_then(Value::as_str), Some("resize"));
    assert_eq!(grid.get("cols").and_then(Value::as_u64), Some(100));
    assert_eq!(grid.get("rows").and_then(Value::as_u64), Some(30));
    let snapshot = next_json(&mut ws).await;
    let screen = paint(100, 30, &snapshot);
    let text = screen.screen().contents();
    assert!(text.contains("HEADER-DRAWN-ONCE"), "{text}");
    assert!(text.contains("status 02999"), "{text}");
    assert!(
        screen.screen().bracketed_paste(),
        "bracketed paste set at the start"
    );
    assert!(
        screen.screen().application_cursor(),
        "application cursor set at the start"
    );
    assert!(screen.screen().alternate_screen(), "the alternate screen");

    controller
        .push(&session_id, TaskManagerMessage::PtyData(b"LIVE".to_vec()))
        .await;
    assert_eq!(decode_pty(&next_json(&mut ws).await), b"LIVE");

    harness.shutdown();
}

/// `mode=ro`, the spelling API.md documents, is read-only: its input never
/// reaches the agent. (It used to be taken as read-write, failing open.)
#[tokio::test]
async fn test_webui_terminal_mode_ro_is_read_only() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;

    let url = harness.terminal_ws_url(&session_id, "mode=ro");
    let (mut ws, _resp) = connect_async(&url).await.expect("terminal WS connects");
    expect_hello(&mut ws, "ro").await;
    ws.send(WsMessage::Text(
        json!({ "type": "input", "encoding": "base64", "data": B64.encode(b"x\n") }).to_string(),
    ))
    .await
    .expect("send input frame");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(controller.injected_frames(&session_id).await.is_empty());

    harness.shutdown();
}

/// A session's stream reached this server with a gap (here: its first
/// announcement is a floor past the start), so the hub's screen model cannot
/// show what was drawn before it. The snapshot is then rebuilt from the
/// session's `recording.ahr` — which the session's recorder wrote in the
/// local recorders' directory, not in the server's own recordings directory
/// (the two differ on a daemon without `AH_HOME`). Before the server looked
/// there, the browser was painted only the frames after the gap.
#[tokio::test]
async fn test_webui_terminal_ws_rebuilds_a_gap_from_the_recorders_recording() {
    use ah_recorder::format::{RecData, RecResize, Record};
    use ah_recorder::writer::{AhrWriter, WriterConfig};

    let server_recordings = tempfile::tempdir().expect("tempdir");
    let recorder_recordings = tempfile::tempdir().expect("tempdir");
    let controller = Arc::new(TestTaskController::new());
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: None,
        enable_cors: true,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        recordings_dir: Some(server_recordings.path().to_path_buf()),
        local_recordings_dir: Some(recorder_recordings.path().to_path_buf()),
        ..ah_rest_server::ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(controller.clone(), config).await;
    let session_id = harness.create_session().await;

    // What the recorder wrote before the gap, in its own directory.
    let drawn = b"\x1b[?1049h\x1b[H\x1b[1mHEADER-BEFORE-THE-GAP\x1b[0m".to_vec();
    let recording = recorder_recordings.path().join(&session_id).join("recording.ahr");
    std::fs::create_dir_all(recording.parent().expect("session dir")).expect("mkdir");
    let mut writer = AhrWriter::create(&recording, WriterConfig::default()).expect("AHR writer");
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("resize record");
    writer
        .append_record(Record::Data(RecData::new(2, 0, drawn.clone())))
        .expect("data record");
    writer.finalize().expect("finalize AHR");

    // The server's stream starts after it.
    let gap = drawn.len() as u64;
    controller.push(&session_id, TaskManagerMessage::BacklogFloor(gap)).await;
    controller
        .push(
            &session_id,
            TaskManagerMessage::PtyData(b"\x1b[5;1HAFTER-THE-GAP".to_vec()),
        )
        .await;

    let url = harness.terminal_ws_url(&session_id, "mode=auto");
    let (mut ws, _resp) = connect_async(&url).await.expect("terminal WS connects");
    expect_hello(&mut ws, "rw").await;
    // Paint everything the attach sends on a fresh terminal.
    let mut screen = ScreenModel::new(80, 24);
    loop {
        let frame = next_json(&mut ws).await;
        if frame.get("type").and_then(Value::as_str) == Some("pty") {
            screen.process(&decode_pty(&frame));
        }
        if screen.screen().contents().contains("AFTER-THE-GAP") {
            break;
        }
    }
    let text = screen.screen().contents();
    assert!(
        text.contains("HEADER-BEFORE-THE-GAP"),
        "what was drawn before the gap, from the recorder's recording: {text}"
    );
    assert!(
        screen.screen().alternate_screen(),
        "the mode set before the gap"
    );

    harness.shutdown();
}

/// The PTY takes the smallest grid of the active viewers (tmux's rule,
/// `specs/WebUI-Terminal-Size.md` TSIZE-AREQ4 to TSIZE-AREQ6): two browsers
/// report different grids and the session is resized to the smaller; the
/// smaller one's tab is hidden and the session grows back to the larger.
/// Each change reaches the session once.
#[tokio::test]
async fn test_webui_terminal_viewers_size_the_pty_to_the_smallest_active() {
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;
    controller.push(&session_id, TaskManagerMessage::BacklogFloor(0)).await;
    controller.push(&session_id, TaskManagerMessage::PtyResize((80, 24))).await;

    let url = harness.terminal_ws_url(&session_id, "mode=auto");
    let (mut large, _) = connect_async(&url).await.expect("first viewer connects");
    let (mut small, _) = connect_async(&url).await.expect("second viewer connects");
    expect_hello(&mut large, "rw").await;
    expect_hello(&mut small, "rw").await;
    let viewer = |cols: u16, rows: u16, active: bool| {
        WsMessage::Text(
            json!({ "type": "viewer", "cols": cols, "rows": rows, "active": active }).to_string(),
        )
    };
    large.send(viewer(200, 50, true)).await.expect("report");
    small.send(viewer(120, 40, true)).await.expect("report");

    let resizes = |frames: Vec<InjectedFrame>| {
        frames
            .into_iter()
            .filter_map(|frame| match frame {
                InjectedFrame::Resize(cols, rows) => Some((cols, rows)),
                InjectedFrame::Bytes(_) => None,
            })
            .collect::<Vec<_>>()
    };
    let mut seen = Vec::new();
    for _ in 0..100 {
        seen = resizes(controller.injected_frames(&session_id).await);
        if !seen.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(seen, vec![(120, 40)], "the smaller active grid, once");

    small.send(viewer(120, 40, false)).await.expect("report");
    for _ in 0..100 {
        seen = resizes(controller.injected_frames(&session_id).await);
        if seen.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        seen,
        vec![(120, 40), (200, 50)],
        "the hidden viewer no longer counts"
    );

    harness.shutdown();
}
