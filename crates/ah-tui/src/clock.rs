// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Time source abstraction for deterministic snapshot tests.
//!
//! Production code uses [`SystemClock`] which wraps `std::time::Instant::now()`.
//! Scenario tests install a [`ManualClock`] so every `Instant` captured during
//! event processing (`start_time`, `end_time`, rate-limiter timestamps) and
//! every `render_now` fallback share the same monotonically advancing virtual
//! clock. Without this, the elapsed-time control segment on a ToolUse card
//! ("00:00") can flip to "00:01" if a slow CI burst pushes real wall-clock
//! between event injection and snapshot rendering past one second — golden
//! files cannot be deterministic against a wall clock.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A monotonic time source.
///
/// Implementations must be `Send + Sync` so view-model state held behind
/// an `Arc<dyn Clock>` can cross thread boundaries (the dashboard event
/// loop dispatches events from background channels).
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

/// Production clock: thin wrapper around `std::time::Instant::now()`.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Test clock with explicit advancement.
///
/// The starting instant is captured at construction (from the real
/// monotonic clock so it is a valid `Instant`), and the clock advances
/// only when [`ManualClock::advance`] is called. Multiple readers see
/// the same value at the same advancement step.
pub struct ManualClock {
    current: Mutex<Instant>,
}

impl ManualClock {
    /// Create a clock anchored at the current wall time.
    ///
    /// `Instant` has no public absolute zero, so we capture a real
    /// instant at construction and treat it as the virtual epoch.
    pub fn new() -> Self {
        Self {
            current: Mutex::new(Instant::now()),
        }
    }

    /// Create a clock anchored at the given instant.
    pub fn with_start(start: Instant) -> Self {
        Self {
            current: Mutex::new(start),
        }
    }

    /// Advance virtual time by `dur`.
    pub fn advance(&self, dur: Duration) {
        let mut guard = self.current.lock().expect("ManualClock mutex poisoned");
        *guard += dur;
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *self.current.lock().expect("ManualClock mutex poisoned")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_clock_advances_monotonically() {
        let c = SystemClock;
        let a = c.now();
        let b = c.now();
        assert!(b >= a, "SystemClock must be monotonic");
    }

    #[test]
    fn manual_clock_freezes_until_advanced() {
        let c = ManualClock::new();
        let a = c.now();
        let b = c.now();
        assert_eq!(
            a, b,
            "ManualClock must not advance without explicit advance()"
        );
        c.advance(Duration::from_secs(5));
        let after = c.now();
        assert_eq!(after.duration_since(a), Duration::from_secs(5));
    }

    #[test]
    fn manual_clock_advance_is_cumulative() {
        let c = ManualClock::new();
        let start = c.now();
        c.advance(Duration::from_millis(100));
        c.advance(Duration::from_millis(250));
        assert_eq!(c.now().duration_since(start), Duration::from_millis(350));
    }
}
