// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! sqlx-backed persistence layer for the Notification Routing subsystem.
//!
//! Owns CRUD for the `notification_routes` table (the full A.1
//! deliverable) plus stubbed placeholders for the `notifications` /
//! `notification_deliveries` tables (those land in A.2+).  The migration
//! that creates all three tables ships with this crate (see
//! `migrations/0001_notifications.sql`).
//!
//! Tenant scoping is enforced at the store layer: every list / get /
//! update / delete query has a mandatory `tenant_id` predicate.  Callers
//! pass the tenant id from the request's auth context.
//!
//! **BLOB serialization deviation from spec.** The original spec text
//! ("Notification-Routing.md", §"Database Schema") says BLOB columns
//! (`match_filter`, `sink_config`, `failover`, `payload`,
//! `response_schema`) are postcard-encoded.  That doesn't work for the
//! `sink_config` / `payload.extras` / `response_schema` columns because
//! their concrete Rust type is `serde_json::Value`, which postcard
//! fundamentally can't handle (postcard is a non-self-describing
//! schema-required format; `Value` requires `serialize_any`).  The
//! `match_filter` shape also contains adjacently-tagged enums via
//! `serde(tag = "kind", content = "...")`, which postcard rejects.
//!
//! Rather than ship a mixed JSON/postcard scheme that would force
//! readers to dispatch on the column, we use **JSON bytes** uniformly
//! for every BLOB column.  This costs a few extra bytes of storage but
//! keeps every blob round-trippable through `serde_json` (which the
//! REST handlers already use at the edge — so no second codec to keep
//! in sync).  Concretely the BLOB columns hold UTF-8 JSON bytes, not
//! postcard frames.  The on-disk format is still tagged via the column
//! type (BLOB) and stable; future milestones can migrate to a more
//! compact format if it becomes a bottleneck.

