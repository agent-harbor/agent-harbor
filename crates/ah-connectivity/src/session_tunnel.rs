// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing M12 / M13e2 (WS16): the **cross-machine leg** of the
//! daemon-mediated session-socket tunnel.
//!
//! `ah session view --remote-via-daemon` opens a follower over a
//! daemon-mediated tunnel to a session's executor. When the executor lives on
//! the SAME host as the daemon, the daemon resolves a local session-socket UDS
//! and bridges bytes directly (see `ah-daemon`'s `SessionSocketResolver`).
//! When the executor lives on ANOTHER machine behind an enrolled `ah serve`,
//! the daemon must reach it over the long-lived **enrollment QUIC connection** —
//! the same connection the server already uses to open server->executor bidi
//! streams for pull-RPC (`ah_executor_control_proto`; see
//! `ah-rest-server::executor_routing::QuicPullClient`).
//!
//! This module carries the raw session-socket byte stream over one such bidi
//! stream:
//!
//! - [`open_session_socket_tunnel`] is the **server (access-point) side**. It
//!   opens a bidi stream on the enrollment connection, sends a framed
//!   [`TunnelOpen`], waits for a framed [`TunnelAck`], and — on success —
//!   returns a [`QuicDuplexStream`](crate::QuicDuplexStream) whose bytes are
//!   the remote session socket's bytes. The daemon then bridges this stream to
//!   the local follower exactly as it bridges a local UDS.
//!
//! - [`serve_session_socket_tunnels`] is the **executor side**. It accepts
//!   bidi streams, reads the [`TunnelOpen`], resolves its LOCAL session-socket
//!   stream via the injected [`SessionSocketConnector`], acks, and bridges
//!   bytes between the QUIC stream and the resolved local stream until either
//!   side closes.
//!
//! The follower / recorder passthrough framing (`ah_passthrough_protocol`)
//! rides opaquely inside the tunnel — this module is transport glue only and
//! never inspects the bridged bytes.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::QuicDuplexStream;

/// Maximum size of a tunnel handshake frame (the JSON [`TunnelOpen`] /
/// [`TunnelAck`]). Handshake payloads are tiny; the cap only guards against a
/// malicious peer trying to make us allocate an unbounded buffer.
const MAX_HANDSHAKE_FRAME_BYTES: usize = 64 * 1024;

/// Handshake frame the server sends to request a tunnel to a specific
/// session-socket on the executor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelOpen {
    pub session_id: String,
    pub execution_id: String,
}

/// Handshake frame the executor sends in reply. When `ok` is true the stream
/// immediately becomes a raw byte tunnel; otherwise `error` explains the
/// refusal and the stream is closed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelAck {
    pub ok: bool,
    pub error: String,
}

/// Any `AsyncRead + AsyncWrite` the executor-side resolver can hand back as the
/// LOCAL session-socket endpoint (e.g. a `tokio::net::UnixStream`).
pub trait SessionSocketIo: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> SessionSocketIo for T {}

/// Boxed local session-socket stream returned by a [`SessionSocketConnector`].
pub type BoxedSessionSocket = Box<dyn SessionSocketIo>;

/// Executor-side resolver: maps `(session_id, execution_id)` to a connected
/// LOCAL session-socket stream, or an error string the executor sends back in
/// the [`TunnelAck`].
pub type SessionSocketConnector = Arc<
    dyn Fn(
            String,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<BoxedSessionSocket, String>> + Send>>
        + Send
        + Sync,
>;

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, bytes: &[u8]) -> std::io::Result<()> {
    w.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
    w.write_all(bytes).await?;
    w.flush().await
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let n = u32::from_le_bytes(len) as usize;
    if n > MAX_HANDSHAKE_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("tunnel handshake frame too large: {n} bytes"),
        ));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

/// SERVER side: open a cross-machine session-socket tunnel over `conn` (an
/// enrolled executor's long-lived QUIC connection). On success the returned
/// [`QuicDuplexStream`] is a raw byte pipe to the executor's local session
/// socket for `(session_id, execution_id)`.
///
/// A returned `Err` covers both transport failures (the bidi stream could not
/// be opened / the handshake could not be read) and an executor refusal
/// ([`TunnelAck::ok`] == false, e.g. the session is unknown on that executor).
/// The daemon surfaces this as `OpenSessionSocketTunnelResponse{ok:false}`.
pub async fn open_session_socket_tunnel(
    conn: &quinn::Connection,
    session_id: &str,
    execution_id: &str,
) -> std::io::Result<QuicDuplexStream> {
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| std::io::Error::other(format!("open bidi tunnel stream: {e}")))?;

    let open = TunnelOpen {
        session_id: session_id.to_string(),
        execution_id: execution_id.to_string(),
    };
    let open_bytes = serde_json::to_vec(&open)
        .map_err(|e| std::io::Error::other(format!("encode TunnelOpen: {e}")))?;
    write_frame(&mut send, &open_bytes).await?;

    let ack_bytes = read_frame(&mut recv).await?;
    let ack: TunnelAck = serde_json::from_slice(&ack_bytes)
        .map_err(|e| std::io::Error::other(format!("decode TunnelAck: {e}")))?;
    if !ack.ok {
        return Err(std::io::Error::other(format!(
            "remote executor refused session-socket tunnel: {}",
            ack.error
        )));
    }
    // `read_frame` used `read_exact`, so no post-ack bytes were consumed; the
    // duplex starts with an empty pre-buffer and any subsequent session-socket
    // bytes are read straight off the QUIC recv stream.
    Ok(QuicDuplexStream::new(send, recv, Vec::new()))
}

