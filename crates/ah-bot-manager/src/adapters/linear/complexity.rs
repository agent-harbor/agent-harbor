// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear-Channel M3: complexity-budget tracking + throttling.
//!
//! Linear's documented rate-limit model for OAuth clients is:
//!
//! - **5,000 requests per rolling hour** per access token, AND
//! - **2,000,000 complexity points per rolling hour** per access token
//!   (the soft cap that throttles realistic GraphQL workloads first —
//!   a single `issue { comments { nodes { ... } } }` round-trip can
//!   easily run 50-200 points).
//!
//! Both are returned to the client in the `X-RateLimit-*` response
//! header family on every GraphQL response.  The complexity counter is
//! the load-bearing one for AH because our `fetch_thread` shape pulls
//! whole-issue+comment trees; the request counter rarely binds first.
//!
//! ## Design
//!
//! The tracker is a process-local in-memory store keyed by
//! `install_id` (the `chat_org_installs.id` string).  Each install gets
//! a [`ComplexityWindow`] carrying `(points_used, window_start)`; the
//! window resets whenever the elapsed wall-clock crosses
//! [`LinearComplexityTracker::window_hours`].
//!
//! The store is **eventually-consistent on restart**.  After an AH
//! restart the tracker starts at zero for every install; the practical
//! impact is that we may briefly under-throttle until the in-memory
//! window catches up with reality.  This mirrors GitHub-Channel M3's
//! `GitHubPauseState` design — the on-disk DB is the source of truth
//! for the install lifecycle, and the in-memory throttle store is the
//! short-lived working set the webhook fast path consults.
//!
//! ## Thresholds
//!
//! - **80 % alert.**  When [`LinearComplexityTracker::record_request`]
//!   pushes a window past 80 %, the caller flips
//!   `install_metadata.last_error = "rate-limit pressure"`.
//! - **95 % throttle.**  Once the window crosses 95 %, the webhook
//!   handler queues fresh deliveries via
//!   [`LinearThrottleQueue::enqueue`] and returns 200 immediately.  A
//!   background sweeper drains the queue when the window resets.
//! - **60 % alert clear.**  When [`LinearComplexityTracker::current_pct`]
//!   drops below 60 % (which happens at window reset), the caller
//!   clears the `rate-limit pressure` alert.
//!
//! These thresholds are constants here so tests can refer to them
//! symbolically; production wiring lives in
//! [`crate::ConversationalChannel`] / the webhook handler.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Default complexity-points budget per rolling hour, per install.
/// Mirrors Linear's documented 2 M figure (see
/// `https://linear.app/developers/rate-limiting`).  Tests inject
/// smaller budgets via [`LinearComplexityTracker::with_budget`].
pub const DEFAULT_HOURLY_COMPLEXITY_BUDGET: u64 = 2_000_000;

/// Default rolling-window duration in hours.
pub const DEFAULT_WINDOW_HOURS: i64 = 1;

/// Percentage threshold past which the tracker raises the
/// `rate-limit pressure` alert.
pub const ALERT_THRESHOLD_PCT: f64 = 80.0;

/// Percentage threshold below which the tracker clears the
/// `rate-limit pressure` alert.  The hysteresis (60 % clear vs 80 %
/// raise) avoids alert-flapping at boundary loads.
pub const ALERT_CLEAR_THRESHOLD_PCT: f64 = 60.0;

/// Percentage threshold past which the webhook handler queues fresh
/// inbound deliveries (the throttle gate).
pub const THROTTLE_THRESHOLD_PCT: f64 = 95.0;

/// Linear's per-response complexity header.  Production Linear publishes
/// the cumulative usage in this header; tests record into the tracker
/// directly via [`LinearComplexityTracker::record_request`].
pub const COMPLEXITY_USED_HEADER: &str = "x-ratelimit-complexity-used";

