// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13e2 (WS16): the **cross-machine executor leg** of
//! `ah session view --remote-via-daemon`.
//!
//! # What's exercised
//!
//! The same daemon-mediated `OpenSessionSocketTunnel` RPC the local-tunnel
//! tests use, but with the session's executor living behind a **second**
//! `ah serve` reachable only over a QUIC connection (the stand-in for the
//! long-lived enrollment connection an enrolled executor holds to the server).
//!
//! The topology, in-process:
//!
//! ```text
//!  follower ──UDS──▶ daemon control socket ──QUIC bidi──▶ remote executor ──UDS──▶ recorder(`cat`)
//!  (open_session_socket_tunnel_via_daemon)   (SessionTunnelResolver::Remote)   (serve_session_socket_tunnels)
//! ```
//!
//! - The "remote executor" runs a real QUIC server. On each accepted
//!   connection it runs
//!   [`ah_connectivity::session_tunnel::serve_session_socket_tunnels`], whose
//!   resolver connects the recorder's local session-socket UDS.
//! - The "server/daemon" holds one client QUIC connection to that executor. Its
//!   `OpenSessionSocketTunnel` resolver returns
//!   [`TunnelEndpoint::Remote`] by calling
//!   [`ah_connectivity::session_tunnel::open_session_socket_tunnel`] over the
//!   connection.
//! - A follower opens the tunnel through the daemon control socket and speaks
//!   the ordinary `ah_passthrough_protocol` framing — it never knows the bytes
//!   crossed a machine boundary.
//!
//! This proves the cross-machine bridge end-to-end (PtyData reaches the
//! follower; Keystrokes reach the remote `cat`) using an in-process QUIC
//! loopback, without needing two physical machines.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_connectivity::install_default_crypto_provider;
use ah_connectivity::session_tunnel::{
    open_session_socket_tunnel, serve_session_socket_tunnels, unix_session_socket_connector,
};
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use ah_server::rpc::client::open_session_socket_tunnel_via_daemon;
use ah_server::rpc::server::{
    SessionTunnelResolver, TunnelEndpoint, serve_control_socket_with_tunnel_resolver,
};
use quinn::{Endpoint, ServerConfig};
use rcgen::generate_simple_self_signed;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::time::timeout;

// =============================================================================
// QUIC loopback helpers (mirrors ah-connectivity/tests/quic_integration.rs)
// =============================================================================

fn gen_server_config() -> (ServerConfig, CertificateDer<'static>) {
    install_default_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["ap.test".into()]).expect("cert gen");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key_der = key_pair.serialize_der();
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], priv_key)
        .expect("server config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let server_config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server config"),
    ));
    (server_config, cert_der)
}

fn client_endpoint(server_cert: CertificateDer<'static>) -> Endpoint {
    install_default_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(server_cert).expect("add server cert to roots");
    let mut client_crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_config = quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(client_crypto)
            .expect("quic client config"),
    ));
    let mut endpoint =
        Endpoint::client("127.0.0.1:0".parse().expect("client addr")).expect("bind client");
    endpoint.set_default_client_config(client_config);
    endpoint
}

/// Stand up the "remote executor" QUIC server. Every accepted connection runs
/// the session-socket tunnel accept loop with a resolver that connects the
/// recorder's local UDS for known sessions and refuses unknown ones. Returns
/// the server address and endpoint (kept alive by the caller).
async fn spawn_remote_executor(
    server_config: ServerConfig,
    known_session: String,
    session_sock: PathBuf,
) -> (std::net::SocketAddr, Endpoint) {
    let endpoint = Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap())
        .expect("bind executor QUIC server");
    let addr = endpoint.local_addr().expect("executor addr");
    let accept_endpoint = endpoint.clone();
    tokio::spawn(async move {
        while let Some(connecting) = accept_endpoint.accept().await {
            let known_session = known_session.clone();
            let session_sock = session_sock.clone();
            tokio::spawn(async move {
                let Ok(conn) = connecting.await else {
                    return;
                };
                let connector = unix_session_socket_connector(move |session_id, _execution_id| {
                    if session_id == known_session {
                        Ok(session_sock.clone())
                    } else {
                        Err(format!("no executor route for session={session_id}"))
                    }
                });
                serve_session_socket_tunnels(conn, connector).await;
            });
        }
    });
    (addr, endpoint)
}

