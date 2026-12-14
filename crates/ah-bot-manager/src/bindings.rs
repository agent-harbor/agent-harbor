// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Chat user binding store (network-agnostic).
//!
//! Persistent records that map a chat-network user (Telegram, Slack,
//! Discord, ...) to an Agent Harbor tenant and user.  Created by the
//! per-network `/start <token>` handler when a user taps an onboarding
//! deep link, read by the dispatcher to route inbound messages, and
//! (soft-)revoked via the `DELETE /api/v1/chat/bindings/{id}` REST
//! endpoint.
//!
//! Backed by the `chat_user_bindings` table (see migration
//! `20260601000002_add_chat_bindings.up.sql`).
//!
//! # M6 (network-agnostic refactor)
//!
//! Renamed from `TelegramBindingStore` and reshaped to carry an explicit
//! `channel_type` column so the same table supports every chat platform.
//! Methods accept `channel_type: &str` and the rows are keyed by the
//! compound `(channel_type, platform_user_id)` rather than a Telegram-
//! specific user id.  See `External-Conversation-Routing.md` for the
//! migration plan; concrete adapters land per network in M7+.
//!
//! Also includes [`DbJtiSeenSet`] — a persistent [`crate::JtiSeenSet`]
//! backed by the companion `start_token_uses` table.  Use this in
//! production deployments so a worker restart does not lose the
//! replay-defense state.

use ah_local_db::{Database, dialect::portable_conn};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Any, AnyConnection, Row};
use std::sync::Arc;

use crate::start_token::{JtiSeenSet, StartTokenError};

/// One row in the `chat_user_bindings` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatUserBinding {
    /// Auto-increment row id (assigned on insert).
    pub id: i64,
    /// Chat platform identifier (`"telegram"`, `"slack"`, `"discord"`, ...).
    pub channel_type: String,
    /// Platform-side user id rendered as TEXT for cross-backend portability.
    pub platform_user_id: String,
    /// Platform-side chat id (the private chat between the user and the bot).
    pub platform_chat_id: String,
    /// UUID of the tenant this user belongs to.
    pub org_id: String,
    /// AH user id this binding belongs to.
    pub ah_user_id: String,
    /// When the binding was created (RFC3339).
    pub bound_at: String,
    /// When the binding was revoked (RFC3339), or `None` while active.
    pub revoked_at: Option<String>,
    /// Last time the dispatcher saw inbound traffic from this user, or
    /// `None` if never (just bound).
    pub last_seen_at: Option<String>,
    /// Email-Channel M2: RFC 3339 timestamp set when the bounce handler
    /// detects a hard bounce (or a complaint feedback loop) for this
    /// user's address.  The dispatcher's outbound suppression path
    /// consults this column before invoking
    /// [`crate::EmailApiClient::send_message`] — set means "skip
    /// outbound sends to this address".  Set via
    /// [`ChatBindingStore::mark_delivery_failed`] and reset (cleared)
    /// only by an admin un-suppress action (M3+).
    #[serde(default)]
    pub delivery_failed_at: Option<String>,
}

