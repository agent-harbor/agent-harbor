// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-child restart / crash-window / circuit state machine.
//!
//! [`CrashLoopTracker`] is pure: callers pass the current [`Instant`] and a
//! jitter sample, so every transition is deterministic and unit-testable. The
//! host owns one tracker per child slot; nothing here is shared between
//! children or owners.
//!
//! * Every unexpected exit (crash, failed handshake, protocol violation, hang
//!   kill, …) is a crash. The first crash after a stable period opens a new
//!   **crash episode**.
//! * A crash is restarted after a bounded exponential backoff
//!   (`initial · 2^attempt`, capped at `max_delay`) reduced by up to
//!   `jitter_percent` — the upper bound is never exceeded.
//! * Reaching `max_crashes` within the sliding `crash_window` makes the
//!   condition **persistent**: the circuit opens (requests fail fast) and a
//!   half-open probe child is started after the `max_delay` cool-down. A
//!   probe that crashes re-opens the circuit without a second transition.
//! * Exhausting `restart_budget` restarts in one episode **halts** the child:
//!   no automatic restart until [`CrashLoopTracker::reset`].
//! * Only a child that stays ready for `stable_recovery` ends the episode and
//!   clears a persistent condition; spawning a replacement does not.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::policy::RestartPolicy;

/// Why a child's condition became persistent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PersistentReason {
    /// `max-crashes` crashes within `crash-window-ms`.
    CrashThreshold,
    /// `restart-budget` restarts used up in one episode.
    RestartBudgetExhausted,
    /// The executable no longer matches its pinned digest.
    IntegrityFailure,
    /// The owner cannot contain a child at all as configured (Linux / macOS:
    /// `/proc` of another PID namespace, or no usable reaper executable —
    /// see [`crate::reaper`]); nothing was executed.
    ContainmentUnavailable,
}

/// Request admission state of one child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    /// Healthy, or restarting after a transient crash; requests are admitted.
    Closed,
    /// Persistent condition with no ready child; requests fail fast.
    /// `probe_at` is when a half-open probe child starts (`None`: halted until
    /// an explicit reset).
    Open {
        /// Why the circuit is open.
        reason: PersistentReason,
        /// When the next probe child starts, if any.
        probe_at: Option<Instant>,
    },
    /// A probe child is ready; requests are admitted but the persistent
    /// condition stays asserted until the stable-recovery interval elapses.
    HalfOpen {
        /// The still-asserted reason.
        reason: PersistentReason,
    },
}

/// What to do after a child exits unexpectedly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// Start a replacement after `delay`.
    Restart {
        /// Delay before the replacement starts.
        delay: Duration,
        /// Restarts used in this episode, including this one.
        attempt: u32,
        /// Set when this exit made the condition persistent.
        became_persistent: Option<PersistentReason>,
    },
    /// Do not restart until [`CrashLoopTracker::reset`].
    Halt {
        /// Why the child halted.
        reason: PersistentReason,
        /// Whether this exit made the condition persistent.
        became_persistent: bool,
    },
}

/// The bounded exponential backoff before jitter: `initial · 2^attempt`,
/// saturating, capped at `max_delay`.
pub fn backoff_delay(policy: &RestartPolicy, attempt: u32) -> Duration {
    let factor = 1u32.checked_shl(attempt).unwrap_or(u32::MAX);
    policy.initial_delay.saturating_mul(factor).min(policy.max_delay)
}

/// Reduce `delay` by `jitter_percent · sample / 1000` percent, where `sample`
/// is a uniform draw in `0..=1000`. The result lies in
/// `[delay · (1 − jitter_percent/100), delay]`.
pub fn apply_jitter(delay: Duration, jitter_percent: u8, sample: u16) -> Duration {
    let percent = u128::from(jitter_percent.min(100));
    let sample = u128::from(sample.min(1000));
    let nanos = delay.as_nanos();
    let reduction = nanos * percent * sample / 100_000;
    Duration::from_nanos(u64::try_from(nanos - reduction).unwrap_or(u64::MAX))
}

/// One step of the jitter source: xorshift64* (S. Vigna, "An experimental
/// exploration of Marsaglia's xorshift generators, scrambled", 2016,
/// <https://vigna.di.unimi.it/ftp/papers/xorshift.pdf>). Returns the next
/// state and a uniform draw in `0..=1000` for [`apply_jitter`]. Not
/// cryptographic — it only de-synchronises restarts. `state` must be nonzero.
pub fn jitter_step(state: u64) -> (u64, u16) {
    let mut x = state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    let draw = x.wrapping_mul(0x2545_f491_4f6c_dd1d) % 1001;
    (x, u16::try_from(draw).unwrap_or(0))
}

