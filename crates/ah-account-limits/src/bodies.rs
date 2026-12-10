// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bodies of the providers' usage endpoints (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 1: passive recording in the proxy", **Bodies**, and
//! § Provider sources; milestone AL8).
//!
//! The agents call these endpoints themselves, and the proxy parses the
//! responses as they pass through it (`source = proxy_body`); the provider API
//! collectors of AL12 call the same endpoints and reuse these parsers
//! (`source = provider_api`). Each parser is a pure function of the body:
//!
//! * **Anthropic** `GET https://api.anthropic.com/api/oauth/usage`
//!   ([`parse_anthropic_oauth_usage`]). The layout is the one Claude Code
//!   2.1.300 validates (its bundle's `IS` schema): windows `five_hour`,
//!   `seven_day`, `seven_day_opus`, `seven_day_sonnet` and other
//!   `seven_day_*`, each `{utilization, resets_at}` with `utilization` a
//!   **percentage** (its `/usage` renders `Math.floor(utilization)% used`) and
//!   `resets_at` an ISO 8601 string; `limits[]`, whose `weekly_scoped` entries
//!   name a model (`scope.model.display_name`, with `percent` and
//!   `resets_at`); and `extra_usage` `{is_enabled, monthly_limit,
//!   used_credits, utilization, currency}`, whose amounts are in minor units
//!   of the currency (cents for USD). Its optional `cedar_ember` and
//!   `juniper_tide` members, Claude Code's limit-reset programs (milestone
//!   AL27, unconfirmed on the wire), are the account's banked-reset row
//!   ([`parse_anthropic_limit_resets`]).
//! * **ChatGPT** `GET https://chatgpt.com/backend-api/wham/usage`
//!   ([`parse_chatgpt_wham_usage`]): `RateLimitStatusPayload` in
//!   `third-party/codex/codex-rs/codex-backend-openapi-models/src/models/`
//!   (`plan_type`, `rate_limit.{primary,secondary}_window.{used_percent,
//!   limit_window_seconds, reset_after_seconds, reset_at}`, `credits`,
//!   `additional_rate_limits[]`), mapped as Codex's backend client maps it
//!   (`rate_limit_snapshots_from_payload` in
//!   `third-party/codex/codex-rs/backend-client/src/client.rs`). Its optional
//!   `rate_limit_reset_credits.available_count`, the number of banked
//!   rate-limit resets (milestone AL27; `RateLimitStatusWithResetCredits` in
//!   `backend-client/src/types.rs`), is the account's banked-reset row
//!   ([`parse_chatgpt_reset_credits`], [`crate::model::RESET_CREDITS_SCOPE`]);
//!   `rate_limit_upsell` is noted, not stored.
//! * **Gemini Code Assist** `POST https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota`
//!   ([`parse_gemini_retrieve_user_quota`]): `RetrieveUserQuotaResponse`
//!   `{buckets: [{remainingAmount, remainingFraction, resetTime, tokenType,
//!   modelId}]}` in
//!   `third-party/gemini-cli/packages/core/src/code_assist/types.ts`, read as
//!   `refreshUserQuota` in `packages/core/src/config/config.ts` reads it.
//! * **GitHub Copilot** `GET https://api.github.com/copilot_internal/user`
//!   ([`parse_copilot_internal_user`]; milestone AL14). The endpoint is
//!   internal and undocumented; the layout is the one the community
//!   `copilot-api` proxy reads (`CopilotUsageResponse` in
//!   <https://github.com/ericc-ch/copilot-api/blob/master/src/services/github/get-copilot-usage.ts>):
//!   `copilot_plan`, `quota_reset_date` and
//!   `quota_snapshots.{premium_interactions, chat, completions}` of
//!   `{entitlement, remaining, percent_remaining, unlimited, overage_count,
//!   overage_permitted, quota_id, quota_remaining}`. **Unconfirmed on the
//!   wire** (no client source in this workspace calls it; AL14's live step
//!   confirms it). The monthly reset at 00:00 UTC is documented: "Premium
//!   request counters reset on the 1st of each month at 00:00:00 UTC"
//!   (<https://docs.github.com/en/copilot/concepts/billing/copilot-requests>).
//! * **OpenRouter** `GET https://openrouter.ai/api/v1/key`
//!   ([`parse_openrouter_key`]; milestone AL14): `{data: {limit,
//!   limit_remaining, limit_reset, usage, usage_daily, usage_weekly,
//!   usage_monthly, is_free_tier, free_model_daily_requests: {used, limit,
//!   remaining}, …}}` as OpenRouter documents it
//!   (<https://openrouter.ai/docs/api-reference/limits>: the daily counters
//!   are per "current UTC day", the weekly one per "current UTC week,
//!   starting Monday", the monthly one per "current UTC month"); Cline reads
//!   the older subset `{label, usage, is_free_tier, is_provisioning_key,
//!   rate_limit, limit}` with `Authorization: Bearer <key>`
//!   (`third-party/cline/apps/vscode/webview-ui/src/components/ui/hooks/useOpenRouterKeyInfo.ts`).
//! * **DeepSeek** `GET https://api.deepseek.com/user/balance`
//!   ([`parse_deepseek_balance`]; milestone AL20): `{is_available,
//!   balance_infos: [{currency, total_balance, granted_balance,
//!   topped_up_balance}]}` with `currency` one of `CNY`, `USD` and the
//!   amounts decimal **strings**, as DeepSeek documents it
//!   (<https://api-docs.deepseek.com/api/get-user-balance>; `is_available`
//!   says whether the balance suffices for API calls).
//! * **Kimi (Moonshot)** `GET https://api.moonshot.ai/v1/users/me/balance`
//!   ([`parse_moonshot_balance`]; milestone AL20): `{code, data:
//!   {available_balance, voucher_balance, cash_balance}, scode, status}`,
//!   numbers in USD, as the Kimi platform documents it
//!   (<https://platform.kimi.ai/docs/api/balance>: `available_balance` is
//!   cash plus vouchers, and at or below 0 inference calls are refused;
//!   `cash_balance` may be negative).
//! * **Z.ai** `GET https://api.z.ai/api/monitor/usage/quota/limit`
//!   ([`parse_zai_quota_limit`]; milestone AL20): `{code, msg, success,
//!   data: {limits: [{type, unit, number, usage, currentValue, remaining,
//!   percentage, nextResetTime, usageDetails}], planName | level, …}}`.
//!   **Unconfirmed on the wire**: Z.ai documents neither the endpoint nor
//!   the body; the layout and the `unit` codes (1 day, 3 hour, 5 minute, 6
//!   week; a window is `number` × `unit`) are the community CodexBar
//!   plugin's reading (`Sources/CodexBarCore/Resources/Plugins/zai.js` and
//!   `docs/zai.md` in <https://github.com/steipete/CodexBar>, revision
//!   `aa029218d82e`), which a write-up of the same endpoint agrees with
//!   (five-hour `unit` 3, weekly `unit` 6, resets in epoch milliseconds).
//!   That the Coding Plan has five-hour and weekly windows is documented
//!   (docs.z.ai). AL20's live step confirms the shape.
//! * **MiniMax** `GET https://www.minimax.io/v1/api/openplatform/coding_plan/remains`
//!   ([`parse_minimax_remains`]; milestone AL29): `{model_remains:
//!   [{model_name, start_time, end_time, remains_time,
//!   current_interval_total_count, current_interval_usage_count}],
//!   base_resp: {status_code, status_msg}}`. **Unconfirmed on the wire**:
//!   MiniMax documents the Token Plan (<https://platform.minimax.io/docs/token-plan/intro>)
//!   but not this body; the layout is the community scripts' reading
//!   (cc-switch's extractor, the OpenClaw `minimax-usage` skills). They
//!   **disagree** on whether `current_interval_usage_count` counts the
//!   requests used or the requests remaining, so the parser states each
//!   window's length, total and reset and leaves its used share unknown
//!   until AL29's live step settles the member's meaning (AL-AREQ9: never a
//!   guessed reading).
//!
//! A body is parsed in memory and only the derived window fields leave this
//! module: no identifier, email or other text of the body is kept (the label
//! of a window is the provider's fixed window name or limit name).
//!
//! # Variants
//!
//! Each endpoint declares the shapes it knows as variants
//! ([`crate::variants`]; spec § Collector health, "Variant recognition";
//! milestone AL24), `v1`, the layout above, for each, and for the Anthropic
//! body also `v2` (milestone AL50, **U**), a body with neither `five_hour`
//! nor `seven_day` whose windows are its `limits[]` entries only
//! ([`UsageEndpoint::variants`]). A variant's recogniser looks only at which
//! members are present and their types, never at a value; exactly one must
//! match, and its strict parse yields every window or none. A body no
//! variant recognises (not JSON, another object) is
//! [`UsageBodyError::Drift`] with `unknown_variant`; a recognised body with a
//! missing, mistyped or out-of-range member is `Drift` with that field class
//! and the variant's id. Either way no window is recorded, not even those
//! that parsed. The `loadCodeAssist` answer the Code Assist collector reads
//! before the quota is a variant of the same surface
//! ([`LOAD_CODE_ASSIST_VARIANT`], [`read_load_code_assist`]). Every id is
//! registered for its surface in `ah_breakage_report::registry`.
//!
//! # Optional members
//!
//! A member that a body may or may not carry, and whose absence says only
//! that the account or the backend lacks a feature, is read **after** the
//! variant's strict parse and outside it ([`read_usage_reading`]): today the
//! ChatGPT body's `rate_limit_reset_credits` and the Anthropic body's
//! `cedar_ember` and `juniper_tide` (milestone AL27). Its own
//! recognition is the member's presence, so no variant changes and no new
//! id is registered. A present member of a shape the parser does not know is
//! a drift of **that member only** ([`UsageReading::field_drifts`], the
//! recognised variant's id and the member's path): its window is left out
//! and every other window of the body is recorded, because a feature the
//! provider adds or reshapes beside the limits must not blind the dashboard
//! to the limits themselves.

use ah_breakage_report::{ChangedField, Expected, FieldPath, Observed};
use ah_domain_types::model_defaults::identifiers;
use serde_json::{Map, Value};

use crate::ObservedAccount;
use crate::five_hour_limit::{FiveHourSignal, FiveHourVerdict};
use crate::headers::{
    CODEX_DEFAULT_LIMIT_ID, codex_credits_balance, codex_window_kind_and_scope,
    parse_reset_time_ms, parse_rfc3339_ms, status_from_used_percent,
};
use crate::model::{
    FIVE_HOURS_SECONDS, LimitProvider, LimitSource, ObservationId, RESET_CREDITS_EXPIRY_SCOPE,
    RESET_CREDITS_SCOPE, RESET_CREDITS_UNIT, ResetBasis, SEVEN_DAYS_SECONDS, WindowKind,
    WindowObservation, WindowStatus, WindowValues,
};
use crate::variants::{FieldClass, ParseFailure, Variant, VariantError, read_variant};

/// The largest used percentage a usage body may state (150 %). A limit can be
/// exceeded, so values above 100 occur; anything beyond this is taken as a
/// change of scale and the body as drifted.
pub const BODY_USED_PERCENT_MAX: f64 = 150.0;

/// A provider usage endpoint whose body this module parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UsageEndpoint {
    /// `GET https://api.anthropic.com/api/oauth/usage` (Claude Code's `/usage`).
    AnthropicOauthUsage,
    /// `GET https://chatgpt.com/backend-api/wham/usage` (Codex's poll).
    ChatgptWhamUsage,
    /// `POST https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota`
    /// (Gemini CLI's quota refresh).
    GeminiRetrieveUserQuota,
    /// `GET https://api.github.com/copilot_internal/user` (GitHub Copilot's
    /// quota snapshot; milestone AL14).
    CopilotInternalUser,
    /// `GET https://openrouter.ai/api/v1/key` (the key's credit limit, usage
    /// and free-model requests; milestone AL14).
    OpenRouterKey,
    /// `GET https://api.deepseek.com/user/balance` (the account's prepaid
    /// balance per currency; milestone AL20).
    DeepSeekBalance,
    /// `GET https://api.moonshot.ai/v1/users/me/balance` (the Kimi platform
    /// account's balance; milestone AL20).
    MoonshotBalance,
    /// `GET https://api.z.ai/api/monitor/usage/quota/limit` (the GLM Coding
    /// Plan's quota windows; milestone AL20, unconfirmed on the wire).
    ZaiQuotaLimit,
    /// `GET https://www.minimax.io/v1/api/openplatform/coding_plan/remains`
    /// (the MiniMax Token Plan's per-model request windows; milestone AL29,
    /// unconfirmed on the wire).
    MinimaxRemains,
}

impl UsageEndpoint {
    /// Every endpoint.
    pub const ALL: &'static [UsageEndpoint] = &[
        UsageEndpoint::AnthropicOauthUsage,
        UsageEndpoint::ChatgptWhamUsage,
        UsageEndpoint::GeminiRetrieveUserQuota,
        UsageEndpoint::CopilotInternalUser,
        UsageEndpoint::OpenRouterKey,
        UsageEndpoint::DeepSeekBalance,
        UsageEndpoint::MoonshotBalance,
        UsageEndpoint::ZaiQuotaLimit,
        UsageEndpoint::MinimaxRemains,
    ];

    /// The request path, without a query string. It is the window's
    /// `source_detail`.
    pub fn path(self) -> &'static str {
        match self {
            UsageEndpoint::AnthropicOauthUsage => "/api/oauth/usage",
            UsageEndpoint::ChatgptWhamUsage => "/backend-api/wham/usage",
            UsageEndpoint::GeminiRetrieveUserQuota => "/v1internal:retrieveUserQuota",
            UsageEndpoint::CopilotInternalUser => "/copilot_internal/user",
            UsageEndpoint::OpenRouterKey => "/api/v1/key",
            UsageEndpoint::DeepSeekBalance => "/user/balance",
            UsageEndpoint::MoonshotBalance => "/v1/users/me/balance",
            UsageEndpoint::ZaiQuotaLimit => "/api/monitor/usage/quota/limit",
            UsageEndpoint::MinimaxRemains => "/v1/api/openplatform/coding_plan/remains",
        }
    }

    /// The request method.
    pub fn method(self) -> &'static str {
        match self {
            UsageEndpoint::AnthropicOauthUsage
            | UsageEndpoint::ChatgptWhamUsage
            | UsageEndpoint::CopilotInternalUser
            | UsageEndpoint::OpenRouterKey
            | UsageEndpoint::DeepSeekBalance
            | UsageEndpoint::MoonshotBalance
            | UsageEndpoint::ZaiQuotaLimit
            | UsageEndpoint::MinimaxRemains => "GET",
            UsageEndpoint::GeminiRetrieveUserQuota => "POST",
        }
    }

    /// The hosts that serve it. Codex sends its backend calls to
    /// `chatgpt.com` by default and also accepts a `chat.openai.com` base URL,
    /// which it gives the same `/backend-api` prefix (`BackendClient::new` in
    /// `third-party/codex/codex-rs/backend-client/src/client.rs`). Gemini
    /// CLI's Code Assist endpoint is configurable (`CODE_ASSIST_ENDPOINT`);
    /// these are the hosts the proxy already routes as Code Assist backends
    /// (`is_known_llm_backend_support_endpoint` in `llm-api-proxy`'s `mitm.rs`).
    pub fn hosts(self) -> &'static [&'static str] {
        match self {
            UsageEndpoint::AnthropicOauthUsage => &["api.anthropic.com"],
            UsageEndpoint::ChatgptWhamUsage => &["chatgpt.com", "chat.openai.com"],
            UsageEndpoint::GeminiRetrieveUserQuota => &[
                "cloudcode-pa.googleapis.com",
                "daily-cloudcode-pa.googleapis.com",
                "businessaicode.googleapis.com",
            ],
            // GitHub Enterprise Cloud hosts (`api.<tenant>.ghe.com`) are not
            // matched: nothing here is known to call the endpoint there.
            UsageEndpoint::CopilotInternalUser => &["api.github.com"],
            UsageEndpoint::OpenRouterKey => &["openrouter.ai"],
            UsageEndpoint::DeepSeekBalance => &["api.deepseek.com"],
            // The Kimi platform's international origin only: a key of the
            // China platform (`api.moonshot.cn`, balances in CNY) belongs to
            // a separate account, which this origin refuses (the balance
            // documentation, module docs).
            UsageEndpoint::MoonshotBalance => &["api.moonshot.ai"],
            // The international origin only: BigModel's China origin
            // (`open.bigmodel.cn`) serves the same path for its own accounts
            // and is not matched.
            UsageEndpoint::ZaiQuotaLimit => &["api.z.ai"],
            // The international origin only, as for Kimi and Z.ai: the China
            // platform (`www.minimaxi.com`) serves the same path for its own,
            // separate accounts and is not matched.
            UsageEndpoint::MinimaxRemains => &["www.minimax.io"],
        }
    }

    /// The limit provider whose windows the body states.
    pub fn limit_provider(self) -> LimitProvider {
        match self {
            UsageEndpoint::AnthropicOauthUsage => LimitProvider::Anthropic,
            UsageEndpoint::ChatgptWhamUsage => LimitProvider::OpenAiChatgpt,
            UsageEndpoint::GeminiRetrieveUserQuota => LimitProvider::GoogleCodeAssist,
            UsageEndpoint::CopilotInternalUser => LimitProvider::GithubCopilot,
            UsageEndpoint::OpenRouterKey => LimitProvider::OpenRouter,
            UsageEndpoint::DeepSeekBalance => LimitProvider::DeepSeek,
            UsageEndpoint::MoonshotBalance => LimitProvider::Moonshot,
            UsageEndpoint::ZaiQuotaLimit => LimitProvider::Zai,
            UsageEndpoint::MinimaxRemains => LimitProvider::Minimax,
        }
    }

    /// The surface a [`UsageBodyError::Drift`] names (the collector id of the
    /// spec's `CollectError::Drift { surface }`).
    pub fn surface(self) -> &'static str {
        match self {
            UsageEndpoint::AnthropicOauthUsage => "anthropic.oauth_usage",
            UsageEndpoint::ChatgptWhamUsage => "openai_chatgpt.wham_usage",
            UsageEndpoint::GeminiRetrieveUserQuota => "google_code_assist.retrieve_user_quota",
            UsageEndpoint::CopilotInternalUser => "github_copilot.copilot_internal_user",
            UsageEndpoint::OpenRouterKey => "openrouter.key",
            UsageEndpoint::DeepSeekBalance => "deepseek.balance",
            UsageEndpoint::MoonshotBalance => "moonshot.balance",
            UsageEndpoint::ZaiQuotaLimit => "zai.quota_limit",
            UsageEndpoint::MinimaxRemains => "minimax.remains",
        }
    }

    /// The usage endpoint a request names, if any: `host` (any case, with or
    /// without a port), `method` and `path` (an origin-form or absolute-form
    /// target; a query string is ignored, so Claude Code's
    /// `/api/oauth/usage?at_wall=1&skip_spend=1` matches).
    pub fn for_request(host: &str, method: &str, target: &str) -> Option<UsageEndpoint> {
        let host = host_without_port(host).to_ascii_lowercase();
        let path = target_path(target);
        UsageEndpoint::ALL.iter().copied().find(|endpoint| {
            endpoint.method().eq_ignore_ascii_case(method)
                && endpoint.path() == path
                && endpoint.hosts().contains(&host.as_str())
        })
    }

    /// Parse a body of this endpoint ([`parse_usage_body`]).
    pub fn parse(self, body: &[u8], now_ms: i64) -> Result<Vec<BodyWindow>, UsageBodyError> {
        parse_usage_body(self, body, now_ms)
    }

    /// Read a body of this endpoint ([`read_usage_body`]): the recognised
    /// variant's id and every window.
    pub fn read(
        self,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(&'static str, Vec<BodyWindow>), UsageBodyError> {
        read_usage_body(self, body, now_ms)
    }

    /// The declared variants of this endpoint's body (module docs,
    /// "Variants").
    pub fn variants(self) -> &'static [BodyVariant] {
        match self {
            UsageEndpoint::AnthropicOauthUsage => ANTHROPIC_VARIANTS,
            UsageEndpoint::ChatgptWhamUsage => CHATGPT_VARIANTS,
            UsageEndpoint::GeminiRetrieveUserQuota => GEMINI_VARIANTS,
            UsageEndpoint::CopilotInternalUser => COPILOT_VARIANTS,
            UsageEndpoint::OpenRouterKey => OPENROUTER_VARIANTS,
            UsageEndpoint::DeepSeekBalance => DEEPSEEK_VARIANTS,
            UsageEndpoint::MoonshotBalance => MOONSHOT_VARIANTS,
            UsageEndpoint::ZaiQuotaLimit => ZAI_VARIANTS,
            UsageEndpoint::MinimaxRemains => MINIMAX_VARIANTS,
        }
    }

    /// Every recogniser of this endpoint's surface, with its variant id: the
    /// body's variants and, for Code Assist, the `loadCodeAssist` answer's
    /// (the collector's other call, a variant of the same surface). Tests run
    /// every one over every known fixture of the surface to prove that
    /// exactly one matches.
    pub fn recognisers(self) -> Vec<BodyRecogniser> {
        let mut recognisers: Vec<BodyRecogniser> =
            self.variants().iter().map(|variant| (variant.id, variant.recognise)).collect();
        if self == UsageEndpoint::GeminiRetrieveUserQuota {
            recognisers.extend(
                LOAD_CODE_ASSIST_VARIANTS.iter().map(|variant| (variant.id, variant.recognise)),
            );
        }
        recognisers
    }

    /// Every variant id of this endpoint's surface, in declaration order
    /// (the ids `ah_breakage_report::registry` lists for the surface).
    pub fn variant_ids(self) -> Vec<&'static str> {
        self.recognisers().into_iter().map(|(id, _)| id).collect()
    }
}

/// `host` without a `:port` suffix (an IPv6 literal keeps its brackets).
fn host_without_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if !name.ends_with(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            name
        }
        _ => host,
    }
}

/// The path of an origin-form (`/a/b?q`) or absolute-form
/// (`https://host/a/b?q`) request target, without query or fragment.
fn target_path(target: &str) -> &str {
    let without_scheme = target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
        .map(|rest| rest.find('/').map_or("/", |slash| &rest[slash..]));
    let path = without_scheme.unwrap_or(target);
    let end = path.find(['?', '#']).unwrap_or(path.len());
    &path[..end]
}

/// Why a usage body yielded no windows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageBodyError {
    /// The body is not a shape this module knows: no variant recognises it
    /// (not JSON, another object: `unknown_variant`), or the recognised
    /// variant's strict parse failed on a missing, mistyped or out-of-range
    /// member (the field class and the variant id). The body itself is
    /// never part of the error, only identifiers.
    #[error("the {surface} usage body does not have a known shape ({error})")]
    Drift {
        /// [`UsageEndpoint::surface`].
        surface: &'static str,
        /// Which variant was recognised, if any, and what failed.
        error: VariantError,
    },
}

impl UsageBodyError {
    /// The surface that drifted.
    pub fn surface(&self) -> &'static str {
        match self {
            UsageBodyError::Drift { surface, .. } => surface,
        }
    }

    /// The variant error (identifiers only).
    pub fn variant_error(&self) -> &VariantError {
        match self {
            UsageBodyError::Drift { error, .. } => error,
        }
    }

    /// The variant a report names: the recognised one, or `unknown`.
    pub fn variant(&self) -> &'static str {
        self.variant_error().variant()
    }

    /// `unknown_variant`, or the field class of the failed parse.
    pub fn error_class(&self) -> &'static str {
        self.variant_error().error_class()
    }

    /// The drift as a breakage report describes it (milestone AL22): the
    /// report's error class, the variant and the expected member that
    /// failed, built by the parser where it failed.
    pub fn detail(&self) -> crate::breakage::DriftDetail {
        crate::breakage::DriftDetail::of_body(self.variant_error())
    }
}

