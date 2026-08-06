// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Chat RBAC role-mapping store (M7 Slice 3).
//!
//! Persistent CRUD over the `chat_rbac_mappings` table that maps
//! per-network platform roles (e.g. `"telegram:admin"`,
//! `"slack:workspace_admin"`, …) to AH workspace roles (`"admin"`,
//! `"operator"`, `"viewer"`, `"deny"`).
//!
//! See `specs/Public/External-Conversation-Routing.md` §"RBAC
//! role-mapping framework" for the canonical schema + semantics.
//!
//! ## Default policy
//!
//! Empty table → "every room member can invoke the agent + the agent
//! acts as the workspace's service account". Tenants opt into stricter
//! policies by inserting rows. The policy object that consumes this
//! store lives in `ah-rest-server::chat_rbac` and decides the per-
//! message Allow/Deny outcome.
//!
//! ## Reload-without-bot-restart
//!
//! The policy reads the mappings on every dispatcher call so insertions
//! and deletions take effect on the next inbound — no restart required.
//! Backed by the cheap `org_id+workspace_id+channel_type` index
//! installed by the M7 Slice 1 migration.

use ah_local_db::{Database, dialect::portable_conn};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Any, AnyConnection, Row};
use std::sync::Arc;

/// One row in the `chat_rbac_mappings` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RbacMapping {
    /// Auto-increment primary key (assigned on insert).
    pub id: i64,
    /// Tenant the mapping is scoped to.
    pub org_id: String,
    /// Workspace scope.  `None` means the mapping applies tenant-wide
    /// (matches every workspace under `org_id`); `Some(ws)` scopes
    /// it to that specific workspace.
    pub workspace_id: Option<String>,
    /// Chat-platform identifier this mapping applies to
    /// (`"telegram"`, `"slack"`, …).
    pub channel_type: String,
    /// Platform-side role string (e.g. `"telegram:admin"`,
    /// `"slack:workspace_admin"`, `"discord:role:<id>"`).
    pub platform_role: String,
    /// Resolved AH workspace role: `"admin" | "operator" | "viewer" | "deny"`.
    pub ah_workspace_role: String,
    /// Creation timestamp (RFC3339).
    pub created_at: String,
}

/// Input for [`ChatRbacStore::insert`].
#[derive(Debug, Clone)]
pub struct NewRbacMapping {
    /// Tenant the mapping is scoped to.
    pub org_id: String,
    /// Workspace scope.  `None` = tenant-wide.
    pub workspace_id: Option<String>,
    /// Chat-platform identifier (`"telegram"`, ...).
    pub channel_type: String,
    /// Platform-side role string.
    pub platform_role: String,
    /// Resolved AH workspace role: `"admin" | "operator" | "viewer" | "deny"`.
    pub ah_workspace_role: String,
}

/// Errors returned by [`ChatRbacStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum ChatRbacError {
    /// No row with the given primary key exists.
    #[error("rbac mapping {0} not found")]
    NotFound(i64),
    /// Bubbled up from the DB layer.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// Authenticated tenant-context establishment failed.
    #[error(transparent)]
    LocalDb(#[from] ah_local_db::Error),
    /// A cross-tenant operation was attempted through a request store.
    #[error("{0}")]
    Scope(String),
}

/// CRUD store for chat RBAC mappings.  Cheap to clone (holds an
/// `Arc<Database>`).
#[derive(Clone)]
pub struct ChatRbacStore {
    db: Arc<Database>,
    request_scoped: bool,
}