/// The jitter seed of child slot `index` under one host: `base` (the start
/// time) mixed with a per-slot odd multiple of the 64-bit golden ratio, so
/// slots of one host draw different sequences, and forced odd so the
/// xorshift state is never zero.
pub fn jitter_seed(base: u64, index: usize) -> u64 {
    base ^ (index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1
}

/// One child slot's crash-loop state. See the module documentation.
#[derive(Debug, Clone)]
pub struct CrashLoopTracker {
    policy: RestartPolicy,
    crashes: VecDeque<Instant>,
    restarts_in_episode: u32,
    attempt: u32,
    in_episode: bool,
    episode: u64,
    persistent: Option<PersistentReason>,
    circuit: CircuitState,
    ready_since: Option<Instant>,
    settled: bool,
}

impl CrashLoopTracker {
    /// A fresh tracker: closed circuit, no episode.
    pub fn new(policy: RestartPolicy) -> Self {
        Self {
            policy,
            crashes: VecDeque::new(),
            restarts_in_episode: 0,
            attempt: 0,
            in_episode: false,
            episode: 0,
            persistent: None,
            circuit: CircuitState::Closed,
            ready_since: None,
            settled: false,
        }
    }

    /// The policy in force.
    pub fn policy(&self) -> &RestartPolicy {
        &self.policy
    }

    /// The current circuit state.
    pub fn circuit(&self) -> CircuitState {
        self.circuit
    }

    /// The asserted persistent condition, if any.
    pub fn persistent(&self) -> Option<PersistentReason> {
        self.persistent
    }

    /// The current (or last) crash-episode number; 0 before the first crash.
    pub fn episode(&self) -> u64 {
        self.episode
    }

    /// Crashes currently inside the sliding window.
    pub fn crashes_in_window(&self) -> u32 {
        u32::try_from(self.crashes.len()).unwrap_or(u32::MAX)
    }

    /// Restarts used in the current episode.
    pub fn restarts_in_episode(&self) -> u32 {
        self.restarts_in_episode
    }

    /// Whether requests are admitted (closed or half-open).
    pub fn admits_requests(&self) -> bool {
        !matches!(self.circuit, CircuitState::Open { .. })
    }

    /// The child completed its handshake at `now`.
    pub fn on_ready(&mut self, now: Instant) {
        self.ready_since = Some(now);
        self.settled = false;
        if let CircuitState::Open { reason, .. } = self.circuit {
            self.circuit = CircuitState::HalfOpen { reason };
        }
    }

    /// When the ready child will have been stable for `stable_recovery`, if a
    /// ready child exists and has not yet settled.
    pub fn stable_at(&self) -> Option<Instant> {
        if self.settled {
            return None;
        }
        self.ready_since.map(|since| since + self.policy.stable_recovery)
    }

    /// Settle the episode if the ready child has been stable long enough.
    /// Returns the persistent reason that this cleared, if any. Callers must
    /// poll this before [`Self::on_exit`] so a stable run is credited.
    pub fn poll_stable(&mut self, now: Instant) -> Option<PersistentReason> {
        let stable_at = self.stable_at()?;
        if now < stable_at {
            return None;
        }
        self.settled = true;
        self.in_episode = false;
        self.attempt = 0;
        self.restarts_in_episode = 0;
        self.crashes.clear();
        let cleared = self.persistent.take();
        if cleared.is_some() {
            self.circuit = CircuitState::Closed;
        }
        cleared
    }

    /// The child exited unexpectedly at `now`. `jitter_sample` is a uniform
    /// draw in `0..=1000`.
    pub fn on_exit(&mut self, now: Instant, jitter_sample: u16) -> ExitDecision {
        self.ready_since = None;
        self.settled = false;
        if !self.in_episode {
            self.in_episode = true;
            self.episode += 1;
        }
        while self
            .crashes
            .front()
            .is_some_and(|crash| now.saturating_duration_since(*crash) >= self.policy.crash_window)
        {
            self.crashes.pop_front();
        }
        self.crashes.push_back(now);

        if self.restarts_in_episode >= self.policy.restart_budget {
            return self.halt(PersistentReason::RestartBudgetExhausted);
        }
        self.restarts_in_episode += 1;

        let mut became_persistent = None;
        if self.persistent.is_none() && self.crashes_in_window() >= self.policy.max_crashes {
            self.persistent = Some(PersistentReason::CrashThreshold);
            became_persistent = self.persistent;
        }
        let delay = match self.persistent {
            Some(reason) => {
                let delay = apply_jitter(
                    self.policy.max_delay,
                    self.policy.jitter_percent,
                    jitter_sample,
                );
                self.circuit = CircuitState::Open {
                    reason,
                    probe_at: Some(now + delay),
                };
                delay
            }
            None => apply_jitter(
                backoff_delay(&self.policy, self.attempt),
                self.policy.jitter_percent,
                jitter_sample,
            ),
        };
        self.attempt = self.attempt.saturating_add(1);
        ExitDecision::Restart {
            delay,
            attempt: self.restarts_in_episode,
            became_persistent,
        }
    }

    /// The executable failed its digest check before a spawn: halt.
    pub fn on_integrity_failure(&mut self) -> ExitDecision {
        self.halt_before_spawn(PersistentReason::IntegrityFailure)
    }

    /// The owner cannot contain the child at all (see
    /// [`PersistentReason::ContainmentUnavailable`]); nothing was spawned:
    /// halt.
    pub fn on_containment_unavailable(&mut self) -> ExitDecision {
        self.halt_before_spawn(PersistentReason::ContainmentUnavailable)
    }

    fn halt_before_spawn(&mut self, reason: PersistentReason) -> ExitDecision {
        self.ready_since = None;
        if !self.in_episode {
            self.in_episode = true;
            self.episode += 1;
        }
        self.halt(reason)
    }

    fn halt(&mut self, reason: PersistentReason) -> ExitDecision {
        let became_persistent = self.persistent.is_none();
        self.persistent = Some(reason);
        self.circuit = CircuitState::Open {
            reason,
            probe_at: None,
        };
        ExitDecision::Halt {
            reason,
            became_persistent,
        }
    }

    /// An explicit owner reset (e.g. an authorized "restart" action): refresh
    /// the restart budget and schedule an immediate probe. A persistent
    /// condition stays asserted until the probe proves stable. Returns whether
    /// a probe should be started (false when the circuit was not open).
    pub fn reset(&mut self, now: Instant) -> bool {
        self.attempt = 0;
        self.restarts_in_episode = 0;
        self.crashes.clear();
        match self.circuit {
            CircuitState::Open { reason, .. } => {
                self.circuit = CircuitState::Open {
                    reason,
                    probe_at: Some(now),
                };
                true
            }
            _ => false,
        }
    }
}
