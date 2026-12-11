// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified rate/usage-limit reset extraction (`RAR-AREQ8`, milestone `RAR5`).
//!
//! When a session's account hits a limit, the automated credential switcher
//! decides between **waiting the limit out** on the same account (keeping its
//! warm prompt cache) and **switching** to a permitted alternate. That decision
//! needs one number: how long until the account is usable again,
//! $\Delta t = t_{\text{reset}} - t_{\text{now}}$. Providers report
//! $t_{\text{reset}}$ in several shapes, per window, and a 5-hour session limit
//! and a 7-day weekly limit carry the same kind of reset timestamp, so this
//! module extracts it **uniformly regardless of the window**
//! (`specs/Credentials-Management.md` § "Extracting the Limit Reset Timestamp
//! Across Session and Weekly Windows"):
//!
//! - **Anthropic** unified limits (Claude subscriptions):
//!   `anthropic-ratelimit-unified-<window>-status` / `-<window>-reset` (Unix
//!   seconds) for every window (`5h`, `7d`, `7d_oi`, `overage`, model-specific
//!   windows). A window counts when its status is `rejected`, or, for the four
//!   windows Claude Code reads, when it states no status and its
//!   `-utilization` is at 1 or above; when several count, the account is
//!   usable again only after the **latest** reset. The aggregate
//!   `anthropic-ratelimit-unified-status` / `-reset` pair stands in for the
//!   window its `-representative-claim` names when that window has no
//!   headers of its own. API-key tier limits report
//!   `anthropic-ratelimit-{requests,tokens,input-tokens,output-tokens}-reset`
//!   (RFC 3339) with a `-remaining` counter; an exhausted counter's reset counts.
//!   <https://docs.anthropic.com/en/api/rate-limits#response-headers>
//! - **OpenAI / Codex** (ChatGPT backend): `x-codex-primary-used-percent` /
//!   `x-codex-primary-reset-after-seconds` (the 5-hour window) and the
//!   `x-codex-secondary-*` pair (the weekly window), with `-window-minutes`
//!   and `-reset-at` when present, and the same pairs of every other
//!   `x-<limit_id>-*` family (model-specific limits, like the Anthropic
//!   model-specific windows); a window at or above 100 % is exhausted. The
//!   structured 429 body
//!   (`{"error": {"type": "usage_limit_reached", "resets_at": …,
//!   "resets_in_seconds": …}}`) and the API's `x-ratelimit-reset-{requests,tokens}`
//!   durations (`6m0s`) are the other sources.
//!   <https://platform.openai.com/docs/guides/rate-limits#rate-limits-in-headers>
//! - **`Retry-After`** (RFC 9110 §10.2.3, seconds or HTTP-date) on a 429 that
//!   is a usage limit.
//! - **Cached telemetry**: [`RateLimitInfo::reset_at`] recorded for the account
//!   (`HealthTelemetry::rate_limits`), when the response carries nothing.
//!
//! The window headers are read through the one header table,
//! [`ah_account_limits::headers::parse_limit_headers`], which the proxy's
//! passive limit recorder runs on every response
//! (`specs/Account-Limits-Dashboard.md` § "Rank 1: passive recording in the
//! proxy"). A window is exhausted exactly when that table reads it as
//! `limited` with a reset time, so the switcher and the recorder agree.
//!
//! The classification also separates the faults that must **not** be waited
//! out on the account's limit: a capacity **overload** (HTTP 529, 503, or an
//! overload-shaped 429) is a short server-side backoff on the same account, and
//! a **401/403** authentication or account failure has no reset time at all.

use std::collections::HashMap;
use std::time::Duration;

use ah_account_limits::headers::{HeaderWindow, parse_limit_headers, parse_reset_time_ms};
use ah_account_limits::{LimitProvider, WindowKind, WindowStatus};
use chrono::{DateTime, Utc};

use crate::types::RateLimitInfo;

/// A rate/usage-limit window.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LimitWindow {
    /// The rolling 5-hour session window (Anthropic `5h`, Codex primary).
    FiveHour,
    /// The 7-day weekly window (Anthropic `7d`, Codex secondary).
    SevenDay,
    /// Any other provider window, by its provider label (`7d_opus`,
    /// `requests`, `tokens`, …).
    Other(String),
}

impl LimitWindow {
    /// The stable label (`5h`, `7d`, or the provider's own label), as carried
    /// by `SessionWaitingForRateLimitReset.limit_window`.
    pub fn label(&self) -> &str {
        match self {
            Self::FiveHour => "5h",
            Self::SevenDay => "7d",
            Self::Other(label) => label,
        }
    }
}

/// One exhausted window and its reset time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExhaustedWindow {
    /// The window.
    pub window: LimitWindow,
    /// When it resets, Unix milliseconds.
    pub reset_at_ms: u64,
}

/// Where a reset timestamp was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetSource {
    /// Window-specific rate-limit headers (Anthropic unified, Codex
    /// primary/secondary, API request/token counters).
    WindowHeaders,
    /// The structured 429 body (`resets_at` / `resets_in_seconds`).
    Body,
    /// The `Retry-After` header.
    RetryAfter,
    /// The account's cached `HealthTelemetry::rate_limits.reset_at`.
    CachedTelemetry,
}

/// A time-bounded limit: the account is usable again at `reset_at_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitReset {
    /// $t_{\text{reset}}$: the latest reset among the exhausted windows, Unix
    /// milliseconds.
    pub reset_at_ms: u64,
    /// The exhausted windows (empty when the source names no window).
    pub exhausted: Vec<ExhaustedWindow>,
    /// Where the reset was read from.
    pub source: ResetSource,
}

impl LimitReset {
    /// $\Delta t = t_{\text{reset}} - t_{\text{now}}$ (zero when the reset is
    /// already past).
    pub fn wait_from(&self, now_ms: u64) -> Duration {
        Duration::from_millis(self.reset_at_ms.saturating_sub(now_ms))
    }

