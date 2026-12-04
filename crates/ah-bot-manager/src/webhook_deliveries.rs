// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `chat_webhook_deliveries` store: per-network webhook idempotency.
//!
//! GitHub may retry deliveries that don't respond with 2xx in the SLA
//! window.  The `X-GitHub-Delivery` UUID is the canonical idempotency
//! key (GitLab uses `X-Gitlab-Event-UUID`, JIRA uses
//! `Atlassian-Request-Id`, Plane uses `X-Plane-Delivery`, etc.).  The
//! handler does an [`record_if_new`] check before dispatching and
//! 200-OKs duplicates without invoking the agent a second time.
//!
//! The schema is unified across networks because deduplication is
//! orthogonal to the per-network payload shape — every adapter needs
//! the same `(channel_type, delivery_id PRIMARY KEY)` table.
//!
//! The store runs on SQLite and on PostgreSQL (a hub on PostgreSQL builds it
//! on its main database): every statement passes through
//! [`ah_local_db::dialect::portable`], which numbers the placeholders for
//! PostgreSQL, and the claim is `INSERT … ON CONFLICT DO NOTHING`, which both
//! backends accept.

use ah_local_db::Database;
use ah_local_db::dialect::portable;
use chrono::Utc;
use std::sync::Arc;

/// Errors returned by [`ChatWebhookDeliveryStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum ChatWebhookDeliveryError {
    /// Underlying DB error.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// CRUD store for `chat_webhook_deliveries`.
#[derive(Clone)]
pub struct ChatWebhookDeliveryStore {
    db: Arc<Database>,
}

impl ChatWebhookDeliveryStore {
    /// Construct a store backed by `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Atomically claim a delivery id.  Returns `true` when the row
    /// was newly inserted (the caller should proceed with dispatch);
    /// returns `false` when the row already existed (a retry — the
    /// caller MUST 200-OK without dispatching).
    pub async fn record_if_new(
        &self,
        delivery_id: &str,
        channel_type: &str,
        install_id: Option<i64>,
        event_type: Option<&str>,
    ) -> Result<bool, ChatWebhookDeliveryError> {
        let now = Utc::now().to_rfc3339();
        // The primary key arbitrates the claim: a concurrent retry inserts
        // nothing and is told so.
        let sql = portable(
            self.db.pool(),
            r#"
            INSERT INTO chat_webhook_deliveries
                (delivery_id, channel_type, received_at, install_id, event_type)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT (delivery_id) DO NOTHING
            "#,
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(delivery_id)
            .bind(channel_type)
            .bind(&now)
            .bind(install_id)
            .bind(event_type)
            .execute(self.db.pool())
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Test helper: assert whether a delivery row exists.
    pub async fn exists(&self, delivery_id: &str) -> Result<bool, ChatWebhookDeliveryError> {
        let sql = portable(
            self.db.pool(),
            "SELECT COUNT(*) FROM chat_webhook_deliveries WHERE delivery_id = ?",
        )
        .await?;
        let row = sqlx::query_scalar::<_, i64>(&sql)
            .bind(delivery_id)
            .fetch_one(self.db.pool())
            .await?;
        Ok(row > 0)
    }
}
