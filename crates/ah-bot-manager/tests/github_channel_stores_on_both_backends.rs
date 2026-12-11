// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The GitHub-Channel stores (`chat_project_bindings`,
//! `chat_webhook_deliveries`; `specs/External-Conversation-Routing.md`) on
//! both database backends.
//!
//! A single-owner hub on PostgreSQL builds both stores on its main database
//! (`ah-rest-server` `dependencies.rs`), so every project-binding lookup and
//! every webhook de-duplication must work there as it does on SQLite
//! (FHA-AREQ3, milestone FHA-M4 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`; issue
//! `issues/2026-12-01-postgresql-mode-github-channel-stores-query-tables-postgresql-does-not-have.org`).
//!
//! # Mocks
//!
//! None. Each test runs the real stores over a real SQLite file and over the
//! ephemeral PostgreSQL of `scripts/with-ephemeral-postgres.sh`
//! (`DATABASE_URL`), both migrated by the real migration files. PostgreSQL is
//! mandatory: without `DATABASE_URL` the tests fail rather than pass on one
//! backend. Each run uses fresh project and delivery ids, so tests sharing
//! the cluster's database never see each other's rows.

use std::sync::Arc;

use ah_bot_manager::{
    ChatProjectBindingError, ChatProjectBindingStore, ChatWebhookDeliveryStore,
    CreateProjectBindingParams,
};
use ah_local_db::{Database, PoolConfig, PostgresConfig, SslMode};

fn postgres_url() -> String {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    url
}

async fn open_postgres() -> Database {
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&postgres_url(), &config)
        .await
        .expect("postgres opens and migrates")
}

/// Both backends, labelled: a SQLite file in `dir` and the ephemeral
/// PostgreSQL.
async fn both_backends(dir: &tempfile::TempDir) -> Vec<(&'static str, Arc<Database>)> {
    let sqlite = Database::open_sqlite_path(&dir.path().join("hub.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    vec![
        ("sqlite", Arc::new(sqlite)),
        ("postgres", Arc::new(open_postgres().await)),
    ]
}

fn unique(label: &str) -> String {
    format!("{label}-{}", uuid::Uuid::new_v4())
}

fn binding(project_id: &str) -> CreateProjectBindingParams {
    CreateProjectBindingParams {
        channel_type: "github".to_string(),
        platform_project_id: project_id.to_string(),
        platform_project_path: Some("fixture-owner/fixture-repo".to_string()),
        org_id: unique("org"),
        workspace_id: unique("workspace"),
        bound_by_ah_user_id: "fixture-user".to_string(),
    }
}

/// A webhook delivery id is claimed once: the first claim dispatches, a retry
/// of the same id does not. With and without an installation id.
#[tokio::test]
async fn webhook_deliveries_are_claimed_once_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let store = ChatWebhookDeliveryStore::new(db);
        let delivery = unique("delivery");
        assert!(!store.exists(&delivery).await.expect("exists"), "{backend}");
        assert!(
            store
                .record_if_new(&delivery, "github", Some(4242), Some("issue_comment"))
                .await
                .unwrap_or_else(|error| panic!("{backend}: first claim: {error}")),
            "{backend}: the first claim dispatches"
        );
        assert!(
            !store
                .record_if_new(&delivery, "github", Some(4242), Some("issue_comment"))
                .await
                .unwrap_or_else(|error| panic!("{backend}: retry: {error}")),
            "{backend}: a retry of the same delivery does not"
        );
        assert!(store.exists(&delivery).await.expect("exists"), "{backend}");

        let bare = unique("delivery");
        assert!(
            store
                .record_if_new(&bare, "gitlab", None, None)
                .await
                .unwrap_or_else(|error| panic!("{backend}: claim without install: {error}")),
            "{backend}"
        );
    }
}

