// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9/M10/M11: a real QUIC executor in front of a real PTY.
//!
//! Every end-to-end attach test needs the same three things — a QUIC endpoint
//! pair, an executor that serves `AttachSessionTerminal` by bridging to a
//! recorder's session socket, and a recorded session with a real
//! pseudo-terminal behind it. They live here so the transport under test is
//! literally the same code in each, rather than three lookalike copies that
//! could drift into testing three different things.

#![allow(dead_code)]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::agent::enroll::pump_attach_generic;
use ah_connectivity::control_messages::{AttachOk, AttachSessionTerminal, ControlMessage};
use ah_connectivity::install_default_crypto_provider;
use ah_passthrough_protocol::attach::AttachMode;
use anyhow::{Context, Result};
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rcgen::generate_simple_self_signed;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::AsyncWriteExt;

/// The name the test certificate is issued for, and so the name a client must
/// use when connecting.
pub const SERVER_NAME: &str = "test.fleet";

pub fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// A canonicalized temp root directly under `/tmp`.
///
/// Both properties are load-bearing on macOS: `/var/folders/...` (the default
/// temp dir) is reached through a symlink that trips `O_NOFOLLOW` in the
/// recorder, and `sockaddr_un.sun_path` is 104 bytes, which the default path
/// plus a socket name can exceed.
pub fn socket_root(prefix: &str) -> Result<PathBuf> {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp")?.keep();
    Ok(std::fs::canonicalize(&dir)?)
}

pub fn server_config() -> (ServerConfig, CertificateDer<'static>) {
    install_default_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec![SERVER_NAME.into()]).expect("cert");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key)
        .expect("server config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let mut server = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server"),
    ));
    server.transport_config(kept_alive_transport());
    (server, cert_der)
}

/// QUIC transport settings that keep an idle hub ↔ executor connection open.
///
/// quinn closes a connection that carries nothing for its idle timeout (30 s
/// by default, <https://docs.rs/quinn/latest/quinn/struct.TransportConfig.html#method.max_idle_timeout>)
/// unless keep-alives are sent. A real executor's enrollment channel
/// heartbeats; this fixture's carries only attach streams, so between two
/// attaches more than 30 s apart — routine on a heavily loaded host, where
/// opening the next multiplexer pane took minutes — the connection died and
/// the hub answered every later attach `503 executor_unreachable` ("lost").
fn kept_alive_transport() -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    Arc::new(transport)
}

pub fn client_config(cert: CertificateDer<'static>) -> ClientConfig {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(cert).expect("trust");
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let mut client = ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("quic client"),
    ));
    client.transport_config(kept_alive_transport());
    client
}

/// An executor endpoint that serves every attach stream it is offered.
///
/// Spawned once per test and left running, so a detach-and-reattach exercises
/// the same executor rather than a fresh one — which is the point: the session
/// has to survive the stream, not the process.
pub fn spawn_executor(endpoint: Endpoint, socket_path: PathBuf) -> tokio::task::JoinHandle<()> {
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

/// A running executor endpoint plus a client connection to it.
pub struct ExecutorFixture {
    pub connection: quinn::Connection,
    pub endpoint: Endpoint,
    handle: tokio::task::JoinHandle<()>,
    _client: Endpoint,
}

impl ExecutorFixture {
    /// Stand up an executor bridging to `socket_path` and dial it.
    pub async fn connect(socket_path: PathBuf) -> Result<Self> {
        let (server_cfg, cert) = server_config();
        let endpoint =
            Endpoint::server(server_cfg, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))?;
        let addr = endpoint.local_addr()?;
        let handle = spawn_executor(endpoint.clone(), socket_path);

        let mut client = Endpoint::client(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
        client.set_default_client_config(client_config(cert));
        let connection = client.connect(addr, SERVER_NAME)?.await?;

        Ok(Self {
            connection,
            endpoint,
            handle,
            _client: client,
        })
    }

    pub fn shutdown(self) {
        self.handle.abort();
    }
}

/// A recorded session with a real pseudo-terminal behind it.
///
/// The command prints immediately and then reads forever, so there is backlog
/// to replay without anyone having typed and a live PTY to type into.
pub struct RecordedSession {
    pub child: tokio::process::Child,
    pub socket: PathBuf,
    pub root: PathBuf,
}

impl RecordedSession {
    pub async fn start(root: PathBuf, id: &str, marker: &str) -> Result<Self> {
        Self::start_script(root, id, &format!("echo {marker}; cat")).await
    }

    /// [`Self::start`] running `script` (`sh -c`) as the session's command,
    /// for a test that needs the session to answer its input in a way only
    /// the session can — not a local echo of what was typed.
    pub async fn start_script(root: PathBuf, id: &str, script: &str) -> Result<Self> {
        let socket = root.join("s.sock");
        let child = tokio::process::Command::new(ah_bin())
            .args(["agent", "record", "--out-file"])
            .arg(root.join("s.ahr"))
            .args(["--headless", "--session-id", id, "--session-socket"])
            .arg(&socket)
            .args(["--", "sh", "-c", script])
            .env("HOME", &root)
            .env("AH_HOME", &root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawn the recorded session")?;

        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !socket.exists() {
            if std::time::Instant::now() > deadline {
                anyhow::bail!("no session socket appeared for {id}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(Self {
            child,
            socket,
            root,
        })
    }

    /// Whether the recorded process is still running.
    ///
    /// Asserted directly rather than inferred from the absence of an error: a
    /// detach that killed the session would otherwise look identical to one
    /// that did not.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn cleanup(mut self) {
        let _ = self.child.kill().await;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Kill the recorder even when the test panics before `cleanup`.
///
/// Without this a failing assertion leaks a live `sh -c '...; cat'` and its
/// socket directory for the rest of the machine's uptime — which is how a run
/// of these tests left a dozen orphaned recorders behind. A test that cannot
/// clean up after ITSELF failing is a test that makes the next failure harder
/// to read.
impl Drop for RecordedSession {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Clean up a root directory left behind by a test that manages its own child.
pub fn discard_root(root: &Path) {
    let _ = std::fs::remove_dir_all(root);
}

/// An attach request with a conventional viewport.
pub fn attach_request(session: &str, mode: &str) -> AttachSessionTerminal {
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
