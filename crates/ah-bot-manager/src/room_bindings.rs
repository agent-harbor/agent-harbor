// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Chat room binding store (network-agnostic).
//!
//! Persistent records that pin a group chat room (Telegram group/super,
//! Slack channel, Discord channel, Teams channel, Zulip stream/topic, ...)
//! to a single Agent Harbor `(org_id, workspace_id)` pair.  Created by
//! the per-network `/connect <token>` (Flow A) handler when someone in
//! the room consumes a WebUI-minted room-token, or by an in-room picker
//! (Flow B, M7 Slice 2) where a privately-bound user selects a workspace
//! from their reachable list.  Read by the dispatcher on every group
//! inbound to resolve the routing target.
//!
//! Backed by the `chat_room_bindings` table — see migration
//! `20260604000001_add_chat_rooms.up.sql`.
//!
//! Crucially, the uniqueness constraint is on
//! `(channel_type, platform_chat_id)` **only** (not including
//! `org_id`) per the spec: a chat room is pinned to exactly one
//! workspace.  This is the structural difference from
//! [`crate::ChatBindingStore`] (per-user bindings), which allows the
//! same platform user to bind to multiple tenants.

use ah_local_db::{Database, dialect::portable_conn};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Any, AnyConnection, Row};
use std::sync::Arc;

/// One row in the `chat_room_bindings` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatRoomBinding {
    /// Auto-increment row id (assigned on insert).
    pub id: i64,
    /// Chat platform identifier (`"telegram"`, `"slack"`, `"discord"`, ...).
    pub channel_type: String,
    /// Platform-side chat id rendered as TEXT for cross-backend portability.
    /// For Telegram this is the group's negative chat id; for Slack the
    /// channel id (`C…`/`G…`/`D…`); for Discord the channel snowflake; etc.
    pub platform_chat_id: String,
    /// UUID of the tenant the workspace lives in.
    pub org_id: String,
    /// Workspace this room is pinned to.
    pub workspace_id: String,
    /// AH user id who authorized the binding.  Flow A: the WebUI-minted
    /// JWT's `issued_to_ah_user_id`.  Flow B: the user whose
    /// `/connect <pick>` established it.  Audit-only — once the binding
    /// is in place subsequent room traffic routes via the bound
    /// workspace, not via this user.
    pub bound_by_ah_user_id: String,
    /// When the binding was created (RFC3339).
    pub bound_at: String,
    /// When the binding was revoked (RFC3339), or `None` while active.
    pub revoked_at: Option<String>,
}

impl ChatRoomBinding {
    /// True when the binding is currently routable (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// Errors returned by [`ChatRoomBindingStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum ChatRoomBindingError {
    /// No room-binding row with the given key exists.
    #[error("room binding for ({channel_type}, {platform_chat_id}) not found")]
    NotFound {
        /// Channel type the lookup was performed against.
        channel_type: String,
        /// Platform chat id the lookup was performed against.
        platform_chat_id: String,
    },
    /// No room-binding row with the given numeric id exists.
    #[error("room binding with id {0} not found")]
    NotFoundById(i64),
    /// Bubbled up from the DB layer.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// Authenticated tenant-context establishment failed.
    #[error(transparent)]
    LocalDb(#[from] ah_local_db::Error),
    /// A cross-tenant dispatcher operation was attempted through a request store.
    #[error("{0}")]
    Scope(String),
}

/// Filter for [`ChatRoomBindingStore::list`].
///
/// All fields are optional.  When all are `None`, every binding is
/// returned — callers that care about access control filter beforehand
/// (typically by `org_id` from the request's [`ah_local_db::TenantContext`]).
#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    /// Restrict to bindings where `bound_by_ah_user_id == this`.
    pub ah_user_id: Option<String>,
    /// Restrict to bindings of one chat platform (`"telegram"`, …).
    pub channel_type: Option<String>,
    /// Restrict to one tenant.
    pub org_id: Option<String>,
    /// Restrict to one workspace.
    pub workspace_id: Option<String>,
}

/// CRUD store for chat room bindings.
///
/// Cheap to clone (holds an `Arc<Database>`).
#[derive(Clone)]
pub struct ChatRoomBindingStore {
    db: Arc<Database>,
    request_scoped: bool,
}

impl ChatRoomBindingStore {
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

    /// Construct the explicitly background-scoped dispatcher store.
    pub fn for_background_database(db: Arc<Database>) -> Self {
        Self::new(db)
    }