impl ChatRbacStore {
    /// Construct a new store backed by `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            request_scoped: false,
        }
    }

    /// Construct the request-side store backed by authenticated org context.
    pub fn for_database(db: Arc<Database>) -> Self {
        Self {
            db,
            request_scoped: true,
        }
    }

    /// Construct the explicitly background-scoped policy store.
    pub fn for_background_database(db: Arc<Database>) -> Self {
        Self::new(db)
    }

    async fn begin_tenant_operation(
        &self,
        org_id: &str,
    ) -> Result<sqlx::Transaction<'_, Any>, ChatRbacError> {
        if self.request_scoped {
            Ok(self.db.begin_tenant_tx(org_id).await?)
        } else {
            Ok(self.db.pool().begin().await?)
        }
    }

    async fn begin_worker_operation(&self) -> Result<sqlx::Transaction<'_, Any>, ChatRbacError> {
        if self.request_scoped {
            return Err(ChatRbacError::Scope(
                "cross-tenant chat-RBAC operation refused on request-scoped store".into(),
            ));
        }
        Ok(self.db.pool().begin().await?)
    }

    /// Insert a new mapping row.  Returns the inserted record (re-read
    /// from the DB to surface the autoincrement id portably across the
    /// AnyPool backends).
    pub async fn insert(&self, m: NewRbacMapping) -> Result<RbacMapping, ChatRbacError> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.begin_tenant_operation(&m.org_id).await?;
        sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO chat_rbac_mappings
                (org_id, workspace_id, channel_type, platform_role,
                 ah_workspace_role, created_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        ))
        .bind(&m.org_id)
        .bind(m.workspace_id.as_deref())
        .bind(&m.channel_type)
        .bind(&m.platform_role)
        .bind(&m.ah_workspace_role)
        .bind(&now)
        .execute(tx.as_mut())
        .await?;

        // Re-read the most recently created row for this composite key
        // — matches the pattern used elsewhere in this crate
        // (`ChatBindingStore::upsert`, etc.) to dodge AnyPool's
        // backend-specific last_insert_id semantics.
        let row = sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, org_id, workspace_id, channel_type, platform_role,
                   ah_workspace_role, created_at
            FROM chat_rbac_mappings
            WHERE org_id = ?
              AND (workspace_id = ? OR (workspace_id IS NULL AND ? IS NULL))
              AND channel_type = ?
              AND platform_role = ?
              AND ah_workspace_role = ?
              AND created_at = ?
            ORDER BY id DESC
            LIMIT 1
            "#,
        ))
        .bind(&m.org_id)
        .bind(m.workspace_id.as_deref())
        .bind(m.workspace_id.as_deref())
        .bind(&m.channel_type)
        .bind(&m.platform_role)
        .bind(&m.ah_workspace_role)
        .bind(&now)
        .fetch_one(tx.as_mut())
        .await?;
        let mapping = row_to_mapping(row);
        tx.commit().await?;
        Ok(mapping)
    }

    /// Delete a mapping by primary key.  Returns [`ChatRbacError::NotFound`]
    /// when no row with `id` exists.
    pub async fn delete(&self, id: i64) -> Result<(), ChatRbacError> {
        let mut tx = self.begin_worker_operation().await?;
        self.delete_in_tx(tx.as_mut(), id, None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Request-safe delete constrained by authenticated tenant.
    pub async fn delete_for_tenant(&self, id: i64, org_id: &str) -> Result<(), ChatRbacError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        self.delete_in_tx(tx.as_mut(), id, Some(org_id)).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn delete_in_tx(
        &self,
        conn: &mut AnyConnection,
        id: i64,
        org_id: Option<&str>,
    ) -> Result<(), ChatRbacError> {
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!("DELETE FROM chat_rbac_mappings WHERE id = ?{org_predicate}");
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let res = query.execute(&mut *conn).await?;
        if res.rows_affected() == 0 {
            return Err(ChatRbacError::NotFound(id));
        }
        Ok(())
    }

    /// Fetch one mapping row by primary key.
    pub async fn get_by_id(&self, id: i64) -> Result<Option<RbacMapping>, ChatRbacError> {
        let mut tx = self.begin_worker_operation().await?;
        let mapping = self.get_by_id_in_tx(tx.as_mut(), id, None).await?;
        tx.commit().await?;
        Ok(mapping)
    }

    /// Request-safe primary-key lookup constrained by authenticated tenant.
    pub async fn get_by_id_for_tenant(
        &self,
        id: i64,
        org_id: &str,
    ) -> Result<Option<RbacMapping>, ChatRbacError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let mapping = self.get_by_id_in_tx(tx.as_mut(), id, Some(org_id)).await?;
        tx.commit().await?;
        Ok(mapping)
    }

    /// List all mappings scoped to `(org_id, workspace_id?)`.
    ///
    /// When `workspace_id` is `None`, returns rows where
    /// `workspace_id IS NULL` (tenant-wide mappings).  When
    /// `workspace_id` is `Some(ws)`, returns rows matching that workspace
    /// **or** tenant-wide rows.  Filters by `channel_type` when provided.
    pub async fn list_for_workspace(
        &self,
        org_id: &str,
        workspace_id: Option<&str>,
    ) -> Result<Vec<RbacMapping>, ChatRbacError> {
        self.list_filtered(org_id, workspace_id, None).await
    }

    /// As [`Self::list_for_workspace`] but additionally restricts by
    /// `channel_type` (`"telegram"`, ...).  This is the hot-path used by
    /// the policy object on every dispatcher call.
    pub async fn list_filtered(
        &self,
        org_id: &str,
        workspace_id: Option<&str>,
        channel_type: Option<&str>,
    ) -> Result<Vec<RbacMapping>, ChatRbacError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let rows = if let Some(ws) = workspace_id {
            if let Some(ct) = channel_type {
                sqlx::query(&portable_conn(
                    tx.as_mut(),
                    r#"
                    SELECT id, org_id, workspace_id, channel_type, platform_role,
                           ah_workspace_role, created_at
                    FROM chat_rbac_mappings
                    WHERE org_id = ?
                      AND (workspace_id = ? OR workspace_id IS NULL)
                      AND channel_type = ?
                    ORDER BY id ASC
                    "#,
                ))
                .bind(org_id)
                .bind(ws)
                .bind(ct)
                .fetch_all(tx.as_mut())
                .await?
            } else {
                sqlx::query(&portable_conn(
                    tx.as_mut(),
                    r#"
                    SELECT id, org_id, workspace_id, channel_type, platform_role,
                           ah_workspace_role, created_at
                    FROM chat_rbac_mappings
                    WHERE org_id = ?
                      AND (workspace_id = ? OR workspace_id IS NULL)
                    ORDER BY id ASC
                    "#,
                ))
                .bind(org_id)
                .bind(ws)
                .fetch_all(tx.as_mut())
                .await?
            }
        } else if let Some(ct) = channel_type {
            sqlx::query(&portable_conn(
                tx.as_mut(),
                r#"
                SELECT id, org_id, workspace_id, channel_type, platform_role,
                       ah_workspace_role, created_at
                FROM chat_rbac_mappings
                WHERE org_id = ?
                  AND workspace_id IS NULL
                  AND channel_type = ?
                ORDER BY id ASC
                "#,
            ))
            .bind(org_id)
            .bind(ct)
            .fetch_all(tx.as_mut())
            .await?
        } else {
            sqlx::query(&portable_conn(
                tx.as_mut(),
                r#"
                SELECT id, org_id, workspace_id, channel_type, platform_role,
                       ah_workspace_role, created_at
                FROM chat_rbac_mappings
                WHERE org_id = ?
                  AND workspace_id IS NULL
                ORDER BY id ASC
                "#,
            ))
            .bind(org_id)
            .fetch_all(tx.as_mut())
            .await?
        };

        let mappings = rows.into_iter().map(row_to_mapping).collect();
        tx.commit().await?;
        Ok(mappings)
    }

    async fn get_by_id_in_tx(
        &self,
        conn: &mut AnyConnection,
        id: i64,
        org_id: Option<&str>,
    ) -> Result<Option<RbacMapping>, ChatRbacError> {
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "SELECT id, org_id, workspace_id, channel_type, platform_role, \
                    ah_workspace_role, created_at \
             FROM chat_rbac_mappings WHERE id = ?{org_predicate}"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let row = query.fetch_optional(&mut *conn).await?;
        Ok(row.map(row_to_mapping))
    }
}