    /// The label of the window that determines $t_{\text{reset}}$ (the one
    /// with the latest reset), when known.
    pub fn limiting_window(&self) -> Option<&LimitWindow> {
        self.exhausted
            .iter()
            .max_by_key(|window| window.reset_at_ms)
            .map(|window| &window.window)
    }

    fn from_windows(exhausted: Vec<ExhaustedWindow>, source: ResetSource) -> Option<Self> {
        let reset_at_ms = exhausted.iter().map(|window| window.reset_at_ms).max()?;
        Some(Self {
            reset_at_ms,
            exhausted,
            source,
        })
    }
}

/// The class of an upstream fault, as the credential switcher sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamFault {
    /// A rate/usage limit with a known reset time: wait it out or switch,
    /// depending on $\Delta t$ (`RAR-AREQ8`).
    TimeBoundedLimit(LimitReset),
    /// A rate/usage limit (HTTP 429) whose reset time is unknown: switch when a
    /// permitted alternate exists, otherwise fail closed.
    LimitWithoutReset,
    /// A capacity overload (HTTP 529, 503, or an overload-shaped 429): a short
    /// server-side backoff on the same account, never an account limit.
    Overload {
        /// The server's `Retry-After` hint.
        retry_after: Option<Duration>,
    },
    /// A 401 or account-level 403: the credential failed and has no reset time.
    AuthFailure {
        /// The HTTP status.
        status: u16,
    },
    /// Anything else (not a limit, overload or credential fault).
    Other,
}

/// Body phrases that mark a 429 as an **account** usage/quota limit rather
/// than a fleet-wide capacity throttle.
const USAGE_LIMIT_BODY_MARKERS: &[&str] = &[
    "usage_limit_reached",
    "usage limit",
    "quota",
    "requests per day",
    "requests per minute",
    "tokens per day",
    "tokens per minute",
    "monthly limit",
    "weekly limit",
    "session limit",
    "token usage limit",
];

/// Body phrases of a capacity overload (Anthropic `overloaded_error`, the
/// fleet throttle observed in production Claude Code sessions).
const OVERLOAD_BODY_MARKERS: &[&str] = &[
    "overloaded_error",
    "overloaded",
    "server is temporarily limiting requests",
];

/// Whether an upstream answer's `body` names a capacity overload (one of
/// [`OVERLOAD_BODY_MARKERS`], case-insensitively). The proxy reads it to tell
/// an absorbed overload from an absorbed rate limit.
pub fn body_names_overload(body: &str) -> bool {
    names_overload_lowercase(&body.to_ascii_lowercase())
}

/// [`body_names_overload`] of a body already in lower case.
fn names_overload_lowercase(lower_body: &str) -> bool {
    OVERLOAD_BODY_MARKERS.iter().any(|marker| lower_body.contains(marker))
}

/// Body phrases that make a 403 an account-level credential failure (the
/// account is suspended, out of credit or not subscribed) rather than a
/// request-level permission error.
const ACCOUNT_403_BODY_MARKERS: &[&str] =
    &["quota", "suspended", "disabled", "billing", "subscription"];

/// Classify an upstream error response.
///
/// `headers` are the response headers (names compared case-insensitively),
/// `body` the response body, `now_ms` the current Unix time in milliseconds
/// (relative resets — `Retry-After: 120`, `resets_in_seconds` — are anchored to
/// it), and `cached` the account's cached rate-limit telemetry, consulted only
/// when the response itself carries no reset.
pub fn classify_upstream_fault(
    status: u16,
    headers: &HashMap<String, String>,
    body: &str,
    now_ms: u64,
    cached: Option<&RateLimitInfo>,
) -> UpstreamFault {
    let headers = LowercaseHeaders::new(headers);
    let lower_body = body.to_ascii_lowercase();
    match status {
        401 => UpstreamFault::AuthFailure { status },
        403 => {
            // The organization refusal names none of the markers, and is an
            // account-level failure all the same.
            if ACCOUNT_403_BODY_MARKERS.iter().any(|marker| lower_body.contains(marker))
                || crate::account_health::is_organization_refusal(status, body.as_bytes())
            {
                UpstreamFault::AuthFailure { status }
            } else {
                UpstreamFault::Other
            }
        }
        529 | 503 => UpstreamFault::Overload {
            retry_after: retry_after(&headers, now_ms),
        },
        429 => classify_429(&headers, body, &lower_body, now_ms, cached),
        _ => UpstreamFault::Other,
    }
}

fn classify_429(
    headers: &LowercaseHeaders<'_>,
    body: &str,
    lower_body: &str,
    now_ms: u64,
    cached: Option<&RateLimitInfo>,
) -> UpstreamFault {
    // A window the provider reports as exhausted is an account limit whatever
    // the body says.
    if let Some(reset) = window_header_reset(headers, now_ms) {
        return UpstreamFault::TimeBoundedLimit(reset);
    }
    if let Some(reset) = body_reset(body, now_ms) {
        return UpstreamFault::TimeBoundedLimit(reset);
    }
    let usage_limit = USAGE_LIMIT_BODY_MARKERS.iter().any(|marker| lower_body.contains(marker));
    let overload = names_overload_lowercase(lower_body);
    let retry_after = retry_after(headers, now_ms);
    if overload && !usage_limit {
        return UpstreamFault::Overload { retry_after };
    }
    if usage_limit {
        if let Some(wait) = retry_after {
            return UpstreamFault::TimeBoundedLimit(LimitReset {
                reset_at_ms: now_ms.saturating_add(duration_ms(wait)),
                exhausted: Vec::new(),
                source: ResetSource::RetryAfter,
            });
        }
        if let Some(reset) = cached_reset(cached, now_ms) {
            return UpstreamFault::TimeBoundedLimit(reset);
        }
        return UpstreamFault::LimitWithoutReset;
    }
    // A bare 429 with `Retry-After` and no account-limit signal is the fleet
    // capacity throttle the proxy already holds through (`overload_retry_wait`).
    if retry_after.is_some() {
        return UpstreamFault::Overload { retry_after };
    }
    match cached_reset(cached, now_ms) {
        Some(reset) => UpstreamFault::TimeBoundedLimit(reset),
        None => UpstreamFault::LimitWithoutReset,
    }
}

