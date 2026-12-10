// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent wait time from LLM request timing + structured proxy wait durations.
//!
//! Implements `specs/Session-Analytics.md` §"Agent wait time". Wait time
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
//!
//! **Wall-clock vs request-seconds.** A category's wait is *wall-clock* time:
//! the union of its requests' intervals, so two model requests in flight at
//! once count their overlap once ([`totals`]). The plain sum of the per-request
//! figures is a separate measure, *request-seconds* ([`request_totals`]); the
//! two agree when no requests overlap (spec § "Agent wait time", "Unit").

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

/// One request's wait intervals, `[start, end)` in ns since the Unix epoch.
///
/// The proxy's transparent recovery (credential rotation, 429/529 holds and
/// retries) happens before the upstream attempt that answers, so the proxy
/// interval is the request's first `proxy_wait_ms` and the model interval the
/// rest of its latency. The lengths are exactly [`decompose`]'s figures, so a
/// lone request's wall-clock wait equals its decomposition.
fn wait_intervals_ns(timing: &RequestTiming) -> (Span, Span) {
    let b = decompose(timing);
    let start = timing.request_started_at_ns;
    let proxy_end = start.saturating_add(ms_to_ns(b.proxy_wait_ms));
    let model_start = start.saturating_add(ms_to_ns(b.proxy_wait_ms.min(timing.latency_ms)));
    let model_end = start.saturating_add(ms_to_ns(timing.latency_ms));
    (
        Span {
            start,
            end: proxy_end,
        },
        Span {
            start: model_start,
            end: model_end.max(model_start),
        },
    )
}

/// A half-open `[start, end)` span in ns.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: u64,
    end: u64,
}

fn ms_to_ns(ms: u64) -> u64 {
    ms.saturating_mul(1_000_000)
}

/// Nanoseconds to milliseconds, rounded to the nearest millisecond.
fn ns_to_ms_rounded(ns: u64) -> u64 {
    ns.saturating_add(500_000) / 1_000_000
}

/// The total length of the union of `spans`, ns.
fn union_len_ns(mut spans: Vec<Span>) -> u64 {
    spans.retain(|s| s.end > s.start);
    spans.sort_unstable_by_key(|s| s.start);
    let mut total = 0u64;
    let mut current: Option<Span> = None;
    for span in spans {
        match current.as_mut() {
            Some(open) if span.start <= open.end => open.end = open.end.max(span.end),
            _ => {
                if let Some(done) = current.replace(span) {
                    total = total.saturating_add(done.end - done.start);
                }
            }
        }
    }
    if let Some(done) = current {
        total = total.saturating_add(done.end - done.start);
    }
    total
}

/// Aggregate wall-clock wait across many requests, per category: the length
/// of the union of each category's intervals, ms. Two model requests from 0 s
/// to 10 s and from 5 s to 15 s are 15 s of model wait (spec § "Agent wait
/// time"); their plain sum is [`request_totals`].
///
/// A request whose start was not captured (`request_started_at_ns == 0`, the
/// proxy's legacy paths) cannot be placed in time, so its waits are added as
/// though they overlapped nothing.
pub fn totals<'a>(timings: impl IntoIterator<Item = &'a RequestTiming>) -> WaitBreakdown {
    let mut proxy_spans = Vec::new();
    let mut model_spans = Vec::new();
    let mut unplaced = WaitBreakdown {
        proxy_wait_ms: 0,
        model_wait_ms: 0,
    };
    // Two assumptions place each request's waits in time; the owner accepted
    // both (2026-12-10):
    // 1. The proxy's recovery comes first: its credential and rate-limit waits
    //    open the request, and the model's share is the rest of the latency
    //    ([`wait_intervals_ns`]). Only the order inside one request rests on
    //    this; each category's length per request is exactly [`decompose`]'s.
    // 2. A request with no captured start cannot be placed, so its waits are
    //    added as though they overlapped nothing (the plain sum, as before).
    for t in timings {
        if t.request_started_at_ns == 0 {
            let b = decompose(t);
            unplaced.proxy_wait_ms = unplaced.proxy_wait_ms.saturating_add(b.proxy_wait_ms);
            unplaced.model_wait_ms = unplaced.model_wait_ms.saturating_add(b.model_wait_ms);
            continue;
        }
        let (proxy, model) = wait_intervals_ns(t);
        proxy_spans.push(proxy);
        model_spans.push(model);
    }
    WaitBreakdown {
        proxy_wait_ms: ns_to_ms_rounded(union_len_ns(proxy_spans))
            .saturating_add(unplaced.proxy_wait_ms),
        model_wait_ms: ns_to_ms_rounded(union_len_ns(model_spans))
            .saturating_add(unplaced.model_wait_ms),
    }
}