/// One window read from a usage body: everything an observation holds except
/// who and when (see [`BodyWindow::into_observation`]).
#[derive(Debug, Clone, PartialEq)]
pub struct BodyWindow {
    /// The endpoint it was read from.
    pub endpoint: UsageEndpoint,
    /// The window's period.
    pub window_kind: WindowKind,
    /// `""` for the account-wide window.
    pub scope: String,
    /// The provider's name for the window.
    pub label: Option<String>,
    /// Used share, 0-100 (above 100 while exceeded).
    pub used_percent: Option<f64>,
    /// Used amount in `unit`.
    pub used: Option<f64>,
    /// The limit in `unit`. For a `credits` window, the remaining balance.
    pub limit_value: Option<f64>,
    /// `requests`, `tokens`, `credits` or a currency (`usd`).
    pub unit: Option<String>,
    /// The window's state.
    pub status: WindowStatus,
    /// Absolute reset time, Unix milliseconds.
    pub reset_at_ms: Option<i64>,
    /// Whether `reset_at_ms` was given absolutely or converted from a
    /// relative "resets in" value with the observing clock.
    pub reset_basis: ResetBasis,
    /// The window length in seconds, when the body states it.
    pub window_seconds: Option<i64>,
}

impl BodyWindow {
    /// The observation of this window for `account`, made by `device_id` at
    /// `observed_at_ms` with `source` (`proxy_body` when the proxy saw an
    /// agent's call, `provider_api` when a collector made it). Its
    /// `source_detail` is the endpoint path.
    pub fn into_observation(
        self,
        account: &ObservedAccount,
        device_id: &str,
        observed_at_ms: i64,
        source: LimitSource,
    ) -> WindowObservation {
        WindowObservation {
            values: WindowValues {
                account_id: account.account_id.clone(),
                agent: account.agent.clone(),
                limit_provider: account.limit_provider,
                window_kind: self.window_kind,
                scope: self.scope,
                label: self.label,
                used_percent: self.used_percent,
                used: self.used,
                limit_value: self.limit_value,
                unit: self.unit,
                status: self.status,
                reset_at_ms: self.reset_at_ms,
                window_seconds: self.window_seconds,
                observed_at_ms,
                source,
                source_detail: Some(self.endpoint.path().to_string()),
                device_id: device_id.to_string(),
                observation_id: ObservationId::generate(observed_at_ms),
            },
            observed_at_raw_ms: observed_at_ms,
            reset_basis: self.reset_basis,
        }
    }
}

/// A usage body as its variants read it: the parsed JSON document and the
/// observing clock that a relative reset in it is anchored to.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageBody {
    /// The body's JSON.
    pub value: Value,
    /// When it was observed, Unix milliseconds.
    pub now_ms: i64,
}

impl UsageBody {
    /// `body` as JSON, observed at `now_ms`; `None` when it is not JSON (no
    /// variant can recognise it).
    pub fn from_bytes(body: &[u8], now_ms: i64) -> Option<Self> {
        serde_json::from_slice(body).ok().map(|value| UsageBody { value, now_ms })
    }

    /// The document's top-level members, when it is an object.
    fn members(&self) -> Option<&Map<String, Value>> {
        self.value.as_object()
    }
}

/// One known shape of a usage body.
pub type BodyVariant = Variant<UsageBody, Vec<BodyWindow>, ParseFailure>;

/// A variant id with its recogniser ([`UsageEndpoint::recognisers`]).
pub type BodyRecogniser = (&'static str, fn(&UsageBody) -> bool);

/// The id of each endpoint's first known body layout.
pub const BODY_VARIANT_V1: &str = "v1";

/// The id of an endpoint's second known body layout (today only the
/// Anthropic body's limits-only layout, milestone AL50).
pub const BODY_VARIANT_V2: &str = "v2";

/// Parse the body of one `endpoint` response, observed at `now_ms` (the
/// clock relative resets are anchored to). The windows are returned in a
/// deterministic order.
pub fn parse_usage_body(
    endpoint: UsageEndpoint,
    body: &[u8],
    now_ms: i64,
) -> Result<Vec<BodyWindow>, UsageBodyError> {
    read_usage_body(endpoint, body, now_ms).map(|(_, windows)| windows)
}

/// Read the body of one `endpoint` response through the endpoint's variants
/// (module docs, "Variants"): the recognised variant's id and every window,
/// or [`UsageBodyError::Drift`] and no window at all.
pub fn read_usage_body(
    endpoint: UsageEndpoint,
    body: &[u8],
    now_ms: i64,
) -> Result<(&'static str, Vec<BodyWindow>), UsageBodyError> {
    read_usage_reading(endpoint, body, now_ms).map(|reading| (reading.variant, reading.windows))
}

/// A usage body read in full ([`read_usage_reading`]): the recognised
/// variant, every window (the variant's own and those of the optional
/// members read beside it), and the drift of each optional member that did
/// not read.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageReading {
    /// The recognised variant's id.
    pub variant: &'static str,
    /// Every window, the variant's first, in a deterministic order.
    pub windows: Vec<BodyWindow>,
    /// One [`UsageBodyError::Drift`] per optional member whose shape is not
    /// the known one (module docs, "Optional members"): that member's
    /// window is left out, and every other window is kept.
    pub field_drifts: Vec<UsageBodyError>,
}

/// Read the body of one `endpoint` response through the endpoint's variants
/// and then its optional members (module docs, "Variants" and "Optional
/// members"). A body no variant reads is [`UsageBodyError::Drift`] with no
/// window at all; a body whose variant reads but one of whose optional
/// members does not is a reading with that member's drift in
/// [`UsageReading::field_drifts`].
pub fn read_usage_reading(
    endpoint: UsageEndpoint,
    body: &[u8],
    now_ms: i64,
) -> Result<UsageReading, UsageBodyError> {
    let drift = |error| UsageBodyError::Drift {
        surface: endpoint.surface(),
        error,
    };
    let body = UsageBody::from_bytes(body, now_ms).ok_or_else(|| {
        drift(VariantError::UnknownVariant {
            matched: Vec::new(),
        })
    })?;
    read_body_reading(endpoint, &body).map_err(drift)
}

/// [`read_usage_reading`] of a parsed body.
fn read_body_reading(
    endpoint: UsageEndpoint,
    body: &UsageBody,
) -> Result<UsageReading, VariantError> {
    let (variant, mut windows) = read_variant(endpoint.variants(), body)?;
    // Milestone AL48: whether the body shows a 5-hour limit, read from the
    // variant's own windows and anchors, before the optional members add
    // theirs.
    let five_hour_verdict = match endpoint {
        UsageEndpoint::AnthropicOauthUsage => anthropic_five_hour_verdict(body, &windows),
        _ => None,
    };
    let mut field_drifts = Vec::new();
    for (window, failure) in optional_members(endpoint, body) {
        match failure {
            None => windows.extend(window),
            Some(ParseFailure { class, field }) => field_drifts.push(UsageBodyError::Drift {
                surface: endpoint.surface(),
                error: VariantError::Parse {
                    variant,
                    class,
                    field,
                },
            }),
        }
    }
    if let Some(verdict) = five_hour_verdict {
        windows.push(five_hour_marker_window(endpoint, verdict));
    }
    Ok(UsageReading {
        variant,
        windows,
        field_drifts,
    })
}

/// The optional members of an `endpoint` body that are read outside its
/// variants' strict parse (module docs, "Optional members"): per member, its
/// window (if it states one) or its parse failure. Called only on a body a
/// variant read.
fn optional_members(
    endpoint: UsageEndpoint,
    body: &UsageBody,
) -> Vec<(Option<BodyWindow>, Option<ParseFailure>)> {
    match endpoint {
        UsageEndpoint::ChatgptWhamUsage => vec![match chatgpt_reset_credits(body) {
            Ok(credits) => (credits.window(), None),
            Err(failure) => (None, Some(failure)),
        }],
        UsageEndpoint::AnthropicOauthUsage => match anthropic_limit_resets(body) {
            Ok(Some(resets)) => {
                vec![(resets.window(), None), (resets.expiry_window(), None)]
            }
            Ok(None) => vec![(None, None)],
            Err(failure) => vec![(None, Some(failure))],
        },
        _ => Vec::new(),
    }
}

/// Read an already parsed body `value` of `endpoint` (the browser collector's
/// in-page JSON, whose layout is the endpoint's own). An optional member that
/// does not read is left out, as by [`read_usage_reading`]; the page has no
/// field-drift report of its own.
pub(crate) fn read_usage_value(
    endpoint: UsageEndpoint,
    value: &Value,
    now_ms: i64,
) -> Result<(&'static str, Vec<BodyWindow>), VariantError> {
    let body = UsageBody {
        value: value.clone(),
        now_ms,
    };
    read_body_reading(endpoint, &body).map(|reading| (reading.variant, reading.windows))
}

// ---------------------------------------------------------------------------
// Typed reads of a JSON object. A missing member and `null` read as `None`; a
// member of another type is a type mismatch. A recogniser never calls these:
// they read values, and only a parse function may.
//
// Every failure names the member that failed (milestone AL22, the drift
// detail of a breakage report): a [`FieldPath`] built from the parser's own
// member names (`&'static str` keys, so a member name the provider chose can
// never be one), with `*` for a position whose key the document chooses (a
// `seven_day_<x>` window) and `[]` for any element of an array, what the
// parser expected there, and the JSON type it found. Never a value.
// ---------------------------------------------------------------------------

/// A strict parse step: a value, or the failure (its class and member).
type Field<T> = Result<T, ParseFailure>;

/// The JSON type of `value` as a report observes it; `Missing` when absent.
fn observed_of(value: Option<&Value>) -> Observed {
    match value {
        None => Observed::Missing,
        Some(Value::Null) => Observed::Null,
        Some(Value::Bool(_)) => Observed::Bool,
        Some(Value::Number(_)) => Observed::Number,
        Some(Value::String(_)) => Observed::String,
        Some(Value::Array(_)) => Observed::Array,
        Some(Value::Object(_)) => Observed::Object,
    }
}

/// A failure of class `class` at `path`, where the parser expected
/// `expected` and found `observed`. The document root names no member, so a
/// failure there carries the class alone.
fn failure(
    class: FieldClass,
    path: FieldPath,
    expected: Expected,
    observed: Observed,
) -> ParseFailure {
    let field =
        (!path.is_root()).then(|| ChangedField::expected(path, expected).observed(observed));
    ParseFailure { class, field }
}

/// A JSON object of a body, with the path the parser reached it by.
#[derive(Clone)]
struct Object<'a> {
    members: &'a Map<String, Value>,
    path: FieldPath,
}

/// The elements of a JSON array of a body, with the path of any element
/// (`<array>[]`).
struct Elements<'a> {
    items: &'a [Value],
    path: FieldPath,
}

impl<'a> Elements<'a> {
    /// The elements in order.
    fn iter(&self) -> std::slice::Iter<'a, Value> {
        self.items.iter()
    }

    /// An element that must be an object.
    fn object(&self, item: &'a Value) -> Field<Object<'a>> {
        Object::of(item, self.path.clone())
    }
}

impl<'a> Object<'a> {
    /// `value` as an object reached by `path`; another type is a mismatch.
    fn of(value: &'a Value, path: FieldPath) -> Field<Self> {
        match value {
            Value::Object(members) => Ok(Object { members, path }),
            other => Err(failure(
                FieldClass::TypeMismatch,
                path,
                Expected::Object,
                observed_of(Some(other)),
            )),
        }
    }

    /// The path of the member `key`.
    fn at(&self, key: &'static str) -> FieldPath {
        self.path.clone().push_key(key)
    }

    fn has(&self, key: &str) -> bool {
        self.members.contains_key(key)
    }

    fn value(&self, key: &str) -> Option<&'a Value> {
        self.members.get(key).filter(|value| !value.is_null())
    }

    /// A type mismatch at `key`, where `expected` was wanted.
    fn mismatch(&self, key: &'static str, expected: Expected) -> ParseFailure {
        failure(
            FieldClass::TypeMismatch,
            self.at(key),
            expected,
            observed_of(self.members.get(key)),
        )
    }

    /// A value at `key` of the expected type that cannot be read as it
    /// (an unparseable date, an empty identifier).
    fn unparseable(&self, key: &'static str, expected: Expected) -> ParseFailure {
        failure(
            FieldClass::TypeMismatch,
            self.at(key),
            expected,
            Observed::Unparseable,
        )
    }

    /// A number at `key` outside the range the variant allows.
    fn out_of_range(&self, key: &'static str) -> ParseFailure {
        failure(
            FieldClass::OutOfRange,
            self.at(key),
            Expected::Number,
            Observed::OutOfRange,
        )
    }

    /// The member `key` the variant requires is absent (or `null`).
    fn missing(&self, key: &'static str, expected: Expected) -> ParseFailure {
        failure(
            FieldClass::MissingField,
            self.at(key),
            expected,
            observed_of(self.members.get(key)),
        )
    }

    /// A member the variant requires: absent (or `null`) is a missing field.
    fn required<T>(&self, key: &'static str, expected: Expected, value: Option<T>) -> Field<T> {
        value.ok_or_else(|| self.missing(key, expected))
    }

    fn object(&self, key: &'static str) -> Field<Option<Object<'a>>> {
        self.value(key).map(|value| Object::of(value, self.at(key))).transpose()
    }

    /// The object at a key the document chooses (`seven_day_<x>`): its path
    /// segment is `*`, never the key itself.
    fn object_dynamic(&self, key: &str) -> Field<Option<Object<'a>>> {
        let path = self.path.clone().push_dynamic();
        self.value(key).map(|value| Object::of(value, path)).transpose()
    }

    fn array(&self, key: &'static str) -> Field<Option<Elements<'a>>> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::Array(items)) => Ok(Some(Elements {
                items,
                path: self.at(key).push_array(),
            })),
            Some(_) => Err(self.mismatch(key, Expected::Array)),
        }
    }

    fn number(&self, key: &'static str) -> Field<Option<f64>> {
        match self.value(key) {
            None => Ok(None),
            Some(value) => value
                .as_f64()
                .filter(|number| number.is_finite())
                .map(Some)
                .ok_or_else(|| self.mismatch(key, Expected::Number)),
        }
    }

    fn string(&self, key: &'static str) -> Field<Option<&'a str>> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.as_str())),
            Some(_) => Err(self.mismatch(key, Expected::String)),
        }
    }

    fn bool(&self, key: &'static str) -> Field<Option<bool>> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::Bool(flag)) => Ok(Some(*flag)),
            Some(_) => Err(self.mismatch(key, Expected::Bool)),
        }
    }

    /// A reset time given as an ISO 8601 / RFC 3339 string or as Unix
    /// seconds or milliseconds ([`parse_reset_time_ms`]). An unreadable one
    /// is a type mismatch (an unparseable form).
    fn reset_time(&self, key: &'static str) -> Field<Option<i64>> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::String(text)) => parse_reset_time_ms(text)
                .map(Some)
                .ok_or_else(|| self.unparseable(key, Expected::String)),
            Some(Value::Number(number)) => number
                .as_f64()
                .and_then(|seconds| parse_reset_time_ms(&seconds.to_string()))
                .map(Some)
                .ok_or_else(|| self.unparseable(key, Expected::Number)),
            Some(_) => Err(self.mismatch(key, Expected::String)),
        }
    }

    /// A used percentage within `[0, BODY_USED_PERCENT_MAX]`.
    fn used_percent(&self, key: &'static str) -> Field<Option<f64>> {
        let value = self.number(key)?;
        if value.is_some_and(|used| !(0.0..=BODY_USED_PERCENT_MAX).contains(&used)) {
            return Err(self.out_of_range(key));
        }
        Ok(value)
    }
}

/// The top-level object of a body a recogniser accepted.
fn root(body: &UsageBody) -> Field<Object<'_>> {
    Object::of(&body.value, FieldPath::root())
}

// ---------------------------------------------------------------------------
// Anthropic /api/oauth/usage
// ---------------------------------------------------------------------------

/// The Anthropic windows Claude Code names, with their kind, scope and
/// length. Other `seven_day_<x>` members are weekly windows scoped `<x>`.
const ANTHROPIC_WINDOWS: &[(&str, WindowKind, &str, Option<i64>)] = &[
    (
        "five_hour",
        WindowKind::Rolling5h,
        "",
        Some(FIVE_HOURS_SECONDS),
    ),
    (
        "seven_day",
        WindowKind::Weekly,
        "",
        Some(SEVEN_DAYS_SECONDS),
    ),
    (
        "seven_day_opus",
        WindowKind::Weekly,
        identifiers::OPUS,
        Some(SEVEN_DAYS_SECONDS),
    ),
    (
        "seven_day_sonnet",
        WindowKind::Weekly,
        identifiers::SONNET,
        Some(SEVEN_DAYS_SECONDS),
    ),
];

/// ISO 4217 currencies without minor units
/// (<https://www.six-group.com/en/products-services/financial-information/data-standards.html>,
/// list one). Every other currency is taken to have two decimals.
const ZERO_DECIMAL_CURRENCIES: &[&str] = &[
    "bif", "clp", "djf", "gnf", "isk", "jpy", "kmf", "krw", "pyg", "rwf", "ugx", "uyi", "vnd",
    "vuv", "xaf", "xof", "xpf",
];

/// An amount in minor units of `currency` (lowercase) in major units.
fn major_units(amount_minor: f64, currency: &str) -> f64 {
    if ZERO_DECIMAL_CURRENCIES.contains(&currency) {
        amount_minor
    } else {
        amount_minor / 100.0
    }
}

/// A scope spelling from a provider's display name: lowercase, with runs of
/// anything but letters and digits as one `_` (`Opus` → `opus`,
/// `Sonnet 4.5` → `sonnet_4_5`).
pub(crate) fn scope_from_display_name(name: &str) -> String {
    let mut scope = String::new();
    for ch in name.trim().chars() {
        if ch.is_alphanumeric() {
            scope.extend(ch.to_lowercase());
        } else if !scope.ends_with('_') && !scope.is_empty() {
            scope.push('_');
        }
    }
    scope.trim_end_matches('_').to_string()
}

/// The `kind` of the `limits[]` entry that is the 5-hour (session) limit in
/// the existing fixtures (`anthropic.oauth_usage/v1.json`: `{"kind":
/// "session", "group": "session", …}`), the only spelling read (spec §
/// "Accounts with no 5-hour limit", signal (a)).
const ANTHROPIC_SESSION_LIMIT_KIND: &str = "session";

/// The member of the `v1` body that is the account-wide weekly window.
const ANTHROPIC_SEVEN_DAY: &str = "seven_day";

/// What an Anthropic usage body says about the account's 5-hour limit
/// (milestone AL48; spec § "Accounts with no 5-hour limit", signal (a)),
/// from the variant's `windows` and the body's anchors:
///
/// * **present** when `five_hour` yielded the account-wide `rolling_5h`
///   window (the idle reading included), or `limits[]` holds an entry of
///   `kind` `session`;
/// * **absent** when `five_hour` is missing or `null`, `limits[]` is an
///   array with no `session` entry, and `seven_day` yielded the account-wide
///   weekly window (the body reads the account's limits, so it is not an
///   empty or partial answer);
/// * `None` (no evidence) otherwise, such as a body with no `limits[]`.
///
/// The absent case needs the weekly window **`seven_day`** yielded, not any
/// account-wide weekly window: a `v2` body (milestone AL50) has its weekly
/// window from a `limits[]` entry of `kind` `weekly` and no `seven_day`, so
/// without a `session` entry it yields no verdict, never `absent` (spec §
/// "Accounts with no 5-hour limit", "A body with only `limits[]`").
///
/// How a verified account's body really represents the missing limit is
/// unconfirmed (spec Open Question 25): nothing beyond the fixtures' members
/// is read, and a shape this rule does not know is no evidence.
fn anthropic_five_hour_verdict(
    body: &UsageBody,
    windows: &[BodyWindow],
) -> Option<FiveHourVerdict> {
    let members = body.members()?;
    let account_wide = |kind| {
        windows
            .iter()
            .any(|window| window.window_kind == kind && window.scope.is_empty())
    };
    // The account-wide weekly window `v1` read from `seven_day` carries that
    // member's name as its label (`anthropic_v1_parse`).
    let seven_day_weekly = windows.iter().any(|window| {
        window.window_kind == WindowKind::Weekly
            && window.scope.is_empty()
            && window.label.as_deref() == Some(ANTHROPIC_SEVEN_DAY)
    });
    let session_entry = members.get("limits").and_then(Value::as_array).map(|limits| {
        limits.iter().any(|entry| {
            entry.get("kind").and_then(Value::as_str) == Some(ANTHROPIC_SESSION_LIMIT_KIND)
        })
    });
    if account_wide(WindowKind::Rolling5h) || session_entry == Some(true) {
        return Some(FiveHourVerdict::Present);
    }
    let five_hour_missing = matches!(members.get("five_hour"), None | Some(Value::Null));
    (five_hour_missing && session_entry == Some(false) && seven_day_weekly)
        .then_some(FiveHourVerdict::Absent)
}

/// The 5-hour-limit marker of a usage body (milestone AL48): an `other`
/// window scoped [`crate::FIVE_HOUR_LIMIT_API_SCOPE`] whose `label` is the
/// verdict, with no value. Every path that records the body's windows (the
/// proxy, the provider-API collector, the browser collector's JSON route)
/// records it with them.
fn five_hour_marker_window(endpoint: UsageEndpoint, verdict: FiveHourVerdict) -> BodyWindow {
    BodyWindow {
        endpoint,
        window_kind: WindowKind::Other,
        scope: FiveHourSignal::UsageApi.scope().to_string(),
        label: Some(verdict.as_str().to_string()),
        used_percent: None,
        used: None,
        limit_value: None,
        unit: None,
        status: WindowStatus::Ok,
        reset_at_ms: None,
        reset_basis: ResetBasis::Absolute,
        window_seconds: None,
    }
}

/// The Anthropic body's variants: `v1`, the windows as members, and `v2`
/// (milestone AL50), the windows as `limits[]` entries only.
const ANTHROPIC_VARIANTS: &[BodyVariant] = &[
    Variant {
        id: BODY_VARIANT_V1,
        recognise: anthropic_v1_recognise,
        parse: anthropic_v1_parse,
    },
    Variant {
        id: BODY_VARIANT_V2,
        recognise: anthropic_v2_recognise,
        parse: anthropic_v2_parse,
    },
];

/// `v1`: an object with a `five_hour` or a `seven_day` member (either may be
/// `null`).
fn anthropic_v1_recognise(body: &UsageBody) -> bool {
    body.members().is_some_and(|members| {
        members.contains_key("five_hour") || members.contains_key("seven_day")
    })
}

/// The Claude windows a limit reset can clear, as Claude Code 2.1.300 lists
/// them for its grant program (the `cedar_ember` client module's window
/// list). A name outside it is dropped, so that no provider text is stored.
pub const CLAUDE_RESET_WINDOWS: &[&str] = &[
    "five_hour",
    "seven_day",
    "seven_day_overage_included",
    "seven_day_opus",
    "seven_day_sonnet",
    "seven_day_cowork",
    "seven_day_omelette",
    "seven_day_oauth_apps",
];

