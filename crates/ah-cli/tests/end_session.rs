// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-1, owner decision D8 (`specs/Executor-Enrollment.md` §3.1.1):
//! the server tells an executor that a session ended (`EndSession`).
//!
//! - A placed session ends when it is deleted (or the reaper ends it past its
//!   deadline), never when its agent run completes, fails or is cancelled:
//!   its post-run surfaces are still served from its executor.
//! - Its end is enqueued once, durably, while its executor is away, and
//!   delivered exactly once when it connects, through the real
//!   command-dispatch worker and the real fenced serving path over loopback
//!   QUIC; a reconnect does not deliver it again. An executor built before
//!   `EndSession` (an inventory without `sessions.end`) is never sent one; an
//!   executor whose inventory is empty (a disconnect racing its Hello) is.
//! - A guest-mode host tears the session's guest down on it, and a guest past
//!   its deadline is torn down without one.
//! - A host-mode executor releases the session's retained result and keeps its
//!   workspace exactly as before.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::agent::command_dispatch_worker;
#[cfg(unix)]
use ah_cli::server::agent_result_retention::{
    AgentResultRetention, RetainingLocalServices, RetentionPolicy,
};
#[cfg(unix)]
use ah_cli::server::pull_rpc_dispatcher::dispatch;
use ah_cli::server::pull_rpc_dispatcher::{LocalServices, serve_connection_fenced};
use ah_executor_control_proto::{
    BranchFilePayload, BranchFileWrittenPayload, PullRpcError, SessionDiffPayload,
};
#[cfg(unix)]
use ah_executor_control_proto::{PullRpcRequest, PullRpcResponse};
use ah_local_db::{
    AnyPool, CommandState, CommandStore, Database, ExecutorFeaturesStore,
    HostedExecutorAssignmentStore, NewHostedExecutorAssignment, SessionStore, TenantContext,
    end_session_command_id,
};
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use async_trait::async_trait;
use failure_log::FailureLog;
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// An executor that counts the `EndSession`s it receives, per session.
#[derive(Default)]
struct Ends {
    ended: Mutex<Vec<String>>,
}

#[async_trait]
impl LocalServices for Ends {
    async fn get_session_diff(&self, _: &str) -> Result<SessionDiffPayload, PullRpcError> {
        Err(PullRpcError::not_implemented("stub"))
    }
    async fn read_branch_file(&self, _: &str, _: &str) -> Result<BranchFilePayload, PullRpcError> {
        Err(PullRpcError::not_implemented("stub"))
    }
    async fn write_branch_file(
        &self,
        _: &str,
        _: &str,
        _: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        Err(PullRpcError::not_implemented("stub"))
    }
    async fn end_session(&self, session_id: &str) -> Result<(), PullRpcError> {
        self.ended.lock().unwrap().push(session_id.to_string());
        Ok(())
    }
}

