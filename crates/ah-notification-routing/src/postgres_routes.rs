// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The routing store on PostgreSQL: the `notification_routes` table of the
//! single-owner PostgreSQL deployment mode, and the runner of the whole
//! PostgreSQL schema (`pg-migrations/`), which also holds the inbox tables
//! (`postgres_inbox`).
//!
//! `specs/One-Click-Cloud-Launchers.md` § Database Profile Selection ("Single-owner
//! PostgreSQL mode") puts the routing configuration and the inbox in the hub's
//! PostgreSQL, and keeps the per-machine daemon state (the agent-notification
//! queue) in the local SQLite file. This module is the
//! PostgreSQL half of the five route operations of
//! [`NotificationStore`](crate::store::NotificationStore); the SQLite half is in
//! `store.rs`, and the statements below are the same statements with PostgreSQL
//! placeholders (`$n`) and types.
//!
//! The schema is `pg-migrations/*.sql`, applied by [`migrate`] under a
//! transaction-scoped advisory lock so two hubs (or a hub and its fleet service)
//! starting together migrate once. It is this crate's own runner for the same
//! reason the SQLite side is: the crate owns its tables, and the hosted
//! multi-tenant schema (`ah-local-db`'s PostgreSQL set) is not changed by it.
//! The table is plain — no row-level security — because single-owner mode has one
//! owner principal; every query still carries the mandatory `org_id` predicate.

use crate::model::NotificationRoute;
use crate::store::{ListRoutesFilter, RawRoute, StoreError, encode_route_blobs};
use sqlx::postgres::{PgPool, PgRow};
use sqlx::{Executor, Row};

/// The PostgreSQL migration files this crate embeds, as `(path relative to the
/// crate, SQL)`, in the order [`migrate`] applies them.
/// `tests/embedded_set.rs` fails until this list equals `pg-migrations/`.
pub const POSTGRES_MIGRATION_FILES: [(&str, &str); 5] = [
    (
        "pg-migrations/0001_notification_routes.sql",
        include_str!("../pg-migrations/0001_notification_routes.sql"),
    ),
    (
        "pg-migrations/0002_notification_inbox.sql",
        include_str!("../pg-migrations/0002_notification_inbox.sql"),
    ),
    (
        "pg-migrations/0003_reach_order_and_push.sql",
        include_str!("../pg-migrations/0003_reach_order_and_push.sql"),
    ),
    (
        "pg-migrations/0004_notification_source_tokens.sql",
        include_str!("../pg-migrations/0004_notification_source_tokens.sql"),
    ),
    (
        "pg-migrations/0005_agent_session_queue.sql",
        include_str!("../pg-migrations/0005_agent_session_queue.sql"),
    ),
];

/// The head version of [`POSTGRES_MIGRATION_FILES`].
const HEAD_VERSION: i64 = 5;

// `store::NOTIFICATION_POSTGRES_EMBEDDED_SET` is the digest of `pg-migrations/`,
// computed by `build.rs` next to the SQLite set.

/// Arbitrary constant naming this runner's advisory lock (ASCII "ahnr").
const MIGRATION_LOCK_KEY: i64 = 0x6168_6e72;

