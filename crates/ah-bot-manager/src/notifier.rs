// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel-change notifier for the M3 multi-bot supervisor.
//!
//! The supervisor needs to learn about `channels` row mutations (inserts,
//! deletes, status flips) quickly enough that newly-active rows get a
//! worker within "one tick" — and reliably enough that nothing is dropped
//! even when the underlying transport reconnects.
//!
//! Two implementations land together:
//!
//! - [`LocalBroadcast`]: in-process [`tokio::sync::broadcast`].  Works in
//!   any backend (SQLite single-process, Postgres single-process, tests).
//!   Notifications are produced by the REST handlers and bot worker
//!   directly — no cross-process IPC needed.  Lossy when the bounded
//!   channel overflows; backstop reconciliation covers that gap.
//!
//! - [`PostgresListen`]: cross-process notifier built on Postgres
//!   `LISTEN`/`NOTIFY`.  Used in multi-process deployments where a row
//!   may be mutated by a different server instance than the one running
//!   the supervisor.  Only constructible when the underlying pool is
//!   Postgres; SQLite deployments must use [`LocalBroadcast`].
//!
//! All notifiers emit a single sum type, [`ChannelChangeEvent`], so the
//! supervisor's subscriber loop is identical regardless of transport.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::broadcast;
use tokio::sync::mpsc;

use crate::error::BotManagerError;

/// One channel-row change event, broadcast by [`ChannelChangeNotifier`]s
/// and consumed by the [`crate::supervisor::BotSupervisor`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ChannelChangeEvent {
    /// A row was inserted (or transitioned from a non-tracked state to
    /// tracked).  The supervisor will spawn a worker if the row is
    /// `active`.  The full row is loaded from the DB via the store; this
    /// event only carries the id pair so the supervisor can re-fetch
    /// without trusting the notifier payload.
    Inserted {
        /// Channel id whose row was inserted.
        channel_id: String,
        /// Tenant that owns the new row.
        tenant_id: String,
    },
    /// A row was deleted.  The supervisor will abort the worker.
    Deleted {
        /// Channel id of the deleted row.
        channel_id: String,
        /// Tenant that previously owned the row.
        tenant_id: String,
    },
    /// A row's `status` column changed.  The supervisor reconciles by
    /// spawning the worker (on `active`) or aborting it (on `paused` /
    /// `errored`).
    StatusChanged {
        /// Channel id whose status changed.
        channel_id: String,
        /// New status string (`active` | `paused` | `errored`).
        new_status: String,
    },
}

/// Channel-change notification transport.
///
/// Implementations must surface every successfully-applied insert /
/// delete / status-flip to every active subscriber.  Lossy transports are
/// permitted (the backstop poller covers the gap) but they MUST NOT
/// silently misroute events to a different supervisor.
#[async_trait]
pub trait ChannelChangeNotifier: Send + Sync {
    /// Subscribe to channel-change events.  Returns a receiver that
    /// yields one event per mutation.  Dropped receivers stop receiving
    /// events; subsequent subscribers see only events emitted after
    /// their subscription.
    fn subscribe(&self) -> mpsc::Receiver<ChannelChangeEvent>;

    /// Publish one event to every active subscriber.  Errors are surfaced
    /// to the caller (e.g. when a Postgres NOTIFY fails); the supervisor
    /// logs and continues because the backstop poller will reconcile.
    async fn publish(&self, event: ChannelChangeEvent) -> Result<(), BotManagerError>;
}

// ---------------------------------------------------------------------------
// LocalBroadcast — in-process tokio::sync::broadcast wrapper
// ---------------------------------------------------------------------------

/// In-process [`ChannelChangeNotifier`] backed by [`tokio::sync::broadcast`].
///
/// Works in any deployment (SQLite or Postgres, single-process).  Each
/// subscriber gets its own bounded channel; the broadcast capacity is
/// configurable to absorb mutation bursts without losing events.  When a
/// subscriber lags past capacity, [`broadcast`] silently drops the
/// oldest event — the supervisor relies on the backstop poller to catch
/// up.
#[derive(Debug, Clone)]
pub struct LocalBroadcast {
    sender: broadcast::Sender<ChannelChangeEvent>,
}

impl Default for LocalBroadcast {
    fn default() -> Self {
        Self::with_capacity(256)
    }
}

impl LocalBroadcast {
    /// Construct a notifier with the default broadcast capacity (256).
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a notifier with a custom broadcast capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        let (sender, _rx) = broadcast::channel(capacity);
        Self { sender }
    }
}