/// EXECUTOR side: accept and serve session-socket tunnel streams on `conn`
/// until the connection closes. Each accepted bidi stream is handled by
/// [`serve_one_session_socket_tunnel`] on its own task.
///
/// This mirrors `ah_cli::server::pull_rpc_dispatcher::serve_connection` (the
/// pull-RPC accept loop that already rides the enrollment QUIC connection); the
/// only difference is that a tunnel stream flips to raw bytes after its
/// handshake instead of carrying a single unary request/response.
pub async fn serve_session_socket_tunnels(
    conn: quinn::Connection,
    resolve: SessionSocketConnector,
) {
    loop {
        match conn.accept_bi().await {
            Ok((send, recv)) => {
                let resolve = resolve.clone();
                tokio::spawn(async move {
                    serve_one_session_socket_tunnel(send, recv, resolve).await;
                });
            }
            Err(err) => {
                tracing::debug!(
                    component = "session-socket-tunnel",
                    error = %err,
                    "QUIC connection closed; tunnel accept loop exiting"
                );
                return;
            }
        }
    }
}

/// EXECUTOR side: serve one accepted bidi stream — read the [`TunnelOpen`],
/// resolve the local session socket, reply with a [`TunnelAck`], then bridge
/// raw bytes between the QUIC stream and the resolved local stream until either
/// side closes.
pub async fn serve_one_session_socket_tunnel(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    resolve: SessionSocketConnector,
) {
    let open = match read_frame(&mut recv).await {
        Ok(bytes) => match serde_json::from_slice::<TunnelOpen>(&bytes) {
            Ok(open) => open,
            Err(err) => {
                tracing::warn!(
                    component = "session-socket-tunnel",
                    error = %err,
                    "decode TunnelOpen failed; dropping stream"
                );
                return;
            }
        },
        Err(err) => {
            tracing::warn!(
                component = "session-socket-tunnel",
                error = %err,
                "read TunnelOpen failed; dropping stream"
            );
            return;
        }
    };

    let target = match resolve(open.session_id.clone(), open.execution_id.clone()).await {
        Ok(target) => target,
        Err(err) => {
            // Report the refusal so the server can surface a real error to the
            // follower rather than a silent hang.
            let ack = TunnelAck {
                ok: false,
                error: err,
            };
            if let Ok(bytes) = serde_json::to_vec(&ack) {
                let _ = write_frame(&mut send, &bytes).await;
            }
            let _ = send.finish();
            return;
        }
    };

    let ack = TunnelAck {
        ok: true,
        error: String::new(),
    };
    match serde_json::to_vec(&ack) {
        Ok(bytes) => {
            if write_frame(&mut send, &bytes).await.is_err() {
                return;
            }
        }
        Err(_) => return,
    }

    // Bridge raw bytes both ways until either side closes.
    let quic = QuicDuplexStream::new(send, recv, Vec::new());
    let (mut quic_r, mut quic_w) = tokio::io::split(quic);
    let (mut tgt_r, mut tgt_w) = tokio::io::split(target);
    let q_to_t = async move {
        let _ = tokio::io::copy(&mut quic_r, &mut tgt_w).await;
        let _ = tgt_w.shutdown().await;
    };
    let t_to_q = async move {
        let _ = tokio::io::copy(&mut tgt_r, &mut quic_w).await;
        let _ = quic_w.shutdown().await;
    };
    tokio::join!(q_to_t, t_to_q);
}

/// Build a [`SessionSocketConnector`] that connects a Unix-domain session
/// socket resolved by `resolve_path`. This is the executor-side production
/// shape: the executor knows its own on-disk session-socket topology and
/// hands back a connected `UnixStream` for the bridge to pump.
#[cfg(unix)]
pub fn unix_session_socket_connector<F>(resolve_path: F) -> SessionSocketConnector
where
    F: Fn(&str, &str) -> Result<std::path::PathBuf, String> + Send + Sync + 'static,
{
    let resolve_path = Arc::new(resolve_path);
    Arc::new(move |session_id: String, execution_id: String| {
        let resolve_path = resolve_path.clone();
        Box::pin(async move {
            let path = resolve_path(&session_id, &execution_id)?;
            let stream = tokio::net::UnixStream::connect(&path)
                .await
                .map_err(|e| format!("connect local session socket {}: {e}", path.display()))?;
            Ok(Box::new(stream) as BoxedSessionSocket)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_open_round_trips_json() {
        let open = TunnelOpen {
            session_id: "sess-1".into(),
            execution_id: "exec-1".into(),
        };
        let bytes = serde_json::to_vec(&open).unwrap();
        let back: TunnelOpen = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(open, back);
    }

    #[test]
    fn tunnel_ack_round_trips_json() {
        for ack in [
            TunnelAck {
                ok: true,
                error: String::new(),
            },
            TunnelAck {
                ok: false,
                error: "no such session".into(),
            },
        ] {
            let bytes = serde_json::to_vec(&ack).unwrap();
            let back: TunnelAck = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(ack, back);
        }
    }

    #[tokio::test]
    async fn frame_round_trips_over_duplex() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let payload = b"hello frame";
        write_frame(&mut a, payload).await.unwrap();
        let got = read_frame(&mut b).await.unwrap();
        assert_eq!(got, payload);
    }
}
