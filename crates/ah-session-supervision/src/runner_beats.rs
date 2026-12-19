// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's memory of its runners' heartbeats, shared by every socket it
//! takes a runner's control link on (its recording aggregator's and its task
//! executor's)
//! (`specs/Agent-Session-Supervision.md` §3.3 rule 3, amended by the
//! operator on 2026-12-14; milestone RA-M12 of
//! `milestones/2026-11-25-Single-Instance-Work.milestones.org`).
//!
//! A runner beats every 5 s and each beat differs from the last in its
//! `sent_at_ms`, so storing each one cost the idle daemon a committed,
//! synced write per beat per session. The ledger holds the latest beat of
//! each session and when it arrived, and says whether a beat must be written:
//!
//! - when it differs from the last one written in anything but `sent_at_ms`;
//! - when the last one written is [`COARSE_MARK`] old;
//! - when it is an end record (at once, and the session leaves the ledger);
//! - and [`RunnerBeatLedger::unwritten`] lists the latest beat of every
//!   session whose latest was not written, for the shutdown flush.
//!
//! Staleness (§3.3 rule 2) is judged here, from the arrival time kept in
//! memory ([`RunnerBeatLedger::judge`]). A ledger that has no beat of a
//! session answers [`Judgement::Unknown`] for one heartbeat interval after
//! it was made: the stored arrival time is up to [`COARSE_MARK`] old, so it
//! cannot show three missed beats.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::runner_reports::{CarriedReport, store_carried_report};
use ah_domain_types::session_supervision::{
    RUNNER_HEARTBEAT_INTERVAL, RUNNER_STALE_AFTER, RunnerReport, RunnerReportKind,
};

/// The longest a live runner's stored beat is left unwritten.
pub const COARSE_MARK: Duration = Duration::from_secs(60);

/// What the ledger knows of a runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judgement {
    /// A beat arrived within the staleness threshold.
    Alive,
    /// The last beat arrived at least the threshold ago.
    Stale,
    /// No beat is held, and the ledger is too young to say.
    Unknown,
}

struct Entry {
    latest: RunnerReport,
    arrived: Instant,
    /// The beat last written, as [`content`], and when.
    written: Option<(String, Instant)>,
    /// `latest` has not been written.
    unwritten: bool,
}

/// A beat as the stored column compares it: everything but its time.
fn content(report: &RunnerReport) -> String {
    let mut report = report.clone();
    report.sent_at_ms = 0;
    report.to_json().unwrap_or_default()
}

pub struct RunnerBeatLedger {
    started: Instant,
    entries: Mutex<HashMap<String, Entry>>,
}

impl RunnerBeatLedger {
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            entries: Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Take `report`, which arrived at `now`, into the ledger. `true`: write
    /// it, and call [`Self::written`] once it is committed.
    pub fn admit(&self, report: &RunnerReport, now: Instant) -> bool {
        let mut entries = self.lock();
        let entry = entries.entry(report.session_id.clone()).or_insert_with(|| Entry {
            latest: report.clone(),
            arrived: now,
            written: None,
            unwritten: true,
        });
        entry.latest = report.clone();
        entry.arrived = now;
        entry.unwritten = true;
        if report.kind == RunnerReportKind::Ended {
            return true;
        }
        match &entry.written {
            None => true,
            Some((written, at)) => {
                *written != content(report) || now.saturating_duration_since(*at) >= COARSE_MARK
            }
        }
    }

    /// The latest beat of `session_id` was committed at `now`.
    pub fn written(&self, session_id: &str, now: Instant) {
        let mut entries = self.lock();
        let Some(entry) = entries.get_mut(session_id) else {
            return;
        };
        if entry.latest.kind == RunnerReportKind::Ended {
            entries.remove(session_id);
            return;
        }
        entry.written = Some((content(&entry.latest), now));
        entry.unwritten = false;
    }

    /// The latest beat of every session whose latest was not written.
    pub fn unwritten(&self) -> Vec<RunnerReport> {
        self.lock().values().filter(|e| e.unwritten).map(|e| e.latest.clone()).collect()
    }

    /// Whether the runner of `session_id` is stale at `now`.
    pub fn judge(&self, session_id: &str, now: Instant) -> Judgement {
        match self.lock().get(session_id) {
            Some(entry) if now.saturating_duration_since(entry.arrived) >= RUNNER_STALE_AFTER => {
                Judgement::Stale
            }
            Some(_) => Judgement::Alive,
            None if now.saturating_duration_since(self.started) < RUNNER_HEARTBEAT_INTERVAL => {
                Judgement::Unknown
            }
            None => Judgement::Stale,
        }
    }
}

