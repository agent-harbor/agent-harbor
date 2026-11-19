// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub-Channel M3: per-installation concurrency limiter + per-install
//! pause-state tracking.
//!
//! Production reality: a single AH server may have hundreds of GitHub
//! installations active at once.  Each install's outbound calls go to
//! `api.github.com` (or a GHES base URL) under that install's own
//! 1-hour token + per-install rate-limit bucket.  Without a cap the
//! adapter can fan out an unbounded number of in-flight `reqwest`
//! tasks for a busy install (e.g. a huge automated PR-comment burst),
//! exhausting the local file-descriptor / TLS-connection budget and
//! tripping GitHub's secondary (abuse) rate limit.
//!
//! The limiter is a [`tokio::sync::Semaphore`] per installation id.
//! Each adapter call acquires one permit before the HTTP request and
//! releases it after the response is parsed.  The default cap is 10;
//! `ServerConfig::github_per_install_concurrency` overrides it.
//!
//! ## Long-queue alerts
//!
//! When the wait for a permit exceeds 30 s we log a warning carrying
//! the installation id.  Production wiring routes this to the
//! `chat_org_installs.last_error` column via a callback (the
//! supervisor consumes the alert hook).  M3 ships the hook as a
//! `Box<dyn Fn>` so a follow-up milestone can plug in a DB writer
//! without touching the adapter.
//!
//! ## Pause state (secondary rate-limit handling)
//!
//! When GitHub returns a 403 with `X-RateLimit-Remaining: 0` + a
//! `X-RateLimit-Reset` header, or a 429 with `Retry-After`, the
//! adapter records a pause-until timestamp for the install in
//! [`GitHubPauseState`].  The webhook handler consults this BEFORE
//! attempting to dispatch a new delivery; if the install is paused,
//! the delivery is queued in-memory.  A background sweeper drains the
//! queue once the pause window plus jitter expires.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

/// Default per-installation cap on in-flight HTTP requests.
pub const DEFAULT_PER_INSTALL_CONCURRENCY: usize = 10;

/// Threshold above which a permit-acquire wait triggers a warn log.
pub const LONG_QUEUE_WARN_THRESHOLD: Duration = Duration::from_secs(30);

/// Per-installation in-flight cap.  Clones share the underlying
/// semaphore so multiple adapter handles (or multiple background tasks
/// invoking the same install) consume the same budget.
#[derive(Debug, Clone)]
pub struct GitHubInstallationLimiter {
    /// Numeric installation id this limiter belongs to.
    pub installation_id: u64,
    /// Max in-flight requests this installation may have running at
    /// once.  Defaults to [`DEFAULT_PER_INSTALL_CONCURRENCY`].
    pub max_in_flight: usize,
    semaphore: Arc<Semaphore>,
}

impl GitHubInstallationLimiter {
    /// Construct a limiter with a custom cap.
    pub fn new(installation_id: u64, max_in_flight: usize) -> Self {
        Self {
            installation_id,
            max_in_flight,
            semaphore: Arc::new(Semaphore::new(max_in_flight)),
        }
    }

    /// Acquire one permit for an in-flight request.  Drops the permit
    /// when the returned guard is dropped.  Logs a warn when the
    /// acquire wait exceeds [`LONG_QUEUE_WARN_THRESHOLD`].
    pub async fn acquire(&self) -> LimiterGuard {
        let start = Instant::now();
        // Wait on the semaphore.  We forget the permit at acquire time
        // so its lifetime is tied to the returned guard's Drop impl
        // rather than the original future; this matches the `OwnedSemaphorePermit`
        // ergonomics tokio offers when you want to share the permit
        // between calls.
        let permit = self.semaphore.clone().acquire_owned().await.expect("semaphore not closed");
        let waited = start.elapsed();
        if waited >= LONG_QUEUE_WARN_THRESHOLD {
            tracing::warn!(
                installation_id = self.installation_id,
                waited_ms = waited.as_millis() as u64,
                "github: long queue at concurrency limiter (>= 30s wait)"
            );
        }
        LimiterGuard { _permit: permit }
    }

    /// Snapshot of how many permits are currently issued.  Test-only
    /// observability; production callers should use the tracing
    /// counters.
    pub fn in_flight(&self) -> usize {
        self.max_in_flight - self.semaphore.available_permits()
    }
}