/// The grant kinds Claude Code 2.1.322 names (`type` of a `cedar_ember`
/// grant). Another value is kept as `None`, so that no provider text is
/// stored.
pub const CLAUDE_GRANT_KINDS: &[&str] = &["session", "weekly", "full"];

/// One grant of Claude's `cedar_ember` program, as Claude Code 2.1.322 reads
/// it (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: banked resets
/// (CLD-M10, CLD-M11)"; `specs/Account-Limits-Dashboard.md` § Banked
/// resets). Every grant of the body is kept, usable now or not, with its
/// expiry.
#[derive(Clone, PartialEq, Eq)]
pub struct ClaudeResetGrant {
    /// The grant's id: what a claim names (`grant_id`). It is used by the
    /// claim path only and is **never** stored in a window, so the
    /// account-limits store and its synchronization never carry it.
    pub id: String,
    /// `type`, when it is one of [`CLAUDE_GRANT_KINDS`].
    pub kind: Option<&'static str>,
    /// `resets_left`.
    pub resets_left: u32,
    /// `ends_at`, Unix milliseconds: when the grant's unused resets expire.
    pub ends_at_ms: Option<i64>,
    /// `clears`, known window names only ([`CLAUDE_RESET_WINDOWS`]).
    pub clears: Vec<&'static str>,
    /// `usable_now` (absent reads as `false`).
    pub usable_now: bool,
    /// `use_requires_limit` (absent reads as `true`, as Claude Code reads
    /// it): a reset of this grant can be spent only while the account is at
    /// a limit the grant clears.
    pub use_requires_limit: bool,
    /// `paused` (absent reads as `false`).
    pub paused: bool,
}

impl std::fmt::Debug for ClaudeResetGrant {
    // The id is provider text the claim path alone needs; a `Debug` dump of
    // a reading (logs, test failures) leaves it out.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeResetGrant")
            .field("id", &"[kept for the claim]")
            .field("kind", &self.kind)
            .field("resets_left", &self.resets_left)
            .field("ends_at_ms", &self.ends_at_ms)
            .field("clears", &self.clears)
            .field("usable_now", &self.usable_now)
            .field("use_requires_limit", &self.use_requires_limit)
            .field("paused", &self.paused)
            .finish()
    }
}

impl ClaudeResetGrant {
    /// Whether a reset of this grant may be claimed now: resets left,
    /// `usable_now`, not paused, and (`at` = when) not past `ends_at`.
    pub fn claimable_at(&self, now_ms: i64) -> bool {
        self.resets_left > 0
            && self.usable_now
            && !self.paused
            && self.ends_at_ms.is_none_or(|ends| ends > now_ms)
    }
}

/// What a Claude `/api/oauth/usage` body states about the account's limit
/// resets (milestones AL27, CLD-M10). Read from the body Claude Code fetches
/// as `/api/oauth/usage?cedar_ember=1&skip_spend=1` (and
/// `?at_wall=1&skip_spend=1` at a limit), which the cloud launcher now
/// requests itself with the account's full login (Account-Limits-Dashboard
/// Open Question 14, Option B). The layout is the Claude Code 2.1.322
/// bundle's own reading of two optional members; it is **unconfirmed on the
/// wire** until the live check `live_usage_request_variants_compared`:
///
/// * `cedar_ember` (a grant program): `{eligible, ineligible_reason?,
///   at_limit?, grants?: [{id, type?, resets_left, resets_total, usable_now,
///   use_requires_limit?, clears: [<window>], starts_at?, ends_at?, paused?,
///   …}], next_grant_id?, weekly_resets_at?, cooldown_until?}`;
/// * `juniper_tide` (the weekly session-limit reset): `{eligible,
///   ineligible_reason?, in_experiment?, arm?, available?,
///   next_available_at?, weekly_resets_at?, resets_per_week?}`.
///
/// The `anthropic-ratelimit-unified-representative-claim` header is **not**
/// a grant: Claude Code reads it as the `rateLimitType` of a limit error,
/// the window the aggregate status and reset describe, and offers a grant
/// for that window from the body above. A grant's id is kept in
/// [`ClaudeResetGrant::id`] for the claim and never in a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeLimitResets {
    /// Resets usable now: the next grant's `resets_left` when it is
    /// `usable_now` and not paused (`cedar_ember`), or 1 when `available`
    /// (`juniper_tide`); 0 otherwise.
    pub available_count: u32,
    /// When the next reset becomes available, Unix milliseconds:
    /// `juniper_tide.next_available_at`, or `cedar_ember.cooldown_until`;
    /// `None` when the body names no time.
    pub next_available_at_ms: Option<i64>,
    /// The windows a reset clears, from [`CLAUDE_RESET_WINDOWS`] only:
    /// `five_hour` for the session-limit reset, the next grant's `clears`
    /// for a grant.
    pub clears: Vec<&'static str>,
    /// Every grant of `cedar_ember`, in the body's order; empty for
    /// `juniper_tide`.
    pub grants: Vec<ClaudeResetGrant>,
    /// `cedar_ember.at_limit`.
    pub at_limit: Option<bool>,
    /// `cedar_ember.next_grant_id`: the grant Claude Code offers first.
    pub next_grant_id: Option<String>,
    /// `cedar_ember.cooldown_until`, Unix milliseconds.
    pub cooldown_until_ms: Option<i64>,
}

impl ClaudeLimitResets {
    /// The banked resets: `resets_left` summed over every grant (usable now
    /// or not). `None` for `juniper_tide`, which states no count.
    pub fn banked_count(&self) -> Option<u32> {
        if self.grants.is_empty() && self.next_grant_id.is_none() && self.at_limit.is_none() {
            // `juniper_tide`, or a `cedar_ember` that names no grant at all.
            return None;
        }
        Some(
            self.grants
                .iter()
                .fold(0u32, |sum, grant| sum.saturating_add(grant.resets_left)),
        )
    }

    /// The grant whose unused resets expire first: the soonest `ends_at`
    /// among grants with resets left (a grant without `ends_at` sorts last).
    pub fn soonest_expiring(&self) -> Option<&ClaudeResetGrant> {
        self.grants
            .iter()
            .filter(|grant| grant.resets_left > 0)
            .min_by_key(|grant| grant.ends_at_ms.unwrap_or(i64::MAX))
    }

    /// The banked-reset row of this reading: the count in `limit_value`, the
    /// next availability as its `reset_at_ms`, the cleared windows as its
    /// label (`five_hour`, `five_hour,seven_day`).
    fn window(&self) -> Option<BodyWindow> {
        Some(BodyWindow {
            endpoint: UsageEndpoint::AnthropicOauthUsage,
            window_kind: WindowKind::Credits,
            scope: RESET_CREDITS_SCOPE.to_string(),
            label: (!self.clears.is_empty()).then(|| self.clears.join(",")),
            used_percent: None,
            used: None,
            limit_value: Some(f64::from(self.available_count)),
            unit: Some(RESET_CREDITS_UNIT.to_string()),
            status: WindowStatus::Ok,
            reset_at_ms: self.next_available_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        })
    }

    /// The banked-expiry row of this reading (milestone CLD-M10, AL-AREQ17):
    /// the banked count ([`Self::banked_count`]) in `limit_value`, the
    /// soonest expiry ([`Self::soonest_expiring`]) as its `reset_at_ms`, and
    /// the windows that grant clears as its label. `None` for a program that
    /// states no grants (`juniper_tide`).
    fn expiry_window(&self) -> Option<BodyWindow> {
        let banked = self.banked_count()?;
        let soonest = self.soonest_expiring();
        Some(BodyWindow {
            endpoint: UsageEndpoint::AnthropicOauthUsage,
            window_kind: WindowKind::Credits,
            scope: RESET_CREDITS_EXPIRY_SCOPE.to_string(),
            label: soonest
                .filter(|grant| !grant.clears.is_empty())
                .map(|grant| grant.clears.join(",")),
            used_percent: None,
            used: None,
            limit_value: Some(f64::from(banked)),
            unit: Some(RESET_CREDITS_UNIT.to_string()),
            status: WindowStatus::Ok,
            reset_at_ms: soonest.and_then(|grant| grant.ends_at_ms),
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        })
    }
}

/// Read the limit-reset members of a Claude `/api/oauth/usage` body
/// ([`ClaudeLimitResets`]). `Ok(None)` when neither member is present, or
/// the present ones say the account is not eligible (no such feature for
/// it); a member of another shape is [`UsageBodyError::Drift`] of that
/// member alone ([`read_usage_reading`]). A `cedar_ember` the account is
/// eligible for is preferred, since it states counts.
pub fn parse_anthropic_limit_resets(
    body: &[u8],
) -> Result<Option<ClaudeLimitResets>, UsageBodyError> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::AnthropicOauthUsage;
    let drift = |error| UsageBodyError::Drift {
        surface: ENDPOINT.surface(),
        error,
    };
    let body = UsageBody::from_bytes(body, 0).ok_or_else(|| {
        drift(VariantError::UnknownVariant {
            matched: Vec::new(),
        })
    })?;
    let (variant, _) = read_variant(ENDPOINT.variants(), &body).map_err(drift)?;
    anthropic_limit_resets(&body).map_err(|ParseFailure { class, field }| {
        drift(VariantError::Parse {
            variant,
            class,
            field,
        })
    })
}

/// The names in a `clears` array that [`CLAUDE_RESET_WINDOWS`] knows.
fn known_reset_windows(object: &Object<'_>, key: &'static str) -> Field<Vec<&'static str>> {
    let Some(items) = object.array(key)? else {
        return Ok(Vec::new());
    };
    let mut known = Vec::new();
    for item in items.iter() {
        let Value::String(name) = item else {
            return Err(object.mismatch(key, Expected::Array));
        };
        if let Some(window) = CLAUDE_RESET_WINDOWS.iter().find(|window| **window == name) {
            if !known.contains(window) {
                known.push(*window);
            }
        }
    }
    Ok(known)
}

/// The limit-reset members of a body an Anthropic variant recognised.
fn anthropic_limit_resets(body: &UsageBody) -> Field<Option<ClaudeLimitResets>> {
    let root = root(body)?;
    if let Some(program) = root.object("cedar_ember")? {
        let eligible = program.required("eligible", Expected::Bool, program.bool("eligible")?)?;
        if eligible {
            let next_id = program.string("next_grant_id")?;
            let cooldown_until = program.reset_time("cooldown_until")?;
            let at_limit = program.bool("at_limit")?;
            let mut available_count = 0;
            let mut clears = Vec::new();
            let mut kept = Vec::new();
            if let Some(grants) = program.array("grants")? {
                for grant in grants.iter() {
                    let grant = grants.object(grant)?;
                    let id = grant.required("id", Expected::String, grant.string("id")?)?;
                    let left = grant.required(
                        "resets_left",
                        Expected::Number,
                        grant.number("resets_left")?,
                    )?;
                    if left.fract() != 0.0 {
                        return Err(grant.unparseable("resets_left", Expected::Number));
                    }
                    if !(0.0..=f64::from(RESET_CREDITS_COUNT_MAX)).contains(&left) {
                        return Err(grant.out_of_range("resets_left"));
                    }
                    let usable = grant.bool("usable_now")?.unwrap_or(false);
                    let paused = grant.bool("paused")?.unwrap_or(false);
                    let use_requires_limit = grant.bool("use_requires_limit")?.unwrap_or(true);
                    let ends_at_ms = grant.reset_time("ends_at")?;
                    let kind = grant
                        .string("type")?
                        .and_then(|kind| CLAUDE_GRANT_KINDS.iter().find(|known| **known == kind))
                        .copied();
                    let grant_clears = known_reset_windows(&grant, "clears")?;
                    // Claude Code offers only the program's next grant.
                    if next_id == Some(id) {
                        clears = grant_clears.clone();
                        if usable && !paused {
                            available_count = left as u32;
                        }
                    }
                    kept.push(ClaudeResetGrant {
                        id: id.to_owned(),
                        kind,
                        resets_left: left as u32,
                        ends_at_ms,
                        clears: grant_clears,
                        usable_now: usable,
                        use_requires_limit,
                        paused,
                    });
                }
            }
            return Ok(Some(ClaudeLimitResets {
                available_count,
                next_available_at_ms: if available_count == 0 {
                    cooldown_until
                } else {
                    None
                },
                clears,
                grants: kept,
                at_limit,
                next_grant_id: next_id.map(str::to_owned),
                cooldown_until_ms: cooldown_until,
            }));
        }
    }
    if let Some(program) = root.object("juniper_tide")? {
        let eligible = program.required("eligible", Expected::Bool, program.bool("eligible")?)?;
        let available = program.bool("available")?.unwrap_or(false);
        let next_available_at_ms = program.reset_time("next_available_at")?;
        if eligible {
            return Ok(Some(ClaudeLimitResets {
                available_count: u32::from(available),
                next_available_at_ms: if available {
                    None
                } else {
                    next_available_at_ms
                },
                clears: vec!["five_hour"],
                grants: Vec::new(),
                at_limit: None,
                next_grant_id: None,
                cooldown_until_ms: None,
            }));
        }
    }
    Ok(None)
}

/// Parse a `GET /api/oauth/usage` body. The body must be an object with a
/// `five_hour` or a `seven_day` member (either may be `null`; `v1`), or with
/// neither and a `limits` array (`v2`, milestone AL50).
pub fn parse_anthropic_oauth_usage(body: &[u8]) -> Result<Vec<BodyWindow>, UsageBodyError> {
    // The body states absolute resets only, so no clock is needed.
    parse_usage_body(UsageEndpoint::AnthropicOauthUsage, body, 0)
}

fn anthropic_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::AnthropicOauthUsage;
    let root = root(body)?;
    let mut windows = Vec::new();
    // `window` is the member `label` names, already read as an object (its
    // path names the parser's key, or `*` for a `seven_day_<x>` the document
    // chose).
    let utilization_window = |label: &str,
                              window: Option<Object<'_>>,
                              kind: WindowKind,
                              scope: &str,
                              window_seconds: Option<i64>|
     -> Field<Option<BodyWindow>> {
        let Some(window) = window else {
            return Ok(None);
        };
        let used_percent = window.used_percent("utilization")?;
        let reset_at_ms = window.reset_time("resets_at")?;
        if used_percent.is_none() && reset_at_ms.is_none() {
            return Ok(None);
        }
        Ok(Some(BodyWindow {
            endpoint: ENDPOINT,
            window_kind: kind,
            scope: scope.to_string(),
            label: Some(label.to_string()),
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status: status_from_used_percent(used_percent),
            reset_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds,
        }))
    };

    for (key, kind, scope, window_seconds) in ANTHROPIC_WINDOWS {
        windows.extend(utilization_window(
            key,
            root.object(key)?,
            *kind,
            scope,
            *window_seconds,
        )?);
    }
    // Other weekly windows (`seven_day_oauth_apps`, `seven_day_overage_included`,
    // …), in key order. `seven_day_overage_included` is scoped as the
    // `7d_oi` header window is, so header and body observations merge. The
    // provider chooses these names, so a failure inside one names it `*`.
    let mut other_weekly: Vec<&String> = root
        .members
        .keys()
        .filter(|key| {
            key.strip_prefix("seven_day_").is_some_and(|rest| !rest.is_empty())
                && !ANTHROPIC_WINDOWS.iter().any(|(known, ..)| known == key)
        })
        .collect();
    other_weekly.sort();
    for key in other_weekly {
        let scope = &key["seven_day_".len()..];
        windows.extend(utilization_window(
            key,
            root.object_dynamic(key)?,
            WindowKind::Weekly,
            scope,
            Some(SEVEN_DAYS_SECONDS),
        )?);
    }

    // `limits[]`: the per-model weekly windows Claude Code shows as
    // "Current week (<model>)" (`kind` `weekly_scoped` with a model display
    // name). A model a `seven_day_<x>` member already gave is not repeated.
    // Other kinds are not known and are ignored.
    if let Some(limits) = root.array("limits")? {
        for entry in limits.iter() {
            let entry = limits.object(entry)?;
            if entry.string("kind")? != Some("weekly_scoped") {
                continue;
            }
            let model_name = match entry.object("scope")? {
                Some(scope) => match scope.object("model")? {
                    Some(model) => model.string("display_name")?,
                    None => None,
                },
                None => None,
            };
            let Some(scope) = model_name.map(scope_from_display_name).filter(|s| !s.is_empty())
            else {
                continue;
            };
            if windows
                .iter()
                .any(|window| window.window_kind == WindowKind::Weekly && window.scope == scope)
            {
                continue;
            }
            let used_percent =
                entry.required("percent", Expected::Number, entry.used_percent("percent")?)?;
            windows.push(BodyWindow {
                endpoint: ENDPOINT,
                window_kind: WindowKind::Weekly,
                label: Some(format!("seven_day_{scope}")),
                scope,
                used_percent: Some(used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: status_from_used_percent(Some(used_percent)),
                reset_at_ms: entry.reset_time("resets_at")?,
                reset_basis: ResetBasis::Absolute,
                window_seconds: Some(SEVEN_DAYS_SECONDS),
            });
        }
    }

    // `extra_usage`: the paid usage beyond the plan, a balance (`credits`).
    // Disabled extra usage is no balance and records nothing.
    if let Some(extra) = root.object("extra_usage")? {
        let enabled = extra.required("is_enabled", Expected::Bool, extra.bool("is_enabled")?)?;
        if enabled {
            let currency = extra.string("currency")?.unwrap_or("USD").to_ascii_lowercase();
            let used_minor = extra.number("used_credits")?;
            let limit_minor = extra.number("monthly_limit")?;
            if used_minor.is_some_and(|used| used < 0.0) {
                return Err(extra.out_of_range("used_credits"));
            }
            if limit_minor.is_some_and(|limit| limit < 0.0) {
                return Err(extra.out_of_range("monthly_limit"));
            }
            // No monthly limit is an unlimited balance, as Claude Code reads it.
            let (limit_value, label) = match limit_minor {
                None => (None, Some("unlimited".to_string())),
                Some(limit) => (
                    Some(major_units(
                        (limit - used_minor.unwrap_or(0.0)).max(0.0),
                        &currency,
                    )),
                    Some("extra_usage".to_string()),
                ),
            };
            windows.push(BodyWindow {
                endpoint: ENDPOINT,
                window_kind: WindowKind::Credits,
                scope: String::new(),
                label,
                used_percent: extra.used_percent("utilization")?,
                used: used_minor.map(|used| major_units(used, &currency)),
                limit_value,
                unit: Some(currency),
                // A balance refuses no request by itself (see the Codex
                // credits rule in `headers`).
                status: WindowStatus::Ok,
                reset_at_ms: None,
                reset_basis: ResetBasis::Absolute,
                window_seconds: None,
            });
        }
    }
    Ok(windows)
}

/// The `kind` of a `limits[]` entry that is the account-wide weekly window
/// in a `v2` body.
const ANTHROPIC_WEEKLY_LIMIT_KIND: &str = "weekly";

/// The `kind` of a `limits[]` entry that is a per-model weekly window
/// (`scope.model.display_name` names the model).
const ANTHROPIC_WEEKLY_SCOPED_LIMIT_KIND: &str = "weekly_scoped";

/// `v2` (milestone AL50; spec § Provider sources, "The usage JSON with only
/// `limits[]`", **U**): an object with neither a `five_hour` nor a
/// `seven_day` member and a `limits` array. The exclusion keeps every body
/// recognised by exactly one of `v1` and `v2`.
fn anthropic_v2_recognise(body: &UsageBody) -> bool {
    body.members().is_some_and(|members| {
        !members.contains_key("five_hour")
            && !members.contains_key(ANTHROPIC_SEVEN_DAY)
            && members.get("limits").is_some_and(Value::is_array)
    })
}

/// The model display name of a `weekly_scoped` entry
/// (`scope.model.display_name`), as `v1` reads it.
fn limits_entry_model_name<'a>(entry: &Object<'a>) -> Field<Option<&'a str>> {
    Ok(match entry.object("scope")? {
        Some(scope) => match scope.object("model")? {
            Some(model) => model.string("display_name")?,
            None => None,
        },
        None => None,
    })
}

/// Read a `v2` body through its `limits[]` (milestone AL50):
///
/// * `kind` `session` is the account-wide `rolling_5h` window, `weekly` the
///   account-wide `weekly` window, and `weekly_scoped` the window
///   `weekly/<model display name>` ([`scope_from_display_name`]; an entry
///   without a model name is skipped, and a model already read is not
///   repeated, as in `v1`);
/// * `percent` is the used share on the 0-100 scale and is required;
///   `resets_at` is an ISO 8601 string or `null` (no reset);
/// * an entry of any other `kind`, or with no `kind`, is skipped;
/// * a second account-wide `session` or `weekly` entry is drift at
///   `limits[].kind`: two values for one window would be a guessed reading
///   (AL-AREQ9).
///
/// `group`, `severity`, `is_active` and every other member are not read. No
/// window at all ("no subscription windows") is a successful read.
fn anthropic_v2_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::AnthropicOauthUsage;
    let root = root(body)?;
    let limits = root.required("limits", Expected::Array, root.array("limits")?)?;
    let mut windows: Vec<BodyWindow> = Vec::new();
    for entry in limits.iter() {
        let entry = limits.object(entry)?;
        let (kind, scope, label, window_seconds) = match entry.string("kind")? {
            Some(ANTHROPIC_SESSION_LIMIT_KIND) => (
                WindowKind::Rolling5h,
                String::new(),
                ANTHROPIC_SESSION_LIMIT_KIND.to_string(),
                FIVE_HOURS_SECONDS,
            ),
            Some(ANTHROPIC_WEEKLY_LIMIT_KIND) => (
                WindowKind::Weekly,
                String::new(),
                ANTHROPIC_WEEKLY_LIMIT_KIND.to_string(),
                SEVEN_DAYS_SECONDS,
            ),
            Some(ANTHROPIC_WEEKLY_SCOPED_LIMIT_KIND) => {
                let Some(scope) = limits_entry_model_name(&entry)?
                    .map(scope_from_display_name)
                    .filter(|scope| !scope.is_empty())
                else {
                    continue;
                };
                let label = format!("seven_day_{scope}");
                (WindowKind::Weekly, scope, label, SEVEN_DAYS_SECONDS)
            }
            // An unknown kind is skipped, not drift (spec, AL50 (c)).
            _ => continue,
        };
        if windows.iter().any(|window| window.window_kind == kind && window.scope == scope) {
            if scope.is_empty() {
                return Err(failure(
                    FieldClass::OutOfRange,
                    entry.at("kind"),
                    Expected::Enum,
                    Observed::OutOfRange,
                ));
            }
            continue;
        }
        let used_percent = entry.number("percent")?;
        let used_percent = entry.required("percent", Expected::Number, used_percent)?;
        if !(0.0..=100.0).contains(&used_percent) {
            return Err(entry.out_of_range("percent"));
        }
        let reset_at_ms = entry
            .string("resets_at")?
            .map(|text| {
                parse_rfc3339_ms(text)
                    .ok_or_else(|| entry.unparseable("resets_at", Expected::String))
            })
            .transpose()?;
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind: kind,
            scope,
            label: Some(label),
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: status_from_used_percent(Some(used_percent)),
            reset_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds: Some(window_seconds),
        });
    }
    Ok(windows)
}

// ---------------------------------------------------------------------------
// ChatGPT /backend-api/wham/usage
// ---------------------------------------------------------------------------