/// The columns each table must have, in any order, after migration.
const REQUIRED_COLUMNS: [(&str, &[&str]); 9] = [
    (
        "notification_routes",
        &[
            "id",
            "org_id",
            "owner_scope",
            "owner_id",
            "name",
            "match_filter",
            "sink_kind",
            "sink_config",
            "priority",
            "fanout",
            "failover",
            "enabled",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "notifications",
        &[
            "id",
            "org_id",
            "recipient_kind",
            "recipient_id",
            "kind",
            "urgency",
            "source_kind",
            "source_ref",
            "payload",
            "expect_response",
            "response_schema",
            "state",
            "correlation_id",
            "idempotency_key",
            "created_at",
            "expires_at",
            "completed_at",
            "trust",
        ],
    ),
    (
        "notification_deliveries",
        &[
            "id",
            "notification_id",
            "sink_id",
            "state",
            "attempts",
            "last_attempt_at",
            "last_error",
            "external_ref",
            "delivered_at",
            "responded_at",
            "response_payload",
        ],
    ),
    (
        "push_subscriptions",
        &[
            "id",
            "org_id",
            "user_id",
            "device_id",
            "device_label",
            "platform",
            "provider",
            "endpoint",
            "p256dh",
            "auth_secret",
            "created_at",
            "last_success_at",
            "last_failure",
        ],
    ),
    (
        "notification_escalations",
        &[
            "notification_id",
            "org_id",
            "route_id",
            "target_index",
            "deadline",
            "escalations",
        ],
    ),
    (
        "notification_preferences",
        &["org_id", "user_id", "reach_order", "updated_at"],
    ),
    (
        "notification_source_tokens",
        &[
            "id",
            "org_id",
            "name",
            "token_hash",
            "kinds",
            "recipients",
            "created_at",
        ],
    ),
    (
        "agent_session_events",
        &[
            "org_id",
            "session_id",
            "id",
            "ts",
            "kind",
            "severity",
            "source",
            "summary",
            "follow_up",
            "trust",
            "correlation_id",
            "retracted",
            "supersedes",
            "seq",
        ],
    ),
    (
        "agent_session_reader_cursors",
        &["org_id", "session_id", "reader", "last_id", "updated_at"],
    ),
];

/// Create or bring up to date the routing schema, and refuse a table that
/// drifted from it.
pub async fn migrate(pool: &PgPool) -> Result<(), StoreError> {
    let mut tx = pool.begin().await?;
    // Released at commit or rollback; the second hub waits here, then finds the
    // work done.
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(MIGRATION_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    tx.execute(
        "CREATE TABLE IF NOT EXISTS notification_routing_migrations (\
             version bigint PRIMARY KEY, applied_at text NOT NULL)",
    )
    .await?;
    let applied: Option<i64> =
        sqlx::query_scalar("SELECT max(version) FROM notification_routing_migrations")
            .fetch_one(&mut *tx)
            .await?;
    if applied.is_some_and(|version| version > HEAD_VERSION) {
        return Err(StoreError::Db(sqlx::Error::Protocol(format!(
            "the notification routing schema is at version {} but this binary knows {HEAD_VERSION}; \
             it was written by a newer build",
            applied.unwrap_or_default()
        ))));
    }
    for (index, (_, sql)) in POSTGRES_MIGRATION_FILES.iter().enumerate() {
        let version = i64::try_from(index + 1).expect("few migrations");
        if applied.is_some_and(|applied| applied >= version) {
            continue;
        }
        tx.execute(*sql).await?;
        sqlx::query(
            "INSERT INTO notification_routing_migrations (version, applied_at) VALUES ($1, $2)",
        )
        .bind(version)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&mut *tx)
        .await?;
    }
    for (table, expected_columns) in REQUIRED_COLUMNS {
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = $1",
        )
        .bind(table)
        .fetch_all(&mut *tx)
        .await?;
        for expected in expected_columns {
            if !columns.iter().any(|column| column == expected) {
                return Err(StoreError::Db(sqlx::Error::Protocol(format!(
                    "{table} in PostgreSQL has no column `{expected}`; refusing a drifted schema"
                ))));
            }
        }
    }
    tx.commit().await?;
    Ok(())
}