/// Permit held for the lifetime of an in-flight request.  Drop
/// releases the permit back to the semaphore.
pub struct LimiterGuard {
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// Registry of per-installation limiters.  Lazily creates a limiter on
/// first call for each installation id.
#[derive(Debug, Default)]
pub struct GitHubLimiterRegistry {
    max_in_flight: usize,
    inner: Mutex<HashMap<u64, GitHubInstallationLimiter>>,
}

impl GitHubLimiterRegistry {
    /// Construct a registry whose limiters default to `max_in_flight`
    /// permits.
    pub fn new(max_in_flight: usize) -> Self {
        Self {
            max_in_flight,
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// Get or lazily insert the limiter for `installation_id`.
    pub fn get(&self, installation_id: u64) -> GitHubInstallationLimiter {
        let mut inner = self.inner.lock().expect("limiter registry lock");
        inner
            .entry(installation_id)
            .or_insert_with(|| GitHubInstallationLimiter::new(installation_id, self.max_in_flight))
            .clone()
    }

    /// Snapshot of currently-tracked installation ids (test-only).
    pub fn known_installs(&self) -> Vec<u64> {
        let inner = self.inner.lock().expect("limiter registry lock");
        inner.keys().copied().collect()
    }
}

// ---------------------------------------------------------------------------
// Pause-state tracking
// ---------------------------------------------------------------------------

/// One delivery queued behind a paused installation.  Stored verbatim
/// so the sweeper can re-dispatch it without re-deserializing.
#[derive(Debug, Clone)]
pub struct QueuedDelivery {
    /// `X-GitHub-Delivery` header value.  Used for the dedup-table
    /// lookup the sweeper repeats on re-dispatch.
    pub delivery_id: String,
    /// `X-GitHub-Event` header value.
    pub event_type: String,
    /// Raw webhook body bytes.  Re-parsed at sweep time.
    pub body: Vec<u8>,
    /// The `chat_org_installs` id the delivery was queued for. A forge
    /// installation several organizations link is processed once per install
    /// (External-Conversation-Routing.md "Webhook receivers"), so the sweeper
    /// re-dispatches each queued copy through its own install. `None` (a
    /// delivery queued without one) falls back to the installation's install.
    pub install_id: Option<i64>,
}

/// Shared pause-state for all GitHub installs handled by this AH
/// server process.  Mutex-guarded HashMaps; the lookup is one map
/// access per inbound webhook, so a single mutex is fine.
#[derive(Debug, Default)]
pub struct GitHubPauseState {
    paused_until: Mutex<HashMap<u64, i64>>,
    queues: Mutex<HashMap<u64, VecDeque<QueuedDelivery>>>,
}

impl GitHubPauseState {
    /// Construct an empty pause-state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `installation_id` is paused until `until_unix`
    /// (Unix-seconds).  Idempotent — subsequent pause records for the
    /// same install replace the earlier deadline only if it's later.
    pub fn pause_until(&self, installation_id: u64, until_unix: i64) {
        let mut guard = self.paused_until.lock().expect("pause state lock");
        let entry = guard.entry(installation_id).or_insert(0);
        if until_unix > *entry {
            *entry = until_unix;
        }
    }

    /// True when the install is paused as of `now_unix`.
    pub fn is_paused(&self, installation_id: u64, now_unix: i64) -> bool {
        let guard = self.paused_until.lock().expect("pause state lock");
        guard.get(&installation_id).map(|&until| now_unix < until).unwrap_or(false)
    }

    /// Lookup the install's pause deadline (`None` when not paused).
    pub fn paused_until(&self, installation_id: u64) -> Option<i64> {
        let guard = self.paused_until.lock().expect("pause state lock");
        guard.get(&installation_id).copied()
    }

    /// Queue a delivery to retry once the pause window expires.
    pub fn enqueue(&self, installation_id: u64, delivery: QueuedDelivery) {
        let mut queues = self.queues.lock().expect("pause state lock");
        queues.entry(installation_id).or_default().push_back(delivery);
    }

    /// Drain the queue for an install whose pause window has elapsed.
    /// Clears the pause record as a side-effect (the caller is about
    /// to re-dispatch).
    pub fn drain(&self, installation_id: u64) -> Vec<QueuedDelivery> {
        let drained = {
            let mut queues = self.queues.lock().expect("pause state lock");
            queues
                .remove(&installation_id)
                .map(|q| q.into_iter().collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let mut paused = self.paused_until.lock().expect("pause state lock");
        paused.remove(&installation_id);
        drained
    }

    /// Returns the set of installs whose pause window has expired as
    /// of `now_unix`.  Used by the background sweeper.
    pub fn expired(&self, now_unix: i64) -> Vec<u64> {
        let guard = self.paused_until.lock().expect("pause state lock");
        guard
            .iter()
            .filter_map(|(id, until)| if now_unix >= *until { Some(*id) } else { None })
            .collect()
    }

    /// End an install's pause window immediately, without touching its
    /// queue.
    ///
    /// Tests that have to observe the resume direction otherwise have to sleep
    /// until a wall-clock deadline passes, and a pause deadline is whole-second
    /// Unix time: how far away it is depends on where in the current second the
    /// 403 landed, so every fixed sleep is either too short or too long. Moving
    /// the deadline into the past makes the window elapse on demand, and the
    /// sweeper still decides what to do about it through its own
    /// [`Self::expired`] check — nothing here bypasses the resume path, it only
    /// removes the wall clock from it.
    ///
    /// Deliberately distinct from [`Self::drain`], which also empties the queue
    /// and so cannot be used to let a sweeper find the queued deliveries.
    pub fn expire_pause_now(&self, installation_id: u64) {
        let mut guard = self.paused_until.lock().expect("pause state lock");
        if let Some(entry) = guard.get_mut(&installation_id) {
            *entry = i64::MIN;
        }
    }

    /// Snapshot of the queue depth for `installation_id` (test-only).
    pub fn queue_len(&self, installation_id: u64) -> usize {
        let guard = self.queues.lock().expect("pause state lock");
        guard.get(&installation_id).map(|q| q.len()).unwrap_or(0)
    }
}

/// Parse a 403 / 429 response's rate-limit headers into a pause
/// deadline.
///
/// Returns `Some(until_unix)` when the response carries either:
/// - 403 status + `X-RateLimit-Remaining: 0` + `X-RateLimit-Reset:
///   <unix-seconds>`, OR
/// - 429 status + `Retry-After: <seconds>` (relative).
///
/// `now_unix` is the request-time clock used for the relative
/// `Retry-After` translation.  Caller adds the documented jitter
/// (0..30 s) on top of the returned timestamp.
pub fn parse_pause_from_headers(
    status: u16,
    headers: &HashMap<String, String>,
    now_unix: i64,
) -> Option<i64> {
    // Case 1: 403 + X-RateLimit-Remaining: 0 + X-RateLimit-Reset.
    if status == 403 {
        let remaining = headers.get("x-ratelimit-remaining").and_then(|v| v.parse::<i64>().ok());
        if remaining == Some(0) {
            if let Some(reset) =
                headers.get("x-ratelimit-reset").and_then(|v| v.parse::<i64>().ok())
            {
                return Some(reset);
            }
        }
    }
    // Case 2: 429 + Retry-After.
    if status == 429 {
        if let Some(retry) = headers.get("retry-after").and_then(|v| v.parse::<i64>().ok()) {
            return Some(now_unix + retry);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn limiter_caps_concurrency() {
        let limiter = GitHubInstallationLimiter::new(42, 3);
        let _g1 = limiter.acquire().await;
        let _g2 = limiter.acquire().await;
        let _g3 = limiter.acquire().await;
        assert_eq!(limiter.in_flight(), 3);
    }

    #[test]
    fn pause_state_records_and_clears() {
        let state = GitHubPauseState::new();
        assert!(!state.is_paused(1, 100));
        state.pause_until(1, 200);
        assert!(state.is_paused(1, 100));
        assert!(!state.is_paused(1, 300));
        assert_eq!(state.paused_until(1), Some(200));
        // Later record raises the deadline; earlier is ignored.
        state.pause_until(1, 150);
        assert_eq!(state.paused_until(1), Some(200));
        state.pause_until(1, 500);
        assert_eq!(state.paused_until(1), Some(500));
    }

    #[test]
    fn queue_drains_clears_pause() {
        let state = GitHubPauseState::new();
        state.pause_until(7, 200);
        state.enqueue(
            7,
            QueuedDelivery {
                delivery_id: "d1".to_string(),
                event_type: "issue_comment".to_string(),
                body: b"{}".to_vec(),
                install_id: Some(3),
            },
        );
        assert_eq!(state.queue_len(7), 1);
        let drained = state.drain(7);
        assert_eq!(drained.len(), 1);
        assert!(!state.is_paused(7, 100));
    }

    #[test]
    fn parse_pause_403_with_remaining_zero() {
        let mut headers = HashMap::new();
        headers.insert("x-ratelimit-remaining".to_string(), "0".to_string());
        headers.insert("x-ratelimit-reset".to_string(), "100".to_string());
        assert_eq!(parse_pause_from_headers(403, &headers, 0), Some(100));
    }

    #[test]
    fn parse_pause_429_with_retry_after() {
        let mut headers = HashMap::new();
        headers.insert("retry-after".to_string(), "5".to_string());
        assert_eq!(parse_pause_from_headers(429, &headers, 100), Some(105));
    }

    #[test]
    fn parse_pause_skips_403_without_remaining_zero() {
        let mut headers = HashMap::new();
        headers.insert("x-ratelimit-remaining".to_string(), "10".to_string());
        headers.insert("x-ratelimit-reset".to_string(), "100".to_string());
        assert_eq!(parse_pause_from_headers(403, &headers, 0), None);
    }
}
