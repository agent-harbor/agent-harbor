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
//! - [`quota`]: the plan-quota line of a subscription report.

pub mod classify;
pub mod observation;
pub mod prices;
pub mod prompt;
pub mod quota;
pub mod usage;

pub use classify::{CacheClassifier, CacheOutcome, MissReason, PrefixState, RequestCacheClass};
pub use observation::{
    AccountCacheAttribution, AccountCacheKey, AccountCacheTracker, AccountCacheTurn,
    CacheObservation, ObservationDecoder, ObservationEncoder, account_switch_cost_delta,
};
pub use prices::{CostBreakdown, PriceTable, ResolvedRates};
pub use prompt::{CacheDirectives, CachePoint};
pub use quota::{PlanQuota, QuotaStatus};
pub use usage::{
    UsageBreakdown, UsageDialect, normalize_usage, normalize_usage_as_reported, response_usage,
    usage_object,
};
