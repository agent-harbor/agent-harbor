// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rate quotas + monthly cost budget — layer 8 of the security
//! architecture (Phase F.13).
//!
//! Defense in depth against runaway agents.  The gate sits in front of
//! every outbound dispatch (after the F.8 identity-boundary check and
//! before transport) and in front of every inbound (after the F.7
//! engagement filter).  All checks FAIL CLOSED: any storage error
//! becomes a [`QuotaError`] surfaced to the caller as a hard reject;
//! the gate never falls through to "Allow" when it cannot consult the
//! ledger.
//!
//! See `specs/Delegated-Agent-Layer.md` §"Layered security
//! architecture" item 8 + §"Rate quotas + cost budget" and
//! verification points 35, 36, 38, 39, 42, 43.
//!
//! ## What lives where
//!
//! - Configuration: the per-agent rate quotas + cost budget live on
//!   the [`DelegatedAgent`] row (F.1):
//!   `rate_outbound_per_hour`, `rate_outbound_per_day`,
//!   `rate_outbound_per_target_per_day`, `rate_inbound_per_hour`,
//!   `cost_budget_per_month_usd`.
//! - Usage tracking: F.13 adds two tables —
//!   `delegated_agent_outbound_counters` (hourly / daily /
//!   per-target-day buckets) and `delegated_agent_cost_ledger`
//!   (monthly accumulator).  See the migration
//!   `20260611000001_add_delegated_agent_quota_state.up.sql`.
//! - Cost accounting is shared with the fleet: an LLM turn of a
//!   delegated agent is recorded in the spend ledger that coding
//!   sessions and Manager loops record into
//!   (`ah_local_db::SpendLedgerStore`; Spend-Circuit-Breakers M2), through
//!   [`QuotaGate::record_llm_turn`].  The agent's turns form one ledger
//!   campaign (`ah_local_db::delegated_agent_spend_campaign`), and its
//!   monthly cost is that campaign's `monthly` rollup in cents (rounded
//!   up), plus anything the pre-ledger cents ledger holds for the month
//!   ([`QuotaStore::add_cost_cents`]).
//! - Persistent pause flag: a `paused_due_to_cost_budget` boolean on
//!   the agent row makes a cost-budget exhaustion durable across
//!   process restarts.
//!
//! ## Where the gate plugs into the pipeline
//!
//! The [`OutboundDispatcher`] runs the QuotaGate twice per dispatch:
//! a pre-dispatch [`QuotaGate::check_outbound`] (cheap reads + cost
//! gate) BEFORE the F.11 output-filter chain, and a post-dispatch
//! [`QuotaGate::record_outbound_dispatched`] AFTER the transport
//! accepts.  The [`EngagementGateway`] calls
//! [`QuotaGate::check_inbound`] AFTER its own filter chain returns
//! `Accept`.

use std::sync::Arc;

use ah_domain_types::delegated_agent::DelegatedAgent;
use ah_local_db::{DelegatedAgentTurn, DelegatedAgentsStore, SpendRecordOutcome};
use ah_notification_routing::{
    ContentFormat, NewNotification, NotificationKind, NotificationPayload, NotificationRecipient,
    NotificationRouter, NotificationSource, Trust, Urgency,
};
use chrono::{DateTime, Datelike, Timelike, Utc};
use sqlx::AnyPool;

// =====================================================================
// Public data types
// =====================================================================

/// Bucket grain.  Maps 1:1 onto the
/// `delegated_agent_outbound_counters.bucket_kind` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BucketKind {
    /// Outbound counter aggregated by ISO-8601 hour.
    Hour,
    /// Outbound counter aggregated by ISO-8601 day.
    Day,
    /// Outbound counter aggregated by ISO-8601 day + per-target key.
    PerTargetDay,
    /// Inbound counter aggregated by ISO-8601 hour.
    InboundHour,
}

impl BucketKind {
    /// Stable on-disk tag matching the DB CHECK semantics.
    pub fn as_db_str(self) -> &'static str {
        match self {
            BucketKind::Hour => "hour",
            BucketKind::Day => "day",
            BucketKind::PerTargetDay => "per-target-day",
            BucketKind::InboundHour => "inbound-hour",
        }
    }
}

/// Outcome of a [`QuotaGate`] check.
#[derive(Debug, Clone, PartialEq)]
pub enum QuotaDecision {
    /// All quotas have headroom; cost budget is not exhausted.
    Allow,
    /// Reject with a structured reason.  The caller is responsible
    /// for translating into its own per-pipeline reject type
    /// (`OutboundRejectReason::QuotaExceeded` or
    /// `EngagementRejectReason::QuotaExceeded`).
    Reject {
        /// Why the quota or cost budget rejected this attempt.
        reason: QuotaRejectReason,
    },
}

impl QuotaDecision {
    /// True for [`QuotaDecision::Allow`].
    pub fn is_allowed(&self) -> bool {
        matches!(self, QuotaDecision::Allow)
    }
}

/// Detailed reject reason for the QuotaGate.  Each variant carries
/// the limit + current observed value so the audit row + operator
/// notification (cost-budget case) can render a useful diagnostic.
#[derive(Debug, Clone, PartialEq)]
pub enum QuotaRejectReason {
    /// Outbound hourly cap exceeded.
    HourlyOutboundExceeded {
        /// Configured `rate_outbound_per_hour`.
        limit: u32,
        /// Observed counter value at the time of the check.
        current: u64,
    },
    /// Outbound daily cap exceeded.
    DailyOutboundExceeded {
        /// Configured `rate_outbound_per_day`.
        limit: u32,
        /// Observed counter value.
        current: u64,
    },
    /// Per-target daily cap exceeded.
    PerTargetDailyExceeded {
        /// Opaque scope key derived from the impersonation target
        /// (`mastodon:account-42`, `slack:U12345`, etc.).
        target_key: String,
        /// Configured `rate_outbound_per_target_per_day`.
        limit: u32,
        /// Observed counter value for that target.
        current: u64,
    },
    /// Inbound hourly cap exceeded (closes F.7's pending
    /// `engagement_filter_rate_limit_fails_closed` verification).
    InboundHourlyExceeded {
        /// Configured `rate_inbound_per_hour`.
        limit: u32,
        /// Observed counter value.
        current: u64,
    },
    /// Monthly cost budget exhausted.  Also triggers the
    /// `paused_due_to_cost_budget` flag flip + operator notification.
    MonthlyCostBudgetExhausted {
        /// Configured budget in cents (USD).
        limit_cents: i64,
        /// Observed ledger total in cents at the time of the check.
        current_cents: i64,
    },
}

