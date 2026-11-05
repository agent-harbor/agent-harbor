// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Usage-endpoint fixtures (`specs/Account-Limits-Dashboard.md` § Tests and
//! fixtures; milestone AL8 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The providers' usage endpoints, answered with invented values in the real
//! response shapes:
//!
//! * `GET /api/oauth/usage` (Anthropic; the layout Claude Code 2.1.300
//!   validates) — [`anthropic_usage_body`];
//! * `GET /backend-api/wham/usage` (ChatGPT; `RateLimitStatusPayload` in
//!   `third-party/codex/codex-rs/codex-backend-openapi-models`) —
//!   [`chatgpt_usage_body`];
//! * `POST /v1internal:retrieveUserQuota` (Gemini Code Assist;
//!   `RetrieveUserQuotaResponse` in
//!   `third-party/gemini-cli/packages/core/src/code_assist/types.ts`) —
//!   [`gemini_quota_body`];
//! * `POST /v1internal:loadCodeAssist` (Gemini Code Assist, the call that
//!   resolves the project and tier before `retrieveUserQuota`;
//!   `LoadCodeAssistResponse` in the same `types.ts`) —
//!   [`gemini_load_code_assist_body`] (milestone AL12b);
//! * `GET /copilot_internal/user` (GitHub Copilot; the layout the community
//!   `copilot-api` reads) — [`copilot_user_body`], and `GET /api/v1/key`
//!   (OpenRouter; the documented layout) — [`openrouter_key_body`]
//!   (milestone AL14);
//! * `GET /user/balance` (DeepSeek; documented) — [`deepseek_balance_body`],
//!   `GET /v1/users/me/balance` (Kimi; documented) —
//!   [`moonshot_balance_body`], and `GET /api/monitor/usage/quota/limit`
//!   (Z.ai; the community CodexBar's reading) — [`zai_quota_limit_body`]
//!   (milestone AL20);
//! * `GET /v1/api/openplatform/coding_plan/remains` (MiniMax; the community
//!   scripts' reading) — [`minimax_remains_body`] (milestone AL29). Copilot's token exchange (`GET
//!   /copilot_internal/v2/token`, [`GITHUB_COPILOT_TOKEN_CALLS`]) and
//!   GitHub's OAuth token endpoint (`POST /login/oauth/access_token`,
//!   [`GITHUB_OAUTH_TOKEN_CALLS`]) only count their calls.
//!
//! A request without a bearer credential is answered 401, as the providers
//! answer it. Otherwise each endpoint answers its scripted [`UsageReply`]
//! (`POST /api/usage/script`, or [`crate::AppState::set_usage_script`] in
//! process), else its default fixture body: a test can script a drifted body,
//! a 401, a 429 with `Retry-After`, or a gzip-encoded answer. Each endpoint's
//! calls are counted (`GET /api/usage/calls`), so tests can assert pacing,
//! and the headers of its last request are kept by name (values only for the
//! fixed, non-secret client headers, [`RECORDED_HEADER_VALUES`]), so tests
//! can assert what a collector sends; the Gemini endpoints also keep their
//! last request body (a project id and fixed client metadata, never a
//! credential). The providers' token endpoints only count their calls: `POST
//! /v1/oauth/token` (Anthropic, [`ANTHROPIC_OAUTH_TOKEN_CALLS`], milestone
//! AL12), `POST /oauth/token` (OpenAI, [`OPENAI_OAUTH_TOKEN_CALLS`]) and `POST
//! /token` (Google, [`GOOGLE_OAUTH_TOKEN_CALLS`], milestone AL12b): a
//! collector must never refresh a credential. A `GET` of
//! `/v1internal:retrieveUserQuota`, the request shape the retired Gemini
//! browser collector made, is answered 405 and counted
//! ([`GEMINI_QUOTA_GET_CALLS`]), so a test can show that nothing issues it any
//! more. Presented credentials are only checked for presence, never stored, logged
//! or echoed.
//!
//! The fixture bodies carry invented identifiers ([`USAGE_BODY_MARKERS`]) in
//! members a parser must never keep, so a recording test can prove that no
//! body text reaches the store.

use std::collections::BTreeMap;
use std::io::Write as _;

