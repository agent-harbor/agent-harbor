// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TTL reaper for `expires_at`-bound notifications.
//!
//! See `specs/Notification-Routing.md` § "Inbox State Machine"
//! row "expired".
//!
//! The reaper periodically scans the `notifications` table for rows
//! where `expires_at < now()` AND `state IN (pending, routing,
//! delivering, awaiting_response)`, transitions them to `Expired`,
//! transitions every non-terminal delivery to `Expired`, and cancels
//! any in-flight [`crate::publish_await::PendingAwaitRegistry`] entry
//! so the waiting source-side caller wakes up with a timeout error.
//!
//! ## Design notes
//!
//! * `run_once` does a single pass.  Production wiring spawns a long-
//!   running task that calls `run_once` on a tokio interval; tests
//!   call `run_once` directly so they don't need to wait for an
//!   arbitrary interval to elapse (and don't interact with paused
//!   tokio time).
//! * The reaper holds an `Arc<NotificationStore>` plus an
//!   `Arc<PendingAwaitRegistry>` so it can cancel awaiters in the same
//!   transaction window.
//! * `org_id` scoping: the reaper sweeps every tenant on every
//!   pass (no per-tenant scheduling).  At A.6's scale this is fine;
//!   a future iteration may bucket per tenant to keep the latency
//!   bounded under load.
//! * An expired `AlertsDigest` leaves its responsibility's count: with a
//!   [`HolderFeed`] ([`TtlReaper::with_holder_feed`]) the reaper tells it, so
//!   the holder's standing entry is restated (Agent-Notification-Channel.md
//!   ANC-AREQ3).

use crate::agent_session_duties::{HolderFeed, digest_reference};
use crate::model::{DeliveryState, NotificationState};
use crate::publish_await::{AwaitCancellation, PendingAwaitRegistry};
use crate::state_machine::is_terminal_delivery;
use crate::store::NotificationStore;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

/// Default sweep interval for the background reaper task.
pub const DEFAULT_REAPER_INTERVAL: Duration = Duration::from_secs(30);

/// TTL reaper.  Holds an `Arc` to the store + the await registry.
#[derive(Clone)]
pub struct TtlReaper {
    store: Arc<NotificationStore>,
    awaiters: Arc<PendingAwaitRegistry>,
    holder_feed: Option<Arc<dyn HolderFeed>>,
}

impl TtlReaper {
    /// Build a reaper bound to the supplied store + await registry.
    pub fn new(store: Arc<NotificationStore>, awaiters: Arc<PendingAwaitRegistry>) -> Self {
        Self {
            store,
            awaiters,
            holder_feed: None,
        }
    }

    /// This reaper, telling `feed` of each digest it expires, so the
    /// responsibility's standing entry is restated.
    #[must_use]
    pub fn with_holder_feed(mut self, feed: Arc<dyn HolderFeed>) -> Self {
        self.holder_feed = Some(feed);
        self
    }

    /// Run one sweep.  Returns the number of notifications that were
    /// transitioned to `Expired` (zero on quiet sweeps).  Tests call
    /// this directly so they don't depend on the background interval.
    pub async fn run_once(&self) -> Result<usize, sqlx::Error> {
        self.run_once_at(Utc::now()).await
    }

    /// Same as [`Self::run_once`] but with an explicit `now` for tests
    /// that drive the clock without a tokio time-paused harness.
    pub async fn run_once_at(&self, now: DateTime<Utc>) -> Result<usize, sqlx::Error> {
        // Fetch the candidate rows in a single query so we don't hold
        // a lock open while we process each one. The store asks the database
        // the inbox is in (SQLite, or PostgreSQL in the single-owner mode).
        let rows = self.store.expirable_notifications(now).await.map_err(|err| match err {
            crate::store::StoreError::Db(db) => db,
            other => sqlx::Error::Protocol(other.to_string()),
        })?;

        let mut reaped = 0usize;
        for (id_str, org_id) in rows {
            let Ok(id) = uuid::Uuid::parse_str(&id_str) else {
                continue;
            };
            // Transition the parent to Expired.  Use the store's
            // helper so completed_at gets populated atomically.
            if let Err(err) = self
                .store
                .update_notification_state(&org_id, id, NotificationState::Expired)
                .await
            {
                tracing::warn!(
                    notification_id = %id,
                    error = %err,
                    "ttl reaper: failed to mark notification as expired",
                );
                continue;
            }
            // Sweep non-terminal deliveries to Expired.  We tolerate
            // per-row errors so a single bad row doesn't wedge the
            // whole pass.
            if let Ok(deliveries) = self.store.list_deliveries(id).await {
                for d in deliveries {
                    if !is_terminal_delivery(d.state) {
                        let _ = self
                            .store
                            .update_delivery_state(d.id, DeliveryState::Expired, None)
                            .await;
                    }
                }
            }
            // Cancel any in-flight await so the `publish_and_await`
            // future wakes up with TimeoutError.
            self.awaiters.cancel(id, AwaitCancellation::Expired);
            // An expired digest leaves its responsibility's count.
            if let Some(feed) = &self.holder_feed {
                if let Ok(Some(expired)) = self.store.get_notification(&org_id, id).await {
                    if let Some(reference) = digest_reference(&expired) {
                        feed.restate(&org_id, reference);
                    }
                }
            }
            tracing::info!(
                notification_id = %id,
                org_id = %org_id,
                "ttl reaper: notification expired",
            );
            reaped += 1;
        }
        Ok(reaped)
    }