impl QuotaRejectReason {
    /// Stable reason tag suitable for the audit-log payload's
    /// `reason` field.
    pub fn reason_tag(&self) -> &'static str {
        match self {
            QuotaRejectReason::HourlyOutboundExceeded { .. } => "hourly_outbound_exceeded",
            QuotaRejectReason::DailyOutboundExceeded { .. } => "daily_outbound_exceeded",
            QuotaRejectReason::PerTargetDailyExceeded { .. } => "per_target_daily_exceeded",
            QuotaRejectReason::InboundHourlyExceeded { .. } => "inbound_hourly_exceeded",
            QuotaRejectReason::MonthlyCostBudgetExhausted { .. } => "monthly_cost_budget_exhausted",
        }
    }

    /// JSON payload included alongside the parent reject reason in the
    /// audit row.  Carries enough detail that an auditor can reconstruct
    /// the rejection cause without re-running the gate.
    pub fn audit_payload(&self) -> serde_json::Value {
        match self {
            QuotaRejectReason::HourlyOutboundExceeded { limit, current } => serde_json::json!({
                "reason": self.reason_tag(),
                "limit": limit,
                "current": current,
            }),
            QuotaRejectReason::DailyOutboundExceeded { limit, current } => serde_json::json!({
                "reason": self.reason_tag(),
                "limit": limit,
                "current": current,
            }),
            QuotaRejectReason::PerTargetDailyExceeded {
                target_key,
                limit,
                current,
            } => serde_json::json!({
                "reason": self.reason_tag(),
                "target_key": target_key,
                "limit": limit,
                "current": current,
            }),
            QuotaRejectReason::InboundHourlyExceeded { limit, current } => serde_json::json!({
                "reason": self.reason_tag(),
                "limit": limit,
                "current": current,
            }),
            QuotaRejectReason::MonthlyCostBudgetExhausted {
                limit_cents,
                current_cents,
            } => serde_json::json!({
                "reason": self.reason_tag(),
                "limit_cents": limit_cents,
                "current_cents": current_cents,
            }),
        }
    }
}

/// Error type for a [`QuotaStore`].  Storage errors are mapped to this
/// type so the gate can FAIL CLOSED — a storage error surfaces as
/// `Err(QuotaError::Storage)` rather than `Ok(QuotaDecision::Allow)`.
#[derive(Debug, Clone, thiserror::Error)]
pub enum QuotaError {
    /// Underlying store returned an error.
    #[error("quota store error: {0}")]
    Storage(String),
}

// =====================================================================
// QuotaStore trait + store-backed impl
// =====================================================================

/// Persistence surface the [`QuotaGate`] consults.  Decoupled from the
/// concrete [`DelegatedAgentsStore`] so unit tests can supply an
/// in-memory implementation without spinning up an on-disk SQLite
/// database; the production impl ([`StoreBackedQuotaStore`]) forwards
/// to `DelegatedAgentsStore` directly.
#[async_trait::async_trait]
pub trait QuotaStore: Send + Sync {
    /// Read an outbound counter for `(org_id, agent_id,
    /// bucket_kind, bucket_key)`.  Returns 0 when no row exists.
    async fn read_outbound_counter(
        &self,
        org_id: &str,
        agent_id: &str,
        bucket_kind: BucketKind,
        bucket_key: &str,
    ) -> Result<u64, QuotaError>;

    /// Atomically increment the outbound counter and return the new
    /// count.  Implementations MUST upsert atomically — a non-atomic
    /// read-then-write would race with parallel dispatches and
    /// undercount.
    async fn increment_outbound_counter(
        &self,
        org_id: &str,
        agent_id: &str,
        bucket_kind: BucketKind,
        bucket_key: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, QuotaError>;

    /// Read the current month's cost-ledger total in cents.  Returns 0
    /// when no row exists.
    async fn read_cost_total_cents(
        &self,
        org_id: &str,
        agent_id: &str,
        period_month: &str,
    ) -> Result<i64, QuotaError>;

    /// Atomically add `cents` to the monthly ledger and return the new
    /// total.  Used by callers that observe an LLM call's billing
    /// event and want to accumulate cost.  The QuotaGate itself does
    /// not call this — it's invoked by the runtime when an LLM
    /// completion finishes.
    async fn add_cost_cents(
        &self,
        org_id: &str,
        agent_id: &str,
        period_month: &str,
        cents: i64,
        now: DateTime<Utc>,
    ) -> Result<i64, QuotaError>;

    /// Record one settled LLM turn of the agent in the spend ledger.
    /// Returns whether it was new: a replayed `(session_id,
    /// request_id)` is recorded once and returns `false`.  Its cost then
    /// counts in [`Self::read_cost_total_cents`] for the month.
    async fn record_llm_turn(
        &self,
        org_id: &str,
        agent_id: &str,
        turn: &DelegatedAgentTurn,
    ) -> Result<bool, QuotaError>;

    /// Flip the `paused_due_to_cost_budget` flag on the agent row.
    /// Idempotent.
    async fn set_paused_due_to_cost_budget(
        &self,
        agent_id: &str,
        org_id: &str,
        paused: bool,
    ) -> Result<(), QuotaError>;
}

/// Production [`QuotaStore`] backed by [`DelegatedAgentsStore`].
pub struct StoreBackedQuotaStore {
    pool: Arc<AnyPool>,
}

impl StoreBackedQuotaStore {
    /// Build a store over the supplied pool.
    pub fn new(pool: Arc<AnyPool>) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl QuotaStore for StoreBackedQuotaStore {
    async fn read_outbound_counter(
        &self,
        org_id: &str,
        agent_id: &str,
        bucket_kind: BucketKind,
        bucket_key: &str,
    ) -> Result<u64, QuotaError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .read_outbound_counter(org_id, agent_id, bucket_kind.as_db_str(), bucket_key)
            .await
            .map_err(|e| QuotaError::Storage(e.to_string()))
    }

    async fn increment_outbound_counter(
        &self,
        org_id: &str,
        agent_id: &str,
        bucket_kind: BucketKind,
        bucket_key: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, QuotaError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .increment_outbound_counter(org_id, agent_id, bucket_kind.as_db_str(), bucket_key, now)
            .await
            .map_err(|e| QuotaError::Storage(e.to_string()))
    }

    async fn read_cost_total_cents(
        &self,
        org_id: &str,
        agent_id: &str,
        period_month: &str,
    ) -> Result<i64, QuotaError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .read_cost_total_cents(org_id, agent_id, period_month)
            .await
            .map_err(|e| QuotaError::Storage(e.to_string()))
    }

    async fn add_cost_cents(
        &self,
        org_id: &str,
        agent_id: &str,
        period_month: &str,
        cents: i64,
        now: DateTime<Utc>,
    ) -> Result<i64, QuotaError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .add_cost_cents(org_id, agent_id, period_month, cents, now)
            .await
            .map_err(|e| QuotaError::Storage(e.to_string()))
    }

    async fn record_llm_turn(
        &self,
        org_id: &str,
        agent_id: &str,
        turn: &DelegatedAgentTurn,
    ) -> Result<bool, QuotaError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .record_llm_turn_spend(org_id, agent_id, turn)
            .await
            .map(|outcome| matches!(outcome, SpendRecordOutcome::Recorded { .. }))
            .map_err(|e| QuotaError::Storage(e.to_string()))
    }

    async fn set_paused_due_to_cost_budget(
        &self,
        agent_id: &str,
        org_id: &str,
        paused: bool,
    ) -> Result<(), QuotaError> {
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        store
            .set_paused_due_to_cost_budget(agent_id, org_id, paused)
            .await
            .map_err(|e| QuotaError::Storage(e.to_string()))
    }
}

// =====================================================================
// Bucket-key derivation
// =====================================================================