/// Aggregate *request-seconds* across many requests, per category: the plain
/// sum of every request's [`decompose`] figures, ms. Overlapping requests
/// count once each, so this is at least [`totals`]; it is the measure of how
/// much request time the session consumed, not of how long it waited.
pub fn request_totals<'a>(timings: impl IntoIterator<Item = &'a RequestTiming>) -> WaitBreakdown {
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
    fn request_totals_sum_across_requests() {
        let ts = vec![timing(1000, 100, 0), timing(2000, 0, 500)];
        let t = request_totals(&ts);
        assert_eq!(t.proxy_wait_ms, 600);
        assert_eq!(t.model_wait_ms, 2400);
    }

    #[test]
    fn totals_take_the_union_of_overlapping_requests() {
        // Both requests start at the same instant. Proxy: [0, 100) and
        // [0, 500) → 500. Model: [100, 1000) and [500, 2000) → [100, 2000).
        let ts = vec![timing(1000, 100, 0), timing(2000, 0, 500)];
        let t = totals(&ts);
        assert_eq!(t.proxy_wait_ms, 500);
        assert_eq!(t.model_wait_ms, 1900);
    }

    fn at(start_ms: u64, latency: u64, cred: u64, rate: u64) -> RequestTiming {
        RequestTiming {
            request_started_at_ns: 1_700_000_000_000_000_000 + start_ms * 1_000_000,
            ..timing(latency, cred, rate)
        }
    }

    #[test]
    fn disjoint_requests_union_equals_request_sum() {
        let ts = vec![at(0, 1000, 200, 0), at(5000, 3000, 0, 1000)];
        assert_eq!(totals(&ts), request_totals(&ts));
        assert_eq!(totals(&ts).model_wait_ms, 2800);
        assert_eq!(totals(&ts).proxy_wait_ms, 1200);
    }

    #[test]
    fn touching_requests_do_not_double_count_or_drop_time() {
        // [0, 1000) then [1000, 2000): one continuous 2 s wait.
        let ts = vec![at(0, 1000, 0, 0), at(1000, 1000, 0, 0)];
        assert_eq!(totals(&ts).model_wait_ms, 2000);
    }

    #[test]
    fn a_request_inside_another_adds_nothing() {
        let ts = vec![at(0, 10_000, 0, 0), at(2000, 3000, 0, 0)];
        assert_eq!(totals(&ts).model_wait_ms, 10_000);
        assert_eq!(request_totals(&ts).model_wait_ms, 13_000);
    }

    #[test]
    fn proxy_recovery_of_one_request_overlaps_model_wait_of_another() {
        // A: model [0, 4000). B: proxy [1000, 3000), model [3000, 6000).
        // Each category is unioned on its own: proxy [1000, 3000) = 2000;
        // model [0, 4000) ∪ [3000, 6000) = [0, 6000) = 6000, against 7000
        // request-seconds.
        let ts = vec![at(0, 4000, 0, 0), at(1000, 5000, 2000, 0)];
        let t = totals(&ts);
        assert_eq!(t.proxy_wait_ms, 2000);
        assert_eq!(t.model_wait_ms, 6000);
        assert_eq!(request_totals(&ts).model_wait_ms, 7000);
    }

    #[test]
    fn mis_measured_proxy_wait_longer_than_latency_never_underflows() {
        let ts = vec![at(0, 500, 400, 400)];
        assert_eq!(totals(&ts), decompose(&ts[0]));
        assert_eq!(totals(&ts).model_wait_ms, 0);
        assert_eq!(totals(&ts).proxy_wait_ms, 800);
    }

    #[test]
    fn requests_without_a_captured_start_are_added_unplaced() {
        let unplaced = RequestTiming {
            request_started_at_ns: 0,
            ..timing(1000, 0, 0)
        };
        let ts = vec![unplaced, unplaced, at(0, 1000, 0, 0)];
        assert_eq!(totals(&ts).model_wait_ms, 3000);
    }

    #[test]
    fn no_requests_no_wait() {
        let none: Vec<RequestTiming> = Vec::new();
        assert_eq!(totals(&none), request_totals(&none));
        assert_eq!(totals(&none).model_wait_ms, 0);
    }
}
