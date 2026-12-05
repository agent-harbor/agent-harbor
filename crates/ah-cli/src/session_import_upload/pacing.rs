// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pacing the import's requests to the server's per-credential limits
//! (`specs/Fleet-Session-Archive.md` §3, "Request limits of the import
//! routes").
//!
//! The server admits 120 registrations and 12 held lookups a minute per
//! credential and answers a request past that `429 Too Many Requests` with
//! `Retry-After`. [`paced`] sends a request, and on a `429` waits the
//! `Retry-After` (at least [`MIN_RATE_LIMIT_WAIT`] and at most
//! [`MAX_RATE_LIMIT_WAIT`] a wait, [`DEFAULT_RATE_LIMIT_WAIT`] when the
//! answer carries none it can read) and
//! sends it again, at most [`MAX_RATE_LIMITED_RETRIES`] times. So a backfill
//! of more sessions than the limit is paced to it, not failed; a server that
//! keeps refusing ends the request with its `429` after a bounded time
//! (at most 20 minutes), as any refusal ends it. Every wait is logged at
//! `info`, and giving up at `warn`.
//!
//! The `Retry-After` is read by `ah_rest_client`
//! ([`ah_rest_client::herd::retry_after_header`]: delay-seconds or an
//! HTTP-date, RFC 9110 §10.2.3).

use std::future::Future;
use std::time::Duration;

use ah_rest_client::RestClientError;
use ah_rest_client::herd::HubError;
use reqwest::StatusCode;

/// The longest wait for one `429`: the server's window is a minute, so a
/// slot is always free within it; a longer `Retry-After` is read as this.
pub const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);

/// The shortest wait for one `429`. A `Retry-After` of `0`, or an HTTP-date
/// already past (which `retry_after_header` reads as zero), would otherwise
/// send the request straight back and spend every retry within milliseconds,
/// failing the request instead of pacing it. The server this paces never
/// answers less than a second.
pub const MIN_RATE_LIMIT_WAIT: Duration = Duration::from_secs(1);

/// The wait for a `429` whose `Retry-After` is missing or unreadable.
pub const DEFAULT_RATE_LIMIT_WAIT: Duration = Duration::from_secs(5);

/// The most times one request is sent again after a `429`.
pub const MAX_RATE_LIMITED_RETRIES: u32 = 20;

/// The internal test hook that lowers [`MAX_RATE_LIMITED_RETRIES`] (never
/// raises it), so a test reaches the bound without waiting 20 windows.
pub const RATE_LIMIT_RETRIES_TEST_HOOK: &str = "_AH_TEST_IMPORT_RATE_LIMIT_RETRIES";

/// The `429` retries one request may take: [`MAX_RATE_LIMITED_RETRIES`], or
/// fewer when the test hook asks for fewer.
pub fn max_rate_limited_retries() -> u32 {
    std::env::var(RATE_LIMIT_RETRIES_TEST_HOOK)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .map_or(MAX_RATE_LIMITED_RETRIES, |hooked| {
            hooked.min(MAX_RATE_LIMITED_RETRIES)
        })
}

/// The wait before sending a request the server answered `429` again:
/// its `Retry-After`, within [`MIN_RATE_LIMIT_WAIT`] and
/// [`MAX_RATE_LIMIT_WAIT`], else [`DEFAULT_RATE_LIMIT_WAIT`].
pub fn rate_limit_wait(retry_after: Option<Duration>) -> Duration {
    retry_after
        .unwrap_or(DEFAULT_RATE_LIMIT_WAIT)
        .clamp(MIN_RATE_LIMIT_WAIT, MAX_RATE_LIMIT_WAIT)
}

/// Whether the server refused a request for its rate limit.
fn is_rate_limited(error: &RestClientError) -> bool {
    matches!(
        error,
        RestClientError::ServerError { status, .. } if *status == StatusCode::TOO_MANY_REQUESTS
    )
}

/// Send the request `send` makes, waiting out the server's `429` answers
/// (see the module documentation). `route` names the request in the log.
///
/// # Errors
///
/// The request's own error: any refusal other than `429` at once, and the
/// last `429` once [`max_rate_limited_retries`] retries are spent.
pub async fn paced<T, F, Fut>(route: &'static str, mut send: F) -> Result<T, RestClientError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, HubError>>,
{
    let max_retries = max_rate_limited_retries();
    let mut retries = 0u32;
    loop {
        let HubError { error, retry_after } = match send().await {
            Ok(answer) => return Ok(answer),
            Err(failure) => failure,
        };
        if !is_rate_limited(&error) {
            return Err(error);
        }
        if retries >= max_retries {
            tracing::warn!(
                route,
                retries,
                "session import: the server still limits the {route} after {retries} wait(s); \
                 giving up on this request"
            );
            return Err(error);
        }
        retries += 1;
        let wait = rate_limit_wait(retry_after);
        tracing::info!(
            route,
            wait_secs = wait.as_secs_f64(),
            retry = retries,
            max_retries,
            "session import: the server limits the {route}; waiting {:.1} s before retry \
             {retries} of {max_retries}",
            wait.as_secs_f64()
        );
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_is_the_retry_after_bounded() {
        assert_eq!(rate_limit_wait(None), DEFAULT_RATE_LIMIT_WAIT);
        assert_eq!(
            rate_limit_wait(Some(Duration::from_secs(7))),
            Duration::from_secs(7)
        );
        assert_eq!(
            rate_limit_wait(Some(Duration::from_secs(3600))),
            MAX_RATE_LIMIT_WAIT
        );
    }

    /// A `Retry-After` of zero, or an HTTP-date already past, waits the
    /// minimum rather than retrying at once.
    #[test]
    fn a_zero_or_past_retry_after_waits_the_minimum() {
        assert_eq!(rate_limit_wait(Some(Duration::ZERO)), MIN_RATE_LIMIT_WAIT);
        let past = ah_rest_client::herd::parse_retry_after(
            "Wed, 21 Oct 2015 07:28:00 GMT",
            std::time::SystemTime::now(),
        );
        assert_eq!(past, Some(Duration::ZERO), "a past date reads as no wait");
        assert_eq!(rate_limit_wait(past), MIN_RATE_LIMIT_WAIT);
        assert_eq!(
            rate_limit_wait(Some(Duration::from_millis(1500))),
            Duration::from_millis(1500)
        );
    }
}
