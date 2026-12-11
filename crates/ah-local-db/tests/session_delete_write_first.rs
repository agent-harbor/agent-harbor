// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `SessionStore::delete` on SQLite waits for a concurrent writer instead of
//! failing (`specs/State-Persistence.md`, "A transaction that will write must
//! write first"; issue "A session DELETE in the NI-OD6 tests intermittently
//! answers 500").
//!
//! The delete reads before it writes (the `EndSession` enqueue looks the
//! session's placement up, then the row is deleted). In a deferred SQLite
//! transaction those reads hold a read snapshot, so a writer that commits
//! meanwhile makes the promotion to a writer fail at once with
//! `SQLITE_BUSY` / `SQLITE_BUSY_SNAPSHOT`, which no busy timeout waits out;
//! `DELETE /api/v1/sessions/{id}` then answered `500` with the generic
//! detail. The interleaving is forced here, not waited for: another
//! connection holds the database's writer lock while the delete starts and
//! commits only after the delete has begun.
//!
//! Real migrated schema on a file-backed WAL database; no mocks.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, HostedExecutorAssignmentStore, NewHostedExecutorAssignment, PoolConfig,
    SessionRecord, SessionStore, TenantContext,
};
use test_log::TestLog;

fn session(id: &str) -> SessionRecord {
    SessionRecord {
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
        started_at: "2026-11-23T00:00:00Z".to_string(),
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

async fn open_file_backed(dir: &std::path::Path) -> Database {
    Database::open(
        &format!("sqlite:{}", dir.join("delete.db").display()),
        &PoolConfig {
            min_connections: 1,
            max_connections: 3,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open file-backed SQLite")
}

/// Run `delete_session(session_id)` while another connection holds the
/// writer lock, release the lock 150 ms after the delete has started, and
/// return what the delete answered.
async fn delete_beside_a_writer(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
) -> ah_local_db::Result<()> {
    let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .expect("take the SQLite writer lock");
    let store = SessionStore::new(db.pool(), tenant);
    let started = std::time::Instant::now();
    let delete = store.delete(session_id);
    let release_writer = async {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("release the writer lock");
    };
    let (deleted, ()) = tokio::join!(delete, release_writer);
    // A delete that answered before the writer committed did not wait, so the
    // interleaving this test forces did not happen.
    assert!(
        deleted.is_err() || started.elapsed() >= std::time::Duration::from_millis(150),
        "the delete answered at {:?}, before the writer lock was released",
        started.elapsed()
    );
    deleted
}

/// A session that was never placed: the delete's lookup of its placement
/// finds nothing, and the row's `DELETE` is still the transaction's first
/// write.
#[tokio::test]
async fn deleting_an_unplaced_session_waits_for_a_concurrent_sqlite_writer() {
    let mut log = TestLog::new("session_delete_write_first_unplaced");
    let temp = tempfile::tempdir().expect("create SQLite test directory");
    let db = open_file_backed(temp.path()).await;
    let tenant = TenantContext::default();
    SessionStore::new(db.pool(), &tenant)
        .insert(&session("od6-unplaced"))
        .await
        .expect("insert");

    let answer = delete_beside_a_writer(&db, &tenant, "od6-unplaced").await;
    log.record(format!(
        "delete of an unplaced session beside a writer -> {answer:?}"
    ));
    answer.unwrap_or_else(|error| {
        panic!("a write-first delete must wait for the active writer, got: {error}")
    });
    assert!(
        SessionStore::new(db.pool(), &tenant)
            .get("od6-unplaced")
            .await
            .unwrap()
            .is_none(),
        "the session is gone once the delete answered"
    );
}

/// A session placed on an executor: the delete also enqueues the placement's
/// `EndSession`, which is written between its reads.
#[tokio::test]
async fn deleting_a_placed_session_waits_for_a_concurrent_sqlite_writer() {
    let mut log = TestLog::new("session_delete_write_first_placed");
    let temp = tempfile::tempdir().expect("create SQLite test directory");
    let db = open_file_backed(temp.path()).await;
    let tenant = TenantContext::default();
    let org = tenant.org_id().as_str().to_string();
    SessionStore::new(db.pool(), &tenant)
        .insert(&session("od6-placed"))
        .await
        .expect("insert");
    HostedExecutorAssignmentStore::new(db.pool())
        .assign(NewHostedExecutorAssignment {
            session_id: "od6-placed",
            org_id: &org,
            team_id: None,
            executor_id: "exec-od6-placed",
            executor_session_id: "od6-placed-on-executor",
            command_id: "launch-od6-placed",
            request_payload: r#"{"method":"heartbeat","executor_id":"x"}"#,
        })
        .await
        .expect("assign");

    let answer = delete_beside_a_writer(&db, &tenant, "od6-placed").await;
    log.record(format!(
        "delete of a placed session beside a writer -> {answer:?}"
    ));
    answer.unwrap_or_else(|error| {
        panic!("a write-first delete must wait for the active writer, got: {error}")
    });
    assert!(
        SessionStore::new(db.pool(), &tenant).get("od6-placed").await.unwrap().is_none(),
        "the session is gone once the delete answered"
    );
}