/// Linear's per-response complexity-remaining header (informational —
/// the tracker doesn't depend on this).
pub const COMPLEXITY_REMAINING_HEADER: &str = "x-ratelimit-complexity-remaining";

/// Rolling-window state for one install.
#[derive(Debug, Clone, Copy)]
pub struct ComplexityWindow {
    /// Cumulative complexity points consumed in this window.
    pub points_used: u64,
    /// Unix-seconds timestamp the window opened.
    pub window_start: i64,
}

/// Process-local complexity-budget tracker.
///
/// One [`ComplexityWindow`] per `install_id` lives behind a Mutex; the
/// lookup is one `HashMap::get` per webhook delivery so the contention
/// floor is low even at hundreds of concurrent installs.
#[derive(Debug)]
pub struct LinearComplexityTracker {
    /// Rolling-window duration.  Default: [`DEFAULT_WINDOW_HOURS`].
    pub window_hours: i64,
    /// Per-rolling-hour complexity-points budget.  Default:
    /// [`DEFAULT_HOURLY_COMPLEXITY_BUDGET`].
    pub budget: u64,
    per_install: Mutex<HashMap<String, ComplexityWindow>>,
}

impl Default for LinearComplexityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl LinearComplexityTracker {
    /// Construct a tracker with the default budget + window.
    pub fn new() -> Self {
        Self {
            window_hours: DEFAULT_WINDOW_HOURS,
            budget: DEFAULT_HOURLY_COMPLEXITY_BUDGET,
            per_install: Mutex::new(HashMap::new()),
        }
    }

    /// Construct a tracker with a custom budget (tests use small
    /// budgets so the thresholds are easy to drive).
    pub fn with_budget(budget: u64) -> Self {
        Self {
            window_hours: DEFAULT_WINDOW_HOURS,
            budget,
            per_install: Mutex::new(HashMap::new()),
        }
    }

    /// Record `points` worth of GraphQL complexity against `install_id`
    /// at wall-clock `now_unix`.  Resets the window when the elapsed
    /// time crosses [`Self::window_hours`].  Returns the percentage of
    /// the budget consumed *after* the record.
    pub fn record_request_at(&self, install_id: &str, points: u64, now_unix: i64) -> f64 {
        let mut guard = self.per_install.lock().expect("complexity tracker lock");
        let entry = guard.entry(install_id.to_string()).or_insert(ComplexityWindow {
            points_used: 0,
            window_start: now_unix,
        });
        let elapsed_secs = now_unix.saturating_sub(entry.window_start);
        let window_secs = self.window_hours.saturating_mul(3600);
        if elapsed_secs >= window_secs {
            entry.points_used = 0;
            entry.window_start = now_unix;
        }
        entry.points_used = entry.points_used.saturating_add(points);
        let used = entry.points_used as f64;
        let budget = self.budget as f64;
        if budget <= 0.0 {
            0.0
        } else {
            (used / budget) * 100.0
        }
    }

    /// Record using the system clock.
    pub fn record_request(&self, install_id: &str, points: u64) -> f64 {
        self.record_request_at(install_id, points, now_unix())
    }

    /// Current percentage of the budget consumed for `install_id`.
    /// Returns `0.0` for unknown installs and for installs whose window
    /// has elapsed.  Does NOT mutate the window; callers that want the
    /// reset side-effect should call [`Self::record_request_at`] with
    /// `points = 0`.
    pub fn current_pct_at(&self, install_id: &str, now_unix: i64) -> f64 {
        let guard = self.per_install.lock().expect("complexity tracker lock");
        let Some(entry) = guard.get(install_id) else {
            return 0.0;
        };
        let elapsed_secs = now_unix.saturating_sub(entry.window_start);
        let window_secs = self.window_hours.saturating_mul(3600);
        if elapsed_secs >= window_secs {
            return 0.0;
        }
        if self.budget == 0 {
            return 0.0;
        }
        (entry.points_used as f64 / self.budget as f64) * 100.0
    }