use axum::{
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;

/// One of the usage endpoints this fixture serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageFixture {
    /// `GET /api/oauth/usage`.
    Anthropic,
    /// `GET /backend-api/wham/usage`.
    Chatgpt,
    /// `POST /v1internal:retrieveUserQuota`.
    Gemini,
    /// `POST /v1internal:loadCodeAssist`.
    GeminiLoadCodeAssist,
    /// `GET /copilot_internal/user` (GitHub Copilot; milestone AL14).
    Copilot,
    /// `GET /api/v1/key` (OpenRouter; milestone AL14).
    OpenRouter,
    /// `GET /user/balance` (DeepSeek; milestone AL20).
    DeepSeek,
    /// `GET /v1/users/me/balance` (Kimi; milestone AL20).
    Moonshot,
    /// `GET /api/monitor/usage/quota/limit` (Z.ai; milestone AL20).
    Zai,
    /// `GET /v1/api/openplatform/coding_plan/remains` (MiniMax; milestone AL29).
    Minimax,
}

impl UsageFixture {
    /// The key its calls are counted under.
    pub fn as_str(self) -> &'static str {
        match self {
            UsageFixture::Anthropic => "anthropic",
            UsageFixture::Chatgpt => "chatgpt",
            UsageFixture::Gemini => "gemini",
            UsageFixture::GeminiLoadCodeAssist => "gemini_load_code_assist",
            UsageFixture::Copilot => "copilot",
            UsageFixture::OpenRouter => "openrouter",
            UsageFixture::DeepSeek => "deepseek",
            UsageFixture::Moonshot => "moonshot",
            UsageFixture::Zai => "zai",
            UsageFixture::Minimax => "minimax",
        }
    }

    /// The default answer: 200 with the fixture body.
    pub fn default_reply(self) -> UsageReply {
        UsageReply::json(match self {
            UsageFixture::Anthropic => anthropic_usage_body(),
            UsageFixture::Chatgpt => chatgpt_usage_body(),
            UsageFixture::Gemini => gemini_quota_body(),
            UsageFixture::GeminiLoadCodeAssist => gemini_load_code_assist_body(),
            UsageFixture::Copilot => copilot_user_body(),
            UsageFixture::OpenRouter => openrouter_key_body(),
            UsageFixture::DeepSeek => deepseek_balance_body(),
            UsageFixture::Moonshot => moonshot_balance_body(),
            UsageFixture::Zai => zai_quota_limit_body(),
            UsageFixture::Minimax => minimax_remains_body(),
        })
    }
}

/// One scripted answer of a usage endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageReply {
    /// The HTTP status.
    pub status: u16,
    /// Extra response headers, in order.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// The body text.
    pub body: String,
    /// The body's `Content-Type`.
    #[serde(default = "json_content_type")]
    pub content_type: String,
    /// Send the body gzip-encoded with `Content-Encoding: gzip`, as a
    /// provider answers a client that accepts it.
    #[serde(default)]
    pub gzip: bool,
}

fn json_content_type() -> String {
    "application/json".to_string()
}

impl UsageReply {
    /// A 200 answer with the JSON `body`.
    pub fn json(body: Value) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.to_string(),
            content_type: json_content_type(),
            gzip: false,
        }
    }

    /// A 200 answer whose JSON body is not the endpoint's shape.
    pub fn drifted() -> Self {
        Self::json(json!({"usage_v2": {"windows": [{"name": "session", "pct": "42%"}]}}))
    }

    /// The provider's answer to a revoked or expired credential.
    pub fn unauthorized() -> Self {
        Self {
            status: 401,
            ..Self::json(json!({"error": {"type": "authentication_error",
                "message": "Fixture credential rejected."}}))
        }
    }

    /// The provider's answer to a credential that may not read the endpoint
    /// (a 403: it lacks the scope the endpoint requires), though it may
    /// still be valid for inference.
    pub fn forbidden() -> Self {
        Self {
            status: 403,
            ..Self::json(json!({"error": {"type": "permission_error",
                "message": "Fixture credential lacks the required scope."}}))
        }
    }

    /// A 429 answer with `Retry-After: <seconds>`.
    pub fn throttled(retry_after_secs: u64) -> Self {
        Self {
            status: 429,
            headers: vec![("retry-after".to_string(), retry_after_secs.to_string())],
            ..Self::json(json!({"error": {"type": "rate_limit_error",
                "message": "Fixture usage endpoint throttled."}}))
        }
    }

    /// This reply, gzip-encoded.
    pub fn gzipped(mut self) -> Self {
        self.gzip = true;
        self
    }
}

/// What the usage endpoints answer; an unset endpoint answers its
/// [`UsageFixture::default_reply`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageScript {
    /// The answer per endpoint.
    #[serde(default)]
    pub replies: BTreeMap<UsageFixture, UsageReply>,
}

