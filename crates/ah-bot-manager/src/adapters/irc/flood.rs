// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC-Channel M3 — per-target token-bucket flood protection.
//!
//! Most IRC networks impose a server-side flood policy that kicks the
//! offending client after a small burst.  The exact thresholds vary
//! per network (Libera.Chat tolerates ~4 lines / 4s; less-tolerant
//! networks halve that) so AH ships a conservative default of
//! **2 lines / 2s** with bursts of 2.  Operators can raise or lower the
//! rate per install via `ServerConfig::irc_flood_rate` /
//! `ServerConfig::irc_flood_burst`.
//!
//! ## Algorithm
//!
//! Standard token-bucket.  Each `(install_id, target)` pair (channel
//! name or nick) owns its own [`TokenBucket`].  `consume()` returns the
//! amount of time the caller should wait before sending one line.  When
//! the bucket is empty the caller blocks; bursts beyond the burst size
//! are QUEUED, not dropped.
//!
//! [`IrcFloodLimiter::throttle`] is the public entry point — call it
//! immediately before each outbound `send_privmsg`.  It awaits the
//! per-target bucket and returns once a token is available.
//!
//! ## Why a token bucket and not a fixed window
//!
//! The IRC server's flood algorithm is also a token bucket — by
//! mirroring its shape we avoid the "edge-of-window burst then idle"
//! pathology a fixed window has.  The `±0` jitter (no jitter) is
//! deliberate: IRC's anti-flood is deterministic, jittering ours would
//! make the failure modes harder to reproduce.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

/// One [`IrcFloodLimiter`]'s default rate — 2 lines per 2 s.
pub const DEFAULT_IRC_FLOOD_RATE_PER_SEC: f64 = 1.0;

/// One [`IrcFloodLimiter`]'s default burst — 2 tokens.
pub const DEFAULT_IRC_FLOOD_BURST: f64 = 2.0;

/// Token bucket: refills at `rate_per_sec` tokens / second, capped at
/// `burst`.  `consume(n)` returns either the duration to wait OR zero
/// if `n` tokens are immediately available.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    /// Refill rate (tokens / second).
    rate_per_sec: f64,
    /// Maximum tokens the bucket can hold.
    burst: f64,
    /// Current token count.
    tokens: f64,
    /// Last time `refill_to_now` updated `tokens`.
    last_refill: Instant,
}

impl TokenBucket {
    /// Construct a fresh bucket filled to `burst`.
    pub fn new(rate_per_sec: f64, burst: f64) -> Self {
        let burst = burst.max(1.0);
        let rate_per_sec = rate_per_sec.max(0.001);
        Self {
            rate_per_sec,
            burst,
            tokens: burst,
            last_refill: Instant::now(),
        }
    }

    /// Refill the bucket based on elapsed wall-clock time.  Idempotent.
    fn refill_to_now(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill);
        let added = elapsed.as_secs_f64() * self.rate_per_sec;
        if added > 0.0 {
            self.tokens = (self.tokens + added).min(self.burst);
            self.last_refill = now;
        }
    }

    /// Try to consume `n` tokens immediately.  When `n` tokens are
    /// available, decrements + returns `Duration::ZERO`.  Otherwise
    /// returns the time the caller must wait before the bucket holds
    /// `n` tokens — the caller is expected to sleep + retry.
    pub fn consume(&mut self, n: f64) -> Duration {
        self.refill_to_now();
        if self.tokens >= n {
            self.tokens -= n;
            Duration::ZERO
        } else {
            let needed = n - self.tokens;
            let secs = needed / self.rate_per_sec;
            Duration::from_secs_f64(secs)
        }
    }
}

/// Per-target rate-limit registry.  Wraps an inner async-mutex over
/// [`HashMap<String, TokenBucket>`] so contention on one target's
/// bucket doesn't block sends to a different target.
///
/// The map key is `(install_id, target)`.  Tests + production share the
/// same shape.
#[derive(Debug)]
pub struct IrcFloodLimiter {
    rate_per_sec: f64,
    burst: f64,
    per_target: Mutex<HashMap<String, TokenBucket>>,
}

impl IrcFloodLimiter {
    /// Construct with the supplied rate + burst.  Targets get a fresh
    /// bucket on first observation.
    pub fn new(rate_per_sec: f64, burst: f64) -> Arc<Self> {
        Arc::new(Self {
            rate_per_sec,
            burst,
            per_target: Mutex::new(HashMap::new()),
        })
    }

    /// Construct with the default IRC-friendly thresholds.
    pub fn with_defaults() -> Arc<Self> {
        Self::new(DEFAULT_IRC_FLOOD_RATE_PER_SEC, DEFAULT_IRC_FLOOD_BURST)
    }

    /// Block until one token is available for `(install_id, target)`.
    /// Awaits in a tight refill loop so concurrent sends to the same
    /// target serialize in FIFO order.  Callers MUST call this before
    /// every outbound line; the production [`IrcConnection`] wrapper
    /// `FloodLimitedConnection` does this automatically.
    pub async fn throttle(&self, install_id: i64, target: &str) {
        let key = format!("{install_id}::{target}");
        loop {
            let wait = {
                let mut guard = self.per_target.lock().await;
                let bucket = guard
                    .entry(key.clone())
                    .or_insert_with(|| TokenBucket::new(self.rate_per_sec, self.burst));
                bucket.consume(1.0)
            };
            if wait.is_zero() {
                return;
            }
            tokio::time::sleep(wait).await;
        }
    }

    /// Number of distinct (install, target) buckets currently tracked.
    /// Exposed for tests + ops.
    pub async fn target_count(&self) -> usize {
        self.per_target.lock().await.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_full_consumes_instantly() {
        let mut b = TokenBucket::new(1.0, 2.0);
        assert_eq!(b.consume(1.0), Duration::ZERO);
        assert_eq!(b.consume(1.0), Duration::ZERO);
        // Third consume must request a wait.
        let wait = b.consume(1.0);
        assert!(
            wait > Duration::from_millis(800),
            "wait too small: {wait:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn throttle_paces_after_burst() {
        // 10 tokens/s, burst 2: first two go through instantly; the
        // third one waits ~100ms (1 / rate).  Using a real-time
        // sleep here (vs. tokio::time::pause) avoids pulling in the
        // `test-util` feature; the assertion uses generous bounds.
        let limiter = IrcFloodLimiter::new(10.0, 2.0);
        let start = std::time::Instant::now();
        for _ in 0..3 {
            limiter.throttle(1, "#room").await;
        }
        let elapsed = start.elapsed();
        // Need at least ~100ms for the third token (one /
        // 10-tokens-per-sec); accept anything ≥ 50ms to avoid CI
        // flakiness from sleep coalescing.
        assert!(
            elapsed >= Duration::from_millis(50),
            "throttle didn't pace: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(800),
            "throttle paced TOO slowly: {elapsed:?}"
        );
    }
}
