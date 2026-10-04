// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real HTTP/2 framing for the M2c transport tests.
//!
//! [`transfer`] serves one response stream with the `h2` 0.4 server — the
//! stack the MITM's downstream side runs (`crates/llm-api-proxy/src/mitm.rs`,
//! `handle_h2_connection`, `send_h2_data`) — over an in-memory duplex, and
//! reads it with the `h2` client, so every DATA frame boundary, `END_STREAM`,
//! trailing HEADERS frame and `RST_STREAM` the tests see went through a real
//! HTTP/2 codec, flow control included. [`feed`] hands what the client
//! received to an [`Http2ResponseSource`] exactly as a proxy loop over
//! `h2::RecvStream` would.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use ah_active_proxy::{AssemblyEvent, Http2ResponseSource};
use bytes::Bytes;
use http::HeaderMap;
use tokio::sync::Notify;

/// One stream-level event of a response stream, as sent or received. A
/// stream that ends with neither trailers nor a reset ends with
/// `END_STREAM`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wire {
    /// One DATA frame payload.
    Data(Bytes),
    /// The trailing HEADERS frame.
    Trailers(HeaderMap),
    /// `RST_STREAM` with this error code.
    Reset(u32),
}

/// Serve `frames` as one HTTP/2 response stream — each `Data` as its own
/// DATA frame (split further only by flow control), then trailers, a reset,
/// or an empty `END_STREAM` DATA frame — and return what a real client
/// received, in order: one `Data` per DATA frame it read.
pub fn transfer(frames: &[Wire]) -> Vec<Wire> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let frames = frames.to_vec();
    runtime.block_on(async move {
        let (client_io, server_io) = tokio::io::duplex(1 << 20);
        let delivered = Arc::new(AtomicUsize::new(0));
        let progress = Arc::new(Notify::new());
        let server = tokio::spawn(serve(
            server_io,
            frames,
            delivered.clone(),
            progress.clone(),
        ));
        let (client, connection) = h2::client::handshake(client_io).await.expect("h2 client");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut client = client.ready().await.expect("h2 client ready");
        let request = http::Request::get("https://api.openai.com/v1/responses")
            .body(())
            .expect("request");
        let (response, _) = client.send_request(request, true).expect("send request");
        let mut body = response.await.expect("response head").into_body();
        let mut received = Vec::new();
        loop {
            match body.data().await {
                Some(Ok(data)) => {
                    let _ = body.flow_control().release_capacity(data.len());
                    delivered.fetch_add(data.len(), Ordering::SeqCst);
                    progress.notify_one();
                    received.push(Wire::Data(data));
                }
                Some(Err(error)) => {
                    let reason = error.reason().expect("a stream error carries a reason");
                    received.push(Wire::Reset(u32::from(reason)));
                    break;
                }
                None => {
                    if let Some(trailers) = body.trailers().await.expect("trailers") {
                        received.push(Wire::Trailers(trailers));
                    }
                    break;
                }
            }
        }
        server.await.expect("server task");
        received
    })
}

async fn serve(
    io: tokio::io::DuplexStream,
    frames: Vec<Wire>,
    delivered: Arc<AtomicUsize>,
    progress: Arc<Notify>,
) {
    let mut connection = h2::server::handshake(io).await.expect("h2 server");
    let (_request, mut respond) =
        connection.accept().await.expect("one request").expect("request accepted");
    // The connection is driven for as long as the client keeps it open.
    tokio::spawn(async move { while connection.accept().await.is_some() {} });
    let mut stream = respond
        .send_response(http::Response::new(()), false)
        .expect("send response head");
    let mut sent = 0;
    let mut ended = false;
    for frame in frames {
        match frame {
            Wire::Data(data) => {
                sent += data.len();
                send_all(&mut stream, data).await;
            }
            Wire::Trailers(trailers) => {
                stream.send_trailers(trailers).expect("send trailers");
                ended = true;
            }
            Wire::Reset(reason) => {
                // A reset discards the stream's undelivered data, so it is
                // sent once the client has read every byte before it.
                while delivered.load(Ordering::SeqCst) < sent {
                    progress.notified().await;
                }
                stream.send_reset(h2::Reason::from(reason));
                ended = true;
            }
        }
    }
    if !ended {
        stream.send_data(Bytes::new(), true).expect("send END_STREAM");
    }
}

/// Send one DATA payload, waiting for flow-control capacity like the MITM's
/// `send_h2_data`.
async fn send_all(stream: &mut h2::SendStream<Bytes>, mut data: Bytes) {
    while !data.is_empty() {
        if stream.capacity() == 0 {
            stream.reserve_capacity(data.len());
            let capacity = std::future::poll_fn(|cx| stream.poll_capacity(cx))
                .await
                .expect("stream open")
                .expect("capacity");
            if capacity == 0 {
                continue;
            }
        }
        let chunk = data.split_to(stream.capacity().min(data.len()));
        stream.send_data(chunk, false).expect("send DATA");
    }
}

/// Hand what an HTTP/2 client received to `source`, as a proxy loop would:
/// every DATA payload, then the trailers, the reset, or `END_STREAM`.
pub fn feed(
    source: &mut Http2ResponseSource,
    received: &[Wire],
    now: Instant,
) -> Vec<AssemblyEvent> {
    let mut events = Vec::new();
    let mut ended = false;
    for wire in received {
        let more = match wire {
            Wire::Data(data) => source.data(data, false, now),
            Wire::Trailers(trailers) => {
                ended = true;
                source.trailers(trailers.clone(), now)
            }
            Wire::Reset(reason) => {
                ended = true;
                source.reset(*reason)
            }
        };
        events.extend(more.expect("frame of an open stream"));
    }
    if !ended {
        events.extend(source.data(&[], true, now).expect("END_STREAM of an open stream"));
    }
    events
}