/// Format the ISO-8601 hour bucket key.  Floors the timestamp to the
/// hour so concurrent dispatches in the same hour share one counter
/// row.
pub fn hour_bucket_key(now: DateTime<Utc>) -> String {
    let h = now.with_minute(0).expect("minute=0").with_second(0).expect("second=0");
    let h = h.with_nanosecond(0).expect("ns=0");
    h.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Format the ISO-8601 day bucket key (`YYYY-MM-DD`).
pub fn day_bucket_key(now: DateTime<Utc>) -> String {
    format!("{:04}-{:02}-{:02}", now.year(), now.month(), now.day())
}

/// Format the per-target-day bucket key (`YYYY-MM-DD/<target_key>`).
pub fn per_target_day_bucket_key(now: DateTime<Utc>, target_key: &str) -> String {
    format!("{}/{}", day_bucket_key(now), target_key)
}

/// Format the `YYYY-MM` month bucket for the cost ledger.
pub fn month_bucket_key(now: DateTime<Utc>) -> String {
    format!("{:04}-{:02}", now.year(), now.month())
}

// =====================================================================
// QuotaGate
// =====================================================================

/// The QuotaGate: layer 8 of the security architecture.  Wraps a
/// [`QuotaStore`] and applies the configured per-agent caps + cost
/// budget on every inbound + outbound.
///
/// `Clone`-cheap: the inner store is an `Arc`.
pub struct QuotaGate<S: QuotaStore> {
    store: Arc<S>,
    /// Optional Notification-Routing sink for operator-visible
    /// cost-budget exhaustion alerts.  When wired, the FIRST time
    /// [`check_inbound`] or [`check_outbound`] flips the agent's
    /// `paused_due_to_cost_budget` flag from `false → true`, the
    /// gate publishes a
    /// [`NotificationKind::DelegatedAgentCostBudgetExhausted`]
    /// notification to the tenant-operator role.  Subsequent
    /// rejections (the flag is already true) do NOT re-publish — the
    /// notification is once-per-flip.
    ///
    /// `None` keeps the F.13 durable-flag behavior unchanged for
    /// callers that have not yet wired the notification router
    /// (existing test fixtures + the in-process REST handlers that
    /// don't construct a router).
    cost_budget_notifier: Option<Arc<dyn NotificationRouter>>,
}

impl<S: QuotaStore> Clone for QuotaGate<S> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            cost_budget_notifier: self.cost_budget_notifier.clone(),
        }
    }
}

impl<S: QuotaStore> QuotaGate<S> {
    /// Build a gate over the supplied store with no notification
    /// routing wire — the durable `paused_due_to_cost_budget` flag is
    /// still flipped on cost-budget exhaustion, but no operator
    /// notification is emitted.  Use [`Self::with_cost_budget_notifier`]
    /// to wire one.
    pub fn new(store: Arc<S>) -> Self {
        Self {
            store,
            cost_budget_notifier: None,
        }
    }

    /// Builder-style: install a Notification-Routing sink for operator
    /// cost-budget alerts.  See [`Self::cost_budget_notifier`] field
    /// docs for the once-per-flip semantics.
    pub fn with_cost_budget_notifier(mut self, notifier: Arc<dyn NotificationRouter>) -> Self {
        self.cost_budget_notifier = Some(notifier);
        self
    }

    /// Borrow the underlying store.  Useful when a caller wants to
    /// reuse the same store for cost accumulation
    /// (`add_cost_cents`) without holding two `Arc`s.
    pub fn store(&self) -> &Arc<S> {
        &self.store
    }

    /// Convert the agent's monthly cost-budget USD field into integer
    /// cents.  Centralized so test + production agree on rounding.
    fn budget_cents(agent: &DelegatedAgent) -> i64 {
        (agent.cost_budget_per_month_usd * 100.0).round() as i64
    }

    /// Flip the persistent `paused_due_to_cost_budget` flag from
    /// `false → true` and, when [`Self::cost_budget_notifier`] is
    /// wired, emit a one-shot
    /// [`NotificationKind::DelegatedAgentCostBudgetExhausted`] alert
    /// to the tenant-operator role.
    ///
    /// Once-per-flip semantics: the notification only fires when the
    /// `set_paused_due_to_cost_budget` call actually transitions the
    /// row from `false` to `true`.  This is guarded by re-reading the
    /// row's current pause flag before flipping; the agent passed in
    /// already had `paused_due_to_cost_budget = false` (callers check
    /// the cheap flag branch first) so a successful flip is always a
    /// transition.
    ///
    /// Storage errors flipping the flag are logged but do not change
    /// the QuotaDecision (the reject already shipped).  Notification
    /// publish errors are likewise logged — the durable pause flag
    /// remains the load-bearing observable that drives operator
    /// dashboards even when the live notification fan-out fails.
    async fn flip_pause_and_notify(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        budget_cents: i64,
        current_cents: i64,
        now: DateTime<Utc>,
    ) {
        // Flip the persistent pause bit so subsequent inbound
        // short-circuits on the cheaper flag read.  Failure to flip
        // the bit is logged but does not change the outcome (we still
        // reject).
        match self.store.set_paused_due_to_cost_budget(&agent.id, org_id, true).await {
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(
                    target: "ah_delegated_agent_session::quota_gate",
                    error = %e,
                    delegated_agent_id = %agent.id,
                    "failed to flip paused_due_to_cost_budget on cost-budget exhaustion",
                );
                // We bail on notification on storage error -- the
                // caller couldn't even persist the flag, so emitting
                // a notification would race the next call's flag-flip
                // attempt.
                return;
            }
        }

