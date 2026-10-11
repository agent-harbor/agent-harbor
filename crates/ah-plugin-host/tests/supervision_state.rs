// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic tests of the restart / crash-window / circuit state machine
//! with injected time and jitter.

mod support;

use std::time::{Duration, Instant};

use ah_plugin_host::{
    CircuitState, CrashLoopTracker, ExitDecision, PersistentReason, RestartPolicy, apply_jitter,
    backoff_delay,
};
use support::*;

fn policy() -> RestartPolicy {
    RestartPolicy {
        initial_delay: Duration::from_millis(100),
        max_delay: Duration::from_millis(1000),
        jitter_percent: 0,
        crash_window: Duration::from_secs(10),
        max_crashes: 3,
        restart_budget: 6,
        stable_recovery: Duration::from_secs(5),
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn backoff_is_exponential_capped_and_saturating() {
    run(
        "backoff_is_exponential_capped_and_saturating",
        TEST_BUDGET,
        |log| async move {
            let p = policy();
            let delays: Vec<Duration> = (0..6).map(|attempt| backoff_delay(&p, attempt)).collect();
            log.line(format!("{delays:?}"));
            check!(
                log,
                delays == vec![ms(100), ms(200), ms(400), ms(800), ms(1000), ms(1000)],
                "doubling capped: {delays:?}"
            );
            check!(
                log,
                backoff_delay(&p, 31) == ms(1000)
                    && backoff_delay(&p, 32) == ms(1000)
                    && backoff_delay(&p, u32::MAX) == ms(1000),
                "huge attempts saturate at the cap"
            );
            let mut equal = p;
            equal.max_delay = equal.initial_delay;
            check!(
                log,
                backoff_delay(&equal, 0) == ms(100) && backoff_delay(&equal, 5) == ms(100),
                "max == initial"
            );
        },
    );
}

#[test]
fn jitter_only_reduces_within_its_bound() {
    run(
        "jitter_only_reduces_within_its_bound",
        TEST_BUDGET,
        |log| async move {
            let d = ms(1000);
            check!(
                log,
                apply_jitter(d, 20, 0) == d,
                "zero sample: no reduction"
            );
            check!(
                log,
                apply_jitter(d, 20, 1000) == ms(800),
                "full sample: full 20%"
            );
            check!(log, apply_jitter(d, 20, 500) == ms(900), "half sample: 10%");
            check!(log, apply_jitter(d, 0, 1000) == d, "zero jitter");
            check!(
                log,
                apply_jitter(d, 100, 1000) == Duration::ZERO,
                "100% jitter can reach zero"
            );
            check!(
                log,
                apply_jitter(d, 250, 1000) == Duration::ZERO,
                "percent clamps to 100"
            );
            check!(
                log,
                apply_jitter(d, 20, 5000) == ms(800),
                "sample clamps to 1000"
            );
            check!(
                log,
                apply_jitter(Duration::from_nanos(7), 50, 1000) == Duration::from_nanos(4),
                "rounds the reduction down"
            );
        },
    );
}

#[test]
fn transient_crashes_restart_with_backoff_without_persistence() {
    run(
        "transient_crashes_restart_with_backoff_without_persistence",
        TEST_BUDGET,
        |log| async move {
            let t0 = Instant::now();
            let mut tracker = CrashLoopTracker::new(policy());
            check!(
                log,
                tracker.episode() == 0
                    && tracker.circuit() == CircuitState::Closed
                    && tracker.admits_requests(),
                "fresh"
            );
            tracker.on_ready(t0);
            let first = tracker.on_exit(t0 + ms(10), 0);
            check!(
                log,
                first
                    == ExitDecision::Restart {
                        delay: ms(100),
                        attempt: 1,
                        became_persistent: None
                    },
                "{first:?}"
            );
            check!(
                log,
                tracker.episode() == 1
                    && tracker.crashes_in_window() == 1
                    && tracker.restarts_in_episode() == 1,
                "episode 1"
            );
            let second = tracker.on_exit(t0 + ms(200), 0);
            check!(
                log,
                second
                    == ExitDecision::Restart {
                        delay: ms(200),
                        attempt: 2,
                        became_persistent: None
                    },
                "{second:?}"
            );
            check!(
                log,
                tracker.persistent().is_none() && tracker.circuit() == CircuitState::Closed,
                "still transient"
            );
            check!(log, tracker.episode() == 1, "same episode");
        },
    );
}

#[test]
fn crash_threshold_opens_the_circuit_once_and_probes() {
    run(
        "crash_threshold_opens_the_circuit_once_and_probes",
        TEST_BUDGET,
        |log| async move {
            let t0 = Instant::now();
            let mut tracker = CrashLoopTracker::new(policy());
            tracker.on_exit(t0, 0);
            tracker.on_exit(t0 + ms(100), 0);
            let third = tracker.on_exit(t0 + ms(300), 0);
            log.line(format!("{third:?} {:?}", tracker.circuit()));
            check!(
                log,
                third
                    == ExitDecision::Restart {
                        delay: ms(1000),
                        attempt: 3,
                        became_persistent: Some(PersistentReason::CrashThreshold)
                    },
                "third crash raises: {third:?}"
            );
            check!(
                log,
                tracker.circuit()
                    == CircuitState::Open {
                        reason: PersistentReason::CrashThreshold,
                        probe_at: Some(t0 + ms(1300))
                    },
                "open with a probe after the cool-down: {:?}",
                tracker.circuit()
            );
            check!(log, !tracker.admits_requests(), "open fails fast");
            tracker.on_ready(t0 + ms(1400));
            check!(
                log,
                tracker.circuit()
                    == CircuitState::HalfOpen {
                        reason: PersistentReason::CrashThreshold
                    }
                    && tracker.admits_requests(),
                "a ready probe is half-open"
            );
            let probe_crash = tracker.on_exit(t0 + ms(1500), 0);
            check!(
                log,
                probe_crash
                    == ExitDecision::Restart {
                        delay: ms(1000),
                        attempt: 4,
                        became_persistent: None
                    },
                "a probe crash does not raise again: {probe_crash:?}"
            );
            check!(
                log,
                matches!(
                    tracker.circuit(),
                    CircuitState::Open {
                        probe_at: Some(_),
                        ..
                    }
                ),
                "re-opened"
            );
            check!(
                log,
                tracker.persistent() == Some(PersistentReason::CrashThreshold),
                "still asserted"
            );
        },
    );
}

#[test]
fn crashes_outside_the_window_do_not_count() {
    run(
        "crashes_outside_the_window_do_not_count",
        TEST_BUDGET,
        |log| async move {
            let t0 = Instant::now();
            let mut tracker = CrashLoopTracker::new(policy());
            tracker.on_exit(t0, 0);
            tracker.on_exit(t0 + ms(1000), 0);
            // Exactly one window after the first crash: the first has aged out.
            let third = tracker.on_exit(t0 + Duration::from_secs(10), 0);
            log.line(format!("{third:?} window={}", tracker.crashes_in_window()));
            check!(
                log,
                tracker.crashes_in_window() == 2,
                "the first crash aged out at exactly the window"
            );
            check!(
                log,
                matches!(
                    third,
                    ExitDecision::Restart {
                        became_persistent: None,
                        ..
                    }
                ),
                "no raise: {third:?}"
            );
            let fourth = tracker.on_exit(t0 + Duration::from_secs(10) + ms(1), 0);
            check!(
                log,
                matches!(
                    fourth,
                    ExitDecision::Restart {
                        became_persistent: Some(PersistentReason::CrashThreshold),
                        ..
                    }
                ),
                "three inside the window raise: {fourth:?}"
            );
        },
    );
}

#[test]
fn restart_budget_exhaustion_halts_until_reset() {
    run(
        "restart_budget_exhaustion_halts_until_reset",
        TEST_BUDGET,
        |log| async move {
            let t0 = Instant::now();
            let mut p = policy();
            p.max_crashes = 100;
            p.restart_budget = 2;
            let mut tracker = CrashLoopTracker::new(p);
            tracker.on_exit(t0, 0);
            tracker.on_exit(t0 + ms(1), 0);
            let third = tracker.on_exit(t0 + ms(2), 0);
            log.line(format!("{third:?}"));
            check!(
                log,
                third
                    == ExitDecision::Halt {
                        reason: PersistentReason::RestartBudgetExhausted,
                        became_persistent: true
                    },
                "budget exhausted halts: {third:?}"
            );
            check!(
                log,
                tracker.circuit()
                    == CircuitState::Open {
                        reason: PersistentReason::RestartBudgetExhausted,
                        probe_at: None
                    },
                "halted has no probe"
            );
            let again = tracker.on_exit(t0 + ms(3), 0);
            check!(
                log,
                again
                    == ExitDecision::Halt {
                        reason: PersistentReason::RestartBudgetExhausted,
                        became_persistent: false
                    },
                "a second halt does not raise again: {again:?}"
            );
            check!(log, tracker.reset(t0 + ms(10)), "reset schedules a probe");
            check!(
                log,
                tracker.circuit()
                    == CircuitState::Open {
                        reason: PersistentReason::RestartBudgetExhausted,
                        probe_at: Some(t0 + ms(10))
                    },
                "probe now"
            );
            check!(
                log,
                tracker.restarts_in_episode() == 0 && tracker.crashes_in_window() == 0,
                "budget refreshed"
            );
            check!(
                log,
                tracker.persistent() == Some(PersistentReason::RestartBudgetExhausted),
                "condition stays asserted"
            );
            let mut closed = CrashLoopTracker::new(policy());
            check!(
                log,
                !closed.reset(t0),
                "reset of a closed circuit is a no-op"
            );

            let mut zero = policy();
            zero.restart_budget = 0;
            let mut never = CrashLoopTracker::new(zero);
            check!(
                log,
                never.on_exit(t0, 0)
                    == ExitDecision::Halt {
                        reason: PersistentReason::RestartBudgetExhausted,
                        became_persistent: true
                    },
                "a zero budget never restarts"
            );
        },
    );
}

#[test]
fn threshold_then_budget_updates_the_reason_without_a_second_raise() {
    run(
        "threshold_then_budget_updates_the_reason_without_a_second_raise",
        TEST_BUDGET,
        |log| async move {
            let t0 = Instant::now();
            let mut p = policy();
            p.max_crashes = 2;
            p.restart_budget = 3;
            let mut tracker = CrashLoopTracker::new(p);
            tracker.on_exit(t0, 0);
            let raise = tracker.on_exit(t0 + ms(1), 0);
            check!(
                log,
                matches!(
                    raise,
                    ExitDecision::Restart {
                        became_persistent: Some(PersistentReason::CrashThreshold),
                        ..
                    }
                ),
                "{raise:?}"
            );
            tracker.on_exit(t0 + ms(2), 0);
            let halt = tracker.on_exit(t0 + ms(3), 0);
            log.line(format!("{halt:?}"));
            check!(
                log,
                halt == ExitDecision::Halt {
                    reason: PersistentReason::RestartBudgetExhausted,
                    became_persistent: false
                },
                "budget after threshold: same condition, no second raise: {halt:?}"
            );
            check!(
                log,
                tracker.persistent() == Some(PersistentReason::RestartBudgetExhausted),
                "reason updated"
            );
        },
    );
}

#[test]
fn only_a_stable_interval_clears_the_condition_and_ends_the_episode() {
    run(
        "only_a_stable_interval_clears_the_condition_and_ends_the_episode",
        TEST_BUDGET,
        |log| async move {
            let t0 = Instant::now();
            let mut tracker = CrashLoopTracker::new(policy());
            for step in 0..3 {
                tracker.on_exit(t0 + ms(step), 0);
            }
            check!(
                log,
                tracker.persistent() == Some(PersistentReason::CrashThreshold),
                "raised"
            );
            check!(
                log,
                tracker.stable_at().is_none(),
                "no ready child, no stability deadline"
            );
            check!(
                log,
                tracker.poll_stable(t0 + Duration::from_secs(60)).is_none(),
                "time alone never clears"
            );
            let ready_at = t0 + ms(2000);
            tracker.on_ready(ready_at);
            check!(
                log,
                tracker.stable_at() == Some(ready_at + Duration::from_secs(5)),
                "stable deadline"
            );
            check!(
                log,
                tracker.poll_stable(ready_at + ms(4999)).is_none(),
                "not before the interval"
            );
            check!(
                log,
                tracker.persistent().is_some(),
                "still asserted just before"
            );
            check!(
                log,
                tracker.poll_stable(ready_at + Duration::from_secs(5))
                    == Some(PersistentReason::CrashThreshold),
                "cleared exactly at the interval"
            );
            check!(
                log,
                tracker.circuit() == CircuitState::Closed
                    && tracker.persistent().is_none()
                    && tracker.stable_at().is_none(),
                "closed, settled"
            );
            check!(
                log,
                tracker.poll_stable(ready_at + Duration::from_secs(9)).is_none(),
                "clears once"
            );
            check!(
                log,
                tracker.crashes_in_window() == 0 && tracker.restarts_in_episode() == 0,
                "episode counters reset"
            );
            // The next crash opens a new episode and restarts from the initial delay.
            let next = tracker.on_exit(ready_at + Duration::from_secs(10), 0);
            check!(
                log,
                next == ExitDecision::Restart {
                    delay: ms(100),
                    attempt: 1,
                    became_persistent: None
                },
                "{next:?}"
            );
            check!(log, tracker.episode() == 2, "new episode");
            // A crash before the interval does not settle.
            let mut early = CrashLoopTracker::new(policy());
            early.on_exit(t0, 0);
            early.on_ready(t0 + ms(10));
            check!(log, early.poll_stable(t0 + ms(100)).is_none(), "too early");
            let again = early.on_exit(t0 + ms(200), 0);
            check!(
                log,
                again
                    == ExitDecision::Restart {
                        delay: ms(200),
                        attempt: 2,
                        became_persistent: None
                    },
                "backoff continues: {again:?}"
            );
            check!(log, early.episode() == 1, "same episode");
            // A stable transient episode settles silently (nothing to clear).
            let mut quiet = CrashLoopTracker::new(policy());
            quiet.on_exit(t0, 0);
            quiet.on_ready(t0 + ms(1));
            check!(
                log,
                quiet.poll_stable(t0 + Duration::from_secs(6)).is_none(),
                "no condition to clear"
            );
            check!(
                log,
                quiet.restarts_in_episode() == 0,
                "but the episode ended"
            );
            check!(
                log,
                quiet.on_exit(t0 + Duration::from_secs(7), 0)
                    == ExitDecision::Restart {
                        delay: ms(100),
                        attempt: 1,
                        became_persistent: None
                    },
                "fresh backoff"
            );
            check!(log, quiet.episode() == 2, "a new episode");
        },
    );
}

#[test]
fn integrity_failure_halts_and_raises_once() {
    run(
        "integrity_failure_halts_and_raises_once",
        TEST_BUDGET,
        |log| async move {
            let mut tracker = CrashLoopTracker::new(policy());
            let first = tracker.on_integrity_failure();
            check!(
                log,
                first
                    == ExitDecision::Halt {
                        reason: PersistentReason::IntegrityFailure,
                        became_persistent: true
                    },
                "{first:?}"
            );
            check!(
                log,
                tracker.episode() == 1,
                "integrity failure opens an episode"
            );
            let second = tracker.on_integrity_failure();
            check!(
                log,
                second
                    == ExitDecision::Halt {
                        reason: PersistentReason::IntegrityFailure,
                        became_persistent: false
                    },
                "{second:?}"
            );
            check!(log, tracker.episode() == 1, "same episode");
        },
    );
}

#[test]
fn jitter_applies_to_backoff_and_cooldown() {
    run(
        "jitter_applies_to_backoff_and_cooldown",
        TEST_BUDGET,
        |log| async move {
            let t0 = Instant::now();
            let mut p = policy();
            p.jitter_percent = 50;
            let mut tracker = CrashLoopTracker::new(p);
            let first = tracker.on_exit(t0, 1000);
            check!(
                log,
                first
                    == ExitDecision::Restart {
                        delay: ms(50),
                        attempt: 1,
                        became_persistent: None
                    },
                "{first:?}"
            );
            tracker.on_exit(t0 + ms(1), 0);
            let open = tracker.on_exit(t0 + ms(2), 1000);
            check!(
                log,
                open == ExitDecision::Restart {
                    delay: ms(500),
                    attempt: 3,
                    became_persistent: Some(PersistentReason::CrashThreshold)
                },
                "cool-down is jittered too: {open:?}"
            );
            check!(
                log,
                tracker.circuit()
                    == CircuitState::Open {
                        reason: PersistentReason::CrashThreshold,
                        probe_at: Some(t0 + ms(502))
                    },
                "probe time uses the jittered delay"
            );
        },
    );
}

/// The jitter source is exactly xorshift64* seeded per slot (known answers
/// computed independently): the restart schedule it drives is reproducible
/// for a given seed and never stuck at zero.
#[test]
fn jitter_source_is_xorshift64_star_with_nonzero_per_slot_seeds() {
    run(
        "jitter_source_is_xorshift64_star_with_nonzero_per_slot_seeds",
        TEST_BUDGET,
        |log| async move {
            const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;
            let seeds = [
                (0, 0, GOLDEN),
                (GOLDEN, 0, 1),
                (GOLDEN ^ 1, 0, 1),
                (GOLDEN ^ 2, 0, 3),
                (0, 1, 0x3c6e_f372_fe94_f82b),
                (0x1234_5678_9abc_def0, 2, 0xc892_3b54_e763_aacf),
            ];
            for (base, index, expected) in seeds {
                let seed = ah_plugin_host::jitter_seed(base, index);
                log.line(format!("seed({base:#x}, {index}) = {seed:#x}"));
                check!(
                    log,
                    seed == expected,
                    "seed({base:#x}, {index}) = {seed:#x}"
                );
            }
            let expected = [
                (0x03f7_21df_fe39_b342_u64, 787_u16),
                (0x5830_9207_57d4_1153, 667),
                (0x44da_53de_c8eb_16d8, 175),
                (0xb334_115d_4185_b10d, 676),
                (0x8b97_815f_8aa1_8089, 112),
            ];
            let mut state = ah_plugin_host::jitter_seed(0, 0);
            for (index, (next, draw)) in expected.iter().enumerate() {
                let step = ah_plugin_host::jitter_step(state);
                log.line(format!("step {index}: {step:?}"));
                check!(log, step == (*next, *draw), "step {index}: {step:?}");
                state = step.0;
            }
        },
    );
}
