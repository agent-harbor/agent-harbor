// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Injected time and randomness for the client runtime.
//!
//! The sender waits for hours, minutes and seconds (the hour boundary, the
//! 0-10 minute delay, backoff, `Retry-After`, the 2-second spacing), so its
//! tests drive a manual [`Timer`] whose `sleep` advances its clock instead of
//! waiting (spec § Tests and fixtures, "Time"). Jitter and the delay are drawn
//! from a [`RandomSource`] for the same reason.

use std::future::Future;
use std::pin::Pin;

use crate::aggregate::{Clock, SystemClock};

/// A boxed, sendable future, the return type of [`Timer::sleep`].
pub type SleepFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// The runtime's clock and its way of waiting.
pub trait Timer: Send + Sync {
    /// The current time, in seconds since 1970-01-01T00:00:00Z.
    fn now_unix(&self) -> i64;

    /// Wait `seconds`. A manual timer advances its clock by that much.
    fn sleep(&self, seconds: u64) -> SleepFuture<'_>;
}

/// The system clock and `tokio::time::sleep`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTimer;

impl Timer for SystemTimer {
    fn now_unix(&self) -> i64 {
        SystemClock.now_unix()
    }

    fn sleep(&self, seconds: u64) -> SleepFuture<'_> {
        Box::pin(tokio::time::sleep(std::time::Duration::from_secs(seconds)))
    }
}

/// A [`Timer`] seen as the aggregator's [`Clock`], so the outbox and the
/// sender read the same time.
pub(crate) struct TimerClock(pub(crate) std::sync::Arc<dyn Timer>);

impl Clock for TimerClock {
    fn now_unix(&self) -> i64 {
        self.0.now_unix()
    }
}

impl std::fmt::Debug for TimerClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TimerClock")
    }
}

/// A source of uniformly distributed integers.
pub trait RandomSource: Send {
    /// A value in `0..=max`.
    fn up_to(&mut self, max: u64) -> u64;
}

/// The operating system's generator (`rand::rngs::OsRng`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OsRandom;

impl RandomSource for OsRandom {
    fn up_to(&mut self, max: u64) -> u64 {
        use rand::Rng as _;
        rand::rngs::OsRng.gen_range(0..=max)
    }
}
