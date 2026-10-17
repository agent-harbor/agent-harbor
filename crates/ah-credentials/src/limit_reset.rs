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
//!   seconds) for every window (`5h`, `7d`, model-specific weekly windows). Only
//!   windows whose status is `rejected` count; when several are rejected the
//!   account is usable again only after the **latest** reset. The aggregate
//!   `anthropic-ratelimit-unified-status` / `-reset` pair is the fallback when
//!   no per-window header is rejected. API-key tier limits report
//!   `anthropic-ratelimit-{requests,tokens,input-tokens,output-tokens}-reset`
//!   (RFC 3339) with a `-remaining` counter; an exhausted counter's reset counts.
//!   <https://docs.anthropic.com/en/api/rate-limits#response-headers>
//! - **OpenAI / Codex** (ChatGPT backend): `x-codex-primary-used-percent` /
//!   `x-codex-primary-reset-after-seconds` (the 5-hour window) and the
//!   `x-codex-secondary-*` pair (the weekly window); a window at or above 100 %
//!   is exhausted. The structured 429 body
//!   (`{"error": {"type": "usage_limit_reached", "resets_at": …,
//!   "resets_in_seconds": …}}`) and the API's `x-ratelimit-reset-{requests,tokens}`
//!   durations (`6m0s`) are the other sources.
//!   <https://platform.openai.com/docs/guides/rate-limits#rate-limits-in-headers>
//! - **`Retry-After`** (RFC 9110 §10.2.3, seconds or HTTP-date) on a 429 that
//!   is a usage limit.
//! - **Cached telemetry**: [`RateLimitInfo::reset_at`] recorded for the account
//!   (`HealthTelemetry::rate_limits`), when the response carries nothing.
//!
//! The classification also separates the faults that must **not** be waited
//! out on the account's limit: a capacity **overload** (HTTP 529, 503, or an
//! overload-shaped 429) is a short server-side backoff on the same account, and
//! a **401/403** authentication or account failure has no reset time at all.

