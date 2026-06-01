// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telegram user binding store.
//!
//! M2 of the Telegram-Chat initiative: persistent records that map a
//! Telegram-side `telegram_user_id` to an Agent Harbor tenant and user.
//! Created by the platform-bot `/start <token>` command handler, read by
//! the dispatcher to route inbound messages, and (soft-)revoked via the
//! `DELETE /api/v1/telegram/bindings/{id}` REST endpoint.
//!
//! Backed by the `telegram_user_bindings` table (see migration
//! `20260601000002_add_telegram_bindings.up.sql`).
//!
//! Also includes [`DbJtiSeenSet`] — a persistent
//! [`crate::JtiSeenSet`] backed by the companion `start_token_uses`
//! table.  Use this in production deployments so a worker restart does
//! not lose the replay-defense state.

use ah_local_db::Database;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::sync::Arc;

use crate::start_token::{JtiSeenSet, StartTokenError};

/// One row in the `telegram_user_bindings` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TelegramUserBinding {
    /// Telegram-side user id (PK).
    pub telegram_user_id: String,
    /// Telegram chat id (the private chat with the bot).
    pub telegram_chat_id: String,
    /// UUID of the tenant this user belongs to.
    pub tenant_id: String,
    /// AH user id this binding belongs to.
    pub ah_user_id: String,
    /// When the binding was created (RFC3339).
    pub bound_at: String,
    /// When the binding was revoked (RFC3339), or `None` while active.
    pub revoked_at: Option<String>,
    /// Last time the dispatcher saw inbound traffic from this user, or
    /// `None` if never (just bound).
    pub last_seen_at: Option<String>,
}

impl TelegramUserBinding {
    /// True when the binding is currently routable (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// CRUD store for Telegram user bindings.
///
/// Cheap to clone (holds an `Arc<Database>`).
#[derive(Clone)]
pub struct TelegramBindingStore {
    db: Arc<Database>,
}

/// Errors returned by [`TelegramBindingStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum TelegramBindingError {
    /// No binding row with the given key exists.
    #[error("binding for telegram_user_id '{0}' not found")]
    NotFound(String),
    /// Bubbled up from the DB layer.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

impl TelegramBindingStore {
    /// Construct a new store backed by `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Create or refresh a binding for the given Telegram user.
    ///
    /// If a row already exists, fields are overwritten and `revoked_at`
    /// is cleared (the M2 onboarding flow allows re-binding by issuing a
    /// fresh start-token).
    pub async fn upsert(
        &self,
        telegram_user_id: &str,
        telegram_chat_id: &str,
        tenant_id: &str,
        ah_user_id: &str,
    ) -> Result<TelegramUserBinding, TelegramBindingError> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO telegram_user_bindings
                (telegram_user_id, telegram_chat_id, tenant_id, ah_user_id,
                 bound_at, revoked_at, last_seen_at)
            VALUES (?, ?, ?, ?, ?, NULL, NULL)
            ON CONFLICT(telegram_user_id) DO UPDATE SET
                telegram_chat_id = excluded.telegram_chat_id,
                tenant_id = excluded.tenant_id,
                ah_user_id = excluded.ah_user_id,
                bound_at = excluded.bound_at,
                revoked_at = NULL
            "#,
        )
        .bind(telegram_user_id)
        .bind(telegram_chat_id)
        .bind(tenant_id)
        .bind(ah_user_id)
        .bind(&now)
        .execute(self.db.pool())
        .await?;
        self.get(telegram_user_id)
            .await?
            .ok_or_else(|| TelegramBindingError::NotFound(telegram_user_id.to_string()))
    }

    /// Fetch one binding by Telegram user id.  Returns `Ok(None)` when
    /// no row exists.  Returns revoked rows too — callers that route
    /// dispatcher traffic must check `is_active()`.
    pub async fn get(
        &self,
        telegram_user_id: &str,
    ) -> Result<Option<TelegramUserBinding>, TelegramBindingError> {
        let row = sqlx::query(
            r#"
            SELECT telegram_user_id, telegram_chat_id, tenant_id, ah_user_id,
                   bound_at, revoked_at, last_seen_at
            FROM telegram_user_bindings
            WHERE telegram_user_id = ?
            "#,
        )
        .bind(telegram_user_id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.map(row_to_binding))
    }

    /// List every binding belonging to one AH user (across both active
    /// and revoked).  Ordered by `bound_at` ASC for stable test output.
    pub async fn list_for_user(
        &self,
        ah_user_id: &str,
    ) -> Result<Vec<TelegramUserBinding>, TelegramBindingError> {
        let rows = sqlx::query(
            r#"
            SELECT telegram_user_id, telegram_chat_id, tenant_id, ah_user_id,
                   bound_at, revoked_at, last_seen_at
            FROM telegram_user_bindings
            WHERE ah_user_id = ?
            ORDER BY bound_at ASC, telegram_user_id ASC
            "#,
        )
        .bind(ah_user_id)
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows.iter().map(|r| row_to_binding(r.clone())).collect())
    }

    /// Mark a binding revoked.  Returns the updated row.  Idempotent —
    /// revoking an already-revoked row is a no-op.
    pub async fn revoke(
        &self,
        telegram_user_id: &str,
    ) -> Result<TelegramUserBinding, TelegramBindingError> {
        let now = Utc::now().to_rfc3339();
        let result =
            sqlx::query(
                "UPDATE telegram_user_bindings SET revoked_at = COALESCE(revoked_at, ?) WHERE telegram_user_id = ?",
            )
            .bind(&now)
            .bind(telegram_user_id)
            .execute(self.db.pool())
            .await?;
        if result.rows_affected() == 0 {
            return Err(TelegramBindingError::NotFound(telegram_user_id.to_string()));
        }
        self.get(telegram_user_id)
            .await?
            .ok_or_else(|| TelegramBindingError::NotFound(telegram_user_id.to_string()))
    }

    /// Bump `last_seen_at` to now.  Best-effort: missing rows return Ok.
    pub async fn mark_seen(&self, telegram_user_id: &str) -> Result<(), TelegramBindingError> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE telegram_user_bindings SET last_seen_at = ? WHERE telegram_user_id = ?",
        )
        .bind(&now)
        .bind(telegram_user_id)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }
}

