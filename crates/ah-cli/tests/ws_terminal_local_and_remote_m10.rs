// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M10: `WS /api/v1/sessions/{id}/terminal` routes to a local
//! recorder or a remote executor, and a client cannot tell which.
//!
//! The specs' claim is that attachment does not depend on where the session
//! runs. That claim is only testable by attaching to both from ONE piece of
//! client code and comparing — which is what this does: the same connect, the
//! same frame reader, the same typed input, against a session on the server's
//! own host and against one on a real second executor reached over real QUIC.
//!
//! The remote leg is a genuine composition, not a stand-in: a recorded `sh`
//! on a real pseudo-terminal, an executor bridging its session socket onto an
//! `AttachSessionTerminal` stream, and the REST server routing the WebSocket
//! onto that stream because its routing table says the session lives there.

// Unix-only, like every suite built on `common/attach_quic_harness.rs`: the
// harness reaches its recorded PTY over `tokio::net::UnixStream` in a socket
// root under `/tmp`, none of which exists on Windows. Ungated, this target
// does not compile there, and `cargo clippy --all-targets` fails the whole
// workspace.
#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::{InjectedFrame, TestTaskController};
use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use ssz::{Decode, Encode};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[path = "common/attach_quic_harness.rs"]
mod attach_quic_harness;

use attach_quic_harness::{ExecutorFixture, RecordedSession, socket_root};

/// Frame a `TaskManagerMessage` the way the follower protocol does.
///
/// Written out here rather than borrowed from the server: the property under
/// test is that a CLIENT which knows only the wire format can drive both
/// paths, and reusing the server's own helper would quietly assume agreement
/// instead of demonstrating it.
fn frame(msg: &TaskManagerMessage) -> Vec<u8> {
    let body = msg.as_ssz_bytes();
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Decode one whole frame from a single binary WebSocket message.
///
/// Returning `None` for a message that is not exactly one frame is the
/// assertion, not a convenience: both paths must deliver one frame per
/// message, or a client would need to know which kind of session it attached
/// to in order to reassemble the stream.
fn unframe(bytes: &[u8]) -> Option<TaskManagerMessage> {
    if bytes.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes(bytes[0..4].try_into().ok()?) as usize;
    if bytes.len() != 4 + len {
        return None;
    }
    TaskManagerMessage::from_ssz_bytes(&bytes[4..]).ok()
}

/// Everything one attachment observed, so the two legs can be compared.
#[derive(Debug, Default)]
struct Observed {
    /// PTY bytes, concatenated in arrival order.
    output: Vec<u8>,
    /// How many binary messages arrived, each of which had to be one frame.
    frames: usize,
    /// Whether any message failed the one-frame-per-message rule.
    misframed: bool,
}

impl Observed {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output).to_string()
    }
}

/// Read binary frames from an attachment until `needle` appears or time runs out.
async fn read_until<S>(ws: &mut S, needle: &str, secs: u64) -> Observed
where
    S: futures_util::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    let mut seen = Observed::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if seen.text().contains(needle) {
            break;
        }
        let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_millis(500), ws.next()).await
        else {
            continue;
        };
        match message {
            WsMessage::Binary(bytes) => {
                seen.frames += 1;
                match unframe(&bytes) {
                    Some(TaskManagerMessage::PtyData(data)) => seen.output.extend_from_slice(&data),
                    Some(_) => {}
                    // A message that is not exactly one whole frame: the two
                    // paths have diverged in chunking.
                    None => seen.misframed = true,
                }
            }
            WsMessage::Close(_) => break,
            _ => continue,
        }
    }
    seen
}

/// The same client code attaches to a local session and to one on a second
/// real executor, and observes the same thing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_ws_terminal_attaches_to_local_and_remote_identically() -> Result<()> {
    const LOCAL_MARKER: &str = "HELLO-FROM-LOCAL";
    const REMOTE_MARKER: &str = "HELLO-FROM-REMOTE";

    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start(controller.clone()).await;

    // ---- The local leg: a session the server itself is recording. ----
    let local_id = harness.create_session().await;
    controller
        .push(
            &local_id,
            TaskManagerMessage::PtyData(format!("{LOCAL_MARKER}\r\n").into_bytes()),
        )
        .await;

    let (mut local_ws, _) =
        connect_async(&harness.terminal_ws_url(&local_id, "framing=binary")).await?;
    let local_seen = read_until(&mut local_ws, LOCAL_MARKER, 10).await;
    assert!(
        local_seen.text().contains(LOCAL_MARKER),
        "a local attachment must receive the session's output; saw {:?}",
        local_seen.text()
    );
    assert!(
        !local_seen.misframed && local_seen.frames > 0,
        "every local message must be exactly one whole frame; saw {local_seen:?}"
    );

    // And input reaches the session.
    local_ws
        .send(WsMessage::Binary(frame(&TaskManagerMessage::InjectInput(
            b"typed-local\r".to_vec(),
        ))))
        .await?;
    let local_input = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let injected = controller.injected_frames(&local_id).await;
            if injected.contains(&InjectedFrame::Bytes(b"typed-local\r".to_vec())) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or(false);
    assert!(local_input, "typed input must reach a local session");

    // ---- The remote leg: a session on a second executor, over real QUIC. ----
    let root = socket_root("ah-m10-")?;
    let session = RecordedSession::start(root.clone(), "m10-remote", REMOTE_MARKER).await?;
    let executor = ExecutorFixture::connect(session.socket.clone()).await?;

    // Tell the server the session lives there. The route id is the one the
    // REST caller uses; the executor knows the session by the recorder's id,
    // which is exactly the aliasing a real placement produces.
    let remote_id = harness.create_session().await;
    harness
        .executor_presence
        .register("m10-executor", "m10-vm", std::time::Instant::now())
        .await;
    harness
        .executor_presence
        .set_connection("m10-executor", executor.connection.clone())
        .await;
    harness
        .executor_router
        .set_executor_route_alias(
            remote_id.clone(),
            "m10-remote",
            "m10-executor",
            Arc::new(ah_rest_server::executor_routing::QuicPullClient::new(
                executor.connection.clone(),
            )),
        )
        .await;

    let (mut remote_ws, _) =
        connect_async(&harness.terminal_ws_url(&remote_id, "framing=binary")).await?;
    let remote_seen = read_until(&mut remote_ws, REMOTE_MARKER, 20).await;
    assert!(
        remote_seen.text().contains(REMOTE_MARKER),
        "a remote attachment must receive the real PTY's output; saw {:?}",
        remote_seen.text()
    );
    assert!(
        !remote_seen.misframed && remote_seen.frames > 0,
        "every remote message must be exactly one whole frame too; saw {remote_seen:?}"
    );

    // Input reaches the real PTY on the other machine, and the shell echoes it
    // back over the same attachment — which is the round trip that proves the
    // routing carried bytes both ways rather than only replaying a backlog.
    remote_ws
        .send(WsMessage::Binary(frame(&TaskManagerMessage::InjectInput(
            b"echo TYPED-REMOTE\r".to_vec(),
        ))))
        .await?;
    let echoed = read_until(&mut remote_ws, "TYPED-REMOTE", 20).await;
    assert!(
        echoed.text().contains("TYPED-REMOTE"),
        "typed input must reach the remote PTY and come back; saw {:?}",
        echoed.text()
    );
    assert!(
        !echoed.misframed,
        "the framing must not degrade once input is flowing; saw {echoed:?}"
    );

    drop(local_ws);
    drop(remote_ws);
    executor.shutdown();
    session.cleanup().await;
    harness.shutdown();
    Ok(())
}