        // Once-per-flip semantics: the caller's agent snapshot had
        // `paused_due_to_cost_budget = false` (we already short-
        // circuited the truthy branch above), so the set-to-true
        // we just performed IS the flip.  Emit the operator
        // notification if a router is wired.
        let Some(notifier) = self.cost_budget_notifier.clone() else {
            return;
        };
        let notif = build_cost_budget_exhausted_notification(
            agent,
            org_id,
            budget_cents,
            current_cents,
            now,
        );
        if let Err(err) = notifier.publish(notif).await {
            tracing::warn!(
                target: "ah_delegated_agent_session::quota_gate",
                error = %err,
                delegated_agent_id = %agent.id,
                org_id = %org_id,
                "failed to publish DelegatedAgentCostBudgetExhausted notification; the durable pause flag is the source of truth",
            );
        }
    }

    /// Inbound rate + cost-budget check.  Order:
    ///
    /// 1. Cost-budget short-circuit: if
    ///    `paused_due_to_cost_budget = true` OR the ledger total has
    ///    reached the configured budget, reject before LLM cost is
    ///    incurred.  When the ledger is the trigger, also flip the
    ///    flag so subsequent inbounds short-circuit on the cheaper
    ///    `paused_due_to_cost_budget` read instead of re-reading the
    ///    ledger.
    /// 2. Inbound-hour cap: if the per-hour counter would exceed the
    ///    configured `rate_inbound_per_hour`, reject.
    ///
    /// FAILS CLOSED: any storage error surfaces as `Err`.
    pub async fn check_inbound(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        now: DateTime<Utc>,
    ) -> Result<QuotaDecision, QuotaError> {
        // Step 1: cost-budget short-circuit.
        let budget = Self::budget_cents(agent);
        // The persistent `paused_due_to_cost_budget` flag is the
        // cheapest signal -- if set, we don't even need to hit the
        // ledger.  Production deployments may reset this via an
        // operator-managed REST verb (the un-pause workflow is
        // tracked as a follow-on milestone).
        if agent.paused_due_to_cost_budget {
            let current = self
                .store
                .read_cost_total_cents(org_id, &agent.id, &month_bucket_key(now))
                .await?;
            return Ok(QuotaDecision::Reject {
                reason: QuotaRejectReason::MonthlyCostBudgetExhausted {
                    limit_cents: budget,
                    current_cents: current,
                },
            });
        }
        // Even if the flag isn't set, recheck the ledger -- a parallel
        // path (e.g. an outbound accumulation that crossed the budget
        // mid-flight) may have driven us over without flipping the
        // pause bit yet.
        if budget > 0 {
            let current = self
                .store
                .read_cost_total_cents(org_id, &agent.id, &month_bucket_key(now))
                .await?;
            if current >= budget {
                self.flip_pause_and_notify(agent, org_id, budget, current, now).await;
                return Ok(QuotaDecision::Reject {
                    reason: QuotaRejectReason::MonthlyCostBudgetExhausted {
                        limit_cents: budget,
                        current_cents: current,
                    },
                });
            }
        }

        // Step 2: inbound-hour cap.  Read-only check; the counter is
        // incremented post-acceptance by the caller (so a reject does
        // not consume a slot).
        let limit = agent.rate_inbound_per_hour;
        if limit > 0 {
            let key = hour_bucket_key(now);
            let current = self
                .store
                .read_outbound_counter(org_id, &agent.id, BucketKind::InboundHour, &key)
                .await?;
            if current >= u64::from(limit) {
                return Ok(QuotaDecision::Reject {
                    reason: QuotaRejectReason::InboundHourlyExceeded { limit, current },
                });
            }
        }

        Ok(QuotaDecision::Allow)
    }

    /// Outbound pre-dispatch check.  Order:
    ///
    /// 1. Cost-budget short-circuit (same as inbound).
    /// 2. Hourly outbound cap.
    /// 3. Daily outbound cap.
    /// 4. Per-target daily cap (when `target_key` is non-empty).
    ///
    /// Counters are NOT incremented here -- only after the transport
    /// accepts, via [`Self::record_outbound_dispatched`].  FAILS
    /// CLOSED.
    pub async fn check_outbound(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        target_key: &str,
        now: DateTime<Utc>,
    ) -> Result<QuotaDecision, QuotaError> {
        // Step 1: cost-budget short-circuit.
        let budget = Self::budget_cents(agent);
        if agent.paused_due_to_cost_budget {
            let current = self
                .store
                .read_cost_total_cents(org_id, &agent.id, &month_bucket_key(now))
                .await?;
            return Ok(QuotaDecision::Reject {
                reason: QuotaRejectReason::MonthlyCostBudgetExhausted {
                    limit_cents: budget,
                    current_cents: current,
                },
            });
        }
        // Even if the flag isn't set, recheck the ledger -- a parallel
        // path (e.g. an inbound accumulation that crossed the budget
        // mid-flight) may have driven us over without flipping the
        // pause bit yet.  Symmetric with `check_inbound`.
        if budget > 0 {
            let current = self
                .store
                .read_cost_total_cents(org_id, &agent.id, &month_bucket_key(now))
                .await?;
            if current >= budget {
                self.flip_pause_and_notify(agent, org_id, budget, current, now).await;
                return Ok(QuotaDecision::Reject {
                    reason: QuotaRejectReason::MonthlyCostBudgetExhausted {
                        limit_cents: budget,
                        current_cents: current,
                    },
                });
            }
        }

        // Step 2: hourly outbound.
        let hour_limit = agent.rate_outbound_per_hour;
        if hour_limit > 0 {
            let key = hour_bucket_key(now);
            let current = self
                .store
                .read_outbound_counter(org_id, &agent.id, BucketKind::Hour, &key)
                .await?;
            if current >= u64::from(hour_limit) {
                return Ok(QuotaDecision::Reject {
                    reason: QuotaRejectReason::HourlyOutboundExceeded {
                        limit: hour_limit,
                        current,
                    },
                });
            }
        }

        // Step 3: daily outbound.
        let day_limit = agent.rate_outbound_per_day;
        if day_limit > 0 {
            let key = day_bucket_key(now);
            let current = self
                .store
                .read_outbound_counter(org_id, &agent.id, BucketKind::Day, &key)
                .await?;
            if current >= u64::from(day_limit) {
                return Ok(QuotaDecision::Reject {
                    reason: QuotaRejectReason::DailyOutboundExceeded {
                        limit: day_limit,
                        current,
                    },
                });
            }
        }

        // Step 4: per-target daily cap.  Skipped when no target_key is
        // supplied (e.g. broadcasts that don't target a specific
        // platform user).
        let target_limit = agent.rate_outbound_per_target_per_day;
        if target_limit > 0 && !target_key.is_empty() {
            let key = per_target_day_bucket_key(now, target_key);
            let current = self
                .store
                .read_outbound_counter(org_id, &agent.id, BucketKind::PerTargetDay, &key)
                .await?;
            if current >= u64::from(target_limit) {
                return Ok(QuotaDecision::Reject {
                    reason: QuotaRejectReason::PerTargetDailyExceeded {
                        target_key: target_key.to_string(),
                        limit: target_limit,
                        current,
                    },
                });
            }
        }

        Ok(QuotaDecision::Allow)
    }

    /// Post-dispatch counter increment.  Called by the
    /// [`OutboundDispatcher`] after the transport's `send` succeeds.
    /// Increments the hour + day buckets, plus the per-target-day
    /// bucket when `target_key` is non-empty.  Errors are surfaced so
    /// the caller can log them; the dispatch is not rolled back (the
    /// send already happened).
    pub async fn record_outbound_dispatched(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        target_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), QuotaError> {
        self.store
            .increment_outbound_counter(
                org_id,
                &agent.id,
                BucketKind::Hour,
                &hour_bucket_key(now),
                now,
            )
            .await?;
        self.store
            .increment_outbound_counter(
                org_id,
                &agent.id,
                BucketKind::Day,
                &day_bucket_key(now),
                now,
            )
            .await?;
        if !target_key.is_empty() {
            self.store
                .increment_outbound_counter(
                    org_id,
                    &agent.id,
                    BucketKind::PerTargetDay,
                    &per_target_day_bucket_key(now, target_key),
                    now,
                )
                .await?;
        }
        Ok(())
    }

    /// Post-acceptance inbound counter increment.  Called by the
    /// engagement gateway after `check_inbound` returns `Allow` so
    /// next-hour roll-over math is correct.
    pub async fn record_inbound_accepted(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), QuotaError> {
        self.store
            .increment_outbound_counter(
                org_id,
                &agent.id,
                BucketKind::InboundHour,
                &hour_bucket_key(now),
                now,
            )
            .await?;
        Ok(())
    }

    /// Post-turn cost settlement.  Called by the runtime when one of the
    /// agent's LLM completions finishes: records the turn in the shared
    /// spend ledger ([`QuotaStore::record_llm_turn`]), then re-reads the
    /// month's total.  When the total has reached the configured budget,
    /// flips `paused_due_to_cost_budget` (and notifies the operator once)
    /// and returns the reject the next inbound or outbound will see; the
    /// turn itself already ran, so nothing is undone.  A replayed turn
    /// adds nothing.  FAILS CLOSED: a storage error surfaces as `Err`.
    pub async fn record_llm_turn(
        &self,
        agent: &DelegatedAgent,
        org_id: &str,
        turn: &DelegatedAgentTurn,
        now: DateTime<Utc>,
    ) -> Result<QuotaDecision, QuotaError> {
        self.store.record_llm_turn(org_id, &agent.id, turn).await?;
        let budget = Self::budget_cents(agent);
        if budget <= 0 {
            return Ok(QuotaDecision::Allow);
        }
        let current = self
            .store
            .read_cost_total_cents(org_id, &agent.id, &month_bucket_key(now))
            .await?;
        if current < budget {
            return Ok(QuotaDecision::Allow);
        }
        if !agent.paused_due_to_cost_budget {
            self.flip_pause_and_notify(agent, org_id, budget, current, now).await;
        }
        Ok(QuotaDecision::Reject {
            reason: QuotaRejectReason::MonthlyCostBudgetExhausted {
                limit_cents: budget,
                current_cents: current,
            },
        })
    }
}

