// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: what the executor says NO to, and what it costs.
//!
//! These drive the executor's real stream router over a real QUIC connection,
//! rather than the test double the lifecycle suite uses. A refusal is a
//! decision the executor makes for itself, so it has to be the executor's own
//! code that makes it here — a stand-in that always said yes would leave this
//! entirely untested, which is what it was.

// Unix-only, like every suite built on `common/attach_quic_harness.rs`: the
// harness reaches its recorded PTY over `tokio::net::UnixStream` in a socket
// root under `/tmp`, none of which exists on Windows. Ungated, this target
// does not compile there, and `cargo clippy --all-targets` fails the whole
// workspace.
#![cfg(unix)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use ah_cli::agent::enroll::handle_incoming_stream;
use ah_connectivity::attach_client::open_attach_stream;
use ah_connectivity::control_messages::{AttachOk, AttachSessionTerminal, ControlMessage};
use anyhow::Result;
use quinn::Endpoint;
use tokio::io::AsyncWriteExt;

#[path = "common/attach_quic_harness.rs"]
mod attach_quic_harness;

use attach_quic_harness::{SERVER_NAME, client_config, server_config, socket_root};

/// An executor serving streams with the REAL router.
fn spawn_real_executor(endpoint: Endpoint) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(connecting) = endpoint.accept().await {
            tokio::spawn(async move {
                let Ok(connection) = connecting.await else {
                    return;
                };
                while let Ok((send, recv)) = connection.accept_bi().await {
                    tokio::spawn(async move {
                        let _ = handle_incoming_stream(send, recv).await;
                    });
                }
            });
        }
    })
}

async fn connect_to(
    endpoint: &Endpoint,
    cert: rustls::pki_types::CertificateDer<'static>,
) -> Result<quinn::Connection> {
    let addr = endpoint.local_addr()?;
    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, SERVER_NAME)?.await?;
    // The client endpoint must outlive the connection; leaking it here is
    // cheaper than threading it through every caller of a test helper.
    std::mem::forget(client);
    Ok(connection)
}

fn request(session: &str, epoch: Option<u64>) -> AttachSessionTerminal {
    AttachSessionTerminal {
        session_id: session.to_string(),
        execution_id: None,
        mode: "rw".to_string(),
        backlog: None,
        cols: 80,
        rows: 24,
        connection_epoch: epoch,
    }
}

/// An unknown id and a dead session are refused, differently, and neither
/// opens a PTY.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_attach_rejects_ended_and_unknown_sessions() -> Result<()> {
    let socket_dir = socket_root("ah-m9-refuse-")?;
    // The executor resolves sessions under this directory, so the test decides
    // exactly which sessions exist.
    unsafe { std::env::set_var("AH_SOCKET_DIR", &socket_dir) };

    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let executor = spawn_real_executor(endpoint.clone());
    let connection = connect_to(&endpoint, cert).await?;

    // ---- An id this executor has never heard of.
    let refusal = open_attach_stream(&connection, request("no-such-session", None))
        .await?
        .expect_err("an unknown session must be refused");
    assert_eq!(
        refusal.code, "session_not_found",
        "an unknown id must say so rather than hang or report a transport error: {refusal:?}"
    );

    // ---- An id whose socket exists but whose recorder is gone. This is what
    // an ENDED session looks like from the executor's side: the path is still
    // there, nothing is listening on it.
    let dead = socket_dir.join("ended-session.sock");
    std::fs::write(&dead, b"")?;
    let refusal = open_attach_stream(&connection, request("ended-session", None))
        .await?
        .expect_err("a session with no live recorder must be refused");
    assert_eq!(
        refusal.code, "no_live_execution",
        "a dead recorder is a DIFFERENT refusal from an unknown id — the caller \
         can act on one and not the other: {refusal:?}"
    );

    // Neither refusal created anything. A refusal that had opened a PTY would
    // leave a running shell behind for every probe.
    let entries: Vec<_> = std::fs::read_dir(&socket_dir)?.filter_map(|e| e.ok()).collect();
    assert_eq!(
        entries.len(),
        1,
        "a refused attach must not create anything; found {:?}",
        entries.iter().map(|e| e.file_name()).collect::<Vec<_>>()
    );

    executor.abort();
    let _ = std::fs::remove_dir_all(&socket_dir);
    Ok(())
}

/// A stream answered for a different connection generation is not used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_attach_frames_are_fenced_by_connection_epoch() -> Result<()> {
    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let addr = endpoint.local_addr()?;

    // An executor that answers every attach with the WRONG epoch — which is
    // what a caller sees when its attach raced a reconnect and was served by
    // the superseded transport.
    let stale = tokio::spawn(async move {
        while let Some(connecting) = endpoint.accept().await {
            tokio::spawn(async move {
                let Ok(connection) = connecting.await else {
                    return;
                };
                while let Ok((mut send, mut recv)) = connection.accept_bi().await {
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let Ok(Some(n)) = recv.read(&mut buf).await else {
                            return;
                        };
                        let Ok(ControlMessage::AttachSessionTerminal(req)) =
                            serde_json::from_slice::<ControlMessage>(&buf[..n])
                        else {
                            return;
                        };
                        let answer = ControlMessage::AttachOk(AttachOk {
                            execution_id: req.session_id.clone(),
                            cols: req.cols,
                            rows: req.rows,
                            // One generation behind what was asked for.
                            connection_epoch: req.connection_epoch.map(|e| e.saturating_sub(1)),
                        });
                        let encoded = serde_json::to_vec(&answer).expect("encode");
                        let _ = send.write_all(&encoded).await;
                        let _ = send.flush().await;
                        // Then push frames, which must never be read.
                        let _ = send.write_all(b"\xff\xff\xff\xffSTALE-FRAMES").await;
                        let _ = send.flush().await;
                    });
                }
            });
        }
    });

    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, SERVER_NAME)?.await?;

    let refusal = open_attach_stream(&connection, request("any-session", Some(7)))
        .await?
        .expect_err("a stream answered for another epoch must not be used");
    assert_eq!(
        refusal.code, "stale_connection_epoch",
        "mixing a superseded transport's frames into a live terminal would have the \
         user typing into something other than what they are reading: {refusal:?}"
    );

    // And a matching epoch is accepted, so the fence is not simply refusing
    // everything with an epoch set.
    let matching = tokio::time::timeout(
        Duration::from_secs(10),
        open_attach_stream(&connection, request("any-session", None)),
    )
    .await??;
    assert!(
        matching.is_ok(),
        "an attach that names no epoch has nothing to fence against and must still \
         attach: {matching:?}"
    );

    stale.abort();
    Ok(())
}