/// The windows of one `RateLimitStatusDetails` (`primary_window`,
/// `secondary_window`) for limit id `id`, appended to `windows`.
fn chatgpt_rate_limit(
    details: Object<'_>,
    id: &str,
    limit_name: Option<&str>,
    now_ms: i64,
    windows: &mut Vec<BodyWindow>,
) -> Field<()> {
    for (slot, member) in [
        ("primary", "primary_window"),
        ("secondary", "secondary_window"),
    ] {
        let Some(window) = details.object(member)? else {
            continue;
        };
        let used_percent = window.required(
            "used_percent",
            Expected::Number,
            window.used_percent("used_percent")?,
        )?;
        let window_seconds = window
            .number("limit_window_seconds")?
            .map(|seconds| seconds as i64)
            .filter(|s| *s > 0);
        // `reset_at` is Unix seconds; the generated model defaults it to 0, so
        // a non-positive value is no reset. `reset_after_seconds` is the
        // relative form.
        let (reset_at_ms, reset_basis) = match window.number("reset_at")?.filter(|at| *at > 0.0) {
            Some(at) => (parse_reset_time_ms(&at.to_string()), ResetBasis::Absolute),
            None => match window.number("reset_after_seconds")?.filter(|after| *after >= 0.0) {
                Some(after) => (
                    Some(now_ms.saturating_add((after * 1000.0) as i64)),
                    ResetBasis::Relative,
                ),
                None => (None, ResetBasis::Absolute),
            },
        };
        // Codex's own rule: a 0 % window with no length and no reset carries
        // no data.
        if used_percent == 0.0 && window_seconds.is_none() && reset_at_ms.is_none() {
            continue;
        }
        let (window_kind, scope) = codex_window_kind_and_scope(id, slot, window_seconds);
        windows.push(BodyWindow {
            endpoint: UsageEndpoint::ChatgptWhamUsage,
            window_kind,
            scope,
            label: limit_name.map(str::to_string),
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: status_from_used_percent(Some(used_percent)),
            reset_at_ms,
            reset_basis,
            window_seconds,
        });
    }
    Ok(())
}

/// A Codex limit id as Codex normalizes one (lowercase, `_` for `-`), which
/// is how the `x-<limit_id>-*` headers name the same limit.
pub(crate) fn codex_limit_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('-', "_")
}

/// The ChatGPT body's variants.
const CHATGPT_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: chatgpt_v1_recognise,
    parse: chatgpt_v1_parse,
}];

/// `v1`: an object with a `plan_type` string (required by
/// `RateLimitStatusPayload`). The member's type is an anchor; its value is
/// not read.
fn chatgpt_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .is_some_and(|members| members.get("plan_type").is_some_and(Value::is_string))
}

/// Parse a `GET /backend-api/wham/usage` body. The body must be an object
/// with a `plan_type` string (required by `RateLimitStatusPayload`).
pub fn parse_chatgpt_wham_usage(
    body: &[u8],
    now_ms: i64,
) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::ChatgptWhamUsage, body, now_ms)
}

fn chatgpt_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::ChatgptWhamUsage;
    let now_ms = body.now_ms;
    let root = root(body)?;
    root.required("plan_type", Expected::String, root.string("plan_type")?)?;
    let mut windows = Vec::new();
    if let Some(details) = root.object("rate_limit")? {
        chatgpt_rate_limit(details, CODEX_DEFAULT_LIMIT_ID, None, now_ms, &mut windows)?;
    }
    // Each additional limit is a limit id of its own: Codex takes
    // `metered_feature` as the snapshot's `limit_id` (the `x-<limit_id>-*`
    // header family) and `limit_name` as its display name.
    if let Some(additional) = root.array("additional_rate_limits")? {
        for entry in additional.iter() {
            let entry = additional.object(entry)?;
            let feature = entry.required(
                "metered_feature",
                Expected::String,
                entry.string("metered_feature")?,
            )?;
            let limit_name =
                entry.required("limit_name", Expected::String, entry.string("limit_name")?)?;
            let id = codex_limit_id(feature);
            if id.is_empty() {
                return Err(entry.unparseable("metered_feature", Expected::String));
            }
            if let Some(details) = entry.object("rate_limit")? {
                chatgpt_rate_limit(details, &id, Some(limit_name), now_ms, &mut windows)?;
            }
        }
    }
    if let Some(credits) = root.object("credits")? {
        let has_credits =
            credits.required("has_credits", Expected::Bool, credits.bool("has_credits")?)?;
        let unlimited =
            credits.required("unlimited", Expected::Bool, credits.bool("unlimited")?)?;
        // The balance is a decimal string (`CreditStatusDetails.balance`).
        let balance = credits
            .string("balance")?
            .map(|text| {
                text.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| credits.unparseable("balance", Expected::String))
            })
            .transpose()?;
        let (limit_value, label) = codex_credits_balance(has_credits, unlimited, balance);
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind: WindowKind::Credits,
            scope: String::new(),
            label,
            used_percent: None,
            used: None,
            limit_value,
            unit: Some("credits".to_string()),
            status: WindowStatus::Ok,
            reset_at_ms: None,
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        });
    }
    Ok(windows)
}

/// The plan a `GET /backend-api/wham/usage` body names (`plan_type`, a
/// required string of `RateLimitStatusPayload`: `free`, `plus`, `pro`,
/// `team`, …), trimmed; `None` when the body is not that shape or names an
/// empty plan. The caller decides whether the value is a plausible plan name
/// before storing it (`crate::api_collectors::plan_tier_name`).
pub fn parse_chatgpt_wham_plan_type(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let plan = value.get("plan_type")?.as_str()?.trim();
    (!plan.is_empty()).then(|| plan.to_string())
}

/// The largest banked-reset count a `wham/usage` body may state. Codex
/// grants one reset at launch and more are earned (`specs/Credentials-Management.md`
/// § Banked reset credits); a count beyond this is taken as a change of
/// meaning and the member as drifted.
pub const RESET_CREDITS_COUNT_MAX: u32 = 1_000;

/// What a `GET /backend-api/wham/usage` body states about banked rate-limit
/// resets (milestone AL27), read as Codex's passive usage reader reads it:
/// `rate_limit_reset_credits` is an optional `RateLimitResetCreditsSummary
/// {available_count: i64}` and `rate_limit_upsell` an optional opaque value
/// (`RateLimitStatusWithResetCredits` in
/// `third-party/codex/codex-rs/backend-client/src/types.rs`, read by
/// `get_rate_limits_with_reset_credits` in `client/rate_limit_resets.rs`,
/// which sends no reserve header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChatgptResetCredits {
    /// `rate_limit_reset_credits.available_count`; `None` when the member is
    /// absent or `null` (an account or a backend without the feature). `0`
    /// is a reading: the account has the feature and no reset banked.
    pub available_count: Option<u32>,
    /// Whether `rate_limit_upsell` is present and not `null`. Noted, not
    /// stored: Codex shows it only for the signed-in account
    /// (`account_processor.rs`, `matches_active_account`), and its content
    /// is the backend's banner, which nothing here displays.
    pub upsell_present: bool,
}

impl ChatgptResetCredits {
    /// The banked-reset row of this reading (spec § Window kinds and scopes,
    /// [`crate::model::RESET_CREDITS_SCOPE`]), when the body stated a count.
    fn window(self) -> Option<BodyWindow> {
        let count = self.available_count?;
        Some(BodyWindow {
            endpoint: UsageEndpoint::ChatgptWhamUsage,
            window_kind: WindowKind::Credits,
            scope: RESET_CREDITS_SCOPE.to_string(),
            label: None,
            used_percent: None,
            used: None,
            limit_value: Some(f64::from(count)),
            unit: Some(RESET_CREDITS_UNIT.to_string()),
            status: WindowStatus::Ok,
            reset_at_ms: None,
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        })
    }
}

/// Read the banked-reset members of a `wham/usage` body (milestone AL27).
/// `Ok` with no count when the body has none; [`UsageBodyError::Drift`] when
/// the body is not a known `wham/usage` body at all, or when
/// `rate_limit_reset_credits` is present in a shape Codex would not read (not
/// an object, `available_count` missing, not a whole number, negative or
/// above [`RESET_CREDITS_COUNT_MAX`]). Such a member drifts alone: the
/// body's windows still read ([`read_usage_reading`]).
pub fn parse_chatgpt_reset_credits(
    body: &[u8],
    now_ms: i64,
) -> Result<ChatgptResetCredits, UsageBodyError> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::ChatgptWhamUsage;
    let drift = |error| UsageBodyError::Drift {
        surface: ENDPOINT.surface(),
        error,
    };
    let body = UsageBody::from_bytes(body, now_ms).ok_or_else(|| {
        drift(VariantError::UnknownVariant {
            matched: Vec::new(),
        })
    })?;
    let (variant, _) = read_variant(ENDPOINT.variants(), &body).map_err(drift)?;
    chatgpt_reset_credits(&body).map_err(|ParseFailure { class, field }| {
        drift(VariantError::Parse {
            variant,
            class,
            field,
        })
    })
}

/// The banked-reset members of a body a ChatGPT variant recognised.
fn chatgpt_reset_credits(body: &UsageBody) -> Field<ChatgptResetCredits> {
    let root = root(body)?;
    let upsell_present = root.value("rate_limit_upsell").is_some();
    let available_count = match root.object("rate_limit_reset_credits")? {
        None => None,
        Some(credits) => {
            let count = credits.required(
                "available_count",
                Expected::Number,
                credits.number("available_count")?,
            )?;
            // An `i64` in Codex: a fraction is not a count.
            if count.fract() != 0.0 {
                return Err(credits.unparseable("available_count", Expected::Number));
            }
            if !(0.0..=f64::from(RESET_CREDITS_COUNT_MAX)).contains(&count) {
                return Err(credits.out_of_range("available_count"));
            }
            Some(count as u32)
        }
    };
    Ok(ChatgptResetCredits {
        available_count,
        upsell_present,
    })
}

// ---------------------------------------------------------------------------
// Gemini Code Assist /v1internal:retrieveUserQuota and /v1internal:loadCodeAssist
// ---------------------------------------------------------------------------

/// The Code Assist quota body's variants.
const GEMINI_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: gemini_v1_recognise,
    parse: gemini_v1_parse,
}];

/// `v1`: an object with a `buckets` member, or the empty object (proto3 JSON
/// omits an empty repeated field; [`parse_gemini_retrieve_user_quota`]).
fn gemini_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .is_some_and(|members| members.contains_key("buckets") || members.is_empty())
}

/// Parse a `POST /v1internal:retrieveUserQuota` body. The body must be an
/// object with a `buckets` array (an empty array is no windows). An empty
/// object is no windows too: the response is proto3 JSON, which omits an
/// empty repeated field (<https://protobuf.dev/programming-guides/json/>),
/// and Gemini CLI reads a missing `buckets` as no quota (`if (quota.buckets)`
/// in `refreshUserQuota`). An object with other members but no `buckets` is
/// drift.
///
/// Each bucket with a `modelId` and a `remainingFraction` (Gemini CLI skips
/// any other) is an `other` window scoped `<modelId>/<tokenType>` (just
/// `<modelId>` without a token type) until the bucket period is confirmed,
/// with `used_percent = (1 - remainingFraction) * 100`. With a
/// `remainingAmount` and a positive fraction, the limit and the used amount
/// are derived as Gemini CLI derives them (`limit = round(remaining /
/// remainingFraction)`), in the bucket's token type as the unit.
pub fn parse_gemini_retrieve_user_quota(body: &[u8]) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::GeminiRetrieveUserQuota, body, 0)
}

fn gemini_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::GeminiRetrieveUserQuota;
    let root = root(body)?;
    let buckets = match root.array("buckets")? {
        Some(buckets) => buckets,
        None if root.members.is_empty() => Elements {
            items: &[],
            path: root.at("buckets").push_array(),
        },
        // `buckets: null` beside other members.
        None => return Err(root.missing("buckets", Expected::Array)),
    };
    let mut windows: Vec<BodyWindow> = Vec::new();
    for bucket in buckets.iter() {
        let bucket = buckets.object(bucket)?;
        let model_id = bucket.string("modelId")?.map(str::trim).filter(|id| !id.is_empty());
        let fraction = bucket.number("remainingFraction")?;
        let token_type = bucket.string("tokenType")?.map(str::trim).filter(|t| !t.is_empty());
        let reset_at_ms = bucket.reset_time("resetTime")?;
        let remaining = bucket
            .string("remainingAmount")?
            .map(|text| {
                text.trim()
                    .parse::<i64>()
                    .map_err(|_| bucket.unparseable("remainingAmount", Expected::String))
            })
            .transpose()?;
        let (Some(model_id), Some(fraction)) = (model_id, fraction) else {
            continue;
        };
        if !(0.0..=1.0).contains(&fraction) {
            return Err(bucket.out_of_range("remainingFraction"));
        }
        if remaining.is_some_and(|amount| amount < 0) {
            return Err(bucket.out_of_range("remainingAmount"));
        }
        let used_percent = (1.0 - fraction) * 100.0;
        let (used, limit_value) = match remaining {
            Some(remaining) if fraction > 0.0 => {
                let limit = (remaining as f64 / fraction).round();
                (Some((limit - remaining as f64).max(0.0)), Some(limit))
            }
            _ => (None, None),
        };
        let scope = match token_type {
            Some(token_type) => format!("{model_id}/{token_type}"),
            None => model_id.to_string(),
        };
        // A repeated bucket would be two observations of one window in one
        // response; the first one stands, as `buckets` lists it.
        if windows.iter().any(|window| window.scope == scope) {
            continue;
        }
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind: WindowKind::Other,
            scope,
            label: Some(model_id.to_string()),
            used_percent: Some(used_percent),
            used,
            limit_value,
            unit: token_type.map(str::to_ascii_lowercase),
            status: status_from_used_percent(Some(used_percent)),
            reset_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        });
    }
    Ok(windows)
}

/// What a `loadCodeAssist` answer says about the account
/// (`LoadCodeAssistResponse` in
/// `third-party/gemini-cli/packages/core/src/code_assist/types.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeAssistSetup {
    /// Whether the account has a current tier, i.e. is onboarded.
    pub onboarded: bool,
    /// `paidTier.id`, else `currentTier.id` (the order of `setupUser`).
    pub tier: Option<String>,
    /// `cloudaicompanionProject`, the project the service assigned.
    pub project: Option<String>,
}

/// The id of the `loadCodeAssist` answer's first known layout, a variant of
/// the `google_code_assist.retrieve_user_quota` surface (the Code Assist
/// collector's first call; module docs, "Variants").
pub const LOAD_CODE_ASSIST_VARIANT: &str = "load_code_assist_v1";

/// The members of `LoadCodeAssistResponse` (Gemini CLI's `types.ts`).
const LOAD_CODE_ASSIST_MEMBERS: &[&str] = &[
    "currentTier",
    "allowedTiers",
    "ineligibleTiers",
    "cloudaicompanionProject",
    "paidTier",
];

/// The `loadCodeAssist` answer's variants.
const LOAD_CODE_ASSIST_VARIANTS: &[Variant<UsageBody, CodeAssistSetup, ParseFailure>] =
    &[Variant {
        id: LOAD_CODE_ASSIST_VARIANT,
        recognise: load_code_assist_v1_recognise,
        parse: load_code_assist_v1_parse,
    }];

/// `load_code_assist_v1`: an object with at least one of the response's
/// members. A body with none of them is not this response: an account that
/// is not onboarded is still offered its tiers (`allowedTiers`) or told why
/// not (`ineligibleTiers`).
fn load_code_assist_v1_recognise(body: &UsageBody) -> bool {
    body.members().is_some_and(|members| {
        LOAD_CODE_ASSIST_MEMBERS.iter().any(|name| members.contains_key(*name))
    })
}

/// Read a `loadCodeAssist` body through its variants. Missing and `null`
/// members are absent (proto3 JSON omits defaults,
/// <https://protobuf.dev/programming-guides/json/>, and the TypeScript type
/// allows `null`); `currentTier`, `paidTier`, a tier's `id` or
/// `cloudaicompanionProject` of a type the response type does not allow is
/// a type mismatch.
pub fn read_load_code_assist(
    body: &[u8],
) -> Result<(&'static str, CodeAssistSetup), UsageBodyError> {
    let drift = |error| UsageBodyError::Drift {
        surface: UsageEndpoint::GeminiRetrieveUserQuota.surface(),
        error,
    };
    let body = UsageBody::from_bytes(body, 0).ok_or_else(|| {
        drift(VariantError::UnknownVariant {
            matched: Vec::new(),
        })
    })?;
    read_variant(LOAD_CODE_ASSIST_VARIANTS, &body).map_err(drift)
}

fn load_code_assist_v1_parse(body: &UsageBody) -> Field<CodeAssistSetup> {
    let root = root(body)?;
    /// `None` when the tier is absent; `Some(id)` (itself optional) when not.
    fn tier(root: &Object<'_>, name: &'static str) -> Field<Option<Option<String>>> {
        match root.object(name)? {
            None => Ok(None),
            Some(tier) => Ok(Some(tier.string("id")?.map(|id| id.trim().to_string()))),
        }
    }
    let current = tier(&root, "currentTier")?;
    let paid = tier(&root, "paidTier")?;
    let project = root
        .string("cloudaicompanionProject")?
        .map(|project| project.trim().to_string());
    let non_empty = |text: Option<String>| text.filter(|text| !text.is_empty());
    Ok(CodeAssistSetup {
        onboarded: current.is_some(),
        tier: non_empty(paid.flatten()).or_else(|| non_empty(current.flatten())),
        project: non_empty(project),
    })
}

// ---------------------------------------------------------------------------
// UTC calendar boundaries (Copilot's monthly reset, OpenRouter's counters)
// ---------------------------------------------------------------------------

const DAY_MS: i64 = 86_400_000;

/// The proleptic Gregorian `(year, month, day)` of a count of days since
/// 1970-01-01 (the `civil_from_days` algorithm of
/// <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>),
/// the inverse of `crate::headers::days_from_civil`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The next 00:00 UTC strictly after `now_ms` that starts a `kind` period:
/// a day, a week starting Monday, or a calendar month. `None` for any other
/// kind.
fn next_utc_boundary_ms(kind: WindowKind, now_ms: i64) -> Option<i64> {
    let today = now_ms.div_euclid(DAY_MS);
    let next_day = match kind {
        WindowKind::Daily => today + 1,
        // 1970-01-01 was a Thursday: `(days + 3) mod 7` is 0 on a Monday.
        WindowKind::Weekly => today + 7 - (today + 3).rem_euclid(7),
        WindowKind::Monthly => {
            let (year, month, _) = civil_from_days(today);
            let (year, month) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            crate::headers::days_from_civil(year, month, 1)
        }
        _ => return None,
    };
    next_day.checked_mul(DAY_MS)
}

/// `YYYY-MM-DD` as 00:00 UTC of that date, Unix milliseconds.
fn utc_midnight_of_date(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = text.get(range)?;
        slice.bytes().all(|b| b.is_ascii_digit()).then(|| slice.parse().ok())?
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if !(1..=12).contains(&month) || day < 1 || day > crate::headers::days_in_month(year, month) {
        return None;
    }
    Some(crate::headers::days_from_civil(year, month, day) * DAY_MS)
}

// ---------------------------------------------------------------------------
// GitHub Copilot /copilot_internal/user
// ---------------------------------------------------------------------------

/// The `quota_snapshots` members read, each a `monthly` window scoped by its
/// name (`CopilotUsageResponse.quota_snapshots` in the community
/// `copilot-api`; module docs). Others are ignored.
pub const COPILOT_QUOTA_FEATURES: &[&str] = &["premium_interactions", "chat", "completions"];

/// The Copilot body's variants.
const COPILOT_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: copilot_v1_recognise,
    parse: copilot_v1_parse,
}];

/// `v1`: an object whose `quota_snapshots` is an object, empty or holding at
/// least one of [`COPILOT_QUOTA_FEATURES`] (member names only).
fn copilot_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .and_then(|members| members.get("quota_snapshots"))
        .and_then(Value::as_object)
        .is_some_and(|snapshots| {
            snapshots.is_empty()
                || COPILOT_QUOTA_FEATURES.iter().any(|feature| snapshots.contains_key(*feature))
        })
}

/// Parse a `GET /copilot_internal/user` body. The body must be an object
/// with a `quota_snapshots` object; a non-empty one must hold at least one
/// of [`COPILOT_QUOTA_FEATURES`].
///
/// Each feature is a `monthly` window scoped by its name, reset at 00:00 UTC
/// of `quota_reset_date` (a `YYYY-MM-DD` date; an RFC 3339 timestamp is read
/// as given). An `unlimited` feature is `ok` with no used share or limit,
/// labelled `unlimited`. Otherwise `used_percent = 100 - percent_remaining`,
/// the limit is `entitlement` and the used amount `entitlement - remaining`
/// (never below 0), in `requests`. A limited feature without
/// `percent_remaining`, a share outside `[0, 150]` %, or a negative
/// entitlement is drift.
pub fn parse_copilot_internal_user(body: &[u8]) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::CopilotInternalUser, body, 0)
}

fn copilot_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::CopilotInternalUser;
    let root = root(body)?;
    let snapshots = root.required(
        "quota_snapshots",
        Expected::Object,
        root.object("quota_snapshots")?,
    )?;
    let reset_at_ms = match root.string("quota_reset_date")?.map(str::trim) {
        None => None,
        Some(text) => Some(
            utc_midnight_of_date(text)
                .or_else(|| crate::headers::parse_rfc3339_ms(text))
                .ok_or_else(|| root.unparseable("quota_reset_date", Expected::String))?,
        ),
    };
    let mut windows = Vec::new();
    for feature in COPILOT_QUOTA_FEATURES {
        let Some(snapshot) = snapshots.object(feature)? else {
            continue;
        };
        let entitlement = snapshot.number("entitlement")?;
        let remaining = snapshot.number("remaining")?;
        if entitlement.is_some_and(|entitlement| entitlement < 0.0) {
            return Err(snapshot.out_of_range("entitlement"));
        }
        let window = if snapshot.bool("unlimited")?.unwrap_or(false) {
            BodyWindow {
                endpoint: ENDPOINT,
                window_kind: WindowKind::Monthly,
                scope: (*feature).to_string(),
                label: Some("unlimited".to_string()),
                used_percent: None,
                used: None,
                limit_value: None,
                unit: Some("requests".to_string()),
                status: WindowStatus::Ok,
                reset_at_ms,
                reset_basis: ResetBasis::Absolute,
                window_seconds: None,
            }
        } else {
            let percent_remaining = snapshot.required(
                "percent_remaining",
                Expected::Number,
                snapshot.number("percent_remaining")?,
            )?;
            let used_percent = 100.0 - percent_remaining;
            if !(0.0..=BODY_USED_PERCENT_MAX).contains(&used_percent) {
                return Err(snapshot.out_of_range("percent_remaining"));
            }
            let used = match (entitlement, remaining) {
                (Some(entitlement), Some(remaining)) => Some((entitlement - remaining).max(0.0)),
                _ => None,
            };
            BodyWindow {
                endpoint: ENDPOINT,
                window_kind: WindowKind::Monthly,
                scope: (*feature).to_string(),
                label: Some((*feature).to_string()),
                used_percent: Some(used_percent),
                used,
                limit_value: entitlement,
                unit: Some("requests".to_string()),
                status: status_from_used_percent(Some(used_percent)),
                reset_at_ms,
                reset_basis: ResetBasis::Absolute,
                window_seconds: None,
            }
        };
        windows.push(window);
    }
    Ok(windows)
}