/// Build the `NewNotification` body for a cost-budget exhaustion
/// alert.  Pulled out so unit tests can assert the exact payload
/// shape without round-tripping through a router.
///
/// Recipient: tenant-operator role.  The notification carries the
/// agent id, tenant id, budget + current ledger totals in cents, and
/// the `YYYY-MM` period key in `payload.extras` so an operator UI
/// can render a per-period breakdown without re-querying the ledger.
pub fn build_cost_budget_exhausted_notification(
    agent: &DelegatedAgent,
    org_id: &str,
    budget_cents: i64,
    current_cents: i64,
    now: DateTime<Utc>,
) -> NewNotification {
    let period_month = month_bucket_key(now);
    let mut extras = serde_json::Map::new();
    extras.insert(
        "delegated_agent_id".into(),
        serde_json::Value::String(agent.id.clone()),
    );
    extras.insert(
        "org_id".into(),
        serde_json::Value::String(org_id.to_string()),
    );
    extras.insert("budget_cents".into(), serde_json::Value::from(budget_cents));
    extras.insert(
        "current_cents".into(),
        serde_json::Value::from(current_cents),
    );
    extras.insert(
        "period_month".into(),
        serde_json::Value::String(period_month.clone()),
    );

    let payload = NotificationPayload {
        title: format!(
            "Delegated agent {} hit monthly cost budget",
            agent.display_name
        ),
        body: Some(format!(
            "Monthly cost ledger ({period_month}) reached {current_cents} cents \
             vs. configured budget {budget_cents} cents.  The agent has been \
             durably paused (`paused_due_to_cost_budget = true`) and will reject \
             every subsequent inbound + outbound until the operator resets the \
             budget or the next month rolls over."
        )),
        body_format: ContentFormat::Text,
        attachments: Vec::new(),
        extras: serde_json::Value::Object(extras),
    };

    NewNotification {
        recipient: NotificationRecipient::Role {
            org_id: org_id.to_string(),
            role: "operator".to_string(),
        },
        kind: NotificationKind::DelegatedAgentCostBudgetExhausted,
        urgency: Urgency::High,
        source: NotificationSource::DelegatedAgent {
            delegated_agent_id: agent.id.clone(),
            session_id: None,
        },
        // Every word of this notice is Agent Harbor's own.
        // External, not Substrate: the title interpolates `agent.display_name`,
        // which is free-form text set through `manager.delegated_agent.set_identity`.
        // The figures are Agent Harbor's own; the name is not.
        trust: Trust::External,
        payload,
        // Fire-and-forget: operator notice; no response required.
        expect_response: false,
        response_schema: None,
        expires_at: None,
        correlation_id: Some(format!("cost-budget-exhausted/{}/{period_month}", agent.id)),
        idempotency_key: Some(format!("cost-budget-exhausted/{}/{period_month}", agent.id)),
    }
}

// =====================================================================
// In-memory QuotaStore for tests
// =====================================================================

/// In-memory [`QuotaStore`] for unit tests that don't want to spin up
/// a real SQLite database.  Carries the counters + ledger in a single
/// `Mutex<...>`; thread-safe for the modest concurrency unit tests
/// drive.
#[derive(Default)]
pub struct InMemoryQuotaStore {
    inner: std::sync::Mutex<InMemoryQuotaState>,
    /// When set, every read/increment call returns this error
    /// instead.  Used to drive the FAIL-CLOSED test paths.
    storage_error: std::sync::Mutex<Option<String>>,
}

#[derive(Default)]
struct InMemoryQuotaState {
    counters: std::collections::HashMap<(String, String, String, String), u64>,
    cost: std::collections::HashMap<(String, String, String), i64>,
    /// Spend-ledger turns, microdollars per (org, agent, `YYYY-MM`), and
    /// the `(session_id, request_id)` keys already recorded.
    turn_microdollars: std::collections::HashMap<(String, String, String), u64>,
    recorded_turns: std::collections::HashSet<(String, String)>,
    paused: std::collections::HashMap<(String, String), bool>,
}

impl InMemoryQuotaStore {
    /// Build an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Configure the store to return a storage error on every call.
    /// Used to assert FAIL-CLOSED behavior.
    pub fn with_storage_error(message: impl Into<String>) -> Self {
        let s = Self::default();
        *s.storage_error.lock().unwrap() = Some(message.into());
        s
    }

    /// Toggle the storage-error mode after construction.
    pub fn set_storage_error(&self, message: Option<String>) {
        *self.storage_error.lock().unwrap() = message;
    }

    fn check_storage_error(&self) -> Result<(), QuotaError> {
        match &*self.storage_error.lock().unwrap() {
            Some(m) => Err(QuotaError::Storage(m.clone())),
            None => Ok(()),
        }
    }

    /// Inspect the persistent pause bit for the given agent.  Useful
    /// in tests that assert the cost-budget exhaustion path flipped
    /// the flag.
    pub fn is_paused_due_to_cost_budget(&self, org_id: &str, agent_id: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .paused
            .get(&(org_id.to_string(), agent_id.to_string()))
            .copied()
            .unwrap_or(false)
    }

    /// Read the raw counter value (without any quota checks).
    pub fn raw_counter(
        &self,
        org_id: &str,
        agent_id: &str,
        bucket_kind: BucketKind,
        bucket_key: &str,
    ) -> u64 {
        let inner = self.inner.lock().unwrap();
        inner
            .counters
            .get(&(
                org_id.to_string(),
                agent_id.to_string(),
                bucket_kind.as_db_str().to_string(),
                bucket_key.to_string(),
            ))
            .copied()
            .unwrap_or(0)
    }
}

#[async_trait::async_trait]
impl QuotaStore for InMemoryQuotaStore {
    async fn read_outbound_counter(
        &self,
        org_id: &str,
        agent_id: &str,
        bucket_kind: BucketKind,
        bucket_key: &str,
    ) -> Result<u64, QuotaError> {
        self.check_storage_error()?;
        Ok(self.raw_counter(org_id, agent_id, bucket_kind, bucket_key))
    }

    async fn increment_outbound_counter(
        &self,
        org_id: &str,
        agent_id: &str,
        bucket_kind: BucketKind,
        bucket_key: &str,
        _now: DateTime<Utc>,
    ) -> Result<u64, QuotaError> {
        self.check_storage_error()?;
        let mut inner = self.inner.lock().unwrap();
        let entry = inner
            .counters
            .entry((
                org_id.to_string(),
                agent_id.to_string(),
                bucket_kind.as_db_str().to_string(),
                bucket_key.to_string(),
            ))
            .or_insert(0);
        *entry += 1;
        Ok(*entry)
    }

    async fn read_cost_total_cents(
        &self,
        org_id: &str,
        agent_id: &str,
        period_month: &str,
    ) -> Result<i64, QuotaError> {
        self.check_storage_error()?;
        let inner = self.inner.lock().unwrap();
        let key = (
            org_id.to_string(),
            agent_id.to_string(),
            period_month.to_string(),
        );
        // The same rule as the store-backed ledger: turns in cents rounded
        // up, plus the cents ledger.
        let turns = inner.turn_microdollars.get(&key).copied().unwrap_or(0).div_ceil(10_000);
        Ok(inner.cost.get(&key).copied().unwrap_or(0) + turns as i64)
    }

    async fn record_llm_turn(
        &self,
        org_id: &str,
        agent_id: &str,
        turn: &DelegatedAgentTurn,
    ) -> Result<bool, QuotaError> {
        self.check_storage_error()?;
        let mut inner = self.inner.lock().unwrap();
        if !inner.recorded_turns.insert((turn.session_id.clone(), turn.request_id.clone())) {
            return Ok(false);
        }
        let month = DateTime::<Utc>::from_timestamp_millis(turn.recorded_at_ms)
            .map(month_bucket_key)
            .ok_or_else(|| QuotaError::Storage("turn time out of range".into()))?;
        *inner
            .turn_microdollars
            .entry((org_id.to_string(), agent_id.to_string(), month))
            .or_insert(0) += turn.cost_microdollars.unwrap_or(0);
        Ok(true)
    }

