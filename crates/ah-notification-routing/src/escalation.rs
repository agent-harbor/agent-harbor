// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reach-order walk and failover execution (Notification-Routing
//! A.10b; `specs/Notification-Routing.md` § Presence-Aware Resolution and
//! § Failover execution).
//!
//! * At publish, a `PresenceAware` driver route delivers to the inbox (always,
//!   silently) and to the **first** target of the user's reach order that
//!   resolves to a registered, available sink. Nothing else rings.
//! * For a response-required notification the walk's position is persisted
//!   in `notification_escalations`; [`Escalator::run_once_at`] advances it
//!   when the current target's timeout runs out, one target at a time.
//!   Earlier deliveries stay answerable.
//! * Past the last target, and for any other response-required route that
//!   has a `failover`, the router follows `FailoverChain::next_route_id`, up
//!   to `max_escalations`, each hop along the next route's own failover.
//! * A response at any point completes the notification (and retracts its
//!   other deliveries, `router::retract_siblings`); the next sweep sees the
//!   terminal state and drops the row.

use crate::model::{
    Notification, NotificationRecipient, NotificationRoute, NotificationState, SinkKind,
};
use crate::presence::PresenceTracker;
use crate::reach::{ReachEntry, choose_reach_order, resolve_target, step_timeout};
use crate::resolver::RouteResolver;
use crate::router::deliver_to_sink;
use crate::sink::{Sink, SinkRegistry};
use crate::sinks::WEBUI_INBOX_SINK_ID;
use crate::store::{EscalationRow, NotificationStore, StoreError};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

/// How often the background sweep looks for due escalations. Calls must
/// move on within about a second of a target's timeout (A.10d), so the sweep
/// runs twice a second; the query is one indexed range scan.
pub const DEFAULT_ESCALATION_INTERVAL: Duration = Duration::from_millis(500);

/// Drives reach-order walks and failover chains.
pub struct Escalator {
    store: Arc<NotificationStore>,
    registry: SinkRegistry,
    resolver: Arc<RouteResolver>,
    presence: Arc<dyn PresenceTracker>,
    /// `[notification.routing] reach_order` from the TOML, if set.
    toml_reach_order: Option<Value>,
}

/// A sink chosen for delivery, with the configuration to deliver with.
pub type Chosen = (Arc<dyn Sink>, Value);

impl Escalator {
    pub fn new(
        store: Arc<NotificationStore>,
        registry: SinkRegistry,
        resolver: Arc<RouteResolver>,
        presence: Arc<dyn PresenceTracker>,
        toml_reach_order: Option<Value>,
    ) -> Self {
        Self {
            store,
            registry,
            resolver,
            presence,
            toml_reach_order,
        }
    }

    async fn reach_order(
        &self,
        notif: &Notification,
        route: &NotificationRoute,
        user_id: &str,
    ) -> Vec<ReachEntry> {
        let pref =
            self.store
                .get_reach_preference(&notif.org_id, user_id)
                .await
                .unwrap_or_else(|err| {
                    tracing::warn!(%err, "cannot read the user's reach order; using the defaults");
                    None
                });
        choose_reach_order(
            &route.sink_config,
            pref.as_ref(),
            self.toml_reach_order.as_ref(),
        )
    }

    fn failover_timeout(route: &NotificationRoute) -> Option<u32> {
        route.failover.as_ref().map(|f| f.timeout_secs)
    }