impl ChatUserBinding {
    /// True when the binding is currently routable (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// CRUD store for chat user bindings (network-agnostic).
///
/// Cheap to clone (holds an `Arc<Database>`).
#[derive(Clone)]
pub struct ChatBindingStore {
    db: Arc<Database>,
    request_scoped: bool,
}

/// Errors returned by [`ChatBindingStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum ChatBindingError {
    /// No binding row with the given key exists.
    #[error("binding for ({channel_type}, {platform_user_id}) not found")]
    NotFound {
        /// Channel type the lookup was performed against.
        channel_type: String,
        /// Platform user id the lookup was performed against.
        platform_user_id: String,
    },
    /// No binding row with the given numeric id exists.
    #[error("binding with id {0} not found")]
    NotFoundById(i64),
    /// Bubbled up from the DB layer.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// Authenticated tenant-context establishment failed.
    #[error(transparent)]
    LocalDb(#[from] ah_local_db::Error),
    /// A cross-tenant dispatcher operation was attempted through the
    /// request-side store.
    #[error("{0}")]
    Scope(String),
}

impl ChatBindingStore {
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
    ) -> Result<sqlx::Transaction<'_, Any>, ChatBindingError> {
        if self.request_scoped {
            Ok(self.db.begin_tenant_tx(org_id).await?)
        } else {
            Ok(self.db.pool().begin().await?)
        }
    }

    async fn begin_worker_operation(&self) -> Result<sqlx::Transaction<'_, Any>, ChatBindingError> {
        if self.request_scoped {
            return Err(ChatBindingError::Scope(
                "cross-tenant chat-binding operation refused on request-scoped store".into(),
            ));
        }
        Ok(self.db.pool().begin().await?)
    }

    /// Create or refresh an active binding for the given user.
    ///
    /// If an active row already exists for the same
    /// `(channel_type, platform_user_id, org_id)`, its
    /// `platform_chat_id` and `ah_user_id` are refreshed and the row is
    /// returned.  A revoked row in the same triple is reactivated.
    /// Otherwise a fresh row is inserted.
    pub async fn upsert(
        &self,
        channel_type: &str,
        platform_user_id: &str,
        platform_chat_id: &str,
        org_id: &str,
        ah_user_id: &str,
    ) -> Result<ChatUserBinding, ChatBindingError> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.begin_tenant_operation(org_id).await?;
        // Write first: the lookup below is followed by an UPDATE or INSERT,
        // and a deferred SQLite transaction that read first fails at once
        // with SQLITE_BUSY when another connection holds the write lock
        // (`crate::sqlite_writer`).
        crate::sqlite_writer::take_writer(
            tx.as_mut(),
            "UPDATE chat_user_bindings SET bound_at = bound_at WHERE 1 = 0",
        )
        .await?;

        // Look up any existing row (active OR revoked) for the same
        // (channel_type, platform_user_id, org_id) tuple.  The
        // unique-when-active index keeps at most one active row, but
        // historical revoked rows may coexist; we update the most-
        // recent one (by bound_at) when present.
        let existing = sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            SELECT id FROM chat_user_bindings
            WHERE channel_type = ? AND platform_user_id = ? AND org_id = ?
            ORDER BY (revoked_at IS NULL) DESC, bound_at DESC
            LIMIT 1
            "#,
        ))
        .bind(channel_type)
        .bind(platform_user_id)
        .bind(org_id)
        .fetch_optional(tx.as_mut())
        .await?;

        if let Some(row) = existing {
            let id: i64 = row.try_get("id").unwrap_or(0);
            sqlx::query(&portable_conn(
                tx.as_mut(),
                r#"
                UPDATE chat_user_bindings
                SET platform_chat_id = ?,
                    ah_user_id = ?,
                    bound_at = ?,
                    revoked_at = NULL
                WHERE id = ?
                "#,
            ))
            .bind(platform_chat_id)
            .bind(ah_user_id)
            .bind(&now)
            .bind(id)
            .execute(tx.as_mut())
            .await?;
            let binding = self
                .get_by_id_in_tx(tx.as_mut(), id, Some(org_id))
                .await?
                .ok_or(ChatBindingError::NotFoundById(id))?;
            tx.commit().await?;
            return Ok(binding);
        }

        sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO chat_user_bindings
                (channel_type, platform_user_id, platform_chat_id, org_id, ah_user_id,
                 bound_at, revoked_at, last_seen_at)
            VALUES (?, ?, ?, ?, ?, ?, NULL, NULL)
            "#,
        ))
        .bind(channel_type)
        .bind(platform_user_id)
        .bind(platform_chat_id)
        .bind(org_id)
        .bind(ah_user_id)
        .bind(&now)
        .execute(tx.as_mut())
        .await?;

        // SQLite returns the inserted id via last_insert_rowid().  Re-
        // query by composite key to surface the row uniformly.
        let binding = self
            .get_active_in_tx(tx.as_mut(), channel_type, platform_user_id, Some(org_id))
            .await?
            .ok_or_else(|| ChatBindingError::NotFound {
                channel_type: channel_type.to_string(),
                platform_user_id: platform_user_id.to_string(),
            })?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Fetch one binding row by primary key.
    pub async fn get_by_id(&self, id: i64) -> Result<Option<ChatUserBinding>, ChatBindingError> {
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
    ) -> Result<Option<ChatUserBinding>, ChatBindingError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let binding = self.get_by_id_in_tx(tx.as_mut(), id, Some(org_id)).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Fetch the most-recent active binding for the given
    /// `(channel_type, platform_user_id)`, falling back to the most-
    /// recent revoked row when none active.  Returns `Ok(None)` when
    /// no row exists.  Callers that route dispatcher traffic must
    /// check `is_active()` on the returned row.
    pub async fn get_active(
        &self,
        channel_type: &str,
        platform_user_id: &str,
    ) -> Result<Option<ChatUserBinding>, ChatBindingError> {
        let mut tx = self.begin_worker_operation().await?;
        let binding =
            self.get_active_in_tx(tx.as_mut(), channel_type, platform_user_id, None).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Request-safe active lookup constrained by authenticated tenant.
    pub async fn get_active_for_tenant(
        &self,
        channel_type: &str,
        platform_user_id: &str,
        org_id: &str,
    ) -> Result<Option<ChatUserBinding>, ChatBindingError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let binding = self
            .get_active_in_tx(tx.as_mut(), channel_type, platform_user_id, Some(org_id))
            .await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// List every binding belonging to one AH user (across both active
    /// and revoked rows).  Optionally filter by `channel_type` and/or
    /// `org_id`.  Ordered by `bound_at` ASC for stable test output.
    pub async fn list_for_user(
        &self,
        ah_user_id: &str,
        channel_type: Option<&str>,
        org_id: Option<&str>,
    ) -> Result<Vec<ChatUserBinding>, ChatBindingError> {
        let mut tx = if let Some(org_id) = org_id {
            self.begin_tenant_operation(org_id).await?
        } else {
            self.begin_worker_operation().await?
        };
        let mut conditions = vec!["ah_user_id = ?"];
        if channel_type.is_some() {
            conditions.push("channel_type = ?");
        }
        if org_id.is_some() {
            conditions.push("org_id = ?");
        }
        let template = format!(
            "SELECT id, channel_type, platform_user_id, platform_chat_id, org_id, ah_user_id, \
                    bound_at, revoked_at, last_seen_at, delivery_failed_at \
             FROM chat_user_bindings WHERE {} ORDER BY bound_at ASC, id ASC",
            conditions.join(" AND ")
        );
        let sql = portable_conn(tx.as_mut(), &template);
        let mut query = sqlx::query(&sql).bind(ah_user_id);
        if let Some(channel_type) = channel_type {
            query = query.bind(channel_type);
        }
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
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
        platform_user_id: &str,
    ) -> Result<ChatUserBinding, ChatBindingError> {
        let mut tx = self.begin_worker_operation().await?;
        let binding = self.revoke_in_tx(tx.as_mut(), channel_type, platform_user_id, None).await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// Request-safe revoke constrained by authenticated tenant.
    pub async fn revoke_for_tenant(
        &self,
        channel_type: &str,
        platform_user_id: &str,
        org_id: &str,
    ) -> Result<ChatUserBinding, ChatBindingError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let binding = self
            .revoke_in_tx(tx.as_mut(), channel_type, platform_user_id, Some(org_id))
            .await?;
        tx.commit().await?;
        Ok(binding)
    }

    async fn revoke_in_tx(
        &self,
        conn: &mut AnyConnection,
        channel_type: &str,
        platform_user_id: &str,
        org_id: Option<&str>,
    ) -> Result<ChatUserBinding, ChatBindingError> {
        let now = Utc::now().to_rfc3339();
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "UPDATE chat_user_bindings \
             SET revoked_at = COALESCE(revoked_at, ?) \
             WHERE channel_type = ? AND platform_user_id = ?{org_predicate}"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(&now).bind(channel_type).bind(platform_user_id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *conn).await?;
        if result.rows_affected() == 0 {
            return Err(ChatBindingError::NotFound {
                channel_type: channel_type.to_string(),
                platform_user_id: platform_user_id.to_string(),
            });
        }
        self.get_active_in_tx(conn, channel_type, platform_user_id, org_id)
            .await?
            .ok_or_else(|| ChatBindingError::NotFound {
                channel_type: channel_type.to_string(),
                platform_user_id: platform_user_id.to_string(),
            })
    }

    /// Mark a binding revoked by primary key.  Returns the updated
    /// row.  Idempotent.
    pub async fn revoke_by_id(&self, id: i64) -> Result<ChatUserBinding, ChatBindingError> {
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
    ) -> Result<ChatUserBinding, ChatBindingError> {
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
    ) -> Result<ChatUserBinding, ChatBindingError> {
        let now = Utc::now().to_rfc3339();
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "UPDATE chat_user_bindings SET revoked_at = COALESCE(revoked_at, ?) \
             WHERE id = ?{org_predicate}"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(&now).bind(id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let result = query.execute(&mut *conn).await?;
        if result.rows_affected() == 0 {
            return Err(ChatBindingError::NotFoundById(id));
        }
        self.get_by_id_in_tx(conn, id, org_id)
            .await?
            .ok_or(ChatBindingError::NotFoundById(id))
    }

    /// Email-Channel M2: set `delivery_failed_at` on the active binding
    /// row for `(channel_type, platform_user_id)` of the tenant `org_id`.
    /// Used by the bounce parser to record hard bounces so the dispatcher's
    /// outbound path can suppress subsequent sends to the failed address.
    ///
    /// Scoped to `org_id` — the tenant of the mailbox the bounce arrived at —
    /// because a bounce is evidence about one tenant's mail only: a report
    /// one organization's mailbox accepts must not silence another
    /// organization's binding of the same address.
    ///
    /// Idempotent: re-marking an already-failed row updates the
    /// timestamp to the most recent bounce.  Best-effort: a missing row
    /// returns Ok (the bounce predates the bind, which is normal during
    /// onboarding) with no row inserted.
    pub async fn mark_delivery_failed(
        &self,
        channel_type: &str,
        platform_user_id: &str,
        org_id: &str,
    ) -> Result<(), ChatBindingError> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.begin_tenant_operation(org_id).await?;
        sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            UPDATE chat_user_bindings
            SET delivery_failed_at = ?
            WHERE channel_type = ? AND platform_user_id = ? AND org_id = ?
              AND revoked_at IS NULL
            "#,
        ))
        .bind(&now)
        .bind(channel_type)
        .bind(platform_user_id)
        .bind(org_id)
        .execute(tx.as_mut())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Bump `last_seen_at` to now on the active row for the given
    /// (channel_type, platform_user_id).  Best-effort: missing rows
    /// return Ok.
    pub async fn mark_seen(
        &self,
        channel_type: &str,
        platform_user_id: &str,
    ) -> Result<(), ChatBindingError> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.begin_worker_operation().await?;
        sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            UPDATE chat_user_bindings
            SET last_seen_at = ?
            WHERE channel_type = ? AND platform_user_id = ? AND revoked_at IS NULL
            "#,
        ))
        .bind(&now)
        .bind(channel_type)
        .bind(platform_user_id)
        .execute(tx.as_mut())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn get_by_id_in_tx(
        &self,
        conn: &mut AnyConnection,
        id: i64,
        org_id: Option<&str>,
    ) -> Result<Option<ChatUserBinding>, ChatBindingError> {
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "SELECT id, channel_type, platform_user_id, platform_chat_id, org_id, ah_user_id, \
                    bound_at, revoked_at, last_seen_at, delivery_failed_at \
             FROM chat_user_bindings WHERE id = ?{org_predicate}"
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
        platform_user_id: &str,
        org_id: Option<&str>,
    ) -> Result<Option<ChatUserBinding>, ChatBindingError> {
        let org_predicate = if org_id.is_some() {
            " AND org_id = ?"
        } else {
            ""
        };
        let template = format!(
            "SELECT id, channel_type, platform_user_id, platform_chat_id, org_id, ah_user_id, \
                    bound_at, revoked_at, last_seen_at, delivery_failed_at \
             FROM chat_user_bindings \
             WHERE channel_type = ? AND platform_user_id = ?{org_predicate} \
             ORDER BY (revoked_at IS NULL) DESC, bound_at DESC LIMIT 1"
        );
        let sql = portable_conn(conn, &template);
        let mut query = sqlx::query(&sql).bind(channel_type).bind(platform_user_id);
        if let Some(org_id) = org_id {
            query = query.bind(org_id);
        }
        let row = query.fetch_optional(&mut *conn).await?;
        Ok(row.map(row_to_binding))
    }
}