// =============================================================================
// Daemon control-socket helpers
// =============================================================================

/// Spawn a daemon control-socket listener whose `OpenSessionSocketTunnel`
/// resolver is the remote-capable [`SessionTunnelResolver`].
async fn spawn_daemon(socket_path: PathBuf, resolver: SessionTunnelResolver) {
    let listener = UnixListener::bind(&socket_path).expect("bind daemon control socket");
    let tm = Arc::new(NoopTaskManager);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tm = tm.clone();
            let resolver = resolver.clone();
            tokio::spawn(async move {
                let _ = serve_control_socket_with_tunnel_resolver(tm, stream, Some(resolver)).await;
            });
        }
    });
}

/// Build the daemon's remote tunnel resolver: it opens a session-socket tunnel
/// over the (already-connected) QUIC connection to the remote executor. This is
/// the production shape — the daemon rides an enrolled executor's long-lived
/// QUIC connection to reach its session sockets.
fn remote_resolver(conn: quinn::Connection) -> SessionTunnelResolver {
    Arc::new(move |session_id: &str, execution_id: &str| {
        let conn = conn.clone();
        let session_id = session_id.to_string();
        let execution_id = execution_id.to_string();
        Box::pin(async move {
            match open_session_socket_tunnel(&conn, &session_id, &execution_id).await {
                Ok(stream) => Ok(TunnelEndpoint::Remote(Box::new(stream))),
                Err(err) => Err(format!("open remote session-socket tunnel: {err}")),
            }
        })
    })
}

// =============================================================================
// Recorder helpers (mirror show_execution_remote_via_daemon.rs)
// =============================================================================

/// `PassthroughRecorder` is `!Send` (its `RecordingSession` carries
/// `Rc<RefCell<_>>`), so drive it on a dedicated OS thread with a
/// current-thread runtime.
fn spawn_recorder_thread(
    socket_path: PathBuf,
    command: String,
    args: Vec<String>,
    grace_period_ms: u64,
) {
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder thread runtime");
        rt.block_on(async move {
            let config = PassthroughRecorderConfig {
                command,
                args,
                env_vars: Vec::new(),
                session_socket_path: Some(socket_path.clone()),
                pty_cols: 120,
                pty_rows: 40,
                out_file: None,
                brotli_q: 0,
                session_socket_grace_period_ms: grace_period_ms,
                ..Default::default()
            };
            let mut rec = PassthroughRecorder::start(config).await.expect("recorder start");
            let _ = rec.run().await;
        });
    });
}

async fn wait_for_socket(path: &Path, deadline: Duration) {
    let stop_at = std::time::Instant::now() + deadline;
    while !path.exists() {
        if std::time::Instant::now() >= stop_at {
            panic!(
                "session socket {} did not appear in {deadline:?}",
                path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// =============================================================================
// Minimal TaskManager
// =============================================================================

struct NoopTaskManager;

#[async_trait::async_trait]
impl ah_core::task_manager::TaskManager for NoopTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}
    fn description(&self) -> &str {
        "noop (test)"
    }
    async fn launch_task(
        &self,
        _params: ah_core::task_manager::TaskLaunchParams,
    ) -> ah_core::task_manager::TaskLaunchResult {
        ah_core::task_manager::TaskLaunchResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[ah_domain_types::AgentChoice],
    ) -> ah_core::task_manager::SaveDraftResult {
        ah_core::task_manager::SaveDraftResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn stop_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn clear_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "noop".to_string(),
        }
    }
    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
        (Vec::new(), Vec::new())
    }
    fn task_events_receiver(
        &self,
        _task_id: &str,
    ) -> tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        std::mem::forget(tx);
        rx
    }
    fn launch_commands(
        &self,
        _params: &ah_core::task_manager::TaskLaunchParams,
    ) -> Vec<ah_core::task_manager::TaskLaunchCommand> {
        Vec::new()
    }
}

// =============================================================================
// Tests
// =============================================================================

