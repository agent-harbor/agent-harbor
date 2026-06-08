// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`NotificationRouter`] trait + its A.3 implementation, [`BasicNotificationRouter`].
//!
//! See `specs/Public/Notification-Routing.md` §"Rust API for Sources" for
//! the wire contract.
//!
//!   1. Persist the [`Notification`].
//!   2. Resolve the matching routes via [`RouteResolver`] (full
//!      DelegatedAgent → User → Tenant → BuiltInDefault precedence chain).
//!   3. Map each resolved route's `sink_kind` to the matching
//!      `Arc<dyn Sink>` in the registry, applying the route's
//!      [`FanoutMode`].
//!   4. Create a [`Delivery`] per selected sink, call
//!      [`Sink::deliver`](crate::sink::Sink::deliver), and update the
//!      delivery + parent notification state.
//!
//! `publish_and_await` is stubbed: A.3 returns [`RouterError::NotYetImplemented`]
//! for that path; A.6 lands the tokio-oneshot resolver.

use crate::model::{
    DeliveryState, FanoutMode, NewNotification, Notification, NotificationRoute, NotificationState,
    ResponsePayload, SinkKind,
};
use crate::resolver::{ResolverError, RouteResolver};
use crate::sink::{Sink, SinkError, SinkRegistry};
use crate::sinks::WEBUI_INBOX_SINK_ID;
use crate::store::{NotificationStore, StoreError};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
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
    /// The resolver failed to fetch candidate routes.
    #[error("route resolver error: {0}")]
    Resolver(String),
    /// A.6 feature — A.3 returns this when `publish_and_await` is called.
    #[error("not yet implemented (lands in A.6): {0}")]
    NotYetImplemented(&'static str),
}

impl From<ResolverError> for RouterError {
    fn from(err: ResolverError) -> Self {
        match err {
            ResolverError::Store(s) => RouterError::Store(s),
        }
    }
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

/// A.3 implementation of [`NotificationRouter`].
///
/// Consults the [`RouteResolver`] for the matching routes, maps each
/// resolved route's `sink_kind` onto a registered `Arc<dyn Sink>`, then
/// applies the per-route [`FanoutMode`].  If the resolver returns no
/// routes (or no matching sink is registered for any of them), the
/// router falls back to a hard-coded last-resort delivery to
/// [`WEBUI_INBOX_SINK_ID`] — this guarantees a misconfigured user-scoped
/// rule (e.g. pointing at an email sink that isn't yet available) never
/// silently drops the notification.
#[derive(Clone)]
pub struct BasicNotificationRouter {
    store: Arc<NotificationStore>,
    registry: SinkRegistry,
    resolver: Arc<RouteResolver>,
    /// Tenant id under which notifications get persisted.  Carried on
    /// the router so callers (the REST handler) can pass it once at
    /// construction time instead of threading it through every
    /// `publish` call.  The handler builds one router per request
    /// (cheap — both `store` and `registry` are `Arc`-shared).
    tenant_id: String,
}

impl BasicNotificationRouter {
    /// Build a router that uses the standard [`RouteResolver`] (with
    /// shipped built-in defaults from [`crate::builtin::builtin_routes`]).
    pub fn new(store: Arc<NotificationStore>, registry: SinkRegistry, tenant_id: String) -> Self {
        let resolver = Arc::new(RouteResolver::new(store.clone()));
        Self {
            store,
            registry,
            resolver,
            tenant_id,
        }
    }

    /// Build a router with an externally-constructed [`RouteResolver`].
    /// Lets the dependency wiring share a single resolver across the
    /// REST handlers + the in-process publish path.
    pub fn with_resolver(
        store: Arc<NotificationStore>,
        registry: SinkRegistry,
        resolver: Arc<RouteResolver>,
        tenant_id: String,
    ) -> Self {
        Self {
            store,
            registry,
            resolver,
            tenant_id,
        }
    }

