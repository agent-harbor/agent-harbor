// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`NotificationRouter`] trait + its A.2 implementation, [`BasicNotificationRouter`].
//!
//! See `specs/Public/Notification-Routing.md` §"Rust API for Sources" for
//! the wire contract.  A.2's implementation is intentionally minimal:
//!
//!   1. Persist the [`Notification`].
//!   2. Pick sinks via the A.2 "always default to WebUiInbox" shortcut
//!      (the full route evaluation engine lands in A.3).
//!   3. Create a [`Delivery`] per selected sink, call
//!      [`Sink::deliver`](crate::sink::Sink::deliver), and update the
//!      delivery + parent notification state.
//!
//! `publish_and_await` is stubbed: A.2 returns [`RouterError::NotYetImplemented`]
//! for that path; A.6 lands the tokio-oneshot resolver.

use crate::model::{
    DeliveryState, NewNotification, Notification, NotificationState, ResponsePayload,
};
use crate::sink::{Sink, SinkError, SinkRegistry};
use crate::sinks::WEBUI_INBOX_SINK_ID;
use crate::store::{NotificationStore, StoreError};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::sync::Arc;

/// Errors returned by the [`NotificationRouter`] API.
#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    /// Bubbled up from the underlying store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// All routed sinks failed; the notification's state is `Failed`.
    /// The detail string aggregates per-sink errors so the operator can
    /// triage.
    #[error("all sinks failed: {0}")]
    AllSinksFailed(String),
    /// No sink could be selected for the notification.  Distinct from
    /// `AllSinksFailed` because routing didn't even attempt a delivery.
    #[error("no sink selected for notification {0}")]
    NoSinkSelected(uuid::Uuid),
    /// A.6 feature — A.2 returns this when `publish_and_await` is called.
    #[error("not yet implemented (lands in A.6): {0}")]
    NotYetImplemented(&'static str),
}

/// Result of [`NotificationRouter::publish_and_await`].
///
/// Carries the resolved [`Notification`] (now in
/// [`NotificationState::Completed`]) plus the typed response payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedNotification {
    pub notification: Notification,
    pub response: ResponsePayload,
    pub responded_via_sink: String,
    pub responded_at: DateTime<Utc>,
}

/// Source-facing API for publishing notifications.  Mirrors the
/// `NotificationRouter` trait in the spec.
#[async_trait]
pub trait NotificationRouter: Send + Sync {
    /// Fire-and-forget publish.  Returns the persisted [`Notification`]
    /// after the router has selected sinks and dispatched deliveries.
    ///
    /// For `expect_response = false`, the parent notification is in
    /// [`NotificationState::Completed`] when this method returns.  For
    /// `expect_response = true`, the parent is in
    /// [`NotificationState::AwaitingResponse`] — callers who need the
    /// response should use [`Self::publish_and_await`].
    async fn publish(&self, notif: NewNotification) -> Result<Notification, RouterError>;

    /// Publish a response-required notification and await the response.
    /// A.6 deliverable; A.2 returns `RouterError::NotYetImplemented`.
    async fn publish_and_await(
        &self,
        notif: NewNotification,
    ) -> Result<ResolvedNotification, RouterError>;
}

/// A.2 implementation of [`NotificationRouter`] — minimal happy-path
/// only, defaults to the WebUI inbox sink.  A.3 replaces the sink
/// selection with the real resolver; A.6 wires `publish_and_await`.
#[derive(Clone)]
pub struct BasicNotificationRouter {
    store: Arc<NotificationStore>,
    registry: SinkRegistry,
    /// Tenant id under which notifications get persisted.  Carried on
    /// the router so callers (the REST handler) can pass it once at
    /// construction time instead of threading it through every
    /// `publish` call.  The handler builds one router per request
    /// (cheap — both `store` and `registry` are `Arc`-shared).
    tenant_id: String,
}

impl BasicNotificationRouter {
    pub fn new(store: Arc<NotificationStore>, registry: SinkRegistry, tenant_id: String) -> Self {
        Self {
            store,
            registry,
            tenant_id,
        }
    }