    /// [`Self::current_pct_at`] using the system clock.
    pub fn current_pct(&self, install_id: &str) -> f64 {
        self.current_pct_at(install_id, now_unix())
    }

    /// True when the install's window is at or above
    /// [`THROTTLE_THRESHOLD_PCT`] of budget.
    pub fn is_throttled_at(&self, install_id: &str, now_unix: i64) -> bool {
        self.current_pct_at(install_id, now_unix) >= THROTTLE_THRESHOLD_PCT
    }

    /// [`Self::is_throttled_at`] using the system clock.
    pub fn is_throttled(&self, install_id: &str) -> bool {
        self.is_throttled_at(install_id, now_unix())
    }

    /// Test seam: pre-populate the window for `install_id` so tests can
    /// drive the tracker into specific threshold regions without
    /// looping through `record_request`.
    pub fn set_window(&self, install_id: &str, points_used: u64, window_start: i64) {
        let mut guard = self.per_install.lock().expect("complexity tracker lock");
        guard.insert(
            install_id.to_string(),
            ComplexityWindow {
                points_used,
                window_start,
            },
        );
    }

    /// Test seam: clear the window for `install_id` (simulate the
    /// window-reset boundary firing without waiting an hour).
    pub fn reset_window(&self, install_id: &str) {
        let mut guard = self.per_install.lock().expect("complexity tracker lock");
        guard.remove(install_id);
    }

