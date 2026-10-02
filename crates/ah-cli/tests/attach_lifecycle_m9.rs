// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: backlog, detach and fan-out, over real QUIC to a real PTY.
//!
//! Three properties that make cross-machine attach behave like `tmux attach`
//! rather than a log tail, each driven end to end: an attaching terminal
//! paints the current screen, dropping a stream costs the session nothing, and
//! several attachments share one PTY.

// Unix-only: these drive a recorded `sh` session over its Unix session socket,
// which the recorder binds as a named pipe (no filesystem entry) on Windows.
#![cfg(unix)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use ah_cli::agent::access_point::open_attach_stream;
use ah_passthrough_protocol::FollowerToServer;
use anyhow::Result;
use quinn::Endpoint;
use tokio::io::AsyncWriteExt;

#[path = "common/attach_quic_harness.rs"]
mod attach_quic_harness;

use attach_quic_harness::{
    RecordedSession, SERVER_NAME, attach_request, client_config, server_config, socket_root,
    spawn_executor,
};

/// The line every session in this suite prints before anyone attaches, so
/// there is backlog to replay without a keystroke.
const BACKLOG_MARKER: &str = "BACKLOG-MARKER";

/// Read from an attach stream until `needle` appears or time runs out.
///
/// `leading` seeds the buffer with the session bytes that shared a read with
/// the handshake answer: they ARE the front of the stream (usually the first
/// backlog frame), and dropping them clips the replay whenever the executor's
/// writes coalesce onto one datagram — which is exactly what a reattach's
/// hot, immediately-available replay does. Production
/// (`relay_terminal_ws_remote`) forwards `leading` first for the same reason.
/// Pass an empty vec for follow-up reads on an already-seeded stream.
async fn read_until(
    recv: &mut quinn::RecvStream,
    needle: &str,
    secs: u64,
    leading: Vec<u8>,
) -> String {
    let mut seen = leading;
    let mut buf = vec![0u8; 8192];
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if String::from_utf8_lossy(&seen).contains(needle) {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(400), recv.read(&mut buf)).await {
            Ok(Ok(Some(0))) | Ok(Ok(None)) => break,
            Ok(Ok(Some(n))) => seen.extend_from_slice(&buf[..n]),
            Ok(Err(_)) | Err(_) => {}
        }
    }
    String::from_utf8_lossy(&seen).to_string()
}

/// Attaching mid-session paints the current screen before live output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_attach_replays_backlog_then_live() -> Result<()> {
    let root = socket_root("ah-lc-")?;
    let session = RecordedSession::start(root.clone(), "m9-backlog", BACKLOG_MARKER).await?;
    let socket = session.socket.clone();

    // Let the session produce output BEFORE anyone attaches.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let addr = endpoint.local_addr()?;
    let executor = spawn_executor(endpoint, socket.clone());

    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, SERVER_NAME)?.await?;

    let ah_connectivity::attach_client::AttachedStream {
        mut send,
        mut recv,
        leading,
        ..
    } = open_attach_stream(&connection, attach_request("m9-backlog", "rw"))
        .await?
        .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;

    // The backlog arrives without anyone asking: a terminal that attached to a
    // running session and saw nothing would look broken, not empty.
    let painted = read_until(&mut recv, BACKLOG_MARKER, 15, leading).await;
    assert!(
        painted.contains(BACKLOG_MARKER),
        "attaching must replay what is already on screen; saw {painted:?}"
    );

    // And live output follows on the same stream.
    send.write_all(
        &FollowerToServer::Keystrokes(b"LIVE-AFTER\r".to_vec()).to_length_prefixed_bytes(),
    )
    .await?;
    send.flush().await?;
    let live = read_until(&mut recv, "LIVE-AFTER", 15, Vec::new()).await;
    assert!(
        live.contains("LIVE-AFTER"),
        "live output must follow the backlog; saw {live:?}"
    );

    executor.abort();
    session.cleanup().await;
    Ok(())
}