impl UsageScript {
    /// This script with `fixture` answering `reply`.
    pub fn with(mut self, fixture: UsageFixture, reply: UsageReply) -> Self {
        self.replies.insert(fixture, reply);
        self
    }
}

/// The usage fixtures' state: the script, the call counts per endpoint and
/// the headers of each endpoint's last request (values only for
/// [`RECORDED_HEADER_VALUES`]).
#[derive(Debug, Default)]
pub(crate) struct UsageState {
    pub(crate) script: UsageScript,
    pub(crate) calls: BTreeMap<String, u64>,
    pub(crate) last_headers: BTreeMap<String, Vec<RecordedHeader>>,
    pub(crate) last_bodies: BTreeMap<String, Value>,
}

/// The key the Anthropic OAuth token endpoint (`POST /v1/oauth/token`, the
/// path the Claude Code 2.1.300 client refreshes against) counts its calls
/// under in [`crate::AppState::usage_calls`]. A collector must never call it:
/// collectors never refresh a credential
/// (`specs/Account-Limits-Dashboard.md` § Collectors).
pub const ANTHROPIC_OAUTH_TOKEN_CALLS: &str = "anthropic_oauth_token";

/// The key the OpenAI OAuth token endpoint (`POST /oauth/token`; Codex
/// refreshes against `https://auth.openai.com/oauth/token`,
/// `REFRESH_TOKEN_URL` in `third-party/codex/codex-rs/login/src/auth/manager.rs`)
/// counts its calls under. A collector must never call it (milestone AL12b).
pub const OPENAI_OAUTH_TOKEN_CALLS: &str = "openai_oauth_token";

/// The key the Google OAuth token endpoint (`POST /token`; Gemini CLI's
/// `google-auth-library` client refreshes against
/// `https://oauth2.googleapis.com/token`) counts its calls under. A collector
/// must never call it (milestone AL12b).
pub const GOOGLE_OAUTH_TOKEN_CALLS: &str = "google_oauth_token";

/// The key the Copilot token exchange (`GET /copilot_internal/v2/token`, the
/// call OpenCode, Goose and aider make to turn a GitHub token into a
/// short-lived Copilot token: `third-party/opencode/internal/llm/provider/copilot.go`,
/// `third-party/goose/crates/goose/src/providers/githubcopilot.rs`) counts
/// its calls under. A collector must never call it: it mints a credential
/// (milestone AL14).
pub const GITHUB_COPILOT_TOKEN_CALLS: &str = "github_copilot_token";

/// The key GitHub's OAuth token endpoint (`POST /login/oauth/access_token`,
/// which also serves the refresh grant of an expiring user token,
/// <https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/refreshing-user-access-tokens>)
/// counts its calls under. A collector must never call it (milestone AL14).
pub const GITHUB_OAUTH_TOKEN_CALLS: &str = "github_oauth_token";

/// The key a `GET /v1internal:retrieveUserQuota` is counted under: the
/// cookie-authenticated `GET` the retired Gemini browser collector issued
/// (closed by milestone AL12b). The real RPC is a `POST`; nothing may issue
/// the `GET` any more.
pub const GEMINI_QUOTA_GET_CALLS: &str = "gemini_quota_get";

/// The request headers whose values the fixture keeps: fixed, non-secret
/// client headers. Every other header is recorded by name only, so a
/// presented credential is never stored.
pub const RECORDED_HEADER_VALUES: &[&str] = &[
    "accept",
    "anthropic-beta",
    "anthropic-version",
    // An account identifier, not a credential (Codex prints it in its
    // backend client's `Debug`); the fixtures' values are invented.
    "chatgpt-account-id",
    "content-type",
    "user-agent",
];

/// One header of a recorded request: its lower-case name, and its value
/// when the name is in [`RECORDED_HEADER_VALUES`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedHeader {
    /// The lower-case header name.
    pub name: String,
    /// The value, for a non-secret header; `None` otherwise.
    pub value: Option<String>,
}

fn recorded_headers(headers: &HeaderMap) -> Vec<RecordedHeader> {
    headers
        .iter()
        .map(|(name, value)| {
            let name = name.as_str().to_ascii_lowercase();
            let value = RECORDED_HEADER_VALUES
                .contains(&name.as_str())
                .then(|| value.to_str().unwrap_or_default().to_string());
            RecordedHeader { name, value }
        })
        .collect()
}