    /// Resolve the list of sinks to deliver to.  A.2 implementation:
    /// always pick the WebUI inbox sink when registered; otherwise
    /// return an empty list so the caller surfaces `NoSinkSelected`.
    /// The full DelegatedAgent → User → Tenant → BuiltInDefault
    /// precedence chain lands in A.3.
    fn select_sinks(&self, _notif: &Notification) -> Vec<Arc<dyn Sink>> {
        match self.registry.get(WEBUI_INBOX_SINK_ID) {
            Some(s) => vec![s],
            None => vec![],
        }
    }
}

#[async_trait]
impl NotificationRouter for BasicNotificationRouter {
    async fn publish(&self, body: NewNotification) -> Result<Notification, RouterError> {
        // 1. Persist the notification in Pending state.
        let mut notif = self.store.create_notification(&self.tenant_id, &body).await?;

        // 2. Move to Routing while we pick sinks.
        self.store
            .update_notification_state(&self.tenant_id, notif.id, NotificationState::Routing)
            .await?;
        notif.state = NotificationState::Routing;

        // 3. Pick sinks.  A.2 always selects WebUiInbox; A.3 plugs the
        // resolver here.
        let sinks = self.select_sinks(&notif);
        if sinks.is_empty() {
            self.store
                .update_notification_state(&self.tenant_id, notif.id, NotificationState::Failed)
                .await?;
            notif.state = NotificationState::Failed;
            return Err(RouterError::NoSinkSelected(notif.id));
        }

        // 4. Move parent to Delivering, then create + deliver per sink.
        self.store
            .update_notification_state(&self.tenant_id, notif.id, NotificationState::Delivering)
            .await?;
        notif.state = NotificationState::Delivering;

        let mut any_success = false;
        let mut errors: Vec<String> = Vec::new();
        for sink in sinks {
            let delivery = self.store.create_delivery(notif.id, sink.sink_id()).await?;
            // Transition to Delivering before calling the sink so the
            // attempts counter advances.
            self.store
                .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
                .await?;
            match sink.deliver(&notif, &delivery).await {
                Ok(receipt) => {
                    self.store
                        .set_delivery_external_ref(delivery.id, receipt.external_ref.as_deref())
                        .await?;
                    self.store
                        .update_delivery_state(delivery.id, DeliveryState::Delivered, None)
                        .await?;
                    any_success = true;
                }
                Err(err) => {
                    let msg = err.to_string();
                    tracing::warn!(
                        sink_id = sink.sink_id(),
                        notification_id = %notif.id,
                        error = %msg,
                        "sink delivery failed",
                    );
                    let _ = self.store.set_delivery_last_error(delivery.id, Some(&msg)).await;
                    let _ = self
                        .store
                        .update_delivery_state(
                            delivery.id,
                            classify_sink_error_to_state(&err),
                            None,
                        )
                        .await;
                    errors.push(format!("{}: {}", sink.sink_id(), msg));
                }
            }
        }

        // 5. Resolve parent state.  A.2 covers only the synchronous
        // happy path: success ⇒ Completed (expect_response=false) or
        // AwaitingResponse (expect_response=true).
        //
        // For A.2, even when expect_response=true we transition to
        // AwaitingResponse and leave the notification there — A.6
        // lands the tokio-oneshot resolver + the /respond endpoint
        // that drives the transition to Completed.  Callers reading
        // the row see the in-flight state.
        let next_state = if any_success {
            if notif.expect_response {
                NotificationState::AwaitingResponse
            } else {
                NotificationState::Completed
            }
        } else {
            NotificationState::Failed
        };
        self.store
            .update_notification_state(&self.tenant_id, notif.id, next_state)
            .await?;
        notif.state = next_state;

        if any_success {
            // Re-read so completed_at is reflected.
            if let Some(fresh) = self.store.get_notification(&self.tenant_id, notif.id).await? {
                Ok(fresh)
            } else {
                Ok(notif)
            }
        } else {
            Err(RouterError::AllSinksFailed(errors.join("; ")))
        }
    }

