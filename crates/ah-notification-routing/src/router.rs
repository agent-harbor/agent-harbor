// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`NotificationRouter`] trait + its A.6 implementation, [`BasicNotificationRouter`].
//!
//! See `specs/Notification-Routing.md` § "Rust API for Sources"
//! for the wire contract.
//!
//!   1. Persist the [`Notification`].
//!   2. Resolve the matching routes via [`RouteResolver`] (full
//!      DelegatedAgent → User → Tenant → BuiltInDefault precedence chain).
//!   3. Map each resolved route's `sink_kind` to the matching
//!      `Arc<dyn Sink>` in the registry, applying the route's
//!      [`FanoutMode`].
//!   4. Create a [`Delivery`] per selected sink, call
//!      [`Sink::deliver`](crate::sink::Sink::deliver) — threading the
//!      route's `sink_config` blob through — and update the delivery
//!      + parent notification state.
//!
//! A.6 also lands:
//!   * [`Self::publish_and_await`] — registers a oneshot in the
//!     [`PendingAwaitRegistry`] keyed by notification id; the
//!     `/respond` REST handler resolves it.
//!   * Retraction: when a Delivery reaches `Responded`, sibling
//!     Deliveries are transitioned to `Superseded` and the matching
//!     `Sink::retract` is called best-effort.
//!   * `publish_and_await` bounded by `notification.expires_at` — the
//!     TTL reaper cancels the await when the row expires.

use crate::model::{
    Delivery, DeliveryState, FanoutMode, NewNotification, Notification, NotificationRecipient,
    NotificationRoute, NotificationState, ResponsePayload, SinkKind,
};
use crate::publish_await::{AwaitCancellation, AwaitOutcome, PendingAwaitRegistry};
use crate::resolver::{ResolverError, RouteResolver};
use crate::sink::{Sink, SinkError, SinkRegistry};
use crate::sinks::WEBUI_INBOX_SINK_ID;
use crate::state_machine::is_terminal_delivery;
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
    /// `publish_and_await` timed out: the notification's `expires_at`
    /// elapsed (or the default expiry window did) before a response
    /// arrived.  The notification's state is `Expired`.
    #[error("publish_and_await timeout: notification {0} expired before a response arrived")]
    Timeout(uuid::Uuid),
    /// `publish_and_await` was cancelled by the state machine — the
    /// parent notification transitioned to `Failed` or was reassigned.
    /// Carries the reason for forensics.
    #[error("publish_and_await cancelled: {0}")]
    Cancelled(String),
    /// `publish_and_await` was called against a notification that
    /// already has `expect_response = false`.  We accept the call but
    /// resolve immediately with `Acknowledge`; this variant covers the
    /// programmer-error case where the caller mis-typed the body.
    #[error("publish_and_await requires expect_response=true (notification {0})")]
    ExpectResponseRequired(uuid::Uuid),
    /// An ordinary answer to a notification only the person may answer (a
    /// browser handoff): it needs the person's credential
    /// ([`crate::person_answer`]).
    #[error(
        "notification {0} is answered only by the person: answer it from the signed-in inbox \
         (the WebUI or the desktop app) or the live page's remote view"
    )]
    PersonAnswerRequired(uuid::Uuid),
    /// A person's answer could not be recorded on the notification (it is
    /// not person-answered, or carries no handoff secret any more).
    #[error("cannot record the person's answer: {0}")]
    PersonAnswerUnavailable(String),
    /// [`BasicNotificationRouter::publish_level_triggered`] was given a
    /// kind that is not level-triggered
    /// ([`crate::model::NotificationKind::is_level_triggered`]). Whether a
    /// notification mirrors a condition is read from its kind everywhere
    /// else (a plain publish, a reassign, a response), so a condition of
    /// another kind could not stay one live item. Carries the kind's name.
    #[error("{0} is not level-triggered: publish a condition under a level-triggered kind")]
    NotLevelTriggered(String),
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

/// Result of [`BasicNotificationRouter::publish_level_triggered`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelTriggeredOutcome {
    /// The live notification mirroring the condition.
    pub notification: Notification,
    /// `true` when a fresh notification was created (first pass, or after
    /// a prior retraction); `false` when an existing live item was updated
    /// in place (no new delivery, no re-alert).
    pub created: bool,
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

    /// Publish a response-required notification and await the response
    /// via the in-process [`PendingAwaitRegistry`].
    ///
    /// Returns `RouterError::Timeout` when the notification's
    /// `expires_at` elapses without a response.  Returns
    /// `RouterError::Cancelled` when the notification's state machine
    /// rejects it (`Failed` from all-sinks-failed, or reassigned to a
    /// different recipient).
    async fn publish_and_await(
        &self,
        notif: NewNotification,
    ) -> Result<ResolvedNotification, RouterError>;
}

/// Default window for `publish_and_await` when the publish body
/// doesn't carry an explicit `expires_at`.  Five minutes.  Sources
/// that need longer must set `expires_at` explicitly.
pub const DEFAULT_AWAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// A.6 implementation of [`NotificationRouter`].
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
    /// Shared registry of in-flight `publish_and_await` resolvers.
    /// Built on construction; shared by every router instance the REST
    /// handler creates (the rest-server passes the same `Arc` in).
    awaiters: Arc<PendingAwaitRegistry>,
    /// Tenant id under which notifications get persisted.  Carried on
    /// the router so callers (the REST handler) can pass it once at
    /// construction time instead of threading it through every
    /// `publish` call.  The handler builds one router per request
    /// (cheap — both `store` and `registry` are `Arc`-shared).
    org_id: String,
}

impl BasicNotificationRouter {
    /// Build a router that uses the standard [`RouteResolver`] (with
    /// shipped built-in defaults from [`crate::builtin::builtin_routes`])
    /// and a fresh empty awaiters registry.  Suitable for tests that
    /// don't need to share the registry across requests.
    pub fn new(store: Arc<NotificationStore>, registry: SinkRegistry, org_id: String) -> Self {
        let resolver = Arc::new(RouteResolver::new(store.clone()));
        Self {
            store,
            registry,
            resolver,
            awaiters: Arc::new(PendingAwaitRegistry::new()),
            org_id,
        }
    }

    /// Build a router with an externally-constructed [`RouteResolver`]
    /// and [`PendingAwaitRegistry`].  Lets the dependency wiring share
    /// a single resolver + registry across the REST handlers + the
    /// in-process publish path.
    pub fn with_resolver_and_awaiters(
        store: Arc<NotificationStore>,
        registry: SinkRegistry,
        resolver: Arc<RouteResolver>,
        awaiters: Arc<PendingAwaitRegistry>,
        org_id: String,
    ) -> Self {
        Self {
            store,
            registry,
            resolver,
            awaiters,
            org_id,
        }
    }

    /// Backwards-compatible constructor: takes only a resolver, builds
    /// a fresh awaiters registry.  Used by A.3 wiring that didn't yet
    /// thread the registry.
    pub fn with_resolver(
        store: Arc<NotificationStore>,
        registry: SinkRegistry,
        resolver: Arc<RouteResolver>,
        org_id: String,
    ) -> Self {
        Self::with_resolver_and_awaiters(
            store,
            registry,
            resolver,
            Arc::new(PendingAwaitRegistry::new()),
            org_id,
        )
    }

    /// Borrow the shared awaiters registry — used by the REST handler
    /// that resolves pending awaits when a response arrives.
    pub fn awaiters(&self) -> &Arc<PendingAwaitRegistry> {
        &self.awaiters
    }

    /// Borrow the underlying store — used by the REST handler's
    /// /respond + /reassign endpoints to update state directly.
    pub fn store(&self) -> &Arc<NotificationStore> {
        &self.store
    }

    /// Borrow the sink registry — used by retraction (best-effort
    /// `Sink::retract` calls on siblings of a responded delivery).
    pub fn registry(&self) -> &SinkRegistry {
        &self.registry
    }

    /// Borrow the resolver — used by the /reassign handler to re-pick
    /// routes for the new recipient.
    pub fn resolver(&self) -> &Arc<RouteResolver> {
        &self.resolver
    }

