// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Component 3: the executor gateway on the SEPARATE L4 (UDP, QUIC /
//! TCP-fallback) exec ingress.
//!
//! This stands up the REAL fenced executor serving path
//! ([`serve_connection_fenced`] — exactly what the production enrollment pool
//! spawns for each accepted fleet connection) on a QUIC endpoint. QUIC is the
//! production fleet exec transport: it runs over UDP (L4) with TLS, distinct
//! from the HTTP/TCP REST/Worker route (see `ah_cli::agent::access_point`'s
//! fleet QUIC service, which binds `quinn::Endpoint::server` for executor
//! connections). An executor connects over that L4 channel, its connection is
//! registered in the production
//! [`ah_rest_server::executor_presence::ExecutorPresenceRegistry`], and the REAL
//! command-dispatch worker ([`command_dispatch_worker::drain_once`]) delivers a
//! session command to the executor OVER that connection.
//!
//! Two properties are asserted, mirroring the durable-HA verification
//! "executors connect over exec ingress via L4 UDP/TCP-fallback; HTTP Worker
//! route does not carry executor QUIC traffic":
//!
//!   1. the executor reaches the gateway over the L4 (QUIC/UDP) ingress and the
//!      command is delivered + completed exactly once over that connection; and
//!   2. a gateway that holds NO L4 connection to the executor (the "HTTP route"
//!      stand-in — a node with no QUIC ingress to this executor) delivers
//!      NOTHING, proving exec traffic rides the dedicated L4 ingress and not the
//!      HTTP path.
//!
//! The command queue + executor-gateway ownership + epoch fence are the REAL
//! durable-HA stores (`ah_local_db`) against the shared Postgres reached through
//! the balancer — the same stores M5/M8 drive.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ah_cli::agent::command_dispatch_worker;
use ah_cli::server::pull_rpc_dispatcher::{
    ExecuteAgentRequest, ExecutorEpochFence, LocalServices, serve_connection_fenced,
};
use ah_executor_control_proto::{
    AgentExitPayload, BranchFilePayload, BranchFileWrittenPayload, PullRpcError, SessionDiffPayload,
};
use ah_local_db::{
    CommandState, CommandStore, Database, EnqueueCommand, ExecutorGatewayStore, ServerNodeStore,
    shard_id_for,
};
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use async_trait::async_trait;
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::say;

const CELL: &str = "default";

/// A `LocalServices` that counts how many times the agent actually executed, so
/// the harness can prove the command ran exactly once over the L4 connection.
/// `execute_agent` is the real side effect the dispatcher invokes; the rest of
/// the trait is filled with the minimal not-implemented stubs the production
/// trait already provides defaults for (only the two required methods plus
/// `execute_agent` are overridden).
struct CountingServices {
    exec_calls: Arc<AtomicU32>,
}

impl CountingServices {
    fn new() -> Self {
        Self {
            exec_calls: Arc::new(AtomicU32::new(0)),
        }
    }
}

#[async_trait]
impl LocalServices for CountingServices {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        Ok(SessionDiffPayload {
            session_id: session_id.to_string(),
            from_snapshot_id: "a".to_string(),
            to_snapshot_id: "b".to_string(),
            diff: String::new(),
            stat: String::new(),
            files_changed: 0,
            lines_added: 0,
            lines_removed: 0,
            files: Vec::new(),
        })
    }

    async fn read_branch_file(
        &self,
        _branch_id: &str,
        _path: &str,
    ) -> Result<BranchFilePayload, PullRpcError> {
        Err(PullRpcError::not_implemented(
            "not used in exec-ingress check",
        ))
    }

    async fn write_branch_file(
        &self,
        _branch_id: &str,
        _path: &str,
        _bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        Err(PullRpcError::not_implemented(
            "not used in exec-ingress check",
        ))
    }

    async fn execute_agent(
        &self,
        _request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        // The genuine side effect: the agent ran inside the executor over the L4
        // connection. Count it so the harness can prove exactly-once delivery.
        self.exec_calls.fetch_add(1, Ordering::SeqCst);
        Ok(AgentExitPayload {
            exit_code: 0,
            stdout: "ran-over-l4-exec-ingress".to_string(),
            stderr: String::new(),
            output_files: Vec::new(),
        })
    }
}