fn row_to_binding(row: sqlx::any::AnyRow) -> ChatUserBinding {
    ChatUserBinding {
        id: row.try_get("id").unwrap_or(0),
        channel_type: row.try_get("channel_type").unwrap_or_default(),
        platform_user_id: row.try_get("platform_user_id").unwrap_or_default(),
        platform_chat_id: row.try_get("platform_chat_id").unwrap_or_default(),
        org_id: row.try_get("org_id").unwrap_or_default(),
        ah_user_id: row.try_get("ah_user_id").unwrap_or_default(),
        bound_at: row.try_get("bound_at").unwrap_or_default(),
        revoked_at: row.try_get("revoked_at").ok(),
        last_seen_at: row.try_get("last_seen_at").ok(),
        delivery_failed_at: row.try_get("delivery_failed_at").ok(),
    }
}

/// Persistent [`JtiSeenSet`] backed by the `start_token_uses` table.
///
/// Each `mark_used` is one INSERT.  Uniqueness on `jti` is enforced by
/// the table's primary key, so replay attempts surface as a
/// constraint-violation error and the trait returns `Ok(false)`.
#[derive(Clone)]
pub struct DbJtiSeenSet {
    db: Arc<Database>,
}

impl DbJtiSeenSet {
    /// Construct a new persistent seen-set.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    async fn try_insert(&self, jti: &str) -> Result<bool, sqlx::Error> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.db.pool().begin().await?;
        let res = sqlx::query(&portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO start_token_uses (jti, consumed_at)
            VALUES (?, ?)
            ON CONFLICT(jti) DO NOTHING
            "#,
        ))
        .bind(jti)
        .bind(&now)
        .execute(tx.as_mut())
        .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }
}