/// Dropping the stream leaves the session running; reattaching resumes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_detach_does_not_disturb_the_session() -> Result<()> {
    let root = socket_root("ah-lc-")?;
    let mut session = RecordedSession::start(root.clone(), "m9-detach", BACKLOG_MARKER).await?;
    let socket = session.socket.clone();

    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let addr = endpoint.local_addr()?;
    let executor = spawn_executor(endpoint, socket.clone());

    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, SERVER_NAME)?.await?;

    // Attach, type something, then DROP the stream — the "closed my laptop"
    // case that must not kill a session.
    {
        let ah_connectivity::attach_client::AttachedStream {
            mut send,
            mut recv,
            leading,
            ..
        } = open_attach_stream(&connection, attach_request("m9-detach", "rw"))
            .await?
            .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
        send.write_all(
            &FollowerToServer::Keystrokes(b"BEFORE-DETACH\r".to_vec()).to_length_prefixed_bytes(),
        )
        .await?;
        send.flush().await?;
        let seen = read_until(&mut recv, "BEFORE-DETACH", 15, leading).await;
        assert!(seen.contains("BEFORE-DETACH"), "saw {seen:?}");
    }

    // The session is still alive: `try_wait` reporting None is the process
    // itself saying so, not an inference from the absence of an error.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        session.is_running(),
        "dropping an attach stream must not end the agent session"
    );

    // Reattaching replays and resumes.
    let ah_connectivity::attach_client::AttachedStream {
        mut send,
        mut recv,
        leading,
        ..
    } = open_attach_stream(&connection, attach_request("m9-detach", "rw"))
        .await?
        .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
    let replayed = read_until(&mut recv, "BEFORE-DETACH", 15, leading).await;
    assert!(
        replayed.contains("BEFORE-DETACH"),
        "reattaching must replay what happened while detached; saw {replayed:?}"
    );

    send.write_all(
        &FollowerToServer::Keystrokes(b"AFTER-REATTACH\r".to_vec()).to_length_prefixed_bytes(),
    )
    .await?;
    send.flush().await?;
    let resumed = read_until(&mut recv, "AFTER-REATTACH", 15, Vec::new()).await;
    assert!(
        resumed.contains("AFTER-REATTACH"),
        "and resume live; saw {resumed:?}"
    );

    executor.abort();
    session.cleanup().await;
    Ok(())
}

/// Two attachments both see output and both can type.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_two_attachments_fan_out_and_interleave() -> Result<()> {
    let root = socket_root("ah-lc-")?;
    let session = RecordedSession::start(root.clone(), "m9-fanout", BACKLOG_MARKER).await?;
    let socket = session.socket.clone();

    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let addr = endpoint.local_addr()?;
    let executor = spawn_executor(endpoint, socket.clone());

    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, SERVER_NAME)?.await?;

    let ah_connectivity::attach_client::AttachedStream {
        send: mut send_a,
        recv: mut recv_a,
        leading: leading_a,
        ..
    } = open_attach_stream(&connection, attach_request("m9-fanout", "rw"))
        .await?
        .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
    let ah_connectivity::attach_client::AttachedStream {
        send: mut send_b,
        recv: mut recv_b,
        leading: leading_b,
        ..
    } = open_attach_stream(&connection, attach_request("m9-fanout", "rw"))
        .await?
        .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;

    // A types; BOTH see it. That is the fan-out — a second viewer joining must
    // not leave the first one blind, and neither is "the" attached client.
    send_a
        .write_all(&FollowerToServer::Keystrokes(b"FROM-A\r".to_vec()).to_length_prefixed_bytes())
        .await?;
    send_a.flush().await?;
    let seen_a = read_until(&mut recv_a, "FROM-A", 15, leading_a).await;
    let seen_b = read_until(&mut recv_b, "FROM-A", 15, leading_b).await;
    assert!(
        seen_a.contains("FROM-A"),
        "the typist sees their own input; saw {seen_a:?}"
    );
    assert!(
        seen_b.contains("FROM-A"),
        "and so does the other attachment; saw {seen_b:?}"
    );

    // B types; both see that too — input interleaves into one PTY rather than
    // one attachment owning it.
    send_b
        .write_all(&FollowerToServer::Keystrokes(b"FROM-B\r".to_vec()).to_length_prefixed_bytes())
        .await?;
    send_b.flush().await?;
    let seen_b = read_until(&mut recv_b, "FROM-B", 15, Vec::new()).await;
    let seen_a = read_until(&mut recv_a, "FROM-B", 15, Vec::new()).await;
    assert!(seen_b.contains("FROM-B"), "saw {seen_b:?}");
    assert!(
        seen_a.contains("FROM-B"),
        "the first attachment must see the second's input reach the PTY; saw {seen_a:?}"
    );

    executor.abort();
    session.cleanup().await;
    Ok(())
}
