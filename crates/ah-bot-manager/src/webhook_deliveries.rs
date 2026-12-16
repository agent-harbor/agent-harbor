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

/// The `event_type` of a delivery claimed with
/// [`ChatWebhookDeliveryStore::claim`] whose dispatch has not finished.
const PENDING_EVENT_TYPE: &str = "ah:delivery-pending";

/// How long a pending claim ([`ChatWebhookDeliveryStore::claim`]) holds off
/// other claimants before it is taken for abandoned (its process died
/// mid-dispatch) and may be claimed again.
///
/// A claimant must bound its dispatch well below this: a dispatch still
/// running when its claim is taken over runs concurrently with the next
/// claimant's, and the delivery is dispatched twice. The Email Channel's
/// claimed dispatch is cut off, and its claim released, after
/// `ah_rest_server::email_inbound::CLAIMED_DISPATCH_TIMEOUT` (two minutes
/// below this).
pub const PENDING_CLAIM_TTL_SECS: i64 = 10 * 60;

/// One claim made by [`ChatWebhookDeliveryStore::claim`]: the time it
/// wrote, which identifies it until the claim is taken over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimToken(String);

/// The outcome of [`ChatWebhookDeliveryStore::claim`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryClaim {
    /// The caller holds the claim: dispatch, then
    /// [`ChatWebhookDeliveryStore::complete`] or
    /// [`ChatWebhookDeliveryStore::release`] it with this token.
    Claimed(ClaimToken),
    /// Another dispatch of the delivery is in progress: the caller must not
    /// dispatch, and must not acknowledge it as done either — that dispatch
    /// may still fail and release the claim — so it answers retryably.
    InProgress,
    /// The delivery was dispatched: acknowledge it without dispatching.
    Done,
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

    /// Claim a delivery id for a dispatch that may fail. Unlike
    /// [`Self::record_if_new`], the claim is pending until
    /// [`Self::complete`] (or given up with [`Self::release`]), and a
    /// concurrent claimant is told [`DeliveryClaim::InProgress`] rather than
    /// "done": were it told "done", it would acknowledge a delivery whose
    /// dispatch may still fail, and the sender would never retry it. A
    /// pending claim older than [`PENDING_CLAIM_TTL_SECS`] is taken over.
    ///
    /// The returned [`ClaimToken`] identifies this claim: completing or
    /// releasing it with the token touches the row only while it is still
    /// this claim's, so a claimant whose claim was taken over cannot settle
    /// its successor's.
    pub async fn claim(
        &self,
        delivery_id: &str,
        channel_type: &str,
        install_id: Option<i64>,
    ) -> Result<DeliveryClaim, ChatWebhookDeliveryError> {
        self.claim_at(delivery_id, channel_type, install_id, Utc::now()).await
    }

    /// [`Self::claim`] at the time `now` (tests move the clock).
    pub(crate) async fn claim_at(
        &self,
        delivery_id: &str,
        channel_type: &str,
        install_id: Option<i64>,
        now: chrono::DateTime<Utc>,
    ) -> Result<DeliveryClaim, ChatWebhookDeliveryError> {
        // Nanosecond precision: the time written is the claim's identity.
        let stamp = now.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let insert = portable(
            self.db.pool(),
            r#"
            INSERT INTO chat_webhook_deliveries
                (delivery_id, channel_type, received_at, install_id, event_type)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT (delivery_id) DO NOTHING
            "#,
        )
        .await?;
        let inserted = sqlx::query(&insert)
            .bind(delivery_id)
            .bind(channel_type)
            .bind(&stamp)
            .bind(install_id)
            .bind(PENDING_EVENT_TYPE)
            .execute(self.db.pool())
            .await?;
        if inserted.rows_affected() > 0 {
            return Ok(DeliveryClaim::Claimed(ClaimToken(stamp)));
        }
        let select = portable(
            self.db.pool(),
            "SELECT event_type, received_at FROM chat_webhook_deliveries WHERE delivery_id = ?",
        )
        .await?;
        let row = sqlx::query_as::<_, (Option<String>, String)>(&select)
            .bind(delivery_id)
            .fetch_optional(self.db.pool())
            .await?;
        let Some((event_type, received_at)) = row else {
            // Released between the two statements: the claimant retries.
            return Ok(DeliveryClaim::InProgress);
        };
        if event_type.as_deref() != Some(PENDING_EVENT_TYPE) {
            return Ok(DeliveryClaim::Done);
        }
        let abandoned = chrono::DateTime::parse_from_rfc3339(&received_at).map_or(true, |at| {
            now.signed_duration_since(at).num_seconds() >= PENDING_CLAIM_TTL_SECS
        });
        if !abandoned {
            return Ok(DeliveryClaim::InProgress);
        }
        // Take the abandoned claim over, unless another claimant just did.
        let take_over = portable(
            self.db.pool(),
            "UPDATE chat_webhook_deliveries SET received_at = ? \
             WHERE delivery_id = ? AND event_type = ? AND received_at = ?",
        )
        .await?;
        let taken = sqlx::query(&take_over)
            .bind(&stamp)
            .bind(delivery_id)
            .bind(PENDING_EVENT_TYPE)
            .bind(&received_at)
            .execute(self.db.pool())
            .await?;
        Ok(if taken.rows_affected() > 0 {
            DeliveryClaim::Claimed(ClaimToken(stamp))
        } else {
            DeliveryClaim::InProgress
        })
    }

    /// Mark the delivery claimed with `token` as dispatched: later claims of
    /// it are told [`DeliveryClaim::Done`]. A no-op once the claim is no
    /// longer `token`'s (it was taken over).
    pub async fn complete(
        &self,
        delivery_id: &str,
        token: &ClaimToken,
    ) -> Result<(), ChatWebhookDeliveryError> {
        let sql = portable(
            self.db.pool(),
            "UPDATE chat_webhook_deliveries SET event_type = NULL \
             WHERE delivery_id = ? AND event_type = ? AND received_at = ?",
        )
        .await?;
        sqlx::query(&sql)
            .bind(delivery_id)
            .bind(PENDING_EVENT_TYPE)
            .bind(&token.0)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }

    /// Give up the claim `token` on `delivery_id` whose dispatch failed, so
    /// the sender's retry is processed instead of being taken for a
    /// duplicate. A no-op once the claim is no longer `token`'s: a claimant
    /// whose claim was taken over never deletes its successor's row,
    /// pending or completed.
    pub async fn release(
        &self,
        delivery_id: &str,
        token: &ClaimToken,
    ) -> Result<(), ChatWebhookDeliveryError> {
        let sql = portable(
            self.db.pool(),
            "DELETE FROM chat_webhook_deliveries \
             WHERE delivery_id = ? AND event_type = ? AND received_at = ?",
        )
        .await?;
        sqlx::query(&sql)
            .bind(delivery_id)
            .bind(PENDING_EVENT_TYPE)
            .bind(&token.0)
            .execute(self.db.pool())
            .await?;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> ChatWebhookDeliveryStore {
        ChatWebhookDeliveryStore::new(Arc::new(Database::open_in_memory().await.expect("open db")))
    }

    fn token(claim: DeliveryClaim) -> ClaimToken {
        match claim {
            DeliveryClaim::Claimed(token) => token,
            other => panic!("expected a claim, got {other:?}"),
        }
    }

    /// A claim taken over after [`PENDING_CLAIM_TTL_SECS`] belongs to its new
    /// holder: the old holder's release and complete are no-ops, so it can
    /// neither delete its successor's pending row (letting a third claimant
    /// run concurrently) nor its completed row (letting a retry dispatch
    /// again).
    ///
    /// Falsifying mutation: `release` / `complete` keyed by `delivery_id`
    /// alone — the stale release deletes the successor's row and the final
    /// claim is `Claimed` instead of `Done`.
    #[tokio::test]
    async fn a_taken_over_claim_cannot_be_settled_by_its_old_holder() {
        let store = store().await;
        let t0 = Utc::now();
        let stale = token(store.claim_at("d", "email", Some(1), t0).await.expect("claim"));
        assert_eq!(
            store.claim_at("d", "email", Some(1), t0).await.expect("claim"),
            DeliveryClaim::InProgress
        );
        let later = t0 + chrono::Duration::seconds(PENDING_CLAIM_TTL_SECS + 1);
        let current = token(store.claim_at("d", "email", Some(1), later).await.expect("take over"));
        assert_ne!(stale, current);

        store.release("d", &stale).await.expect("stale release");
        assert_eq!(
            store.claim_at("d", "email", Some(1), later).await.expect("claim"),
            DeliveryClaim::InProgress,
            "the stale release left the successor's pending claim"
        );
        store.complete("d", &current).await.expect("complete");
        store.release("d", &stale).await.expect("stale release");
        store.complete("d", &stale).await.expect("stale complete");
        assert_eq!(
            store.claim_at("d", "email", Some(1), later).await.expect("claim"),
            DeliveryClaim::Done,
            "the stale release left the successor's completed row"
        );
    }

    /// A released claim can be claimed again; a completed one is done.
    #[tokio::test]
    async fn release_reopens_and_complete_closes_a_delivery() {
        let store = store().await;
        let first = token(store.claim("r", "email", None).await.expect("claim"));
        store.release("r", &first).await.expect("release");
        let second = token(store.claim("r", "email", None).await.expect("reclaim"));
        store.complete("r", &second).await.expect("complete");
        assert_eq!(
            store.claim("r", "email", None).await.expect("claim"),
            DeliveryClaim::Done
        );
    }
}