fn row_to_mapping(row: sqlx::any::AnyRow) -> RbacMapping {
    RbacMapping {
        id: row.try_get("id").unwrap_or(0),
        org_id: row.try_get("org_id").unwrap_or_default(),
        workspace_id: row.try_get("workspace_id").ok(),
        channel_type: row.try_get("channel_type").unwrap_or_default(),
        platform_role: row.try_get("platform_role").unwrap_or_default(),
        ah_workspace_role: row.try_get("ah_workspace_role").unwrap_or_default(),
        created_at: row.try_get("created_at").unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fresh_db() -> Arc<Database> {
        Arc::new(Database::open_in_memory().await.expect("open db"))
    }

    const TENANT_A: &str = "11111111-1111-1111-1111-111111111111";
    const TENANT_B: &str = "22222222-2222-2222-2222-222222222222";

    /// Insert / get / delete round-trip.
    #[tokio::test(flavor = "multi_thread")]
    async fn rbac_store_crud_round_trip() {
        let db = fresh_db().await;
        let store = ChatRbacStore::new(db);

        // Initially empty.
        let listed = store.list_for_workspace(TENANT_A, Some("ws-1")).await.expect("list empty");
        assert!(listed.is_empty());

        // Insert a workspace-scoped mapping.
        let inserted = store
            .insert(NewRbacMapping {
                org_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("insert");
        assert_ne!(inserted.id, 0);
        assert_eq!(inserted.org_id, TENANT_A);
        assert_eq!(inserted.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(inserted.platform_role, "telegram:admin");
        assert_eq!(inserted.ah_workspace_role, "admin");

        // Fetch by id.
        let fetched = store.get_by_id(inserted.id).await.expect("get").expect("present");
        assert_eq!(fetched.id, inserted.id);
        assert_eq!(fetched.workspace_id.as_deref(), Some("ws-1"));

        // Delete.
        store.delete(inserted.id).await.expect("delete");
        let after = store.get_by_id(inserted.id).await.expect("get").is_none();
        assert!(after);

        // Deleting a missing row.
        let err = store.delete(99_999).await.expect_err("missing");
        assert!(matches!(err, ChatRbacError::NotFound(99_999)));
    }

    /// `list_for_workspace` returns both workspace-scoped AND tenant-wide
    /// rows when a workspace is named, but only tenant-wide rows when
    /// none is supplied.
    #[tokio::test(flavor = "multi_thread")]
    async fn rbac_store_list_scope_resolution() {
        let db = fresh_db().await;
        let store = ChatRbacStore::new(db);

        // Tenant-wide row.
        store
            .insert(NewRbacMapping {
                org_id: TENANT_A.to_string(),
                workspace_id: None,
                channel_type: "telegram".to_string(),
                platform_role: "telegram:member".to_string(),
                ah_workspace_role: "viewer".to_string(),
            })
            .await
            .expect("insert tenant-wide");

        // Workspace-scoped row.
        store
            .insert(NewRbacMapping {
                org_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("insert ws-scoped");

        // Different-workspace row.
        store
            .insert(NewRbacMapping {
                org_id: TENANT_A.to_string(),
                workspace_id: Some("ws-2".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "operator".to_string(),
            })
            .await
            .expect("insert ws-2");

        // ws-1 view: tenant-wide + ws-1, NOT ws-2.
        let ws1 = store.list_for_workspace(TENANT_A, Some("ws-1")).await.expect("list ws-1");
        assert_eq!(ws1.len(), 2);
        let mut roles: Vec<_> = ws1.iter().map(|r| r.platform_role.clone()).collect();
        roles.sort();
        assert_eq!(
            roles,
            vec!["telegram:admin".to_string(), "telegram:member".to_string()]
        );

        // None (tenant-wide only) view: just the tenant-wide row.
        let tw = store.list_for_workspace(TENANT_A, None).await.expect("list tenant-wide");
        assert_eq!(tw.len(), 1);
        assert_eq!(tw[0].platform_role, "telegram:member");
        assert!(tw[0].workspace_id.is_none());

        // Different tenant: empty.
        let other = store.list_for_workspace(TENANT_B, Some("ws-1")).await.expect("list other");
        assert!(other.is_empty());
    }

    /// `list_filtered` with channel_type rejects rows from other networks.
    #[tokio::test(flavor = "multi_thread")]
    async fn rbac_store_list_filtered_by_channel_type() {
        let db = fresh_db().await;
        let store = ChatRbacStore::new(db);

        store
            .insert(NewRbacMapping {
                org_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("telegram row");
        store
            .insert(NewRbacMapping {
                org_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "slack".to_string(),
                platform_role: "slack:workspace_admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("slack row");

        let tg = store
            .list_filtered(TENANT_A, Some("ws-1"), Some("telegram"))
            .await
            .expect("list telegram");
        assert_eq!(tg.len(), 1);
        assert_eq!(tg[0].channel_type, "telegram");

        let sl = store
            .list_filtered(TENANT_A, Some("ws-1"), Some("slack"))
            .await
            .expect("list slack");
        assert_eq!(sl.len(), 1);
        assert_eq!(sl[0].channel_type, "slack");
    }
}