/// The plan a `GET /copilot_internal/user` body names (`copilot_plan`:
/// `individual`, `business`, …), trimmed; `None` when the body is not JSON or
/// names none. The caller decides whether it is a plausible plan name
/// (`crate::api_collectors::plan_tier_name`).
pub fn parse_copilot_plan(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let plan = value.get("copilot_plan")?.as_str()?.trim();
    (!plan.is_empty()).then(|| plan.to_string())
}

// ---------------------------------------------------------------------------
// OpenRouter /api/v1/key
// ---------------------------------------------------------------------------

/// The usage counters of `data`, each a window of its UTC period (module
/// docs).
const OPENROUTER_USAGE_WINDOWS: &[(&str, WindowKind)] = &[
    ("usage_daily", WindowKind::Daily),
    ("usage_weekly", WindowKind::Weekly),
    ("usage_monthly", WindowKind::Monthly),
];

/// A non-negative number at `key`; a negative one is out of range.
fn non_negative(object: &Object<'_>, key: &'static str) -> Field<Option<f64>> {
    let value = object.number(key)?;
    if value.is_some_and(|number| number < 0.0) {
        return Err(object.out_of_range(key));
    }
    Ok(value)
}

/// The OpenRouter body's variants.
const OPENROUTER_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: openrouter_v1_recognise,
    parse: openrouter_v1_parse,
}];

/// `v1`: an object whose `data` object has a `limit` or a `usage` member
/// (Cline's older subset is this variant too: it has both).
fn openrouter_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .and_then(|members| members.get("data"))
        .and_then(Value::as_object)
        .is_some_and(|data| data.contains_key("limit") || data.contains_key("usage"))
}

/// Parse a `GET /api/v1/key` body observed at `now_ms`. The body must be an
/// object whose `data` object has a `limit` or a `usage` member.
///
/// * **`credits`**: the key's credit limit. A `null` `limit` is an unlimited
///   key (label `unlimited`, no balance). Otherwise, when `limit_remaining`
///   is given, the balance is `limit_remaining`, the used amount `limit -
///   limit_remaining` and the share their ratio; a key whose limit resets
///   (`limit_reset` `daily`, `weekly` or `monthly`) resets at the next UTC
///   boundary of that period and is labelled `limit_<period>`, any other
///   `limit_reset` is labelled `limit` with no reset. Unlike a prepaid
///   balance, an exhausted key limit refuses requests, so the status follows
///   the share. Without `limit_remaining` (the older shape Cline reads) no
///   balance is guessed and no credits window is recorded.
/// * **`daily`, `weekly`, `monthly`**: `usage_daily`, `usage_weekly`,
///   `usage_monthly`, the credits spent in the current UTC day, week
///   (starting Monday) and month, resetting at the next boundary. A spend
///   counter has no limit and refuses nothing by itself: `ok`, no share.
/// * **`daily/free_requests`**: `free_model_daily_requests.{used, limit,
///   remaining}` in `requests`, resetting at the next 00:00 UTC.
///
/// A negative amount, a share above 150 % or a member of the wrong type is
/// drift.
pub fn parse_openrouter_key(body: &[u8], now_ms: i64) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::OpenRouterKey, body, now_ms)
}

fn openrouter_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::OpenRouterKey;
    let now_ms = body.now_ms;
    let root = root(body)?;
    let data = root.required("data", Expected::Object, root.object("data")?)?;
    // The all-time spend is an anchor of the shape; it makes no window (the
    // periodic counters below do), but a value of another type is drift.
    non_negative(&data, "usage")?;
    // The used share of `limit`; one above the bound blames the member
    // `blame` of `object` the used amount came from.
    let share =
        |object: &Object<'_>, blame: &'static str, used: f64, limit: f64| -> Field<Option<f64>> {
            if limit <= 0.0 {
                return Ok(None);
            }
            let percent = used / limit * 100.0;
            if percent > BODY_USED_PERCENT_MAX {
                return Err(object.out_of_range(blame));
            }
            Ok(Some(percent))
        };
    let mut windows = Vec::new();

    let limit = non_negative(&data, "limit")?;
    let limit_remaining = non_negative(&data, "limit_remaining")?;
    let reset_period = match data.string("limit_reset")?.map(str::trim) {
        Some("daily") => Some(("limit_daily", WindowKind::Daily)),
        Some("weekly") => Some(("limit_weekly", WindowKind::Weekly)),
        Some("monthly") => Some(("limit_monthly", WindowKind::Monthly)),
        _ => None,
    };
    let credits = match (data.has("limit"), limit, limit_remaining) {
        (true, None, _) => Some((None, None, None, Some("unlimited"), None)),
        (_, Some(limit), Some(remaining)) => {
            let used = (limit - remaining).max(0.0);
            let (label, reset_at_ms) = match reset_period {
                Some((label, kind)) => (label, next_utc_boundary_ms(kind, now_ms)),
                None => ("limit", None),
            };
            Some((
                Some(remaining),
                Some(used),
                share(&data, "limit_remaining", used, limit)?,
                Some(label),
                reset_at_ms,
            ))
        }
        _ => None,
    };
    if let Some((limit_value, used, used_percent, label, reset_at_ms)) = credits {
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind: WindowKind::Credits,
            scope: String::new(),
            label: label.map(str::to_string),
            used_percent,
            used,
            limit_value,
            unit: Some("credits".to_string()),
            status: if used_percent.is_some() {
                status_from_used_percent(used_percent)
            } else {
                WindowStatus::Ok
            },
            reset_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        });
    }

    for (key, kind) in OPENROUTER_USAGE_WINDOWS {
        let Some(spent) = non_negative(&data, key)? else {
            continue;
        };
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind: *kind,
            scope: String::new(),
            label: Some((*key).to_string()),
            used_percent: None,
            used: Some(spent),
            limit_value: None,
            unit: Some("credits".to_string()),
            status: WindowStatus::Ok,
            reset_at_ms: next_utc_boundary_ms(*kind, now_ms),
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        });
    }

    if let Some(free) = data.object("free_model_daily_requests")? {
        let limit = non_negative(&free, "limit")?;
        let used = non_negative(&free, "used")?;
        let remaining = non_negative(&free, "remaining")?;
        let limit = free.required("limit", Expected::Number, limit)?;
        let (used, blame) = match (used, remaining) {
            (Some(used), _) => (used, "used"),
            (None, Some(remaining)) => ((limit - remaining).max(0.0), "remaining"),
            (None, None) => return Err(free.missing("used", Expected::Number)),
        };
        let used_percent = share(&free, blame, used, limit)?;
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind: WindowKind::Daily,
            scope: "free_requests".to_string(),
            label: Some("free_model_daily_requests".to_string()),
            used_percent,
            used: Some(used),
            limit_value: Some(limit),
            unit: Some("requests".to_string()),
            status: status_from_used_percent(used_percent),
            reset_at_ms: next_utc_boundary_ms(WindowKind::Daily, now_ms),
            reset_basis: ResetBasis::Absolute,
            window_seconds: Some(86_400),
        });
    }
    Ok(windows)
}

// ---------------------------------------------------------------------------
// Prepaid balances (DeepSeek /user/balance, Kimi /v1/users/me/balance)
// ---------------------------------------------------------------------------

/// A prepaid balance as a `credits` window: `limit_value` is the balance in
/// `currency` (lowercase), labelled `label`. Unlike a Codex credits balance
/// (which the plan windows back), a prepaid API balance is the account's
/// only limit: once it is exhausted the provider refuses inference, so an
/// `exhausted` balance is `limited` and any other is `ok`. A balance has no
/// share, period or reset.
fn balance_window(
    endpoint: UsageEndpoint,
    scope: String,
    label: &'static str,
    balance: f64,
    currency: &str,
    exhausted: bool,
) -> BodyWindow {
    BodyWindow {
        endpoint,
        window_kind: WindowKind::Credits,
        scope,
        label: Some(label.to_string()),
        used_percent: None,
        used: None,
        limit_value: Some(balance),
        unit: Some(currency.to_string()),
        status: if exhausted {
            WindowStatus::Limited
        } else {
            WindowStatus::Ok
        },
        reset_at_ms: None,
        reset_basis: ResetBasis::Absolute,
        window_seconds: None,
    }
}

/// The currencies DeepSeek documents for `balance_infos[].currency`.
pub const DEEPSEEK_CURRENCIES: &[&str] = &["CNY", "USD"];

/// The DeepSeek body's variants.
const DEEPSEEK_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: deepseek_v1_recognise,
    parse: deepseek_v1_parse,
}];

/// `v1`: an object whose `balance_infos` is an array.
fn deepseek_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .and_then(|members| members.get("balance_infos"))
        .is_some_and(Value::is_array)
}

/// Parse a `GET /user/balance` body. The body must be an object with a
/// `balance_infos` array.
///
/// Each entry is a `credits` window scoped by its currency (`cny` or `usd`,
/// so an account holding both keeps both), labelled `total_balance`, with
/// `total_balance` (the granted plus the topped-up balance) as the balance
/// in that currency. The account is `limited` when `is_available` is
/// `false` (the documented "balance sufficient for API calls" flag) or the
/// balance is not above zero; `ok` otherwise. A missing or non-decimal
/// `total_balance`, a negative amount, a currency DeepSeek does not document
/// ([`DEEPSEEK_CURRENCIES`]) or two entries of one currency is drift.
pub fn parse_deepseek_balance(body: &[u8]) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::DeepSeekBalance, body, 0)
}

/// A decimal amount at `key`: a string holding a finite decimal number (the
/// form DeepSeek documents) or a JSON number; never negative.
fn decimal_amount(object: &Object<'_>, key: &'static str) -> Field<Option<f64>> {
    let amount = match object.value(key) {
        None => return Ok(None),
        Some(Value::String(text)) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|amount| amount.is_finite())
            .ok_or_else(|| object.unparseable(key, Expected::String))?,
        Some(Value::Number(_)) => object.number(key)?.unwrap_or_default(),
        Some(_) => return Err(object.mismatch(key, Expected::String)),
    };
    if amount < 0.0 {
        return Err(object.out_of_range(key));
    }
    Ok(Some(amount))
}

fn deepseek_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::DeepSeekBalance;
    let root = root(body)?;
    let available = root.bool("is_available")?;
    let infos = root.required(
        "balance_infos",
        Expected::Array,
        root.array("balance_infos")?,
    )?;
    let mut windows: Vec<BodyWindow> = Vec::new();
    for item in infos.iter() {
        let info = infos.object(item)?;
        let currency = info.required("currency", Expected::Enum, info.string("currency")?)?;
        let currency = currency.trim();
        if !DEEPSEEK_CURRENCIES.contains(&currency) {
            return Err(failure(
                FieldClass::TypeMismatch,
                info.at("currency"),
                Expected::Enum,
                Observed::UnknownValue,
            ));
        }
        let total = info.required(
            "total_balance",
            Expected::String,
            decimal_amount(&info, "total_balance")?,
        )?;
        // Read for their type only: the total is the balance that counts.
        decimal_amount(&info, "granted_balance")?;
        decimal_amount(&info, "topped_up_balance")?;
        let scope = currency.to_ascii_lowercase();
        if windows.iter().any(|window| window.scope == scope) {
            // Two balances of one currency: not a shape DeepSeek documents,
            // and which one counts is unknown.
            return Err(info.out_of_range("currency"));
        }
        let exhausted = available == Some(false) || total <= 0.0;
        windows.push(balance_window(
            ENDPOINT,
            scope.clone(),
            "total_balance",
            total,
            &scope,
            exhausted,
        ));
    }
    Ok(windows)
}

/// The unit of a Kimi platform balance (`api.moonshot.ai`): the
/// documentation states every balance in USD.
pub const MOONSHOT_BALANCE_UNIT: &str = "usd";

/// The Kimi body's variants.
const MOONSHOT_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: moonshot_v1_recognise,
    parse: moonshot_v1_parse,
}];

/// `v1`: an object whose `data` object has an `available_balance` member.
fn moonshot_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .and_then(|members| members.get("data"))
        .and_then(Value::as_object)
        .is_some_and(|data| data.contains_key("available_balance"))
}

/// Parse a `GET /v1/users/me/balance` body. The body must be an object whose
/// `data` object has `available_balance`.
///
/// One account-wide `credits` window labelled `available_balance` (cash plus
/// vouchers) in [`MOONSHOT_BALANCE_UNIT`]: `limited` at or below 0, where
/// the platform refuses inference, `ok` above. A `code` other than 0 or a
/// `status` of `false` (an error envelope answered with HTTP 200), a
/// missing or non-numeric `available_balance`, a negative `voucher_balance`
/// (documented as never negative) or a non-numeric `cash_balance` (which
/// may be negative: money owed) is drift.
pub fn parse_moonshot_balance(body: &[u8]) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::MoonshotBalance, body, 0)
}

fn moonshot_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::MoonshotBalance;
    let root = root(body)?;
    if root.number("code")?.is_some_and(|code| code != 0.0) {
        return Err(root.out_of_range("code"));
    }
    if root.bool("status")? == Some(false) {
        return Err(failure(
            FieldClass::OutOfRange,
            root.at("status"),
            Expected::Bool,
            Observed::OutOfRange,
        ));
    }
    let data = root.required("data", Expected::Object, root.object("data")?)?;
    let available = data.required(
        "available_balance",
        Expected::Number,
        data.number("available_balance")?,
    )?;
    non_negative(&data, "voucher_balance")?;
    data.number("cash_balance")?;
    Ok(vec![balance_window(
        ENDPOINT,
        String::new(),
        "available_balance",
        available,
        MOONSHOT_BALANCE_UNIT,
        available <= 0.0,
    )])
}

// ---------------------------------------------------------------------------
// Z.ai /api/monitor/usage/quota/limit
// ---------------------------------------------------------------------------

/// The limit types the Z.ai parser reads: the Coding Plan's prompt or token
/// quota (`TOKENS_LIMIT`), its points-based successor (`CREDIT_LIMIT`), and
/// the MCP tool-call quota (`TIME_LIMIT`). Any other type is skipped, as
/// CodexBar skips it (module docs).
pub const ZAI_LIMIT_TYPES: &[&str] = &["TOKENS_LIMIT", "CREDIT_LIMIT", "TIME_LIMIT"];

/// The `code`s of a successful Z.ai answer: CodexBar requires 200, a
/// write-up of the same endpoint shows 0 (module docs).
const ZAI_SUCCESS_CODES: &[f64] = &[0.0, 200.0];

/// Minutes per Z.ai `unit` code (CodexBar's `multipliers`: 1 day, 3 hour,
/// 5 minute, 6 week).
fn zai_unit_minutes(unit: i64) -> Option<i64> {
    match unit {
        1 => Some(1_440),
        3 => Some(60),
        5 => Some(1),
        6 => Some(10_080),
        _ => None,
    }
}

/// The clock skew a Z.ai reset may show beyond its window's length: one
/// minute. A window's `nextResetTime` lies at most one window length after
/// the observing clock; a later one cannot be this window's (CodexBar drops
/// such a five-hour reset rather than guess a time-zone correction). Here it
/// is drift, so the mismatch is reported (milestone AL22) instead of being
/// stored without its reset or, for a spent window, held far too long.
const ZAI_RESET_SLACK_MS: i64 = 60 * 1_000;

/// The Z.ai body's variants.
const ZAI_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: zai_v1_recognise,
    parse: zai_v1_parse,
}];

/// `v1`: an object whose `data` object has a `limits` array.
fn zai_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .and_then(|members| members.get("data"))
        .and_then(Value::as_object)
        .and_then(|data| data.get("limits"))
        .is_some_and(Value::is_array)
}

/// An integer at `key` (a JSON number with no fraction).
fn integer(object: &Object<'_>, key: &'static str) -> Field<Option<i64>> {
    match object.number(key)? {
        None => Ok(None),
        Some(number) if number.fract() == 0.0 && number.abs() < 9.0e15 => Ok(Some(number as i64)),
        Some(_) => Err(object.unparseable(key, Expected::Number)),
    }
}

/// Parse a `GET /api/monitor/usage/quota/limit` body observed at `now_ms`.
/// The body must be an object whose `data` object has a `limits` array; a
/// `success` of `false` or a `code` other than 0 or 200 is an error envelope
/// and drift.
///
/// Each `limits[]` entry of a type in [`ZAI_LIMIT_TYPES`] needs `type`,
/// integer `unit` and `number` (the window is `number` × `unit`,
/// [`zai_unit_minutes`]) and a `percentage`:
///
/// * a `TOKENS_LIMIT` or `CREDIT_LIMIT` of five hours is `rolling_5h`, of one
///   week (or seven days) `weekly`, of one day `daily`, each account-wide;
///   any other length is `other`, scoped `<minutes>m`;
/// * a `TIME_LIMIT` (the MCP tool-call quota, whose period CodexBar reads
///   from an ad-hoc marker) is `other`, scoped `mcp`, in `requests`, with no length.
///
/// The used share is `currentValue` (or `usage - remaining`) of `usage` when
/// `usage` is positive, else `percentage`; the status follows it. The reset
/// is `nextResetTime` (epoch milliseconds). Two entries giving one window,
/// an unknown `unit`, a non-positive `number`, a share outside `[0, 150]` %,
/// a negative count or a reset more than one window length (and a minute)
/// after the observing clock is drift, and so is a body with no
/// `TOKENS_LIMIT` or `CREDIT_LIMIT` window (only unknown types, the MCP
/// quota alone, or no entry at all).
pub fn parse_zai_quota_limit(body: &[u8], now_ms: i64) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::ZaiQuotaLimit, body, now_ms)
}

fn zai_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::ZaiQuotaLimit;
    let now_ms = body.now_ms;
    let root = root(body)?;
    if root.bool("success")? == Some(false) {
        return Err(failure(
            FieldClass::OutOfRange,
            root.at("success"),
            Expected::Bool,
            Observed::OutOfRange,
        ));
    }
    if root.number("code")?.is_some_and(|code| !ZAI_SUCCESS_CODES.contains(&code)) {
        return Err(root.out_of_range("code"));
    }
    let data = root.required("data", Expected::Object, root.object("data")?)?;
    let limits = data.required("limits", Expected::Array, data.array("limits")?)?;
    let mut windows: Vec<BodyWindow> = Vec::new();
    for item in limits.iter() {
        let limit = limits.object(item)?;
        let kind_name = limit.required("type", Expected::String, limit.string("type")?)?;
        if !ZAI_LIMIT_TYPES.contains(&kind_name) {
            continue;
        }
        let unit = limit.required("unit", Expected::Number, integer(&limit, "unit")?)?;
        let number = limit.required("number", Expected::Number, integer(&limit, "number")?)?;
        let unit_minutes = zai_unit_minutes(unit).ok_or_else(|| limit.out_of_range("unit"))?;
        if number <= 0 {
            return Err(limit.out_of_range("number"));
        }
        let minutes =
            number.checked_mul(unit_minutes).ok_or_else(|| limit.out_of_range("number"))?;
        let percentage = limit.required(
            "percentage",
            Expected::Number,
            limit.used_percent("percentage")?,
        )?;
        let total = non_negative(&limit, "usage")?;
        let current = non_negative(&limit, "currentValue")?;
        let remaining = non_negative(&limit, "remaining")?;
        let reset = limit.reset_time("nextResetTime")?;
        // `usageDetails` (per-model MCP use) is read for its type only.
        limit.array("usageDetails")?;

        let used = match (total, current, remaining) {
            (Some(total), Some(current), _) if total > 0.0 => Some(current),
            (Some(total), None, Some(remaining)) if total > 0.0 => {
                Some((total - remaining).max(0.0))
            }
            _ => None,
        };
        let used_percent = match (used, total) {
            (Some(used), Some(total)) => {
                let share = used / total * 100.0;
                if share > BODY_USED_PERCENT_MAX {
                    return Err(limit.out_of_range("currentValue"));
                }
                share
            }
            _ => percentage,
        };

        let (window_kind, scope, unit_name) = if kind_name == "TIME_LIMIT" {
            (WindowKind::Other, "mcp".to_string(), "requests")
        } else {
            let unit_name = if kind_name == "CREDIT_LIMIT" {
                "credits"
            } else {
                "tokens"
            };
            match minutes {
                300 => (WindowKind::Rolling5h, String::new(), unit_name),
                10_080 => (WindowKind::Weekly, String::new(), unit_name),
                1_440 => (WindowKind::Daily, String::new(), unit_name),
                other => (WindowKind::Other, format!("{other}m"), unit_name),
            }
        };
        if windows
            .iter()
            .any(|window| window.window_kind == window_kind && window.scope == scope)
        {
            // Two entries for one window: which one counts is unknown.
            return Err(limit.out_of_range("unit"));
        }
        let is_mcp = kind_name == "TIME_LIMIT";
        // A reset further ahead than one window length (and the skew) is not
        // this window's: drift. The MCP quota states no length and is not
        // bounded.
        let length_ms = (!is_mcp).then(|| minutes.saturating_mul(60_000));
        if let (Some(reset), Some(length_ms)) = (reset, length_ms) {
            if reset > now_ms.saturating_add(length_ms).saturating_add(ZAI_RESET_SLACK_MS) {
                return Err(limit.out_of_range("nextResetTime"));
            }
        }
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind,
            scope,
            label: Some(kind_name.to_ascii_lowercase()),
            used_percent: Some(used_percent),
            used,
            limit_value: total.filter(|total| *total > 0.0),
            unit: Some(unit_name.to_string()),
            status: status_from_used_percent(Some(used_percent)),
            reset_at_ms: reset,
            reset_basis: ResetBasis::Absolute,
            // The MCP quota's `unit` and `number` are a marker, not its period
            // (CodexBar reads `unit` 5, `number` 1 as monthly), so it states none.
            window_seconds: (!is_mcp).then(|| minutes.checked_mul(60)).flatten(),
        });
    }
    // The endpoint exists to read the plan's windows. An answer naming none
    // (no entries, only types the parser does not know, or the MCP quota
    // alone) is not the layout the parser was built from, so it is drift:
    // a renamed limit type is reported rather than recorded as an account
    // with no windows.
    if !windows.iter().any(|window| window.scope != "mcp") {
        return Err(failure(
            FieldClass::MissingField,
            limits.path.clone(),
            Expected::Object,
            Observed::Missing,
        ));
    }
    Ok(windows)
}

// ---------------------------------------------------------------------------
// MiniMax /v1/api/openplatform/coding_plan/remains (milestone AL29)
// ---------------------------------------------------------------------------

/// The unit of a MiniMax Token Plan window: model requests (the community
/// scripts and the console both count requests, "次数").
pub const MINIMAX_REMAINS_UNIT: &str = "requests";

/// The longest model name the parser keeps as a window scope. A longer one
/// is not a model id and is drift.
const MINIMAX_MODEL_SCOPE_MAX: usize = 48;

/// The MiniMax body's variants.
const MINIMAX_VARIANTS: &[BodyVariant] = &[Variant {
    id: BODY_VARIANT_V1,
    recognise: minimax_v1_recognise,
    parse: minimax_v1_parse,
}];

/// `v1`: an object with a top-level `model_remains` array.
fn minimax_v1_recognise(body: &UsageBody) -> bool {
    body.members()
        .and_then(|members| members.get("model_remains"))
        .is_some_and(Value::is_array)
}

