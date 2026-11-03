// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which step of its cold start the daemon is in, and how long each took.
//!
//! Between taking the instance lock and publishing its PID file the daemon
//! awaits a long sequence of subsystems (database open and migration, the REST
//! stack and its workers, several reconcilers, the task manager, the socket
//! binds). When that takes long, a client sees only "no PID file yet", and a
//! hot-upgrade coordinator saw only the hand-over phase `starting`: on a busy
//! fleet host a successor stayed in `starting` for more than ten minutes with
//! nothing saying where (issue
//! `2026-10-29-hot-upgrade-successor-stuck-starting`).
//!
//! [`StartupProgress`] names every step as it begins. It logs each finished
//! step with its duration (a warning when a step is slow), and while the daemon
//! is a hot-upgrade successor that has committed, it writes the current step as
//! the `detail` of the `starting` hand-over record, so the coordinator's
//! progress lines and its error messages name the step the successor is in.

use std::time::{Duration, Instant};

use tracing::{info, warn};

use super::handover::{HandoverPhase, SuccessorHandover};

/// A step that takes at least this long is logged as a warning: every step on
/// the readiness path is expected to take well under a second.
const SLOW_STEP: Duration = Duration::from_secs(5);

/// See the module documentation.
pub(crate) struct StartupProgress {
    started: Instant,
    current: Option<(&'static str, Instant)>,
    /// The hand-over record to report into, while this daemon is a committed
    /// hot-upgrade successor that has not yet published its PID file.
    handover: Option<SuccessorHandover>,
}

impl StartupProgress {
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            current: None,
            handover: None,
        }
    }

    /// Report the following steps into `handover` as `starting` details. The
    /// current step, if any, is recorded right away.
    pub(crate) fn report_into(&mut self, handover: SuccessorHandover) {
        if let Some((name, _)) = self.current {
            handover.record(HandoverPhase::Starting, Some(self.describe(name)));
        }
        self.handover = Some(handover);
    }

    /// Finish the current step (if any) and begin `name`.
    pub(crate) fn step(&mut self, name: &'static str) {
        self.finish_current();
        self.current = Some((name, Instant::now()));
        if let Some(handover) = self.handover.as_ref() {
            handover.record(HandoverPhase::Starting, Some(self.describe(name)));
        }
    }

    /// Finish the last step and stop reporting into the hand-over record (the
    /// caller records `serving` itself once the PID file is written; nothing
    /// may overwrite it afterwards). Returns the whole startup duration.
    pub(crate) fn finish(&mut self) -> Duration {
        self.finish_current();
        self.handover = None;
        let total = self.started.elapsed();
        info!(
            elapsed_ms = total.as_millis() as u64,
            "daemon startup complete; PID file published"
        );
        total
    }

    fn describe(&self, name: &str) -> String {
        format!(
            "startup step: {name} (began {}s into startup)",
            self.started.elapsed().as_secs()
        )
    }

    fn finish_current(&mut self) {
        let Some((name, began)) = self.current.take() else {
            return;
        };
        let elapsed = began.elapsed();
        let elapsed_ms = elapsed.as_millis() as u64;
        if elapsed >= SLOW_STEP {
            warn!(
                step = name,
                elapsed_ms, "daemon startup step was slow; it delays the PID file"
            );
        } else {
            info!(step = name, elapsed_ms, "daemon startup step finished");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::handover::read_handover_record;

    #[test]
    #[serial_test::parallel(env)]
    fn steps_are_reported_into_the_handover_record_until_finished() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let handover = SuccessorHandover::new(&pid_file, 4242);
        handover.commit(|| Ok(())).unwrap();

        let mut progress = StartupProgress::new();
        progress.step("opening the database");
        progress.report_into(handover.clone());
        let record = read_handover_record(&pid_file).unwrap();
        assert_eq!(record.phase, HandoverPhase::Starting);
        assert!(
            record.detail.as_deref().unwrap().contains("opening the database"),
            "{record:?}"
        );

        progress.step("binding sockets");
        let record = read_handover_record(&pid_file).unwrap();
        assert!(
            record.detail.as_deref().unwrap().contains("binding sockets"),
            "{record:?}"
        );

        progress.finish();
        handover.record(HandoverPhase::Serving, None);
        // Nothing after `finish` may overwrite `serving`.
        progress.step("after the PID file");
        assert_eq!(
            read_handover_record(&pid_file).unwrap().phase,
            HandoverPhase::Serving
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn without_a_handover_steps_only_log() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let mut progress = StartupProgress::new();
        progress.step("one");
        progress.step("two");
        progress.finish();
        assert!(read_handover_record(&pid_file).is_none());
    }
}