use crate::model::{
    Delivery, DeliveryId, FailoverChain, FanoutMode, MatchFilter, NewNotificationRoute,
    Notification, NotificationId, NotificationRoute, NotificationRoutePatch, OwnerScope, RouteId,
    SinkKind,
};
use chrono::{DateTime, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

/// Errors returned by [`NotificationStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The requested route was not found, or was found but belongs to
    /// another tenant (we don't disclose which one).
    #[error("notification route {0} not found")]
    RouteNotFound(RouteId),
    /// Attempted to operate on a route whose tenant doesn't match the
    /// caller's tenant context.  Surfaced separately so the handler can
    /// map it to 403 (vs 404 for "doesn't exist").
    #[error("notification route {0} is owned by another tenant")]
    RouteTenantMismatch(RouteId),
    /// JSON (de)serialization of a BLOB column failed.  Should only
    /// happen if a row was written by an incompatible binary or hand-
    /// edited.
    #[error("blob (de)serialization failed: {0}")]
    Blob(String),
    /// The `sink_kind` stored on disk is not a known variant — the row
    /// was likely written by a newer binary.
    #[error("unknown sink_kind in DB: {0}")]
    UnknownSinkKind(String),
    /// The `fanout` stored on disk is not a known variant.
    #[error("unknown fanout in DB: {0}")]
    UnknownFanout(String),
    /// The `owner_scope` stored on disk is not a known variant.
    #[error("unknown owner_scope in DB: {0}")]
    UnknownOwnerScope(String),
    /// Bubbled up from sqlx.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Filters for [`NotificationStore::list_routes`].
#[derive(Debug, Clone, Default)]
pub struct ListRoutesFilter {
    /// Restrict to one [`OwnerScope`].
    pub owner_scope: Option<OwnerScope>,
    /// Restrict to one owner id (paired with `owner_scope` for
    /// per-user/per-tenant queries).
    pub owner_id: Option<String>,
    /// Restrict to `enabled` (true) or `disabled` (false) routes; `None`
    /// returns both.
    pub enabled: Option<bool>,
}

/// Embedded migration SQL.  Applied by [`NotificationStore::run_migrations`]
/// on every fresh database (idempotent via `CREATE TABLE IF NOT EXISTS`
/// + `CREATE INDEX IF NOT EXISTS`).
///
/// We apply the schema directly rather than using sqlx's `migrate!`
/// macro because the rest-server's main `ah-local-db` crate already
/// owns the `_sqlx_migrations` table on the same sqlite file; a second
/// migrator using the same table would observe its rows and complain
/// "migration X was previously applied but is missing in the resolved
/// migrations".  Until both crates share a single migrator, we keep
/// our schema idempotent and run it on every boot.
pub const MIGRATION_SQL: &str = include_str!("../migrations/0001_notifications.sql");

/// sqlx-backed CRUD store for notification routes (and stubs for
/// notifications + deliveries; those operations land in A.2).
///
/// Cheap to clone (holds a `SqlitePool`).
#[derive(Clone)]
pub struct NotificationStore {
    pool: SqlitePool,
}

impl NotificationStore {
    /// Wrap an existing [`SqlitePool`].  The caller is responsible for
    /// running migrations (call [`Self::run_migrations`] after `new`).
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Convenience constructor that opens a SqlitePool against the
    /// supplied database URL (a `sqlite:...` URL or a raw filesystem
    /// path) and runs the embedded migrations.  Used by the rest-server
    /// boot path to keep this crate's storage layout self-contained.
    ///
    /// Accepts the same shapes as
    /// [`ah_local_db::connection::Database::open`]:
    ///   * `sqlite:/path/to/file.db`
    ///   * `/path/to/file.db`
    ///   * `sqlite::memory:` (NOT recommended; see WhatsApp M2 for the
    ///     shared-cache aliasing bug).
    pub async fn open_at_url(url: &str) -> Result<Self, StoreError> {
        let sqlite_url = if url.starts_with("sqlite:") {
            url.to_string()
        } else {
            format!("sqlite:{url}")
        };
        let options = SqliteConnectOptions::from_str(&sqlite_url)
            .map_err(|e| StoreError::Blob(format!("invalid sqlite URL: {e}")))?
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await?;
        let store = Self::new(pool);
        store.run_migrations().await?;
        Ok(store)
    }

    /// Borrow the underlying pool — useful for tests + the rest-server
    /// dependency wiring.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Apply the embedded schema.  Idempotent (every statement uses
    /// `IF NOT EXISTS`); safe to call on every server boot.
    pub async fn run_migrations(&self) -> Result<(), StoreError> {
        // sqlx::query::execute runs a single statement; for the multi-
        // statement schema we use the connection's raw `execute` method,
        // which accepts a string with one or more semicolon-separated
        // statements.
        use sqlx::Executor;
        let mut conn = self.pool.acquire().await?;
        conn.execute(MIGRATION_SQL).await?;
        Ok(())
    }

    // ====================================================================
    // notification_routes — full CRUD (A.1 scope)
    // ====================================================================

    /// Persist a new route.  Server-assigned columns (`id`, timestamps)
    /// are filled in here; the caller passes the request body
    /// ([`NewNotificationRoute`]) plus the tenant id from the auth
    /// context.
    pub async fn create_route(
        &self,
        tenant_id: &str,
        body: NewNotificationRoute,
    ) -> Result<NotificationRoute, StoreError> {
        let id = Uuid::now_v7();
        let now = Utc::now();
        let route = NotificationRoute {
            id,
            tenant_id: tenant_id.to_string(),
            owner_scope: body.owner_scope,
            owner_id: body.owner_id,
            name: body.name,
            match_filter: body.match_filter,
            sink_kind: body.sink_kind,
            sink_config: body.sink_config,
            priority: body.priority,
            fanout: body.fanout,
            failover: body.failover,
            enabled: body.enabled,
            created_at: now,
            updated_at: now,
        };

        let match_filter_blob =
            serde_json::to_vec(&route.match_filter).map_err(|e| StoreError::Blob(e.to_string()))?;
        let sink_config_blob =
            serde_json::to_vec(&route.sink_config).map_err(|e| StoreError::Blob(e.to_string()))?;
        let failover_blob = match &route.failover {
            Some(f) => Some(serde_json::to_vec(f).map_err(|e| StoreError::Blob(e.to_string()))?),
            None => None,
        };

        sqlx::query(
            r#"
            INSERT INTO notification_routes (
                id, tenant_id, owner_scope, owner_id, name,
                match_filter, sink_kind, sink_config, priority, fanout,
                failover, enabled, created_at, updated_at
            ) VALUES (
                ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?,
                ?, ?, ?, ?
            )
            "#,
        )
        .bind(route.id.to_string())
        .bind(&route.tenant_id)
        .bind(route.owner_scope.as_str())
        .bind(&route.owner_id)
        .bind(&route.name)
        .bind(&match_filter_blob)
        .bind(route.sink_kind.as_db_string())
        .bind(&sink_config_blob)
        .bind(route.priority)
        .bind(route.fanout.as_db_string())
        .bind(failover_blob.as_deref())
        .bind(i64::from(route.enabled))
        .bind(route.created_at.to_rfc3339())
        .bind(route.updated_at.to_rfc3339())
        .execute(&self.pool)
        .await?;

        Ok(route)
    }

    /// Fetch a route by id within the tenant.  Returns
    /// [`StoreError::RouteNotFound`] when the row doesn't exist; returns
    /// [`StoreError::RouteTenantMismatch`] when the row exists in
    /// another tenant.  The two cases are split so the handler can map
    /// to 404 vs 403.
    pub async fn get_route(
        &self,
        tenant_id: &str,
        id: RouteId,
    ) -> Result<NotificationRoute, StoreError> {
        let row = sqlx::query("SELECT * FROM notification_routes WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
        let row = row.ok_or(StoreError::RouteNotFound(id))?;
        let row_tenant: String = row.get("tenant_id");
        if row_tenant != tenant_id {
            return Err(StoreError::RouteTenantMismatch(id));
        }
        row_to_route(&row)
    }

    /// List routes belonging to the tenant, optionally narrowed by
    /// [`ListRoutesFilter`].  Sorted by `priority` desc, then
    /// `created_at` asc for deterministic ordering.
    pub async fn list_routes(
        &self,
        tenant_id: &str,
        filter: &ListRoutesFilter,
    ) -> Result<Vec<NotificationRoute>, StoreError> {
        // sqlx's compile-time-typed query macros don't compose well with
        // dynamic WHERE clauses (and we don't want to take a build-time
        // DATABASE_URL dependency in this workspace).  Build the SQL
        // ourselves; every bound parameter is `?`, so injection risk
        // is nil.
        let mut sql = String::from("SELECT * FROM notification_routes WHERE tenant_id = ?");
        if filter.owner_scope.is_some() {
            sql.push_str(" AND owner_scope = ?");
        }
        if filter.owner_id.is_some() {
            sql.push_str(" AND owner_id = ?");
        }
        if filter.enabled.is_some() {
            sql.push_str(" AND enabled = ?");
        }
        sql.push_str(" ORDER BY priority DESC, created_at ASC");

        let mut q = sqlx::query(&sql).bind(tenant_id);
        if let Some(scope) = filter.owner_scope {
            q = q.bind(scope.as_str());
        }
        if let Some(ref oid) = filter.owner_id {
            q = q.bind(oid.clone());
        }
        if let Some(en) = filter.enabled {
            q = q.bind(i64::from(en));
        }
        let rows = q.fetch_all(&self.pool).await?;
        rows.iter().map(row_to_route).collect()
    }

    /// Apply a partial update to a route.  Returns the updated row.
    pub async fn update_route(
        &self,
        tenant_id: &str,
        id: RouteId,
        patch: NotificationRoutePatch,
    ) -> Result<NotificationRoute, StoreError> {
        // Load the existing row first (also enforces the tenant check).
        let mut existing = self.get_route(tenant_id, id).await?;

        if let Some(name_opt) = patch.name {
            existing.name = name_opt;
        }
        if let Some(mf) = patch.match_filter {
            existing.match_filter = mf;
        }
        if let Some(sk) = patch.sink_kind {
            existing.sink_kind = sk;
        }
        if let Some(sc) = patch.sink_config {
            existing.sink_config = sc;
        }
        if let Some(p) = patch.priority {
            existing.priority = p;
        }
        if let Some(f) = patch.fanout {
            existing.fanout = f;
        }
        if let Some(fc_opt) = patch.failover {
            existing.failover = fc_opt;
        }
        if let Some(en) = patch.enabled {
            existing.enabled = en;
        }
        existing.updated_at = Utc::now();

        let match_filter_blob = serde_json::to_vec(&existing.match_filter)
            .map_err(|e| StoreError::Blob(e.to_string()))?;
        let sink_config_blob = serde_json::to_vec(&existing.sink_config)
            .map_err(|e| StoreError::Blob(e.to_string()))?;
        let failover_blob = match &existing.failover {
            Some(f) => Some(serde_json::to_vec(f).map_err(|e| StoreError::Blob(e.to_string()))?),
            None => None,
        };

        sqlx::query(
            r#"
            UPDATE notification_routes
            SET name = ?,
                match_filter = ?,
                sink_kind = ?,
                sink_config = ?,
                priority = ?,
                fanout = ?,
                failover = ?,
                enabled = ?,
                updated_at = ?
            WHERE id = ? AND tenant_id = ?
            "#,
        )
        .bind(&existing.name)
        .bind(&match_filter_blob)
        .bind(existing.sink_kind.as_db_string())
        .bind(&sink_config_blob)
        .bind(existing.priority)
        .bind(existing.fanout.as_db_string())
        .bind(failover_blob.as_deref())
        .bind(i64::from(existing.enabled))
        .bind(existing.updated_at.to_rfc3339())
        .bind(existing.id.to_string())
        .bind(tenant_id)
        .execute(&self.pool)
        .await?;

        Ok(existing)
    }

    /// Delete a route by id within the tenant.  Returns
    /// [`StoreError::RouteNotFound`] or [`StoreError::RouteTenantMismatch`]
    /// when appropriate, matching [`Self::get_route`]'s semantics.
    pub async fn delete_route(&self, tenant_id: &str, id: RouteId) -> Result<(), StoreError> {
        // Pre-check so we can distinguish 404 from 403.
        let _ = self.get_route(tenant_id, id).await?;
        sqlx::query("DELETE FROM notification_routes WHERE id = ? AND tenant_id = ?")
            .bind(id.to_string())
            .bind(tenant_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ====================================================================
    // notifications + deliveries — STUBBED (A.2+ scope)
    //
    // A.1 ships the tables so future milestones don't need a follow-up
    // migration, but the publish + ack flows aren't wired yet.  These
    // stubs return `NotImplemented` so any accidental caller fails
    // loudly.
    // ====================================================================

    /// STUB (A.2).  Persist a fresh notification.
    pub async fn create_notification(
        &self,
        _notification: &Notification,
    ) -> Result<(), StoreError> {
        Err(not_implemented("create_notification (lands in A.2)"))
    }

    /// STUB (A.2).  Fetch a notification by id, tenant-scoped.
    pub async fn get_notification(
        &self,
        _tenant_id: &str,
        _id: NotificationId,
    ) -> Result<Option<Notification>, StoreError> {
        Err(not_implemented("get_notification (lands in A.2)"))
    }

    /// STUB (A.2).  List notifications for a recipient.
    pub async fn list_notifications(
        &self,
        _tenant_id: &str,
    ) -> Result<Vec<Notification>, StoreError> {
        Err(not_implemented("list_notifications (lands in A.2)"))
    }

    /// STUB (A.2).
    pub async fn create_delivery(&self, _delivery: &Delivery) -> Result<(), StoreError> {
        Err(not_implemented("create_delivery (lands in A.2)"))
    }

    /// STUB (A.2).
    pub async fn update_delivery(&self, _delivery: &Delivery) -> Result<(), StoreError> {
        Err(not_implemented("update_delivery (lands in A.2)"))
    }

    /// STUB (A.2).
    pub async fn get_delivery(
        &self,
        _tenant_id: &str,
        _id: DeliveryId,
    ) -> Result<Option<Delivery>, StoreError> {
        Err(not_implemented("get_delivery (lands in A.2)"))
    }
}

// ============================================================================
// Helpers
// ============================================================================

fn not_implemented(msg: &str) -> StoreError {
    StoreError::Db(sqlx::Error::Protocol(format!(
        "ah-notification-routing: {msg} is not implemented yet"
    )))
}

fn row_to_route(row: &sqlx::sqlite::SqliteRow) -> Result<NotificationRoute, StoreError> {
    let id_str: String = row.get("id");
    let id = Uuid::parse_str(&id_str)
        .map_err(|e| StoreError::Blob(format!("invalid route id in DB: {e}")))?;
    let tenant_id: String = row.get("tenant_id");
    let owner_scope_str: String = row.get("owner_scope");
    let owner_scope = OwnerScope::from_str_db(&owner_scope_str)
        .ok_or_else(|| StoreError::UnknownOwnerScope(owner_scope_str.clone()))?;
    let owner_id: String = row.get("owner_id");
    let name: Option<String> = row.get("name");
    let match_filter_blob: Vec<u8> = row.get("match_filter");
    let match_filter: MatchFilter = serde_json::from_slice(&match_filter_blob)
        .map_err(|e| StoreError::Blob(format!("match_filter: {e}")))?;
    let sink_kind_str: String = row.get("sink_kind");
    let sink_kind = SinkKind::from_db_string(&sink_kind_str)
        .ok_or_else(|| StoreError::UnknownSinkKind(sink_kind_str.clone()))?;
    let sink_config_blob: Vec<u8> = row.get("sink_config");
    let sink_config: serde_json::Value = serde_json::from_slice(&sink_config_blob)
        .map_err(|e| StoreError::Blob(format!("sink_config: {e}")))?;
    let priority: i64 = row.get("priority");
    let fanout_str: String = row.get("fanout");
    let fanout = FanoutMode::from_db_string(&fanout_str)
        .ok_or_else(|| StoreError::UnknownFanout(fanout_str.clone()))?;
    let failover_blob: Option<Vec<u8>> = row.get("failover");
    let failover = match failover_blob {
        Some(b) => Some(
            serde_json::from_slice::<FailoverChain>(&b)
                .map_err(|e| StoreError::Blob(format!("failover: {e}")))?,
        ),
        None => None,
    };
    let enabled_int: i64 = row.get("enabled");
    let created_at_str: String = row.get("created_at");
    let created_at = parse_rfc3339(&created_at_str, "created_at")?;
    let updated_at_str: String = row.get("updated_at");
    let updated_at = parse_rfc3339(&updated_at_str, "updated_at")?;

    Ok(NotificationRoute {
        id,
        tenant_id,
        owner_scope,
        owner_id,
        name,
        match_filter,
        sink_kind,
        sink_config,
        priority: priority as i32,
        fanout,
        failover,
        enabled: enabled_int != 0,
        created_at,
        updated_at,
    })
}

fn parse_rfc3339(s: &str, col: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| StoreError::Blob(format!("invalid {col} in DB: {e}")))
}

// ============================================================================
// Tests — round-trip through SQLite
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        FanoutMode, MatchFilter, NewNotificationRoute, NotificationKind, NotificationKindMatcher,
        NotificationRoutePatch, OwnerScope, SinkKind, Urgency,
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use tempfile::TempDir;

    /// Spin up a fresh sqlite file-backed pool + run migrations.  Avoid
    /// `:memory:` per the project-wide rule (see WhatsApp M2).
    async fn fresh_store() -> (NotificationStore, TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("nr.sqlite");
        let url = format!("sqlite:{}", path.display());
        let options = SqliteConnectOptions::from_str(&url).expect("parse").create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("pool");
        let store = NotificationStore::new(pool);
        store.run_migrations().await.expect("migrate");
        (store, tmp)
    }

    fn sample_new_route() -> NewNotificationRoute {
        NewNotificationRoute {
            owner_scope: OwnerScope::User,
            owner_id: "user-1".to_string(),
            name: Some("draft approvals → inbox".to_string()),
            match_filter: MatchFilter {
                kind: Some(NotificationKindMatcher::AnyOf(vec![
                    NotificationKind::DraftApproval,
                ])),
                urgency_min: Some(Urgency::Medium),
                ..Default::default()
            },
            sink_kind: SinkKind::WebUiInbox,
            sink_config: serde_json::json!({"max_unread_badge": 99}),
            priority: 100,
            fanout: FanoutMode::FirstAvailable,
            failover: None,
            enabled: true,
        }
    }

    #[tokio::test]
    async fn create_and_get_route_round_trip() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("tenant-A", sample_new_route()).await.expect("create");
        assert_eq!(created.tenant_id, "tenant-A");
        let fetched = store.get_route("tenant-A", created.id).await.expect("get");
        assert_eq!(fetched, created, "round-trip should be byte-equal");
    }

    #[tokio::test]
    async fn list_routes_filters_by_tenant() {
        let (store, _tmp) = fresh_store().await;
        let _a = store.create_route("tenant-A", sample_new_route()).await.expect("a");
        let _b = store.create_route("tenant-B", sample_new_route()).await.expect("b");
        let a_routes =
            store.list_routes("tenant-A", &ListRoutesFilter::default()).await.expect("list");
        assert_eq!(a_routes.len(), 1);
        let b_routes =
            store.list_routes("tenant-B", &ListRoutesFilter::default()).await.expect("list");
        assert_eq!(b_routes.len(), 1);
        assert_ne!(a_routes[0].id, b_routes[0].id);
    }

    #[tokio::test]
    async fn list_routes_filter_by_scope_owner_enabled() {
        let (store, _tmp) = fresh_store().await;
        let mut r1 = sample_new_route();
        r1.owner_scope = OwnerScope::User;
        r1.owner_id = "user-1".to_string();
        store.create_route("t", r1).await.expect("r1");

        let mut r2 = sample_new_route();
        r2.owner_scope = OwnerScope::Tenant;
        r2.owner_id = "t".to_string();
        store.create_route("t", r2).await.expect("r2");

        let mut r3 = sample_new_route();
        r3.owner_scope = OwnerScope::User;
        r3.owner_id = "user-2".to_string();
        r3.enabled = false;
        store.create_route("t", r3).await.expect("r3");

        let only_user = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    owner_scope: Some(OwnerScope::User),
                    ..Default::default()
                },
            )
            .await
            .expect("list");
        assert_eq!(only_user.len(), 2);

        let only_user1 = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    owner_scope: Some(OwnerScope::User),
                    owner_id: Some("user-1".to_string()),
                    enabled: None,
                },
            )
            .await
            .expect("list");
        assert_eq!(only_user1.len(), 1);

        let only_enabled = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    enabled: Some(true),
                    ..Default::default()
                },
            )
            .await
            .expect("list");
        assert_eq!(only_enabled.len(), 2);

        let only_disabled = store
            .list_routes(
                "t",
                &ListRoutesFilter {
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .expect("list");
        assert_eq!(only_disabled.len(), 1);
        assert_eq!(only_disabled[0].owner_id, "user-2");
    }

    #[tokio::test]
    async fn update_route_applies_partial_patch() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("t", sample_new_route()).await.expect("create");
        let patch = NotificationRoutePatch {
            name: Some(Some("renamed".to_string())),
            priority: Some(500),
            enabled: Some(false),
            ..Default::default()
        };
        let updated = store.update_route("t", created.id, patch).await.expect("update");
        assert_eq!(updated.name.as_deref(), Some("renamed"));
        assert_eq!(updated.priority, 500);
        assert!(!updated.enabled);
        // Untouched fields preserved.
        assert_eq!(updated.match_filter, created.match_filter);
        assert_eq!(updated.sink_kind, created.sink_kind);
        // updated_at should advance.
        assert!(updated.updated_at >= created.updated_at);
    }

    #[tokio::test]
    async fn update_route_can_clear_name_and_failover() {
        let (store, _tmp) = fresh_store().await;
        let mut body = sample_new_route();
        body.failover = Some(FailoverChain {
            timeout_secs: 60,
            next_route_id: Uuid::now_v7(),
            max_escalations: 2,
        });
        let created = store.create_route("t", body).await.expect("create");
        assert!(created.failover.is_some());
        let patch = NotificationRoutePatch {
            name: Some(None),
            failover: Some(None),
            ..Default::default()
        };
        let updated = store.update_route("t", created.id, patch).await.expect("update");
        assert!(updated.name.is_none());
        assert!(updated.failover.is_none());
    }

    #[tokio::test]
    async fn delete_route_then_404() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("t", sample_new_route()).await.expect("create");
        store.delete_route("t", created.id).await.expect("delete");
        let err = store.get_route("t", created.id).await.unwrap_err();
        assert!(matches!(err, StoreError::RouteNotFound(_)));
    }

    #[tokio::test]
    async fn cross_tenant_get_returns_tenant_mismatch() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("tenant-A", sample_new_route()).await.expect("create");
        let err = store.get_route("tenant-B", created.id).await.unwrap_err();
        assert!(matches!(err, StoreError::RouteTenantMismatch(_)));
    }

    #[tokio::test]
    async fn cross_tenant_update_and_delete_return_tenant_mismatch() {
        let (store, _tmp) = fresh_store().await;
        let created = store.create_route("tenant-A", sample_new_route()).await.expect("create");
        let err = store
            .update_route(
                "tenant-B",
                created.id,
                NotificationRoutePatch {
                    enabled: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::RouteTenantMismatch(_)));

        let err = store.delete_route("tenant-B", created.id).await.unwrap_err();
        assert!(matches!(err, StoreError::RouteTenantMismatch(_)));
    }

    #[tokio::test]
    async fn list_routes_orders_by_priority_desc_then_created_asc() {
        let (store, _tmp) = fresh_store().await;
        let mut low = sample_new_route();
        low.priority = 10;
        let mut high = sample_new_route();
        high.priority = 100;
        let mut mid = sample_new_route();
        mid.priority = 50;
        let _ = store.create_route("t", low).await.expect("a");
        let _ = store.create_route("t", high).await.expect("b");
        let _ = store.create_route("t", mid).await.expect("c");
        let listed = store.list_routes("t", &ListRoutesFilter::default()).await.expect("list");
        assert_eq!(listed.len(), 3);
        let p: Vec<i32> = listed.iter().map(|r| r.priority).collect();
        assert_eq!(p, vec![100, 50, 10]);
    }
}