/// A model name as a window scope: lowercased, ASCII letters, digits, `.`,
/// `_` and `-` only, at most [`MINIMAX_MODEL_SCOPE_MAX`] bytes. `None` for
/// anything else, which the caller reports as drift rather than storing
/// arbitrary body text.
fn minimax_model_scope(name: &str) -> Option<String> {
    let name = name.trim().to_ascii_lowercase();
    let valid = !name.is_empty()
        && name.len() <= MINIMAX_MODEL_SCOPE_MAX
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    valid.then_some(name)
}

/// Parse a `GET /v1/api/openplatform/coding_plan/remains` body. The body must
/// be an object with a `model_remains` array; a `base_resp.status_code`
/// other than 0 is an error envelope answered with HTTP 200, and drift.
///
/// Each entry with a positive `current_interval_total_count` is one window,
/// scoped by its `model_name` ([`minimax_model_scope`]): its length is
/// `end_time - start_time` (a five-hour interval is `rolling_5h`, a day
/// `daily`, any other length `other`), its reset is `end_time`, its limit
/// the total, in [`MINIMAX_REMAINS_UNIT`]. Its used share and status are
/// **unknown**: whether `current_interval_usage_count` counts used or
/// remaining requests is unconfirmed (module docs), so neither reading is
/// stored. The count is still checked: a negative one, or one above the
/// total (impossible under either reading), is drift. So is an interval
/// that ends before it starts, two entries for one model, an unusable model
/// name, and a body with no window at all.
pub fn parse_minimax_remains(body: &[u8], now_ms: i64) -> Result<Vec<BodyWindow>, UsageBodyError> {
    parse_usage_body(UsageEndpoint::MinimaxRemains, body, now_ms)
}

fn minimax_v1_parse(body: &UsageBody) -> Field<Vec<BodyWindow>> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::MinimaxRemains;
    let root = root(body)?;
    if let Some(base) = root.object("base_resp")? {
        if base.number("status_code")?.is_some_and(|code| code != 0.0) {
            return Err(base.out_of_range("status_code"));
        }
    }
    let models = root.required(
        "model_remains",
        Expected::Array,
        root.array("model_remains")?,
    )?;
    let mut windows: Vec<BodyWindow> = Vec::new();
    for item in models.iter() {
        let model = models.object(item)?;
        let total = model.required(
            "current_interval_total_count",
            Expected::Number,
            non_negative(&model, "current_interval_total_count")?,
        )?;
        if total <= 0.0 {
            // A model this plan does not meter.
            continue;
        }
        let count = model.required(
            "current_interval_usage_count",
            Expected::Number,
            non_negative(&model, "current_interval_usage_count")?,
        )?;
        if count > total {
            return Err(model.out_of_range("current_interval_usage_count"));
        }
        let name = model.required("model_name", Expected::String, model.string("model_name")?)?;
        let scope = minimax_model_scope(name).ok_or_else(|| model.out_of_range("model_name"))?;
        let start = model.required(
            "start_time",
            Expected::Number,
            model.reset_time("start_time")?,
        )?;
        let end = model.required("end_time", Expected::Number, model.reset_time("end_time")?)?;
        // `remains_time` (time left in the interval) is read for its type only.
        model.number("remains_time")?;
        if end <= start {
            return Err(model.out_of_range("end_time"));
        }
        let seconds = (end - start) / 1_000;
        let window_kind = match seconds {
            FIVE_HOURS_SECONDS => WindowKind::Rolling5h,
            86_400 => WindowKind::Daily,
            _ => WindowKind::Other,
        };
        if windows.iter().any(|window| window.scope == scope) {
            // Two entries for one model: which one counts is unknown.
            return Err(model.out_of_range("model_name"));
        }
        windows.push(BodyWindow {
            endpoint: ENDPOINT,
            window_kind,
            scope,
            label: Some("model_requests".to_string()),
            used_percent: None,
            used: None,
            limit_value: Some(total),
            unit: Some(MINIMAX_REMAINS_UNIT.to_string()),
            status: WindowStatus::Unknown,
            reset_at_ms: Some(end),
            reset_basis: ResetBasis::Absolute,
            window_seconds: Some(seconds),
        });
    }
    if windows.is_empty() {
        return Err(failure(
            FieldClass::MissingField,
            models.path.clone(),
            Expected::Object,
            Observed::Missing,
        ));
    }
    Ok(windows)
}

/// The members a Z.ai body may name its plan in, in CodexBar's order.
const ZAI_PLAN_MEMBERS: &[&str] = &["planName", "plan", "plan_type", "packageName", "level"];

/// The plan a `GET /api/monitor/usage/quota/limit` body names (the first of
/// `data.planName`, `plan`, `plan_type`, `packageName`, `level` that is a
/// non-empty string), trimmed and lowercased; `None` when the body is not
/// JSON or names none. The caller decides whether it is a plausible plan
/// name (`crate::api_collectors::plan_tier_name`).
pub fn parse_zai_plan(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let data = value.get("data")?;
    ZAI_PLAN_MEMBERS.iter().find_map(|member| {
        let plan = data.get(*member)?.as_str()?.trim();
        (!plan.is_empty()).then(|| plan.to_ascii_lowercase())
    })
}

#[cfg(test)]
mod tests {
    //! Fixture bodies are invented values in the real shapes cited in the
    //! module documentation. They are pure-function inputs, so no provider,
    //! network or mock is involved.

    use super::*;
    use crate::headers::{parse_limit_headers, parse_rfc3339_ms};
    use serde_json::json;

    const NOW_MS: i64 = 1_760_000_000_000;

    fn bytes(value: Value) -> Vec<u8> {
        serde_json::to_vec(&value).expect("serialize a fixture body")
    }

