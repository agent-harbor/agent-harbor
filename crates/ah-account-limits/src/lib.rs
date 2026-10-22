// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pure model of the account limits dashboard
//! (`specs/Account-Limits-Dashboard.md`; milestone AL1 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! One implementation shared by `llm-api-proxy`, the CLI, the daemon and the
//! server:
//!
//! * [`model`]: window kinds, limit providers, sources, statuses, the typed
//!   [`WindowValues`], [`WindowObservation`] and [`CredentialFacts`],
//!   observation ids, and [`limit_provider_for`];
//! * [`merge`]: the merge key that picks the latest observation of a window,
//!   a strict total order so every device and the server converge on the same
//!   row whatever order observations arrive in;
//! * [`freshness`]: staleness, presumed resets ([`classify_freshness`]),
//!   [`availability`] and the availability sort;
//! * [`headers`]: the provider limit-header table ([`parse_limit_headers`]),
//!   shared by the proxy's passive recorder and the credential switcher's
//!   fault classifier (milestone AL2);
//! * [`bodies`]: the parsers of the providers' usage-endpoint bodies
//!   ([`parse_usage_body`]), shared by the proxy's passive recorder of the
//!   agents' own usage calls (milestone AL8) and the provider API collectors
//!   (AL12).
//!
//! The storage is `ah_local_db::AccountLimitStore`, which depends on this
//! crate. This crate depends on neither `ah-local-db` nor `ah-credentials`:
//! the latter holds the login drivers, and code here must not be able to
//! start a login (spec § Never logs in). `tests/dependency_closure.rs`
//! enforces it.

pub mod bodies;
pub mod freshness;
pub mod headers;
pub mod merge;
pub mod model;

pub use bodies::{
    BodyWindow, UsageBodyError, UsageEndpoint, parse_anthropic_oauth_usage,
    parse_chatgpt_wham_usage, parse_gemini_retrieve_user_quota, parse_usage_body,
};
pub use freshness::{
    Availability, AvailabilityEntry, AvailabilityReason, AvailabilityState, Freshness,
    MIN_FRESHNESS_BUDGET_MS, WindowView, availability, availability_order, classify_freshness,
    freshness_budget_ms, latest_held_window, peak_used_percent, sort_by_availability, view_window,
};
pub use headers::{HeaderFamily, HeaderWindow, ObservedAccount, parse_limit_headers};
pub use merge::{
    FUTURE_SKEW_TOLERANCE_MS, FactsKey, MergeKey, facts_key, facts_replace, is_future_skewed,
    is_live_limited, latest, merge_key, replaces,
};
pub use model::{
    CollectorOutcome, CredentialAuth, CredentialFacts, CredentialFamily, CredentialKindFact,
    CredentialShape, FactorFact, LimitProvider, LimitSource, ModelError, ObservationId,
    RefreshUrgencyFact, ResetBasis, SignedInState, VerifyResultFact, WindowKind, WindowObservation,
    WindowStatus, WindowValues, account_id, limit_provider_for,
};
