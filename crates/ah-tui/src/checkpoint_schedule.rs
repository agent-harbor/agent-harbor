// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When the recorder looks at its session's record for the checkpoint
//! (LU-M5) without a timer (RA-M4, AD-AREQ9 R6).
//!
//! The look classifies the screen, so it is due when the screen changed and
//! has settled, when the activity record (or whether a question is parked)
//! changed, and when the checkpoint's heartbeat is due. Otherwise nothing is
//! due, and the recorder's loop sleeps with no wake-up for it. It used to
//! look once a second whatever happened.

use std::time::{Duration, Instant};

use ah_agent_activity::ActivityRecord;

/// How long the screen must be quiet before it is classified.
pub const SCREEN_SETTLE: Duration = Duration::from_millis(250);
/// The longest a changing screen delays its classification, so an agent that
/// never stops painting is still looked at.
pub const SCREEN_MAX_DELAY: Duration = Duration::from_secs(1);
/// The least time between two looks.
const MIN_GAP: Duration = Duration::from_millis(100);
/// How often to look while the look drives something with its own clock (an
/// upgrade waiting for its quiet period, a hand-over, a resume watch).
pub const TIME_DRIVEN_EVERY: Duration = Duration::from_secs(1);

/// What the next look waits for.
#[derive(Debug, Default)]
pub struct CheckpointSchedule {
    /// The record and the parked flag the last look saw.
    seen: Option<(ActivityRecord, bool)>,
    /// When the screen first changed since the last look, and when last.
    screen_changed: Option<(Instant, Instant)>,
    last_look: Option<Instant>,
}

impl CheckpointSchedule {
    pub fn new() -> Self {
        Self::default()
    }

    /// PTY output arrived or the terminal was resized.
    pub fn screen_changed(&mut self, now: Instant) {
        self.screen_changed = Some(match self.screen_changed {
            Some((first, _)) => (first, now),
            None => (now, now),
        });
    }

    /// When the next look is due, or `None` when nothing is: no wake-up is
    /// needed. `heartbeat_in` is how long until the checkpoint's heartbeat.
    /// `time_driven`: something the look drives runs on its own clock, so the
    /// look is also due [`TIME_DRIVEN_EVERY`] after the last one.
    pub fn next_look(
        &self,
        record: &ActivityRecord,
        question_parked: bool,
        heartbeat_in: Duration,
        time_driven: bool,
        now: Instant,
    ) -> Option<Instant> {
        let earliest = self.last_look.map_or(now, |at| at + MIN_GAP);
        let state_changed = self
            .seen
            .as_ref()
            .is_none_or(|(seen, parked)| seen != record || *parked != question_parked);
        let mut due = Some(now + heartbeat_in);
        if let Some((first, last)) = self.screen_changed {
            let settled = (last + SCREEN_SETTLE).min(first + SCREEN_MAX_DELAY);
            due = due.map(|at| at.min(settled));
        }
        if time_driven {
            let every = self.last_look.map_or(now, |at| at + TIME_DRIVEN_EVERY);
            due = due.map(|at| at.min(every));
        }
        if state_changed {
            due = Some(now);
        }
        due.map(|at| at.max(earliest))
    }

    /// A look was taken with this record.
    pub fn looked(&mut self, record: &ActivityRecord, question_parked: bool, now: Instant) {
        self.seen = Some((record.clone(), question_parked));
        self.screen_changed = None;
        self.last_look = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use ah_agent_activity::{ActivityRecord, Turn};

    use super::*;

    const HEARTBEAT: Duration = Duration::from_secs(15);

    #[test]
    fn an_idle_session_is_due_only_at_its_heartbeat() {
        let t0 = Instant::now();
        let record = ActivityRecord::idle();
        let mut schedule = CheckpointSchedule::new();
        // Never looked: due at once.
        assert_eq!(
            schedule.next_look(&record, false, HEARTBEAT, false, t0),
            Some(t0)
        );
        schedule.looked(&record, false, t0);
        // Nothing changed: the next look is the heartbeat, not a second away.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(
            schedule.next_look(
                &record,
                false,
                HEARTBEAT - Duration::from_secs(1),
                false,
                t1
            ),
            Some(t0 + HEARTBEAT)
        );
    }

    #[test]
    fn output_is_classified_when_the_screen_settles() {
        let t0 = Instant::now();
        let record = ActivityRecord::idle();
        let mut schedule = CheckpointSchedule::new();
        schedule.looked(&record, false, t0);
        let t1 = t0 + Duration::from_secs(2);
        schedule.screen_changed(t1);
        assert_eq!(
            schedule.next_look(&record, false, HEARTBEAT, false, t1),
            Some(t1 + SCREEN_SETTLE)
        );
        // More output pushes the settle back, up to the cap.
        let t2 = t1 + Duration::from_millis(200);
        schedule.screen_changed(t2);
        assert_eq!(
            schedule.next_look(&record, false, HEARTBEAT, false, t2),
            Some(t2 + SCREEN_SETTLE)
        );
        let t3 = t1 + Duration::from_millis(900);
        schedule.screen_changed(t3);
        assert_eq!(
            schedule.next_look(&record, false, HEARTBEAT, false, t3),
            Some(t1 + SCREEN_MAX_DELAY)
        );
        // Taking the look clears it.
        schedule.looked(&record, false, t1 + SCREEN_MAX_DELAY);
        assert_eq!(
            schedule.next_look(&record, false, HEARTBEAT, false, t1 + SCREEN_MAX_DELAY),
            Some(t1 + SCREEN_MAX_DELAY + HEARTBEAT)
        );
    }

    #[test]
    fn an_upgrade_in_progress_keeps_the_one_second_look() {
        let t0 = Instant::now();
        let record = ActivityRecord::idle();
        let mut schedule = CheckpointSchedule::new();
        schedule.looked(&record, false, t0);
        let t1 = t0 + Duration::from_millis(300);
        assert_eq!(
            schedule.next_look(&record, false, HEARTBEAT, true, t1),
            Some(t0 + TIME_DRIVEN_EVERY)
        );
    }

    #[test]
    fn a_changed_record_or_a_parked_question_is_looked_at_promptly() {
        let t0 = Instant::now();
        let mut record = ActivityRecord::idle();
        let mut schedule = CheckpointSchedule::new();
        schedule.looked(&record, false, t0);
        let t1 = t0 + Duration::from_secs(5);
        record.turn = Turn::Running;
        assert_eq!(
            schedule.next_look(&record, false, HEARTBEAT, false, t1),
            Some(t1)
        );
        schedule.looked(&record, false, t1);
        let t2 = t1 + Duration::from_secs(5);
        assert_eq!(
            schedule.next_look(&record, true, HEARTBEAT, false, t2),
            Some(t2)
        );
        // Looks are never closer than the minimum gap.
        schedule.looked(&record, true, t2);
        record.turn = Turn::Ended;
        assert_eq!(
            schedule.next_look(&record, true, HEARTBEAT, false, t2),
            Some(t2 + MIN_GAP)
        );
    }
}
