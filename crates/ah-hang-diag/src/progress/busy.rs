// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Busy calls**: the system calls a unit of execution made over intervals
//! in which that same unit also used the CPU. They are the evidence that a
//! process computes *and* interacts with the kernel, which a busy loop never
//! does (it uses a core and makes no call) and an idle process never does
//! either (it makes calls, woken by a timer, and uses almost no CPU).
//!
//! The unit is the smallest one the platform counts both for: a **thread** on
//! Linux (`/proc/<pid>/task/<tid>/stat` and `/proc/<pid>/task/<tid>/io`,
//! see `linux/busy_threads.rs`), a **process** where the counters are per
//! process only (macOS, judged by the engine's tree sampling). Judging each
//! unit on its own keeps one unit's calls from excusing another's CPU: a
//! runtime's timer thread wakes up and makes calls while another thread of
//! the same process spins, and neither of them is busy.
//!
//! See [`super::ProgressSample::busy_calls`] for how the count is used, and
//! `specs/Agent-Anti-Halting.md`, "Output unknown".

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The least share of one core a unit must use over an interval for the
/// calls it made in that interval to count. Under it a unit waits, waking up
/// now and then, rather than works (the engine's idle reading is the same
/// 5%).
pub const BUSY_CPU_SHARE: f64 = 0.05;

/// The shortest interval a unit is judged over. CPU time is counted in clock
/// ticks (10 ms on most Linux kernels), so over a few milliseconds a single
/// tick would read as a large share. Over 250 ms one tick is 4%, under
/// [`BUSY_CPU_SHARE`], so the floor takes at least two. A reading taken
/// sooner leaves the unit's last judged reading in place, and the next one
/// is judged over the longer span.
pub const MIN_BUSY_INTERVAL: Duration = Duration::from_millis(250);

/// One unit's cumulative counters at a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitReading {
    /// CPU time used so far, in microseconds.
    pub cpu_us: u64,
    /// System calls of the counted kind made so far.
    pub calls: u64,
}

/// A unit's reading the next interval is judged from.
#[derive(Debug, Clone, Copy)]
struct Anchor {
    at: Instant,
    reading: UnitReading,
}

/// The busy calls of a set of units (the threads of one process, or the
/// processes of one tree), cumulative: what [`Self::advance`] returns never
/// goes down.
#[derive(Debug, Default)]
pub struct BusyCalls {
    units: HashMap<u32, Anchor>,
    total: u64,
}

impl BusyCalls {
    /// No unit seen yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The busy calls counted so far.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Take the readings of every unit there is now, at `at`, and return the
    /// busy calls so far.
    ///
    /// A unit is judged over the interval since its anchor when that lasted
    /// at least [`MIN_BUSY_INTERVAL`]: its calls count when there were more
    /// than `calls_above` of them and its CPU over the interval was at least
    /// [`BUSY_CPU_SHARE`] of a core. A unit seen for the first time, or
    /// whose counters went down (a new unit under a reused id), is only
    /// anchored: what it did before is not judged. A unit missing from
    /// `readings` is forgotten; if it comes back it starts again, so a
    /// reading that failed once never returns as growth.
    pub fn advance(
        &mut self,
        at: Instant,
        readings: &HashMap<u32, UnitReading>,
        calls_above: u64,
    ) -> u64 {
        self.units.retain(|id, _| readings.contains_key(id));
        for (&id, &reading) in readings {
            if let Some(anchor) = self.units.get(&id) {
                let before = anchor.reading;
                if reading.cpu_us >= before.cpu_us && reading.calls >= before.calls {
                    let elapsed = at.saturating_duration_since(anchor.at);
                    if elapsed < MIN_BUSY_INTERVAL {
                        continue;
                    }
                    let calls = reading.calls - before.calls;
                    if calls > calls_above
                        && cpu_share(reading.cpu_us - before.cpu_us, elapsed) >= BUSY_CPU_SHARE
                    {
                        self.total = self.total.saturating_add(calls);
                    }
                }
            }
            self.units.insert(id, Anchor { at, reading });
        }
        self.total
    }
}