    fn window<'a>(windows: &'a [BodyWindow], kind: WindowKind, scope: &str) -> &'a BodyWindow {
        windows
            .iter()
            .find(|window| window.window_kind == kind && window.scope == scope)
            .unwrap_or_else(|| panic!("no {kind}/{scope:?} window in {windows:#?}"))
    }

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("a value");
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn rfc3339(value: &str) -> Option<i64> {
        Some(parse_rfc3339_ms(value).expect("a valid fixture timestamp"))
    }

    /// An invented `/api/oauth/usage` body in the layout Claude Code 2.1.300
    /// validates.
    fn anthropic_body() -> Value {
        json!({
            "five_hour": {"utilization": 42.0, "resets_at": "2025-10-09T12:00:00.000000+00:00"},
            "seven_day": {"utilization": 81.5, "resets_at": "2025-10-14T08:00:00Z"},
            "seven_day_oauth_apps": null,
            "seven_day_opus": {"utilization": 12.0, "resets_at": "2025-10-14T08:00:00Z"},
            "seven_day_sonnet": {"utilization": 100.0, "resets_at": "2025-10-14T08:00:00Z"},
            "seven_day_overage_included": {"utilization": 3.0, "resets_at": null},
            "cinder_cove": null,
            "extra_usage": {
                "is_enabled": true,
                "monthly_limit": 5000,
                "used_credits": 1250,
                "utilization": 25.0,
                "currency": "USD",
                "disabled_reason": null
            },
            "limits": [
                {"kind": "weekly_scoped", "group": "weekly", "percent": 7.0,
                 "resets_at": "2025-10-14T08:00:00Z", "severity": "normal", "is_active": false,
                 "scope": {"model": {"display_name": "Fable"}}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 99.0,
                 "resets_at": "2025-10-14T08:00:00Z", "severity": "normal", "is_active": false,
                 "scope": {"model": {"display_name": "Opus"}}},
                {"kind": "session", "group": "session", "percent": 42.0,
                 "resets_at": null, "severity": "normal", "is_active": true, "scope": null}
            ],
            "invented_identifier": "fixture-org-0001"
        })
    }

    /// An invented `/backend-api/wham/usage` body (`RateLimitStatusPayload`).
    fn chatgpt_body() -> Value {
        json!({
            "plan_type": "pro",
            "user_id": "user-fixture-0001",
            "account_id": "account-fixture-0001",
            "email": "work-a@example.com",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": {"used_percent": 37, "limit_window_seconds": 18000,
                                   "reset_after_seconds": 1200, "reset_at": 1_760_001_200},
                "secondary_window": {"used_percent": 64, "limit_window_seconds": 604800,
                                     "reset_after_seconds": 86400, "reset_at": 1_760_086_400}
            },
            "credits": {"has_credits": true, "unlimited": false, "balance": "37.5",
                        "approx_local_messages": [10, 20], "approx_cloud_messages": [5, 8]},
            "spend_control": null,
            "additional_rate_limits": [{
                "limit_name": "Codex Other",
                "metered_feature": "codex_other",
                "rate_limit": {
                    "allowed": true,
                    "limit_reached": false,
                    "primary_window": {"used_percent": 90, "limit_window_seconds": 18000,
                                       "reset_after_seconds": 600, "reset_at": 0},
                    "secondary_window": {"used_percent": 5, "limit_window_seconds": 86400,
                                         "reset_after_seconds": 0, "reset_at": 1_760_050_000}
                }
            }],
            "rate_limit_reached_type": null
        })
    }

    /// An invented `retrieveUserQuota` body (`RetrieveUserQuotaResponse`).
    fn gemini_body() -> Value {
        json!({
            "buckets": [
                {"modelId": "gemini-2.5-pro", "tokenType": "REQUESTS",
                 "remainingFraction": 0.75, "remainingAmount": "750",
                 "resetTime": "2025-10-22T16:01:15Z"},
                {"modelId": "gemini-2.5-flash", "tokenType": "REQUESTS",
                 "remainingFraction": 0.1, "resetTime": "2025-10-22T16:01:15Z"},
                {"modelId": "gemini-2.5-flash-lite", "remainingFraction": 1},
                {"tokenType": "REQUESTS", "remainingFraction": 0.5}
            ]
        })
    }

    #[test]
    fn test_body_parsers_map_usage_payloads_to_windows() {
        // Anthropic: rolling_5h, weekly, weekly/opus, weekly/sonnet, other
        // seven_day_* scopes, a limits[] model, and credits.
        let anthropic = UsageEndpoint::AnthropicOauthUsage
            .parse(&bytes(anthropic_body()), NOW_MS)
            .expect("the Anthropic fixture parses");
        let five_hour = window(&anthropic, WindowKind::Rolling5h, "");
        assert_close(five_hour.used_percent, 42.0);
        assert_eq!(five_hour.status, WindowStatus::Ok);
        assert_eq!(five_hour.reset_at_ms, rfc3339("2025-10-09T12:00:00Z"));
        assert_eq!(five_hour.window_seconds, Some(FIVE_HOURS_SECONDS));
        assert_eq!(five_hour.label.as_deref(), Some("five_hour"));
        let weekly = window(&anthropic, WindowKind::Weekly, "");
        assert_close(weekly.used_percent, 81.5);
        assert_eq!(weekly.status, WindowStatus::Warning);
        let opus = window(&anthropic, WindowKind::Weekly, "opus");
        // `seven_day_opus` wins over the `limits[]` Opus entry.
        assert_close(opus.used_percent, 12.0);
        let sonnet = window(&anthropic, WindowKind::Weekly, "sonnet");
        assert_close(sonnet.used_percent, 100.0);
        assert_eq!(sonnet.status, WindowStatus::Limited);
        let overage_included = window(&anthropic, WindowKind::Weekly, "overage_included");
        assert_close(overage_included.used_percent, 3.0);
        assert_eq!(overage_included.reset_at_ms, None);
        let fable = window(&anthropic, WindowKind::Weekly, "fable");
        assert_close(fable.used_percent, 7.0);
        assert_eq!(fable.label.as_deref(), Some("seven_day_fable"));
        let credits = window(&anthropic, WindowKind::Credits, "");
        assert_close(credits.limit_value, 37.5);
        assert_close(credits.used, 12.5);
        assert_eq!(credits.unit.as_deref(), Some("usd"));
        assert_eq!(credits.status, WindowStatus::Ok);
        // Milestone AL48: the body shows a 5-hour limit (its `five_hour`
        // window and its `limits[]` `session` entry), so it carries the
        // usage-API 5-hour-limit marker, `present`.
        let marker = window(
            &anthropic,
            WindowKind::Other,
            crate::FIVE_HOUR_LIMIT_API_SCOPE,
        );
        assert_eq!(marker.label.as_deref(), Some("present"));
        assert_eq!(marker.used_percent, None);
        assert_eq!(marker.reset_at_ms, None);
        // No window for null members, the unknown session limit or anything
        // else.
        assert_eq!(anthropic.len(), 8, "{anthropic:#?}");
        assert!(anthropic.iter().all(|w| w.endpoint == UsageEndpoint::AnthropicOauthUsage));

        // ChatGPT: primary, secondary, per-limit scopes and credits.
        let chatgpt = UsageEndpoint::ChatgptWhamUsage
            .parse(&bytes(chatgpt_body()), NOW_MS)
            .expect("the ChatGPT fixture parses");
        let primary = window(&chatgpt, WindowKind::Rolling5h, "");
        assert_close(primary.used_percent, 37.0);
        assert_eq!(primary.reset_at_ms, Some(1_760_001_200_000));
        assert_eq!(primary.reset_basis, ResetBasis::Absolute);
        assert_eq!(primary.window_seconds, Some(18_000));
        assert_eq!(primary.label, None);
        let secondary = window(&chatgpt, WindowKind::Weekly, "");
        assert_close(secondary.used_percent, 64.0);
        assert_eq!(secondary.window_seconds, Some(604_800));
        let other_primary = window(&chatgpt, WindowKind::Rolling5h, "codex_other");
        assert_close(other_primary.used_percent, 90.0);
        assert_eq!(other_primary.status, WindowStatus::Warning);
        assert_eq!(other_primary.label.as_deref(), Some("Codex Other"));
        // reset_at 0 is no reset: the relative form anchors to now.
        assert_eq!(other_primary.reset_at_ms, Some(NOW_MS + 600_000));
        assert_eq!(other_primary.reset_basis, ResetBasis::Relative);
        // A day-long window is `other`, scoped by limit id and slot.
        let other_secondary = window(&chatgpt, WindowKind::Other, "codex_other/secondary");
        assert_close(other_secondary.used_percent, 5.0);
        assert_eq!(other_secondary.window_seconds, Some(86_400));
        let chatgpt_credits = window(&chatgpt, WindowKind::Credits, "");
        assert_close(chatgpt_credits.limit_value, 37.5);
        assert_eq!(chatgpt_credits.unit.as_deref(), Some("credits"));
        assert_eq!(chatgpt.len(), 5, "{chatgpt:#?}");

        // Gemini: other/<modelId>/<tokenType>, used = (1 - fraction) * 100.
        let gemini = UsageEndpoint::GeminiRetrieveUserQuota
            .parse(&bytes(gemini_body()), NOW_MS)
            .expect("the Gemini fixture parses");
        let pro = window(&gemini, WindowKind::Other, "gemini-2.5-pro/REQUESTS");
        assert_close(pro.used_percent, 25.0);
        assert_close(pro.limit_value, 1000.0);
        assert_close(pro.used, 250.0);
        assert_eq!(pro.unit.as_deref(), Some("requests"));
        assert_eq!(pro.reset_at_ms, rfc3339("2025-10-22T16:01:15Z"));
        assert_eq!(pro.label.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(pro.window_seconds, None);
        let flash = window(&gemini, WindowKind::Other, "gemini-2.5-flash/REQUESTS");
        assert_close(flash.used_percent, 90.0);
        assert_eq!(flash.status, WindowStatus::Warning);
        assert_eq!((flash.used, flash.limit_value), (None, None));
        let lite = window(&gemini, WindowKind::Other, "gemini-2.5-flash-lite");
        assert_close(lite.used_percent, 0.0);
        // The bucket without a model id is skipped, as Gemini CLI skips it.
        assert_eq!(gemini.len(), 3, "{gemini:#?}");

        // A drifted body yields Drift and no window: the recognised
        // variant and the field class, or `unknown_variant`.
        for (endpoint, drifted, expected) in [
            (
                UsageEndpoint::AnthropicOauthUsage,
                json!({"five_hour": {"utilization": "42%", "resets_at": null}}),
                VariantError::Parse {
                    variant: "v1",
                    class: FieldClass::TypeMismatch,
                    field: Some(
                        ChangedField::expected(
                            FieldPath::root().push_key("five_hour").push_key("utilization"),
                            Expected::Number,
                        )
                        .observed(Observed::String),
                    ),
                },
            ),
            (
                UsageEndpoint::ChatgptWhamUsage,
                json!({"plan_type": "pro", "rate_limit": {"primary_window": {"used": 37}}}),
                VariantError::Parse {
                    variant: "v1",
                    class: FieldClass::MissingField,
                    field: Some(
                        ChangedField::expected(
                            FieldPath::root()
                                .push_key("rate_limit")
                                .push_key("primary_window")
                                .push_key("used_percent"),
                            Expected::Number,
                        )
                        .observed(Observed::Missing),
                    ),
                },
            ),
            (
                UsageEndpoint::GeminiRetrieveUserQuota,
                json!({"quota": [{"modelId": "gemini-2.5-pro", "remainingFraction": 0.5}]}),
                VariantError::UnknownVariant {
                    matched: Vec::new(),
                },
            ),
        ] {
            assert_eq!(
                endpoint.parse(&bytes(drifted), NOW_MS),
                Err(UsageBodyError::Drift {
                    surface: endpoint.surface(),
                    error: expected,
                })
            );
        }
    }

    #[test]
    fn every_endpoint_refuses_non_json_and_non_object_bodies() {
        for endpoint in UsageEndpoint::ALL {
            for body in [&b""[..], b"<html>signed out</html>", b"[]", b"null", b"42"] {
                assert_eq!(
                    endpoint.parse(body, NOW_MS),
                    Err(UsageBodyError::Drift {
                        surface: endpoint.surface(),
                        error: VariantError::UnknownVariant {
                            matched: Vec::new()
                        },
                    }),
                    "{endpoint:?} accepted {:?}",
                    String::from_utf8_lossy(body)
                );
            }
        }
    }

    #[test]
    fn anthropic_drift_rules() {
        let parse = |value: Value| parse_anthropic_oauth_usage(&bytes(value));
        // Neither anchor member: a different object.
        assert!(parse(json!({"error": {"type": "authentication_error"}})).is_err());
        // Both anchors null is a known shape with nothing to record.
        assert_eq!(
            parse(json!({"five_hour": null, "seven_day": null})),
            Ok(vec![])
        );
        // A fraction-looking value is still a percentage; a value beyond 150 %
        // is a change of scale.
        assert!(parse(json!({"five_hour": {"utilization": 4200.0, "resets_at": null}})).is_err());
        assert!(parse(json!({"five_hour": {"utilization": -1.0, "resets_at": null}})).is_err());
        // An unreadable reset time.
        assert!(parse(json!({"five_hour": {"utilization": 1.0, "resets_at": "soon"}})).is_err());
        // A window that is not an object.
        assert!(parse(json!({"five_hour": 42})).is_err());
        // Extra usage without its flag, and a disabled one (nothing recorded).
        assert!(parse(json!({"five_hour": null, "extra_usage": {"monthly_limit": 1}})).is_err());
        assert_eq!(
            parse(
                json!({"five_hour": null, "extra_usage": {"is_enabled": false,
                "monthly_limit": null, "used_credits": null, "utilization": null}})
            ),
            Ok(vec![])
        );
        // An enabled extra usage without a monthly limit is unlimited.
        let unlimited = parse(
            json!({"seven_day": null, "extra_usage": {"is_enabled": true,
            "monthly_limit": null, "used_credits": 250, "utilization": null, "currency": "JPY"}}),
        )
        .expect("parses");
        assert_eq!(unlimited.len(), 1);
        assert_eq!(unlimited[0].label.as_deref(), Some("unlimited"));
        assert_eq!(unlimited[0].limit_value, None);
        // JPY has no minor units.
        assert_close(unlimited[0].used, 250.0);
        // A limits[] entry that is not an object, or a weekly_scoped entry
        // without its percentage.
        assert!(parse(json!({"five_hour": null, "limits": ["weekly"]})).is_err());
        assert!(
            parse(
                json!({"five_hour": null, "limits": [{"kind": "weekly_scoped",
                "scope": {"model": {"display_name": "Opus"}}}]})
            )
            .is_err()
        );
        // Numeric resets (seconds) are read too.
        let numeric =
            parse(json!({"five_hour": {"utilization": 10.0, "resets_at": 1_760_003_600}}))
                .expect("parses");
        assert_eq!(numeric[0].reset_at_ms, Some(1_760_003_600_000));
    }

    #[test]
    fn chatgpt_drift_rules_and_codex_zero_window_rule() {
        let parse = |value: Value| parse_chatgpt_wham_usage(&bytes(value), NOW_MS);
        // `plan_type` is required.
        assert!(parse(json!({"rate_limit": null})).is_err());
        assert!(parse(json!({"plan_type": 7})).is_err());
        // A minimal payload has no windows.
        assert_eq!(parse(json!({"plan_type": "free"})), Ok(vec![]));
        // Codex skips a 0 % window with no length and no reset.
        assert_eq!(
            parse(json!({"plan_type": "plus", "rate_limit": {"allowed": true,
                "limit_reached": false, "primary_window": {"used_percent": 0}}})),
            Ok(vec![])
        );
        // Additional limits must name their feature and limit.
        assert!(
            parse(json!({"plan_type": "plus", "additional_rate_limits": [{"limit_name": "x"}]}))
                .is_err()
        );
        // Credits need both flags; an unlimited balance is labelled.
        assert!(parse(json!({"plan_type": "plus", "credits": {"has_credits": true}})).is_err());
        assert!(
            parse(json!({"plan_type": "plus", "credits": {"has_credits": true,
                "unlimited": false, "balance": "lots"}}))
            .is_err()
        );
        let unlimited = parse(json!({"plan_type": "plus", "credits": {"has_credits": true,
            "unlimited": true, "balance": null}}))
        .expect("parses");
        assert_eq!(unlimited[0].label.as_deref(), Some("unlimited"));
        assert_eq!(unlimited[0].limit_value, None);
        // No credits at all is a zero balance.
        let empty = parse(
            json!({"plan_type": "plus", "credits": {"has_credits": false,
            "unlimited": false}}),
        )
        .expect("parses");
        assert_eq!(empty[0].limit_value, Some(0.0));
    }

    #[test]
    fn gemini_drift_rules() {
        let parse = |value: Value| parse_gemini_retrieve_user_quota(&bytes(value));
        // proto3 JSON omits an empty `buckets`; other members without it are
        // another shape.
        assert_eq!(parse(json!({})), Ok(vec![]));
        assert!(parse(json!({"error": {"code": 403}})).is_err());
        assert!(parse(json!({"buckets": {"modelId": "gemini-2.5-pro"}})).is_err());
        assert_eq!(parse(json!({"buckets": []})), Ok(vec![]));
        assert!(parse(json!({"buckets": [{"modelId": "m", "remainingFraction": 1.5}]})).is_err());
        assert!(parse(json!({"buckets": [{"modelId": "m", "remainingFraction": "0.5"}]})).is_err());
        assert!(
            parse(
                json!({"buckets": [{"modelId": "m", "remainingFraction": 0.5,
                "remainingAmount": "many"}]})
            )
            .is_err()
        );
        assert!(
            parse(
                json!({"buckets": [{"modelId": "m", "remainingFraction": 0.5,
                "resetTime": "tomorrow"}]})
            )
            .is_err()
        );
        // An exhausted bucket is limited and keeps no derived limit.
        let exhausted = parse(json!({"buckets": [{"modelId": "m", "tokenType": "REQUESTS",
            "remainingFraction": 0, "remainingAmount": "0"}]}))
        .expect("parses");
        assert_eq!(exhausted[0].status, WindowStatus::Limited);
        assert_eq!(exhausted[0].limit_value, None);
        // A repeated bucket is recorded once.
        let repeated = parse(json!({"buckets": [
            {"modelId": "m", "tokenType": "REQUESTS", "remainingFraction": 0.5},
            {"modelId": "m", "tokenType": "REQUESTS", "remainingFraction": 0.1}
        ]}))
        .expect("parses");
        assert_eq!(repeated.len(), 1);
        assert_close(repeated[0].used_percent, 50.0);
    }

    /// [`chatgpt_body`] with the banked-reset members Codex reads
    /// (`RateLimitStatusWithResetCredits`): invented values.
    fn chatgpt_body_with_reset_credits(reset_credits: Value, upsell: Value) -> Value {
        let mut body = chatgpt_body();
        body["rate_limit_reset_credits"] = reset_credits;
        body["rate_limit_upsell"] = upsell;
        body
    }

    /// The `(kind, scope)` keys of `windows`, sorted.
    fn keys(windows: &[BodyWindow]) -> Vec<(WindowKind, String)> {
        let mut keys: Vec<_> = windows.iter().map(|w| (w.window_kind, w.scope.clone())).collect();
        keys.sort();
        keys
    }

    /// AL27: `rate_limit_reset_credits.available_count` becomes the
    /// account's banked-reset row (`credits` / `reset_credits`, the count in
    /// `limit_value`, unit `resets`, status `ok`, no reset), beside every
    /// window the body already gave; `0` is a reading of its own; an absent
    /// or `null` member gives no row; `rate_limit_upsell` is noted.
    #[test]
    fn test_al27_wham_usage_reset_credits_become_the_banked_reset_row() {
        let base = parse_chatgpt_wham_usage(&bytes(chatgpt_body()), NOW_MS).expect("parses");
        let body = chatgpt_body_with_reset_credits(
            json!({"available_count": 3}),
            json!({"kind": "invented-banner", "cta": "fixture"}),
        );
        let reading = read_usage_reading(
            UsageEndpoint::ChatgptWhamUsage,
            &bytes(body.clone()),
            NOW_MS,
        )
        .expect("reads");
        assert_eq!(reading.variant, BODY_VARIANT_V1);
        assert!(
            reading.field_drifts.is_empty(),
            "{:?}",
            reading.field_drifts
        );
        assert_eq!(reading.windows.len(), base.len() + 1);
        let banked = window(&reading.windows, WindowKind::Credits, RESET_CREDITS_SCOPE);
        assert_eq!(banked.limit_value, Some(3.0));
        assert_eq!(banked.unit.as_deref(), Some(RESET_CREDITS_UNIT));
        assert_eq!(banked.status, WindowStatus::Ok);
        assert_eq!(banked.used_percent, None);
        assert_eq!(banked.used, None);
        assert_eq!(banked.reset_at_ms, None);
        assert_eq!(banked.window_seconds, None);
        assert_eq!(banked.label, None);
        // The body's other windows are exactly those it gave before.
        let others: Vec<BodyWindow> = reading
            .windows
            .iter()
            .filter(|w| w.scope != RESET_CREDITS_SCOPE)
            .cloned()
            .collect();
        assert_eq!(others, base);
        // The same row through the plain parser the collectors share.
        assert_eq!(
            parse_chatgpt_wham_usage(&bytes(body.clone()), NOW_MS).expect("parses"),
            reading.windows
        );
        assert_eq!(
            parse_chatgpt_reset_credits(&bytes(body), NOW_MS),
            Ok(ChatgptResetCredits {
                available_count: Some(3),
                upsell_present: true,
            })
        );

        // Zero banked resets is shown, not dropped.
        let zero = chatgpt_body_with_reset_credits(json!({"available_count": 0}), Value::Null);
        let windows = parse_chatgpt_wham_usage(&bytes(zero.clone()), NOW_MS).expect("parses");
        assert_eq!(
            window(&windows, WindowKind::Credits, RESET_CREDITS_SCOPE).limit_value,
            Some(0.0)
        );
        assert_eq!(
            parse_chatgpt_reset_credits(&bytes(zero), NOW_MS),
            Ok(ChatgptResetCredits {
                available_count: Some(0),
                upsell_present: false,
            })
        );

        // Negative control: no member, or `null`, is no row at all.
        for absent in [
            chatgpt_body(),
            chatgpt_body_with_reset_credits(Value::Null, Value::Null),
        ] {
            let windows = parse_chatgpt_wham_usage(&bytes(absent.clone()), NOW_MS).expect("parses");
            assert_eq!(windows, base);
            assert_eq!(
                parse_chatgpt_reset_credits(&bytes(absent), NOW_MS),
                Ok(ChatgptResetCredits::default())
            );
        }
        // Another endpoint's body never gives the row, whatever it carries.
        let mut anthropic = anthropic_body();
        anthropic["rate_limit_reset_credits"] = json!({"available_count": 3});
        let windows = parse_anthropic_oauth_usage(&bytes(anthropic)).expect("parses");
        assert!(windows.iter().all(|w| w.scope != RESET_CREDITS_SCOPE));
    }

    /// AL27: a `rate_limit_reset_credits` of a shape the parser does not
    /// know drifts **alone**: every other window of the body is still read,
    /// the banked-reset row is left out, and the reading names the drift
    /// (the recognised variant, the member's path and class; never a
    /// value). A drift elsewhere in the body still drifts the whole body.
    #[test]
    fn test_al27_a_reshaped_reset_credits_member_drifts_alone() {
        let base = parse_chatgpt_wham_usage(&bytes(chatgpt_body()), NOW_MS).expect("parses");
        for (member, class, path) in [
            (
                json!(3),
                FieldClass::TypeMismatch,
                "rate_limit_reset_credits",
            ),
            (
                json!("3"),
                FieldClass::TypeMismatch,
                "rate_limit_reset_credits",
            ),
            (
                json!([]),
                FieldClass::TypeMismatch,
                "rate_limit_reset_credits",
            ),
            (
                json!({}),
                FieldClass::MissingField,
                "rate_limit_reset_credits.available_count",
            ),
            (
                json!({"available_count": null}),
                FieldClass::MissingField,
                "rate_limit_reset_credits.available_count",
            ),
            (
                json!({"available_count": "3"}),
                FieldClass::TypeMismatch,
                "rate_limit_reset_credits.available_count",
            ),
            (
                json!({"available_count": 2.5}),
                FieldClass::TypeMismatch,
                "rate_limit_reset_credits.available_count",
            ),
            (
                json!({"available_count": -1}),
                FieldClass::OutOfRange,
                "rate_limit_reset_credits.available_count",
            ),
            (
                json!({"available_count": RESET_CREDITS_COUNT_MAX + 1}),
                FieldClass::OutOfRange,
                "rate_limit_reset_credits.available_count",
            ),
        ] {
            let body = bytes(chatgpt_body_with_reset_credits(member.clone(), Value::Null));
            let reading = read_usage_reading(UsageEndpoint::ChatgptWhamUsage, &body, NOW_MS)
                .unwrap_or_else(|error| panic!("{member}: the body still reads: {error}"));
            assert_eq!(
                reading.windows, base,
                "{member}: every other window, no banked row"
            );
            assert_eq!(reading.field_drifts.len(), 1, "{member}");
            let drift = &reading.field_drifts[0];
            assert_eq!(drift.surface(), "openai_chatgpt.wham_usage", "{member}");
            assert_eq!(drift.variant(), BODY_VARIANT_V1, "{member}");
            assert_eq!(drift.error_class(), class.as_str(), "{member}");
            let detail = drift.detail();
            assert_eq!(detail.changed_fields.len(), 1, "{member}");
            assert_eq!(
                detail.changed_fields[0].path().as_string(),
                path,
                "{member}"
            );
            // The plain parser keeps the windows too.
            assert_eq!(
                parse_chatgpt_wham_usage(&body, NOW_MS),
                Ok(base.clone()),
                "{member}"
            );
            // The member's own reader names the same drift.
            assert_eq!(
                parse_chatgpt_reset_credits(&body, NOW_MS).expect_err("drifts"),
                drift.clone(),
                "{member}"
            );
        }
        // Negative control: a drift of the limits themselves is still the
        // whole body's, whatever the banked-reset member says.
        let mut broken =
            chatgpt_body_with_reset_credits(json!({"available_count": 3}), Value::Null);
        broken["rate_limit"]["primary_window"]["used_percent"] = json!("most");
        let error = read_usage_reading(UsageEndpoint::ChatgptWhamUsage, &bytes(broken), NOW_MS)
            .expect_err("the limits drifted");
        assert_eq!(error.error_class(), "type_mismatch");
        // And a body that is no wham/usage body is not read for the member.
        assert!(
            parse_chatgpt_reset_credits(&bytes(json!({"available_count": 3})), NOW_MS).is_err()
        );
        assert_eq!(keys(&base).len(), base.len(), "the base keys are distinct");
    }

    /// [`anthropic_body`] with invented limit-reset members, in the layout
    /// the Claude Code 2.1.300 bundle validates (U: unconfirmed on the wire).
    fn anthropic_body_with(member: &str, value: Value) -> Vec<u8> {
        let mut body = anthropic_body();
        body[member] = value;
        bytes(body)
    }

    /// AL27, Claude: an eligible `cedar_ember` grant program gives the next
    /// grant's `resets_left` when it is usable now, with the windows it
    /// clears (known names only) and never its id; an exhausted program
    /// gives 0 and its cooldown as the next availability. An eligible
    /// `juniper_tide` gives 1 available, or 0 with `next_available_at`. An
    /// ineligible program, or none, gives no row; a reshaped one drifts
    /// alone; the limits are read as before either way.
    #[test]
    fn test_al27_claude_limit_reset_members_become_the_banked_reset_row() {
        let base = parse_anthropic_oauth_usage(&bytes(anthropic_body())).expect("parses");
        let read = |body: &[u8]| {
            read_usage_reading(UsageEndpoint::AnthropicOauthUsage, body, NOW_MS).expect("reads")
        };
        let grant = |usable: bool, left: u32| {
            json!({"eligible": true, "at_limit": true, "next_grant_id": "grant-fixture-a",
                "grants": [
                    {"id": "grant-fixture-b", "resets_left": 5, "resets_total": 5,
                     "usable_now": true, "clears": ["seven_day"]},
                    {"id": "grant-fixture-a", "label": "Invented grant", "resets_left": left,
                     "resets_total": 2, "usable_now": usable,
                     "clears": ["five_hour", "invented_window", "seven_day"]}
                ],
                "cooldown_until": "2025-10-10T09:00:00Z"})
        };
        let body = anthropic_body_with("cedar_ember", grant(true, 2));
        let reading = read(&body);
        assert!(reading.field_drifts.is_empty());
        // The banked-reset row and the banked-expiry row (CLD-M10).
        assert_eq!(reading.windows.len(), base.len() + 2);
        let row = window(&reading.windows, WindowKind::Credits, RESET_CREDITS_SCOPE);
        assert_eq!(row.limit_value, Some(2.0));
        assert_eq!(row.label.as_deref(), Some("five_hour,seven_day"));
        assert_eq!(row.reset_at_ms, None);
        assert_eq!(row.status, WindowStatus::Ok);
        assert!(
            !format!("{reading:?}").contains("grant-fixture"),
            "no grant id is kept"
        );
        // Not usable now: 0, next available at the cooldown.
        let spent =
            parse_anthropic_limit_resets(&anthropic_body_with("cedar_ember", grant(false, 1)))
                .expect("reads")
                .expect("eligible");
        assert_eq!(spent.available_count, 0);
        assert_eq!(spent.next_available_at_ms, rfc3339("2025-10-10T09:00:00Z"));

        // The weekly session-limit reset.
        let juniper = |available: bool| {
            json!({"eligible": true, "in_experiment": true, "arm": "reset",
                "available": available, "next_available_at": "2025-10-16T08:00:00Z",
                "resets_per_week": 1})
        };
        let now = parse_anthropic_limit_resets(&anthropic_body_with("juniper_tide", juniper(true)))
            .expect("reads")
            .expect("eligible");
        assert_eq!(
            now,
            ClaudeLimitResets {
                available_count: 1,
                next_available_at_ms: None,
                clears: vec!["five_hour"],
                grants: Vec::new(),
                at_limit: None,
                next_grant_id: None,
                cooldown_until_ms: None,
            }
        );
        assert_eq!(now.banked_count(), None, "juniper_tide states no count");
        let later =
            parse_anthropic_limit_resets(&anthropic_body_with("juniper_tide", juniper(false)))
                .expect("reads")
                .expect("eligible");
        assert_eq!(later.available_count, 0);
        assert_eq!(later.next_available_at_ms, rfc3339("2025-10-16T08:00:00Z"));

        // Negative controls: no member, or an ineligible one, is no row.
        for body in [
            bytes(anthropic_body()),
            anthropic_body_with(
                "juniper_tide",
                json!({"eligible": false, "available": true,
                "ineligible_reason": "not_at_wall"}),
            ),
            anthropic_body_with(
                "cedar_ember",
                json!({"eligible": false,
                "ineligible_reason": "no_grant"}),
            ),
        ] {
            assert_eq!(read(&body).windows, base);
            assert_eq!(parse_anthropic_limit_resets(&body), Ok(None));
        }

        // A reshaped member drifts alone.
        for (member, value, path) in [
            (
                "juniper_tide",
                json!({"available": true}),
                "juniper_tide.eligible",
            ),
            ("juniper_tide", json!("yes"), "juniper_tide"),
            (
                "cedar_ember",
                json!({"eligible": true, "grants": [{"id": "g", "resets_left": -1}]}),
                // `grants` reads as `*`: the report contract's path scanner
                // takes a vowel-poor word for a possible identifier.
                "cedar_ember.*[].resets_left",
            ),
        ] {
            let body = anthropic_body_with(member, value.clone());
            let reading = read(&body);
            assert_eq!(reading.windows, base, "{value}");
            assert_eq!(reading.field_drifts.len(), 1, "{value}");
            assert_eq!(
                reading.field_drifts[0].detail().changed_fields[0].path().as_string(),
                path,
                "{value}"
            );
        }
    }

    /// CLD-M10 (`cedar_ember_grants_keep_expiry_and_count`): every grant of
    /// `cedar_ember` is kept with its expiry, kind, `use_requires_limit` and
    /// whether it is usable now; the banked count sums every grant's
    /// `resets_left`, usable now or not; and the banked-expiry row states the
    /// count with the soonest expiry of a grant that has resets left.
    /// Falsifying mutations: counting only `usable_now` grants in
    /// `banked_count` (the AL27 rule) gives 1 here, not 4; taking the first
    /// grant's `ends_at` instead of the soonest gives the weekly grant's.
    #[test]
    fn cedar_ember_grants_keep_expiry_and_count() {
        let read = |body: &[u8]| {
            read_usage_reading(UsageEndpoint::AnthropicOauthUsage, body, NOW_MS).expect("reads")
        };
        let program = json!({"eligible": true, "at_limit": false,
        "next_grant_id": "grant-fixture-s",
        "cooldown_until": null,
        "grants": [
            {"id": "grant-fixture-w", "type": "weekly", "resets_left": 2, "resets_total": 2,
             "usable_now": false, "clears": ["seven_day"],
             "ends_at": "2025-10-20T00:00:00Z"},
            {"id": "grant-fixture-s", "type": "session", "resets_left": 1, "resets_total": 3,
             "usable_now": true, "use_requires_limit": false,
             "clears": ["five_hour"], "ends_at": "2025-10-12T06:00:00Z"},
            {"id": "grant-fixture-x", "type": "invented-kind", "resets_left": 1,
             "usable_now": false, "clears": ["five_hour", "seven_day"],
             "ends_at": 1_760_000_000},
            {"id": "grant-fixture-0", "type": "full", "resets_left": 0,
             "usable_now": false, "clears": ["five_hour", "seven_day"],
             "ends_at": "2025-10-01T00:00:00Z"}
        ]});
        let body = anthropic_body_with("cedar_ember", program);
        let resets = parse_anthropic_limit_resets(&body).expect("reads").expect("eligible");
        assert_eq!(resets.grants.len(), 4, "every grant is kept");
        let weekly = &resets.grants[0];
        assert_eq!(weekly.id, "grant-fixture-w");
        assert_eq!(weekly.kind, Some("weekly"));
        assert_eq!(weekly.resets_left, 2);
        assert!(!weekly.usable_now);
        assert!(weekly.use_requires_limit, "absent reads as true");
        assert_eq!(weekly.ends_at_ms, rfc3339("2025-10-20T00:00:00Z"));
        assert_eq!(weekly.clears, vec!["seven_day"]);
        let session = &resets.grants[1];
        assert!(session.usable_now);
        assert!(!session.use_requires_limit);
        assert_eq!(resets.grants[2].kind, None, "an unknown type is not kept");
        assert_eq!(resets.grants[2].ends_at_ms, Some(1_760_000_000_000));
        assert_eq!(resets.at_limit, Some(false));
        assert_eq!(resets.next_grant_id.as_deref(), Some("grant-fixture-s"));
        // Usable now: the next grant's resets, as before.
        assert_eq!(resets.available_count, 1);
        // Banked: every grant's resets, usable now or not.
        assert_eq!(resets.banked_count(), Some(4));
        // The soonest expiry among grants with resets left: the epoch-seconds
        // grant (2025-10-09T08:53:20Z), not the spent `full` one.
        let soonest = resets.soonest_expiring().expect("a grant expires");
        assert_eq!(soonest.ends_at_ms, Some(1_760_000_000_000));
        // A grant is claimable only usable now, with resets left, before its end.
        assert!(session.claimable_at(rfc3339("2025-10-12T05:59:00Z").unwrap()));
        assert!(!session.claimable_at(rfc3339("2025-10-12T06:00:00Z").unwrap()));
        assert!(!weekly.claimable_at(0));

        // The rows: the banked-reset row as before, and the expiry row.
        let reading = read(&body);
        assert!(reading.field_drifts.is_empty());
        let row = window(&reading.windows, WindowKind::Credits, RESET_CREDITS_SCOPE);
        assert_eq!(row.limit_value, Some(1.0));
        let expiry = window(
            &reading.windows,
            WindowKind::Credits,
            RESET_CREDITS_EXPIRY_SCOPE,
        );
        assert_eq!(expiry.limit_value, Some(4.0));
        assert_eq!(expiry.reset_at_ms, Some(1_760_000_000_000));
        assert_eq!(expiry.label.as_deref(), Some("five_hour,seven_day"));
        assert_eq!(expiry.unit.as_deref(), Some(RESET_CREDITS_UNIT));
        assert_eq!(expiry.status, WindowStatus::Ok);
        assert!(
            !format!("{reading:?}").contains("grant-fixture"),
            "no grant id reaches a window"
        );
        assert!(
            !format!("{resets:?}").contains("grant-fixture-w"),
            "a grant's Debug leaves its id out"
        );

        // Negative control: `juniper_tide` gives no expiry row.
        let juniper =
            anthropic_body_with("juniper_tide", json!({"eligible": true, "available": true}));
        assert!(
            read(&juniper).windows.iter().all(|w| w.scope != RESET_CREDITS_EXPIRY_SCOPE),
            "no grants, no expiry row"
        );
        // A grant with a reshaped `ends_at` drifts the member alone.
        let reshaped = anthropic_body_with(
            "cedar_ember",
            json!({"eligible": true, "grants": [
                {"id": "g", "resets_left": 1, "ends_at": "next tuesday"}]}),
        );
        let reading = read(&reshaped);
        assert_eq!(reading.field_drifts.len(), 1);
        assert!(
            reading
                .windows
                .iter()
                .all(|w| w.scope != RESET_CREDITS_SCOPE && w.scope != RESET_CREDITS_EXPIRY_SCOPE),
            "a drifted member gives no banked rows"
        );
    }

    /// The body and the headers of one Codex account name the same windows,
    /// so the two observations of a window merge into one row.
    #[test]
    fn chatgpt_body_and_codex_headers_name_the_same_windows() {
        let body = parse_chatgpt_wham_usage(&bytes(chatgpt_body()), NOW_MS).expect("parses");
        let headers = parse_limit_headers(
            LimitProvider::OpenAiChatgpt,
            [
                ("x-codex-primary-used-percent", "37"),
                ("x-codex-primary-window-minutes", "300"),
                ("x-codex-secondary-used-percent", "64"),
                ("x-codex-secondary-window-minutes", "10080"),
                ("x-codex-other-primary-used-percent", "90"),
                ("x-codex-other-primary-window-minutes", "300"),
                ("x-codex-other-secondary-used-percent", "5"),
                ("x-codex-other-secondary-window-minutes", "1440"),
                ("x-codex-credits-has-credits", "true"),
                ("x-codex-credits-unlimited", "false"),
                ("x-codex-credits-balance", "37.5"),
            ],
            NOW_MS,
        );
        let mut body_keys: Vec<_> = body.iter().map(|w| (w.window_kind, w.scope.clone())).collect();
        let mut header_keys: Vec<_> =
            headers.iter().map(|w| (w.window_kind, w.scope.clone())).collect();
        body_keys.sort();
        header_keys.sort();
        assert_eq!(body_keys, header_keys);
    }

    #[test]
    fn endpoints_match_their_requests_only() {
        use UsageEndpoint as E;
        assert_eq!(
            E::for_request("api.anthropic.com", "GET", "/api/oauth/usage"),
            Some(E::AnthropicOauthUsage)
        );
        assert_eq!(
            E::for_request(
                "API.Anthropic.com:443",
                "get",
                "/api/oauth/usage?at_wall=1&skip_spend=1"
            ),
            Some(E::AnthropicOauthUsage)
        );
        assert_eq!(
            E::for_request(
                "chatgpt.com",
                "GET",
                "https://chatgpt.com/backend-api/wham/usage"
            ),
            Some(E::ChatgptWhamUsage)
        );
        assert_eq!(
            E::for_request("chat.openai.com", "GET", "/backend-api/wham/usage"),
            Some(E::ChatgptWhamUsage)
        );
        assert_eq!(
            E::for_request(
                "daily-cloudcode-pa.googleapis.com",
                "POST",
                "/v1internal:retrieveUserQuota"
            ),
            Some(E::GeminiRetrieveUserQuota)
        );
        assert_eq!(
            E::for_request("api.github.com", "GET", "/copilot_internal/user"),
            Some(E::CopilotInternalUser)
        );
        assert_eq!(
            E::for_request("openrouter.ai:443", "GET", "/api/v1/key"),
            Some(E::OpenRouterKey)
        );
        for (host, method, target) in [
            // Copilot's token exchange is not a usage call.
            ("api.github.com", "GET", "/copilot_internal/v2/token"),
            ("github.com", "GET", "/copilot_internal/user"),
            ("openrouter.ai", "GET", "/api/v1/keys"),
            ("openrouter.ai", "POST", "/api/v1/key"),
            ("api.anthropic.com", "POST", "/api/oauth/usage"),
            ("api.anthropic.com", "GET", "/api/oauth/usage/extra"),
            ("api.anthropic.com", "GET", "/v1/messages"),
            ("example.com", "GET", "/api/oauth/usage"),
            (
                "chatgpt.com",
                "GET",
                "/backend-api/wham/usage/thread_usage/query",
            ),
            (
                "cloudcode-pa.googleapis.com",
                "POST",
                "/v1internal:retrieveUserQuotaSummary",
            ),
            (
                "cloudcode-pa.googleapis.com",
                "GET",
                "/v1internal:retrieveUserQuota",
            ),
        ] {
            assert_eq!(
                E::for_request(host, method, target),
                None,
                "{host} {method} {target}"
            );
        }
    }

    #[test]
    fn into_observation_names_the_endpoint_and_source() {
        let window = parse_gemini_retrieve_user_quota(&bytes(gemini_body()))
            .expect("parses")
            .remove(0);
        let account = ObservedAccount {
            account_id: "gemini:work-a".into(),
            agent: "gemini".into(),
            limit_provider: LimitProvider::GoogleCodeAssist,
        };
        let observation =
            window.into_observation(&account, "device-a", NOW_MS, LimitSource::ProxyBody);
        assert_eq!(observation.values.source, LimitSource::ProxyBody);
        assert_eq!(
            observation.values.source_detail.as_deref(),
            Some("/v1internal:retrieveUserQuota")
        );
        assert_eq!(observation.values.account_id, "gemini:work-a");
        assert_eq!(observation.values.device_id, "device-a");
        assert_eq!(observation.values.observed_at_ms, NOW_MS);
        assert_eq!(observation.observed_at_raw_ms, NOW_MS);
    }

    /// An invented `/copilot_internal/user` body in the layout the community
    /// `copilot-api` reads (module docs).
    fn copilot_body() -> Value {
        json!({
            "access_type_sku": "fixture_sku",
            "analytics_tracking_id": "fixture-tracking-0001",
            "assigned_date": "2026-01-05T10:00:00Z",
            "can_signup_for_limited": false,
            "chat_enabled": true,
            "copilot_plan": "individual",
            "organization_login_list": ["fixture-org-0001"],
            "organization_list": [],
            "quota_reset_date": "2026-11-01",
            "quota_snapshots": {
                "chat": {"entitlement": 0, "overage_count": 0, "overage_permitted": false,
                         "percent_remaining": 100.0, "quota_id": "chat", "quota_remaining": 0.0,
                         "remaining": 0, "unlimited": true},
                "completions": {"entitlement": 0, "overage_count": 0, "overage_permitted": false,
                                "percent_remaining": 100.0, "quota_id": "completions",
                                "quota_remaining": 0.0, "remaining": 0, "unlimited": true},
                "premium_interactions": {"entitlement": 300, "overage_count": 0,
                                         "overage_permitted": false, "percent_remaining": 62.5,
                                         "quota_id": "premium_interactions",
                                         "quota_remaining": 187.5, "remaining": 187,
                                         "unlimited": false}
            }
        })
    }

    #[test]
    fn copilot_snapshots_map_to_monthly_windows() {
        let windows = parse_copilot_internal_user(&bytes(copilot_body())).expect("parses");
        assert_eq!(windows.len(), 3, "{windows:#?}");
        // 2026-11-01T00:00:00Z.
        let reset = rfc3339("2026-11-01T00:00:00Z");
        let premium = window(&windows, WindowKind::Monthly, "premium_interactions");
        assert_close(premium.used_percent, 37.5);
        assert_close(premium.limit_value, 300.0);
        assert_close(premium.used, 113.0);
        assert_eq!(premium.unit.as_deref(), Some("requests"));
        assert_eq!(premium.status, WindowStatus::Ok);
        assert_eq!(premium.reset_at_ms, reset);
        assert_eq!(premium.label.as_deref(), Some("premium_interactions"));
        for feature in ["chat", "completions"] {
            let unlimited = window(&windows, WindowKind::Monthly, feature);
            assert_eq!(unlimited.used_percent, None, "{feature}");
            assert_eq!(unlimited.limit_value, None, "{feature}");
            assert_eq!(unlimited.status, WindowStatus::Ok, "{feature}");
            assert_eq!(unlimited.label.as_deref(), Some("unlimited"));
            assert_eq!(unlimited.reset_at_ms, reset, "{feature}");
        }
        assert_eq!(
            parse_copilot_plan(&bytes(copilot_body())).as_deref(),
            Some("individual")
        );

        let parse = |value: Value| parse_copilot_internal_user(&bytes(value));
        // `quota_snapshots` is required, and must name a known feature.
        assert!(parse(json!({"copilot_plan": "individual"})).is_err());
        assert!(parse(json!({"quota_snapshots": {"agent_mode": {"unlimited": true}}})).is_err());
        assert_eq!(parse(json!({"quota_snapshots": {}})), Ok(vec![]));
        // A limited feature needs its share; the share must be in range.
        assert!(
            parse(json!({"quota_snapshots": {"chat": {"entitlement": 50, "remaining": 5}}}))
                .is_err()
        );
        assert!(parse(json!({"quota_snapshots": {"chat": {"percent_remaining": -60.0}}})).is_err());
        assert!(parse(json!({"quota_snapshots": {"chat": {"percent_remaining": 101}}})).is_err());
        assert!(parse(json!({"quota_snapshots": {"chat": {"percent_remaining": "50%"}}})).is_err());
        // An exhausted feature is limited.
        let exhausted = parse(json!({"quota_reset_date": "2026-12-01",
            "quota_snapshots": {"premium_interactions": {"entitlement": 50, "remaining": 0,
            "percent_remaining": 0.0, "unlimited": false}}}))
        .expect("parses");
        assert_eq!(exhausted[0].status, WindowStatus::Limited);
        assert_close(exhausted[0].used, 50.0);
        // An unreadable reset date is drift; an RFC 3339 one is read as given.
        assert!(
            parse(json!({"quota_reset_date": "next month",
            "quota_snapshots": {"chat": {"unlimited": true}}}))
            .is_err()
        );
        let timestamped = parse(json!({"quota_reset_date": "2026-11-01T00:00:00Z",
            "quota_snapshots": {"chat": {"unlimited": true}}}))
        .expect("parses");
        assert_eq!(timestamped[0].reset_at_ms, reset);
    }

    /// An invented `/api/v1/key` body in the documented layout.
    fn openrouter_body() -> Value {
        json!({"data": {
            "label": "fixture-key-label",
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

    #[test]
    fn openrouter_key_maps_to_credit_usage_and_free_request_windows() {
        // 2026-10-21T13:00:00Z, a Wednesday.
        let now = rfc3339("2026-10-21T13:00:00Z").expect("a time");
        let windows = parse_openrouter_key(&bytes(openrouter_body()), now).expect("parses");
        assert_eq!(windows.len(), 5, "{windows:#?}");
        let credits = window(&windows, WindowKind::Credits, "");
        assert_close(credits.limit_value, 15.0);
        assert_close(credits.used, 5.0);
        assert_close(credits.used_percent, 25.0);
        assert_eq!(credits.unit.as_deref(), Some("credits"));
        assert_eq!(credits.label.as_deref(), Some("limit_monthly"));
        assert_eq!(credits.reset_at_ms, rfc3339("2026-11-01T00:00:00Z"));
        for (kind, spent, reset) in [
            (WindowKind::Daily, 1.5, "2026-10-22T00:00:00Z"),
            (WindowKind::Weekly, 4.0, "2026-10-26T00:00:00Z"),
            (WindowKind::Monthly, 5.0, "2026-11-01T00:00:00Z"),
        ] {
            let usage = window(&windows, kind, "");
            assert_close(usage.used, spent);
            assert_eq!(usage.used_percent, None, "{kind:?}");
            assert_eq!(usage.limit_value, None, "{kind:?}");
            assert_eq!(usage.status, WindowStatus::Ok, "{kind:?}");
            assert_eq!(usage.reset_at_ms, rfc3339(reset), "{kind:?}");
        }
        let free = window(&windows, WindowKind::Daily, "free_requests");
        assert_close(free.used, 12.0);
        assert_close(free.limit_value, 1000.0);
        assert_close(free.used_percent, 1.2);
        assert_eq!(free.unit.as_deref(), Some("requests"));
        assert_eq!(free.reset_at_ms, rfc3339("2026-10-22T00:00:00Z"));
        assert_eq!(free.window_seconds, Some(86_400));

        let parse = |value: Value| parse_openrouter_key(&bytes(value), now);
        // An unlimited key: a labelled credits window with no balance.
        let unlimited = parse(json!({"data": {"limit": null, "usage": 3.0}})).expect("parses");
        assert_eq!(unlimited.len(), 1);
        assert_eq!(unlimited[0].label.as_deref(), Some("unlimited"));
        assert_eq!(unlimited[0].limit_value, None);
        // The older shape (Cline's): a limit without its remainder records no
        // guessed balance.
        assert_eq!(
            parse(json!({"data": {"label": "k", "usage": 1.0, "limit": 10.0,
                "is_free_tier": true, "is_provisioning_key": false,
                "rate_limit": {"requests": 10, "interval": "10s"}}})),
            Ok(vec![])
        );
        // An exhausted key limit refuses requests; an unknown reset period
        // is no reset.
        let exhausted = parse(json!({"data": {"limit": 10.0, "limit_remaining": 0.0,
            "limit_reset": "yearly"}}))
        .expect("parses");
        assert_eq!(exhausted[0].status, WindowStatus::Limited);
        assert_eq!(exhausted[0].label.as_deref(), Some("limit"));
        assert_eq!(exhausted[0].reset_at_ms, None);
        // Drift: no `data`, no anchor, a negative amount, a string amount, a
        // share above 150 %, a free-request object without its limit.
        for drifted in [
            json!({"limit": 10.0}),
            json!({"data": {"label": "k"}}),
            json!({"data": {"limit": -1.0}}),
            json!({"data": {"usage": "1.0"}}),
            json!({"data": {"usage": 1.0, "free_model_daily_requests": {"used": 900, "limit": 50}}}),
            json!({"data": {"usage": 1.0, "free_model_daily_requests": {"used": 1}}}),
        ] {
            assert!(parse(drifted.clone()).is_err(), "{drifted}");
        }
    }

    #[test]
    fn utc_boundaries_follow_the_calendar() {
        let at = |text: &str| rfc3339(text).expect("a time");
        // The last day of a leap February; a Sunday; the turn of a year.
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Monthly, at("2028-02-29T23:59:59Z")),
            Some(at("2028-03-01T00:00:00Z"))
        );
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Weekly, at("2026-10-25T23:00:00Z")),
            Some(at("2026-10-26T00:00:00Z"))
        );
        // A Monday at midnight starts the next week, not the current one.
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Weekly, at("2026-10-26T00:00:00Z")),
            Some(at("2026-11-02T00:00:00Z"))
        );
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Monthly, at("2026-12-15T08:00:00Z")),
            Some(at("2027-01-01T00:00:00Z"))
        );
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Daily, at("2026-12-31T23:59:59Z")),
            Some(at("2027-01-01T00:00:00Z"))
        );
        assert_eq!(next_utc_boundary_ms(WindowKind::Credits, 0), None);
        for days in [-800_000, -1, 0, 59, 365, 11_016, 20_000, 2_932_896] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(
                crate::headers::days_from_civil(year, month, day),
                days,
                "{days}"
            );
        }
        assert_eq!(utc_midnight_of_date("2026-02-30"), None);
        assert_eq!(utc_midnight_of_date("2026-1-01"), None);
        // AL14 review: month ends and leap years. The boundaries are UTC
        // calendar arithmetic, so no local daylight-saving change moves them.
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Monthly, at("2027-02-28T23:59:59Z")),
            Some(at("2027-03-01T00:00:00Z"))
        );
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Daily, at("2028-02-28T12:00:00Z")),
            Some(at("2028-02-29T00:00:00Z"))
        );
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Monthly, at("2026-12-31T23:59:59.999Z")),
            Some(at("2027-01-01T00:00:00Z"))
        );
        // The first instant of a month starts the next one, not this one.
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Monthly, at("2027-01-01T00:00:00Z")),
            Some(at("2027-02-01T00:00:00Z"))
        );
        // A week that spans the turn of a year: 2026-12-31 is a Thursday.
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Weekly, at("2026-12-31T10:00:00Z")),
            Some(at("2027-01-04T00:00:00Z"))
        );
        // 2026-03-29 and 2026-10-25 are European daylight-saving changes.
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Daily, at("2026-03-29T01:30:00Z")),
            Some(at("2026-03-30T00:00:00Z"))
        );
        assert_eq!(
            next_utc_boundary_ms(WindowKind::Daily, at("2026-10-25T01:30:00Z")),
            Some(at("2026-10-26T00:00:00Z"))
        );
        // Copilot's reset dates: a leap day exists only in a leap year, and
        // a January date after a December observation is read as given.
        assert_eq!(
            utc_midnight_of_date("2028-02-29"),
            Some(at("2028-02-29T00:00:00Z"))
        );
        assert_eq!(utc_midnight_of_date("2027-02-29"), None);
        assert_eq!(utc_midnight_of_date("2100-02-29"), None);
        assert_eq!(
            utc_midnight_of_date("2000-02-29"),
            Some(at("2000-02-29T00:00:00Z"))
        );
        assert_eq!(
            utc_midnight_of_date("2027-01-01"),
            Some(at("2027-01-01T00:00:00Z"))
        );
        assert_eq!(utc_midnight_of_date("2027-13-01"), None);
        assert_eq!(utc_midnight_of_date("2027-00-10"), None);
        assert_eq!(utc_midnight_of_date("2027-01-00"), None);
        assert_eq!(utc_midnight_of_date("+027-01-01"), None);
    }

    #[test]
    fn display_names_become_scopes() {
        assert_eq!(scope_from_display_name("Opus"), "opus");
        assert_eq!(scope_from_display_name(" Sonnet 4.5 "), "sonnet_4_5");
        assert_eq!(scope_from_display_name("--"), "");
    }

    // -----------------------------------------------------------------------
    // Milestone AL50: the limits-only body (`v2`).
    // -----------------------------------------------------------------------

    /// The invented `v2` fixture (`tests/fixtures/usage_bodies/
    /// anthropic.oauth_usage/v2.json`): `session`, `weekly`, two
    /// `weekly_scoped` entries (`Opus`, and `Fable` with `resets_at: null`)
    /// and one entry of an unknown kind.
    const V2_FIXTURE: &str =
        include_str!("../tests/fixtures/usage_bodies/anthropic.oauth_usage/v2.json");

    /// The invented empty `v2` fixture: `limits: []` and no window member.
    const V2_EMPTY_FIXTURE: &str =
        include_str!("../tests/fixtures/usage_bodies/anthropic.oauth_usage/v2_empty.json");

    /// The full reading of an Anthropic body: its variant and windows, or the
    /// drift.
    fn read_anthropic(body: &[u8]) -> Result<UsageReading, UsageBodyError> {
        read_usage_reading(UsageEndpoint::AnthropicOauthUsage, body, NOW_MS)
    }

    /// The windows of a reading, the 5-hour-limit marker left out.
    fn limit_windows(reading: &UsageReading) -> Vec<&BodyWindow> {
        reading
            .windows
            .iter()
            .filter(|window| window.scope != FiveHourSignal::UsageApi.scope())
            .collect()
    }

    /// The field class and field path of a drift.
    fn drift_of(error: &UsageBodyError) -> (&'static str, &'static str, String) {
        let VariantError::Parse {
            variant,
            class,
            field,
        } = error.variant_error()
        else {
            panic!("a recognised body's drift, not {error:?}");
        };
        let path = field.as_ref().map(|field| field.path().as_string()).unwrap_or_default();
        (variant, class.as_str(), path)
    }

    #[test]
    fn test_al50_a_limits_only_body_reads_through_limits() {
        let reading = read_anthropic(V2_FIXTURE.as_bytes()).expect("the v2 fixture reads");
        assert_eq!(reading.variant, BODY_VARIANT_V2);
        assert!(reading.field_drifts.is_empty());
        let windows = limit_windows(&reading);
        // Four windows: the unknown kind adds nothing.
        assert_eq!(windows.len(), 4, "{windows:#?}");

        let windows: Vec<BodyWindow> = windows.into_iter().cloned().collect();
        let session = window(&windows, WindowKind::Rolling5h, "");
        assert_close(session.used_percent, 42.0);
        assert_eq!(
            session.reset_at_ms,
            rfc3339("2026-10-24T15:00:00.000000+00:00")
        );
        assert_eq!(session.window_seconds, Some(FIVE_HOURS_SECONDS));
        assert_eq!(session.status, status_from_used_percent(Some(42.0)));

        let weekly = window(&windows, WindowKind::Weekly, "");
        // The 0-100 scale is kept: 81.5 is 81.5 %, not 0.815.
        assert_close(weekly.used_percent, 81.5);
        assert_eq!(weekly.reset_at_ms, rfc3339("2026-10-30T09:00:00Z"));
        assert_eq!(weekly.window_seconds, Some(SEVEN_DAYS_SECONDS));

        let opus = window(&windows, WindowKind::Weekly, "opus");
        assert_close(opus.used_percent, 12.0);
        assert_eq!(opus.reset_at_ms, rfc3339("2026-10-30T09:00:00Z"));

        // `resets_at: null` is no reset, not drift.
        let fable = window(&windows, WindowKind::Weekly, "fable");
        assert_close(fable.used_percent, 7.0);
        assert_eq!(fable.reset_at_ms, None);

        // The same through the public parser.
        let parsed = parse_anthropic_oauth_usage(V2_FIXTURE.as_bytes()).expect("parses");
        assert_eq!(parsed.len(), reading.windows.len());
    }

    #[test]
    fn test_al50_an_empty_limits_array_is_no_subscription_windows() {
        let only_unknown = bytes(json!({
            "limits": [
                {"kind": "fixture_unknown_kind", "percent": 99.0, "resets_at": null},
                {"kind": "monthly_beta", "group": "monthly", "percent": 5.0,
                 "resets_at": "2026-10-30T09:00:00Z"},
                // A scoped entry without a model name is skipped too.
                {"kind": "weekly_scoped", "percent": 5.0, "resets_at": null, "scope": null}
            ]
        }));
        for (name, body) in [
            ("v2_empty.json", V2_EMPTY_FIXTURE.as_bytes().to_vec()),
            ("only unknown kinds", only_unknown),
        ] {
            let reading = read_anthropic(&body).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(reading.variant, BODY_VARIANT_V2, "{name}");
            // Zero windows and no 5-hour-limit marker: nothing is recorded.
            assert!(reading.windows.is_empty(), "{name}: {:#?}", reading.windows);
            assert!(reading.field_drifts.is_empty(), "{name}");
        }
    }

    #[test]
    fn test_al50_unknown_limit_kinds_are_skipped_not_drift() {
        let body = bytes(json!({
            "limits": [
                {"kind": "monthly_beta", "group": "monthly", "percent": "lots",
                 "resets_at": 17, "scope": {"model": 3}},
                {"kind": "session", "group": "session", "percent": 30.0,
                 "resets_at": "2026-10-24T15:00:00Z", "severity": "normal", "is_active": true}
            ]
        }));
        let reading = read_anthropic(&body).expect("an unknown kind is not drift");
        assert_eq!(reading.variant, BODY_VARIANT_V2);
        let windows: Vec<BodyWindow> = limit_windows(&reading).into_iter().cloned().collect();
        assert_eq!(windows.len(), 1, "{windows:#?}");
        let session = window(&windows, WindowKind::Rolling5h, "");
        assert_close(session.used_percent, 30.0);
        assert_eq!(session.reset_at_ms, rfc3339("2026-10-24T15:00:00Z"));
    }

    #[test]
    fn test_al50_a_known_limits_entry_of_the_wrong_shape_is_drift() {
        let session = |percent: Option<Value>, resets_at: Value| {
            let mut entry = json!({"kind": "session", "resets_at": resets_at});
            if let Some(percent) = percent {
                entry["percent"] = percent;
            }
            entry
        };
        let weekly = json!({"kind": "weekly", "percent": 10.0, "resets_at": null});
        let reset = json!("2026-10-24T15:00:00Z");
        // `(case, limits[], field class, field path)`.
        let cases = [
            (
                "percent missing",
                json!([session(None, reset.clone()), weekly.clone()]),
                "missing_field",
                "limits[].percent",
            ),
            (
                "percent a string",
                json!([session(Some(json!("40")), reset.clone())]),
                "type_mismatch",
                "limits[].percent",
            ),
            (
                "percent 140",
                json!([weekly.clone(), session(Some(json!(140.0)), reset.clone())]),
                "out_of_range",
                "limits[].percent",
            ),
            (
                "resets_at a number",
                json!([session(Some(json!(40.0)), json!(1_792_854_000))]),
                "type_mismatch",
                "limits[].resets_at",
            ),
            (
                "resets_at not ISO 8601",
                json!([session(Some(json!(40.0)), json!("soon"))]),
                "type_mismatch",
                "limits[].resets_at",
            ),
            (
                "two session entries",
                json!([
                    session(Some(json!(40.0)), reset.clone()),
                    session(Some(json!(41.0)), reset.clone())
                ]),
                "out_of_range",
                "limits[].kind",
            ),
            (
                "two weekly entries",
                json!([weekly.clone(), weekly.clone()]),
                "out_of_range",
                "limits[].kind",
            ),
        ];
        for (name, limits, class, path) in cases {
            let body = bytes(json!({"limits": limits}));
            let error = read_anthropic(&body).expect_err(name);
            assert_eq!(
                drift_of(&error),
                (BODY_VARIANT_V2, class, path.to_string()),
                "{name}"
            );
            // Nothing is recorded: the strict parse yields every window or
            // none, the marker included.
            assert!(parse_anthropic_oauth_usage(&body).is_err(), "{name}");
        }
        // Two scoped entries of one model are not two values of an
        // account-wide window: the first is kept, as in `v1`.
        let body = bytes(json!({"limits": [
            {"kind": "weekly_scoped", "percent": 3.0, "resets_at": null,
             "scope": {"model": {"display_name": "Opus"}}},
            {"kind": "weekly_scoped", "percent": 4.0, "resets_at": null,
             "scope": {"model": {"display_name": "Opus"}}}
        ]}));
        let windows = parse_anthropic_oauth_usage(&body).expect("reads");
        assert_eq!(windows.len(), 1);
        assert_close(windows[0].used_percent, 3.0);
    }

    /// The `v1` and `v2` recognisers never both match: a body with
    /// `five_hour` or `seven_day` and a `limits[]` stays `v1` (the mixed
    /// case), and its `limits[]` is read as `v1` reads it.
    #[test]
    fn test_al50_a_body_with_five_hour_and_limits_keeps_the_v1_path() {
        let mut mixed = json!({
            "five_hour": {"utilization": 10.0, "resets_at": "2026-10-24T15:00:00Z"},
            "limits": [
                {"kind": "session", "percent": 99.0, "resets_at": null},
                {"kind": "weekly", "percent": 99.0, "resets_at": null}
            ]
        });
        let reading = read_anthropic(&bytes(mixed.clone())).expect("reads");
        assert_eq!(reading.variant, BODY_VARIANT_V1);
        let windows: Vec<BodyWindow> = limit_windows(&reading).into_iter().cloned().collect();
        // `v1` reads `five_hour`, and from `limits[]` only `weekly_scoped`.
        assert_eq!(windows.len(), 1, "{windows:#?}");
        assert_close(
            window(&windows, WindowKind::Rolling5h, "").used_percent,
            10.0,
        );
        // `seven_day: null` alone is a `v1` anchor too.
        let members = mixed.as_object_mut().expect("an object");
        members.remove("five_hour");
        members.insert("seven_day".into(), Value::Null);
        assert_eq!(
            read_anthropic(&bytes(mixed)).expect("reads").variant,
            BODY_VARIANT_V1
        );
    }
}