#[async_trait]
impl ChannelChangeNotifier for LocalBroadcast {
    fn subscribe(&self) -> mpsc::Receiver<ChannelChangeEvent> {
        let mut broadcast_rx = self.sender.subscribe();
        let (tx, rx) = mpsc::channel(256);
        tokio::spawn(async move {
            loop {
                match broadcast_rx.recv().await {
                    Ok(event) => {
                        if tx.send(event).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Lagged: the broadcast queue overflowed for this
                        // subscriber.  We continue — the backstop poller
                        // will reconcile what we dropped.
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        rx
    }

    async fn publish(&self, event: ChannelChangeEvent) -> Result<(), BotManagerError> {
        // `send` returns Err when no subscribers exist — that's not a
        // failure for our purposes (the supervisor may be starting up).
        let _ = self.sender.send(event);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// PostgresListen — Postgres LISTEN/NOTIFY notifier
// ---------------------------------------------------------------------------

/// Cross-process [`ChannelChangeNotifier`] built on Postgres LISTEN/NOTIFY.
///
/// Constructible only when the underlying pool is Postgres; SQLite users
/// get a [`BotManagerError::other`] from [`Self::try_new`] and must fall
/// back to [`LocalBroadcast`].
///
/// The notifier uses a single shared channel name (`ah_channels_changes`).
/// Each notification payload is the JSON-serialised [`ChannelChangeEvent`].
/// On NOTIFY, every subscriber that called [`Self::subscribe`] receives a
/// copy on its own mpsc receiver.
///
/// Implementation note: this struct is intentionally **not** wired into
/// production today.  M3 ships the type and its tests so the cutover to
/// multi-process Postgres deployments is a config swap rather than a
/// missing-dependency surprise.
pub struct PostgresListen {
    inner: Arc<PostgresListenInner>,
}

struct PostgresListenInner {
    pool: sqlx::PgPool,
    channel_name: String,
    /// Local broadcast that fans NOTIFY payloads out to in-process
    /// subscribers.  PG NOTIFY is a fire-and-forget broadcast across
    /// processes; in-process listeners reuse [`LocalBroadcast`] for the
    /// last-hop fan-out.
    local: LocalBroadcast,
    /// Background-listener abort handle (kept alive for the lifetime of
    /// `PostgresListen`).
    _listener: tokio::task::JoinHandle<()>,
}

impl PostgresListen {
    /// Channel name used for LISTEN/NOTIFY traffic.
    pub const CHANNEL: &'static str = "ah_channels_changes";

    /// Construct a notifier from a Postgres pool, spawning a background
    /// LISTEN loop.  Returns an error when the database is not Postgres
    /// (SQLite users should use [`LocalBroadcast`]).
    pub async fn try_new(pool: sqlx::PgPool) -> Result<Self, BotManagerError> {
        Self::try_new_on(pool, Self::CHANNEL).await
    }

    /// Same as [`Self::try_new`] but with a caller-specified PG channel
    /// name.  Used by tests that want to isolate notifications.
    pub async fn try_new_on(
        pool: sqlx::PgPool,
        channel_name: impl Into<String>,
    ) -> Result<Self, BotManagerError> {
        use sqlx::postgres::PgListener;
        let channel_name = channel_name.into();
        let local = LocalBroadcast::with_capacity(256);
        let local_publisher = local.clone();

        let mut listener = PgListener::connect_with(&pool).await.map_err(|e| {
            BotManagerError::other(format!("PostgresListen: PgListener::connect failed: {e}"))
        })?;
        listener.listen(&channel_name).await.map_err(|e| {
            BotManagerError::other(format!("PostgresListen: LISTEN {channel_name} failed: {e}"))
        })?;

        let listener_task = tokio::spawn(async move {
            loop {
                match listener.recv().await {
                    Ok(notification) => {
                        match serde_json::from_str::<ChannelChangeEvent>(notification.payload()) {
                            Ok(event) => {
                                let _ = local_publisher.publish(event).await;
                            }
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    payload = %notification.payload(),
                                    "PostgresListen: dropping malformed NOTIFY payload",
                                );
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "PostgresListen: listener.recv() failed; exiting listener task",
                        );
                        return;
                    }
                }
            }
        });

        Ok(Self {
            inner: Arc::new(PostgresListenInner {
                pool,
                channel_name,
                local,
                _listener: listener_task,
            }),
        })
    }
}

#[async_trait]
impl ChannelChangeNotifier for PostgresListen {
    fn subscribe(&self) -> mpsc::Receiver<ChannelChangeEvent> {
        self.inner.local.subscribe()
    }

    async fn publish(&self, event: ChannelChangeEvent) -> Result<(), BotManagerError> {
        let payload = serde_json::to_string(&event).map_err(|e| {
            BotManagerError::other(format!("PostgresListen: serialize event failed: {e}"))
        })?;
        sqlx::query(&format!("NOTIFY {}, $1", self.inner.channel_name))
            .bind(&payload)
            .execute(&self.inner.pool)
            .await
            .map_err(|e| {
                BotManagerError::other(format!(
                    "PostgresListen: NOTIFY {} failed: {e}",
                    self.inner.channel_name
                ))
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn local_broadcast_round_trips_events_to_every_subscriber() {
        let notifier = LocalBroadcast::new();
        let mut rx_a = notifier.subscribe();
        let mut rx_b = notifier.subscribe();

        // Give the spawned forwarding tasks a moment to subscribe.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        notifier
            .publish(ChannelChangeEvent::Inserted {
                channel_id: "ch-1".to_string(),
                tenant_id: "t-1".to_string(),
            })
            .await
            .expect("publish");

        let ev_a = tokio::time::timeout(std::time::Duration::from_millis(500), rx_a.recv())
            .await
            .expect("rx_a timeout")
            .expect("rx_a closed");
        let ev_b = tokio::time::timeout(std::time::Duration::from_millis(500), rx_b.recv())
            .await
            .expect("rx_b timeout")
            .expect("rx_b closed");
        assert_eq!(ev_a, ev_b);
        assert!(matches!(
            ev_a,
            ChannelChangeEvent::Inserted { ref channel_id, .. } if channel_id == "ch-1"
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn local_broadcast_publish_without_subscribers_is_not_an_error() {
        let notifier = LocalBroadcast::new();
        notifier
            .publish(ChannelChangeEvent::Deleted {
                channel_id: "ch-2".to_string(),
                tenant_id: "t-2".to_string(),
            })
            .await
            .expect("publish must succeed without subscribers");
    }
}
