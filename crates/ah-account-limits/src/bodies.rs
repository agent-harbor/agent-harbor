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
//!   of the currency (cents for USD).
//! * **ChatGPT** `GET https://chatgpt.com/backend-api/wham/usage`
//!   ([`parse_chatgpt_wham_usage`]): `RateLimitStatusPayload` in
//!   `third-party/codex/codex-rs/codex-backend-openapi-models/src/models/`
//!   (`plan_type`, `rate_limit.{primary,secondary}_window.{used_percent,
//!   limit_window_seconds, reset_after_seconds, reset_at}`, `credits`,
//!   `additional_rate_limits[]`), mapped as Codex's backend client maps it
//!   (`rate_limit_snapshots_from_payload` in
//!   `third-party/codex/codex-rs/backend-client/src/client.rs`).
//! * **Gemini Code Assist** `POST https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota`
//!   ([`parse_gemini_retrieve_user_quota`]): `RetrieveUserQuotaResponse`
//!   `{buckets: [{remainingAmount, remainingFraction, resetTime, tokenType,
//!   modelId}]}` in
//!   `third-party/gemini-cli/packages/core/src/code_assist/types.ts`, read as
//!   `refreshUserQuota` in `packages/core/src/config/config.ts` reads it.
//!
//! A body is parsed in memory and only the derived window fields leave this
//! module: no identifier, email or other text of the body is kept (the label
//! of a window is the provider's fixed window name or limit name). A body
//! whose shape is not the one above yields [`UsageBodyError::Drift`] and no
//! window, rather than a guess.

use serde_json::{Map, Value};

use crate::ObservedAccount;
use crate::headers::{
    CODEX_DEFAULT_LIMIT_ID, codex_credits_balance, codex_window_kind_and_scope,
    parse_reset_time_ms, status_from_used_percent,
};
use crate::model::{
    FIVE_HOURS_SECONDS, LimitProvider, LimitSource, ObservationId, ResetBasis, SEVEN_DAYS_SECONDS,
    WindowKind, WindowObservation, WindowStatus, WindowValues,
};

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
}

impl UsageEndpoint {
    /// Every endpoint.
    pub const ALL: &'static [UsageEndpoint] = &[
        UsageEndpoint::AnthropicOauthUsage,
        UsageEndpoint::ChatgptWhamUsage,
        UsageEndpoint::GeminiRetrieveUserQuota,
    ];

    /// The request path, without a query string. It is the window's
    /// `source_detail`.
    pub fn path(self) -> &'static str {
        match self {
            UsageEndpoint::AnthropicOauthUsage => "/api/oauth/usage",
            UsageEndpoint::ChatgptWhamUsage => "/backend-api/wham/usage",
            UsageEndpoint::GeminiRetrieveUserQuota => "/v1internal:retrieveUserQuota",
        }
    }

    /// The request method.
    pub fn method(self) -> &'static str {
        match self {
            UsageEndpoint::AnthropicOauthUsage | UsageEndpoint::ChatgptWhamUsage => "GET",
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
        }
    }

    /// The limit provider whose windows the body states.
    pub fn limit_provider(self) -> LimitProvider {
        match self {
            UsageEndpoint::AnthropicOauthUsage => LimitProvider::Anthropic,
            UsageEndpoint::ChatgptWhamUsage => LimitProvider::OpenAiChatgpt,
            UsageEndpoint::GeminiRetrieveUserQuota => LimitProvider::GoogleCodeAssist,
        }
    }

    /// The surface a [`UsageBodyError::Drift`] names (the collector id of the
    /// spec's `CollectError::Drift { surface }`).
    pub fn surface(self) -> &'static str {
        match self {
            UsageEndpoint::AnthropicOauthUsage => "anthropic.oauth_usage",
            UsageEndpoint::ChatgptWhamUsage => "openai_chatgpt.wham_usage",
            UsageEndpoint::GeminiRetrieveUserQuota => "google_code_assist.retrieve_user_quota",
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
    /// The body is not the shape this module knows: not JSON, a missing
    /// required member, a member of the wrong type, or a value out of range.
    /// The body itself is never part of the error.
    #[error("the {surface} usage body does not have the known shape")]
    Drift {
        /// [`UsageEndpoint::surface`].
        surface: &'static str,
    },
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

/// Parse the body of one `endpoint` response, observed at `now_ms` (the
/// clock relative resets are anchored to). The windows are returned in a
/// deterministic order.
pub fn parse_usage_body(
    endpoint: UsageEndpoint,
    body: &[u8],
    now_ms: i64,
) -> Result<Vec<BodyWindow>, UsageBodyError> {
    match endpoint {
        UsageEndpoint::AnthropicOauthUsage => parse_anthropic_oauth_usage(body),
        UsageEndpoint::ChatgptWhamUsage => parse_chatgpt_wham_usage(body, now_ms),
        UsageEndpoint::GeminiRetrieveUserQuota => parse_gemini_retrieve_user_quota(body),
    }
}

// ---------------------------------------------------------------------------
// Typed reads of a JSON object. A missing member and `null` read as `None`; a
// member of another type is drift.
// ---------------------------------------------------------------------------

/// A JSON object of one endpoint's body, reporting drift as that endpoint.
#[derive(Clone, Copy)]
struct Object<'a> {
    members: &'a Map<String, Value>,
    endpoint: UsageEndpoint,
}

