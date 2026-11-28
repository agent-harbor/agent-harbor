// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Clock abstraction so the runtime can be driven deterministically in
//! tests.  Production uses [`SystemClock`], which delegates to
//! [`chrono::Utc::now`] and [`tokio::time::sleep`].  Tests use
//! [`crate::stubs::StubClock`], which tracks "virtual time" in an
//! `Arc<Mutex<_>>` so the test body can advance the clock past a
//! scheduled fire and the Runner observes the new wall-clock instant
//! immediately.
//!
//! The trait is `async_trait`-erased so it can live behind a generic
//! `C: Clock` bound on the [`crate::runner::Runner`] struct — the
//! Runner doesn't need a `dyn Clock` because there is exactly one
//! clock per process.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::time::Duration as StdDuration;

/// Minimal wall-clock interface the [`crate::runner::Runner`] needs.
///
/// `now()` returns the current UTC instant.  `sleep_until(until)`
/// returns when the clock reaches `until` (the implementation decides
/// whether that's a real `tokio::time::sleep` or a poll-loop that
/// yields to the runtime so a test can `advance` past the target).
///
/// `Send + Sync + 'static` because the Runner moves the clock into a
/// `tokio::spawn`-able future and shares it with possibly-future
/// helpers.
#[async_trait]
pub trait Clock: Send + Sync + 'static {
    /// Current UTC instant according to this clock.
    fn now(&self) -> DateTime<Utc>;

    /// Sleep until `until` according to this clock, or return
    /// immediately if `until` is already in the past.  The real
    /// implementation uses [`tokio::time::sleep`]; the stub
    /// implementation yields to the runtime in a tight loop so a test
    /// can [`crate::stubs::StubClock::advance`] past `until`.
    async fn sleep_until(&self, until: DateTime<Utc>);
}

/// A shared clock is a clock: the REST server holds one
/// `Arc<dyn Clock>` that its scheduled-task handlers and its Runner both
/// read, so a test that injects a clock moves both.
#[async_trait]
impl Clock for std::sync::Arc<dyn Clock> {
    fn now(&self) -> DateTime<Utc> {
        (**self).now()
    }

    async fn sleep_until(&self, until: DateTime<Utc>) {
        (**self).sleep_until(until).await
    }
}

// ---------------------------------------------------------------------
// SystemClock — production impl
// ---------------------------------------------------------------------

/// Real wall-clock-driven [`Clock`].  Production [`crate::Runner`]
/// instances use this; tests use [`crate::stubs::StubClock`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl SystemClock {
    /// Construct a fresh [`SystemClock`].  Trivially the same as
    /// `SystemClock::default()`; provided so call sites can read
    /// `SystemClock::new()` consistently with the other types in this
    /// crate.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    async fn sleep_until(&self, until: DateTime<Utc>) {
        let now = Utc::now();
        if until <= now {
            return;
        }
        let delta = until - now;
        // chrono::Duration may not convert cleanly to std::time::Duration
        // when the value is absurdly large; the saturating fallback caps
        // at one year to avoid panicking on a future that's hundreds of
        // years out.
        let std_dur = delta.to_std().unwrap_or(StdDuration::from_secs(60 * 60 * 24 * 365));
        tokio::time::sleep(std_dur).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn system_clock_now_advances() {
        let clock = SystemClock::new();
        let t0 = clock.now();
        tokio::time::sleep(StdDuration::from_millis(5)).await;
        let t1 = clock.now();
        assert!(t1 >= t0, "now() must be monotonically non-decreasing");
    }

    #[tokio::test]
    async fn system_clock_sleep_until_past_returns_immediately() {
        let clock = SystemClock::new();
        let past = clock.now() - chrono::Duration::seconds(60);
        // Should not block.
        let t0 = std::time::Instant::now();
        clock.sleep_until(past).await;
        assert!(t0.elapsed() < StdDuration::from_millis(100));
    }
}