/// Header lookup by lowercase name.
struct LowercaseHeaders<'a> {
    by_name: HashMap<String, &'a str>,
}

impl<'a> LowercaseHeaders<'a> {
    fn new(headers: &'a HashMap<String, String>) -> Self {
        Self {
            by_name: headers
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value.trim()))
                .collect(),
        }
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.by_name.get(name).copied().filter(|value| !value.is_empty())
    }
}

/// The latest reset among every window the headers report exhausted.
///
/// The windows come from the one header table,
/// [`ah_account_limits::headers::parse_limit_headers`], which the proxy's
/// passive limit recorder also runs: a window is exhausted exactly when that
/// table reads it as `limited` with a reset time ([`exhausted_windows`]).
fn window_header_reset(headers: &LowercaseHeaders<'_>, now_ms: u64) -> Option<LimitReset> {
    let now_ms = i64::try_from(now_ms).unwrap_or(i64::MAX);
    let windows = parse_limit_headers(LimitProvider::Unknown, headers.by_name.iter(), now_ms);
    LimitReset::from_windows(exhausted_windows(&windows), ResetSource::WindowHeaders)
}

/// The exhausted windows among parsed limit-header windows: those whose
/// status is `limited` and that carry a reset time (an exhausted window
/// without one has no $t_{\text{reset}}$ to wait for).
///
/// The account-wide `rolling_5h` and `weekly` windows are
/// [`LimitWindow::FiveHour`] and [`LimitWindow::SevenDay`]; every other
/// window is labelled by its provider name (`7d_oi`, `requests`, …).
///
/// An `overage` window counts only when no plan window is exhausted: extra
/// usage is an alternative to the plan, so with a plan window spent the
/// account is usable again when that window resets, not when a rejected
/// overage resets at the start of next month
/// (`ah_account_limits::is_plan_limit`; AL-INVALID-FIX).
fn exhausted_windows(windows: &[HeaderWindow]) -> Vec<ExhaustedWindow> {
    let spent = |window: &&HeaderWindow| {
        window.status == WindowStatus::Limited && window.reset_at_ms.is_some()
    };
    let plan_spent = windows
        .iter()
        .filter(spent)
        .any(|window| window.window_kind != WindowKind::Overage);
    windows
        .iter()
        .filter(|window| window.status == WindowStatus::Limited)
        .filter(|window| !(plan_spent && window.window_kind == WindowKind::Overage))
        .filter_map(|window| {
            let reset_at_ms = u64::try_from(window.reset_at_ms?).ok()?;
            let limit_window = match (window.window_kind, window.scope.as_str()) {
                (WindowKind::Rolling5h, "") => LimitWindow::FiveHour,
                (WindowKind::Weekly, "") => LimitWindow::SevenDay,
                _ => LimitWindow::Other(window.header_window.clone()),
            };
            Some(ExhaustedWindow {
                window: limit_window,
                reset_at_ms,
            })
        })
        .collect()
}

/// `resets_at` (Unix seconds) / `resets_in_seconds` / `retry_after` in a JSON
/// 429 body, at the top level or under `error`.
fn body_reset(body: &str, now_ms: u64) -> Option<LimitReset> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let candidates = [Some(&value), value.get("error")];
    for object in candidates.into_iter().flatten() {
        let reset_at_ms = object.get("resets_at").and_then(json_epoch_ms).or_else(|| {
            object
                .get("resets_in_seconds")
                .or_else(|| object.get("retry_after"))
                .and_then(serde_json::Value::as_f64)
                .filter(|secs| secs.is_finite() && *secs >= 0.0)
                .map(|secs| now_ms.saturating_add((secs * 1000.0) as u64))
        });
        if let Some(reset_at_ms) = reset_at_ms {
            return Some(LimitReset {
                reset_at_ms,
                exhausted: Vec::new(),
                source: ResetSource::Body,
            });
        }
    }
    None
}

fn cached_reset(cached: Option<&RateLimitInfo>, now_ms: u64) -> Option<LimitReset> {
    let reset_at = cached?.reset_at?;
    let reset_at_ms = u64::try_from(reset_at.timestamp_millis()).ok()?;
    // A cached reset that has already passed says nothing about this fault.
    (reset_at_ms > now_ms).then_some(LimitReset {
        reset_at_ms,
        exhausted: Vec::new(),
        source: ResetSource::CachedTelemetry,
    })
}

/// `Retry-After` as seconds or an HTTP-date (RFC 9110 §10.2.3).
fn retry_after(headers: &LowercaseHeaders<'_>, now_ms: u64) -> Option<Duration> {
    let value = headers.get("retry-after")?;
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let at = DateTime::parse_from_rfc2822(value).ok()?.with_timezone(&Utc);
    let at_ms = u64::try_from(at.timestamp_millis()).ok()?;
    Some(Duration::from_millis(at_ms.saturating_sub(now_ms)))
}

/// Unix seconds (integer or fractional), Unix milliseconds (13+ digits) or an
/// RFC 3339 timestamp, as Unix milliseconds (the header table's parser).
fn parse_epoch_or_rfc3339_ms(value: &str) -> Option<u64> {
    u64::try_from(parse_reset_time_ms(value)?).ok()
}