/// Invented identifiers the fixture bodies carry in members no parser keeps
/// (an organization id, a user and account id, an email, a project). None of
/// them may appear in a store a body was recorded into.
pub const USAGE_BODY_MARKERS: &[&str] = &[
    "fixture-org-al8-0001",
    "user-fixture-al8-0001",
    "account-fixture-al8-0001",
    "work-a@example.com",
    "fixture-project-al8",
    // The banked-reset body's upsell banner (AL27): noted, never stored.
    "fixture-upsell-al27",
];

/// An invented `/api/oauth/usage` body: utilization percentages, ISO 8601
/// resets, the per-model weekly windows, `limits[]` and `extra_usage` in
/// minor currency units.
pub fn anthropic_usage_body() -> Value {
    json!({
        "five_hour": {"utilization": 31.0, "resets_at": "2026-10-22T15:00:00.000000+00:00"},
        "seven_day": {"utilization": 58.0, "resets_at": "2026-10-27T09:00:00.000000+00:00"},
        "seven_day_oauth_apps": null,
        "seven_day_opus": {"utilization": 12.0, "resets_at": "2026-10-27T09:00:00.000000+00:00"},
        "seven_day_sonnet": {"utilization": 44.0, "resets_at": "2026-10-27T09:00:00.000000+00:00"},
        "extra_usage": {
            "is_enabled": true,
            "monthly_limit": 2000,
            "used_credits": 500,
            "utilization": 25.0,
            "currency": "USD",
            "disabled_reason": null
        },
        "limits": [],
        "organization_uuid": "fixture-org-al8-0001"
    })
}

/// An invented `/api/oauth/usage` body with its windows only in `limits[]`
/// (milestone AL50, the body variant `v2`; shape only, **U** until AL50's
/// live capture): a `session`, a `weekly` and two per-model `weekly_scoped`
/// entries with [`anthropic_usage_body`]'s values, and one entry of a kind
/// no parser knows, which is skipped. Four windows.
pub fn anthropic_usage_body_limits_only() -> Value {
    json!({
        "limits": [
            {"kind": "session", "group": "session", "percent": 31.0,
             "resets_at": "2026-10-22T15:00:00.000000+00:00", "severity": "normal",
             "is_active": true, "scope": null},
            {"kind": "weekly", "group": "weekly", "percent": 58.0,
             "resets_at": "2026-10-27T09:00:00.000000+00:00", "severity": "normal",
             "is_active": false, "scope": null},
            {"kind": "weekly_scoped", "group": "weekly", "percent": 12.0,
             "resets_at": "2026-10-27T09:00:00.000000+00:00", "severity": "normal",
             "is_active": false, "scope": {"model": {"display_name": "Opus"}}},
            {"kind": "weekly_scoped", "group": "weekly", "percent": 44.0,
             "resets_at": null, "severity": "normal",
             "is_active": false, "scope": {"model": {"display_name": "Sonnet"}}},
            {"kind": "fixture_unknown_kind", "group": "fixture", "percent": 99.0,
             "resets_at": null, "severity": "normal", "is_active": false, "scope": null}
        ],
        "organization_uuid": "fixture-org-al8-0001"
    })
}

/// An invented `/api/oauth/usage` body with an empty `limits[]` and no window
/// member (milestone AL50): "no subscription windows".
pub fn anthropic_usage_body_limits_empty() -> Value {
    json!({"limits": [], "organization_uuid": "fixture-org-al8-0001"})
}

/// An invented `/backend-api/wham/usage` body: the plan windows, an
/// additional limit and the credits balance.
pub fn chatgpt_usage_body() -> Value {
    json!({
        "plan_type": "pro",
        "user_id": "user-fixture-al8-0001",
        "account_id": "account-fixture-al8-0001",
        "email": "work-a@example.com",
        "rate_limit": {
            "allowed": true,
            "limit_reached": false,
            "primary_window": {"used_percent": 23, "limit_window_seconds": 18000,
                               "reset_after_seconds": 3600, "reset_at": 1_793_000_000},
            "secondary_window": {"used_percent": 47, "limit_window_seconds": 604800,
                                 "reset_after_seconds": 259200, "reset_at": 1_793_259_200}
        },
        "credits": {"has_credits": true, "unlimited": false, "balance": "12.5",
                    "approx_local_messages": [4, 9], "approx_cloud_messages": [2, 5]},
        "spend_control": null,
        "additional_rate_limits": [{
            "limit_name": "Codex Other",
            "metered_feature": "codex_other",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": {"used_percent": 8, "limit_window_seconds": 18000,
                                   "reset_after_seconds": 7200, "reset_at": 1_793_003_600},
                "secondary_window": null
            }
        }],
        "rate_limit_reached_type": null
    })
}