    /// Resolve the list of (sink, fanout) deliveries for `notif`.  Returns
    /// a vector of `(sink, fanout_mode)` tuples sorted in route priority
    /// order; the caller materializes the final list per the
    /// [`FanoutMode`] semantics.
    ///
    /// Falls back to [`WEBUI_INBOX_SINK_ID`] when:
    ///   * the resolver returns no matching routes (e.g. catch-all
    ///     built-in is disabled), OR
    ///   * none of the resolved routes' sinks are registered AND
    ///     available.
    ///
    /// The fallback is documented in the module docs and surfaces via
    /// the integration tests — it ensures notifications never silently
    /// drop, even when a misconfigured user rule routes to a sink kind
    /// that isn't wired (e.g. EmailSink before A.5 lands).
    async fn select_sinks(&self, notif: &Notification) -> Result<Vec<Arc<dyn Sink>>, RouterError> {
        let routes = self.resolver.resolve(notif).await?;
        let mut chosen = self.apply_fanout(&routes).await;
        if chosen.is_empty() {
            // Last-resort fallback.  Keep the warning at info level —
            // operators may legitimately rely on this path when they're
            // mid-configuration; the spec calls this out as a feature,
            // not a misconfiguration alarm.
            tracing::info!(
                notification_id = %notif.id,
                "no resolved route had a registered + available sink; \
                 falling back to webui_inbox last-resort delivery",
            );
            if let Some(s) = self.registry.get(WEBUI_INBOX_SINK_ID) {
                chosen.push(s);
            }
        }
        Ok(chosen)
    }

    /// Map resolved routes to concrete sinks per their [`FanoutMode`].
    /// Routes are walked in priority order; the first route's fanout
    /// drives the selection algorithm.  Same-kind sinks across multiple
    /// routes are deduplicated.
    ///
    /// `NofM` is treated as `FirstAvailable` for A.3 — full N-of-M
    /// redundancy lands in A.6 alongside the response state machine.
    async fn apply_fanout(&self, routes: &[NotificationRoute]) -> Vec<Arc<dyn Sink>> {
        // Group routes by FanoutMode.  The router's behavior is
        // governed by the **first** (highest-priority) route's fanout —
        // if it's AllMatching we collect every route; if it's
        // FirstAvailable we walk in priority order and pick the first
        // available; if it's NofM we treat it as FirstAvailable.
        let Some(driver) = routes.first() else {
            return Vec::new();
        };

        // Materialize candidate sinks (in priority order) without
        // duplicates.  BTreeMap keeps the iteration order deterministic
        // for the AllMatching branch.
        let mut seen: BTreeMap<String, Arc<dyn Sink>> = BTreeMap::new();
        let mut ordered: Vec<Arc<dyn Sink>> = Vec::new();
        for r in routes {
            if let Some(sink) = self.lookup_sink_for_kind(&r.sink_kind) {
                let id = sink.sink_id().to_string();
                if seen.insert(id, sink.clone()).is_none() {
                    ordered.push(sink);
                }
            }
        }

        match driver.fanout {
            FanoutMode::AllMatching => {
                // Filter by availability so a misconfigured sink doesn't
                // wedge the fanout.  An unavailable sink is dropped
                // from the All set rather than failing the whole
                // dispatch.
                let mut out = Vec::with_capacity(ordered.len());
                for s in ordered {
                    if s.is_available().await {
                        out.push(s);
                    } else {
                        tracing::debug!(
                            sink_id = s.sink_id(),
                            "skipping unavailable sink in AllMatching fanout",
                        );
                    }
                }
                out
            }
            FanoutMode::FirstAvailable | FanoutMode::NofM { .. } => {
                // Walk priority order; pick the first available sink.
                for s in ordered {
                    if s.is_available().await {
                        return vec![s];
                    }
                }
                Vec::new()
            }
        }
    }

    /// Look up a sink in the registry by its `SinkKind` discriminator.
    /// Returns the first registered sink whose `sink_kind()` matches —
    /// for built-in kinds (WebUiInbox) this is unambiguous; for
    /// CommunicationChannel(*) variants the route's inner channel id
    /// would in principle drive the choice, but A.3 doesn't yet wire
    /// channel-adapter sinks, so the simple kind-match suffices.
    fn lookup_sink_for_kind(&self, kind: &SinkKind) -> Option<Arc<dyn Sink>> {
        let sinks = self.registry.list_kind(kind);
        // Tiebreak: prefer the WebUiInbox singleton when multiple sinks
        // claim the same kind (shouldn't happen for WebUiInbox at A.3
        // — there's exactly one — but we want the lookup to be
        // deterministic if a future test registers a mock alongside).
        sinks.into_iter().min_by_key(|s| s.sink_id().to_string())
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

        // 3. Pick sinks via the A.3 resolver + fanout selection.
        let sinks = self.select_sinks(&notif).await?;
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