impl JtiSeenSet for DbJtiSeenSet {
    fn mark_used(&self, jti: &str) -> Result<bool, StartTokenError> {
        let db = self.db.clone();
        let jti = jti.to_string();
        // The trait is synchronous, but the underlying store is async.
        // Use tokio's block_in_place + Handle::block_on to bridge.  This
        // is safe because every caller runs inside a tokio runtime
        // (verified by `try_current`).
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            StartTokenError::Key(
                "no tokio runtime available for DbJtiSeenSet::mark_used".to_string(),
            )
        })?;
        let result = tokio::task::block_in_place(|| {
            handle.block_on(async {
                let store = DbJtiSeenSet { db };
                store.try_insert(&jti).await
            })
        });
        result.map_err(|e| StartTokenError::Key(format!("DB JTI seen-set: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::start_token::{InMemoryJtiSeenSet, StartTokenError};

    async fn fresh_db() -> Arc<Database> {
        Arc::new(Database::open_in_memory().await.expect("open db"))
    }

    /// CRUD + revoke round-trip for [`ChatBindingStore`].
    #[tokio::test(flavor = "multi_thread")]
    async fn chat_binding_store_crud_round_trip() {
        let db = fresh_db().await;
        let store = ChatBindingStore::new(db);

        // Initially empty.
        let listed = store.list_for_user("user-a", None, None).await.expect("list");
        assert!(listed.is_empty(), "no bindings yet");

        // Upsert a fresh binding.
        let binding = store
            .upsert(
                "telegram",
                "12345",
                "67890",
                "11111111-1111-1111-1111-111111111111",
                "user-a",
            )
            .await
            .expect("upsert");
        assert_eq!(binding.channel_type, "telegram");
        assert_eq!(binding.platform_user_id, "12345");
        assert_eq!(binding.org_id, "11111111-1111-1111-1111-111111111111");
        assert!(binding.is_active(), "fresh binding is active");

        // get_active surfaces it.
        let got = store.get_active("telegram", "12345").await.expect("get").expect("present");
        assert_eq!(got.ah_user_id, "user-a");

        // Re-upsert (rebind) updates the chat_id and clears any revoke.
        let rebind = store
            .upsert(
                "telegram",
                "12345",
                "99999",
                "11111111-1111-1111-1111-111111111111",
                "user-a",
            )
            .await
            .expect("rebind");
        assert_eq!(rebind.platform_chat_id, "99999");
        assert!(rebind.is_active());

        // Revoke marks revoked_at and keeps the row.
        let revoked = store.revoke("telegram", "12345").await.expect("revoke");
        assert!(!revoked.is_active(), "revoked binding is inactive");
        assert!(revoked.revoked_at.is_some());

        // Listing after revoke still returns the row (callers filter on
        // is_active themselves; this preserves audit history).
        let listed = store.list_for_user("user-a", None, None).await.expect("list");
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].is_active());

        // Revoking a missing binding returns NotFound.
        let err = store.revoke("telegram", "missing-id").await.expect_err("missing");
        assert!(matches!(err, ChatBindingError::NotFound { .. }));

        // mark_seen on an active row updates last_seen_at; on revoked
        // row it is a no-op (we re-upsert to surface).
        let _again = store
            .upsert(
                "telegram",
                "12345",
                "99999",
                "11111111-1111-1111-1111-111111111111",
                "user-a",
            )
            .await
            .expect("rebind after revoke");
        store.mark_seen("telegram", "12345").await.expect("mark_seen");
        let seen = store.get_active("telegram", "12345").await.expect("get").expect("present");
        assert!(seen.last_seen_at.is_some());
    }

    /// Cross-network: the same platform_user_id under a different
    /// channel_type is a distinct binding.
    #[tokio::test(flavor = "multi_thread")]
    async fn chat_binding_store_distinguishes_channel_types() {
        let db = fresh_db().await;
        let store = ChatBindingStore::new(db);

        store
            .upsert(
                "telegram",
                "777",
                "100",
                "11111111-1111-1111-1111-111111111111",
                "user-x",
            )
            .await
            .expect("telegram upsert");
        store
            .upsert(
                "slack",
                "777",
                "200",
                "11111111-1111-1111-1111-111111111111",
                "user-x",
            )
            .await
            .expect("slack upsert");

        let tg = store.get_active("telegram", "777").await.expect("get").expect("present");
        let slack = store.get_active("slack", "777").await.expect("get").expect("present");
        assert_eq!(tg.platform_chat_id, "100");
        assert_eq!(slack.platform_chat_id, "200");

        // Filter list by channel_type.
        let only_tg = store.list_for_user("user-x", Some("telegram"), None).await.expect("list");
        assert_eq!(only_tg.len(), 1);
        assert_eq!(only_tg[0].channel_type, "telegram");

        let only_slack = store.list_for_user("user-x", Some("slack"), None).await.expect("list");
        assert_eq!(only_slack.len(), 1);
        assert_eq!(only_slack[0].channel_type, "slack");

        // Unfiltered list returns both.
        let all = store.list_for_user("user-x", None, None).await.expect("list");
        assert_eq!(all.len(), 2);
    }

    /// The unique-when-active index allows multiple tenants to bind
    /// the same platform_user_id.
    #[tokio::test(flavor = "multi_thread")]
    async fn chat_binding_store_allows_multiple_tenants_for_same_user() {
        let db = fresh_db().await;
        let store = ChatBindingStore::new(db);

        store
            .upsert(
                "telegram",
                "888",
                "100",
                "11111111-1111-1111-1111-111111111111",
                "user-x",
            )
            .await
            .expect("tenant-1 upsert");
        store
            .upsert(
                "telegram",
                "888",
                "200",
                "22222222-2222-2222-2222-222222222222",
                "user-x",
            )
            .await
            .expect("tenant-2 upsert");

        // Filter by org_id to disambiguate.
        let t1 = store
            .list_for_user(
                "user-x",
                Some("telegram"),
                Some("11111111-1111-1111-1111-111111111111"),
            )
            .await
            .expect("list");
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0].org_id, "11111111-1111-1111-1111-111111111111");

        let t2 = store
            .list_for_user(
                "user-x",
                Some("telegram"),
                Some("22222222-2222-2222-2222-222222222222"),
            )
            .await
            .expect("list");
        assert_eq!(t2.len(), 1);
        assert_eq!(t2[0].org_id, "22222222-2222-2222-2222-222222222222");
    }

    /// `DbJtiSeenSet` enforces uniqueness across multiple writers.
    #[tokio::test(flavor = "multi_thread")]
    async fn db_jti_seen_set_enforces_uniqueness() {
        let db = fresh_db().await;
        let seen = DbJtiSeenSet::new(db);

        // First insert succeeds.
        let fresh = seen.mark_used("jti-a").map_err(|e| e.to_string()).expect("fresh");
        assert!(fresh, "fresh jti must succeed");

        // Second insert detects duplicate, returns Ok(false).
        let dup = seen.mark_used("jti-a").map_err(|e| e.to_string()).expect("dup");
        assert!(!dup, "duplicate jti must return Ok(false)");

        // A different jti is independent.
        let other = seen.mark_used("jti-b").map_err(|e| e.to_string()).expect("other");
        assert!(other);
    }

    /// Sanity: in-memory and DB-backed seen-sets satisfy the same trait
    /// and produce equivalent observable behavior for replay defense.
    #[tokio::test(flavor = "multi_thread")]
    async fn jti_seen_set_trait_parity() {
        let db = fresh_db().await;
        let db_set = DbJtiSeenSet::new(db);
        let mem_set = InMemoryJtiSeenSet::new();

        fn exercise(seen: &dyn JtiSeenSet) -> Result<(), StartTokenError> {
            let id = crate::start_token::fresh_jti();
            assert!(seen.mark_used(&id)?);
            assert!(!seen.mark_used(&id)?);
            Ok(())
        }
        exercise(&db_set).expect("db seen-set");
        exercise(&mem_set).expect("memory seen-set");
    }
    /// specs/State-Persistence.md, "A transaction that will write must write
    /// first": the user-binding upsert takes the SQLite writer with its first statement, so a
    /// concurrent writer that commits while it waits delays it instead of
    /// failing it with SQLITE_BUSY (a deferred transaction that read first
    /// could not be promoted once that commit landed).
    #[tokio::test(flavor = "multi_thread")]
    async fn upsert_waits_for_a_concurrent_sqlite_writer() {
        use crate::sqlite_writer::test_support::{file_db, hold_writer, release_later};
        let dir = tempfile::tempdir().expect("temp dir");
        let db = file_db(&dir).await;
        let store = ChatBindingStore::new(Arc::clone(&db));
        let blocker = hold_writer(&db, "CREATE TABLE writer_first_probe (x INTEGER)").await;
        let (bound, ()) = tokio::join!(
            store.upsert(
                "telegram",
                "tg-user",
                "tg-chat",
                "11111111-1111-1111-1111-111111111111",
                "user-a"
            ),
            release_later(blocker)
        );
        bound.unwrap_or_else(|error| {
            panic!("a write-first upsert must wait for the active writer: {error}")
        });
    }
}
