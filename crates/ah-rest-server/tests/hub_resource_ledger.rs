// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FHA-M4 row 6 on a real PostgreSQL hub: the REST server's resource-intent
//! writers (`POST /branches`, the session snapshot intents) record their
//! intents in the host's own ledger, the daemon's file, which the local
//! reconciler reads, and never in the hub's PostgreSQL database. A hub's
//! server given no host ledger refuses instead.
//! (`issues/2026-12-09-on-a-postgresql-hub-the-resource-intent-writers-use-the-local-file-and-the-reconciler-reads-postgresql.org`.)
//!
//! Needs `DATABASE_URL` (the ephemeral PostgreSQL the test recipes provide):
//! its absence fails the test rather than passing it.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use ah_local_db::{Database, ResourceIntentStore, TeamContext, TenantContext};
use ah_rest_api_contract::{CreateAgentHarborFsBranchRequest, CreateAgentHarborFsBranchTarget};
use ah_rest_server::{ServerConfig, dependencies::DefaultServerDependencies, state::AppState};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
};
use sqlx::{ConnectOptions, Connection};

/// A fresh database on the ephemeral PostgreSQL cluster: the hub's.
async fn fresh_hub() -> String {
    let admin = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; refusing a \
         vacuous pass",
    );
    let name = format!("hubledger_{}", uuid::Uuid::new_v4().simple());
    let options = sqlx::postgres::PgConnectOptions::from_str(&admin).expect("parse DATABASE_URL");
    let mut connection = options.connect().await.expect("connect");
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut connection)
        .await
        .expect("create the hub's database");
    connection.close().await.expect("close");
    options.database(&name).to_url_lossy().to_string()
}

/// The hub's REST state: single-owner PostgreSQL, with `ledger` as the host
/// resource ledger when given.
async fn hub_state(url: &str, dir: &Path, ledger: Option<&Path>) -> AppState {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    }
    .with_single_owner_postgres(url)
    .expect("single-owner PostgreSQL configuration");
    config.host_resource_ledger = ledger.map(Path::to_path_buf);
    let deps = DefaultServerDependencies::new_read_only_single_owner_postgres(config)
        .await
        .expect("the hub's server dependencies");
    let (mut state, _aborts) = deps.into_state_with_abort_handles();
    state.agentharborfs_snapshots = Arc::new(
        ah_rest_server::agentharborfs_snapshots::AgentHarborFsSnapshotService::new_with_storage_root(
            dir.join("agentharborfs"),
        )
        .expect("an AgentHarborFS store"),
    );
    state
}

/// How many intents the hub's PostgreSQL database holds.
async fn intents_in_postgres(url: &str) -> i64 {
    let mut connection = sqlx::postgres::PgConnectOptions::from_str(url)
        .expect("parse")
        .connect()
        .await
        .expect("connect");
    sqlx::query_scalar("SELECT count(*) FROM resource_intents")
        .fetch_one(&mut connection)
        .await
        .expect("count the hub's intents")
}

/// A sandboxed session's retained-snapshot plan, as the client makes it.
fn snapshot_plan(operation: &str) -> serde_json::Value {
    let branch_id = format!("retained-snapshot-{operation}");
    serde_json::json!({
        "branch_id": branch_id,
        "planned_name": ah_fs_snapshots::resource_provider::zfs_identity::plan_snapshot_name(
            "pool/ws", &branch_id,
        ),
        "idempotency_token": format!("zfs-retained-snapshot-{operation}"),
    })
}

fn session_principal() -> Option<axum::Extension<ah_rest_server::data_auth::DataPrincipal>> {
    Some(axum::Extension(
        ah_rest_server::data_auth::DataPrincipal::AgentSession {
            session_id: "ses-row6".to_string(),
            sources: Vec::new(),
        },
    ))
}

/// A snapshot of a small workspace in the server's AgentHarborFS store.
fn snapshot(state: &AppState, dir: &Path) -> String {
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).expect("a workspace");
    std::fs::write(workspace.join("README"), b"row 6").expect("a file");
    state
        .agentharborfs_snapshots
        .create_snapshot(
            ah_rest_server::agentharborfs_snapshots::CreateAgentHarborFsSnapshot {
                workspace_path: workspace.to_string_lossy().into_owned(),
                session_id: None,
                branch_id: None,
                name: None,
                org_id: Some(ah_local_db::DEFAULT_TENANT_ID.to_string()),
            },
        )
        .expect("a snapshot to branch from")
        .id
}

