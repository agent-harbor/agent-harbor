// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: backlog, detach and fan-out, over real QUIC to a real PTY.
//!
//! Three properties that make cross-machine attach behave like `tmux attach`
//! rather than a log tail, each driven end to end: an attaching terminal
//! paints the current screen, dropping a stream costs the session nothing, and
//! several attachments share one PTY.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::agent::access_point::open_attach_stream;
use ah_cli::agent::enroll::pump_attach_generic;
use ah_connectivity::control_messages::{AttachOk, AttachSessionTerminal, ControlMessage};
use ah_connectivity::install_default_crypto_provider;
use ah_passthrough_protocol::FollowerToServer;
use ah_passthrough_protocol::attach::AttachMode;
use anyhow::{Context, Result};
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rcgen::generate_simple_self_signed;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::AsyncWriteExt;

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn socket_root() -> Result<PathBuf> {
    let dir = tempfile::Builder::new().prefix("ah-lc-").tempdir_in("/tmp")?.keep();
    Ok(std::fs::canonicalize(&dir)?)
}

fn server_config() -> (ServerConfig, CertificateDer<'static>) {
    install_default_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["test.fleet".into()]).expect("cert");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key)
        .expect("server config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    (
        ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server"),
        )),
        cert_der,
    )
}

fn client_config(cert: CertificateDer<'static>) -> ClientConfig {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(cert).expect("trust");
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("quic client"),
    ))
}

/// An executor endpoint that serves every attach stream it is offered.
///
/// Spawned once per test and left running, so a detach-and-reattach exercises
/// the same executor rather than a fresh one — which is the point: the session
/// has to survive the stream, not the process.
fn spawn_executor(endpoint: Endpoint, socket_path: PathBuf) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(connecting) = endpoint.accept().await {
            let socket_path = socket_path.clone();
            tokio::spawn(async move {
                let Ok(connection) = connecting.await else {
                    return;
                };
                while let Ok((mut send, mut recv)) = connection.accept_bi().await {
                    let socket_path = socket_path.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 8192];
                        let Ok(Some(n)) = recv.read(&mut buf).await else {
                            return;
                        };
                        let Ok(ControlMessage::AttachSessionTerminal(request)) =
                            serde_json::from_slice::<ControlMessage>(&buf[..n])
                        else {
                            return;
                        };
                        let Ok(socket) = tokio::net::UnixStream::connect(&socket_path).await else {
                            return;
                        };
                        let answer = ControlMessage::AttachOk(AttachOk {
                            execution_id: request.session_id.clone(),
                            cols: request.cols,
                            rows: request.rows,
                            connection_epoch: request.connection_epoch,
                        });
                        let encoded = serde_json::to_vec(&answer).expect("encode");
                        if send.write_all(&encoded).await.is_err() {
                            return;
                        }
                        let _ = send.flush().await;
                        let mode = if request.mode == "rw" {
                            AttachMode::ReadWrite
                        } else {
                            AttachMode::ReadOnly
                        };
                        let _ = pump_attach_generic(send, recv, socket, mode).await;
                    });
                }
            });
        }
    })
}

