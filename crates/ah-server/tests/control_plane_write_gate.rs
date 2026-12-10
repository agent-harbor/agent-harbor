// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A sandboxed peer's write over the daemon's control socket is refused, and
//! the refusal tells the client not to write the file itself (RA-M1b S4).
//!
//! `QueueWrite`, and `SessionWrite` (the wrapper's registry writes and the
//! proxy ledger's), are behind the steering gate. The refusal used to be an
//! `Err(string)`, which a client reads as "the daemon is down" and answers by
//! writing `daemon.sqlite` itself; the gate then held only as far as the
//! sandbox hid the file
//! (`issues/2026-11-26-a-sandboxed-peer-the-control-socket-gate-refuses-writes-the-queue-and-session-registry-itself.org`).
//! It is now an `Ok` reply of the request's own failure shape, which no client
//! retries directly.
//!
//! The peer, the socket, the kernel attestation and `serve_daemon_control_socket`
//! are real; the two writers are recording stand-ins, because the claim is
//! whether the handler reaches the writer at all, and what the client is told.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_core::control_plane_wire::{
    ControlRequest, ControlResponse, QueueWriteWireRequest, SessionWriteWireRequest,
};
use ah_notification_routing::queue_forward::{QueueWriteReply, RefusalKind};
use ah_server::rpc::server::{
    ControlPeer, QueueWriter, SessionWriter, serve_daemon_control_socket,
};
use ah_server::test_support::NullTaskManager;

async fn serve(socket: PathBuf, queue_calls: Arc<AtomicUsize>, session_calls: Arc<AtomicUsize>) {
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
        let counting_queue = |calls: Arc<AtomicUsize>| -> QueueWriter {
            Arc::new(move |_payload: Vec<u8>, _peer: Option<i32>| {
                calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(b"\"Done\"".to_vec()) })
            })
        };
        let counting_session = |calls: Arc<AtomicUsize>| -> SessionWriter {
            Arc::new(move |_payload: Vec<u8>| {
                calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(b"\"Done\"".to_vec()) })
            })
        };
        let control_peer = ControlPeer::new(peer, None)
            .with_queue_writer(Some(counting_queue(queue_calls.clone())))
            .with_session_writer(Some(counting_session(session_calls.clone())));
        tokio::spawn(async move {
            let _ = serve_daemon_control_socket(
                Arc::new(NullTaskManager),
                stream,
                None,
                None,
                None,
                control_peer,
                None,
            )
            .await;
        });
    }
}

async fn wait_for(socket: &Path) {
    for _ in 0..200 {
        if socket.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the control socket was never bound: {}", socket.display());
}

fn from_a_sandbox(socket: &Path, request: &ControlRequest) -> Vec<u8> {
    let mut opener = request.to_length_prefixed_bytes();
    opener.extend_from_slice(&[1, 0, 0, 0, 0xFF]);
    let mut peer =
        ah_ipc::peer::sandboxed_peer::spawn(socket, &opener).expect("start a sandboxed peer");
    let reply = peer.read_until_closed().expect("the daemon answers");
    assert_eq!(peer.wait().expect("reap the peer"), 0, "the peer connected");
    assert!(
        reply.len() > 4,
        "the daemon sent no framed response: {reply:?}"
    );
    reply
}

async fn decode(framed: &[u8]) -> ControlResponse {
    ControlResponse::read_from(&mut &framed[..]).await.expect("a control response")
}

async fn from_outside(socket: &Path, request: &ControlRequest) -> ControlResponse {
    use tokio::io::AsyncWriteExt as _;
    let mut stream = tokio::net::UnixStream::connect(socket).await.expect("connect");
    stream
        .write_all(&request.to_length_prefixed_bytes())
        .await
        .expect("write the request");
    ControlResponse::read_from(&mut stream).await.expect("a control response")
}

fn queue_request() -> ControlRequest {
    ControlRequest::QueueWrite(QueueWriteWireRequest {
        request_id: 7,
        payload_json: b"{}".to_vec(),
    })
}

fn session_request() -> ControlRequest {
    ControlRequest::SessionWrite(SessionWriteWireRequest {
        request_id: 8,
        payload_json: b"{}".to_vec(),
    })
}

/// The queue write of a sandboxed peer never reaches the writer, and the reply
/// is a refusal that does not fall back to a direct write. The same peer from
/// outside any sandbox does reach it (the control).
#[tokio::test]
async fn a_sandboxed_peers_queue_write_is_denied_and_is_not_to_be_written_directly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("control.sock");
    let (queue_calls, session_calls) =
        (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    tokio::spawn(serve(
        socket.clone(),
        queue_calls.clone(),
        session_calls.clone(),
    ));
    wait_for(&socket).await;

    let framed = tokio::task::spawn_blocking({
        let socket = socket.clone();
        move || from_a_sandbox(&socket, &queue_request())
    })
    .await
    .expect("the sandboxed peer ran");
    let ControlResponse::QueueWrite(response) = decode(&framed).await else {
        panic!("not a QueueWrite response");
    };
    let result: Result<serde_json::Value, String> =
        serde_json::from_slice(&response.result_json).expect("a result");
    let value = result.expect("an Ok reply, not an Err the client reads as 'the daemon is down'");
    let reply: QueueWriteReply = serde_json::from_value(value).expect("a queue write reply");
    match reply {
        QueueWriteReply::Refused { kind, message, .. } => {
            assert!(
                !kind.falls_back_to_direct_write(),
                "the refusal must not send the client to the file: {kind:?}"
            );
            assert_eq!(kind, RefusalKind::Failed);
            assert!(
                message.contains("denied by the control socket's gate"),
                "{message}"
            );
        }
        other => panic!("not a refusal: {other:?}"),
    }
    assert_eq!(
        queue_calls.load(Ordering::SeqCst),
        0,
        "the sandboxed write reached the writer"
    );

    // Control: the same request from outside a sandbox is performed.
    let ControlResponse::QueueWrite(response) = from_outside(&socket, &queue_request()).await
    else {
        panic!("not a QueueWrite response");
    };
    assert!(
        serde_json::from_slice::<Result<serde_json::Value, String>>(&response.result_json)
            .expect("a result")
            .is_ok()
    );
    assert_eq!(
        queue_calls.load(Ordering::SeqCst),
        1,
        "the control write was not performed"
    );
}

/// The same for `SessionWrite`, which also carries the proxy ledger's writes:
/// the reply is the `Failed` shape of the registry's and the ledger's replies.
#[tokio::test]
async fn a_sandboxed_peers_session_write_is_denied_and_is_not_to_be_written_directly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("control.sock");
    let (queue_calls, session_calls) =
        (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    tokio::spawn(serve(
        socket.clone(),
        queue_calls.clone(),
        session_calls.clone(),
    ));
    wait_for(&socket).await;

    let framed = tokio::task::spawn_blocking({
        let socket = socket.clone();
        move || from_a_sandbox(&socket, &session_request())
    })
    .await
    .expect("the sandboxed peer ran");
    let ControlResponse::SessionWrite(response) = decode(&framed).await else {
        panic!("not a SessionWrite response");
    };
    let result: Result<serde_json::Value, String> =
        serde_json::from_slice(&response.result_json).expect("a result");
    let value = result.expect("an Ok reply, not an Err the client reads as 'the daemon is down'");
    let message = value["Failed"]["message"].as_str().expect("a Failed reply with a message");
    assert!(
        message.contains("denied by the control socket's gate"),
        "{message}"
    );
    assert_eq!(
        session_calls.load(Ordering::SeqCst),
        0,
        "the sandboxed write reached the writer"
    );
}