    async fn add_cost_cents(
        &self,
        org_id: &str,
        agent_id: &str,
        period_month: &str,
        cents: i64,
        _now: DateTime<Utc>,
    ) -> Result<i64, QuotaError> {
        self.check_storage_error()?;
        let mut inner = self.inner.lock().unwrap();
        let entry = inner
            .cost
            .entry((
                org_id.to_string(),
                agent_id.to_string(),
                period_month.to_string(),
            ))
            .or_insert(0);
        *entry += cents;
        Ok(*entry)
    }

    async fn set_paused_due_to_cost_budget(
        &self,
        agent_id: &str,
        org_id: &str,
        paused: bool,
    ) -> Result<(), QuotaError> {
        self.check_storage_error()?;
        let mut inner = self.inner.lock().unwrap();
        inner.paused.insert((org_id.to_string(), agent_id.to_string()), paused);
        Ok(())
    }
}

// =====================================================================
// Tests
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample_agent_with_scope;
    use ah_domain_types::delegated_agent::SessionScope;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-11T15:30:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn agent_with(
        rate_per_hour: u32,
        rate_per_day: u32,
        rate_per_target: u32,
        budget_usd: f64,
    ) -> DelegatedAgent {
        let mut a = sample_agent_with_scope(SessionScope::Thread);
        a.id = "agent-q".into();
        a.org_id = "tenant-A".into();
        a.rate_outbound_per_hour = rate_per_hour;
        a.rate_outbound_per_day = rate_per_day;
        a.rate_outbound_per_target_per_day = rate_per_target;
        a.rate_inbound_per_hour = 10;
        a.cost_budget_per_month_usd = budget_usd;
        a
    }

    #[tokio::test]
    async fn allows_when_under_caps() {
        let agent = agent_with(2, 5, 3, 1.0);
        let store = Arc::new(InMemoryQuotaStore::new());
        let gate = QuotaGate::new(store);
        let d = gate
            .check_outbound(&agent, &agent.org_id, "mastodon:account-42", now())
            .await
            .unwrap();
        assert!(d.is_allowed());
    }

    #[tokio::test]
    async fn rejects_hourly_outbound_over_cap() {
        let agent = agent_with(2, 100, 100, 100.0);
        let store = Arc::new(InMemoryQuotaStore::new());
        let gate = QuotaGate::new(store.clone());
        // Pre-load the counter to the cap.
        let n = now();
        store
            .increment_outbound_counter(
                "tenant-A",
                "agent-q",
                BucketKind::Hour,
                &hour_bucket_key(n),
                n,
            )
            .await
            .unwrap();
        store
            .increment_outbound_counter(
                "tenant-A",
                "agent-q",
                BucketKind::Hour,
                &hour_bucket_key(n),
                n,
            )
            .await
            .unwrap();
        let d = gate.check_outbound(&agent, &agent.org_id, "tg:user-1", n).await.unwrap();
        match d {
            QuotaDecision::Reject {
                reason: QuotaRejectReason::HourlyOutboundExceeded { limit, current },
            } => {
                assert_eq!(limit, 2);
                assert_eq!(current, 2);
            }
            other => panic!("expected HourlyOutboundExceeded, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_per_target_daily_over_cap() {
        let agent = agent_with(100, 100, 2, 100.0);
        let store = Arc::new(InMemoryQuotaStore::new());
        let gate = QuotaGate::new(store.clone());
        let n = now();
        let target = "mastodon:account-42";
        let key = per_target_day_bucket_key(n, target);
        store
            .increment_outbound_counter("tenant-A", "agent-q", BucketKind::PerTargetDay, &key, n)
            .await
            .unwrap();
        store
            .increment_outbound_counter("tenant-A", "agent-q", BucketKind::PerTargetDay, &key, n)
            .await
            .unwrap();
        let d = gate.check_outbound(&agent, &agent.org_id, target, n).await.unwrap();
        match d {
            QuotaDecision::Reject {
                reason:
                    QuotaRejectReason::PerTargetDailyExceeded {
                        target_key,
                        limit,
                        current,
                    },
            } => {
                assert_eq!(target_key, target);
                assert_eq!(limit, 2);
                assert_eq!(current, 2);
            }
            other => panic!("expected PerTargetDailyExceeded, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_when_persistent_pause_set() {
        let mut agent = agent_with(100, 100, 100, 50.0);
        agent.paused_due_to_cost_budget = true;
        let store = Arc::new(InMemoryQuotaStore::new());
        let gate = QuotaGate::new(store);
        let d = gate.check_inbound(&agent, &agent.org_id, now()).await.unwrap();
        match d {
            QuotaDecision::Reject {
                reason: QuotaRejectReason::MonthlyCostBudgetExhausted { .. },
            } => {}
            other => panic!("expected cost-budget reject, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_when_cost_ledger_exceeds_budget_and_flips_flag() {
        let agent = agent_with(100, 100, 100, 1.0); // $1 budget => 100 cents
        let store = Arc::new(InMemoryQuotaStore::new());
        store
            .add_cost_cents("tenant-A", "agent-q", &month_bucket_key(now()), 100, now())
            .await
            .unwrap();
        let gate = QuotaGate::new(store.clone());
        let d = gate.check_inbound(&agent, &agent.org_id, now()).await.unwrap();
        match d {
            QuotaDecision::Reject {
                reason:
                    QuotaRejectReason::MonthlyCostBudgetExhausted {
                        limit_cents,
                        current_cents,
                    },
            } => {
                assert_eq!(limit_cents, 100);
                assert_eq!(current_cents, 100);
            }
            other => panic!("expected MonthlyCostBudgetExhausted, got {other:?}"),
        }
        // The flag should have been flipped.
        assert!(
            store.is_paused_due_to_cost_budget(&agent.org_id, &agent.id),
            "the cost-budget exhaustion path must flip paused_due_to_cost_budget",
        );
    }

    #[tokio::test]
    async fn fails_closed_on_storage_error_inbound() {
        let agent = agent_with(100, 100, 100, 50.0);
        let store = Arc::new(InMemoryQuotaStore::with_storage_error("backend down"));
        let gate = QuotaGate::new(store);
        let err = gate
            .check_inbound(&agent, &agent.org_id, now())
            .await
            .expect_err("must surface storage error");
        match err {
            QuotaError::Storage(m) => assert!(m.contains("backend down"), "msg={m}"),
        }
    }

    #[tokio::test]
    async fn fails_closed_on_storage_error_outbound() {
        let agent = agent_with(100, 100, 100, 50.0);
        let store = Arc::new(InMemoryQuotaStore::with_storage_error("backend down"));
        let gate = QuotaGate::new(store);
        let err = gate
            .check_outbound(&agent, &agent.org_id, "mastodon:account-1", now())
            .await
            .expect_err("must surface storage error");
        assert!(matches!(err, QuotaError::Storage(_)));
    }

    #[tokio::test]
    async fn record_outbound_increments_all_buckets() {
        let agent = agent_with(100, 100, 100, 50.0);
        let store = Arc::new(InMemoryQuotaStore::new());
        let gate = QuotaGate::new(store.clone());
        let target = "tg:user-1";
        gate.record_outbound_dispatched(&agent, &agent.org_id, target, now())
            .await
            .unwrap();
        assert_eq!(
            store.raw_counter(
                &agent.org_id,
                &agent.id,
                BucketKind::Hour,
                &hour_bucket_key(now())
            ),
            1
        );
        assert_eq!(
            store.raw_counter(
                &agent.org_id,
                &agent.id,
                BucketKind::Day,
                &day_bucket_key(now())
            ),
            1
        );
        assert_eq!(
            store.raw_counter(
                &agent.org_id,
                &agent.id,
                BucketKind::PerTargetDay,
                &per_target_day_bucket_key(now(), target)
            ),
            1
        );
    }

    #[tokio::test]
    async fn tenant_isolation_quota_counters() {
        // Agent A in tenant T1 and agent A in tenant T2 share the same
        // agent_id by construction; the counters MUST be partitioned
        // by tenant.
        let mut a1 = agent_with(2, 100, 100, 100.0);
        a1.org_id = "T1".into();
        let mut a2 = agent_with(2, 100, 100, 100.0);
        a2.org_id = "T2".into();

        let store = Arc::new(InMemoryQuotaStore::new());
        let gate = QuotaGate::new(store.clone());

        // Burn T1's hourly quota.
        let n = now();
        gate.record_outbound_dispatched(&a1, &a1.org_id, "x", n).await.unwrap();
        gate.record_outbound_dispatched(&a1, &a1.org_id, "x", n).await.unwrap();
        let d = gate.check_outbound(&a1, &a1.org_id, "x", n).await.unwrap();
        assert!(!d.is_allowed(), "T1 should now be capped");

        // T2 should still have full headroom.
        let d = gate.check_outbound(&a2, &a2.org_id, "x", n).await.unwrap();
        assert!(
            d.is_allowed(),
            "T2 must not observe T1's counters; got {d:?}",
        );
    }

    #[test]
    fn hour_bucket_key_floors_to_hour() {
        let t = DateTime::parse_from_rfc3339("2026-06-11T15:42:17Z")
            .unwrap()
            .with_timezone(&Utc);
        let k = hour_bucket_key(t);
        assert_eq!(k, "2026-06-11T15:00:00Z");
    }

    #[test]
    fn day_and_month_bucket_keys() {
        let t = DateTime::parse_from_rfc3339("2026-06-11T15:42:17Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(day_bucket_key(t), "2026-06-11");
        assert_eq!(month_bucket_key(t), "2026-06");
        assert_eq!(
            per_target_day_bucket_key(t, "mastodon:account-42"),
            "2026-06-11/mastodon:account-42"
        );
    }

    // -----------------------------------------------------------------
    // F.13 follow-on: cost-budget notification wiring
    // -----------------------------------------------------------------

    /// Recording [`NotificationRouter`] used by the cost-budget
    /// notification tests.  Captures every `publish` call without
    /// touching a real store or sink registry.
    #[derive(Default)]
    struct RecordingNotificationRouter {
        publishes: std::sync::Mutex<Vec<NewNotification>>,
        // When set, every publish call returns this error instead of
        // recording.  Drives the FAIL-CLOSED + tolerant-of-publish-
        // error tests.
        publish_error: std::sync::Mutex<Option<String>>,
    }

    impl RecordingNotificationRouter {
        fn new() -> Self {
            Self::default()
        }

        fn recorded(&self) -> Vec<NewNotification> {
            self.publishes.lock().unwrap().clone()
        }

        fn set_publish_error(&self, message: Option<String>) {
            *self.publish_error.lock().unwrap() = message;
        }
    }

    #[async_trait::async_trait]
    impl NotificationRouter for RecordingNotificationRouter {
        async fn publish(
            &self,
            notif: NewNotification,
        ) -> Result<ah_notification_routing::Notification, ah_notification_routing::RouterError>
        {
            if let Some(msg) = self.publish_error.lock().unwrap().clone() {
                return Err(ah_notification_routing::RouterError::AllSinksFailed(msg));
            }
            let now = Utc::now();
            let resp = ah_notification_routing::Notification {
                id: uuid::Uuid::now_v7(),
                org_id: "test-tenant".to_string(),
                recipient: notif.recipient.clone(),
                kind: notif.kind,
                urgency: notif.urgency,
                source: notif.source.clone(),
                trust: ah_notification_routing::model::Trust::External,
                payload: notif.payload.clone(),
                expect_response: notif.expect_response,
                response_schema: notif.response_schema.clone(),
                state: ah_notification_routing::NotificationState::Completed,
                created_at: now,
                expires_at: notif.expires_at,
                completed_at: Some(now),
                correlation_id: notif.correlation_id.clone(),
                idempotency_key: notif.idempotency_key.clone(),
            };
            self.publishes.lock().unwrap().push(notif);
            Ok(resp)
        }

        async fn publish_and_await(
            &self,
            _notif: NewNotification,
        ) -> Result<
            ah_notification_routing::ResolvedNotification,
            ah_notification_routing::RouterError,
        > {
            Err(ah_notification_routing::RouterError::Cancelled(
                "RecordingNotificationRouter does not implement publish_and_await".into(),
            ))
        }
    }

    #[tokio::test]
    async fn cost_budget_exhaustion_emits_notification_first_time() {
        let agent = agent_with(100, 100, 100, 1.0); // $1.00 budget = 100 cents
        let store = Arc::new(InMemoryQuotaStore::new());
        // Pre-load 100 cents into the ledger so the first
        // check_inbound trips the budget-exhausted branch.
        store
            .add_cost_cents("tenant-A", "agent-q", &month_bucket_key(now()), 100, now())
            .await
            .unwrap();
        let notifier = Arc::new(RecordingNotificationRouter::new());
        let gate = QuotaGate::new(store.clone())
            .with_cost_budget_notifier(notifier.clone() as Arc<dyn NotificationRouter>);
        let d = gate.check_inbound(&agent, &agent.org_id, now()).await.unwrap();
        match d {
            QuotaDecision::Reject {
                reason: QuotaRejectReason::MonthlyCostBudgetExhausted { .. },
            } => {}
            other => panic!("expected MonthlyCostBudgetExhausted, got {other:?}"),
        }
        // Durable flag was flipped.
        assert!(
            store.is_paused_due_to_cost_budget(&agent.org_id, &agent.id),
            "cost-budget exhaustion must flip the durable pause flag",
        );
        // A single notification was published with the right kind +
        // owner + payload fields.
        let recorded = notifier.recorded();
        assert_eq!(
            recorded.len(),
            1,
            "exactly one DelegatedAgentCostBudgetExhausted notification expected, got {:?}",
            recorded
        );
        let n = &recorded[0];
        assert_eq!(n.kind, NotificationKind::DelegatedAgentCostBudgetExhausted);
        match &n.recipient {
            NotificationRecipient::Role { org_id, role } => {
                assert_eq!(org_id, &agent.org_id);
                assert_eq!(role, "operator");
            }
            other => panic!("expected Role{{ operator }} recipient, got {other:?}"),
        }
        match &n.source {
            NotificationSource::DelegatedAgent {
                delegated_agent_id, ..
            } => {
                assert_eq!(delegated_agent_id, &agent.id);
            }
            other => panic!("expected DelegatedAgent source, got {other:?}"),
        }
        let extras = &n.payload.extras;
        assert_eq!(extras["delegated_agent_id"], serde_json::json!(agent.id));
        assert_eq!(extras["org_id"], serde_json::json!(agent.org_id));
        assert_eq!(extras["budget_cents"], serde_json::json!(100));
        assert_eq!(extras["current_cents"], serde_json::json!(100));
        assert_eq!(
            extras["period_month"],
            serde_json::json!(month_bucket_key(now()))
        );
    }

    #[tokio::test]
    async fn cost_budget_exhaustion_does_not_double_emit() {
        let mut agent = agent_with(100, 100, 100, 1.0);
        let store = Arc::new(InMemoryQuotaStore::new());
        store
            .add_cost_cents("tenant-A", "agent-q", &month_bucket_key(now()), 100, now())
            .await
            .unwrap();
        let notifier = Arc::new(RecordingNotificationRouter::new());
        let gate = QuotaGate::new(store.clone())
            .with_cost_budget_notifier(notifier.clone() as Arc<dyn NotificationRouter>);

        // First call: flag flips, one notification emitted.
        let d = gate.check_inbound(&agent, &agent.org_id, now()).await.unwrap();
        assert!(!d.is_allowed());
        assert_eq!(notifier.recorded().len(), 1);

        // Simulate a follow-up call after the flag has been flipped.
        // In production, the next agent snapshot reads
        // `paused_due_to_cost_budget = true`, so we mirror that here.
        agent.paused_due_to_cost_budget = true;
        let d2 = gate.check_inbound(&agent, &agent.org_id, now()).await.unwrap();
        match d2 {
            QuotaDecision::Reject {
                reason: QuotaRejectReason::MonthlyCostBudgetExhausted { .. },
            } => {}
            other => panic!("expected MonthlyCostBudgetExhausted, got {other:?}"),
        }
        // No new notification — the flag was already true, so the
        // once-per-flip semantics suppress the publish.
        assert_eq!(
            notifier.recorded().len(),
            1,
            "subsequent rejects on an already-paused agent must NOT emit a new notification",
        );
    }

    #[tokio::test]
    async fn cost_budget_storage_error_does_not_emit() {
        let agent = agent_with(100, 100, 100, 1.0);
        // Storage error mode: every store call returns
        // QuotaError::Storage so we never reach the flip-and-notify
        // branch.
        let store = Arc::new(InMemoryQuotaStore::with_storage_error("backend down"));
        let notifier = Arc::new(RecordingNotificationRouter::new());
        let gate = QuotaGate::new(store)
            .with_cost_budget_notifier(notifier.clone() as Arc<dyn NotificationRouter>);
        let err = gate
            .check_inbound(&agent, &agent.org_id, now())
            .await
            .expect_err("must FAIL CLOSED on storage error");
        assert!(matches!(err, QuotaError::Storage(_)));
        // No notification: the gate bailed before the cost ledger
        // could be consulted.
        assert_eq!(
            notifier.recorded().len(),
            0,
            "storage errors must not emit notifications (the flag never flipped)",
        );
    }

    #[tokio::test]
    async fn cost_budget_exhaustion_publish_error_is_logged_not_fatal() {
        // A notification-publish failure must NOT change the gate's
        // QuotaDecision -- the durable pause flag is the source of
        // truth.
        let agent = agent_with(100, 100, 100, 1.0);
        let store = Arc::new(InMemoryQuotaStore::new());
        store
            .add_cost_cents("tenant-A", "agent-q", &month_bucket_key(now()), 100, now())
            .await
            .unwrap();
        let notifier = Arc::new(RecordingNotificationRouter::new());
        notifier.set_publish_error(Some("router temporarily unavailable".into()));
        let gate = QuotaGate::new(store.clone())
            .with_cost_budget_notifier(notifier.clone() as Arc<dyn NotificationRouter>);
        let d = gate.check_inbound(&agent, &agent.org_id, now()).await.unwrap();
        match d {
            QuotaDecision::Reject {
                reason: QuotaRejectReason::MonthlyCostBudgetExhausted { .. },
            } => {}
            other => panic!("expected MonthlyCostBudgetExhausted, got {other:?}"),
        }
        // Durable flag was still flipped even though the notification
        // publish failed -- the durable observable is the load-bearing
        // signal.
        assert!(
            store.is_paused_due_to_cost_budget(&agent.org_id, &agent.id),
            "publish failure must not regress the durable pause flag",
        );
        // No recorded publish (the error path didn't reach the
        // recorder), but the publish-error path was exercised.
        assert!(notifier.recorded().is_empty());
    }

    #[test]
    fn bucket_kinds_use_the_stable_on_disk_tags() {
        // These tags are written to `delegated_agent_outbound_counters`
        // and must stay distinct so that hourly, daily, per-target and
        // inbound counters never share a row.
        assert_eq!(BucketKind::Hour.as_db_str(), "hour");
        assert_eq!(BucketKind::Day.as_db_str(), "day");
        assert_eq!(BucketKind::PerTargetDay.as_db_str(), "per-target-day");
        assert_eq!(BucketKind::InboundHour.as_db_str(), "inbound-hour");
    }

    #[test]
    fn quota_reject_reasons_use_the_stable_audit_tags() {
        // The tag is the `reason` an auditor filters quota rejects by.
        let cases = [
            (
                QuotaRejectReason::HourlyOutboundExceeded {
                    limit: 1,
                    current: 1,
                },
                "hourly_outbound_exceeded",
            ),
            (
                QuotaRejectReason::DailyOutboundExceeded {
                    limit: 1,
                    current: 1,
                },
                "daily_outbound_exceeded",
            ),
            (
                QuotaRejectReason::PerTargetDailyExceeded {
                    target_key: "mastodon:account-42".into(),
                    limit: 1,
                    current: 1,
                },
                "per_target_daily_exceeded",
            ),
            (
                QuotaRejectReason::InboundHourlyExceeded {
                    limit: 1,
                    current: 1,
                },
                "inbound_hourly_exceeded",
            ),
            (
                QuotaRejectReason::MonthlyCostBudgetExhausted {
                    limit_cents: 100,
                    current_cents: 100,
                },
                "monthly_cost_budget_exhausted",
            ),
        ];
        for (reason, tag) in cases {
            assert_eq!(reason.reason_tag(), tag, "tag of {reason:?}");
        }
    }

    #[test]
    fn quota_reject_audit_payload_lets_an_auditor_reconstruct_the_cause() {
        use serde_json::json;
        let cases = [
            (
                QuotaRejectReason::HourlyOutboundExceeded {
                    limit: 5,
                    current: 6,
                },
                json!({"reason": "hourly_outbound_exceeded", "limit": 5, "current": 6}),
            ),
            (
                QuotaRejectReason::DailyOutboundExceeded {
                    limit: 50,
                    current: 51,
                },
                json!({"reason": "daily_outbound_exceeded", "limit": 50, "current": 51}),
            ),
            (
                QuotaRejectReason::PerTargetDailyExceeded {
                    target_key: "mastodon:account-42".into(),
                    limit: 3,
                    current: 4,
                },
                json!({
                    "reason": "per_target_daily_exceeded",
                    "target_key": "mastodon:account-42",
                    "limit": 3,
                    "current": 4,
                }),
            ),
            (
                QuotaRejectReason::InboundHourlyExceeded {
                    limit: 100,
                    current: 101,
                },
                json!({"reason": "inbound_hourly_exceeded", "limit": 100, "current": 101}),
            ),
            (
                QuotaRejectReason::MonthlyCostBudgetExhausted {
                    limit_cents: 5000,
                    current_cents: 5012,
                },
                json!({
                    "reason": "monthly_cost_budget_exhausted",
                    "limit_cents": 5000,
                    "current_cents": 5012,
                }),
            ),
        ];
        for (reason, payload) in cases {
            assert_eq!(reason.audit_payload(), payload, "payload of {reason:?}");
        }
    }
}