use std::collections::HashMap;
use std::time::Duration;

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

    fn from_anthropic_label(label: &str) -> Self {
        match label {
            "5h" => Self::FiveHour,
            "7d" => Self::SevenDay,
            other => Self::Other(other.to_string()),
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
            if ACCOUNT_403_BODY_MARKERS.iter().any(|marker| lower_body.contains(marker)) {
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
    let overload = OVERLOAD_BODY_MARKERS.iter().any(|marker| lower_body.contains(marker));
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

    fn names(&self) -> impl Iterator<Item = &str> {
        self.by_name.keys().map(String::as_str)
    }
}

const ANTHROPIC_UNIFIED_PREFIX: &str = "anthropic-ratelimit-unified-";

/// The latest reset among every window the headers report exhausted.
fn window_header_reset(headers: &LowercaseHeaders<'_>, now_ms: u64) -> Option<LimitReset> {
    let mut exhausted = Vec::new();

    // Anthropic unified per-window limits: `<prefix><window>-status: rejected`
    // with `<prefix><window>-reset: <unix seconds>`.
    let mut windows: Vec<&str> = headers
        .names()
        .filter_map(|name| name.strip_prefix(ANTHROPIC_UNIFIED_PREFIX)?.strip_suffix("-status"))
        .collect();
    windows.sort_unstable();
    for window in windows {
        let status = headers.get(&format!("{ANTHROPIC_UNIFIED_PREFIX}{window}-status"));
        if !status.is_some_and(|status| status.eq_ignore_ascii_case("rejected")) {
            continue;
        }
        if let Some(reset_at_ms) = headers
            .get(&format!("{ANTHROPIC_UNIFIED_PREFIX}{window}-reset"))
            .and_then(parse_epoch_or_rfc3339_ms)
        {
            exhausted.push(ExhaustedWindow {
                window: LimitWindow::from_anthropic_label(window),
                reset_at_ms,
            });
        }
    }
    // The aggregate unified status, when no per-window header named the
    // rejected window.
    if exhausted.is_empty()
        && headers
            .get("anthropic-ratelimit-unified-status")
            .is_some_and(|status| status.eq_ignore_ascii_case("rejected"))
    {
        if let Some(reset_at_ms) = headers
            .get("anthropic-ratelimit-unified-reset")
            .and_then(parse_epoch_or_rfc3339_ms)
        {
            let window = match headers.get("anthropic-ratelimit-unified-representative-claim") {
                Some("five_hour") => LimitWindow::FiveHour,
                Some("seven_day") => LimitWindow::SevenDay,
                Some(other) => LimitWindow::Other(other.to_string()),
                None => LimitWindow::Other("unified".to_string()),
            };
            exhausted.push(ExhaustedWindow {
                window,
                reset_at_ms,
            });
        }
    }

    // Codex (ChatGPT backend): primary = 5-hour, secondary = weekly.
    for (prefix, window) in [
        ("x-codex-primary", LimitWindow::FiveHour),
        ("x-codex-secondary", LimitWindow::SevenDay),
    ] {
        let used = headers
            .get(&format!("{prefix}-used-percent"))
            .and_then(|value| value.parse::<f64>().ok());
        if !used.is_some_and(|used| used >= 100.0) {
            continue;
        }
        let reset_at_ms = headers
            .get(&format!("{prefix}-reset-at"))
            .and_then(parse_epoch_or_rfc3339_ms)
            .or_else(|| {
                headers
                    .get(&format!("{prefix}-reset-after-seconds"))
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|secs| secs.is_finite() && *secs >= 0.0)
                    .map(|secs| now_ms.saturating_add((secs * 1000.0) as u64))
            });
        if let Some(reset_at_ms) = reset_at_ms {
            exhausted.push(ExhaustedWindow {
                window,
                reset_at_ms,
            });
        }
    }

    // API-key tier counters: Anthropic RFC 3339 resets, OpenAI duration resets,
    // each counted only when its `-remaining` counter is exhausted.
    for counter in ["requests", "tokens", "input-tokens", "output-tokens"] {
        let remaining = |name: String| headers.get(&name).and_then(|v| v.parse::<u64>().ok());
        if remaining(format!("anthropic-ratelimit-{counter}-remaining")) == Some(0) {
            if let Some(reset_at_ms) = headers
                .get(&format!("anthropic-ratelimit-{counter}-reset"))
                .and_then(parse_epoch_or_rfc3339_ms)
            {
                exhausted.push(ExhaustedWindow {
                    window: LimitWindow::Other(counter.to_string()),
                    reset_at_ms,
                });
            }
        }
        if remaining(format!("x-ratelimit-remaining-{counter}")) == Some(0) {
            if let Some(wait) =
                headers.get(&format!("x-ratelimit-reset-{counter}")).and_then(parse_go_duration)
            {
                exhausted.push(ExhaustedWindow {
                    window: LimitWindow::Other(counter.to_string()),
                    reset_at_ms: now_ms.saturating_add(duration_ms(wait)),
                });
            }
        }
    }

    LimitReset::from_windows(exhausted, ResetSource::WindowHeaders)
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
/// RFC 3339 timestamp, as Unix milliseconds.
fn parse_epoch_or_rfc3339_ms(value: &str) -> Option<u64> {
    if let Ok(number) = value.parse::<f64>() {
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        // Epoch seconds stay below 1e12 until the year 33658; anything larger
        // is already milliseconds.
        return Some(if number >= 1e12 {
            number as u64
        } else {
            (number * 1000.0) as u64
        });
    }
    let at = DateTime::parse_from_rfc3339(value).ok()?;
    u64::try_from(at.timestamp_millis()).ok()
}

fn json_epoch_ms(value: &serde_json::Value) -> Option<u64> {
    match value {
        serde_json::Value::Number(number) => parse_epoch_or_rfc3339_ms(&number.to_string()),
        serde_json::Value::String(text) => parse_epoch_or_rfc3339_ms(text),
        _ => None,
    }
}

/// An OpenAI `x-ratelimit-reset-*` value: a Go-style duration (`1s`, `6m0s`,
/// `1h2m3.5s`, `250ms`).
fn parse_go_duration(value: &str) -> Option<Duration> {
    let mut total = 0f64;
    let mut number = String::new();
    let mut chars = value.chars().peekable();
    let mut any = false;
    while let Some(ch) = chars.next() {
        if ch.is_ascii_digit() || ch == '.' {
            number.push(ch);
            continue;
        }
        let amount: f64 = number.parse().ok()?;
        number.clear();
        let unit_secs = match ch {
            'h' => 3600.0,
            'm' if chars.peek() == Some(&'s') => {
                chars.next();
                0.001
            }
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        total += amount * unit_secs;
        any = true;
    }
    if !number.is_empty() {
        return None;
    }
    (any && total.is_finite() && total >= 0.0).then(|| Duration::from_secs_f64(total))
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

    #[test]
    fn go_durations_parse() {
        assert_eq!(parse_go_duration("1s"), Some(Duration::from_secs(1)));
        assert_eq!(parse_go_duration("6m0s"), Some(Duration::from_secs(360)));
        assert_eq!(parse_go_duration("250ms"), Some(Duration::from_millis(250)));
        assert_eq!(
            parse_go_duration("1h2m3.5s"),
            Some(Duration::from_secs_f64(3723.5))
        );
        assert_eq!(parse_go_duration("12"), None);
        assert_eq!(parse_go_duration("1x"), None);
    }
}
