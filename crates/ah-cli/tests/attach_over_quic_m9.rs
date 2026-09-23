// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: an attach carried over a real QUIC connection to a real PTY.
//!
//! The component tests cover the bridge, the registry and the wire shapes
//! separately. This is the composition: a real QUIC stream between two real
//! endpoints, carrying the follower protocol to a `cat` running on a real
//! pseudo-terminal, with the executor's own handler on the far side.
//!
//! What it does NOT stand up is the enrollment handshake — SPIFFE identity,
//! the registry, the reconnect machinery. Those are M2's and are covered by
//! `fleet_connect_m4_e2e`. What is new here, and what could be wrong
//! independently of them, is whether the attach path survives a real
//! transport: whether the answer is read correctly off a stream that can
//! fragment, and whether PTY bytes and keystrokes cross it intact.

// Unix-only: the session it attaches to is a real PTY reached over
// `tokio::net::UnixStream` in a socket root under `/tmp`, none of which exists
// on Windows. Ungated, this target does not compile there, and
// `cargo clippy --all-targets` fails the whole workspace.
#![cfg(unix)]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::agent::access_point::open_attach_stream;
use ah_cli::agent::enroll::pump_attach_generic;
use ah_connectivity::control_messages::AttachSessionTerminal;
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

/// A short canonical root: macOS caps socket paths near 104 bytes.
fn socket_root() -> Result<PathBuf> {
    let dir = tempfile::Builder::new().prefix("ah-quic-").tempdir_in("/tmp")?.keep();
    Ok(std::fs::canonicalize(&dir)?)
}

fn server_config() -> (ServerConfig, CertificateDer<'static>) {
    install_default_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["test.fleet".into()]).expect("generate cert");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key)
        .expect("server config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];

    let config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server config"),
    ));
    (config, cert_der)
}

fn client_config(cert: CertificateDer<'static>) -> ClientConfig {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(cert).expect("trust the test cert");
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("quic client config"),
    ))
}

/// Start a real recorded `cat` session and return its socket path.
async fn start_recorded_session(
    root: &PathBuf,
    session_id: &str,
) -> Result<(tokio::process::Child, PathBuf)> {
    let socket = root.join("s.sock");
    let recording = root.join("s.ahr");
    let child = tokio::process::Command::new(ah_bin())
        .args(["agent", "record", "--out-file"])
        .arg(&recording)
        .args(["--headless", "--session-id", session_id, "--session-socket"])
        .arg(&socket)
        .args(["--", "cat"])
        .env("HOME", root)
        .env("AH_HOME", root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn a real recorded session")?;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !socket.exists() {
        if std::time::Instant::now() > deadline {
            anyhow::bail!("the recorder never published {}", socket.display());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok((child, socket))
}

/// A follower attached over a real QUIC stream drives a real PTY.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_attach_terminal_streams_real_pty_across_quic() -> Result<()> {
    let root = socket_root()?;
    let (mut recorder, session_socket) = start_recorded_session(&root, "m9-quic").await?;

    // --- A real QUIC endpoint pair --------------------------------------
    let (server_cfg, cert) = server_config();
    let executor_endpoint =
        Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))
            .context("bind the executor endpoint")?;
    let executor_addr = executor_endpoint.local_addr()?;

    // The executor side: accept one connection, serve one attach stream with
    // the SAME bridge the enrollment agent uses.
    let socket_path = session_socket.clone();
    let executor = tokio::spawn(async move {
        let connecting = executor_endpoint.accept().await.expect("a connection");
        let connection = connecting.await.expect("handshake");
        let (send, mut recv) = connection.accept_bi().await.expect("attach stream");

        // Read the request the server wrote.
        let mut buf = vec![0u8; 8192];
        let n = recv.read(&mut buf).await.expect("read request").unwrap_or(0);
        let message: ah_connectivity::control_messages::ControlMessage =
            serde_json::from_slice(&buf[..n]).expect("decode the attach request");
        let request = match message {
            ah_connectivity::control_messages::ControlMessage::AttachSessionTerminal(r) => r,
            other => panic!("expected an attach request, got {other:?}"),
        };

        let socket = tokio::net::UnixStream::connect(&socket_path).await.expect("session socket");
        let mut send = send;
        let answer = ah_connectivity::control_messages::ControlMessage::AttachOk(
            ah_connectivity::control_messages::AttachOk {
                execution_id: request.session_id.clone(),
                cols: request.cols,
                rows: request.rows,
                connection_epoch: request.connection_epoch,
            },
        );
        let encoded = serde_json::to_vec(&answer).expect("encode");
        send.write_all(&encoded).await.expect("send answer");
        send.flush().await.expect("flush");

        let _ = pump_attach_generic(send, recv, socket, AttachMode::ReadWrite).await;
    });

    // --- The server side opens the attach -------------------------------
    let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
    client.set_default_client_config(client_config(cert));
    let connection = client
        .connect(executor_addr, "test.fleet")?
        .await
        .context("connect to the executor")?;

    let outcome = open_attach_stream(
        &connection,
        AttachSessionTerminal {
            session_id: "m9-quic".to_string(),
            execution_id: None,
            mode: "rw".to_string(),
            backlog: None,
            cols: 100,
            rows: 30,
            connection_epoch: Some(11),
        },
    )
    .await?;

    let ah_connectivity::attach_client::AttachedStream {
        mut send,
        mut recv,
        ok,
        ..
    } = match outcome {
        Ok(parts) => parts,
        Err(err) => anyhow::bail!("the executor refused the attach: {err:?}"),
    };

    // The answer survived a real transport, epoch included — the field that
    // fences a superseded connection is useless if it does not round-trip.
    assert_eq!(ok.connection_epoch, Some(11));
    assert_eq!((ok.cols, ok.rows), (100, 30));

    // --- Type, and watch the real PTY echo it back ----------------------
    let keystrokes = FollowerToServer::Keystrokes(b"QUIC-ROUND-TRIP\r".to_vec());
    send.write_all(&keystrokes.to_length_prefixed_bytes()).await?;
    send.flush().await?;

    let mut seen = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut buf = vec![0u8; 8192];
    while std::time::Instant::now() < deadline {
        if String::from_utf8_lossy(&seen).contains("QUIC-ROUND-TRIP") {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(500), recv.read(&mut buf)).await {
            Ok(Ok(Some(0))) | Ok(Ok(None)) => break,
            Ok(Ok(Some(n))) => seen.extend_from_slice(&buf[..n]),
            Ok(Err(_)) | Err(_) => {}
        }
    }

    executor.abort();
    let _ = recorder.kill().await;
    let _ = recorder.wait().await;

    let as_text = String::from_utf8_lossy(&seen);
    assert!(
        as_text.contains("QUIC-ROUND-TRIP"),
        "keystrokes sent over a real QUIC stream must reach the real PTY and echo back; \
         saw {as_text:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