fn row_to_binding(row: sqlx::any::AnyRow) -> TelegramUserBinding {
    TelegramUserBinding {
        telegram_user_id: row.try_get("telegram_user_id").unwrap_or_default(),
        telegram_chat_id: row.try_get("telegram_chat_id").unwrap_or_default(),
        tenant_id: row.try_get("tenant_id").unwrap_or_default(),
        ah_user_id: row.try_get("ah_user_id").unwrap_or_default(),
        bound_at: row.try_get("bound_at").unwrap_or_default(),
        revoked_at: row.try_get("revoked_at").ok(),
        last_seen_at: row.try_get("last_seen_at").ok(),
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
        let res = sqlx::query(
            r#"
            INSERT INTO start_token_uses (jti, consumed_at)
            VALUES (?, ?)
            ON CONFLICT(jti) DO NOTHING
            "#,
        )
        .bind(jti)
        .bind(&now)
        .execute(self.db.pool())
        .await?;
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

    /// CRUD + revoke round-trip for [`TelegramBindingStore`].
    #[tokio::test(flavor = "multi_thread")]
    async fn telegram_binding_store_crud_round_trip() {
        let db = fresh_db().await;
        let store = TelegramBindingStore::new(db);

        // Initially empty.
        let listed = store.list_for_user("user-a").await.expect("list");
        assert!(listed.is_empty(), "no bindings yet");

        // Upsert a fresh binding.
        let binding = store
            .upsert(
                "12345",
                "67890",
                "11111111-1111-1111-1111-111111111111",
                "user-a",
            )
            .await
            .expect("upsert");
        assert_eq!(binding.telegram_user_id, "12345");
        assert_eq!(binding.tenant_id, "11111111-1111-1111-1111-111111111111");
        assert!(binding.is_active(), "fresh binding is active");

        // Get-by-key surfaces it.
        let got = store.get("12345").await.expect("get").expect("present");
        assert_eq!(got.ah_user_id, "user-a");

        // Re-upsert (rebind) updates the chat_id and clears any revoke.
        let rebind = store
            .upsert(
                "12345",
                "99999",
                "11111111-1111-1111-1111-111111111111",
                "user-a",
            )
            .await
            .expect("rebind");
        assert_eq!(rebind.telegram_chat_id, "99999");
        assert!(rebind.is_active());

        // Revoke marks revoked_at and keeps the row.
        let revoked = store.revoke("12345").await.expect("revoke");
        assert!(!revoked.is_active(), "revoked binding is inactive");
        assert!(revoked.revoked_at.is_some());

        // Listing after revoke still returns the row (callers filter on
        // is_active themselves; this preserves audit history).
        let listed = store.list_for_user("user-a").await.expect("list");
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].is_active());

        // Revoking a missing binding returns NotFound.
        let err = store.revoke("missing-id").await.expect_err("missing");
        assert!(matches!(err, TelegramBindingError::NotFound(_)));

        // mark_seen updates last_seen_at.
        store.mark_seen("12345").await.expect("mark_seen");
        let seen = store.get("12345").await.expect("get").expect("present");
        assert!(seen.last_seen_at.is_some());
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
}