    /// Spawn the long-running background task.  Returns the
    /// `JoinHandle` so callers can abort it on shutdown.  Logs every
    /// sweep at debug level + every reap at info level.
    pub fn spawn(self, interval: Duration) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            // First tick fires immediately; skip it so we don't run
            // the reaper at boot before any notifications exist.
            tick.tick().await;
            loop {
                tick.tick().await;
                match self.run_once().await {
                    Ok(n) if n > 0 => {
                        tracing::debug!(reaped = n, "ttl reaper sweep");
                    }
                    Ok(_) => {
                        tracing::trace!("ttl reaper sweep (no rows)");
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "ttl reaper sweep failed");
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContentFormat, NewNotification, NotificationKind, NotificationPayload,
        NotificationRecipient, NotificationSource, Urgency,
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use tempfile::TempDir;

    async fn fresh_store() -> (Arc<NotificationStore>, TempDir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("nr.sqlite");
        let url = format!("sqlite:{}", path.display());
        let options = SqliteConnectOptions::from_str(&url).expect("parse").create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("pool");
        let store = Arc::new(NotificationStore::new(pool));
        store.run_migrations().await.expect("migrate");
        (store, tmp)
    }

    fn sample_body() -> NewNotification {
        NewNotification {
            recipient: NotificationRecipient::User("user-1".to_string()),
            kind: NotificationKind::TaskCompletion,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "tests".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: "hi".to_string(),
                body: None,
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: true,
            response_schema: None,
            expires_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }

    #[tokio::test]
    async fn reaper_skips_non_expired_rows() {
        let (store, _tmp) = fresh_store().await;
        let awaiters = Arc::new(PendingAwaitRegistry::new());
        let reaper = TtlReaper::new(store.clone(), awaiters.clone());

        // A row with NULL expires_at must not be reaped.
        let n = store.create_notification("t", &sample_body()).await.expect("create");
        store
            .update_notification_state("t", n.id, NotificationState::AwaitingResponse)
            .await
            .expect("set state");
        let reaped = reaper.run_once().await.expect("run");
        assert_eq!(reaped, 0);
        let fresh = store.get_notification("t", n.id).await.expect("get").expect("present");
        assert_eq!(fresh.state, NotificationState::AwaitingResponse);
    }

    #[tokio::test]
    async fn reaper_marks_expired_and_cancels_awaiter() {
        let (store, _tmp) = fresh_store().await;
        let awaiters = Arc::new(PendingAwaitRegistry::new());
        let reaper = TtlReaper::new(store.clone(), awaiters.clone());

        let mut body = sample_body();
        // Already expired.
        body.expires_at = Some(Utc::now() - chrono::Duration::seconds(1));
        let n = store.create_notification("t", &body).await.expect("create");
        // Place into AwaitingResponse so the predicate matches.
        store
            .update_notification_state("t", n.id, NotificationState::AwaitingResponse)
            .await
            .expect("transition to awaiting_response");
        let rx = awaiters.insert(n.id);

        let reaped = reaper.run_once().await.expect("run");
        assert_eq!(reaped, 1);
        let fresh = store.get_notification("t", n.id).await.expect("get").expect("present");
        assert_eq!(fresh.state, NotificationState::Expired);
        let outcome = rx.await.expect("oneshot");
        match outcome {
            crate::publish_await::AwaitOutcome::Cancelled(AwaitCancellation::Expired) => {}
            other => panic!("expected Cancelled(Expired), got {other:?}"),
        }
    }
}