/// End-to-end cross-machine tunnel: a follower attaches through the daemon,
/// the daemon opens a QUIC tunnel to the remote executor, and bytes bridge both
/// ways — Keystrokes reach the remote `cat`, its PtyData echo reaches the
/// follower.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_machine_tunnel_round_trips_cat_over_quic() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();

    let tmp = tempfile::tempdir().expect("tmpdir");
    let session_sock = tmp.path().join("session.sock");
    let daemon_sock = tmp.path().join("daemon.sock");

    // 1. Remote recorder running `cat` on its local session socket.
    spawn_recorder_thread(session_sock.clone(), "cat".to_string(), Vec::new(), 0);
    wait_for_socket(&session_sock, Duration::from_secs(5)).await;

    // 2. Remote executor QUIC server bridging tunnels to that session socket.
    let (server_config, server_cert) = gen_server_config();
    let (executor_addr, _executor_endpoint) = spawn_remote_executor(
        server_config,
        "sess-remote".to_string(),
        session_sock.clone(),
    )
    .await;

    // 3. Server/daemon side: one QUIC connection to the executor (stand-in for
    //    the enrolled executor's long-lived connection).
    let endpoint = client_endpoint(server_cert);
    let conn = endpoint
        .connect(executor_addr, "ap.test")
        .expect("initiate QUIC connect")
        .await
        .expect("complete QUIC handshake");

    // 4. Daemon control socket whose tunnel resolver rides that connection.
    spawn_daemon(daemon_sock.clone(), remote_resolver(conn)).await;

    // 5. Follower opens the tunnel through the daemon and speaks the ordinary
    //    passthrough protocol.
    let mut stream = open_session_socket_tunnel_via_daemon(&daemon_sock, "sess-remote", "exec-1")
        .await
        .expect("open cross-machine tunnel via daemon");

    // Keystrokes → remote `cat` stdin.
    FollowerToServer::Keystrokes(b"hello-cross-machine\n".to_vec())
        .write_to(&mut stream)
        .await
        .expect("write keystrokes over tunnel");
    stream.flush().await.expect("flush keystrokes");

    // PtyData echo ← remote `cat` stdout, over the QUIC tunnel, to the follower.
    let mut echoed = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match timeout(
            Duration::from_millis(500),
            ServerToFollower::read_from(&mut stream),
        )
        .await
        {
            Ok(Ok(ServerToFollower::PtyData(bytes))) => {
                echoed.push_str(&String::from_utf8_lossy(&bytes));
                if echoed.contains("hello-cross-machine") {
                    break;
                }
            }
            Ok(Ok(ServerToFollower::ExitCode(_))) => break,
            Ok(Ok(_)) => continue, // BacklogFloor / Resize / etc.
            Ok(Err(_)) => break,   // stream closed
            Err(_) => continue,    // read timeout; keep waiting
        }
    }

    assert!(
        echoed.contains("hello-cross-machine"),
        "expected the remote `cat` echo to bridge back over the QUIC tunnel; got {echoed:?}"
    );

    // Close stdin so `cat` exits and the tunnel tears down cleanly.
    let _ = FollowerToServer::Keystrokes(b"\x04".to_vec()).write_to(&mut stream).await;
    let _ = stream.flush().await;
}

/// A session with no remote executor route must surface a genuine error (not a
/// hang and not the old blanket "remote tunnel not yet implemented" stub). Here
/// the executor is reachable, but it has no route for the requested session, so
/// it refuses the tunnel and the daemon relays `ok=false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_machine_tunnel_unknown_session_returns_error() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let session_sock = tmp.path().join("session.sock");
    let daemon_sock = tmp.path().join("daemon.sock");

    // Remote executor knows only "sess-known"; it never actually needs the
    // socket for this test since the resolver refuses the unknown session
    // before connecting.
    let (server_config, server_cert) = gen_server_config();
    let (executor_addr, _executor_endpoint) =
        spawn_remote_executor(server_config, "sess-known".to_string(), session_sock).await;

    let endpoint = client_endpoint(server_cert);
    let conn = endpoint
        .connect(executor_addr, "ap.test")
        .expect("initiate QUIC connect")
        .await
        .expect("complete QUIC handshake");

    spawn_daemon(daemon_sock.clone(), remote_resolver(conn)).await;

    let err =
        match open_session_socket_tunnel_via_daemon(&daemon_sock, "sess-missing", "exec-x").await {
            Ok(_) => panic!("expected no-route error for an unknown remote session"),
            Err(err) => err,
        };
    assert!(
        err.contains("no executor route for session=sess-missing"),
        "unexpected error (should be the genuine no-route refusal, not a stub): {err}"
    );
}