    /// Snapshot of every known install's current pct (test-only
    /// observability).
    pub fn snapshot(&self) -> Vec<(String, f64)> {
        let now = now_unix();
        let guard = self.per_install.lock().expect("complexity tracker lock");
        let mut out: Vec<(String, f64)> = guard
            .iter()
            .map(|(id, w)| {
                let elapsed = now.saturating_sub(w.window_start);
                let window_secs = self.window_hours.saturating_mul(3600);
                let pct = if elapsed >= window_secs || self.budget == 0 {
                    0.0
                } else {
                    (w.points_used as f64 / self.budget as f64) * 100.0
                };
                (id.clone(), pct)
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

// ---------------------------------------------------------------------------
// Throttle queue + delivery shape
// ---------------------------------------------------------------------------

/// One delivery queued behind a throttled install.  Mirrors
/// [`crate::adapters::github::concurrency::QueuedDelivery`] +
/// [`gitlab_inbound::QueuedGitLabDelivery`] in shape so the sweeper has
/// everything it needs to replay the delivery via the regular webhook
/// path.
#[derive(Debug, Clone)]
pub struct QueuedLinearDelivery {
    /// `webhookId` from the original envelope body (Linear-Channel's
    /// idempotency key).
    pub delivery_id: String,
    /// Raw webhook body bytes.  Re-parsed at sweep time.
    pub body: Vec<u8>,
}

/// Process-local FIFO of webhook deliveries deferred while an install
/// is throttled.  Drained by the sweeper once
/// [`LinearComplexityTracker::is_throttled`] flips back to false.
#[derive(Debug, Default)]
pub struct LinearThrottleQueue {
    queues: Mutex<HashMap<String, VecDeque<QueuedLinearDelivery>>>,
}

impl LinearThrottleQueue {
    /// Construct an empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a delivery for `install_id`.  FIFO; sweeper drains in
    /// receive order.
    pub fn enqueue(&self, install_id: &str, delivery: QueuedLinearDelivery) {
        let mut guard = self.queues.lock().expect("linear throttle queue lock");
        guard.entry(install_id.to_string()).or_default().push_back(delivery);
    }

    /// Drain (and clear) the queue for `install_id`.
    pub fn drain(&self, install_id: &str) -> Vec<QueuedLinearDelivery> {
        let mut guard = self.queues.lock().expect("linear throttle queue lock");
        guard
            .remove(install_id)
            .map(|q| q.into_iter().collect::<Vec<_>>())
            .unwrap_or_default()
    }

    /// Queue depth for `install_id` (test-only observability).
    pub fn queue_len(&self, install_id: &str) -> usize {
        let guard = self.queues.lock().expect("linear throttle queue lock");
        guard.get(install_id).map(|q| q.len()).unwrap_or(0)
    }

    /// Snapshot of every install id with at least one queued delivery.
    pub fn known_installs(&self) -> Vec<String> {
        let guard = self.queues.lock().expect("linear throttle queue lock");
        let mut out: Vec<String> =
            guard.iter().filter(|(_, q)| !q.is_empty()).map(|(k, _)| k.clone()).collect();
        out.sort();
        out
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Wall-clock Unix-seconds, infallible (saturates at 0 if the system
/// clock is implausibly behind 1970, which won't happen in production).
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Parse the per-response complexity-used header into `Some(points)`.
/// Returns `None` for missing / non-numeric values so callers can treat
/// the absence as "no measurement" rather than zero.
pub fn parse_complexity_header(headers: &HashMap<String, String>) -> Option<u64> {
    headers.get(COMPLEXITY_USED_HEADER).and_then(|v| v.parse::<u64>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_records_and_resets_after_window() {
        let t = LinearComplexityTracker::with_budget(1_000);
        // Open the window at t=0 with 500 points (50 %).
        let pct = t.record_request_at("i1", 500, 0);
        assert!((49.5..=50.5).contains(&pct));
        assert!((49.5..=50.5).contains(&t.current_pct_at("i1", 0)));
        // 30 minutes later: another 400 (90 %).
        let pct2 = t.record_request_at("i1", 400, 1800);
        assert!((89.5..=90.5).contains(&pct2));
        // 1 h + 1 s later: window resets, 100 points = 10 %.
        let pct3 = t.record_request_at("i1", 100, 3601);
        assert!((9.5..=10.5).contains(&pct3));
    }

    #[test]
    fn current_pct_zero_after_window_elapsed_without_record() {
        let t = LinearComplexityTracker::with_budget(1_000);
        t.set_window("i2", 800, 0);
        assert!(t.current_pct_at("i2", 0) >= 79.0);
        // After window: pct reads as zero (callers calling
        // `record_request_at` get a reset side-effect).
        assert_eq!(t.current_pct_at("i2", 3700), 0.0);
    }

    #[test]
    fn is_throttled_at_95_percent_boundary() {
        let t = LinearComplexityTracker::with_budget(1_000);
        t.set_window("i3", 949, 0);
        assert!(!t.is_throttled_at("i3", 0), "94.9 % is below the 95 % gate");
        t.set_window("i3", 951, 0);
        assert!(t.is_throttled_at("i3", 0), "95.1 % is above the gate");
    }

    #[test]
    fn throttle_queue_fifo() {
        let q = LinearThrottleQueue::new();
        q.enqueue(
            "i4",
            QueuedLinearDelivery {
                delivery_id: "d1".to_string(),
                body: b"{}".to_vec(),
            },
        );
        q.enqueue(
            "i4",
            QueuedLinearDelivery {
                delivery_id: "d2".to_string(),
                body: b"{}".to_vec(),
            },
        );
        assert_eq!(q.queue_len("i4"), 2);
        let drained = q.drain("i4");
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].delivery_id, "d1");
        assert_eq!(drained[1].delivery_id, "d2");
        assert_eq!(q.queue_len("i4"), 0);
    }

    #[test]
    fn parse_complexity_header_handles_missing_and_garbage() {
        let mut h: HashMap<String, String> = HashMap::new();
        assert_eq!(parse_complexity_header(&h), None);
        h.insert(COMPLEXITY_USED_HEADER.to_string(), "12345".to_string());
        assert_eq!(parse_complexity_header(&h), Some(12345));
        h.insert(COMPLEXITY_USED_HEADER.to_string(), "garbage".to_string());
        assert_eq!(parse_complexity_header(&h), None);
    }
}