/// Start a session that prints immediately, so there is backlog to replay
/// without anyone having typed.
async fn start_session(root: &PathBuf, id: &str) -> Result<(tokio::process::Child, PathBuf)> {
    let socket = root.join("s.sock");
    let child = tokio::process::Command::new(ah_bin())
        .args(["agent", "record", "--out-file"])
        .arg(root.join("s.ahr"))
        .args(["--headless", "--session-id", id, "--session-socket"])
        .arg(&socket)
        .args(["--", "sh", "-c", "echo BACKLOG-MARKER; cat"])
        .env("HOME", root)
        .env("AH_HOME", root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn the recorded session")?;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !socket.exists() {
        if std::time::Instant::now() > deadline {
            anyhow::bail!("no session socket appeared");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok((child, socket))
}

/// Read from an attach stream until `needle` appears or time runs out.
async fn read_until(recv: &mut quinn::RecvStream, needle: &str, secs: u64) -> String {
    let mut seen = Vec::new();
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

fn attach_request(session: &str, mode: &str) -> AttachSessionTerminal {
    AttachSessionTerminal {
        session_id: session.to_string(),
        execution_id: None,
        mode: mode.to_string(),
        backlog: None,
        cols: 90,
        rows: 24,
        connection_epoch: Some(1),
    }
}

/// Attaching mid-session paints the current screen before live output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_attach_replays_backlog_then_live() -> Result<()> {
    let root = socket_root()?;
    let (mut session, socket) = start_session(&root, "m9-backlog").await?;

    // Let the session produce output BEFORE anyone attaches.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let addr = endpoint.local_addr()?;
    let executor = spawn_executor(endpoint, socket.clone());

    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, "test.fleet")?.await?;

    let (mut send, mut recv, _) =
        open_attach_stream(&connection, attach_request("m9-backlog", "rw"))
            .await?
            .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;

    // The backlog arrives without anyone asking: a terminal that attached to a
    // running session and saw nothing would look broken, not empty.
    let painted = read_until(&mut recv, "BACKLOG-MARKER", 15).await;
    assert!(
        painted.contains("BACKLOG-MARKER"),
        "attaching must replay what is already on screen; saw {painted:?}"
    );

    // And live output follows on the same stream.
    send.write_all(
        &FollowerToServer::Keystrokes(b"LIVE-AFTER\r".to_vec()).to_length_prefixed_bytes(),
    )
    .await?;
    send.flush().await?;
    let live = read_until(&mut recv, "LIVE-AFTER", 15).await;
    assert!(
        live.contains("LIVE-AFTER"),
        "live output must follow the backlog; saw {live:?}"
    );

    executor.abort();
    let _ = session.kill().await;
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Dropping the stream leaves the session running; reattaching resumes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_detach_does_not_disturb_the_session() -> Result<()> {
    let root = socket_root()?;
    let (mut session, socket) = start_session(&root, "m9-detach").await?;

    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let addr = endpoint.local_addr()?;
    let executor = spawn_executor(endpoint, socket.clone());

    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, "test.fleet")?.await?;

    // Attach, type something, then DROP the stream — the "closed my laptop"
    // case that must not kill a session.
    {
        let (mut send, mut recv, _) =
            open_attach_stream(&connection, attach_request("m9-detach", "rw"))
                .await?
                .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
        send.write_all(
            &FollowerToServer::Keystrokes(b"BEFORE-DETACH\r".to_vec()).to_length_prefixed_bytes(),
        )
        .await?;
        send.flush().await?;
        let seen = read_until(&mut recv, "BEFORE-DETACH", 15).await;
        assert!(seen.contains("BEFORE-DETACH"), "saw {seen:?}");
    }

    // The session is still alive: `try_wait` reporting None is the process
    // itself saying so, not an inference from the absence of an error.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        session.try_wait()?.is_none(),
        "dropping an attach stream must not end the agent session"
    );

    // Reattaching replays and resumes.
    let (mut send, mut recv, _) =
        open_attach_stream(&connection, attach_request("m9-detach", "rw"))
            .await?
            .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
    let replayed = read_until(&mut recv, "BEFORE-DETACH", 15).await;
    assert!(
        replayed.contains("BEFORE-DETACH"),
        "reattaching must replay what happened while detached; saw {replayed:?}"
    );

    send.write_all(
        &FollowerToServer::Keystrokes(b"AFTER-REATTACH\r".to_vec()).to_length_prefixed_bytes(),
    )
    .await?;
    send.flush().await?;
    let resumed = read_until(&mut recv, "AFTER-REATTACH", 15).await;
    assert!(
        resumed.contains("AFTER-REATTACH"),
        "and resume live; saw {resumed:?}"
    );

    executor.abort();
    let _ = session.kill().await;
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Two attachments both see output and both can type.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_two_attachments_fan_out_and_interleave() -> Result<()> {
    let root = socket_root()?;
    let (mut session, socket) = start_session(&root, "m9-fanout").await?;

    let (server_cfg, cert) = server_config();
    let endpoint = Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
    let addr = endpoint.local_addr()?;
    let executor = spawn_executor(endpoint, socket.clone());

    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client.connect(addr, "test.fleet")?.await?;

    let (mut send_a, mut recv_a, _) =
        open_attach_stream(&connection, attach_request("m9-fanout", "rw"))
            .await?
            .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;
    let (mut send_b, mut recv_b, _) =
        open_attach_stream(&connection, attach_request("m9-fanout", "rw"))
            .await?
            .map_err(|e| anyhow::anyhow!("refused: {e:?}"))?;

    // A types; BOTH see it. That is the fan-out — a second viewer joining must
    // not leave the first one blind, and neither is "the" attached client.
    send_a
        .write_all(&FollowerToServer::Keystrokes(b"FROM-A\r".to_vec()).to_length_prefixed_bytes())
        .await?;
    send_a.flush().await?;
    let seen_a = read_until(&mut recv_a, "FROM-A", 15).await;
    let seen_b = read_until(&mut recv_b, "FROM-A", 15).await;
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
    let seen_b = read_until(&mut recv_b, "FROM-B", 15).await;
    let seen_a = read_until(&mut recv_a, "FROM-B", 15).await;
    assert!(seen_b.contains("FROM-B"), "saw {seen_b:?}");
    assert!(
        seen_a.contains("FROM-B"),
        "the first attachment must see the second's input reach the PTY; saw {seen_a:?}"
    );

    executor.abort();
    let _ = session.kill().await;
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