    /// The tenant this router persists notifications under (fixed at
    /// construction).  Used by level-triggered sources that need to scope a
    /// `find_live_by_correlation` lookup to the same tenant a publish lands in.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    /// Resolve the list of `(sink, sink_config)` pairs to deliver `notif`
    /// to.  Returns a Vec sorted in route priority order; the caller
    /// materializes the final list per the [`FanoutMode`] semantics.
    ///
    /// Falls back to `[(webui_inbox, null)]` when:
    ///   * the resolver returns no matching routes (e.g. catch-all
    ///     built-in is disabled), OR
    ///   * none of the resolved routes' sinks are registered AND
    ///     available.
    ///
    /// The fallback is documented in the module docs and surfaces via
    /// the integration tests — it ensures notifications never silently
    /// drop, even when a misconfigured user rule routes to a sink kind
    /// that isn't wired (e.g. EmailSink before A.5 lands).
    async fn select_sinks(
        &self,
        notif: &Notification,
    ) -> Result<Vec<(Arc<dyn Sink>, serde_json::Value)>, RouterError> {
        let routes = self.resolver.resolve(notif).await?;
        // A.10b: a presence-aware driver route walks the user's reach order
        // (one target at a time, persisted); any other response-required
        // driver route with a failover chain arms it. Both need the
        // escalation engine; without one the A.3 behaviour stands.
        let escalator = self.registry.escalator();
        let mut chosen = match (escalator.as_ref(), routes.first()) {
            (Some(esc), Some(driver)) if driver.sink_kind == SinkKind::PresenceAware => {
                esc.start_walk(notif, driver).await?
            }
            (esc, driver) => {
                if let (Some(esc), Some(driver)) = (esc, driver) {
                    esc.arm_failover(notif, driver).await?;
                }
                self.apply_fanout(&routes).await
            }
        };
        // A request only the person answers (a browser handoff) always
        // reaches the person's inbox, whatever the routes say: they are
        // written without the person's credential on a single-user daemon,
        // so a route may add a sink (which then gets the request with its
        // secret redacted, `crate::person_answer::notification_for_sink`)
        // but never take the inbox delivery away
        // (`specs/Browser-Automation/Browser-Command.md` § "Who can answer").
        if crate::person_answer::requires_person_answer(notif)
            && !chosen.iter().any(|(sink, _)| sink.sink_id() == WEBUI_INBOX_SINK_ID)
        {
            if let Some(inbox) = self.registry.get(WEBUI_INBOX_SINK_ID) {
                tracing::info!(
                    notification_id = %notif.id,
                    "a person-answered request is delivered to the inbox besides its routes",
                );
                chosen.insert(0, (inbox, serde_json::Value::Null));
            }
        }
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
                chosen.push((s, serde_json::Value::Null));
            }
        }
        Ok(chosen)
    }

    /// Map resolved routes to concrete (sink, sink_config) pairs per
    /// their [`FanoutMode`].  Routes are walked in priority order; the
    /// first route's fanout drives the selection algorithm.  Same-kind
    /// sinks across multiple routes are deduplicated (the first
    /// route's `sink_config` wins on the dedup tiebreak).
    ///
    /// `NofM` is treated as `FirstAvailable` for A.6 — full N-of-M
    /// redundancy is deferred to a later milestone.
    async fn apply_fanout(
        &self,
        routes: &[NotificationRoute],
    ) -> Vec<(Arc<dyn Sink>, serde_json::Value)> {
        let Some(driver) = routes.first() else {
            return Vec::new();
        };

        // Materialize candidate (sink, sink_config) pairs in priority
        // order without duplicates.  BTreeMap keeps the iteration order
        // deterministic for the AllMatching branch; the first route
        // for each sink_id wins on the dedup tiebreak.
        let mut seen: BTreeMap<String, ()> = BTreeMap::new();
        let mut ordered: Vec<(Arc<dyn Sink>, serde_json::Value)> = Vec::new();
        for r in routes {
            if let Some(sink) = self.lookup_sink_for_kind(&r.sink_kind) {
                let id = sink.sink_id().to_string();
                if seen.insert(id, ()).is_none() {
                    ordered.push((sink, r.sink_config.clone()));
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
                for (s, cfg) in ordered {
                    if s.is_available().await {
                        out.push((s, cfg));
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
                for (s, cfg) in ordered {
                    if s.is_available().await {
                        return vec![(s, cfg)];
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
    /// would in principle drive the choice, but A.6 doesn't yet wire
    /// channel-adapter sinks, so the simple kind-match suffices.
    fn lookup_sink_for_kind(&self, kind: &SinkKind) -> Option<Arc<dyn Sink>> {
        let sinks = self.registry.list_kind(kind);
        // Tiebreak: prefer the WebUiInbox singleton when multiple sinks
        // claim the same kind (shouldn't happen for WebUiInbox — there's
        // exactly one — but we want the lookup to be deterministic if a
        // future test registers a mock alongside).
        sinks.into_iter().min_by_key(|s| s.sink_id().to_string())
    }

    /// Drive the publish state machine.  Shared by `publish`,
    /// `publish_and_await` and `publish_level_triggered`; returns the
    /// persisted notification in the state [`settled_state`] gives it:
    /// Completed / AwaitingResponse / Failed, or, for a notification that
    /// `mirrors_condition`, [`LIVE_CONDITION_STATE`] until it is retracted
    /// or expires.
    async fn publish_inner(
        &self,
        body: NewNotification,
        mirrors_condition: bool,
    ) -> Result<Notification, RouterError> {
        // 1. Persist the notification in Pending state.
        let mut notif = self.store.create_notification(&self.org_id, &body).await?;

        // A session recipient (published from outside the substrate with a
        // source token) gets no delivery from the router's sinks: it stays
        // `Pending`, stored in the inbox tables, until it is acknowledged or
        // expires. It must never fall through to the operator's channels
        // (`specs/Notification-Routing.md` § Publish from outside the
        // substrate, "When nobody reads it"), which the route resolution
        // below would do for a recipient no agent sink takes.
        // Its holder is reached outside the router: the hub sends the holder's
        // daemon the responsibility's standing entry, which that daemon
        // writes into the session's queue (Agent-Notification-Channel.md
        // ANC-AREQ3, `crate::agent_session_duties`).
        if matches!(notif.recipient, NotificationRecipient::Session { .. }) {
            tracing::debug!(
                notification_id = %notif.id,
                "a session recipient is stored without router deliveries",
            );
            return Ok(notif);
        }

        // 2. Move to Routing while we pick sinks.
        self.store
            .update_notification_state(&self.org_id, notif.id, NotificationState::Routing)
            .await?;
        notif.state = NotificationState::Routing;

        // 3. Pick (sink, sink_config) pairs via the A.6 resolver + fanout selection.
        let pairs = self.select_sinks(&notif).await?;
        if pairs.is_empty() {
            // `Failed`, or, for a condition mirror, live, so the source's
            // next pass finds it and tries again (`publish_level_triggered`)
            // instead of leaving one failed item per pass.
            let next_state = settled_state(notif.expect_response, false, mirrors_condition);
            self.store.update_notification_state(&self.org_id, notif.id, next_state).await?;
            notif.state = next_state;
            return Err(RouterError::NoSinkSelected(notif.id));
        }

        // 4. Move parent to Delivering, then create + deliver per sink.
        self.store
            .update_notification_state(&self.org_id, notif.id, NotificationState::Delivering)
            .await?;
        notif.state = NotificationState::Delivering;

        let mut any_success = false;
        let mut inline_response: Option<(uuid::Uuid, String, ResponsePayload)> = None;
        let mut errors: Vec<String> = Vec::new();
        for (sink, sink_config) in pairs {
            let delivery = self.store.create_delivery(notif.id, sink.sink_id()).await?;
            // Transition to Delivering before calling the sink so the
            // attempts counter advances.
            self.store
                .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
                .await?;
            // A person-answered request's secret goes to the inbox only.
            let for_sink = crate::person_answer::notification_for_sink(&notif, sink.sink_id());
            match sink.deliver(&for_sink, &delivery, &sink_config).await {
                Ok(receipt) => {
                    self.store
                        .set_delivery_external_ref(delivery.id, receipt.external_ref.as_deref())
                        .await?;
                    self.store
                        .update_delivery_state(delivery.id, DeliveryState::Delivered, None)
                        .await?;
                    any_success = true;
                    // A.7: webhook sinks may return a synchronous
                    // `ResponsePayload` in the receipt's
                    // `inline_response` field.  We record the FIRST one
                    // (subsequent successful deliveries in the same
                    // fanout that also carry an inline_response are
                    // ignored — the first responder wins, matching the
                    // /respond endpoint's first-wins semantics).
                    if inline_response.is_none() {
                        if let Some(payload) = receipt.inline_response {
                            inline_response =
                                Some((delivery.id, sink.sink_id().to_string(), payload));
                        }
                    }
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

        // 5. If a sink returned an inline response, apply it via the
        //    standard response state machine so the parent transitions
        //    to Completed (or stays in the relevant state if it was
        //    already terminal).  This also fans out to retract siblings
        //    and resolves any pending `publish_and_await` awaiter.
        if let Some((delivery_id, sink_id, payload)) = inline_response.take() {
            // Apply the response.  Errors here are non-fatal: we
            // already have at least one successful delivery so the
            // parent state will land in Completed via the standard path
            // even if this short-circuit fails.
            // A response to a condition mirror is an action on the
            // condition, not its end: it is recorded without completing
            // the parent (`record_level_triggered_response`).
            let recorded = if mirrors_condition {
                record_level_triggered_response(
                    &self.store,
                    &self.registry,
                    &self.org_id,
                    notif.id,
                    payload.clone(),
                    Some(&sink_id),
                )
                .await
            } else {
                record_response(
                    &self.store,
                    &self.registry,
                    &self.org_id,
                    notif.id,
                    payload.clone(),
                    Some(&sink_id),
                )
                .await
            };
            match recorded {
                Ok(Some(resolved)) => {
                    // Resolve any pending publish_and_await.  Returns
                    // false when no awaiter is registered — fine, it
                    // just means the publish was fire-and-forget.
                    let _ = self.awaiters.resolve(notif.id, resolved);
                    let _ = delivery_id; // touch for the future logger
                    // Parent is now Completed via record_response, or
                    // still live for a condition mirror.
                    if let Some(fresh) = self.store.get_notification(&self.org_id, notif.id).await?
                    {
                        return Ok(fresh);
                    }
                    if !mirrors_condition {
                        notif.state = NotificationState::Completed;
                    }
                    return Ok(notif);
                }
                Ok(None) => {
                    tracing::debug!(
                        notification_id = %notif.id,
                        sink_id = %sink_id,
                        "inline response received but parent is already terminal; ignoring",
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        notification_id = %notif.id,
                        sink_id = %sink_id,
                        error = %err,
                        "inline response failed to apply; falling through to standard state transition",
                    );
                }
            }
        }

        // 6. Resolve parent state (`settled_state`).  Success on any
        //    delivery ⇒ Completed (expect_response=false) or
        //    AwaitingResponse (expect_response=true).  Failure on every
        //    delivery ⇒ Failed (and any awaiter is cancelled in
        //    publish_and_await).  A condition mirror stays live instead of
        //    Completed or Failed.
        let next_state = settled_state(notif.expect_response, any_success, mirrors_condition);
        self.store.update_notification_state(&self.org_id, notif.id, next_state).await?;
        notif.state = next_state;

        if any_success {
            // Re-read so completed_at is reflected.
            if let Some(fresh) = self.store.get_notification(&self.org_id, notif.id).await? {
                Ok(fresh)
            } else {
                Ok(notif)
            }
        } else {
            Err(RouterError::AllSinksFailed(errors.join("; ")))
        }
    }
}

#[async_trait]
impl NotificationRouter for BasicNotificationRouter {
    async fn publish(&self, body: NewNotification) -> Result<Notification, RouterError> {
        // A level-triggered kind published under a correlation id mirrors
        // its condition even when the source calls `publish` directly: it
        // is redirected to the in-place update, not refused
        // (`specs/Notification-Routing.md` § "Level-triggered
        // (condition-mirrored) notifications": a publish whose
        // `correlation_id` matches a live notification is an in-place
        // update, not a new delivery).
        if mirrors_condition(&body) {
            return Ok(self.publish_level_triggered(body).await?.notification);
        }
        self.publish_inner(body, false).await
    }

    async fn publish_and_await(
        &self,
        body: NewNotification,
    ) -> Result<ResolvedNotification, RouterError> {
        if !body.expect_response {
            // Programmer error: publish_and_await semantically requires
            // expect_response=true.  Surface explicitly rather than
            // silently spinning on an unresolvable future.
            //
            // We still issue the publish to keep observability parity
            // (the caller sees the row in the inbox), but immediately
            // fail their await.
            let n = self.publish_inner(body, false).await?;
            return Err(RouterError::ExpectResponseRequired(n.id));
        }
        // Compute the timeout window from the notification body's
        // `expires_at` if present, else fall back to the default.  We
        // do this against `now` rather than against the persisted
        // `created_at` because the publish + state-machine walk takes
        // a finite (small) amount of time.
        let publish_started = Utc::now();
        let body_expires_at = body.expires_at;

        // 1. Issue the publish.  This persists the row, runs the
        //    fanout, and transitions to AwaitingResponse on success.
        // An awaited publish waits for a terminal answer, so it is never a
        // live condition mirror.
        let notif = self.publish_inner(body, false).await?;

        // 2. Insert the oneshot in the registry keyed by the
        //    notification id.  Do this AFTER publish so the response
        //    handler can never resolve before there's a sender to
        //    resolve — the response handler can't fire until the row
        //    is queryable, which requires publish to have committed.
        //    Race window: if the response races publish, the response
        //    handler will return 409 (no awaiter) until publish
        //    finishes; the awaiter then sees the recorded response
        //    via the synchronous re-fetch below.
        let rx = self.awaiters.insert(notif.id);

        // Before awaiting, check if a response landed during the
        // narrow window between `publish_inner` returning and
        // `insert(notif.id)` (the response REST handler may already
        // have recorded a Responded delivery + transitioned the
        // parent to Completed).  If so, resolve from the DB row.
        if let Ok(Some(fresh)) = self.store.get_notification(&self.org_id, notif.id).await {
            if fresh.state == NotificationState::Completed {
                // A response landed already.  Pull the responded
                // delivery + payload from the deliveries list.
                if let Some(resolved) = self.fetch_resolved_from_db(&fresh).await? {
                    // Take the sender out of the registry (we don't
                    // need it any more).
                    let _ = self.awaiters.take(notif.id);
                    return Ok(resolved);
                }
            }
        }

        // 3. Bound the wait.
        let now = Utc::now();
        let timeout = match body_expires_at {
            Some(exp) if exp > now => (exp - now).to_std().unwrap_or(DEFAULT_AWAIT_TIMEOUT),
            // If the body specified an expires_at that's already in
            // the past, give the caller one quick tick so any
            // racing /respond can deliver.  Tests that drive
            // expires_at=now+1s exercise this path.
            Some(_) => std::time::Duration::from_millis(1),
            None => DEFAULT_AWAIT_TIMEOUT,
        };
        // Carve off the time we already spent publishing so a long
        // publish doesn't eat into the source-supplied window.
        let publish_elapsed = (Utc::now() - publish_started)
            .to_std()
            .unwrap_or(std::time::Duration::from_millis(0));
        let timeout = timeout.saturating_sub(publish_elapsed);

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(AwaitOutcome::Resolved(boxed))) => Ok(*boxed),
            Ok(Ok(AwaitOutcome::Cancelled(reason))) => match reason {
                AwaitCancellation::Expired => Err(RouterError::Timeout(notif.id)),
                AwaitCancellation::Failed(msg) => {
                    Err(RouterError::Cancelled(format!("failed: {msg}")))
                }
                AwaitCancellation::Reassigned => {
                    Err(RouterError::Cancelled("reassigned".to_string()))
                }
            },
            Ok(Err(_)) => {
                // The sender was dropped without sending — this
                // shouldn't happen unless a panic raced the resolver.
                Err(RouterError::Cancelled(format!(
                    "awaiter dropped without resolving for notification {}",
                    notif.id
                )))
            }
            Err(_elapsed) => {
                // Take the awaiter out of the registry so a late
                // response doesn't leak the sender.
                let _ = self.awaiters.take(notif.id);
                // Mark the notification as Expired (best-effort: the
                // TTL reaper will also do this; we're racing it).
                let _ = self
                    .store
                    .update_notification_state(&self.org_id, notif.id, NotificationState::Expired)
                    .await;
                Err(RouterError::Timeout(notif.id))
            }
        }
    }
}

impl BasicNotificationRouter {
    /// Re-issue deliveries for an existing notification whose
    /// recipient was just rewritten by `/reassign`.  Picks new sinks
    /// against the supplied (mutated) notification view, creates fresh
    /// Delivery rows, and calls `Sink::deliver` per pair.  Transitions
    /// the parent to Delivering (and onward to AwaitingResponse /
    /// Completed / Failed) per the standard publish state machine.
    pub async fn reassign_deliveries(&self, notif: &Notification) -> Result<(), RouterError> {
        self.redeliver(notif, mirrors_condition_row(notif)).await
    }

    /// Select sinks for an existing notification and deliver it to them,
    /// leaving the parent in the state [`settled_state`] gives it.  Shared
    /// by [`Self::reassign_deliveries`] and the retry of a condition mirror
    /// that no sink has taken yet ([`Self::publish_level_triggered`]).
    async fn redeliver(
        &self,
        notif: &Notification,
        mirrors_condition: bool,
    ) -> Result<(), RouterError> {
        // A session recipient has no router deliveries (see `publish_inner`).
        if matches!(notif.recipient, NotificationRecipient::Session { .. }) {
            return Ok(());
        }
        // Move the parent to Routing (already-AwaitingResponse rows
        // bypass this guard via the handler's terminal-state check, so
        // we know we can transition).
        self.store
            .update_notification_state(&self.org_id, notif.id, NotificationState::Routing)
            .await?;

        let pairs = self.select_sinks(notif).await?;
        if pairs.is_empty() {
            // `Failed`, or live for a condition mirror (see `publish_inner`).
            let next_state = settled_state(notif.expect_response, false, mirrors_condition);
            self.store.update_notification_state(&self.org_id, notif.id, next_state).await?;
            return Err(RouterError::NoSinkSelected(notif.id));
        }
        self.store
            .update_notification_state(&self.org_id, notif.id, NotificationState::Delivering)
            .await?;
        let mut any_success = false;
        let mut errors: Vec<String> = Vec::new();
        for (sink, sink_config) in pairs {
            let delivery = self.store.create_delivery(notif.id, sink.sink_id()).await?;
            self.store
                .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
                .await?;
            // A person-answered request's secret goes to the inbox only.
            let for_sink = crate::person_answer::notification_for_sink(notif, sink.sink_id());
            match sink.deliver(&for_sink, &delivery, &sink_config).await {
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
        let next_state = settled_state(notif.expect_response, any_success, mirrors_condition);
        self.store.update_notification_state(&self.org_id, notif.id, next_state).await?;
        if any_success {
            Ok(())
        } else {
            Err(RouterError::AllSinksFailed(errors.join("; ")))
        }
    }

    /// Publish a **level-triggered** (condition-mirrored) notification.
    ///
    /// See `specs/Notification-Routing.md` § "Level-triggered
    /// (condition-mirrored) notifications".  Keyed by a stable
    /// `correlation_id`, a level-triggered source republishes on every
    /// evaluation pass:
    ///
    ///   * If a *live* (non-terminal) notification already exists for the
    ///     `(tenant, correlation_id)` pair, this is an **in-place update**
    ///     of that notification's `payload` — no new [`Delivery`], no
    ///     re-alert.  The recipient keeps seeing one item that stays current.
    ///     When no sink has taken that item yet (every earlier attempt
    ///     failed, or no sink was selected), this pass delivers the same
    ///     item again instead of creating another.
    ///   * Otherwise it is published normally (create + deliver).
    ///
    /// The item stays live after delivery, whether or not it expects a
    /// response, until [`Self::retract_by_correlation`] retracts it or it
    /// expires: one that expects no response stays live
    /// ([`LIVE_CONDITION_STATE`]) rather than `Completed`, and one no sink
    /// took stays live rather than `Failed`
    /// (the decision in
    /// `issues/2026-12-08-a-level-triggered-notification-that-expects-no-response-is-recreated-on-every-pass.org`,
    /// now in `specs/Notification-Routing.md`).  A completed item would be
    /// invisible to the next pass's lookup, which would publish and alert
    /// again on every pass, and to `retract_by_correlation`.
    ///
    /// The kind must be level-triggered
    /// ([`crate::model::NotificationKind::is_level_triggered`]), the rule
    /// every other path reads from the stored row; any other kind is refused
    /// with [`RouterError::NotLevelTriggered`] and nothing is stored.  A
    /// publish without a `correlation_id` has nothing to be found by and is
    /// published as an ordinary notification.
    ///
    /// Returns the resulting [`Notification`] plus whether it was newly
    /// created (`true`) or updated in place (`false`).  A pass on which every
    /// sink fails returns the sink error, as [`NotificationRouter::publish`]
    /// does; the item stays live for the next pass.
    pub async fn publish_level_triggered(
        &self,
        body: NewNotification,
    ) -> Result<LevelTriggeredOutcome, RouterError> {
        if !body.kind.is_level_triggered() {
            return Err(RouterError::NotLevelTriggered(format!("{:?}", body.kind)));
        }
        let Some(correlation_id) = body.correlation_id.clone() else {
            let notif = self.publish_inner(body, false).await?;
            return Ok(LevelTriggeredOutcome {
                notification: notif,
                created: true,
            });
        };
        if let Some(existing) =
            self.store.find_live_by_correlation(&self.org_id, &correlation_id).await?
        {
            // In-place update of the live item — mirror the current
            // condition without a new delivery or a re-alert.
            self.store
                .update_notification_payload(&self.org_id, existing.id, &body.payload)
                .await?;
            let refreshed = self
                .store
                .get_notification(&self.org_id, existing.id)
                .await?
                .unwrap_or(existing);
            // No sink has taken the item yet: deliver it now, to the sinks
            // this pass selects (a route may have been added since).
            if !self.was_delivered(&refreshed).await? {
                self.redeliver(&refreshed, mirrors_condition_row(&refreshed)).await?;
            }
            let refreshed = self
                .store
                .get_notification(&self.org_id, refreshed.id)
                .await?
                .unwrap_or(refreshed);
            return Ok(LevelTriggeredOutcome {
                notification: refreshed,
                created: false,
            });
        }
        let mirrors_condition = mirrors_condition(&body);
        let notif = self.publish_inner(body, mirrors_condition).await?;
        Ok(LevelTriggeredOutcome {
            notification: notif,
            created: true,
        })
    }

    /// Whether any sink has taken `notif`: one of its deliveries reached
    /// `Delivered`, or was acknowledged or answered after that.  A session
    /// recipient gets no router deliveries (see `publish_inner`) and counts
    /// as delivered, so it is never retried here.
    async fn was_delivered(&self, notif: &Notification) -> Result<bool, RouterError> {
        if matches!(notif.recipient, NotificationRecipient::Session { .. }) {
            return Ok(true);
        }
        let deliveries = self.store.list_deliveries(notif.id).await?;
        Ok(deliveries.iter().any(|d| {
            matches!(
                d.state,
                DeliveryState::Delivered | DeliveryState::Acknowledged | DeliveryState::Responded
            )
        }))
    }

    /// Source-initiated retraction of a level-triggered notification when
    /// its standing condition clears (the counterpart to the
    /// response-driven [`retract_siblings`]).  Every non-terminal
    /// [`Delivery`] for the live notification matching `correlation_id` is
    /// transitioned to `Superseded` and `Sink::retract`ed best-effort, and
    /// the parent moves to [`NotificationState::Retracted`].  Returns the
    /// id of the retracted notification, or `None` when no live item
    /// matched (idempotent — retracting an already-cleared condition is a
    /// no-op).
    pub async fn retract_by_correlation(
        &self,
        correlation_id: &str,
    ) -> Result<Option<uuid::Uuid>, RouterError> {
        let Some(notif) = self.store.find_live_by_correlation(&self.org_id, correlation_id).await?
        else {
            return Ok(None);
        };
        let deliveries = self.store.list_deliveries(notif.id).await?;
        for d in deliveries {
            if is_terminal_delivery(d.state) {
                continue;
            }
            if let Err(err) =
                self.store.update_delivery_state(d.id, DeliveryState::Superseded, None).await
            {
                tracing::warn!(
                    delivery_id = %d.id,
                    error = %err,
                    "failed to supersede delivery during retract_by_correlation",
                );
                continue;
            }
            if let Some(sink) = self.registry.get(&d.sink_id) {
                if let Err(err) = sink.retract(&d).await {
                    tracing::debug!(
                        sink_id = %d.sink_id,
                        delivery_id = %d.id,
                        error = %err,
                        "sink retract returned an error; superseded state already recorded",
                    );
                }
            }
        }
        self.store.mark_retracted(&self.org_id, notif.id).await?;
        Ok(Some(notif.id))
    }

    /// Re-build a [`ResolvedNotification`] from the database state.
    /// Called when a response landed during the narrow publish ↔
    /// insert race window.  Returns `Ok(None)` when no Responded
    /// delivery is recorded (the parent must have been marked
    /// Completed via the Acknowledge path).
    async fn fetch_resolved_from_db(
        &self,
        notif: &Notification,
    ) -> Result<Option<ResolvedNotification>, RouterError> {
        let deliveries = self.store.list_deliveries(notif.id).await?;
        for d in deliveries {
            if d.state == DeliveryState::Responded {
                if let (Some(payload), Some(at)) = (d.response_payload.clone(), d.responded_at) {
                    return Ok(Some(ResolvedNotification {
                        notification: notif.clone(),
                        response: payload,
                        responded_via_sink: d.sink_id.clone(),
                        responded_at: at,
                    }));
                }
            }
        }
        Ok(None)
    }
}

/// The state a notification's parent settles in once its deliveries ran.
///
/// Ordinarily: `AwaitingResponse` when a sink took it and it expects a
/// response, `Completed` when a sink took it and it expects none, `Failed`
/// when no sink took it.  A notification that mirrors a standing condition
/// (`mirrors_condition`, see
/// [`BasicNotificationRouter::publish_level_triggered`]) never settles in
/// `Completed` or `Failed`: it stays [`LIVE_CONDITION_STATE`] until its source
/// retracts it or it expires (`specs/Notification-Routing.md`
/// § "Level-triggered (condition-mirrored) notifications").
fn settled_state(
    expect_response: bool,
    any_success: bool,
    mirrors_condition: bool,
) -> NotificationState {
    match (any_success, expect_response, mirrors_condition) {
        (true, true, _) => NotificationState::AwaitingResponse,
        (true, false, false) => NotificationState::Completed,
        (false, _, false) => NotificationState::Failed,
        (_, _, true) => LIVE_CONDITION_STATE,
    }
}

/// The state a live condition mirror settles in after its deliveries ran,
/// whether or not a sink took it and whether or not it expects a response.
///
/// `Delivering` is a stopgap: no state in `specs/Notification-Routing.md`
/// § "Notification states" says "delivered, live, no response expected",
/// and `delivering` there means in flight. A dedicated live state is
/// proposed, awaiting its owner, in
/// `issues/2026-12-10-a-live-level-triggered-notification-has-no-state-of-its-own.org`;
/// adopting it changes this constant (plus the states table, the stored
/// enum, the REST contract and the inbox label that record names).
pub const LIVE_CONDITION_STATE: NotificationState = NotificationState::Delivering;

/// Whether a publish of `body` mirrors a standing condition: a
/// level-triggered kind ([`crate::model::NotificationKind::is_level_triggered`])
/// published under a `correlation_id` its source can find and retract it by.
/// The one rule every path reads ([`mirrors_condition_row`] for a stored
/// row); [`BasicNotificationRouter::publish_level_triggered`] refuses a kind
/// it would not hold for.
fn mirrors_condition(body: &NewNotification) -> bool {
    body.kind.is_level_triggered() && body.correlation_id.is_some()
}

/// [`mirrors_condition`] for a stored notification.
fn mirrors_condition_row(notif: &Notification) -> bool {
    notif.kind.is_level_triggered() && notif.correlation_id.is_some()
}

/// Map a [`SinkError`] to the appropriate terminal delivery state.
/// Retries / exponential backoff live in A.7 (webhook + SMS); here,
/// any sink failure pushes the delivery to `Failed`.  When the retry
/// path lands, this function moves to a per-route policy decision.
fn classify_sink_error_to_state(err: &SinkError) -> DeliveryState {
    match err {
        SinkError::Unavailable(_)
        | SinkError::Rejected(_)
        | SinkError::Transient(_)
        | SinkError::Internal(_) => DeliveryState::Failed,
    }
}

/// Deliver one notification to one more sink after publish: the next
/// target of a reach-order walk, or a failover hop (A.10b,
/// `crate::escalation`). The same delivery bookkeeping the publish loop
/// does — a `Delivery` row, `Delivering`, then `Delivered` with the sink's
/// receipt or the classified failure — without touching the parent's state,
/// which stays `AwaitingResponse`. Returns whether the sink accepted it.
pub(crate) async fn deliver_to_sink(
    store: &NotificationStore,
    notif: &Notification,
    sink: &Arc<dyn Sink>,
    sink_config: &serde_json::Value,
) -> Result<bool, StoreError> {
    let delivery = store.create_delivery(notif.id, sink.sink_id()).await?;
    store
        .update_delivery_state(delivery.id, DeliveryState::Delivering, None)
        .await?;
    let for_sink = crate::person_answer::notification_for_sink(notif, sink.sink_id());
    match sink.deliver(&for_sink, &delivery, sink_config).await {
        Ok(receipt) => {
            store
                .set_delivery_external_ref(delivery.id, receipt.external_ref.as_deref())
                .await?;
            store.update_delivery_state(delivery.id, DeliveryState::Delivered, None).await?;
            Ok(true)
        }
        Err(err) => {
            let msg = err.to_string();
            tracing::warn!(
                sink_id = sink.sink_id(),
                notification_id = %notif.id,
                error = %msg,
                "escalated delivery failed",
            );
            let _ = store.set_delivery_last_error(delivery.id, Some(&msg)).await;
            let _ = store
                .update_delivery_state(delivery.id, classify_sink_error_to_state(&err), None)
                .await;
            Ok(false)
        }
    }
}

/// Apply retraction on sibling Deliveries when one Delivery reaches
/// the `Responded` state.  For each sibling not yet in a terminal
/// state, transition it to `Superseded` and call `Sink::retract`
/// best-effort.  Errors from `retract` are logged but never bubble:
/// the parent notification has already committed to Completed.
///
/// Returns the number of siblings retracted (zero on the common path
/// where the notification only had a single delivery).
pub async fn retract_siblings(
    store: &NotificationStore,
    registry: &SinkRegistry,
    notif: &Notification,
    responded_delivery_id: uuid::Uuid,
) -> usize {
    let Ok(deliveries) = store.list_deliveries(notif.id).await else {
        return 0;
    };
    let mut retracted = 0usize;
    for d in deliveries {
        if d.id == responded_delivery_id {
            continue;
        }
        if is_terminal_delivery(d.state) {
            continue;
        }
        // Transition to Superseded first so concurrent reads see the
        // right state even if `Sink::retract` is slow.
        if let Err(err) = store.update_delivery_state(d.id, DeliveryState::Superseded, None).await {
            tracing::warn!(
                delivery_id = %d.id,
                error = %err,
                "failed to mark sibling delivery as superseded",
            );
            continue;
        }
        if let Some(sink) = registry.get(&d.sink_id) {
            if let Err(err) = sink.retract(&d).await {
                tracing::debug!(
                    sink_id = %d.sink_id,
                    delivery_id = %d.id,
                    error = %err,
                    "sink retract returned an error; superseded state already recorded",
                );
            }
        } else {
            tracing::debug!(
                sink_id = %d.sink_id,
                "sink no longer registered for retract; superseded state already recorded",
            );
        }
        retracted += 1;
    }
    retracted
}

/// Apply a typed response to a Delivery + parent Notification — the
/// state-machine core of the `/respond` endpoint.  Handles:
///   1. Picking the responder delivery (hinted by `sink_id_hint` if
///      present, else the first non-terminal `Delivered` delivery
///      keeps with the Acknowledge path's heuristic).
///   2. Transitioning the responder to [`DeliveryState::Responded`]
///      and recording the response payload.
///   3. Calling [`retract_siblings`] for fan-out cleanup.
///   4. Transitioning the parent notification to
///      [`NotificationState::Completed`].
///   5. Building a [`ResolvedNotification`] suitable for sending
///      through the awaiter registry.
///
/// Returns `Ok(None)` if the notification is already in a terminal
/// state — the caller maps this to HTTP 409 Conflict.
///
/// A notification only the person may answer
/// ([`crate::person_answer::requires_person_answer`], a browser handoff) is
/// refused with [`RouterError::PersonAnswerRequired`]: it is answered only
/// through [`crate::person_answer::record_person_answer`].
pub async fn record_response(
    store: &NotificationStore,
    registry: &SinkRegistry,
    org_id: &str,
    notification_id: uuid::Uuid,
    response: ResponsePayload,
    sink_id_hint: Option<&str>,
) -> Result<Option<ResolvedNotification>, RouterError> {
    refuse_person_answered(store, org_id, notification_id).await?;
    record_response_unchecked(
        store,
        registry,
        org_id,
        notification_id,
        response,
        sink_id_hint,
    )
    .await
}

/// Refuse an ordinary answer to a notification only the person may answer.
async fn refuse_person_answered(
    store: &NotificationStore,
    org_id: &str,
    notification_id: uuid::Uuid,
) -> Result<(), RouterError> {
    let notif =
        store
            .get_notification(org_id, notification_id)
            .await?
            .ok_or(RouterError::Store(StoreError::NotificationNotFound(
                notification_id,
            )))?;
    if crate::person_answer::requires_person_answer(&notif) && !notif.state.is_terminal() {
        tracing::warn!(
            target: "ah_audit",
            event = "person_answer_refused",
            notification_id = %notification_id,
            "refused an answer without the person's credential to a request only the person answers"
        );
        return Err(RouterError::PersonAnswerRequired(notification_id));
    }
    Ok(())
}

/// [`record_response`] without the person-answered check: the shared core of
/// it and [`crate::person_answer::record_person_answer`].
pub(crate) async fn record_response_unchecked(
    store: &NotificationStore,
    registry: &SinkRegistry,
    org_id: &str,
    notification_id: uuid::Uuid,
    response: ResponsePayload,
    sink_id_hint: Option<&str>,
) -> Result<Option<ResolvedNotification>, RouterError> {
    let notif =
        store
            .get_notification(org_id, notification_id)
            .await?
            .ok_or(RouterError::Store(StoreError::NotificationNotFound(
                notification_id,
            )))?;
    // Idempotency: if the notification is already in a terminal state,
    // tell the caller to surface 409 (the handler also looks at this). A
    // retracted notification was withdrawn by its source (nobody waits for
    // the answer any more), so a late answer must not revive it as
    // `Completed`.
    if matches!(
        notif.state,
        NotificationState::Completed
            | NotificationState::Failed
            | NotificationState::Expired
            | NotificationState::Retracted
    ) {
        return Ok(None);
    }

    let deliveries = store.list_deliveries(notification_id).await?;
    let target: Option<Delivery> = match sink_id_hint {
        Some(hint) => deliveries
            .iter()
            .find(|d| d.sink_id == hint && !is_terminal_delivery(d.state))
            .or_else(|| deliveries.iter().find(|d| d.sink_id == hint))
            .cloned(),
        None => deliveries
            .iter()
            .find(|d| matches!(d.state, DeliveryState::Delivered))
            .or_else(|| deliveries.iter().find(|d| !is_terminal_delivery(d.state)))
            .cloned(),
    };
    let target = target
        .ok_or_else(|| RouterError::Store(StoreError::NotificationNotFound(notification_id)))?;

    // Transition the chosen delivery to Responded + record payload.
    store
        .update_delivery_state(target.id, DeliveryState::Responded, Some(&response))
        .await?;

    // Retract siblings (best-effort).
    let _ = retract_siblings(store, registry, &notif, target.id).await;

    // Transition the parent to Completed.
    store
        .update_notification_state(org_id, notification_id, NotificationState::Completed)
        .await?;

    // Build the resolved notification.
    let fresh =
        store
            .get_notification(org_id, notification_id)
            .await?
            .ok_or(RouterError::Store(StoreError::NotificationNotFound(
                notification_id,
            )))?;
    let responded_at = Utc::now();
    Ok(Some(ResolvedNotification {
        notification: fresh,
        response,
        responded_via_sink: target.sink_id,
        responded_at,
    }))
}

/// Record a response to a **level-triggered** (condition-mirrored)
/// notification WITHOUT terminally completing the parent — the counterpart
/// to [`record_response`] for kinds where [`crate::model::NotificationKind::is_level_triggered`]
/// is true (e.g. [`crate::model::NotificationKind::ResourceCleanupSuggested`]).
///
/// A level-triggered item is a *live mirror* of a standing condition: a
/// response is an action on the current condition (e.g. "clean up the
/// selected subset"), not a terminal acknowledgement.  Driving the parent
/// to [`NotificationState::Completed`] (as [`record_response`] does) would
/// tear the mirror down even though the condition may still hold for the
/// unselected items.  This function therefore:
///
///   1. Picks the responder delivery (same heuristic as [`record_response`]).
///   2. Transitions it to [`DeliveryState::Responded`] and records the
///      response payload — so the action is captured durably in the store
///      and a daemon-side consumer (which owns the substrate providers) can
///      pick it up and execute it.
///   3. Leaves the parent notification in its current (non-terminal) state
///      so the source can keep updating it in place with the *remaining*
///      condition (via [`BasicNotificationRouter::publish_level_triggered`])
///      or retract it when the condition finally clears.
///
/// Returns the recorded [`ResolvedNotification`] (the parent is still
/// non-terminal), or `Ok(None)` when the parent is already terminal
/// (idempotent — the caller maps this to HTTP 409).
pub async fn record_level_triggered_response(
    store: &NotificationStore,
    _registry: &SinkRegistry,
    org_id: &str,
    notification_id: uuid::Uuid,
    response: ResponsePayload,
    sink_id_hint: Option<&str>,
) -> Result<Option<ResolvedNotification>, RouterError> {
    refuse_person_answered(store, org_id, notification_id).await?;
    let notif =
        store
            .get_notification(org_id, notification_id)
            .await?
            .ok_or(RouterError::Store(StoreError::NotificationNotFound(
                notification_id,
            )))?;
    if notif.state.is_terminal() {
        return Ok(None);
    }

    let deliveries = store.list_deliveries(notification_id).await?;
    let target: Option<Delivery> = match sink_id_hint {
        Some(hint) => deliveries
            .iter()
            .find(|d| d.sink_id == hint && !is_terminal_delivery(d.state))
            .or_else(|| deliveries.iter().find(|d| d.sink_id == hint))
            .cloned(),
        None => deliveries
            .iter()
            .find(|d| matches!(d.state, DeliveryState::Delivered))
            .or_else(|| deliveries.iter().find(|d| !is_terminal_delivery(d.state)))
            .cloned(),
    };
    let target = target
        .ok_or_else(|| RouterError::Store(StoreError::NotificationNotFound(notification_id)))?;

    // Record the response on the responder delivery. Crucially we do NOT
    // transition the parent notification — it must persist as the live
    // mirror of the remaining condition.
    store
        .update_delivery_state(target.id, DeliveryState::Responded, Some(&response))
        .await?;

    let fresh =
        store
            .get_notification(org_id, notification_id)
            .await?
            .ok_or(RouterError::Store(StoreError::NotificationNotFound(
                notification_id,
            )))?;
    let responded_at = Utc::now();
    Ok(Some(ResolvedNotification {
        notification: fresh,
        response,
        responded_via_sink: target.sink_id,
        responded_at,
    }))
}

/// Helper used by callers who want to bypass the trait dispatch — e.g.
/// the REST handler that needs a concrete `org_id` + a one-shot
/// publish.  Equivalent to constructing a [`BasicNotificationRouter`]
/// and calling `publish`.
///
/// (`BasicNotificationRouter` is cheap to construct — both `store` and
/// `registry` are `Arc`-shared — so the handler builds one per request.)
pub async fn publish_with(
    store: &Arc<NotificationStore>,
    registry: &SinkRegistry,
    org_id: &str,
    body: NewNotification,
) -> Result<Notification, RouterError> {
    let router = BasicNotificationRouter::new(store.clone(), registry.clone(), org_id.to_string());
    router.publish(body).await
}

/// How often [`await_response_in_store`] re-reads the notification.
pub const DEFAULT_STORE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Wait for notification `id` to be answered, reading its state from the
/// **store** rather than from an in-process awaiter.
///
/// [`BasicNotificationRouter::publish_and_await`] is resolved by the
/// in-process [`PendingAwaitRegistry`], which only the process serving
/// `POST /notifications/{id}/respond` holds. A source in another process
/// that shares the store (an `ah browser run-script` publishing into the
/// local daemon's database while the person answers through the daemon's
/// REST API or WebUI) never sees that oneshot fire, so it observes the
/// durable outcome instead: the parent notification's state, and the
/// response payload recorded on its responded delivery.
///
/// - `Completed` with a responded delivery: `Ok` with that response.
/// - `Expired`, or `deadline` passed while still open: `Timeout` (the row is
///   marked `Expired` when this call is the one noticing the deadline).
/// - `Failed`, `Retracted`, or `Completed` without a recorded response:
///   `Cancelled` with the reason.
pub async fn await_response_in_store(
    store: &NotificationStore,
    org_id: &str,
    id: uuid::Uuid,
    deadline: Option<DateTime<Utc>>,
    poll_interval: std::time::Duration,
) -> Result<ResolvedNotification, RouterError> {
    let poll_interval = poll_interval.max(std::time::Duration::from_millis(10));
    loop {
        let notif = store
            .get_notification(org_id, id)
            .await?
            .ok_or(RouterError::Store(StoreError::NotificationNotFound(id)))?;
        match notif.state {
            NotificationState::Completed => {
                return match resolved_from_deliveries(store, &notif).await? {
                    Some(resolved) => Ok(resolved),
                    None => Err(RouterError::Cancelled(
                        "completed without a recorded response".to_string(),
                    )),
                };
            }
            NotificationState::Expired => return Err(RouterError::Timeout(id)),
            NotificationState::Failed => {
                return Err(RouterError::Cancelled("failed".to_string()));
            }
            NotificationState::Retracted => {
                return Err(RouterError::Cancelled("retracted".to_string()));
            }
            NotificationState::Pending
            | NotificationState::Routing
            | NotificationState::Delivering
            | NotificationState::AwaitingResponse => {}
        }
        let now = Utc::now();
        let wait = match deadline {
            Some(deadline) if deadline <= now => {
                // Expire the row so the inbox stops offering it, unless a
                // response won the race in the meantime (the guarded
                // update leaves a terminal row alone).
                store.expire_if_open(org_id, id).await?;
                if let Some(fresh) = store.get_notification(org_id, id).await? {
                    if fresh.state == NotificationState::Completed {
                        continue;
                    }
                }
                return Err(RouterError::Timeout(id));
            }
            Some(deadline) => (deadline - now).to_std().unwrap_or_default().min(poll_interval),
            None => poll_interval,
        };
        tokio::time::sleep(wait).await;
    }
}

/// Source-initiated withdrawal of open notification `id` by its id: the
/// parent moves to [`NotificationState::Retracted`] (unless it already
/// reached a terminal state, e.g. a response won the race), then every
/// non-terminal [`Delivery`] is moved to `Superseded` and
/// `Sink::retract`ed best-effort, as `specs/Notification-Routing.md`
/// describes for a source-initiated retraction (sinks that support it, the
/// WebUI inbox among them, drop the item). The parent moves first so a
/// concurrent [`record_response`] already sees it terminal.
///
/// Returns whether this call withdrew it. Used by a requester that stops
/// waiting (an `ah browser` run that ended while its handoff was open).
pub async fn retract_open_notification(
    store: &NotificationStore,
    registry: &SinkRegistry,
    org_id: &str,
    id: uuid::Uuid,
) -> Result<bool, RouterError> {
    if !store.retract_if_open(org_id, id).await? {
        return Ok(false);
    }
    for d in store.list_deliveries(id).await? {
        if is_terminal_delivery(d.state) {
            continue;
        }
        if let Err(err) = store.update_delivery_state(d.id, DeliveryState::Superseded, None).await {
            tracing::warn!(
                delivery_id = %d.id,
                error = %err,
                "failed to supersede delivery of a withdrawn notification",
            );
            continue;
        }
        if let Some(sink) = registry.get(&d.sink_id) {
            if let Err(err) = sink.retract(&d).await {
                tracing::debug!(
                    sink_id = %d.sink_id,
                    delivery_id = %d.id,
                    error = %err,
                    "sink retract returned an error; superseded state already recorded",
                );
            }
        }
    }
    Ok(true)
}

/// The response recorded on `notif`'s responded delivery, if any.
async fn resolved_from_deliveries(
    store: &NotificationStore,
    notif: &Notification,
) -> Result<Option<ResolvedNotification>, RouterError> {
    for delivery in store.list_deliveries(notif.id).await? {
        if delivery.state == DeliveryState::Responded {
            if let (Some(payload), Some(at)) = (delivery.response_payload, delivery.responded_at) {
                return Ok(Some(ResolvedNotification {
                    notification: notif.clone(),
                    response: payload,
                    responded_via_sink: delivery.sink_id,
                    responded_at: at,
                }));
            }
        }
    }
    Ok(None)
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
            trust: crate::model::Trust::Substrate,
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
    async fn publish_and_await_resolves_when_response_arrives() {
        let (router, store, _tmp) = fresh_router().await;
        let registry = router.registry().clone();
        let awaiters = router.awaiters().clone();
        let store_for_responder = store.clone();
        let mut body = sample_body();
        body.expect_response = true;
        body.expires_at = Some(Utc::now() + chrono::Duration::seconds(30));

        // Concurrently issue a /respond after a brief delay.  The
        // publish_and_await future should resolve.
        let responder = tokio::spawn(async move {
            // Yield to let publish_and_await register the awaiter.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            // Find the awaiting notification.  We use a polling loop
            // since we don't have its id yet (the publisher hasn't
            // returned).
            for _ in 0..50 {
                let rows = sqlx::query_as::<_, (String,)>(
                    "SELECT id FROM notifications WHERE state = 'awaiting_response' LIMIT 1",
                )
                .fetch_all(store_for_responder.pool())
                .await
                .unwrap_or_default();
                if let Some((id_str,)) = rows.first() {
                    let id = uuid::Uuid::parse_str(id_str).expect("parse");
                    let resolved = record_response(
                        &store_for_responder,
                        &registry,
                        "tenant-A",
                        id,
                        ResponsePayload::Acknowledge,
                        None,
                    )
                    .await
                    .expect("record")
                    .expect("resolved");
                    awaiters.resolve(id, resolved);
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("never observed awaiting_response notification");
        });

        let resolved = router.publish_and_await(body).await.expect("await");
        assert_eq!(resolved.notification.state, NotificationState::Completed);
        assert_eq!(resolved.response, ResponsePayload::Acknowledge);
        responder.await.expect("responder");
    }

    #[tokio::test]
    async fn publish_and_await_times_out_when_expires_at_elapses() {
        let (router, _store, _tmp) = fresh_router().await;
        let mut body = sample_body();
        body.expect_response = true;
        body.expires_at = Some(Utc::now() + chrono::Duration::milliseconds(150));
        let err = router.publish_and_await(body).await.expect_err("timeout");
        assert!(matches!(err, RouterError::Timeout(_)), "got {err:?}");
    }

    // ---- Level-triggered (condition-mirrored) notifications ----------------
    //
    // `specs/Notification-Routing.md` § "Level-triggered (condition-mirrored)
    // notifications": the item mirrors a standing condition, "update[s] as it
    // changes, and disappear[s] when it clears — never accumulate one stale
    // item per evaluation pass". The issue record
    // `issues/2026-12-08-a-level-triggered-notification-that-expects-no-response-is-recreated-on-every-pass.org`
    // decided that such an item stays live after delivery until it is
    // retracted or expires, whether or not it expects a response.

    /// A non-actionable level-triggered condition (the shape of
    /// `balance:deficit:<pool>:<resource>` in
    /// `specs/Fleet-Balance/Balance-Model.md` § Deficits): no response, a
    /// stable correlation id, a title that changes as the condition does.
    fn condition_body(title: &str) -> NewNotification {
        let mut body = sample_body();
        body.kind = NotificationKind::ResourceCleanupSuggested;
        body.expect_response = false;
        body.correlation_id = Some("balance:deficit:pool-a:cpu".to_string());
        body.payload.title = title.to_string();
        body
    }

    /// Every notification the test recipient has, in any state.
    async fn all_for_recipient(store: &NotificationStore) -> Vec<Notification> {
        store
            .list_notifications(
                "tenant-A",
                &NotificationRecipient::User("user-1".to_string()),
                &crate::store::ListNotificationsFilters::default(),
            )
            .await
            .expect("list")
    }

    #[tokio::test]
    async fn router_level_triggered_without_response_stays_one_item_across_passes() {
        let (router, store, _tmp) = fresh_router().await;

        let first = router.publish_level_triggered(condition_body("pass 1")).await.expect("pass 1");
        assert!(first.created, "the first pass creates the item");
        assert!(
            !first.notification.state.is_terminal(),
            "a delivered level-triggered item stays live, got {:?}",
            first.notification.state,
        );

        for pass in 2..=4 {
            let title = format!("pass {pass}");
            let out = router.publish_level_triggered(condition_body(&title)).await.expect("pass");
            assert!(
                !out.created,
                "pass {pass} must update the item, not create one"
            );
            assert_eq!(out.notification.id, first.notification.id);
            assert_eq!(
                out.notification.payload.title, title,
                "pass {pass} mirrors the condition"
            );
        }

        let items = all_for_recipient(&store).await;
        assert_eq!(items.len(), 1, "several passes leave one item: {items:?}");
        // One delivery: the later passes do not alert again.
        let deliveries = store.list_deliveries(first.notification.id).await.expect("deliveries");
        assert_eq!(deliveries.len(), 1, "no re-alert: {deliveries:?}");

        // The condition clears: the source retracts the item it published.
        let retracted = router
            .retract_by_correlation("balance:deficit:pool-a:cpu")
            .await
            .expect("retract");
        assert_eq!(retracted, Some(first.notification.id));
        let after = store
            .get_notification("tenant-A", first.notification.id)
            .await
            .expect("get")
            .expect("row");
        assert_eq!(after.state, NotificationState::Retracted);
        let deliveries = store.list_deliveries(first.notification.id).await.expect("deliveries");
        assert_eq!(deliveries[0].state, DeliveryState::Superseded);

        // The condition holds again: a new item mirrors it.
        let again = router.publish_level_triggered(condition_body("again")).await.expect("again");
        assert!(again.created);
        assert_ne!(again.notification.id, first.notification.id);
    }

    /// An inbox that refuses every delivery while `failing` is set.
    struct FlakyInbox {
        inner: WebUiInboxSink,
        failing: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl Sink for FlakyInbox {
        fn sink_id(&self) -> &str {
            self.inner.sink_id()
        }
        fn sink_kind(&self) -> SinkKind {
            self.inner.sink_kind()
        }
        fn capabilities(&self) -> crate::model::SinkCapabilities {
            self.inner.capabilities()
        }
        async fn deliver(
            &self,
            notif: &Notification,
            delivery: &Delivery,
            sink_config: &serde_json::Value,
        ) -> Result<crate::model::DeliveryReceipt, SinkError> {
            if self.failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(SinkError::Unavailable(
                    "inbox down for the test".to_string(),
                ));
            }
            self.inner.deliver(notif, delivery, sink_config).await
        }
        async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
            self.inner.retract(delivery).await
        }
        async fn is_available(&self) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn router_level_triggered_whose_sinks_all_fail_is_retried_on_the_same_item() {
        let (router, store, _tmp) = fresh_router().await;
        let flaky = Arc::new(FlakyInbox {
            inner: WebUiInboxSink::new(store.clone()),
            failing: std::sync::atomic::AtomicBool::new(true),
        });
        // Replaces the inbox `fresh_router` registered (same sink id).
        router.registry.register(flaky.clone());

        let err = router
            .publish_level_triggered(condition_body("pass 1"))
            .await
            .expect_err("every sink fails on the first pass");
        assert!(matches!(err, RouterError::AllSinksFailed(_)), "got {err:?}");

        // The source keeps publishing while the condition holds; the sinks
        // still fail. No pass leaves a second item.
        let _ = router
            .publish_level_triggered(condition_body("pass 2"))
            .await
            .expect_err("still failing");
        assert_eq!(all_for_recipient(&store).await.len(), 1);

        // The sink recovers: the next pass delivers the same item.
        flaky.failing.store(false, std::sync::atomic::Ordering::SeqCst);
        let out = router.publish_level_triggered(condition_body("pass 3")).await.expect("pass 3");
        assert!(
            !out.created,
            "the item failed before must be delivered, not recreated"
        );
        assert_eq!(out.notification.payload.title, "pass 3");
        assert!(
            !out.notification.state.is_terminal(),
            "got {:?}",
            out.notification.state
        );
        let delivered =
            |ds: &[Delivery]| ds.iter().filter(|d| d.state == DeliveryState::Delivered).count();
        let deliveries = store.list_deliveries(out.notification.id).await.expect("deliveries");
        assert_eq!(delivered(&deliveries), 1, "{deliveries:?}");

        // Once delivered, a later pass updates it without alerting again.
        let out4 = router.publish_level_triggered(condition_body("pass 4")).await.expect("pass 4");
        assert!(!out4.created);
        let after = store.list_deliveries(out.notification.id).await.expect("deliveries");
        assert_eq!(
            after.len(),
            deliveries.len(),
            "no re-alert after delivery: {after:?}"
        );
        assert_eq!(all_for_recipient(&store).await.len(), 1);

        // And the item can be retracted when the condition clears.
        let retracted = router
            .retract_by_correlation("balance:deficit:pool-a:cpu")
            .await
            .expect("retract");
        assert_eq!(retracted, Some(out.notification.id));
    }

    /// `specs/Notification-Routing.md` § "Level-triggered (condition-mirrored)
    /// notifications": "the router treats a publish whose `correlation_id`
    /// matches a live notification as an in-place update". A source that
    /// calls plain `publish` for a level-triggered kind is redirected to that
    /// update, not refused and not given a second item.
    #[tokio::test]
    async fn router_plain_publish_of_a_level_triggered_kind_updates_in_place() {
        let (router, store, _tmp) = fresh_router().await;
        let first = router.publish(condition_body("pass 1")).await.expect("pass 1");
        assert!(!first.state.is_terminal(), "got {:?}", first.state);

        let second = router.publish(condition_body("pass 2")).await.expect("pass 2");
        assert_eq!(
            second.id, first.id,
            "the live item is updated, not duplicated"
        );
        assert_eq!(second.payload.title, "pass 2");

        assert_eq!(all_for_recipient(&store).await.len(), 1);
        let deliveries = store.list_deliveries(first.id).await.expect("deliveries");
        assert_eq!(deliveries.len(), 1, "no re-alert: {deliveries:?}");

        // The redirect is for level-triggered kinds only: an ordinary kind
        // published twice under one correlation id is two notifications.
        let mut ordinary = sample_body();
        ordinary.correlation_id = Some("thread:1".to_string());
        let a = router.publish(ordinary.clone()).await.expect("a");
        let b = router.publish(ordinary).await.expect("b");
        assert_ne!(a.id, b.id);
        assert_eq!(a.state, NotificationState::Completed);
    }

    /// Whether a notification mirrors a condition is a property of its kind
    /// (`NotificationKind::is_level_triggered`), the one rule `publish`,
    /// `reassign_deliveries` and the response handler read. A level-triggered
    /// publish of any other kind would stay live at first and then be
    /// completed by a reassign, recreated and re-alerted on the next pass,
    /// so it is refused and stores nothing.
    #[tokio::test]
    async fn router_level_triggered_publish_refuses_a_kind_that_is_not_level_triggered() {
        let (router, store, _tmp) = fresh_router().await;
        let mut body = condition_body("deficit");
        body.kind = NotificationKind::TaskCompletion;
        assert!(!body.kind.is_level_triggered());

        let out = router.publish_level_triggered(body).await;
        let err = out.expect_err("an ordinary kind is not a condition mirror");
        assert!(
            err.to_string().contains("not level-triggered"),
            "the error names the rule: {err}"
        );
        assert!(
            all_for_recipient(&store).await.is_empty(),
            "nothing is stored"
        );
    }

    /// A reassign (`POST /notifications/{id}/reassign`) delivers the item
    /// again but must leave a condition mirror live: a reassigned item that
    /// settled in `Completed` would be recreated, and alert again, on the
    /// source's next pass.
    #[tokio::test]
    async fn router_reassign_keeps_a_level_triggered_item_live() {
        let (router, store, _tmp) = fresh_router().await;
        let first = router.publish_level_triggered(condition_body("pass 1")).await.expect("pass 1");
        assert!(first.created);

        router.reassign_deliveries(&first.notification).await.expect("reassign");
        let after = store
            .get_notification("tenant-A", first.notification.id)
            .await
            .expect("get")
            .expect("row");
        assert!(
            !after.state.is_terminal(),
            "a reassign keeps it live, got {:?}",
            after.state
        );

        let next = router.publish_level_triggered(condition_body("pass 2")).await.expect("pass 2");
        assert!(!next.created, "the next pass updates the reassigned item");
        assert_eq!(next.notification.id, first.notification.id);
        assert_eq!(all_for_recipient(&store).await.len(), 1);
    }
}
