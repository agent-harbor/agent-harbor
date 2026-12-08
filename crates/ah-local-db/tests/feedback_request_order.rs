// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The order `FeedbackRequestStore::list` returns feedback requests in, and
//! that a limited read keeps the first rows of that order.
//!
//! # Mocks
//!
//! One: on PostgreSQL the stores' tenant transactions are given a context that
//! signs nothing (`UnsignedTenantContext`). The signed organization context
//! belongs to the hosted floor, which this migrated-only schema does not have,
//! and the order of a listing does not depend on it; the test connects as the
//! ephemeral cluster's superuser, so row-level security is not in play.
//! Everything else runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. On PostgreSQL each run uses
//! a fresh organization, so tests sharing the cluster's database never see
//! each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::Path;

use ah_local_db::{
    CreateFeedbackRequestParams, CreateTaskParams, Database, FeedbackRequestFilter,
    FeedbackRequestOrder, FeedbackRequestStore, FeedbackStatus, FeedbackType, PoolConfig,
    PostgresConfig, SslMode, TaskId, TaskStore, TenantContext, TenantId,
};
use test_log::TestLog;

async fn open_sqlite(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

async fn open_postgres() -> Database {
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
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
        .with_tenant_transaction_context(std::sync::Arc::new(UnsignedTenantContext))
}

/// A tenant-transaction context that signs nothing (see the module's
/// "Mocks").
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

/// Six requests of one session, created q0..q5 (so creation order and id
/// order agree) and answered in the order q3, q0, q5, q1, q4, q2. q5's
/// `answered_at` is then cleared, as on a row from before the column was
/// recorded, so it is ordered by its `updated_at` (the time of its answer).
///
/// `NewestAnswered` lists them by answer time, and under a limit keeps the
/// newest answers; the default order is still creation, newest first.
async fn newest_answered_first(log: &mut TestLog, db: &Database, is_postgres: bool) {
    let run = uuid::Uuid::new_v4();
    let tenant = if is_postgres {
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) \
             VALUES (CAST($1 AS UUID), 'o', $2, 'active')",
        )
        .bind(run.to_string())
        .bind(format!("feedback-order-{}", run.simple()))
        .execute(db.pool())
        .await
        .expect("seed the organization");
        TenantContext::new(TenantId::new(run.to_string()).expect("tenant id"))
    } else {
        TenantContext::default()
    };
    let suffix = run.simple().to_string();
    let task_id = format!("task-{suffix}");
    let session_id = format!("session-{suffix}");
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "port the cache".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the task");
    let store = FeedbackRequestStore::for_database(db, &tenant);
    let mut ids = Vec::new();
    for n in 0..6 {
        let record = store
            .create(&CreateFeedbackRequestParams {
                task_id: task_id.clone(),
                feedback_type: FeedbackType::Question,
                question: format!("q{n}"),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
                questions: None,
            })
            .await
            .expect("create a request");
        ids.push(record.id);
        // Distinct creation times, so the default order is observable.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // The store stamps answer times at millisecond resolution; the pauses keep
    // them distinct.
    for n in [3, 0, 5, 1, 4, 2] {
        store
            .respond(ids[n], serde_json::json!(format!("a{n}")), None, None)
            .await
            .expect("answer a request");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let clear = if is_postgres {
        "UPDATE feedback_requests SET answered_at = NULL WHERE id = $1"
    } else {
        "UPDATE feedback_requests SET answered_at = NULL WHERE id = ?"
    };
    sqlx::query(clear)
        .bind(ids[5].0)
        .execute(db.pool())
        .await
        .expect("clear q5's answer time");

    let list = |order, limit| {
        let store = &store;
        let session_id = session_id.clone();
        async move {
            store
                .list(&FeedbackRequestFilter {
                    status: Some(FeedbackStatus::Answered),
                    session_id: Some(session_id),
                    limit,
                    order,
                    ..FeedbackRequestFilter::default()
                })
                .await
                .expect("list the requests")
                .into_iter()
                .map(|record| record.question)
                .collect::<Vec<_>>()
        }
    };

    let answered = list(FeedbackRequestOrder::NewestAnswered, None).await;
    log.record(format!("newest answered: {answered:?}"));
    assert_eq!(answered, ["q2", "q4", "q1", "q5", "q0", "q3"]);

    // Creation order would keep q5, q4, q3: the limit applies after the order.
    let limited = list(FeedbackRequestOrder::NewestAnswered, Some(3)).await;
    log.record(format!("newest answered, limit 3: {limited:?}"));
    assert_eq!(limited, ["q2", "q4", "q1"]);

    let created = list(FeedbackRequestOrder::default(), None).await;
    log.record(format!("newest created: {created:?}"));
    assert_eq!(created, ["q5", "q4", "q3", "q2", "q1", "q0"]);
}

#[tokio::test]
async fn sqlite_newest_answered_first() {
    let mut log = TestLog::new("feedback-request-order-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let db = open_sqlite(&dir.path().join("local.sqlite")).await;
    newest_answered_first(&mut log, &db, false).await;
}

#[tokio::test]
async fn postgres_newest_answered_first() {
    let mut log = TestLog::new("feedback-request-order-postgres");
    let db = open_postgres().await;
    newest_answered_first(&mut log, &db, true).await;
}

/// The requests reframing an item (FM-AREQ55): `reframes_item_id` lists only
/// the requests whose `reframes` names that inbox item, newest first, and
/// never a request that reframes another item or none.
async fn the_reframed_questions_of_an_item(log: &mut TestLog, db: &Database, is_postgres: bool) {
    let run = uuid::Uuid::new_v4();
    let tenant = if is_postgres {
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) \
             VALUES (CAST($1 AS UUID), 'o', $2, 'active')",
        )
        .bind(run.to_string())
        .bind(format!("feedback-reframes-{}", run.simple()))
        .execute(db.pool())
        .await
        .expect("seed the organization");
        TenantContext::new(TenantId::new(run.to_string()).expect("tenant id"))
    } else {
        TenantContext::default()
    };
    let suffix = run.simple().to_string();
    let task_id = format!("task-{suffix}");
    TaskStore::new(db.pool(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "port the cache".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the task");
    let store = FeedbackRequestStore::for_database(db, &tenant);
    let params = |question: &str| CreateFeedbackRequestParams {
        task_id: task_id.clone(),
        feedback_type: FeedbackType::Question,
        question: question.to_string(),
        options: None,
        attachments: None,
        context: None,
        session_id: Some(format!("manager-{suffix}")),
        content_dir: None,
        timeout: None,
        expires_at: None,
        origin: None,
        questions: None,
    };
    let item = format!("session-{suffix}@1800000000000");
    let other = format!("session-{suffix}@1800000060000");
    let reframes = |item: &str| {
        serde_json::json!({
            "inboxItemId": item,
            "sessionId": format!("session-{suffix}"),
            "requestId": "41",
        })
    };
    store.create(&params("unrelated")).await.expect("a plain request");
    let first = store
        .create_reframing(&params("first reframe"), &reframes(&item))
        .await
        .expect("a reframing request");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    store
        .create_reframing(&params("another item's reframe"), &reframes(&other))
        .await
        .expect("another item's reframing request");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let second = store
        .create_reframing(&params("second reframe"), &reframes(&item))
        .await
        .expect("a second reframing request");

    let listed: Vec<_> = store
        .list(&FeedbackRequestFilter {
            reframes_item_id: Some(item.clone()),
            ..FeedbackRequestFilter::default()
        })
        .await
        .expect("list the item's reframed questions")
        .into_iter()
        .map(|record| (record.id, record.question))
        .collect();
    log.record(format!("reframing {item}: {listed:?}"));
    assert_eq!(
        listed,
        [
            (second.id, "second reframe".to_string()),
            (first.id, "first reframe".to_string()),
        ]
    );
}

#[tokio::test]
async fn sqlite_lists_the_reframed_questions_of_an_item() {
    let mut log = TestLog::new("feedback-reframes-lookup-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let db = open_sqlite(&dir.path().join("local.sqlite")).await;
    the_reframed_questions_of_an_item(&mut log, &db, false).await;
}

#[tokio::test]
async fn postgres_lists_the_reframed_questions_of_an_item() {
    let mut log = TestLog::new("feedback-reframes-lookup-postgres");
    let db = open_postgres().await;
    the_reframed_questions_of_an_item(&mut log, &db, true).await;
}
