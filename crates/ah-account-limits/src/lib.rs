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
//! * [`pacing`]: the 5-hour underutilization score, the ideal-burn marker
//!   and the nearest reset, the dashboard's default order (AL28), the ETA
//!   to a limit at the current burn rate (AL44), and the depleted groups
//!   and the by-provider order (AL45);
//! * [`headers`]: the provider limit-header table ([`parse_limit_headers`]),
//!   shared by the proxy's passive recorder and the credential switcher's
//!   fault classifier (milestone AL2);
//! * [`bodies`]: the parsers of the providers' usage-endpoint bodies
//!   ([`parse_usage_body`]), shared by the proxy's passive recorder of the
//!   agents' own usage calls (milestone AL8) and the provider API collectors
//!   (AL12);
//! * [`collector`]: the [`AccountLimitCollector`] trait every active
//!   collector implements, the [`AccountRef`] it is handed (never a refresh
//!   token) and its typed [`CollectError`] (milestone AL10);
//! * [`schedule`]: the refresh scheduler's arithmetic: the adaptive,
//!   jittered interval, the backoff and `Retry-After` (AL10);
//! * [`api_collectors`]: the rank-2 provider API collectors (AL10 brings
//!   `anthropic.oauth_usage`; AL12b `openai_chatgpt.wham_usage` and
//!   `google_code_assist.retrieve_user_quota`; AL14
//!   `github_copilot.copilot_internal_user` and `openrouter.key`);
//! * [`coverage`]: the coverage table, every agent and credential shape
//!   mapped to its sources or to `no_limit_source` (AL14);
//! * [`variants`]: variant recognition, the declared known shapes of a
//!   surface and the exactly-one rule (AL19; AL24 applies it to the bodies
//!   and pages);
//! * [`screens`]: the agents' own usage screens, their pure parsers and the
//!   collection-mode allow-lists the capture proxy enforces (AL19);
//! * [`browser_pages`]: the browser collector's page surfaces, the captures
//!   the usage runtime answers and their variants (AL13);
//! * [`breakage`]: the drift detail a parser builds where it fails, the
//!   reportable occurrences and the breakage events made of them (AL22);
//! * [`exercise`]: the fallback exercise's comparison of a fallback's
//!   reading with the primary's (AL23);
//! * [`probe`]: the setup-token probe, the one collector that spends model
//!   quota, bounded by the scheduler (AL25);
//! * [`text`]: the agents' limit messages, the passive `agent_output`
//!   source the daemon's session output subscriber feeds (AL19b);
//! * [`sync_test_support`]: the device id and clock overrides a
//!   `test-support` build gives multi-daemon synchronization tests (AL16).
//!
//! The storage is `ah_local_db::AccountLimitStore`, which depends on this
//! crate. This crate depends on neither `ah-local-db` nor `ah-credentials`:
//! the latter holds the login drivers, and code here must not be able to
//! start a login (spec § Never logs in). `tests/dependency_closure.rs`
//! enforces it.

pub mod api_collectors;
pub mod bodies;
pub mod breakage;
pub mod browser_pages;
pub mod collector;
pub mod coverage;
pub mod exercise;
pub mod expiry;
pub mod five_hour_limit;
pub mod freshness;
pub mod headers;
pub mod key_check;
pub mod load;
pub mod merge;
pub mod meter_weights;
pub mod model;
pub mod pacing;
pub mod plan_cost;
pub mod probe;
pub mod runway;
pub mod schedule;
pub mod screens;
pub mod sync_test_support;
pub mod text;
pub mod variants;

pub use api_collectors::{
    ANTHROPIC_OAUTH_USAGE, AnthropicOauthUsageCollector, ChatgptWhamUsageCollector,
    DEEPSEEK_BALANCE, DeepSeekBalanceCollector, GITHUB_COPILOT_COPILOT_INTERNAL_USER,
    GOOGLE_CODE_ASSIST_RETRIEVE_USER_QUOTA, GithubCopilotUserCollector,
    GoogleCodeAssistQuotaCollector, MINIMAX_REMAINS, MOONSHOT_BALANCE, MinimaxRemainsCollector,
    MoonshotBalanceCollector, OPENAI_CHATGPT_WHAM_USAGE, OPENROUTER_KEY, OpenRouterKeyCollector,
    ZAI_QUOTA_LIMIT, ZaiQuotaLimitCollector,
};
pub use breakage::{Breakage, DriftDetail};
pub use collector::{
    AccountHeaders, AccountLimitCollector, AccountRef, CollectContext, CollectError,
    CollectedLimits, CollectorId, CollectorRank, HttpStatusClass, RefusedRequest,
};
pub use key_check::{
    AnthropicCompatibleKeyCheck, KIMI_CODE_BASE_URL, KIMI_CODE_KEY_CHECK, KeyVerdict,
    KimiCodeKeyCheckCollector, verdict_for_status,
};
pub use probe::{
    ANTHROPIC_UNIFIED_PROBE, AnthropicUnifiedProbeCollector, SETUP_TOKEN_PROBE_SOURCE_DETAIL,
    is_probe_source_detail,
};
pub use schedule::{
    IntervalBounds, IntervalReason, NextCollection, exponential_backoff_ms, next_collection,
    parse_retry_after,
};