impl<'a> Object<'a> {
    fn root(endpoint: UsageEndpoint, body: &'a Value) -> Result<Self, UsageBodyError> {
        Object::of(endpoint, body)
    }

    fn of(endpoint: UsageEndpoint, value: &'a Value) -> Result<Self, UsageBodyError> {
        match value {
            Value::Object(members) => Ok(Object { members, endpoint }),
            _ => Err(drift(endpoint)),
        }
    }

    fn drift(&self) -> UsageBodyError {
        drift(self.endpoint)
    }

    fn has(&self, key: &str) -> bool {
        self.members.contains_key(key)
    }

    fn value(&self, key: &str) -> Option<&'a Value> {
        self.members.get(key).filter(|value| !value.is_null())
    }

    fn object(&self, key: &str) -> Result<Option<Object<'a>>, UsageBodyError> {
        self.value(key).map(|value| Object::of(self.endpoint, value)).transpose()
    }

    fn array(&self, key: &str) -> Result<Option<&'a Vec<Value>>, UsageBodyError> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::Array(items)) => Ok(Some(items)),
            Some(_) => Err(self.drift()),
        }
    }

    fn number(&self, key: &str) -> Result<Option<f64>, UsageBodyError> {
        match self.value(key) {
            None => Ok(None),
            Some(value) => value
                .as_f64()
                .filter(|number| number.is_finite())
                .map(Some)
                .ok_or_else(|| self.drift()),
        }
    }

    fn string(&self, key: &str) -> Result<Option<&'a str>, UsageBodyError> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.as_str())),
            Some(_) => Err(self.drift()),
        }
    }

    fn bool(&self, key: &str) -> Result<Option<bool>, UsageBodyError> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::Bool(flag)) => Ok(Some(*flag)),
            Some(_) => Err(self.drift()),
        }
    }

    /// A reset time given as an ISO 8601 / RFC 3339 string or as Unix
    /// seconds or milliseconds ([`parse_reset_time_ms`]). An unreadable one
    /// is drift.
    fn reset_time(&self, key: &str) -> Result<Option<i64>, UsageBodyError> {
        match self.value(key) {
            None => Ok(None),
            Some(Value::String(text)) => {
                parse_reset_time_ms(text).map(Some).ok_or_else(|| self.drift())
            }
            Some(Value::Number(number)) => number
                .as_f64()
                .and_then(|seconds| parse_reset_time_ms(&seconds.to_string()))
                .map(Some)
                .ok_or_else(|| self.drift()),
            Some(_) => Err(self.drift()),
        }
    }

    /// A used percentage within `[0, BODY_USED_PERCENT_MAX]`.
    fn used_percent(&self, key: &str) -> Result<Option<f64>, UsageBodyError> {
        let value = self.number(key)?;
        if value.is_some_and(|used| !(0.0..=BODY_USED_PERCENT_MAX).contains(&used)) {
            return Err(self.drift());
        }
        Ok(value)
    }
}

