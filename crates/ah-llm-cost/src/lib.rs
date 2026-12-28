// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LLM cost and prompt-cache accounting (Enabled Practices EP14).
//!
//! `specs/LLM-Request-Capture.md` § "Planned Changes: Cost and Cache
//! Accounting" and `specs/3rd-Party-Agents/Prompt-Caching.md` are the
//! governing specs. This crate is a leaf library with no I/O:
//!
//! - [`usage`]: the ONE normaliser from provider usage JSON to the typed
//!   [`ah_domain_types::TokenUsage`], and the dialect-independent
//!   [`UsageBreakdown`] billing categories;
//! - [`prompt`]: request-side cache directives and the prefix fingerprint
//!   chain;
//! - [`observation`]: the per-request [`CacheObservation`] capture paths
//!   record, delta-encoded, and the account-attributed warm-prefix state
//!   ([`AccountCacheTracker`]) that tells an account switch from a cold reset;
//! - [`classify`]: hit / partial / miss classification with the reason for
//!   each miss, per-prefix last write/read and predicted expiry;
//! - [`prices`]: the versioned price table and per-request cost;
//! - [`raw_usage`]: which members of the provider's usage object pricing
//!   reads, and the reduction of an object over the hub's bound that keeps
//!   them (LRC-AREQ1, "Records within the hub's bounds");
//! - [`quota`]: the plan-quota line of a subscription report;
//! - [`spend`]: the spend circuit-breaker's pre-turn admission decision
//!   (`specs/Spend-Circuit-Breakers.md`), over committed spend and live
//!   subscription window utilization the caller reads;
//! - [`surfaces`]: the versioned prompt-cache surface catalog (one row per
//!   row of the lifetime table in `specs/3rd-Party-Agents/Prompt-Caching.md`);
//! - [`live_usage`]: the live usage records of every request, their roles and
//!   the de-duplicating ledger consumers read them through (LRC-AREQ1);
//! - [`session_cost`]: the session cost ledger, both figures and the
//!   spending rate (LRC-AREQ2), priced with every multiplier of § Pricing
//!   parity;
//! - [`warmth`]: a stopped session's cache-warmth estimate
//!   (`specs/Inbox-Prioritization.md` § "Cache Warmth");
//! - [`context_breakdown`], [`context_files`], [`context_request`] and
//!   [`shell_words`]: the on-demand context breakdown of a request, which files
//!   and line ranges are still in it, and the offline counting it reconciles
//!   to the provider's total (`specs/LLM-Request-Capture.md` LRC-AREQ4);
//! - [`tokenizer_data`]: the vendored tokenizer vocabulary and the record of
//!   where each tokenizer comes from.

pub mod classify;
pub mod context_breakdown;
pub mod context_files;
pub mod context_request;
pub mod json_depth;
pub mod live_usage;
pub mod mix_rescale;
pub mod observation;
pub mod occupancy;
pub mod plan_priors;
pub mod plan_worth;
pub mod prices;
pub mod prompt;
pub mod quota;
pub mod raw_usage;
pub mod session_cost;
pub mod shell_words;
pub mod side_calls;
pub mod spend;
pub mod surfaces;
pub mod tokenizer_data;

#[cfg(test)]
mod test_log;
pub mod usage;
pub mod warmth;

pub use classify::{CacheClassifier, CacheOutcome, MissReason, PrefixState, RequestCacheClass};
pub use json_depth::{JSON_DEPTH_MAX, read_json};
pub use observation::{
    AccountCacheAttribution, AccountCacheKey, AccountCacheTracker, AccountCacheTrackerState,
    AccountCacheTurn, CacheObservation, ObservationDecoder, ObservationEncoder,
    account_switch_cost_delta,
};
pub use prices::{CostBreakdown, PriceTable, PricingModifiers, ResolvedRates, reported_cost_usd};
pub use prompt::{CacheDirectives, CachePoint};
pub use quota::{PlanQuota, QuotaStatus};
pub use raw_usage::{
    PricedMember, RawUsageReduction, nesting_depth, raw_usage_reduction, reduce_raw_usage,
    rename_provider_marker,
};
pub use spend::{
    DispatchAdmission, DispatchRefusal, DispatchScope, RoleReservation, ScopeSpend, SpendCrossing,
    SpendEnforcer, SpendEnforcerPolicy, SpendLimit, SpendNotice, SpendRefusal, SpendUtilization,
    SubscriptionWindowReading, TurnAdmission, TurnRequest, TurnSettlement,
};
pub use surfaces::{
    AuthMode, DEFAULT_ACTIVITY_MARGIN_SECS, Expiry, ForkKeepWarm, Mechanism, PlanState,
    RequestCaching, SurfaceCatalog, SurfaceCatalogError, SurfaceCost, SurfaceId, SurfaceKey,
    SurfaceRow, TimerClass,
};
pub use usage::{
    CarriedCategories, UsageBreakdown, UsageDialect, normalize_usage, normalize_usage_as_reported,
    response_usage, usage_object,
};
pub use warmth::{
    ActivityAnchor, AgentCacheReport, CacheWarmth, GapSample, ObservedRequest, ReachMargin,
    RequestShape, SessionChange, SessionChangeKind, SessionContext, SessionObservations, Stake,
    WarmthConfidence, WarmthSource, WarmthState, deadline_state, fit_learned_lifetime, warmth,
};