/// [`chatgpt_usage_body`] with the banked-reset members Codex reads beside
/// the limits (milestone AL27; `RateLimitStatusWithResetCredits` in
/// `third-party/codex/codex-rs/backend-client/src/types.rs`):
/// `rate_limit_reset_credits` set to `reset_credits` and an invented
/// `rate_limit_upsell` banner.
pub fn chatgpt_usage_body_with_reset_credits(reset_credits: Value) -> Value {
    let mut body = chatgpt_usage_body();
    body["rate_limit_reset_credits"] = reset_credits;
    body["rate_limit_upsell"] = json!({"kind": "fixture-upsell-al27", "cta": "invented"});
    body
}

/// [`anthropic_usage_body`] with Claude Code's limit-reset member `member`
/// (`juniper_tide` or `cedar_ember`) set to `value` (milestone AL27): the
/// layout the Claude Code 2.1.300 bundle validates, unconfirmed on the wire.
pub fn anthropic_usage_body_with_limit_resets(member: &str, value: Value) -> Value {
    let mut body = anthropic_usage_body();
    body[member] = value;
    body
}

/// An invented `retrieveUserQuota` body: one bucket per model and token type.
pub fn gemini_quota_body() -> Value {
    json!({
        "buckets": [
            {"modelId": "gemini-2.5-pro", "tokenType": "REQUESTS",
             "remainingFraction": 0.8, "remainingAmount": "80",
             "resetTime": "2026-10-23T00:00:00Z"},
            {"modelId": "gemini-2.5-flash", "tokenType": "REQUESTS",
             "remainingFraction": 0.35, "resetTime": "2026-10-23T00:00:00Z"}
        ],
        "project": "fixture-project-al8"
    })
}

/// An invented `loadCodeAssist` body of an onboarded account: its current
/// tier and the Code Assist project `retrieveUserQuota` is then called for.
/// The project is one of the [`USAGE_BODY_MARKERS`]: a collector uses it for
/// the next call only and stores it nowhere.
pub fn gemini_load_code_assist_body() -> Value {
    json!({
        "currentTier": {
            "id": "standard-tier",
            "name": "Gemini Code Assist",
            "description": "Fixture tier.",
            "userDefinedCloudaicompanionProject": false,
            "hasOnboardedPreviously": true
        },
        "allowedTiers": [{"id": "standard-tier", "isDefault": true}],
        "cloudaicompanionProject": "fixture-project-al8",
        "paidTier": null
    })
}

/// The renewal date the Copilot fixture names (`quota_reset_date`): the first
/// of a month, as GitHub resets premium requests then.
pub const COPILOT_QUOTA_RESET_DATE: &str = "2026-11-01";

/// An invented `/copilot_internal/user` body in the layout the community
/// `copilot-api` reads (`CopilotUsageResponse`,
/// <https://github.com/ericc-ch/copilot-api/blob/master/src/services/github/get-copilot-usage.ts>):
/// a limited premium-request quota and unlimited chat and completions
/// (milestone AL14). The organization login and tracking id are
/// [`USAGE_BODY_MARKERS`].
pub fn copilot_user_body() -> Value {
    let unlimited = |quota_id: &str| {
        json!({"entitlement": 0, "overage_count": 0, "overage_permitted": false,
               "percent_remaining": 100.0, "quota_id": quota_id, "quota_remaining": 0.0,
               "remaining": 0, "unlimited": true})
    };
    json!({
        "access_type_sku": "fixture_sku",
        "analytics_tracking_id": "user-fixture-al8-0001",
        "assigned_date": "2026-01-05T10:00:00Z",
        "can_signup_for_limited": false,
        "chat_enabled": true,
        "copilot_plan": "individual",
        "organization_login_list": ["fixture-org-al8-0001"],
        "organization_list": [],
        "quota_reset_date": COPILOT_QUOTA_RESET_DATE,
        "quota_snapshots": {
            "chat": unlimited("chat"),
            "completions": unlimited("completions"),
            "premium_interactions": {"entitlement": 300, "overage_count": 0,
                                     "overage_permitted": false, "percent_remaining": 72.0,
                                     "quota_id": "premium_interactions",
                                     "quota_remaining": 216.0, "remaining": 216,
                                     "unlimited": false}
        }
    })
}

