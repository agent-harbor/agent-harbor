// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent wait time from LLM request timing + structured proxy wait durations.
//!
//! Implements `specs/Public/Session-Analytics.md` §"Agent wait time". Wait time
//! is decomposed into three categories:
//!
//! - **model wait** — the LLM request was in flight (start → first useful
//!   response), the time the agent genuinely waited on the model.
//! - **proxy wait** — time the proxy spent recovering transparently (credential
//!   rotation, rate-limit/429 absorb) *inside* the request; this is time the
//!   agent waited that was the proxy's doing, not the model's.
//! - **input wait** — waiting on human/Manager input (derived from the activity
//!   model / feedback lifecycle, not from request timing).
//!
//! The proxy previously exposed only a *response-receipt* timestamp
//! (`received_at_ns`), from which model-wait vs proxy-wait is **not** derivable.
//! The M0 proxy change records the request **start** timestamp and the total
//! **latency**, plus the already-measured credential/rate-limit wait durations
//! as structured data. [`RequestTiming`] is the analytics-side projection of
//! that data, and [`decompose`] splits it into model-wait vs proxy-wait.

use serde::{Deserialize, Serialize};

/// The timing of one captured LLM request, projected from the proxy's
/// `MitmCapture` (M0 fields: `request_started_at_ns`, `latency_ms`,
/// `credential_wait_ms`, `rate_limit_wait_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestTiming {
    /// Wall-clock at request start (ns since epoch).
    pub request_started_at_ns: u64,
    /// Total wall-clock the request was outstanding (start → response), ms.
    pub latency_ms: u64,
    /// Time the proxy spent rotating/refreshing credentials transparently, ms.
    pub credential_wait_ms: u64,
    /// Time the proxy spent absorbing 429/529 throttles (holding + retrying)
    /// transparently, ms.
    pub rate_limit_wait_ms: u64,
}

/// The decomposition of one request's wait time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitBreakdown {
    /// Time attributable to the proxy's transparent recovery (credential +
    /// rate-limit), ms. This is the "proxy wait".
    pub proxy_wait_ms: u64,
    /// Time attributable to waiting on the model itself (total latency minus
    /// the proxy-attributable portion), ms. This is the "model wait".
    pub model_wait_ms: u64,
}

/// Split a request's total latency into proxy-wait and model-wait. Proxy-wait
/// is the sum of the structured credential + rate-limit durations; model-wait
/// is the remainder (saturating, so a mis-measured overlap never underflows).
pub fn decompose(timing: &RequestTiming) -> WaitBreakdown {
    let proxy_wait_ms = timing.credential_wait_ms.saturating_add(timing.rate_limit_wait_ms);
    let model_wait_ms = timing.latency_ms.saturating_sub(proxy_wait_ms);
    WaitBreakdown {
        proxy_wait_ms,
        model_wait_ms,
    }
}

/// Aggregate wait time across many requests, returning (model_wait_ms,
/// proxy_wait_ms) totals.
pub fn totals<'a>(timings: impl IntoIterator<Item = &'a RequestTiming>) -> WaitBreakdown {
    let mut proxy = 0u64;
    let mut model = 0u64;
    for t in timings {
        let b = decompose(t);
        proxy = proxy.saturating_add(b.proxy_wait_ms);
        model = model.saturating_add(b.model_wait_ms);
    }
    WaitBreakdown {
        proxy_wait_ms: proxy,
        model_wait_ms: model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(latency: u64, cred: u64, rate: u64) -> RequestTiming {
        RequestTiming {
            request_started_at_ns: 1_000,
            latency_ms: latency,
            credential_wait_ms: cred,
            rate_limit_wait_ms: rate,
        }
    }

    #[test]
    fn pure_model_wait_when_no_proxy_recovery() {
        let b = decompose(&timing(500, 0, 0));
        assert_eq!(b.proxy_wait_ms, 0);
        assert_eq!(b.model_wait_ms, 500);
    }

    #[test]
    fn proxy_wait_is_subtracted_from_model_wait() {
        // 2000ms total, 300ms credential rotation + 700ms rate-limit absorb.
        let b = decompose(&timing(2000, 300, 700));
        assert_eq!(b.proxy_wait_ms, 1000);
        assert_eq!(b.model_wait_ms, 1000);
    }

    #[test]
    fn derivation_needs_more_than_receipt_timestamp() {
        // Two requests with the *same* response-receipt time but different
        // proxy recovery — the split differs, proving a receipt timestamp
        // alone is insufficient (the point of the deliverable).
        let a = decompose(&timing(1000, 0, 0));
        let c = decompose(&timing(1000, 400, 200));
        assert_ne!(a.model_wait_ms, c.model_wait_ms);
        assert_eq!(c.proxy_wait_ms, 600);
    }

    #[test]
    fn totals_sum_across_requests() {
        let ts = vec![timing(1000, 100, 0), timing(2000, 0, 500)];
        let t = totals(&ts);
        assert_eq!(t.proxy_wait_ms, 600);
        assert_eq!(t.model_wait_ms, 2400);
    }
}