    async fn begin_tenant_operation(
        &self,
        org_id: &str,
    ) -> Result<sqlx::Transaction<'_, Any>, ChatRoomBindingError> {
        if self.request_scoped {
            Ok(self.db.begin_tenant_tx(org_id).await?)
        } else {
            Ok(self.db.pool().begin().await?)
        }
    }

    async fn begin_worker_operation(
        &self,
    ) -> Result<sqlx::Transaction<'_, Any>, ChatRoomBindingError> {
        if self.request_scoped {
            return Err(ChatRoomBindingError::Scope(
                "cross-tenant room-binding operation refused on request-scoped store".into(),
            ));
        }
        Ok(self.db.pool().begin().await?)
    }

    /// Create or refresh an active binding for the given room.
    ///
    /// If a row already exists for the same
    /// `(channel_type, platform_chat_id)` — active OR revoked — it is
    /// updated in place: `workspace_id`, `org_id`, and
    /// `bound_by_ah_user_id` are overwritten, `bound_at` is refreshed,
    /// and `revoked_at` is cleared.  This matches the unique-when-active
    /// index — at most one row per room can be active at any time.
    pub async fn upsert(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
        org_id: &str,
        workspace_id: &str,
        bound_by_ah_user_id: &str,
    ) -> Result<ChatRoomBinding, ChatRoomBindingError> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.begin_tenant_operation(org_id).await?;
        // Write first: the lookup below is followed by an UPDATE or INSERT,
        // and a deferred SQLite transaction that read first fails at once
        // with SQLITE_BUSY when another connection holds the write lock
        // (`crate::sqlite_writer`); a `/connect` picker selection then
        // failed while the server's start-up tasks were writing.
        crate::sqlite_writer::take_writer(
            tx.as_mut(),
            "UPDATE chat_room_bindings SET bound_at = bound_at WHERE 1 = 0",
        )
        .await?;

        let existing = sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            SELECT id FROM chat_room_bindings
            WHERE channel_type = ? AND platform_chat_id = ?
            ORDER BY (revoked_at IS NULL) DESC, bound_at DESC
            LIMIT 1
            "#,
        ))
        .bind(channel_type)
        .bind(platform_chat_id)
        .fetch_optional(tx.as_mut())
        .await?;

        if let Some(row) = existing {
            let id: i64 = row.try_get("id").unwrap_or(0);
            sqlx::query(&portable_conn(
                tx.as_mut(),
                r#"
                UPDATE chat_room_bindings
                SET org_id = ?,
                    workspace_id = ?,
                    bound_by_ah_user_id = ?,
                    bound_at = ?,
                    revoked_at = NULL
                WHERE id = ?
                "#,
            ))
            .bind(org_id)
            .bind(workspace_id)
            .bind(bound_by_ah_user_id)
            .bind(&now)
            .bind(id)
            .execute(tx.as_mut())
            .await?;
            let binding = self
                .get_by_id_in_tx(tx.as_mut(), id, Some(org_id))
                .await?
                .ok_or(ChatRoomBindingError::NotFoundById(id))?;
            tx.commit().await?;
            return Ok(binding);
        }

        sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO chat_room_bindings
                (channel_type, platform_chat_id, org_id, workspace_id,
                 bound_by_ah_user_id, bound_at, revoked_at)
            VALUES (?, ?, ?, ?, ?, ?, NULL)
            "#,
        ))
        .bind(channel_type)
        .bind(platform_chat_id)
        .bind(org_id)
        .bind(workspace_id)
        .bind(bound_by_ah_user_id)
        .bind(&now)
        .execute(tx.as_mut())
        .await?;

        let binding = self
            .get_active_in_tx(tx.as_mut(), channel_type, platform_chat_id, Some(org_id))
            .await?
            .ok_or_else(|| ChatRoomBindingError::NotFound {
                channel_type: channel_type.to_string(),
                platform_chat_id: platform_chat_id.to_string(),
            })?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Fetch one binding row by primary key.
    pub async fn get_by_id(
        &self,
        id: i64,
    ) -> Result<Option<ChatRoomBinding>, ChatRoomBindingError> {
        let mut tx = self.begin_worker_operation().await?;
        let binding = self.get_by_id_in_tx(tx.as_mut(), id, None).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Request-safe primary-key lookup constrained by authenticated tenant.
    pub async fn get_by_id_for_tenant(
        &self,
        id: i64,
        org_id: &str,
    ) -> Result<Option<ChatRoomBinding>, ChatRoomBindingError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let binding = self.get_by_id_in_tx(tx.as_mut(), id, Some(org_id)).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Fetch the most-recent binding for the given
    /// `(channel_type, platform_chat_id)`, preferring an active row when
    /// one exists.  Returns `Ok(None)` when no row exists.  Callers that
    /// route dispatcher traffic must check `is_active()` on the returned
    /// row.
    pub async fn get_active(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
    ) -> Result<Option<ChatRoomBinding>, ChatRoomBindingError> {
        let mut tx = self.begin_worker_operation().await?;
        let binding =
            self.get_active_in_tx(tx.as_mut(), channel_type, platform_chat_id, None).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Request-safe room lookup constrained by authenticated tenant.
    pub async fn get_active_for_tenant(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
        org_id: &str,
    ) -> Result<Option<ChatRoomBinding>, ChatRoomBindingError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let binding = self
            .get_active_in_tx(tx.as_mut(), channel_type, platform_chat_id, Some(org_id))
            .await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// List bindings matching all populated filter fields.  Ordered by
    /// `bound_at ASC, id ASC` for stable test output.
    pub async fn list(
        &self,
        filter: ListFilter,
    ) -> Result<Vec<ChatRoomBinding>, ChatRoomBindingError> {
        let mut tx = if let Some(org_id) = filter.org_id.as_deref() {
            self.begin_tenant_operation(org_id).await?
        } else {
            self.begin_worker_operation().await?
        };
        // sqlx::Any doesn't support dynamic optional binds trivially;
        // build the query explicitly per filter combination.  We compose
        // the predicate string, then bind each present parameter in
        // declaration order.
        let mut conditions: Vec<&'static str> = Vec::new();
        if filter.ah_user_id.is_some() {
            conditions.push("bound_by_ah_user_id = ?");
        }
        if filter.channel_type.is_some() {
            conditions.push("channel_type = ?");
        }
        if filter.org_id.is_some() {
            conditions.push("org_id = ?");
        }
        if filter.workspace_id.is_some() {
            conditions.push("workspace_id = ?");
        }

        let mut sql = String::from(
            "SELECT id, channel_type, platform_chat_id, org_id, workspace_id, \
             bound_by_ah_user_id, bound_at, revoked_at FROM chat_room_bindings",
        );
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY bound_at ASC, id ASC");

        let sql = portable_conn(tx.as_mut(), &sql);
        let mut query = sqlx::query(&sql);
        if let Some(v) = filter.ah_user_id.as_deref() {
            query = query.bind(v);
        }
        if let Some(v) = filter.channel_type.as_deref() {
            query = query.bind(v);
        }
        if let Some(v) = filter.org_id.as_deref() {
            query = query.bind(v);
        }
        if let Some(v) = filter.workspace_id.as_deref() {
            query = query.bind(v);
        }

        let rows = query.fetch_all(tx.as_mut()).await?;
        let bindings = rows.into_iter().map(row_to_binding).collect();
        tx.commit().await?;
        Ok(bindings)
    }

    /// Mark a binding revoked by composite key.  Returns the updated
    /// row.  Idempotent — revoking an already-revoked row is a no-op.
    pub async fn revoke(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
    ) -> Result<ChatRoomBinding, ChatRoomBindingError> {
        let mut tx = self.begin_worker_operation().await?;
        let binding = self.revoke_in_tx(tx.as_mut(), channel_type, platform_chat_id, None).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Request-safe revoke constrained by authenticated tenant.
    pub async fn revoke_for_tenant(
        &self,
        channel_type: &str,
        platform_chat_id: &str,
        org_id: &str,
    ) -> Result<ChatRoomBinding, ChatRoomBindingError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let binding = self
            .revoke_in_tx(tx.as_mut(), channel_type, platform_chat_id, Some(org_id))
            .await?;
        tx.commit().await?;
        Ok(binding)
    }

    async fn revoke_in_tx(
        &self,
        conn: &mut AnyConnection,
        channel_type: &str,
        platform_chat_id: &str,
        org_id: Option<&str>,
    ) -> Result<ChatRoomBinding, ChatRoomBindingError> {
        let now = Utc::now().to_rfc3339();
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "UPDATE chat_room_bindings SET revoked_at = COALESCE(revoked_at, ?) \
             WHERE channel_type = ? AND platform_chat_id = ?{org_predicate}"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(&now).bind(channel_type).bind(platform_chat_id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *conn).await?;
        if result.rows_affected() == 0 {
            return Err(ChatRoomBindingError::NotFound {
                channel_type: channel_type.to_string(),
                platform_chat_id: platform_chat_id.to_string(),
            });
        }
        self.get_active_in_tx(conn, channel_type, platform_chat_id, org_id)
            .await?
            .ok_or_else(|| ChatRoomBindingError::NotFound {
                channel_type: channel_type.to_string(),
                platform_chat_id: platform_chat_id.to_string(),
            })
    }

    /// Mark a binding revoked by primary key.  Returns the updated row.
    /// Idempotent.
    pub async fn revoke_by_id(&self, id: i64) -> Result<ChatRoomBinding, ChatRoomBindingError> {
        let mut tx = self.begin_worker_operation().await?;
        let binding = self.revoke_by_id_in_tx(tx.as_mut(), id, None).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Request-safe primary-key revoke constrained by authenticated tenant.
    pub async fn revoke_by_id_for_tenant(
        &self,
        id: i64,
        org_id: &str,
    ) -> Result<ChatRoomBinding, ChatRoomBindingError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let binding = self.revoke_by_id_in_tx(tx.as_mut(), id, Some(org_id)).await?;
        tx.commit().await?;
        Ok(binding)
    }

    async fn revoke_by_id_in_tx(
        &self,
        conn: &mut AnyConnection,
        id: i64,
        org_id: Option<&str>,
    ) -> Result<ChatRoomBinding, ChatRoomBindingError> {
        let now = Utc::now().to_rfc3339();
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "UPDATE chat_room_bindings SET revoked_at = COALESCE(revoked_at, ?) \
             WHERE id = ?{org_predicate}"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(&now).bind(id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *conn).await?;
        if result.rows_affected() == 0 {
            return Err(ChatRoomBindingError::NotFoundById(id));
        }
        self.get_by_id_in_tx(conn, id, org_id)
            .await?
            .ok_or(ChatRoomBindingError::NotFoundById(id))
    }

    async fn get_by_id_in_tx(
        &self,
        conn: &mut AnyConnection,
        id: i64,
        org_id: Option<&str>,
    ) -> Result<Option<ChatRoomBinding>, ChatRoomBindingError> {
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "SELECT id, channel_type, platform_chat_id, org_id, workspace_id, \
                    bound_by_ah_user_id, bound_at, revoked_at \
             FROM chat_room_bindings WHERE id = ?{org_predicate}"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let row = query.fetch_optional(&mut *conn).await?;
        Ok(row.map(row_to_binding))
    }

    async fn get_active_in_tx(
        &self,
        conn: &mut AnyConnection,
        channel_type: &str,
        platform_chat_id: &str,
        org_id: Option<&str>,
    ) -> Result<Option<ChatRoomBinding>, ChatRoomBindingError> {
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "SELECT id, channel_type, platform_chat_id, org_id, workspace_id, \
                    bound_by_ah_user_id, bound_at, revoked_at \
             FROM chat_room_bindings \
             WHERE channel_type = ? AND platform_chat_id = ?{org_predicate} \
             ORDER BY (revoked_at IS NULL) DESC, bound_at DESC LIMIT 1"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(channel_type).bind(platform_chat_id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let row = query.fetch_optional(&mut *conn).await?;
        Ok(row.map(row_to_binding))
    }
}

fn row_to_binding(row: sqlx::any::AnyRow) -> ChatRoomBinding {
    ChatRoomBinding {
        id: row.try_get("id").unwrap_or(0),
        channel_type: row.try_get("channel_type").unwrap_or_default(),
        platform_chat_id: row.try_get("platform_chat_id").unwrap_or_default(),
        org_id: row.try_get("org_id").unwrap_or_default(),
        workspace_id: row.try_get("workspace_id").unwrap_or_default(),
        bound_by_ah_user_id: row.try_get("bound_by_ah_user_id").unwrap_or_default(),
        bound_at: row.try_get("bound_at").unwrap_or_default(),
        revoked_at: row.try_get("revoked_at").ok(),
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

    /// CRUD + revoke round-trip for [`ChatRoomBindingStore`].
    #[tokio::test(flavor = "multi_thread")]
    async fn room_binding_store_crud_round_trip() {
        let db = fresh_db().await;
        let store = ChatRoomBindingStore::new(db);

        // Initially empty.
        let listed = store.list(ListFilter::default()).await.expect("list");
        assert!(listed.is_empty(), "no bindings yet");

        // Upsert a fresh binding.
        let binding = store
            .upsert("telegram", "-100200300", TENANT_A, "ws-1", "user-a")
            .await
            .expect("upsert");
        assert_eq!(binding.channel_type, "telegram");
        assert_eq!(binding.platform_chat_id, "-100200300");
        assert_eq!(binding.org_id, TENANT_A);
        assert_eq!(binding.workspace_id, "ws-1");
        assert_eq!(binding.bound_by_ah_user_id, "user-a");
        assert!(binding.is_active());

        // get_active surfaces it.
        let got = store.get_active("telegram", "-100200300").await.expect("get").expect("present");
        assert_eq!(got.workspace_id, "ws-1");

        // get_by_id surfaces it.
        let by_id = store.get_by_id(got.id).await.expect("get by id").expect("present");
        assert_eq!(by_id.id, got.id);
        assert_eq!(by_id.workspace_id, "ws-1");

        // Filter: by workspace.
        let by_ws = store
            .list(ListFilter {
                workspace_id: Some("ws-1".to_string()),
                ..Default::default()
            })
            .await
            .expect("list by workspace");
        assert_eq!(by_ws.len(), 1);
        assert_eq!(by_ws[0].workspace_id, "ws-1");

        // Filter: by tenant.
        let by_tenant = store
            .list(ListFilter {
                org_id: Some(TENANT_A.to_string()),
                ..Default::default()
            })
            .await
            .expect("list by tenant");
        assert_eq!(by_tenant.len(), 1);

        // Filter: by ah_user_id.
        let by_user = store
            .list(ListFilter {
                ah_user_id: Some("user-a".to_string()),
                ..Default::default()
            })
            .await
            .expect("list by user");
        assert_eq!(by_user.len(), 1);

        // Revoke marks revoked_at; row is preserved.
        let revoked = store.revoke("telegram", "-100200300").await.expect("revoke");
        assert!(!revoked.is_active());
        assert!(revoked.revoked_at.is_some());

        // Listing after revoke still returns the row.
        let listed = store.list(ListFilter::default()).await.expect("list");
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].is_active());

        // Revoking a missing room returns NotFound.
        let err = store.revoke("telegram", "-999").await.expect_err("missing");
        assert!(matches!(err, ChatRoomBindingError::NotFound { .. }));

        // revoke_by_id on a missing id returns NotFoundById.
        let err = store.revoke_by_id(99_999).await.expect_err("missing id");
        assert!(matches!(err, ChatRoomBindingError::NotFoundById(_)));
    }

    /// Upsert on a revoked row reactivates it with the new workspace/tenant.
    #[tokio::test(flavor = "multi_thread")]
    async fn room_binding_store_reactivates_revoked_row() {
        let db = fresh_db().await;
        let store = ChatRoomBindingStore::new(db);

        // Initial bind.
        store
            .upsert("telegram", "-42", TENANT_A, "ws-1", "user-a")
            .await
            .expect("first bind");
        // Revoke.
        store.revoke("telegram", "-42").await.expect("revoke");
        let after_revoke = store.get_active("telegram", "-42").await.expect("get").expect("row");
        assert!(!after_revoke.is_active());

        // Rebind to a DIFFERENT workspace — the same row reactivates with
        // the new pinning (room-to-workspace mapping is 1:1).
        let rebind = store
            .upsert("telegram", "-42", TENANT_B, "ws-2", "user-b")
            .await
            .expect("rebind");
        assert!(rebind.is_active());
        assert_eq!(rebind.org_id, TENANT_B);
        assert_eq!(rebind.workspace_id, "ws-2");
        assert_eq!(rebind.bound_by_ah_user_id, "user-b");

        // Only one row total.
        let all = store.list(ListFilter::default()).await.expect("list");
        assert_eq!(all.len(), 1);
    }

    /// The unique-when-active index forbids two ACTIVE rows for the same
    /// `(channel_type, platform_chat_id)`.
    #[tokio::test(flavor = "multi_thread")]
    async fn room_binding_store_unique_when_active_enforced() {
        let db = fresh_db().await;
        let store = ChatRoomBindingStore::new(db);

        // First bind.
        store
            .upsert("telegram", "-7", TENANT_A, "ws-1", "user-a")
            .await
            .expect("first bind");

        // Manually attempt a second INSERT for the same key — this MUST
        // fail because of the unique-when-active partial index.  We use
        // raw sqlx here because `upsert` would happily reactivate the
        // existing row instead of triggering the constraint.
        let now = Utc::now().to_rfc3339();
        let result = sqlx::query(
            r#"
            INSERT INTO chat_room_bindings
                (channel_type, platform_chat_id, org_id, workspace_id,
                 bound_by_ah_user_id, bound_at, revoked_at)
            VALUES (?, ?, ?, ?, ?, ?, NULL)
            "#,
        )
        .bind("telegram")
        .bind("-7")
        .bind(TENANT_B)
        .bind("ws-2")
        .bind("user-b")
        .bind(&now)
        .execute(store.db.pool())
        .await;
        assert!(
            result.is_err(),
            "second active row for same (channel_type, platform_chat_id) must violate unique index, got: {:?}",
            result
        );

        // Now revoke and the second insert should succeed (because the
        // partial index excludes revoked rows).
        store.revoke("telegram", "-7").await.expect("revoke");
        let result = sqlx::query(
            r#"
            INSERT INTO chat_room_bindings
                (channel_type, platform_chat_id, org_id, workspace_id,
                 bound_by_ah_user_id, bound_at, revoked_at)
            VALUES (?, ?, ?, ?, ?, ?, NULL)
            "#,
        )
        .bind("telegram")
        .bind("-7")
        .bind(TENANT_B)
        .bind("ws-2")
        .bind("user-b")
        .bind(&now)
        .execute(store.db.pool())
        .await;
        assert!(
            result.is_ok(),
            "after revoke, a fresh active row should be allowed, got: {:?}",
            result
        );
    }

    /// Cross-room: distinct `(channel_type, platform_chat_id)` rows are
    /// independent and a workspace can host multiple rooms.
    #[tokio::test(flavor = "multi_thread")]
    async fn room_binding_store_multiple_rooms_per_workspace() {
        let db = fresh_db().await;
        let store = ChatRoomBindingStore::new(db);

        store
            .upsert("telegram", "-100", TENANT_A, "ws-1", "user-a")
            .await
            .expect("room 1");
        store
            .upsert("telegram", "-200", TENANT_A, "ws-1", "user-a")
            .await
            .expect("room 2");
        store
            .upsert("telegram", "-300", TENANT_A, "ws-2", "user-a")
            .await
            .expect("room 3");

        let ws1 = store
            .list(ListFilter {
                workspace_id: Some("ws-1".to_string()),
                ..Default::default()
            })
            .await
            .expect("list ws-1");
        assert_eq!(ws1.len(), 2);
        let mut chats: Vec<_> = ws1.iter().map(|b| b.platform_chat_id.clone()).collect();
        chats.sort();
        assert_eq!(chats, vec!["-100".to_string(), "-200".to_string()]);

        let ws2 = store
            .list(ListFilter {
                workspace_id: Some("ws-2".to_string()),
                ..Default::default()
            })
            .await
            .expect("list ws-2");
        assert_eq!(ws2.len(), 1);
        assert_eq!(ws2[0].platform_chat_id, "-300");
    }
    /// specs/State-Persistence.md, "A transaction that will write must write
    /// first": the room-binding upsert takes the SQLite writer with its first statement, so a
    /// concurrent writer that commits while it waits delays it instead of
    /// failing it with SQLITE_BUSY (a deferred transaction that read first
    /// could not be promoted once that commit landed).
    #[tokio::test(flavor = "multi_thread")]
    async fn upsert_waits_for_a_concurrent_sqlite_writer() {
        use crate::sqlite_writer::test_support::{file_db, hold_writer, release_later};
        let dir = tempfile::tempdir().expect("temp dir");
        let db = file_db(&dir).await;
        let store = ChatRoomBindingStore::new(Arc::clone(&db));
        let blocker = hold_writer(&db, "CREATE TABLE writer_first_probe (x INTEGER)").await;
        let (bound, ()) = tokio::join!(
            store.upsert("telegram", "-100200300", TENANT_A, "ws-1", "user-a"),
            release_later(blocker)
        );
        let bound = bound.unwrap_or_else(|error| {
            panic!("a write-first upsert must wait for the active writer: {error}")
        });
        assert_eq!(bound.workspace_id, "ws-1");
    }
}