fn drift(endpoint: UsageEndpoint) -> UsageBodyError {
    UsageBodyError::Drift {
        surface: endpoint.surface(),
    }
}

fn json(endpoint: UsageEndpoint, body: &[u8]) -> Result<Value, UsageBodyError> {
    serde_json::from_slice(body).map_err(|_| drift(endpoint))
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
        "opus",
        Some(SEVEN_DAYS_SECONDS),
    ),
    (
        "seven_day_sonnet",
        WindowKind::Weekly,
        "sonnet",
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

/// Parse a `GET /api/oauth/usage` body. The body must be an object with a
/// `five_hour` or a `seven_day` member (either may be `null`).
pub fn parse_anthropic_oauth_usage(body: &[u8]) -> Result<Vec<BodyWindow>, UsageBodyError> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::AnthropicOauthUsage;
    let value = json(ENDPOINT, body)?;
    let root = Object::root(ENDPOINT, &value)?;
    if !root.has("five_hour") && !root.has("seven_day") {
        return Err(root.drift());
    }
    let mut windows = Vec::new();
    let utilization_window = |key: &str,
                              kind: WindowKind,
                              scope: &str,
                              window_seconds: Option<i64>|
     -> Result<Option<BodyWindow>, UsageBodyError> {
        let Some(window) = root.object(key)? else {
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
            label: Some(key.to_string()),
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
        windows.extend(utilization_window(key, *kind, scope, *window_seconds)?);
    }
    // Other weekly windows (`seven_day_oauth_apps`, `seven_day_overage_included`,
    // …), in key order. `seven_day_overage_included` is scoped as the
    // `7d_oi` header window is, so header and body observations merge.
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
        for entry in limits {
            let entry = Object::of(ENDPOINT, entry)?;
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
            let used_percent = entry.used_percent("percent")?.ok_or_else(|| entry.drift())?;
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
        let enabled = extra.bool("is_enabled")?.ok_or_else(|| extra.drift())?;
        if enabled {
            let currency = extra.string("currency")?.unwrap_or("USD").to_ascii_lowercase();
            let used_minor = extra.number("used_credits")?;
            let limit_minor = extra.number("monthly_limit")?;
            if used_minor.is_some_and(|used| used < 0.0) || limit_minor.is_some_and(|l| l < 0.0) {
                return Err(extra.drift());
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
) -> Result<(), UsageBodyError> {
    for slot in ["primary", "secondary"] {
        let Some(window) = details.object(&format!("{slot}_window"))? else {
            continue;
        };
        let used_percent = window.used_percent("used_percent")?.ok_or_else(|| window.drift())?;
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

/// Parse a `GET /backend-api/wham/usage` body. The body must be an object
/// with a `plan_type` string (required by `RateLimitStatusPayload`).
pub fn parse_chatgpt_wham_usage(
    body: &[u8],
    now_ms: i64,
) -> Result<Vec<BodyWindow>, UsageBodyError> {
    const ENDPOINT: UsageEndpoint = UsageEndpoint::ChatgptWhamUsage;
    let value = json(ENDPOINT, body)?;
    let root = Object::root(ENDPOINT, &value)?;
    if root.string("plan_type")?.is_none() {
        return Err(root.drift());
    }
    let mut windows = Vec::new();
    if let Some(details) = root.object("rate_limit")? {
        chatgpt_rate_limit(details, CODEX_DEFAULT_LIMIT_ID, None, now_ms, &mut windows)?;
    }
    // Each additional limit is a limit id of its own: Codex takes
    // `metered_feature` as the snapshot's `limit_id` (the `x-<limit_id>-*`
    // header family) and `limit_name` as its display name.
    if let Some(additional) = root.array("additional_rate_limits")? {
        for entry in additional {
            let entry = Object::of(ENDPOINT, entry)?;
            let (Some(feature), Some(limit_name)) = (
                entry.string("metered_feature")?,
                entry.string("limit_name")?,
            ) else {
                return Err(entry.drift());
            };
            let id = codex_limit_id(feature);
            if id.is_empty() {
                return Err(entry.drift());
            }
            if let Some(details) = entry.object("rate_limit")? {
                chatgpt_rate_limit(details, &id, Some(limit_name), now_ms, &mut windows)?;
            }
        }
    }
    if let Some(credits) = root.object("credits")? {
        let (Some(has_credits), Some(unlimited)) =
            (credits.bool("has_credits")?, credits.bool("unlimited")?)
        else {
            return Err(credits.drift());
        };
        // The balance is a decimal string (`CreditStatusDetails.balance`).
        let balance = credits
            .string("balance")?
            .map(|text| text.trim().parse::<f64>().ok().filter(|v| v.is_finite()).ok_or(()))
            .transpose()
            .map_err(|()| credits.drift())?;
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

// ---------------------------------------------------------------------------
// Gemini Code Assist /v1internal:retrieveUserQuota
// ---------------------------------------------------------------------------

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
    const ENDPOINT: UsageEndpoint = UsageEndpoint::GeminiRetrieveUserQuota;
    let value = json(ENDPOINT, body)?;
    let root = Object::root(ENDPOINT, &value)?;
    let buckets = match root.array("buckets")? {
        Some(buckets) => buckets.as_slice(),
        None if root.members.is_empty() => &[],
        None => return Err(root.drift()),
    };
    let mut windows: Vec<BodyWindow> = Vec::new();
    for bucket in buckets {
        let bucket = Object::of(ENDPOINT, bucket)?;
        let model_id = bucket.string("modelId")?.map(str::trim).filter(|id| !id.is_empty());
        let fraction = bucket.number("remainingFraction")?;
        let token_type = bucket.string("tokenType")?.map(str::trim).filter(|t| !t.is_empty());
        let reset_at_ms = bucket.reset_time("resetTime")?;
        let remaining = bucket
            .string("remainingAmount")?
            .map(|text| text.trim().parse::<i64>().map_err(|_| bucket.drift()))
            .transpose()?;
        let (Some(model_id), Some(fraction)) = (model_id, fraction) else {
            continue;
        };
        if !(0.0..=1.0).contains(&fraction) || remaining.is_some_and(|amount| amount < 0) {
            return Err(bucket.drift());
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
        // No window for null members, the unknown session limit or anything
        // else.
        assert_eq!(anthropic.len(), 7, "{anthropic:#?}");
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

        // A drifted body yields Drift and no window.
        for (endpoint, drifted) in [
            (
                UsageEndpoint::AnthropicOauthUsage,
                json!({"five_hour": {"utilization": "42%", "resets_at": null}}),
            ),
            (
                UsageEndpoint::ChatgptWhamUsage,
                json!({"plan_type": "pro", "rate_limit": {"primary_window": {"used": 37}}}),
            ),
            (
                UsageEndpoint::GeminiRetrieveUserQuota,
                json!({"quota": [{"modelId": "gemini-2.5-pro", "remainingFraction": 0.5}]}),
            ),
        ] {
            assert_eq!(
                endpoint.parse(&bytes(drifted), NOW_MS),
                Err(UsageBodyError::Drift {
                    surface: endpoint.surface()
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
                        surface: endpoint.surface()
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
        for (host, method, target) in [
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

    #[test]
    fn display_names_become_scopes() {
        assert_eq!(scope_from_display_name("Opus"), "opus");
        assert_eq!(scope_from_display_name(" Sonnet 4.5 "), "sonnet_4_5");
        assert_eq!(scope_from_display_name("--"), "");
    }
}