impl RunnerBeatLedger {
    /// [`store_carried_report`], gated: a beat the stored one equals but for
    /// its time is held in memory and [`CarriedReport::Held`] is returned
    /// without touching the database. A report that does not read, or names
    /// another session, goes the stored path, which refuses it. The one path
    /// both sockets store a runner's report through, so they gate alike.
    ///
    /// # Errors
    ///
    /// As [`store_carried_report`].
    pub async fn store_carried(
        &self,
        pool: &ah_local_db::AnyPool,
        session_id: &str,
        report_json: &[u8],
    ) -> ah_local_db::Result<CarriedReport> {
        let gated = RunnerReport::from_json(report_json)
            .ok()
            .filter(|report| report.session_id == session_id);
        if let Some(report) = &gated {
            if !self.admit(report, Instant::now()) {
                return Ok(CarriedReport::Held);
            }
        }
        let stored = store_carried_report(pool, session_id, report_json).await?;
        // Only a report the obligation holds now (stored, or already the stored
        // one) is a write the next beats may skip: a refusal (no row yet,
        // another epoch, a terminal obligation) is asked again by each beat.
        if gated.is_some()
            && matches!(
                stored,
                CarriedReport::Recorded(
                    ah_local_db::RunnerReportRecording::Stored
                        | ah_local_db::RunnerReportRecording::Unchanged
                )
            )
        {
            self.written(session_id, Instant::now());
        }
        Ok(stored)
    }

    /// Write every beat held and not written (the daemon's shutdown).
    pub async fn flush(&self, pool: &ah_local_db::AnyPool) {
        for report in self.unwritten() {
            let Ok(json) = report.to_json() else {
                continue;
            };
            match store_carried_report(pool, &report.session_id, json.as_bytes()).await {
                Ok(_) => self.written(&report.session_id, Instant::now()),
                Err(error) => tracing::warn!(
                    session_id = %report.session_id,
                    %error,
                    "could not write the runner's latest heartbeat at shutdown"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::session_supervision::{RUNNER_REPORT_SCHEMA, RunnerContainmentState};

    fn beat(session: &str, kind: RunnerReportKind, sent_at_ms: u64, oom: u64) -> RunnerReport {
        RunnerReport {
            schema: RUNNER_REPORT_SCHEMA,
            kind,
            session_id: session.to_string(),
            execution_epoch: Some(1),
            runner_pid: 7,
            host_boot_id: "boot".to_string(),
            sent_at_ms,
            containment: RunnerContainmentState {
                cgroup: Some("/cg".to_string()),
                populated: Some(true),
                oom_kill: Some(oom),
                oom_group_kill: Some(0),
                unavailable: None,
            },
            end: None,
        }
    }

    /// Drive one session's beats every 5 s for `seconds` and count the
    /// writes the ledger asks for.
    fn writes_over(seconds: u64) -> u64 {
        let t0 = Instant::now();
        let ledger = RunnerBeatLedger::new(t0);
        let mut writes = 0;
        for second in (0..seconds).step_by(5) {
            let now = t0 + Duration::from_secs(second);
            if ledger.admit(
                &beat("s", RunnerReportKind::Heartbeat, second * 1000, 0),
                now,
            ) {
                ledger.written("s", now);
                writes += 1;
            }
        }
        writes
    }

    #[test]
    fn unchanged_beats_cause_at_most_one_commit_in_twelve() {
        // 600 s = 120 beats: the first write, then one each 60 s.
        let writes = writes_over(600);
        assert!(writes <= 120 / 12 + 1, "{writes} writes for 120 beats");
        assert!(writes >= 9, "the coarse mark is kept: {writes}");
    }

    #[test]
    fn a_change_and_an_end_record_are_written_at_once() {
        let t0 = Instant::now();
        let ledger = RunnerBeatLedger::new(t0);
        assert!(ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 1, 0), t0));
        ledger.written("s", t0);
        let t1 = t0 + Duration::from_secs(5);
        assert!(!ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 5001, 0), t1));
        let t2 = t0 + Duration::from_secs(10);
        assert!(
            ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 10001, 1), t2),
            "an OOM counter that moved is written at once"
        );
        ledger.written("s", t2);
        let t3 = t0 + Duration::from_secs(15);
        assert!(ledger.admit(&beat("s", RunnerReportKind::Ended, 15001, 1), t3));
        ledger.written("s", t3);
        assert!(ledger.unwritten().is_empty());
    }

    #[test]
    fn a_failed_write_is_asked_again_by_the_next_beat() {
        let t0 = Instant::now();
        let ledger = RunnerBeatLedger::new(t0);
        assert!(ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 1, 0), t0));
        // `written` is not called: the commit failed.
        assert!(ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 5001, 0), t0));
    }

    #[test]
    fn a_shutdown_lists_the_beats_not_written() {
        let t0 = Instant::now();
        let ledger = RunnerBeatLedger::new(t0);
        assert!(ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 1, 0), t0));
        ledger.written("s", t0);
        let t1 = t0 + Duration::from_secs(5);
        assert!(!ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 5001, 0), t1));
        let pending = ledger.unwritten();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].sent_at_ms, 5001);
    }

    #[test]
    fn a_restarted_daemon_waits_a_beat_before_it_judges_a_runner() {
        let t0 = Instant::now();
        let ledger = RunnerBeatLedger::new(t0);
        assert_eq!(
            ledger.judge("s", t0 + Duration::from_secs(1)),
            Judgement::Unknown
        );
        assert_eq!(
            ledger.judge("s", t0 + RUNNER_HEARTBEAT_INTERVAL),
            Judgement::Stale
        );
        let t1 = t0 + Duration::from_secs(6);
        ledger.admit(&beat("s", RunnerReportKind::Heartbeat, 1, 0), t1);
        assert_eq!(
            ledger.judge("s", t1 + Duration::from_secs(14)),
            Judgement::Alive
        );
        assert_eq!(ledger.judge("s", t1 + RUNNER_STALE_AFTER), Judgement::Stale);
    }
}