/// An invented `/api/v1/key` body in the layout OpenRouter documents
/// (<https://openrouter.ai/docs/api-reference/limits>): a monthly key limit
/// of 20 credits with 15 left, the spend counters and the free-model daily
/// requests (milestone AL14). The key label is one of the
/// [`USAGE_BODY_MARKERS`].
pub fn openrouter_key_body() -> Value {
    json!({"data": {
        "label": "account-fixture-al8-0001",
        "limit": 20.0,
        "limit_remaining": 15.0,
        "limit_reset": "monthly",
        "include_byok_in_limit": false,
        "usage": 42.25,
        "usage_daily": 1.5,
        "usage_weekly": 4.0,
        "usage_monthly": 5.0,
        "byok_usage": 0, "byok_usage_daily": 0, "byok_usage_weekly": 0,
        "byok_usage_monthly": 0,
        "is_free_tier": false,
        "free_model_daily_requests": {"used": 12, "limit": 1000, "remaining": 988},
        "rate_limit": {"requests": -1, "interval": "10s"}
    }})
}

/// An invented `/user/balance` body in the layout DeepSeek documents
/// (<https://api-docs.deepseek.com/api/get-user-balance>): a CNY and a USD
/// balance, the amounts as decimal strings (milestone AL20). The extra
/// `user_id` member is one of the [`USAGE_BODY_MARKERS`].
pub fn deepseek_balance_body() -> Value {
    json!({
        "is_available": true,
        "balance_infos": [
            {"currency": "CNY", "total_balance": "110.00", "granted_balance": "10.00",
             "topped_up_balance": "100.00"},
            {"currency": "USD", "total_balance": "4.50", "granted_balance": "0.00",
             "topped_up_balance": "4.50"}
        ],
        "user_id": "user-fixture-al8-0001"
    })
}

/// An invented `/v1/users/me/balance` body in the layout the Kimi platform
/// documents (<https://platform.kimi.ai/docs/api/balance>): 49.58894 USD
/// available, of which 46.58893 in vouchers (milestone AL20). The extra
/// `account` member is one of the [`USAGE_BODY_MARKERS`].
pub fn moonshot_balance_body() -> Value {
    json!({
        "code": 0,
        "data": {"available_balance": 49.58894, "voucher_balance": 46.58893,
                 "cash_balance": 3.00001, "account": "account-fixture-al8-0001"},
        "scode": "0x0",
        "status": true
    })
}

/// The resets the Z.ai fixture names, Unix milliseconds: the five-hour window
/// at 2027-01-15T10:00:00Z, the weekly one at 2027-01-18T08:00:00Z and the
/// MCP quota at 2027-02-01T00:00:00Z.
pub const ZAI_RESETS_MS: [i64; 3] = [1_800_007_200_000, 1_800_259_200_000, 1_801_440_000_000];

/// An invented `/api/monitor/usage/quota/limit` body in the layout the
/// community CodexBar reads (`zai.js` in
/// <https://github.com/steipete/CodexBar>; unconfirmed on the wire): a
/// five-hour `TOKENS_LIMIT` (`unit` 3, `number` 5) 15 % used, a weekly one
/// (`unit` 6, `number` 1) 25 % used, the MCP `TIME_LIMIT` with per-tool
/// details, and the plan `level` (milestone AL20). The extra `account`
/// member is one of the [`USAGE_BODY_MARKERS`].
pub fn zai_quota_limit_body() -> Value {
    let [five_hour, weekly, mcp] = ZAI_RESETS_MS;
    json!({
        "code": 200,
        "msg": "Operation successful",
        "success": true,
        "data": {
            "limits": [
                {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "usage": 800,
                 "currentValue": 120, "remaining": 680, "percentage": 15,
                 "nextResetTime": five_hour},
                {"type": "TOKENS_LIMIT", "unit": 6, "number": 1, "usage": 4000,
                 "currentValue": 1000, "remaining": 3000, "percentage": 25,
                 "nextResetTime": weekly},
                {"type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 1000,
                 "currentValue": 42, "remaining": 958, "percentage": 4,
                 "nextResetTime": mcp,
                 "usageDetails": [{"modelCode": "search-prime", "usage": 30}]}
            ],
            "level": "pro",
            "account": "account-fixture-al8-0001"
        }
    })
}

/// The intervals the MiniMax fixture names, Unix milliseconds: a five-hour
/// interval ending 2027-01-15T10:00:00Z and a daily one ending
/// 2027-01-16T00:00:00Z, each as `(start_time, end_time)`.
pub const MINIMAX_INTERVALS_MS: [(i64, i64); 2] = [
    (1_799_989_200_000, 1_800_007_200_000),
    (1_800_000_000_000, 1_800_086_400_000),
];