/// `POST /branches` from a real snapshot: its intent is committed before the
/// branch is allocated. The branch's id when created.
async fn create_branch(state: &AppState, dir: &Path) -> Option<String> {
    let from_snapshot = snapshot(state, dir);
    ah_rest_server::handlers::branches::create_branch(
        axum::Extension(TenantContext::default()),
        axum::Extension(TeamContext::default()),
        State(state.clone()),
        Query(CreateAgentHarborFsBranchTarget::default()),
        Json(CreateAgentHarborFsBranchRequest {
            from_snapshot,
            name: None,
            session_id: None,
        }),
    )
    .await
    .ok()
    .map(|(_, Json(branch))| branch.id)
}

/// `DELETE /branches/{id}`.
async fn delete_branch(state: &AppState, id: &str) -> bool {
    ah_rest_server::handlers::branches::delete_branch(
        axum::Extension(TenantContext::default()),
        State(state.clone()),
        axum::extract::Path(id.to_string()),
    )
    .await
    .is_ok()
}

/// A fixed test key: no test reaches the OS credential store.
fn daemon_key() -> ah_local_db::SymmetricKey {
    ah_local_db::SymmetricKey::from_bytes([0x6b; 32])
}

/// The host's `daemon.sqlite` as the daemon makes it before it builds its REST
/// server (`key_daemon_database` in the daemon's runtime, SDS3): created
/// encrypted under the daemon key, and the key installed for every later open
/// of the file in this process.
async fn encrypted_host_ledger(path: &Path, install: bool) -> Database {
    let (ledger, keying) =
        Database::open_daemon_database(path, &ah_local_db::PoolConfig::default(), daemon_key())
            .await
            .expect("the daemon's keyed open");
    assert!(
        matches!(keying, ah_local_db::DaemonDatabaseKeying::Keyed),
        "a new daemon.sqlite is created encrypted"
    );
    let header = std::fs::read(path).expect("read the host file");
    assert!(
        !header.starts_with(b"SQLite format 3"),
        "the host file is SQLCipher, not plaintext"
    );
    if install {
        ah_local_db::daemon_db_key::install_daemon_database_key(path, daemon_key());
    }
    ledger
}

/// Every writer path on a hub lands in the host's ledger, the reconciler's,
/// and PostgreSQL's `resource_intents` stays empty. The host file is
/// encrypted, as on a real hub.
#[tokio::test]
#[serial_test::serial(env)]
async fn on_a_postgres_hub_every_intent_writer_uses_the_host_ledger() {
    let url = fresh_hub().await;
    let dir = tempfile::tempdir().expect("state directory");
    let ledger_path = dir.path().join("daemon.sqlite");
    let ledger = encrypted_host_ledger(&ledger_path, true).await;
    let state = hub_state(&url, dir.path(), Some(&ledger_path)).await;

    // The session snapshot intent route.
    let committed = ah_rest_server::session_snapshot_intents::commit(
        State(state.clone()),
        session_principal(),
        Bytes::from(snapshot_plan("rowsixsession").to_string()),
    )
    .await
    .expect("the session's snapshot intent is committed");
    // POST /branches, then DELETE /branches/{id}: the delete finds the
    // branch's intent in the host's ledger and records it terminated there.
    let branch = create_branch(&state, dir.path()).await.expect("the branch is created");
    assert!(
        delete_branch(&state, &branch).await,
        "the branch is deleted"
    );
    // The snapshot service: it opens the daemon's file itself.
    // SAFETY: serial(env), and nextest runs each test in its own process.
    unsafe { std::env::set_var("AH_DAEMON_DB_PATH", &ledger_path) };
    let service = Database::open_daemon_default().await.expect("the service's ledger");
    let plan: ah_snapshot_service::session_intents::RetainedSnapshotIntentPlan =
        serde_json::from_value(snapshot_plan("rowsixservice")).expect("a plan");
    let service_store = ResourceIntentStore::new(service.pool());
    service_store
        .ensure_branch(&plan.branch_id)
        .await
        .expect("the service's branch");
    service_store
        .commit_intent(&plan.to_ledger_plan())
        .await
        .expect("the service's intent");

    // The reconciler's ledger is the host's file: every writer's intent is there.
    let host: i64 = sqlx::query_scalar("SELECT count(*) FROM resource_intents")
        .fetch_one(ledger.pool())
        .await
        .expect("count the host's intents");
    assert!(
        ResourceIntentStore::new(ledger.pool())
            .get_by_token("zfs-retained-snapshot-rowsixsession")
            .await
            .expect("read")
            .is_some(),
        "the session's intent ({committed:?}) is in the host's ledger"
    );
    assert!(
        host >= 3,
        "the session's, the branch's and the service's intents: {host}"
    );
    let terminated: i64 =
        sqlx::query_scalar("SELECT count(*) FROM resource_intents WHERE state = 'terminated'")
            .fetch_one(ledger.pool())
            .await
            .expect("count the host's terminated intents");
    assert_eq!(
        terminated, 1,
        "the branch delete terminated its intent in the host's ledger"
    );
    assert_eq!(
        intents_in_postgres(&url).await,
        0,
        "an intent reached the hub's PostgreSQL"
    );
}