    /// The first target at or after `from` that resolves to a registered,
    /// available sink not already delivered to; with its index and timeout.
    async fn next_target(
        &self,
        notif: &Notification,
        route: &NotificationRoute,
        user_id: &str,
        order: &[ReachEntry],
        from: usize,
        delivered: &[String],
    ) -> Option<(usize, Chosen, Duration)> {
        for (index, entry) in order.iter().enumerate().skip(from) {
            let timeout = step_timeout(
                entry,
                notif.urgency,
                &route.sink_config,
                Self::failover_timeout(route),
            );
            let Some(target) = resolve_target(
                entry,
                self.presence.as_ref(),
                &notif.org_id,
                user_id,
                &route.sink_config,
                timeout,
            )
            .await
            else {
                continue;
            };
            if delivered.iter().any(|d| d == &target.sink_id) {
                // One delivery per sink: a device or channel already notified
                // stays answerable rather than being notified twice.
                continue;
            }
            let Some(sink) = self.registry.get(&target.sink_id) else {
                continue;
            };
            if !sink.is_available().await {
                continue;
            }
            return Some((index, (sink, target.sink_config), timeout));
        }
        None
    }

    /// Start a `PresenceAware` walk at publish: the inbox plus the first
    /// target that resolves. Persists the walk when the notification expects
    /// a response.
    pub async fn start_walk(
        &self,
        notif: &Notification,
        route: &NotificationRoute,
    ) -> Result<Vec<Chosen>, StoreError> {
        let mut chosen: Vec<Chosen> = Vec::new();
        if let Some(inbox) = self.registry.get(WEBUI_INBOX_SINK_ID) {
            chosen.push((inbox, Value::Null));
        }
        let NotificationRecipient::User(user_id) = &notif.recipient else {
            // Roles and services have no whereabouts; the inbox serves them.
            return Ok(chosen);
        };
        let order = self.reach_order(notif, route, user_id).await;
        let first = self.next_target(notif, route, user_id, &order, 0, &[]).await;
        let (next_index, timeout) = match &first {
            Some((index, _, timeout)) => (index + 1, *timeout),
            None => (
                order.len(),
                Duration::from_secs(u64::from(Self::failover_timeout(route).unwrap_or(0))),
            ),
        };
        if let Some((_, pair, _)) = first {
            chosen.push(pair);
        }
        // Informational notifications go to the first target only (step 4).
        if notif.expect_response && (next_index < order.len() || route.failover.is_some()) {
            self.store
                .put_escalation(&EscalationRow {
                    notification_id: notif.id,
                    org_id: notif.org_id.clone(),
                    route_id: None,
                    target_index: u32::try_from(next_index).unwrap_or(u32::MAX),
                    deadline: Utc::now() + chrono::Duration::from_std(timeout).unwrap_or_default(),
                    escalations: 0,
                })
                .await?;
        }
        Ok(chosen)
    }

    /// Arm the failover chain of a response-required notification whose
    /// driver route is not presence-aware.
    pub async fn arm_failover(
        &self,
        notif: &Notification,
        route: &NotificationRoute,
    ) -> Result<(), StoreError> {
        let Some(failover) = &route.failover else {
            return Ok(());
        };
        if !notif.expect_response || failover.max_escalations == 0 {
            return Ok(());
        }
        self.store
            .put_escalation(&EscalationRow {
                notification_id: notif.id,
                org_id: notif.org_id.clone(),
                route_id: None,
                target_index: u32::MAX,
                deadline: Utc::now() + chrono::Duration::seconds(i64::from(failover.timeout_secs)),
                escalations: 0,
            })
            .await
    }

    /// The route a failover hop follows: the row's current route, else the
    /// notification's resolved driver route.
    async fn current_route(
        &self,
        notif: &Notification,
        row: &EscalationRow,
    ) -> Option<NotificationRoute> {
        if let Some(id) = row.route_id {
            return self.store.get_route(&notif.org_id, id).await.ok();
        }
        self.resolver.resolve(notif).await.ok()?.into_iter().next()
    }

    fn sink_for_kind(&self, kind: &SinkKind) -> Option<Arc<dyn Sink>> {
        self.registry
            .list_kind(kind)
            .into_iter()
            .min_by_key(|s| s.sink_id().to_string())
    }