/// `cpu_us` of CPU over `elapsed`, as a share of one core.
#[allow(clippy::cast_precision_loss)]
fn cpu_share(cpu_us: u64, elapsed: Duration) -> f64 {
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 {
        return 0.0;
    }
    cpu_us as f64 / 1e6 / seconds
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(cpu_us: u64, calls: u64) -> UnitReading {
        UnitReading { cpu_us, calls }
    }

    /// A unit that computes and makes calls in the same interval is busy;
    /// one that only spins, and one that only makes calls, are not, even
    /// side by side in the same process (a timer thread beside a spinning
    /// one).
    #[test]
    fn calls_count_only_with_cpu_of_the_same_unit() {
        let start = Instant::now();
        let second = start + Duration::from_secs(1);
        let mut busy = BusyCalls::new();
        busy.advance(
            start,
            &HashMap::from([(1, reading(0, 0)), (2, reading(0, 0)), (3, reading(0, 0))]),
            0,
        );
        let total = busy.advance(
            second,
            &HashMap::from([
                // Computes and reads: busy.
                (1, reading(300_000, 40)),
                // Spins: a core, no call.
                (2, reading(1_000_000, 0)),
                // A timer thread: calls, almost no CPU.
                (3, reading(1_000, 500)),
            ]),
            0,
        );
        assert_eq!(total, 40);

        let mut spinner_and_timer = BusyCalls::new();
        spinner_and_timer.advance(
            start,
            &HashMap::from([(2, reading(0, 0)), (3, reading(0, 0))]),
            0,
        );
        let total = spinner_and_timer.advance(
            second,
            &HashMap::from([(2, reading(1_000_000, 0)), (3, reading(1_000, 500))]),
            0,
        );
        assert_eq!(total, 0, "neither unit is busy on its own");
    }

    /// The CPU floor is inclusive; the calls must exceed `calls_above`.
    #[test]
    fn the_floor_and_the_calls_threshold() {
        let start = Instant::now();
        let second = start + Duration::from_secs(1);
        let judge = |cpu_us: u64, calls: u64, calls_above: u64| {
            let mut busy = BusyCalls::new();
            busy.advance(start, &HashMap::from([(1, reading(0, 0))]), calls_above);
            busy.advance(
                second,
                &HashMap::from([(1, reading(cpu_us, calls))]),
                calls_above,
            )
        };
        assert_eq!(judge(50_000, 1, 0), 1, "5% of a core with a call");
        assert_eq!(judge(49_999, 1, 0), 0, "just under 5%");
        assert_eq!(judge(900_000, 100, 100), 0, "not more than the threshold");
        assert_eq!(judge(900_000, 101, 100), 101);
    }

    /// An interval shorter than the minimum is not judged: one tick of CPU
    /// over 20 ms is not half a core. The anchor stays, so the next reading
    /// is judged over the whole span.
    #[test]
    fn a_short_interval_is_judged_later_over_the_whole_span() {
        let start = Instant::now();
        let mut busy = BusyCalls::new();
        busy.advance(start, &HashMap::from([(1, reading(0, 0))]), 0);
        let soon = busy.advance(
            start + Duration::from_millis(20),
            &HashMap::from([(1, reading(10_000, 3))]),
            0,
        );
        assert_eq!(soon, 0, "not judged over 20 ms");
        // Over the 300 ms since the anchor, 10 ms of CPU is 3.3%: not busy,
        // as it would have been (50%) judged over the 20 ms.
        let later = busy.advance(
            start + Duration::from_millis(300),
            &HashMap::from([(1, reading(10_000, 3))]),
            0,
        );
        assert_eq!(later, 0);
        // The span was judged and the anchor moved: 100 ms of CPU over the
        // next 400 ms is 25%, and the 5 calls of that interval count.
        let next = busy.advance(
            start + Duration::from_millis(700),
            &HashMap::from([(1, reading(110_000, 8))]),
            0,
        );
        assert_eq!(next, 5);
    }

    /// A unit seen for the first time, a unit whose counters went down (a
    /// reused id) and a unit that missed a reading are anchored, never
    /// credited with what they did before; the total never goes down.
    #[test]
    fn new_reused_and_returning_units_are_only_anchored() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut busy = BusyCalls::new();
        assert_eq!(
            busy.advance(at(0), &HashMap::from([(1, reading(500_000, 900))]), 0),
            0
        );
        assert_eq!(
            busy.advance(at(500), &HashMap::from([(1, reading(800_000, 950))]), 0),
            50
        );
        // Id 1 is a new unit now (its counters are lower).
        assert_eq!(
            busy.advance(at(1_000), &HashMap::from([(1, reading(10, 2))]), 0),
            50
        );
        // Unit 1 misses a reading, then comes back with more.
        assert_eq!(busy.advance(at(1_500), &HashMap::new(), 0), 50);
        assert_eq!(
            busy.advance(at(2_000), &HashMap::from([(1, reading(900_000, 600))]), 0),
            50
        );
        assert_eq!(busy.total(), 50);

        // A reused id for which only one counter went down is a new unit
        // too: either counter alone shows it.
        let mut halves = BusyCalls::new();
        halves.advance(
            at(0),
            &HashMap::from([(2, reading(500_000, 10)), (3, reading(10, 900))]),
            0,
        );
        let after = halves.advance(
            at(1_000),
            &HashMap::from([(2, reading(10, 400)), (3, reading(900_000, 5))]),
            0,
        );
        assert_eq!(after, 0, "less CPU, or fewer calls: anchored, not judged");
    }
}