/// A hub's server given no host ledger refuses every intent writer, and
/// PostgreSQL's `resource_intents` stays empty.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_hub_server_with_no_host_ledger_refuses_the_intent_writers() {
    let url = fresh_hub().await;
    let dir = tempfile::tempdir().expect("state directory");
    let state = hub_state(&url, dir.path(), None).await;
    assert!(state.resource_ledger.is_none());
    let refused = ah_rest_server::session_snapshot_intents::commit(
        State(state.clone()),
        session_principal(),
        Bytes::from(snapshot_plan("rowsixrefused").to_string()),
    )
    .await;
    assert!(refused.is_err(), "the session's snapshot intent is refused");
    assert!(
        create_branch(&state, dir.path()).await.is_none(),
        "the branch create is refused"
    );
    // A branch made directly in the store: its delete is refused too, and the
    // branch stays.
    let branch = state
        .agentharborfs_snapshots
        .create_branch(
            ah_rest_server::agentharborfs_snapshots::CreateAgentHarborFsBranch {
                from_snapshot: snapshot(&state, dir.path()),
                session_id: None,
                name: None,
                workspace_path: None,
                org_id: Some(ah_local_db::DEFAULT_TENANT_ID.to_string()),
            },
        )
        .expect("a branch in the store")
        .id;
    assert!(
        !delete_branch(&state, &branch).await,
        "the branch delete is refused"
    );
    assert!(
        state.agentharborfs_snapshots.get_branch(&branch).is_ok(),
        "the branch stays"
    );
    assert_eq!(
        intents_in_postgres(&url).await,
        0,
        "an intent reached the hub's PostgreSQL"
    );
}

/// A hosted (multi-tenant) server on PostgreSQL keeps its ledger in its own
/// PostgreSQL database (Task-Resource-Management.md, "Hosted ledger
/// ownership"): the selection follows the single-owner flag, not the URL, so
/// a hosted server never refuses and its writers record into PostgreSQL.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_hosted_postgres_servers_ledger_stays_its_postgres_database() {
    let url = fresh_hub().await;
    let state_db = Arc::new(
        Database::open_single_owner_postgres(&url, &ah_local_db::PoolConfig::default())
            .await
            .expect("the PostgreSQL state database"),
    );
    let hosted = ServerConfig {
        database_path: url.clone(),
        ..ServerConfig::default()
    };
    assert!(
        !hosted.single_owner_postgres,
        "a hosted server's configuration"
    );
    let ledger = ah_rest_server::resource_ledger::open(&hosted, &state_db)
        .await
        .expect("open the ledger")
        .expect("a hosted server has a ledger");
    assert!(
        Arc::ptr_eq(&ledger, &state_db),
        "a hosted server's ledger is its state database"
    );
    let plan: ah_snapshot_service::session_intents::RetainedSnapshotIntentPlan =
        serde_json::from_value(snapshot_plan("rowsixhosted")).expect("a plan");
    let store = ResourceIntentStore::new(ledger.pool());
    store.ensure_branch(&plan.branch_id).await.expect("the branch");
    store.commit_intent(&plan.to_ledger_plan()).await.expect("the intent");
    assert_eq!(
        intents_in_postgres(&url).await,
        1,
        "the hosted intent is in PostgreSQL"
    );
}

/// The REST server's ledger open depends on the key the daemon installs before
/// it builds the server: an encrypted host file with no key installed fails
/// the server's construction rather than being read or written unkeyed.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_encrypted_host_ledger_without_the_daemon_key_fails_the_server() {
    let url = fresh_hub().await;
    let dir = tempfile::tempdir().expect("state directory");
    let ledger_path = dir.path().join("daemon.sqlite");
    drop(encrypted_host_ledger(&ledger_path, false).await);
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        recordings_dir: Some(dir.path().join("recordings")),
        ..ServerConfig::default()
    }
    .with_single_owner_postgres(&url)
    .expect("single-owner PostgreSQL configuration");
    config.host_resource_ledger = Some(ledger_path.clone());
    let built = DefaultServerDependencies::new_read_only_single_owner_postgres(config).await;
    assert!(
        built.is_err(),
        "an encrypted host ledger is never opened without its key"
    );
}