    /// Advance every escalation due at `now`. Returns the number of rows
    /// handled. Tests call this directly with an explicit clock.
    pub async fn run_once_at(&self, now: DateTime<Utc>) -> Result<usize, StoreError> {
        let rows = self.store.due_escalations(now).await?;
        let handled = rows.len();
        for row in rows {
            if let Err(err) = self.advance(&row, now).await {
                tracing::warn!(notification_id = %row.notification_id, %err, "escalation step failed; retrying next sweep");
            }
        }
        Ok(handled)
    }

    async fn advance(&self, row: &EscalationRow, now: DateTime<Utc>) -> Result<(), StoreError> {
        let Some(notif) = self.store.get_notification(&row.org_id, row.notification_id).await?
        else {
            return self.store.delete_escalation(&row.org_id, row.notification_id).await;
        };
        // Only a notification still waiting for its answer escalates.
        if !matches!(
            notif.state,
            NotificationState::AwaitingResponse | NotificationState::Delivering
        ) {
            return self.store.delete_escalation(&row.org_id, row.notification_id).await;
        }
        let Some(route) = self.current_route(&notif, row).await else {
            return self.store.delete_escalation(&row.org_id, row.notification_id).await;
        };
        let delivered: Vec<String> = self
            .store
            .list_deliveries(notif.id)
            .await?
            .into_iter()
            .map(|d| d.sink_id)
            .collect();

        // 1. The next target of the reach order, while the walk lasts.
        if row.route_id.is_none() && route.sink_kind == SinkKind::PresenceAware {
            if let NotificationRecipient::User(user_id) = &notif.recipient {
                let order = self.reach_order(&notif, &route, user_id).await;
                let from = usize::try_from(row.target_index).unwrap_or(usize::MAX);
                if from < order.len() {
                    if let Some((index, (sink, cfg), timeout)) =
                        self.next_target(&notif, &route, user_id, &order, from, &delivered).await
                    {
                        deliver_to_sink(&self.store, &notif, &sink, &cfg).await?;
                        return self
                            .store
                            .put_escalation(&EscalationRow {
                                target_index: u32::try_from(index + 1).unwrap_or(u32::MAX),
                                deadline: now
                                    + chrono::Duration::from_std(timeout).unwrap_or_default(),
                                ..row.clone()
                            })
                            .await;
                    }
                }
            }
        }

        // 2. Past the walk: one failover hop, if the chain allows another.
        let Some(failover) = route.failover.clone() else {
            return self.store.delete_escalation(&row.org_id, row.notification_id).await;
        };
        if row.escalations >= u32::from(failover.max_escalations) {
            return self.store.delete_escalation(&row.org_id, row.notification_id).await;
        }
        let next = match self.store.get_route(&notif.org_id, failover.next_route_id).await {
            Ok(next) => next,
            Err(err) => {
                tracing::info!(notification_id = %notif.id, %err, "failover route not found; the chain ends");
                return self.store.delete_escalation(&row.org_id, row.notification_id).await;
            }
        };
        if let Some(sink) = self.sink_for_kind(&next.sink_kind) {
            if sink.is_available().await && !delivered.iter().any(|d| d == sink.sink_id()) {
                deliver_to_sink(&self.store, &notif, &sink, &next.sink_config).await?;
            }
        }
        let hop_timeout = next.failover.as_ref().map_or(failover.timeout_secs, |f| f.timeout_secs);
        self.store
            .put_escalation(&EscalationRow {
                route_id: Some(next.id),
                target_index: u32::MAX,
                deadline: now + chrono::Duration::seconds(i64::from(hop_timeout)),
                escalations: row.escalations + 1,
                ..row.clone()
            })
            .await
    }

    /// Run the sweep in the background every `interval`.
    pub fn spawn(self: Arc<Self>, interval: Duration) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                if let Err(err) = self.run_once_at(Utc::now()).await {
                    tracing::warn!(%err, "escalation sweep failed");
                }
            }
        })
    }
}