fn json_epoch_ms(value: &serde_json::Value) -> Option<u64> {
    match value {
        serde_json::Value::Number(number) => parse_epoch_or_rfc3339_ms(&number.to_string()),
        serde_json::Value::String(text) => parse_epoch_or_rfc3339_ms(text),
        _ => None,
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: u64 = 1_760_000_000_000;

    fn headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn secs(offset: u64) -> String {
        (NOW_MS / 1000 + offset).to_string()
    }

    fn reset_of(fault: UpstreamFault) -> LimitReset {
        match fault {
            UpstreamFault::TimeBoundedLimit(reset) => reset,
            other => panic!("expected a time-bounded limit, got {other:?}"),
        }
    }

    #[test]
    fn anthropic_rejected_window_is_used_and_allowed_window_ignored() {
        // 5h rejected (reset in 8 min), 7d allowed (reset in 3 days): only the
        // rejected window determines t_reset.
        let fault = classify_upstream_fault(
            429,
            &headers(&[
                ("Anthropic-Ratelimit-Unified-5h-Status", "rejected"),
                ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                ("anthropic-ratelimit-unified-7d-reset", &secs(3 * 86_400)),
            ]),
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"limit"}}"#,
            NOW_MS,
            None,
        );
        let reset = reset_of(fault);
        assert_eq!(reset.wait_from(NOW_MS), Duration::from_secs(480));
        assert_eq!(reset.limiting_window(), Some(&LimitWindow::FiveHour));
        assert_eq!(reset.source, ResetSource::WindowHeaders);
    }

    #[test]
    fn both_rejected_windows_take_the_latest_reset() {
        let fault = classify_upstream_fault(
            429,
            &headers(&[
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                ("anthropic-ratelimit-unified-7d-reset", &secs(600)),
            ]),
            "",
            NOW_MS,
            None,
        );
        let reset = reset_of(fault);
        assert_eq!(reset.wait_from(NOW_MS), Duration::from_secs(600));
        assert_eq!(reset.limiting_window(), Some(&LimitWindow::SevenDay));
        assert_eq!(reset.exhausted.len(), 2);
    }

    #[test]
    fn codex_primary_and_secondary_windows() {
        let primary = reset_of(classify_upstream_fault(
            429,
            &headers(&[
                ("x-codex-primary-used-percent", "100.0"),
                ("x-codex-primary-reset-after-seconds", "480"),
                ("x-codex-secondary-used-percent", "42"),
                ("x-codex-secondary-reset-after-seconds", "200000"),
            ]),
            "",
            NOW_MS,
            None,
        ));
        assert_eq!(primary.wait_from(NOW_MS), Duration::from_secs(480));
        assert_eq!(primary.limiting_window(), Some(&LimitWindow::FiveHour));

        let secondary = reset_of(classify_upstream_fault(
            429,
            &headers(&[
                ("x-codex-primary-used-percent", "12"),
                ("x-codex-primary-reset-after-seconds", "60"),
                ("x-codex-secondary-used-percent", "100"),
                ("x-codex-secondary-reset-after-seconds", "600"),
            ]),
            "",
            NOW_MS,
            None,
        ));
        assert_eq!(secondary.wait_from(NOW_MS), Duration::from_secs(600));
        assert_eq!(secondary.limiting_window(), Some(&LimitWindow::SevenDay));
    }

    #[test]
    fn codex_usage_limit_body_and_retry_after() {
        let body = format!(
            r#"{{"error":{{"type":"usage_limit_reached","message":"The usage limit has been reached","resets_at":{}}}}}"#,
            NOW_MS / 1000 + 900
        );
        let reset = reset_of(classify_upstream_fault(
            429,
            &headers(&[]),
            &body,
            NOW_MS,
            None,
        ));
        assert_eq!(reset.wait_from(NOW_MS), Duration::from_secs(900));
        assert_eq!(reset.source, ResetSource::Body);

        let in_seconds = reset_of(classify_upstream_fault(
            429,
            &headers(&[]),
            r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":75}}"#,
            NOW_MS,
            None,
        ));
        assert_eq!(in_seconds.wait_from(NOW_MS), Duration::from_secs(75));

        let retry_after = reset_of(classify_upstream_fault(
            429,
            &headers(&[("retry-after", "120")]),
            r#"{"error":{"message":"You exceeded your current quota"}}"#,
            NOW_MS,
            None,
        ));
        assert_eq!(retry_after.wait_from(NOW_MS), Duration::from_secs(120));
        assert_eq!(retry_after.source, ResetSource::RetryAfter);
    }

    #[test]
    fn api_tier_counters_count_only_when_exhausted() {
        let reset = reset_of(classify_upstream_fault(
            429,
            &headers(&[
                ("x-ratelimit-remaining-requests", "0"),
                ("x-ratelimit-reset-requests", "6m0s"),
                ("x-ratelimit-remaining-tokens", "1000"),
                ("x-ratelimit-reset-tokens", "1h"),
            ]),
            "",
            NOW_MS,
            None,
        ));
        assert_eq!(reset.wait_from(NOW_MS), Duration::from_secs(360));

        let at = DateTime::<Utc>::from_timestamp_millis((NOW_MS + 90_000) as i64)
            .expect("timestamp")
            .to_rfc3339();
        let anthropic = reset_of(classify_upstream_fault(
            429,
            &headers(&[
                ("anthropic-ratelimit-tokens-remaining", "0"),
                ("anthropic-ratelimit-tokens-reset", &at),
            ]),
            "",
            NOW_MS,
            None,
        ));
        assert_eq!(anthropic.wait_from(NOW_MS), Duration::from_secs(90));
    }

    #[test]
    fn overload_and_auth_faults_are_not_limits() {
        assert_eq!(
            classify_upstream_fault(529, &headers(&[("retry-after", "5")]), "", NOW_MS, None),
            UpstreamFault::Overload {
                retry_after: Some(Duration::from_secs(5))
            }
        );
        assert_eq!(
            classify_upstream_fault(
                429,
                &headers(&[]),
                r#"{"error":{"type":"overloaded_error","message":"Overloaded"}}"#,
                NOW_MS,
                None
            ),
            UpstreamFault::Overload { retry_after: None }
        );
        // A bare capacity throttle with Retry-After stays an overload.
        assert_eq!(
            classify_upstream_fault(429, &headers(&[("retry-after", "2")]), "{}", NOW_MS, None),
            UpstreamFault::Overload {
                retry_after: Some(Duration::from_secs(2))
            }
        );
        assert_eq!(
            classify_upstream_fault(401, &headers(&[]), "invalid", NOW_MS, None),
            UpstreamFault::AuthFailure { status: 401 }
        );
        assert_eq!(
            classify_upstream_fault(403, &headers(&[]), "account suspended", NOW_MS, None),
            UpstreamFault::AuthFailure { status: 403 }
        );
        assert_eq!(
            classify_upstream_fault(403, &headers(&[]), "forbidden model", NOW_MS, None),
            UpstreamFault::Other
        );
        // The organization refusal names none of the account-level markers.
        assert_eq!(
            classify_upstream_fault(
                403,
                &headers(&[]),
                r#"{"type":"error","error":{"type":"permission_error","message":"OAuth authentication is currently not allowed for this organization."}}"#,
                NOW_MS,
                None
            ),
            UpstreamFault::AuthFailure { status: 403 }
        );
        assert_eq!(
            classify_upstream_fault(429, &headers(&[]), "quota exceeded", NOW_MS, None),
            UpstreamFault::LimitWithoutReset
        );
    }

    #[test]
    fn cached_telemetry_is_the_fallback() {
        let cached = RateLimitInfo {
            reset_at: DateTime::<Utc>::from_timestamp_millis((NOW_MS + 300_000) as i64),
            ..RateLimitInfo::default()
        };
        let reset = reset_of(classify_upstream_fault(
            429,
            &headers(&[]),
            "quota exceeded",
            NOW_MS,
            Some(&cached),
        ));
        assert_eq!(reset.wait_from(NOW_MS), Duration::from_secs(300));
        assert_eq!(reset.source, ResetSource::CachedTelemetry);

        let stale = RateLimitInfo {
            reset_at: DateTime::<Utc>::from_timestamp_millis((NOW_MS - 1) as i64),
            ..RateLimitInfo::default()
        };
        assert_eq!(
            classify_upstream_fault(429, &headers(&[]), "quota", NOW_MS, Some(&stale)),
            UpstreamFault::LimitWithoutReset
        );
    }

    /// Header fixtures covering every family of the header table, including
    /// the shapes the tests above classify, as `(name, headers)`.
    fn header_fixtures() -> Vec<(&'static str, HashMap<String, String>)> {
        let rfc3339 = |offset_ms: u64| {
            DateTime::<Utc>::from_timestamp_millis((NOW_MS + offset_ms) as i64)
                .expect("timestamp")
                .to_rfc3339()
        };
        vec![
            (
                "unified 5h rejected, 7d allowed",
                headers(&[
                    ("Anthropic-Ratelimit-Unified-5h-Status", "rejected"),
                    ("anthropic-ratelimit-unified-5h-utilization", "1.0"),
                    ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
                    ("anthropic-ratelimit-unified-7d-status", "allowed"),
                    ("anthropic-ratelimit-unified-7d-utilization", "0.4"),
                    ("anthropic-ratelimit-unified-7d-reset", &secs(3 * 86_400)),
                ]),
            ),
            (
                "unified 5h and 7d rejected",
                headers(&[
                    ("anthropic-ratelimit-unified-5h-status", "rejected"),
                    ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
                    ("anthropic-ratelimit-unified-7d-status", "rejected"),
                    ("anthropic-ratelimit-unified-7d-reset", &secs(600)),
                ]),
            ),
            (
                "unified 7d_oi and overage rejected, 5h warning",
                headers(&[
                    ("anthropic-ratelimit-unified-5h-status", "allowed_warning"),
                    ("anthropic-ratelimit-unified-5h-utilization", "0.9"),
                    ("anthropic-ratelimit-unified-5h-reset", &secs(100)),
                    ("anthropic-ratelimit-unified-7d_oi-status", "rejected"),
                    ("anthropic-ratelimit-unified-7d_oi-utilization", "1.01"),
                    ("anthropic-ratelimit-unified-7d_oi-reset", &secs(5_000)),
                    ("anthropic-ratelimit-unified-overage-status", "rejected"),
                    ("anthropic-ratelimit-unified-overage-reset", &secs(9_000)),
                ]),
            ),
            (
                // With no plan window spent, a rejected overage is the only
                // reset the response names.
                "unified overage rejected alone",
                headers(&[
                    ("anthropic-ratelimit-unified-5h-status", "allowed"),
                    ("anthropic-ratelimit-unified-5h-utilization", "0.2"),
                    ("anthropic-ratelimit-unified-overage-status", "rejected"),
                    ("anthropic-ratelimit-unified-overage-reset", &secs(9_000)),
                ]),
            ),
            (
                "unified aggregate with a claim",
                headers(&[
                    ("anthropic-ratelimit-unified-status", "rejected"),
                    ("anthropic-ratelimit-unified-reset", &secs(700)),
                    (
                        "anthropic-ratelimit-unified-representative-claim",
                        "five_hour",
                    ),
                ]),
            ),
            (
                "unified aggregate without a claim",
                headers(&[
                    ("anthropic-ratelimit-unified-status", "rejected"),
                    ("anthropic-ratelimit-unified-reset", &secs(700)),
                ]),
            ),
            (
                "unified rejected without a reset",
                headers(&[("anthropic-ratelimit-unified-5h-status", "rejected")]),
            ),
            (
                "unified out-of-range utilization",
                headers(&[
                    ("anthropic-ratelimit-unified-5h-utilization", "72"),
                    ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
                ]),
            ),
            (
                "codex primary exhausted",
                headers(&[
                    ("x-codex-primary-used-percent", "100.0"),
                    ("x-codex-primary-reset-after-seconds", "480"),
                    ("x-codex-secondary-used-percent", "42"),
                    ("x-codex-secondary-reset-after-seconds", "200000"),
                ]),
            ),
            (
                "codex secondary exhausted with lengths and absolute resets",
                headers(&[
                    ("x-codex-primary-used-percent", "12"),
                    ("x-codex-primary-window-minutes", "300"),
                    ("x-codex-primary-reset-at", &secs(60)),
                    ("x-codex-secondary-used-percent", "100"),
                    ("x-codex-secondary-window-minutes", "10080"),
                    ("x-codex-secondary-reset-at", &secs(600)),
                    ("x-codex-credits-has-credits", "false"),
                    ("x-codex-credits-unlimited", "false"),
                ]),
            ),
            (
                "codex non-default limit id exhausted",
                headers(&[
                    ("x-codex-other-primary-used-percent", "100"),
                    ("x-codex-other-primary-window-minutes", "60"),
                    ("x-codex-other-primary-reset-at", &secs(900)),
                    ("x-codex-other-limit-name", "Invented Mini"),
                ]),
            ),
            (
                "openai api requests exhausted",
                headers(&[
                    ("x-ratelimit-remaining-requests", "0"),
                    ("x-ratelimit-reset-requests", "6m0s"),
                    ("x-ratelimit-remaining-tokens", "1000"),
                    ("x-ratelimit-reset-tokens", "1h"),
                ]),
            ),
            (
                "anthropic api tokens exhausted",
                headers(&[
                    ("anthropic-ratelimit-tokens-remaining", "0"),
                    ("anthropic-ratelimit-tokens-reset", &rfc3339(90_000)),
                    ("anthropic-ratelimit-requests-limit", "50"),
                    ("anthropic-ratelimit-requests-remaining", "49"),
                    ("anthropic-ratelimit-requests-reset", &rfc3339(1_000)),
                ]),
            ),
            (
                // Claude Code 2.1.300 also receives the lower-priority
                // allowance headers; a spent allowance refuses no request, so
                // its reset must not lengthen the wait for the 5-hour window.
                "unified slow budget spent beside a rejected 5h",
                headers(&[
                    ("anthropic-ratelimit-unified-5h-status", "rejected"),
                    ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
                    ("anthropic-ratelimit-unified-slow-budget-utilization", "1"),
                    (
                        "anthropic-ratelimit-unified-slow-budget-reset",
                        &secs(86_400),
                    ),
                    (
                        "anthropic-ratelimit-unified-slow-status",
                        "budget_exhausted",
                    ),
                ]),
            ),
            (
                // An explicit rejection survives a utilization in an unknown
                // scale (pre-AL2 behaviour of the classifier).
                "unified rejected with an out-of-range utilization",
                headers(&[
                    ("anthropic-ratelimit-unified-5h-status", "rejected"),
                    ("anthropic-ratelimit-unified-5h-utilization", "100"),
                    ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
                ]),
            ),
            (
                "no limit headers",
                headers(&[("content-type", "text/plain")]),
            ),
        ]
    }

    /// The exhausted windows each [`header_fixtures`] fixture must report,
    /// as `(label, reset_at_ms)`, written out by hand so the shared-table
    /// test below also pins what the table reads, not only that the
    /// classifier and the recorder read it alike.
    fn expected_exhausted(fixture: &str) -> Vec<(String, u64)> {
        let at = |label: &str, offset_secs: u64| (label.to_string(), NOW_MS + offset_secs * 1000);
        let mut expected = match fixture {
            "unified 5h rejected, 7d allowed" => vec![at("5h", 480)],
            "unified 5h and 7d rejected" => vec![at("5h", 480), at("7d", 600)],
            // The plan window decides; the later overage reset is not waited
            // for (AL-INVALID-FIX).
            "unified 7d_oi and overage rejected, 5h warning" => vec![at("7d_oi", 5_000)],
            "unified overage rejected alone" => vec![at("overage", 9_000)],
            "unified aggregate with a claim" => vec![at("5h", 700)],
            "unified aggregate without a claim" => vec![at("unified", 700)],
            "codex primary exhausted" => vec![at("5h", 480)],
            "codex secondary exhausted with lengths and absolute resets" => vec![at("7d", 600)],
            "codex non-default limit id exhausted" => vec![at("codex_other:primary", 900)],
            "openai api requests exhausted" => vec![at("requests", 360)],
            "anthropic api tokens exhausted" => vec![at("tokens", 90)],
            "unified slow budget spent beside a rejected 5h" => vec![at("5h", 480)],
            "unified rejected with an out-of-range utilization" => vec![at("5h", 480)],
            "unified rejected without a reset" | "unified out-of-range utilization" => Vec::new(),
            "no limit headers" => Vec::new(),
            other => panic!("no expectation for fixture {other:?}"),
        };
        expected.sort();
        expected
    }

    fn sorted(mut windows: Vec<ExhaustedWindow>) -> Vec<(String, u64)> {
        let mut pairs: Vec<(String, u64)> = windows
            .drain(..)
            .map(|window| (window.window.label().to_string(), window.reset_at_ms))
            .collect();
        pairs.sort();
        pairs
    }

    /// AL-INVALID-FIX (issue 2026-10-21, a rejected overage read as an
    /// exhausted limit): a 429 whose 5-hour window is spent and whose extra
    /// usage is rejected until the start of next month waits for the 5-hour
    /// reset, not for the month; with no plan window spent, the overage
    /// reset is the one the response names.
    #[test]
    fn a_rejected_overage_beside_a_spent_plan_window_is_not_waited_for() {
        let spent_plan = headers(&[
            ("anthropic-ratelimit-unified-5h-status", "rejected"),
            ("anthropic-ratelimit-unified-5h-reset", &secs(480)),
            ("anthropic-ratelimit-unified-overage-status", "rejected"),
            (
                "anthropic-ratelimit-unified-overage-reset",
                &secs(20 * 86_400),
            ),
        ]);
        let reset = reset_of(classify_upstream_fault(429, &spent_plan, "", NOW_MS, None));
        assert_eq!(reset.reset_at_ms, NOW_MS + 480 * 1000);
        assert_eq!(reset.limiting_window(), Some(&LimitWindow::FiveHour));

        let overage_only = headers(&[
            ("anthropic-ratelimit-unified-5h-status", "allowed"),
            ("anthropic-ratelimit-unified-overage-status", "rejected"),
            ("anthropic-ratelimit-unified-overage-reset", &secs(9_000)),
        ]);
        let reset = reset_of(classify_upstream_fault(
            429,
            &overage_only,
            "",
            NOW_MS,
            None,
        ));
        assert_eq!(reset.reset_at_ms, NOW_MS + 9_000 * 1000);
    }

    /// AL2: the fault classifier and the passive limit recorder read one
    /// header table. For every fixture, the windows `classify_upstream_fault`
    /// reports exhausted on a 429 are exactly the `parse_limit_headers`
    /// windows whose status is `limited` (those with a reset time: an
    /// [`ExhaustedWindow`] is a reset to wait for, so a limited window without
    /// one is in neither list, which the "rejected without a reset" fixture
    /// checks).
    #[test]
    fn test_fault_classifier_and_recorder_share_header_table() {
        let mut fixtures_with_exhausted_windows = 0;
        for (name, fixture) in header_fixtures() {
            let parsed = parse_limit_headers(LimitProvider::Unknown, &fixture, NOW_MS as i64);
            // An overage beside a spent plan window is not waited for, on
            // either side (`ah_account_limits::latest_held_window` skips it on
            // the read side; AL-INVALID-FIX).
            let plan_spent = parsed.iter().any(|window| {
                window.status == WindowStatus::Limited
                    && window.reset_at_ms.is_some()
                    && window.window_kind != WindowKind::Overage
            });
            let recorded_limited: Vec<(String, u64)> = sorted(
                parsed
                    .iter()
                    .filter(|window| window.status == WindowStatus::Limited)
                    .filter(|window| !(plan_spent && window.window_kind == WindowKind::Overage))
                    .filter_map(|window| {
                        Some(ExhaustedWindow {
                            window: match (window.window_kind, window.scope.as_str()) {
                                (WindowKind::Rolling5h, "") => LimitWindow::FiveHour,
                                (WindowKind::Weekly, "") => LimitWindow::SevenDay,
                                _ => LimitWindow::Other(window.header_window.clone()),
                            },
                            reset_at_ms: u64::try_from(window.reset_at_ms?).ok()?,
                        })
                    })
                    .collect(),
            );
            let classified = match classify_upstream_fault(429, &fixture, "", NOW_MS, None) {
                UpstreamFault::TimeBoundedLimit(reset) => {
                    assert_eq!(reset.source, ResetSource::WindowHeaders, "{name}");
                    sorted(reset.exhausted)
                }
                _ => Vec::new(),
            };
            assert_eq!(classified, recorded_limited, "fixture {name:?}");
            assert_eq!(classified, expected_exhausted(name), "fixture {name:?}");
            if !classified.is_empty() {
                fixtures_with_exhausted_windows += 1;
            }
        }
        // Vacuity guard: most fixtures do report exhausted windows, so the
        // equality is not satisfied by two empty lists.
        assert_eq!(fixtures_with_exhausted_windows, 13);

        // The two named windows keep their switcher labels.
        let five_hour = reset_of(classify_upstream_fault(
            429,
            &header_fixtures()[4].1,
            "",
            NOW_MS,
            None,
        ));
        assert_eq!(five_hour.limiting_window(), Some(&LimitWindow::FiveHour));
    }

    /// `body_names_overload` is true exactly when the body names a capacity
    /// overload (`overloaded_error`, "Overloaded", the "Server is temporarily
    /// limiting requests" fleet throttle), compared case-insensitively, and
    /// false for a rate-limit or usage-limit body: the proxy counts that one
    /// as an absorbed rate limit, not an overload.
    #[test]
    fn body_names_overload_only_for_overload_bodies() {
        let log = crate::test_utils::TestLog::new("body_names_overload_only_for_overload_bodies");
        let overloads = [
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            "OVERLOADED",
            "Server Is Temporarily Limiting Requests",
        ];
        for body in overloads {
            log.append(format!("overload body {body:?}"));
            assert!(
                body_names_overload(body),
                "{body:?} names an overload; log: {}",
                log.path().display()
            );
        }
        let limits = [
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"Rate limited"}}"#,
            r#"{"error":{"type":"usage_limit_reached","message":"Usage limit reached"}}"#,
            "",
        ];
        for body in limits {
            log.append(format!("limit body {body:?}"));
            assert!(
                !body_names_overload(body),
                "{body:?} names no overload; log: {}",
                log.path().display()
            );
        }
    }

    /// A bare 429 (no exhausted window, no body reset, no usage-limit or
    /// overload marker) without `Retry-After` is a limit, not a capacity
    /// overload: only an overload-shaped 429, or a bare one *with*
    /// `Retry-After`, is the fleet throttle (`specs/Credentials-Management.md`,
    /// RAR5: "an overload-shaped or bare `Retry-After` 429"). Its reset is
    /// unknown unless the account's cached telemetry holds one still ahead.
    #[test]
    fn a_bare_429_without_retry_after_is_a_limit() {
        let log = crate::test_utils::TestLog::new("a_bare_429_without_retry_after_is_a_limit");
        let bare = classify_upstream_fault(429, &headers(&[]), "{}", NOW_MS, None);
        log.append(format!("bare 429, nothing cached: {bare:?}"));
        assert_eq!(
            bare,
            UpstreamFault::LimitWithoutReset,
            "log: {}",
            log.path().display()
        );

        let cached = RateLimitInfo {
            reset_at: DateTime::<Utc>::from_timestamp_millis((NOW_MS + 1_200_000) as i64),
            ..RateLimitInfo::default()
        };
        let held = classify_upstream_fault(429, &headers(&[]), "{}", NOW_MS, Some(&cached));
        log.append(format!("bare 429, cached reset 20 min ahead: {held:?}"));
        assert_eq!(
            held,
            UpstreamFault::TimeBoundedLimit(LimitReset {
                reset_at_ms: NOW_MS + 1_200_000,
                exhausted: Vec::new(),
                source: ResetSource::CachedTelemetry,
            }),
            "log: {}",
            log.path().display()
        );
    }

    /// AL-INVALID-FIX, the other side: a rejected overage is skipped only
    /// beside a *spent* plan window (`limited`, with a reset). A plan window
    /// that is `allowed` and merely states its next reset, as the unified
    /// headers normally do, is not spent, so the overage's reset is still the
    /// one the response names.
    #[test]
    fn an_allowed_plan_window_keeps_the_overage_reset() {
        let log = crate::test_utils::TestLog::new("an_allowed_plan_window_keeps_the_overage_reset");
        let fault = classify_upstream_fault(
            429,
            &headers(&[
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-reset", &secs(100)),
                ("anthropic-ratelimit-unified-overage-status", "rejected"),
                ("anthropic-ratelimit-unified-overage-reset", &secs(9_000)),
            ]),
            "",
            NOW_MS,
            None,
        );
        log.append(format!(
            "5h allowed with a reset, overage rejected: {fault:?}"
        ));
        let overage_reset_ms = NOW_MS + 9_000 * 1000;
        assert_eq!(
            fault,
            UpstreamFault::TimeBoundedLimit(LimitReset {
                reset_at_ms: overage_reset_ms,
                exhausted: vec![ExhaustedWindow {
                    window: LimitWindow::Other("overage".to_string()),
                    reset_at_ms: overage_reset_ms,
                }],
                source: ResetSource::WindowHeaders,
            }),
            "log: {}",
            log.path().display()
        );
    }

    /// A negative relative reset in the body (`resets_in_seconds: -30`) names
    /// no reset to wait for, as the header table refuses negative resets
    /// (`parse_reset_time_ms`: "Negative or malformed values are `None`"), so
    /// it does not mask the next source: the usage-limit 429's `Retry-After`,
    /// and without one the limit's reset is unknown.
    #[test]
    fn a_negative_body_reset_is_not_a_reset() {
        let log = crate::test_utils::TestLog::new("a_negative_body_reset_is_not_a_reset");
        let body = r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":-30}}"#;
        let retry_after_120 = headers(&[("retry-after", "120")]);
        let fault = classify_upstream_fault(429, &retry_after_120, body, NOW_MS, None);
        log.append(format!(
            "negative resets_in_seconds, Retry-After 120: {fault:?}"
        ));
        assert_eq!(
            fault,
            UpstreamFault::TimeBoundedLimit(LimitReset {
                reset_at_ms: NOW_MS + 120_000,
                exhausted: Vec::new(),
                source: ResetSource::RetryAfter,
            }),
            "log: {}",
            log.path().display()
        );
        let alone = classify_upstream_fault(429, &headers(&[]), body, NOW_MS, None);
        log.append(format!("negative resets_in_seconds alone: {alone:?}"));
        assert_eq!(
            alone,
            UpstreamFault::LimitWithoutReset,
            "log: {}",
            log.path().display()
        );
    }

    /// The cached-telemetry fallback takes a reset only while it is still
    /// ahead of `now_ms` ("a reset still ahead", `specs/Credentials-Management.md`
    /// § "Extracting the Limit Reset Timestamp Across Session and Weekly
    /// Windows"): a reset one millisecond ahead is waited for, one at `now_ms`
    /// has come and says nothing about this fault. Both fallbacks read it so:
    /// a usage-limit body without `Retry-After`, and a bare 429.
    #[test]
    fn a_cached_reset_counts_only_while_ahead() {
        let log = crate::test_utils::TestLog::new("a_cached_reset_counts_only_while_ahead");
        let cached_at = |reset_ms: u64| RateLimitInfo {
            reset_at: DateTime::<Utc>::from_timestamp_millis(reset_ms as i64),
            ..RateLimitInfo::default()
        };
        let (at_now, ahead_1ms) = (cached_at(NOW_MS), cached_at(NOW_MS + 1));
        for body in ["quota exceeded", "{}"] {
            let reached = classify_upstream_fault(429, &headers(&[]), body, NOW_MS, Some(&at_now));
            log.append(format!("body {body:?}, cached reset at now: {reached:?}"));
            assert_eq!(
                reached,
                UpstreamFault::LimitWithoutReset,
                "body {body:?}; log: {}",
                log.path().display()
            );
            let ahead = classify_upstream_fault(429, &headers(&[]), body, NOW_MS, Some(&ahead_1ms));
            log.append(format!("body {body:?}, cached reset 1 ms ahead: {ahead:?}"));
            assert_eq!(
                ahead,
                UpstreamFault::TimeBoundedLimit(LimitReset {
                    reset_at_ms: NOW_MS + 1,
                    exhausted: Vec::new(),
                    source: ResetSource::CachedTelemetry,
                }),
                "body {body:?}; log: {}",
                log.path().display()
            );
        }
    }

    /// A body `resets_at` given as a JSON string is read like a numeric one:
    /// an RFC 3339 timestamp or quoted Unix seconds, through the header
    /// table's parser ("Unix seconds (integer or fractional), Unix
    /// milliseconds (13+ digits) or an RFC 3339 timestamp").
    #[test]
    fn a_string_resets_at_in_the_body_is_read() {
        let log = crate::test_utils::TestLog::new("a_string_resets_at_in_the_body_is_read");
        let rfc3339 = DateTime::<Utc>::from_timestamp_millis((NOW_MS + 600_000) as i64)
            .expect("timestamp")
            .to_rfc3339();
        for resets_at in [rfc3339, secs(600)] {
            let body = format!(
                r#"{{"error":{{"type":"usage_limit_reached","resets_at":"{resets_at}"}}}}"#
            );
            let fault = classify_upstream_fault(429, &headers(&[]), &body, NOW_MS, None);
            log.append(format!("resets_at {resets_at:?}: {fault:?}"));
            assert_eq!(
                fault,
                UpstreamFault::TimeBoundedLimit(LimitReset {
                    reset_at_ms: NOW_MS + 600_000,
                    exhausted: Vec::new(),
                    source: ResetSource::Body,
                }),
                "resets_at {resets_at:?}; log: {}",
                log.path().display()
            );
        }
    }
}