fn session(id: &str) -> ah_local_db::SessionRecord {
    ah_local_db::SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "running".to_string(),
        log_path: None,
        workspace_path: None,
        started_at: "2026-11-05T00:00:00Z".to_string(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

async fn place(pool: &AnyPool, tenant: &TenantContext, session_id: &str, executor: &str) {
    SessionStore::new(pool, tenant)
        .insert(&session(session_id))
        .await
        .expect("session");
    HostedExecutorAssignmentStore::new(pool)
        .assign(NewHostedExecutorAssignment {
            session_id,
            org_id: tenant.org_id().as_ref(),
            team_id: None,
            executor_id: executor,
            executor_session_id: session_id,
            command_id: &format!("launch-{session_id}"),
            request_payload: r#"{"method":"heartbeat","executor_id":"x"}"#,
        })
        .await
        .expect("assign");
    HostedExecutorAssignmentStore::new(pool)
        .set_status(session_id, "running")
        .await
        .expect("running");
}

async fn advertise(pool: &AnyPool, executor: &str, org: &str, end_session: bool) {
    let mut features = vec![ah_cli::server::in_vm_local_services::prompt_snapshot_feature()];
    if end_session {
        features.push(ah_cli::server::enrollment_pool::session_end_feature());
    }
    ExecutorFeaturesStore::new(pool)
        .replace_features_for_org(executor, org, &features)
        .await
        .expect("advertise");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_emits_end_session_once_durably_across_a_reconnect() {
    let mut log = FailureLog::new("end-session", "emitted-once-across-reconnect");
    let db = Database::open_in_memory().await.expect("db");
    let pool = db.pool().clone();
    let tenant = TenantContext::default();
    let org = tenant.org_id().as_ref().to_string();
    let executor = "exec-ends";
    let old_executor = "exec-predates-end-session";

    // Runs that end (completed, failed, withdrawn) do not end their sessions;
    // a deleted session and one the reaper ended past its deadline do. Each
    // while the executor is away.
    let run_ended = ["s-completed", "s-failed", "s-withdrawn"];
    let ended = ["s-deleted", "s-reaped"];
    for session_id in run_ended.iter().chain(ended.iter()) {
        place(&pool, &tenant, session_id, executor).await;
    }
    let assignments = HostedExecutorAssignmentStore::new(&pool);
    assignments.set_status("s-completed", "succeeded").await.unwrap();
    assignments.set_status("s-failed", "failed").await.unwrap();
    assignments.set_status("s-withdrawn", "cancelled").await.unwrap();
    // The request path deletes the row; the end goes with the delete.
    SessionStore::new(&pool, &tenant).delete("s-deleted").await.unwrap();
    assert!(assignments.end_session("s-reaped").await.unwrap());
    // Ending again changes nothing.
    assert!(assignments.end_session("s-reaped").await.unwrap());
    SessionStore::new(&pool, &tenant).delete("s-deleted").await.unwrap();

    // Nobody connected: nothing is delivered, nothing is lost.
    let empty = ExecutorPresenceRegistry::new(PresenceConfig::production());
    assert_eq!(
        command_dispatch_worker::drain_once(&pool, &empty, "gateway-a").await,
        0
    );
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT command_id, state FROM commands ORDER BY command_id")
            .fetch_all(&pool)
            .await
            .expect("commands");
    log.note(&format!("commands while the executor is away: {rows:?}"));
    for session_id in ended {
        assert_eq!(
            CommandStore::new(&pool)
                .state_of(&end_session_command_id(session_id))
                .await
                .unwrap(),
            Some(CommandState::Queued),
            "{session_id}'s end waits for its executor; log: {}",
            log.path().display()
        );
    }
    for session_id in run_ended {
        assert_eq!(
            CommandStore::new(&pool)
                .state_of(&end_session_command_id(session_id))
                .await
                .unwrap(),
            None,
            "{session_id}: a run that ended has not ended its session; log: {}",
            log.path().display()
        );
    }

    // The executor connects (to another gateway than the one that tried).
    advertise(&pool, executor, &org, true).await;
    let ends = Arc::new(Ends::default());
    let (presence, _server, _client, _conn) =
        stand_up_executor(&pool, executor, ends.clone()).await;
    for _ in 0..40 {
        command_dispatch_worker::drain_once(&pool, &presence, "gateway-b").await;
        if ends.ended.lock().unwrap().len() >= ended.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut received = ends.ended.lock().unwrap().clone();
    received.sort();
    log.note(&format!("first connection received: {received:?}"));
    let mut expected: Vec<String> = ended.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        received,
        expected,
        "each end exactly once; log: {}",
        log.path().display()
    );
    for session_id in ended {
        assert_eq!(
            CommandStore::new(&pool)
                .state_of(&end_session_command_id(session_id))
                .await
                .unwrap(),
            Some(CommandState::Succeeded)
        );
    }

    // It reconnects: nothing is delivered again.
    let again = Arc::new(Ends::default());
    let (presence, _server2, _client2, _conn2) =
        stand_up_executor(&pool, executor, again.clone()).await;
    for _ in 0..5 {
        command_dispatch_worker::drain_once(&pool, &presence, "gateway-c").await;
    }
    assert!(
        again.ended.lock().unwrap().is_empty(),
        "log: {}",
        log.path().display()
    );

    // An executor built before EndSession is never sent one.
    place(&pool, &tenant, "s-old", old_executor).await;
    SessionStore::new(&pool, &tenant).delete("s-old").await.unwrap();
    advertise(&pool, old_executor, &org, false).await;
    let old = Arc::new(Ends::default());
    let (presence, _server3, _client3, _conn3) =
        stand_up_executor(&pool, old_executor, old.clone()).await;
    for _ in 0..5 {
        command_dispatch_worker::drain_once(&pool, &presence, "gateway-d").await;
    }
    assert!(old.ended.lock().unwrap().is_empty());
    assert_eq!(
        CommandStore::new(&pool)
            .state_of(&end_session_command_id("s-old"))
            .await
            .unwrap(),
        Some(CommandState::Succeeded),
        "completed without delivery, never dead-lettered"
    );

    // An executor whose inventory is empty (an older connection's disconnect
    // cleared the rows its Hello wrote) is sent its EndSession: skipping it
    // would leave a guest-mode host's guest running until its deadline.
    let raced_executor = "exec-inventory-raced";
    place(&pool, &tenant, "s-raced", raced_executor).await;
    SessionStore::new(&pool, &tenant).delete("s-raced").await.unwrap();
    let raced = Arc::new(Ends::default());
    let (presence, _server4, _client4, _conn4) =
        stand_up_executor(&pool, raced_executor, raced.clone()).await;
    for _ in 0..40 {
        command_dispatch_worker::drain_once(&pool, &presence, "gateway-e").await;
        if !raced.ended.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        *raced.ended.lock().unwrap(),
        vec!["s-raced".to_string()],
        "log: {}",
        log.path().display()
    );
    drop(db);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_mode_end_session_keeps_the_workspace() {
    let mut log = FailureLog::new("end-session", "host-mode-keeps-workspace");
    // The run gets a scratch workspace below the data directory: keep it off
    // the developer's own home.
    let home = tempfile::tempdir().expect("home");
    std::env::set_var("XDG_DATA_HOME", home.path().join("data"));
    std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
    std::env::set_var("HOME", home.path());
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("work.txt"), "the user's work\n").unwrap();
    std::fs::create_dir_all(workspace.path().join(".ah")).unwrap();
    std::fs::write(workspace.path().join(".ah/state.md"), "task state\n").unwrap();
    let snapshot = |dir: &std::path::Path| {
        let mut entries: Vec<(String, Vec<u8>)> = walkdir(dir);
        entries.sort();
        entries
    };
    let before = snapshot(workspace.path());

    // A host-mode executor with a finished, retained run for the session.
    let retention = Arc::new(AgentResultRetention::new(RetentionPolicy::default()));
    let services = RetainingLocalServices::new(
        Arc::new(ah_cli::server::in_vm_local_services::InVmLocalServices::new()),
        retention.clone(),
    );
    let script = workspace.path().join("agent.sh");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    let ran = dispatch(
        &services,
        PullRpcRequest::ExecuteAgent {
            session_id: Some("host-mode-session".to_string()),
            agent: "sh".to_string(),
            prompt: Some(script.display().to_string()),
            cwd: None,
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        },
    )
    .await;
    log.note(&format!("run: {ran:?}"));
    assert_eq!(retention.tracked().await, 1, "the run's result is retained");
    let before = {
        let mut before = before;
        before.push(("agent.sh".to_string(), b"#!/bin/sh\nexit 0\n".to_vec()));
        before.sort();
        before
    };

    let ended = dispatch(
        &services,
        PullRpcRequest::EndSession {
            session_id: "host-mode-session".to_string(),
        },
    )
    .await;
    assert_eq!(ended, PullRpcResponse::Ack, "log: {}", log.path().display());
    assert_eq!(
        retention.tracked().await,
        0,
        "the session's retained result is released"
    );
    assert_eq!(
        snapshot(workspace.path()),
        before,
        "the workspace is kept as it was"
    );
    // Ending a session this executor holds nothing for is no error.
    assert_eq!(
        dispatch(
            &services,
            PullRpcRequest::EndSession {
                session_id: "unknown".to_string()
            }
        )
        .await,
        PullRpcResponse::Ack
    );
}

#[cfg(unix)]
fn walkdir(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            for (name, bytes) in walkdir(&path) {
                out.push((
                    format!("{}/{name}", entry.file_name().to_string_lossy()),
                    bytes,
                ));
            }
        } else {
            out.push((
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(&path).unwrap(),
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Loopback QUIC harness for the real fenced serving path (as in
// `durable_execution_m5.rs`).
// ---------------------------------------------------------------------------

async fn stand_up_executor(
    pool: &AnyPool,
    executor_id: &str,
    services: Arc<dyn LocalServices>,
) -> (
    Arc<ExecutorPresenceRegistry>,
    tokio::task::JoinHandle<()>,
    Endpoint,
    quinn::Connection,
) {
    let fence = ah_cli::server::pull_rpc_dispatcher::ExecutorEpochFence::new(pool.clone());
    let (server_endpoint, server_cert) = quic_server_endpoint();
    let server_addr = server_endpoint.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let Some(connecting) = server_endpoint.accept().await else {
            return;
        };
        let Ok(conn) = connecting.await else {
            return;
        };
        serve_connection_fenced(conn, services, fence).await;
    });
    let client = quic_client_endpoint(server_cert);
    let conn = client
        .connect(server_addr, "test.fleet")
        .unwrap()
        .await
        .expect("client connects to executor");
    let presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
    presence.register(executor_id, executor_id, Instant::now()).await;
    presence.set_connection(executor_id, conn.clone()).await;
    (presence, server_task, client, conn)
}

fn install_crypto_provider() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn quic_server_endpoint() -> (Endpoint, CertificateDer<'static>) {
    install_crypto_provider();
    let rcgen::CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["test.fleet".into()]).expect("self-signed cert");
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], priv_key)
        .expect("server tls config");
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];
    let server_config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto).expect("quic server config"),
    ));
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    (
        Endpoint::server(server_config, addr).expect("bind QUIC server"),
        cert_der,
    )
}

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
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("bind QUIC client");
    endpoint.set_default_client_config(client_config);
    endpoint
}
