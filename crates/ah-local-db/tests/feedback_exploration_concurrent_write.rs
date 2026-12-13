// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `FeedbackRequestStore::set_exploration` waits for another writer instead of
//! failing with "database is locked".
//!
//! The record is written after a read in the same transaction (the write is
//! conditional on the stored exploration). On SQLite in WAL mode a transaction
//! that has read and then writes cannot wait for the write lock: if another
//! connection commits while it waits, its snapshot is stale and SQLite answers
//! `SQLITE_BUSY_SNAPSHOT` at once, whatever the busy timeout
//! (<https://www.sqlite.org/rescode.html#busy_snapshot>,
//! <https://www.sqlite.org/lang_transaction.html>). The REST server hit it when
//! a feedback answer was being delivered to its session while the exploration
//! was recorded (`PUT /tasks/{id}/feedback/{fid}/exploration` answered `500`).
//!
//! # Mocks
//!
//! One, on PostgreSQL only: the store's tenant transactions are given a
//! context that signs nothing (`UnsignedTenantContext`), as in
//! `feedback_request_order.rs`. The signed organization context belongs to the
//! hosted floor, which this migrated-only schema does not have; the test
//! connects as the ephemeral cluster's superuser, so row-level security is not
//! in play. Everything else runs against the real migrated schema. The race is
//! reproduced on a SQLite file only, because the failure is SQLite's; on
//! PostgreSQL the test checks that the write lock's statement is valid and the
//! conditional write still refuses a stale record. PostgreSQL is mandatory
//! (`DATABASE_URL`, from `scripts/with-ephemeral-postgres.sh`).

#[path = "support/test_log.rs"]
mod test_log;

use std::time::Duration;

use ah_local_db::{
    CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestId,
    FeedbackRequestStore, FeedbackType, PoolConfig, PostgresConfig, SslMode, TaskId, TaskStore,
    TenantContext, TenantId,
};
use test_log::TestLog;

/// Another connection holds the write lock and commits 300 ms later, while
/// `set_exploration` runs. The exploration is recorded once the other writer
/// is done.
///
/// Fails if the store reads before it takes the write lock: its update then
/// waits on a snapshot the other commit makes stale, and the store returns
/// "database is locked" instead of the record.
#[tokio::test]
async fn sqlite_exploration_waits_for_a_concurrent_writer() {
    let mut log = TestLog::new("feedback-exploration-concurrent-write");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("local.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    let tenant = TenantContext::default();
    let task_id = "task-exploration".to_string();
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "pick an audience".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the task");
    let store = FeedbackRequestStore::for_database(&db, &tenant);
    let request = store
        .create(&CreateFeedbackRequestParams {
            task_id: task_id.clone(),
            feedback_type: FeedbackType::Options,
            question: "Who is it for?".to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: Some("session-exploration".to_string()),
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: None,
            questions: None,
        })
        .await
        .expect("create the request");

    // The other writer: a write transaction on its own connection, committed
    // after the store has started.
    let mut other = db.pool().acquire().await.expect("a second connection");
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *other).await.expect("begin");
    sqlx::query("UPDATE tasks SET prompt = prompt WHERE id = ?")
        .bind(&task_id)
        .execute(&mut *other)
        .await
        .expect("the other write");
    let committer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        sqlx::query("COMMIT").execute(&mut *other).await.expect("commit");
    });

    let exploration = serde_json::json!({ "answers": [{ "optionId": "solo", "status": "kept" }] });
    let recorded = store.set_exploration(request.id, None, &exploration).await;
    log.record(format!("set_exploration: {recorded:?}"));
    committer.await.expect("the other writer commits");

    let record = recorded
        .expect("the exploration is recorded, not refused as locked")
        .expect("no other explorer changed it");
    assert_eq!(record.exploration.as_ref(), Some(&exploration));
}

/// A tenant-transaction context that signs nothing (see the module's "Mocks").
#[derive(Debug)]
struct UnsignedTenantContext;

#[async_trait::async_trait]
impl ah_local_db::connection::TenantTransactionContext for UnsignedTenantContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

/// Create a task and one options request in `db` for `tenant`.
async fn one_request(db: &Database, tenant: &TenantContext, suffix: &str) -> FeedbackRequestId {
    let task_id = format!("task-{suffix}");
    TaskStore::new(db.pool(), tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "pick an audience".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the task");
    FeedbackRequestStore::for_database(db, tenant)
        .create(&CreateFeedbackRequestParams {
            task_id,
            feedback_type: FeedbackType::Options,
            question: "Who is it for?".to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: Some(format!("session-{suffix}")),
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: None,
            questions: None,
        })
        .await
        .expect("create the request")
        .id
}

/// On PostgreSQL the exploration is recorded with the write lock taken first,
/// and the write stays conditional: a caller whose `expected` is stale writes
/// nothing and gets `None`, and the stored record is the first one.
///
/// Fails if the lock statement is not valid PostgreSQL (the store errors), or
/// if taking the lock dropped the condition.
#[tokio::test]
async fn postgres_exploration_takes_the_lock_and_stays_conditional() {
    let mut log = TestLog::new("feedback-exploration-postgres");
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let db = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
        .with_tenant_transaction_context(std::sync::Arc::new(UnsignedTenantContext));
    let run = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) VALUES (CAST($1 AS UUID), 'o', $2, 'active')",
    )
    .bind(run.to_string())
    .bind(format!("feedback-exploration-{}", run.simple()))
    .execute(db.pool())
    .await
    .expect("seed the organization");
    let tenant = TenantContext::new(TenantId::new(run.to_string()).expect("tenant id"));
    let id = one_request(&db, &tenant, &run.simple().to_string()).await;
    let store = FeedbackRequestStore::for_database(&db, &tenant);

    let first = serde_json::json!({ "answers": [{ "optionId": "solo", "status": "kept" }] });
    let recorded = store.set_exploration(id, None, &first).await;
    log.record(format!("first: {recorded:?}"));
    let record = recorded.expect("recorded").expect("nothing was stored before");
    assert_eq!(record.exploration.as_ref(), Some(&first));

    let second = serde_json::json!({ "answers": [{ "optionId": "solo", "status": "pruned" }] });
    let stale = store.set_exploration(id, None, &second).await;
    log.record(format!("stale: {stale:?}"));
    assert!(
        stale.expect("no error").is_none(),
        "a stale expected record writes nothing"
    );
    let stored = store.get(id).await.expect("read").expect("the request");
    assert_eq!(stored.exploration.as_ref(), Some(&first));
}
