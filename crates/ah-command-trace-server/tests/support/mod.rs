// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the frame and connection limit tests share: a recording
//! [`CommandTraceServer`] on a real socket, and a raw client that writes
//! frames byte by byte the way a shim, or a hostile peer, would.
//!
//! It uses only the API the server has always had (`new` and `run`), so a
//! test binary that needs nothing newer can also be run against the sources
//! from before the limits existed.

// Each test binary uses its own part of this module.
#![allow(dead_code)]

use ah_command_trace_proto::{
    HandshakeMessage, HandshakeResponse, Request, Response, decode_ssz, encode_ssz,
};
use ah_command_trace_server::{CommandTraceServer, ServerError};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// How long any single step of a test may wait before it fails instead.
pub const STEP: Duration = Duration::from_secs(10);

/// A server running in the test's runtime: it answers handshakes and records
/// every other request it is handed, in arrival order.
pub struct Serving {
    socket: PathBuf,
    _dir: tempfile::TempDir,
    received: Arc<Mutex<Vec<Request>>>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), ServerError>>>,
}

/// Start `configure(CommandTraceServer::new(<fresh socket>))` and return
/// once it accepts connections.
pub async fn serve(configure: impl FnOnce(CommandTraceServer) -> CommandTraceServer) -> Serving {
    let dir = tempfile::tempdir().expect("a temporary directory for the socket");
    let socket = dir.path().join("trace.sock");
    let mut server = configure(CommandTraceServer::new(&socket));
    let received: Arc<Mutex<Vec<Request>>> = Arc::default();
    let record = Arc::clone(&received);
    let handler = move |request: Request| {
        let record = Arc::clone(&record);
        async move {
            match request {
                Request::Handshake(_) => Some(Response::Handshake(HandshakeResponse {
                    success: true,
                    error_message: None,
                })),
                other => {
                    record.lock().expect("the record lock").push(other);
                    None
                }
            }
        }
    };
    let (shutdown, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move { server.run(handler, shutdown_rx).await });
    let serving = Serving {
        socket,
        _dir: dir,
        received,
        shutdown: Some(shutdown),
        task: Some(task),
    };
    // Proves the listener is up; the probe connection closes at once.
    drop(serving.connect().await);
    serving
}

impl Serving {
    /// A new raw connection to the server.
    pub async fn connect(&self) -> UnixStream {
        let deadline = tokio::time::Instant::now() + STEP;
        loop {
            match UnixStream::connect(&self.socket).await {
                Ok(stream) => return stream,
                Err(e) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "the server never accepted on {}: {e}",
                        self.socket.display()
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    }

    /// The socket the server listens on, for a client that must see a
    /// failed `connect` rather than wait for one to succeed.
    pub fn socket(&self) -> &std::path::Path {
        &self.socket
    }

    /// The requests other than handshakes the handler was given so far.
    pub fn received(&self) -> Vec<Request> {
        self.received.lock().expect("the record lock").clone()
    }

    /// Stop the server and wait for its accept loop to end.
    pub async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            let outcome = tokio::time::timeout(STEP, task).await;
            assert!(outcome.is_ok(), "the server did not stop within {STEP:?}");
        }
    }
}

/// `request` as one frame: its length as 4 little-endian bytes, then its SSZ
/// encoding.
pub fn frame(request: &Request) -> Vec<u8> {
    let bytes = encode_ssz(request);
    let len = u32::try_from(bytes.len()).expect("a test frame fits a u32 length");
    let mut frame = Vec::with_capacity(4 + bytes.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&bytes);
    frame
}

/// Write `request` as one frame (see [`frame`]).
pub async fn send(stream: &mut UnixStream, request: &Request) {
    stream.write_all(&frame(request)).await.expect("write the frame");
    stream.flush().await.expect("flush the frame");
}

/// Read one response frame, failing the test if none arrives within [`STEP`].
pub async fn response(stream: &mut UnixStream) -> Response {
    let read = async {
        let mut len = [0u8; 4];
        stream.read_exact(&mut len).await?;
        let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
        stream.read_exact(&mut body).await?;
        Ok::<_, std::io::Error>(body)
    };
    let body = tokio::time::timeout(STEP, read)
        .await
        .expect("a response within the step budget")
        .expect("read a response frame");
    decode_ssz(&body).expect("decode the response")
}

/// The handshake every shim connection opens with.
pub fn handshake_request() -> Request {
    Request::Handshake(HandshakeMessage {
        version: b"1.0".to_vec(),
        pid: std::process::id(),
        platform: b"linux".to_vec(),
    })
}

/// Shake hands and return the server's answer.
pub async fn handshake(stream: &mut UnixStream) -> HandshakeResponse {
    send(stream, &handshake_request()).await;
    match response(stream).await {
        Response::Handshake(answer) => answer,
        other => panic!("expected a handshake response, got {other:?}"),
    }
}

/// Whether the server closes `stream` within `limit`: a read that returns
/// end-of-file or a reset. Anything the server sends first is read past.
pub async fn closed_within(stream: &mut UnixStream, limit: Duration) -> bool {
    let wait = async {
        let mut sink = [0u8; 4096];
        loop {
            match stream.read(&mut sink).await {
                Ok(0) => return true,
                Ok(_) => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return true;
                }
                Err(e) => panic!("reading from the server failed: {e}"),
            }
        }
    };
    tokio::time::timeout(limit, wait).await.unwrap_or(false)
}