    async fn publish_and_await(
        &self,
        _body: NewNotification,
    ) -> Result<ResolvedNotification, RouterError> {
        Err(RouterError::NotYetImplemented(
            "publish_and_await — full tokio-oneshot resolver lands in A.6",
        ))
    }
}

/// Map a [`SinkError`] to the appropriate terminal delivery state for
/// A.2.  Retries / exponential backoff live in A.7 (webhook + SMS);
/// here, any sink failure pushes the delivery to `Failed` for `Rejected`
/// / `Internal` and to `Failed` for transient/unavailable (we don't
/// retry yet).  When the retry path lands, this function moves to a
/// per-route policy decision.
fn classify_sink_error_to_state(err: &SinkError) -> DeliveryState {
    match err {
        SinkError::Unavailable(_)
        | SinkError::Rejected(_)
        | SinkError::Transient(_)
        | SinkError::Internal(_) => DeliveryState::Failed,
    }
}

/// Helper used by callers who want to bypass the trait dispatch — e.g.
/// the REST handler that needs a concrete `tenant_id` + a one-shot
/// publish.  Equivalent to constructing a [`BasicNotificationRouter`]
/// and calling `publish`.
///
/// (`BasicNotificationRouter` is cheap to construct — both `store` and
/// `registry` are `Arc`-shared — so the handler builds one per request.)
pub async fn publish_with(
    store: &Arc<NotificationStore>,
    registry: &SinkRegistry,
    tenant_id: &str,
    body: NewNotification,
) -> Result<Notification, RouterError> {
    let router =
        BasicNotificationRouter::new(store.clone(), registry.clone(), tenant_id.to_string());
    router.publish(body).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContentFormat, NotificationKind, NotificationPayload, NotificationRecipient,
        NotificationSource, Urgency,
    };
    use crate::sinks::WebUiInboxSink;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::str::FromStr;
    use tempfile::TempDir;

    async fn fresh_router() -> (BasicNotificationRouter, Arc<NotificationStore>, TempDir) {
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
        let registry = SinkRegistry::new();
        registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
        let router = BasicNotificationRouter::new(store.clone(), registry, "tenant-A".to_string());
        (router, store, tmp)
    }

    fn sample_body() -> NewNotification {
        NewNotification {
            recipient: NotificationRecipient::User("user-1".to_string()),
            kind: NotificationKind::TaskCompletion,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "tests".to_string(),
            },
            payload: NotificationPayload {
                title: "hi".to_string(),
                body: Some("body".to_string()),
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            expires_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }

    #[tokio::test]
    async fn publish_walks_synchronous_happy_path() {
        let (router, store, _tmp) = fresh_router().await;
        let body = sample_body();
        let n = router.publish(body).await.expect("publish");
        assert_eq!(n.state, NotificationState::Completed);
        // The delivery is in Delivered state (no acknowledgement yet).
        let deliveries = store.list_deliveries(n.id).await.expect("list");
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].state, DeliveryState::Delivered);
        assert!(deliveries[0].external_ref.is_some());
    }

    #[tokio::test]
    async fn publish_with_expect_response_lands_in_awaiting_response() {
        let (router, _store, _tmp) = fresh_router().await;
        let mut body = sample_body();
        body.expect_response = true;
        let n = router.publish(body).await.expect("publish");
        assert_eq!(n.state, NotificationState::AwaitingResponse);
    }

    #[tokio::test]
    async fn publish_with_no_sink_registered_fails() {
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
        let router = BasicNotificationRouter::new(
            store.clone(),
            SinkRegistry::new(), // empty
            "tenant-A".to_string(),
        );
        let err = router.publish(sample_body()).await.unwrap_err();
        assert!(matches!(err, RouterError::NoSinkSelected(_)));
    }

    #[tokio::test]
    async fn publish_and_await_is_not_implemented_yet() {
        let (router, _store, _tmp) = fresh_router().await;
        let err = router.publish_and_await(sample_body()).await.unwrap_err();
        assert!(matches!(err, RouterError::NotYetImplemented(_)));
    }
}