fn route_from_row(row: &PgRow) -> Result<NotificationRoute, StoreError> {
    RawRoute {
        id: row.get("id"),
        org_id: row.get("org_id"),
        owner_scope: row.get("owner_scope"),
        owner_id: row.get("owner_id"),
        name: row.get("name"),
        match_filter: row.get("match_filter"),
        sink_kind: row.get("sink_kind"),
        sink_config: row.get("sink_config"),
        priority: row.get("priority"),
        fanout: row.get("fanout"),
        failover: row.get("failover"),
        enabled: row.get("enabled"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
    .into_route()
}

/// Insert a fully-built route.
pub(crate) async fn insert(pool: &PgPool, route: &NotificationRoute) -> Result<(), StoreError> {
    let blobs = encode_route_blobs(route)?;
    sqlx::query(
        r#"
        INSERT INTO notification_routes (
            id, org_id, owner_scope, owner_id, name,
            match_filter, sink_kind, sink_config, priority, fanout,
            failover, enabled, created_at, updated_at
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
        "#,
    )
    .bind(route.id.to_string())
    .bind(&route.org_id)
    .bind(route.owner_scope.as_str())
    .bind(&route.owner_id)
    .bind(&route.name)
    .bind(&blobs.match_filter)
    .bind(route.sink_kind.as_db_string())
    .bind(&blobs.sink_config)
    .bind(i64::from(route.priority))
    .bind(route.fanout.as_db_string())
    .bind(blobs.failover.as_deref())
    .bind(route.enabled)
    .bind(route.created_at.to_rfc3339())
    .bind(route.updated_at.to_rfc3339())
    .execute(pool)
    .await?;
    Ok(())
}

/// The row with `id`, whatever its tenant (the caller compares `org_id`).
pub(crate) async fn fetch(
    pool: &PgPool,
    id: crate::model::RouteId,
) -> Result<Option<NotificationRoute>, StoreError> {
    let row = sqlx::query("SELECT * FROM notification_routes WHERE id = $1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await?;
    row.as_ref().map(route_from_row).transpose()
}

/// The tenant's routes matching `filter`, `priority` descending then
/// `created_at` ascending.
pub(crate) async fn list(
    pool: &PgPool,
    org_id: &str,
    filter: &ListRoutesFilter,
) -> Result<Vec<NotificationRoute>, StoreError> {
    // Dynamic WHERE, every value bound; see the SQLite twin for why no macros.
    let mut sql = String::from("SELECT * FROM notification_routes WHERE org_id = $1");
    let mut next = 2;
    if filter.owner_scope.is_some() {
        sql.push_str(&format!(" AND owner_scope = ${next}"));
        next += 1;
    }
    if filter.owner_id.is_some() {
        sql.push_str(&format!(" AND owner_id = ${next}"));
        next += 1;
    }
    if filter.enabled.is_some() {
        sql.push_str(&format!(" AND enabled = ${next}"));
    }
    sql.push_str(" ORDER BY priority DESC, created_at ASC");

    let mut query = sqlx::query(&sql).bind(org_id);
    if let Some(scope) = filter.owner_scope {
        query = query.bind(scope.as_str());
    }
    if let Some(owner_id) = &filter.owner_id {
        query = query.bind(owner_id.clone());
    }
    if let Some(enabled) = filter.enabled {
        query = query.bind(enabled);
    }
    let rows = query.fetch_all(pool).await?;
    rows.iter().map(route_from_row).collect()
}

/// Write the mutable columns of `route` (already patched by the caller).
pub(crate) async fn update(
    pool: &PgPool,
    org_id: &str,
    route: &NotificationRoute,
) -> Result<(), StoreError> {
    let blobs = encode_route_blobs(route)?;
    sqlx::query(
        r#"
        UPDATE notification_routes
        SET name = $1, match_filter = $2, sink_kind = $3, sink_config = $4,
            priority = $5, fanout = $6, failover = $7, enabled = $8, updated_at = $9
        WHERE id = $10 AND org_id = $11
        "#,
    )
    .bind(&route.name)
    .bind(&blobs.match_filter)
    .bind(route.sink_kind.as_db_string())
    .bind(&blobs.sink_config)
    .bind(i64::from(route.priority))
    .bind(route.fanout.as_db_string())
    .bind(blobs.failover.as_deref())
    .bind(route.enabled)
    .bind(route.updated_at.to_rfc3339())
    .bind(route.id.to_string())
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete the tenant's route `id`.
pub(crate) async fn delete(
    pool: &PgPool,
    org_id: &str,
    id: crate::model::RouteId,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM notification_routes WHERE id = $1 AND org_id = $2")
        .bind(id.to_string())
        .bind(org_id)
        .execute(pool)
        .await?;
    Ok(())
}