fn install_crypto_provider() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Build a QUIC SERVER endpoint (the L4/UDP exec ingress the gateway listens on)
/// with a self-signed leaf, returning the endpoint + its cert so the executor
/// client can pin it. This is the same `quinn`/`rustls` server setup the
/// production fleet QUIC service uses.
fn quic_server_endpoint() -> (Endpoint, CertificateDer<'static>) {
    install_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["test.fleet".into()]).expect("self-signed cert");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key_der = key_pair.serialize_der();
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], priv_key)
        .expect("server tls config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let server_config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server config"),
    ));
    // Bind UDP on loopback — the L4 (UDP) exec ingress. The OS assigns the port.
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    (
        Endpoint::server(server_config, addr).expect("bind QUIC (UDP L4) server"),
        cert_der,
    )
}

/// Build a QUIC CLIENT endpoint (the executor's side of the L4 channel) pinned
/// to the gateway's self-signed cert.
fn quic_client_endpoint(server_cert: CertificateDer<'static>) -> Endpoint {
    install_crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.add(server_cert).expect("add server cert");
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let client_config = ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("quic client config"),
    ));
    let mut endpoint =
        Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("bind QUIC (UDP L4) client");
    endpoint.set_default_client_config(client_config);
    endpoint
}

/// Component 3: serve the executor gateway over the L4 (QUIC/UDP) exec ingress
/// and prove a session command rides that ingress, not the HTTP route.
pub async fn serve_over_l4(url: &str) -> anyhow::Result<()> {
    // The cell suffix is STABLE across invocations (the harness passes a fixed
    // `AH_CELL_SUFFIX`): the executor + its gateway are the SAME identities
    // reconnecting, so a second run (e.g. after a Postgres failover) exercises
    // the owning gateway RE-CLAIMING its own still-live lease — the realistic
    // reconnect path.
    let suffix = std::env::var("AH_CELL_SUFFIX").unwrap_or_else(|_| "local".to_string());
    let executor_id = format!("exec-m0-{suffix}");
    let gateway_node = format!("gateway-m0-{suffix}");
    let other_node = format!("http-route-node-{suffix}");
    // The command + its org are UNIQUE PER INVOCATION (each run is its own
    // process) so repeated runs against the same shared Postgres each enqueue
    // and deliver a FRESH command over the L4 ingress rather than colliding on
    // the primary key of a command a previous run already completed.
    let run_nonce = std::process::id();
    let command_id = format!("cmd-m0-{suffix}-{run_nonce}");
    let org = format!("org-m0-{suffix}-{run_nonce}");

    let db = Database::open(url, &Default::default()).await?;
    let pool = db.pool().clone();

    // Register the two replica nodes: the gateway that will hold the L4
    // connection, and a SECOND node that models the HTTP route (it never holds a
    // QUIC connection to this executor).
    let nodes = ServerNodeStore::new(&pool);
    nodes
        .register(&gateway_node, "v1", &format!("http://{gateway_node}:8080"))
        .await?;
    nodes.register(&other_node, "v1", &format!("http://{other_node}:8080")).await?;

    // The gateway claims the executor's connection by executor_id (durable-HA
    // executor-gateway ownership — the M5 store).
    let gw = ExecutorGatewayStore::new(&pool);
    let gclaim = gw.claim(CELL, &executor_id, &org, &gateway_node, 300).await?;
    anyhow::ensure!(
        gclaim.claimed,
        "gateway {gateway_node} must claim the executor connection by executor_id"
    );

    // A session command is enqueued for the executor (mid-session state in the
    // durable command queue).
    let shard = shard_id_for(&org, "session", "0");
    let store = CommandStore::new(&pool);
    store
        .enqueue(&EnqueueCommand {
            command_id: command_id.clone(),
            executor_id: executor_id.clone(),
            cell_id: CELL.to_string(),
            shard_id: shard.clone(),
            org_id: org.clone(),
            shard_epoch: gclaim.epoch.max(1),
            verb: "execute_agent".to_string(),
            payload: Some(
                r#"{"agent":"claude","prompt":"run over the L4 exec ingress"}"#.to_string(),
            ),
            idempotent: true,
            priority: 0,
            expires_in_secs: Some(3600),
        })
        .await?;

    // --- Stand up the REAL fenced executor serving path on the L4 (QUIC/UDP)
    //     ingress and connect an executor over it. ----
    let services = Arc::new(CountingServices::new());
    let exec_calls = services.exec_calls.clone();
    let fence = ExecutorEpochFence::new(pool.clone());
    let (server_endpoint, server_cert) = quic_server_endpoint();
    let server_addr = server_endpoint.local_addr()?;
    let serve_services: Arc<dyn LocalServices> = services;
    let server_task = tokio::spawn(async move {
        let Some(connecting) = server_endpoint.accept().await else {
            return;
        };
        let conn = match connecting.await {
            Ok(c) => c,
            Err(_) => return,
        };
        // The production fenced serving loop — exactly what the enrollment pool
        // spawns per accepted fleet connection.
        serve_connection_fenced(conn, serve_services, fence).await;
    });

    // The executor dials the gateway over the L4 (QUIC/UDP) ingress.
    let client = quic_client_endpoint(server_cert);
    let conn = client
        .connect(server_addr, "test.fleet")
        .map_err(|e| anyhow::anyhow!("executor failed to start L4 connect: {e}"))?
        .await
        .map_err(|e| anyhow::anyhow!("executor failed to connect over the L4 exec ingress: {e}"))?;
    say(&format!(
        "exec-ingress: executor {executor_id} connected to the gateway over the L4 (QUIC/UDP) ingress at {server_addr}"
    ));

    // Register the L4 connection in the production presence registry so the
    // command-dispatch worker can dispatch over it.
    let presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
    presence.register(&executor_id, &executor_id, Instant::now()).await;
    presence.set_connection(&executor_id, conn.clone()).await;

    // --- PROOF (1): the HTTP-route node (no L4 connection to this executor)
    //     carries NO exec traffic. A presence registry for that node holds no
    //     connection to this executor, so its drain delivers nothing. ----
    let http_route_presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
    let delivered_over_http =
        command_dispatch_worker::drain_once(&pool, &http_route_presence, &other_node).await;
    anyhow::ensure!(
        delivered_over_http == 0,
        "the HTTP-route node (no L4 connection) must carry NO executor traffic, delivered {delivered_over_http}"
    );
    anyhow::ensure!(
        store.state_of(&command_id).await? == Some(CommandState::Queued),
        "the command must still be queued — it must NOT ride the HTTP route"
    );
    say(
        "exec-ingress: HTTP-route node delivered nothing (exec traffic does NOT ride the HTTP route)",
    );

    // --- PROOF (2): the gateway holding the L4 connection delivers the command
    //     over the QUIC/UDP ingress, exactly once. ----
    for _ in 0..20 {
        command_dispatch_worker::drain_once(&pool, &presence, &gateway_node).await;
        if store.state_of(&command_id).await? == Some(CommandState::Succeeded) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::ensure!(
        store.state_of(&command_id).await? == Some(CommandState::Succeeded),
        "the command must be delivered + completed over the L4 exec ingress (state {:?})",
        store.state_of(&command_id).await?
    );
    anyhow::ensure!(
        exec_calls.load(Ordering::SeqCst) == 1,
        "the command must execute EXACTLY ONCE over the L4 connection (got {})",
        exec_calls.load(Ordering::SeqCst)
    );
    say(
        "exec-ingress: command delivered + completed exactly once over the L4 (QUIC/UDP) exec ingress",
    );

    // Clean up the L4 connection + serving task.
    conn.close(0u32.into(), b"done");
    client.wait_idle().await;
    server_task.abort();
    Ok(())
}