/// An invented `/v1/api/openplatform/coding_plan/remains` body in the layout
/// the community scripts read (`model_remains[]` with per-model interval
/// counts; unconfirmed on the wire, `ah_account_limits::bodies`): a
/// five-hour text model, a daily speech model and an unmetered image model.
pub fn minimax_remains_body() -> Value {
    let [(text_start, text_end), (speech_start, speech_end)] = MINIMAX_INTERVALS_MS;
    json!({
        "model_remains": [
            {"model_name": "MiniMax-M2", "start_time": text_start, "end_time": text_end,
             "remains_time": 3_600_000, "current_interval_total_count": 1500,
             "current_interval_usage_count": 1380},
            {"model_name": "speech-2.6-hd", "start_time": speech_start,
             "end_time": speech_end, "remains_time": 43_200_000,
             "current_interval_total_count": 200, "current_interval_usage_count": 200},
            {"model_name": "image-01", "start_time": speech_start, "end_time": speech_end,
             "remains_time": 43_200_000, "current_interval_total_count": 0,
             "current_interval_usage_count": 0}
        ],
        "base_resp": {"status_code": 0, "status_msg": "success"}
    })
}

fn has_bearer(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|credential| !credential.trim().is_empty())
}

fn gzip(body: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body)?;
    encoder.finish()
}

fn respond(
    state: &AppState,
    fixture: UsageFixture,
    headers: &HeaderMap,
    body: Option<&[u8]>,
) -> Response {
    let reply = state.with_usage(|usage| {
        *usage.calls.entry(fixture.as_str().to_string()).or_default() += 1;
        usage
            .last_headers
            .insert(fixture.as_str().to_string(), recorded_headers(headers));
        if let Some(body) = body {
            // A JSON body is kept parsed; anything else as a string, so that
            // a test sees it was not JSON.
            let recorded = serde_json::from_slice(body)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(body).into_owned()));
            usage.last_bodies.insert(fixture.as_str().to_string(), recorded);
        }
        usage.script.replies.get(&fixture).cloned()
    });
    let reply = if has_bearer(headers) {
        reply.unwrap_or_else(|| fixture.default_reply())
    } else {
        UsageReply::unauthorized()
    };
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let (body, encoded) = if reply.gzip {
        match gzip(reply.body.as_bytes()) {
            Ok(body) => (body, true),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        (reply.body.into_bytes(), false)
    };
    let mut response = (status, body).into_response();
    let response_headers = response.headers_mut();
    if let Ok(content_type) = HeaderValue::from_str(&reply.content_type) {
        response_headers.insert(header::CONTENT_TYPE, content_type);
    }
    if encoded {
        response_headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    for (name, value) in &reply.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            response_headers.append(name, value);
        }
    }
    response
}

pub(crate) async fn anthropic_usage(State(state): State<AppState>, headers: HeaderMap) -> Response {
    respond(&state, UsageFixture::Anthropic, &headers, None)
}

pub(crate) async fn chatgpt_usage(State(state): State<AppState>, headers: HeaderMap) -> Response {
    respond(&state, UsageFixture::Chatgpt, &headers, None)
}

pub(crate) async fn copilot_user(State(state): State<AppState>, headers: HeaderMap) -> Response {
    respond(&state, UsageFixture::Copilot, &headers, None)
}

pub(crate) async fn openrouter_key(State(state): State<AppState>, headers: HeaderMap) -> Response {
    respond(&state, UsageFixture::OpenRouter, &headers, None)
}

pub(crate) async fn deepseek_balance(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    respond(&state, UsageFixture::DeepSeek, &headers, None)
}

pub(crate) async fn moonshot_balance(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    respond(&state, UsageFixture::Moonshot, &headers, None)
}

pub(crate) async fn zai_quota_limit(State(state): State<AppState>, headers: HeaderMap) -> Response {
    respond(&state, UsageFixture::Zai, &headers, None)
}

/// `GET /v1/api/openplatform/coding_plan/remains` (MiniMax; milestone AL29).
pub(crate) async fn minimax_remains(State(state): State<AppState>, headers: HeaderMap) -> Response {
    respond(&state, UsageFixture::Minimax, &headers, None)
}

/// `GET /copilot_internal/v2/token`: the exchange of a GitHub token for a
/// short-lived Copilot token. It only counts its calls
/// ([`GITHUB_COPILOT_TOKEN_CALLS`]) and refuses every request, so a test can
/// prove that no collector mints a Copilot token.
pub(crate) async fn github_copilot_token(State(state): State<AppState>) -> Response {
    count_call(&state, GITHUB_COPILOT_TOKEN_CALLS);
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({"message": "Fixture token exchange refuses every request."})),
    )
        .into_response()
}