/// A project binding is created, found, renamed and revoked; a project has
/// at most one active binding, and can be bound again once revoked.
#[tokio::test]
async fn project_bindings_follow_their_lifecycle_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (backend, db) in both_backends(&dir).await {
        let store = ChatProjectBindingStore::new(db);
        let project = unique("repo");
        let params = binding(&project);
        let created = store
            .create(params.clone())
            .await
            .unwrap_or_else(|error| panic!("{backend}: create: {error}"));
        assert!(created.id > 0, "{backend}: an id is assigned");
        assert!(created.is_active(), "{backend}");
        assert_eq!(created.org_id, params.org_id, "{backend}");
        assert_eq!(created.workspace_id, params.workspace_id, "{backend}");

        let found = store
            .get_active("github", &project)
            .await
            .expect("get_active")
            .unwrap_or_else(|| panic!("{backend}: the active binding is found"));
        assert_eq!(found, created, "{backend}");
        assert!(
            store.get_active("gitlab", &project).await.expect("get_active").is_none(),
            "{backend}: another network's project of the same id is not bound"
        );

        // A second active binding of the same project is refused.
        let duplicate = store.create(binding(&project)).await;
        assert!(
            matches!(duplicate, Err(ChatProjectBindingError::Db(_))),
            "{backend}: a project has one active binding, got {duplicate:?}"
        );

        store
            .update_path("github", &project, "fixture-owner/renamed-repo")
            .await
            .expect("update_path");
        let renamed = store.get_active("github", &project).await.expect("get").expect("bound");
        assert_eq!(
            renamed.platform_project_path.as_deref(),
            Some("fixture-owner/renamed-repo"),
            "{backend}"
        );

        store.revoke_by_project_id("github", &project).await.expect("revoke");
        assert!(
            store.get_active("github", &project).await.expect("get").is_none(),
            "{backend}: a revoked binding no longer routes"
        );
        // Revoking again is harmless, and the project can be bound anew.
        store.revoke("github", &project).await.expect("revoke again");
        let rebound = store
            .create(binding(&project))
            .await
            .unwrap_or_else(|error| panic!("{backend}: bind again: {error}"));
        assert_ne!(rebound.id, created.id, "{backend}");
    }
}

/// A copy from SQLite (FHA-M5's copy tool) inserts bindings with their own
/// ids. Once the copy moves the id sequence past them, as the tool must, the
/// store's next binding takes a fresh id and does not collide.
#[tokio::test]
async fn copied_binding_ids_do_not_collide_with_new_ones_on_postgres() {
    let db = Arc::new(open_postgres().await);
    let copied_id: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) + 1000 FROM chat_project_bindings")
            .fetch_one(db.pool())
            .await
            .expect("read the highest id");
    let project = unique("copied-repo");
    sqlx::query(
        "INSERT INTO chat_project_bindings \
             (id, channel_type, platform_project_id, platform_project_path, org_id, \
              workspace_id, bound_by_ah_user_id, bound_at, revoked_at) \
         VALUES ($1, 'github', $2, NULL, 'fixture-org', 'fixture-workspace', 'fixture-user', \
                 '2026-11-01T00:00:00+00:00', '2026-11-02T00:00:00+00:00')",
    )
    .bind(copied_id)
    .bind(&project)
    .execute(db.pool())
    .await
    .expect("insert a copied row with its own id");
    // What the copy tool does after copying a table with a serial id.
    sqlx::query(
        "SELECT setval(pg_get_serial_sequence('chat_project_bindings', 'id'), \
                       (SELECT MAX(id) FROM chat_project_bindings))",
    )
    .execute(db.pool())
    .await
    .expect("the id column has a serial sequence the copy can move");

    let store = ChatProjectBindingStore::new(db);
    let created = store.create(binding(&unique("new-repo"))).await.expect("create after the copy");
    assert!(
        created.id > copied_id,
        "the new binding's id {} follows the copied {copied_id}",
        created.id
    );
}

/// The columns of `table` on `db`, sorted: `pragma_table_info` on SQLite,
/// `information_schema.columns` on PostgreSQL.
async fn columns_of(db: &Database, table: &str) -> Vec<String> {
    let sql = if ah_local_db::db_time::backend_is_postgres(db.pool())
        .await
        .expect("probe the backend")
    {
        "SELECT CAST(column_name AS TEXT) AS name FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = $1"
    } else {
        "SELECT name FROM pragma_table_info(?)"
    };
    let mut names: Vec<String> = sqlx::query_scalar(sql)
        .bind(table)
        .fetch_all(db.pool())
        .await
        .unwrap_or_else(|error| panic!("read the columns of {table}: {error}"));
    names.sort();
    names
}

/// A cutover copies every column, and every reader of a column runs on
/// both backends (`WorkspaceReferences` reads `workspace_uid`), so the
/// PostgreSQL relations have exactly the SQLite columns.
#[tokio::test]
async fn github_channel_tables_have_the_same_columns_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backends = both_backends(&dir).await;
    for table in ["chat_project_bindings", "chat_webhook_deliveries"] {
        let sqlite = columns_of(&backends[0].1, table).await;
        let postgres = columns_of(&backends[1].1, table).await;
        assert!(!sqlite.is_empty(), "{table} exists on SQLite");
        assert_eq!(
            postgres, sqlite,
            "{table}: PostgreSQL columns differ from SQLite"
        );
    }
}