pub use bodies::{
    BodyWindow, CLAUDE_GRANT_KINDS, CLAUDE_RESET_WINDOWS, ChatgptResetCredits, ClaudeLimitResets,
    ClaudeResetGrant, RESET_CREDITS_COUNT_MAX, UsageBodyError, UsageEndpoint, UsageReading,
    parse_anthropic_limit_resets, parse_anthropic_oauth_usage, parse_chatgpt_reset_credits,
    parse_chatgpt_wham_plan_type, parse_chatgpt_wham_usage, parse_copilot_internal_user,
    parse_copilot_plan, parse_deepseek_balance, parse_gemini_retrieve_user_quota,
    parse_minimax_remains, parse_moonshot_balance, parse_openrouter_key, parse_usage_body,
    parse_zai_plan, parse_zai_quota_limit, read_usage_reading,
};
pub use expiry::{
    DAYS_TO_RESET_BUCKETS, DAYS_UNKNOWN, LatestBinding, WeeklyExpiry, days_to_reset_bucket,
    unspent_share_from_used_percent, weekly_expiry,
};
pub use five_hour_limit::{
    ClaudePlanTier, FIVE_HOUR_LIMIT_API_SCOPE, FIVE_HOUR_LIMIT_PAGE_SCOPE,
    FIVE_HOUR_LIMIT_SCOPE_PREFIX, FiveHourEvidence, FiveHourLimit, FiveHourLimitState,
    FiveHourMarker, FiveHourReading, FiveHourSignal, FiveHourUnknownReason, FiveHourVerdict,
    five_hour_limit_state, five_hour_marker_observation, is_five_hour_limit_marker,
    is_five_hour_limit_marker_str, is_header_reading, verified,
};
pub use freshness::{
    Availability, AvailabilityEntry, AvailabilityReason, AvailabilityState, Freshness,
    MIN_FRESHNESS_BUDGET_MS, WindowView, availability, availability_order, classify_freshness,
    freshness_budget_ms, is_credential_acceptance, is_extra_usage_unavailable, is_plan_limit,
    latest_held_window, peak_used_percent, signed_in_given_evidence, sort_by_availability,
    view_window,
};
pub use headers::{
    HeaderDrift, HeaderFamily, HeaderReading, HeaderWindow, ObservedAccount, parse_limit_headers,
    read_limit_headers,
};
pub use load::{
    LOAD_EXPIRES_AFTER_MS, LOAD_REPORT_INTERVAL_MS, LOAD_SCOPE_PREFIX, LOAD_UNIT, LoadReport,
    LoadReportSchedule, PROXY_LOAD_REPORTER, is_load_window, is_load_window_str, load_observation,
    load_scope, other_devices_load,
};
pub use merge::{
    FUTURE_SKEW_TOLERANCE_MS, FactsKey, MergeKey, SKEW_CORRECTION_THRESHOLD_MS, facts_key,
    facts_replace, is_future_skewed, is_live_limited, latest, merge_key, replaces, skew_correction,
};
pub use model::{
    CollectorOutcome, CredentialAuth, CredentialFacts, CredentialFamily, CredentialKindFact,
    CredentialShape, FactorFact, LimitProvider, LimitSource, ModelError, ObservationId,
    RESET_CREDITS_EXPIRY_SCOPE, RESET_CREDITS_SCOPE, RESET_CREDITS_UNIT, RefreshUrgencyFact,
    ResetBasis, SignedInState, VerifyResultFact, WindowKind, WindowObservation, WindowStatus,
    WindowValues, account_id, is_reset_credits_window, limit_provider_for,
};
pub use pacing::{
    DepletedGroup, DepletionKey, LimitEta, LimitEtaState, LimitEtas, MIN_PACING_ELAPSED_MS, Pacing,
    PacingBasis, PacingState, PacingWindow, binding_windows, depleted_order, depletion_key,
    depletion_key_with, expected_fraction, is_depleted, limit_eta, limit_etas, limit_etas_with,
    nearest_reset_at_ms, pacing, pacing_order, pacing_with, provider_member_order,
    window_length_ms,
};
pub use runway::{
    BurnSample, RUNWAY_HALF_LIFE_MS, RUNWAY_LOOKBACK_MS, RUNWAY_POINT_PERCENT, Runway,
    RunwaySamples, RunwayState, Runways, burn_rate_pct_per_ms, runways_with, window_runway,
};