/// `POST /login/oauth/access_token`: GitHub's OAuth token endpoint (also its
/// refresh grant). It only counts its calls ([`GITHUB_OAUTH_TOKEN_CALLS`])
/// and refuses every grant.
pub(crate) async fn github_oauth_token(State(state): State<AppState>) -> Response {
    count_call(&state, GITHUB_OAUTH_TOKEN_CALLS);
    refuse_grant()
}

/// The Code Assist RPC a `/v1internal:<method>` path names.
/// The Code Assist inference RPCs, which the inference fixture counts
/// (`crate::inference::code_assist_inference`; milestone AL19).
const CODE_ASSIST_INFERENCE_METHODS: &[&str] = &[
    "/v1internal:generateContent",
    "/v1internal:streamGenerateContent",
    "/v1internal:countTokens",
];

fn code_assist_method(uri: &axum::http::Uri) -> Option<UsageFixture> {
    match uri.path() {
        "/v1internal:retrieveUserQuota" => Some(UsageFixture::Gemini),
        "/v1internal:loadCodeAssist" => Some(UsageFixture::GeminiLoadCodeAssist),
        _ => None,
    }
}

/// `POST /v1internal:retrieveUserQuota` and `POST /v1internal:loadCodeAssist`;
/// any other method is 404.
pub(crate) async fn code_assist_rpc(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    match code_assist_method(&uri) {
        Some(fixture) => respond(&state, fixture, &headers, Some(&body)),
        None if CODE_ASSIST_INFERENCE_METHODS.contains(&uri.path()) => {
            crate::inference::code_assist_inference(&state, &headers)
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A `GET` of a Code Assist RPC. For `/v1internal:retrieveUserQuota` it is
/// the retired browser collector's request shape: counted under
/// [`GEMINI_QUOTA_GET_CALLS`] and refused, as the real `POST`-only RPC
/// refuses it. Every other `GET` is refused uncounted.
pub(crate) async fn code_assist_rpc_get(
    State(state): State<AppState>,
    uri: axum::http::Uri,
) -> Response {
    if code_assist_method(&uri) == Some(UsageFixture::Gemini) {
        count_call(&state, GEMINI_QUOTA_GET_CALLS);
    }
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

fn count_call(state: &AppState, key: &str) {
    state.with_usage(|usage| {
        *usage.calls.entry(key.to_string()).or_default() += 1;
    });
}

/// A token endpoint's answer: every grant refused, so that nothing can
/// refresh against the fixture even by mistake.
fn refuse_grant() -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(json!({"error": "invalid_grant",
            "error_description": "Fixture token endpoint refuses every grant."})),
    )
        .into_response()
}

/// `POST /v1/oauth/token`: the Anthropic OAuth token endpoint. It only counts
/// its calls ([`ANTHROPIC_OAUTH_TOKEN_CALLS`]) and refuses every grant, so a
/// test can prove that nothing refreshed a credential against it.
pub(crate) async fn anthropic_oauth_token(State(state): State<AppState>) -> Response {
    count_call(&state, ANTHROPIC_OAUTH_TOKEN_CALLS);
    refuse_grant()
}

/// `POST /oauth/token`: the OpenAI OAuth token endpoint. It only counts its
/// calls ([`OPENAI_OAUTH_TOKEN_CALLS`]) and refuses every grant.
pub(crate) async fn openai_oauth_token(State(state): State<AppState>) -> Response {
    count_call(&state, OPENAI_OAUTH_TOKEN_CALLS);
    refuse_grant()
}

/// `POST /token`: the Google OAuth token endpoint. It only counts its calls
/// ([`GOOGLE_OAUTH_TOKEN_CALLS`]) and refuses every grant.
pub(crate) async fn google_oauth_token(State(state): State<AppState>) -> Response {
    count_call(&state, GOOGLE_OAUTH_TOKEN_CALLS);
    refuse_grant()
}

pub(crate) async fn set_script(
    State(state): State<AppState>,
    axum::Json(script): axum::Json<UsageScript>,
) -> StatusCode {
    state.set_usage_script(script);
    StatusCode::NO_CONTENT
}

pub(crate) async fn calls(State(state): State<AppState>) -> axum::Json<BTreeMap<String, u64>> {
    axum::Json(state.usage_calls())
}
