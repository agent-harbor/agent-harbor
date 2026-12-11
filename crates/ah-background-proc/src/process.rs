// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Background process data structures and status tracking.
//!
//! This module defines the core types for tracking processes that have been
//! moved to the background (e.g., processes waiting for user input). It enables
//! agents to interact with these processes by tracking their state and providing
//! access to recent PTY output.
//!
//! # Process Lifecycle
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                  Background Process Lifecycle                    │
//! │                                                                  │
//! │  Process Started                                                 │
//! │       │                                                          │
//! │       v                                                          │
//! │  ┌─────────┐     ┌─────────────────┐     ┌────────────────────┐ │
//! │  │ Running │────>│ WaitingForInput │────>│ Terminated         │ │
//! │  └─────────┘     └─────────────────┘     │ (exit_code: i32?)  │ │
//! │       │                   │              └────────────────────┘ │
//! │       │                   │                       ▲             │
//! │       │                   └───────────────────────┘             │
//! │       └───────────────────────────────────────────┘             │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example
//!
//! ```
//! use ah_background_proc::{BackgroundProcess, ProcessStatus};
//! use std::time::{Duration, Instant};
//! use uuid::Uuid;
//!
//! // Create a new background process entry
//! let process = BackgroundProcess::new(
//!     12345,
//!     "npm install".to_string(),
//!     Duration::from_secs(300),
//! );
//!
//! // Check if the process is still active
//! assert!(matches!(process.status, ProcessStatus::Running));
//!
//! // Check if the process has exceeded its timeout
//! if process.is_expired() {
//!     // Process should be cleaned up
//! }
//! ```

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

use crate::snapshot::PtySnapshot;

/// Represents the current status of a background process.
///
/// Tracks whether the process is actively running, waiting for input,
/// or has terminated (either normally or due to an error).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessStatus {
    /// Process is currently running and producing output.
    Running,

    /// Process is blocked waiting for user input (e.g., password prompt,
    /// confirmation dialog, or interactive menu).
    WaitingForInput,

    /// Process has terminated, either by completing normally or being killed.
    /// The exit code is `None` if the process was terminated by a signal.
    Terminated {
        /// Exit code of the process, or `None` if terminated by signal.
        exit_code: Option<i32>,
    },
}

impl ProcessStatus {
    /// Returns `true` if the process is still active (Running or WaitingForInput).
    ///
    /// This is useful for determining whether the process can still receive input
    /// or needs to be removed from the manager.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            ProcessStatus::Running | ProcessStatus::WaitingForInput
        )
    }

    /// Returns `true` if the process is waiting for user input.
    #[must_use]
    pub fn is_waiting_for_input(&self) -> bool {
        matches!(self, ProcessStatus::WaitingForInput)
    }

    /// Returns `true` if the process has terminated.
    #[must_use]
    pub fn is_terminated(&self) -> bool {
        matches!(self, ProcessStatus::Terminated { .. })
    }

    /// Returns the exit code if the process has terminated, or `None` otherwise.
    #[must_use]
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            ProcessStatus::Terminated { exit_code } => *exit_code,
            _ => None,
        }
    }
}

/// Represents a process that has been moved to the background.
///
/// Background processes are typically those that are waiting for user input
/// (e.g., password prompts, confirmations) or long-running tasks that the
/// agent wants to monitor without blocking.
///
/// Each background process has a unique ID, timeout configuration, and
/// can store a snapshot of recent PTY output for the agent to review.
#[derive(Debug, Clone)]
pub struct BackgroundProcess {
    /// Unique identifier for this background process.
    pub id: Uuid,

    /// The id the **agent** was given for this process, and the one every
    /// `ah agent pty-snapshot|send-keys|kill` takes.
    ///
    /// A taken-over command already has an id the agent has seen: the live
    /// monitor's per-command id (`cmd-<uuid>`), printed by the
    /// `[AH-ANTI-HALT]` block. Keying the manager by a *second*, private UUID
    /// would make the block name an id that none of the commands it
    /// advertises accept, so the adopting caller passes the command's own id
    /// here ([`BackgroundProcessManager::adopt_prepared_as`]) and the
    /// registry resolves either. A plain registration with no such id gets
    /// its UUID's text, so there is always exactly one id to print.
    pub command_id: String,

    /// OS-level process ID.
    pub pid: u32,

    /// Human-readable name or command description.
    pub name: String,

    /// Timestamp when the process was registered with the manager, or last
    /// interacted with ([`Self::refresh_timeout`]) — the monotonic anchor of
    /// its auto-termination deadline.
    pub created_at: Instant,

    /// The same anchor on the wall clock. The auto-termination deadline is a
    /// **wall-clock** deadline (`specs/Agent-Anti-Halting.md` § "Cleanup
    /// Safety Guarantees" item 4): on macOS [`Instant`] does not advance while
    /// the machine sleeps, so a monotonic deadline alone would let a
    /// taken-over process outlive its timeout by however long the lid was
    /// closed. The monotonic anchor is kept beside it so a wall clock set
    /// backwards cannot postpone the deadline either: the process expires when
    /// **either** clock says the timeout has passed.
    pub wall_clock_anchor: SystemTime,

    /// Maximum duration the process can remain in the background before
    /// being considered expired and eligible for cleanup.
    pub timeout: Duration,

    /// Current status of the process.
    pub status: ProcessStatus,

    /// Last captured PTY snapshot containing recent output.
    /// This is `None` if no snapshot has been captured yet.
    pub last_snapshot: Option<PtySnapshot>,

    /// The hang classification the command was taken over under
    /// (`interactive`, …), when the owner recorded one. Carried into the
    /// inbox item when the command is handed to a person.
    pub classification: Option<String>,

    /// Whether the auto-termination deadline is suspended: the command is
    /// **with a person** (`ah agent ask-user`), who is not an agent that
    /// forgot it. While suspended the process never expires and
    /// [`Self::time_remaining`] reports the full timeout, which is what it
    /// gets back when it is handed back ([`Self::resume_deadline`]).
    pub deadline_suspended: bool,
}

impl BackgroundProcess {
    /// Create a new background process entry.
    ///
    /// The process is initialized with `Running` status and no PTY snapshot.
    /// The `created_at` timestamp is set to the current instant.
    ///
    /// # Arguments
    ///
    /// * `pid` - The OS-level process ID
    /// * `name` - Human-readable name or command description
    /// * `timeout` - Maximum duration before the process is considered expired
    ///
    /// # Example
    ///
    /// ```
    /// use ah_background_proc::BackgroundProcess;
    /// use std::time::Duration;
    ///
    /// let process = BackgroundProcess::new(
    ///     12345,
    ///     "npm install".to_string(),
    ///     Duration::from_secs(300),
    /// );
    /// assert_eq!(process.pid, 12345);
    /// ```
    #[must_use]
    pub fn new(pid: u32, name: String, timeout: Duration) -> Self {
        let id = Uuid::new_v4();
        Self {
            id,
            command_id: id.to_string(),
            pid,
            name,
            created_at: Instant::now(),
            wall_clock_anchor: SystemTime::now(),
            timeout,
            status: ProcessStatus::Running,
            last_snapshot: None,
            classification: None,
            deadline_suspended: false,
        }
    }

    /// [`Self::new`] with the id the agent was given for this command (see
    /// [`Self::command_id`]). An empty `command_id` falls back to the UUID's
    /// text, so the process always has one id that works.
    #[must_use]
    pub fn with_command_id(pid: u32, name: String, timeout: Duration, command_id: &str) -> Self {
        let mut process = Self::new(pid, name, timeout);
        if !command_id.trim().is_empty() {
            process.command_id = command_id.trim().to_string();
        }
        process
    }

    /// Create a new background process entry with a specific ID.
    ///
    /// This is primarily used for testing or when restoring state from persistence.
    ///
    /// # Arguments
    ///
    /// * `id` - The UUID to use for this process
    /// * `pid` - The OS-level process ID
    /// * `name` - Human-readable name or command description
    /// * `timeout` - Maximum duration before the process is considered expired
    #[must_use]
    pub fn with_id(id: Uuid, pid: u32, name: String, timeout: Duration) -> Self {
        Self {
            id,
            command_id: id.to_string(),
            pid,
            name,
            created_at: Instant::now(),
            wall_clock_anchor: SystemTime::now(),
            timeout,
            status: ProcessStatus::Running,
            last_snapshot: None,
            classification: None,
            deadline_suspended: false,
        }
    }

    /// Returns `true` if the process has exceeded its timeout duration.
    ///
    /// Expired processes are eligible for cleanup by the manager's
    /// `cleanup_expired` method.
    /// The deadline is wall-clock: time the machine spent asleep counts (see
    /// [`Self::wall_clock_anchor`]).
    /// A process whose deadline is suspended ([`Self::deadline_suspended`])
    /// never expires.
    #[must_use]
    pub fn is_expired(&self) -> bool {
        !self.deadline_suspended && self.elapsed_toward_timeout() > self.timeout
    }

    /// Returns the duration remaining before the process times out.
    ///
    /// Returns `Duration::ZERO` if the process has already expired, and the
    /// full timeout while its deadline is suspended.
    #[must_use]
    pub fn time_remaining(&self) -> Duration {
        if self.deadline_suspended {
            return self.timeout;
        }
        self.timeout.saturating_sub(self.elapsed_toward_timeout())
    }

    /// How much of the timeout has elapsed: the larger of the monotonic and
    /// the wall-clock time since the anchor, so sleep counts (wall clock) and
    /// a clock set backwards does not (monotonic).
    fn elapsed_toward_timeout(&self) -> Duration {
        let monotonic = self.created_at.elapsed();
        // A wall clock set backwards past the anchor reads as no time elapsed;
        // the monotonic reading then decides.
        let wall = SystemTime::now()
            .duration_since(self.wall_clock_anchor)
            .unwrap_or(Duration::ZERO);
        monotonic.max(wall)
    }

    /// Returns the time since the process was registered.
    #[must_use]
    pub fn age(&self) -> Duration {
        self.created_at.elapsed()
    }

    /// Update the process status.
    ///
    /// # Arguments
    ///
    /// * `status` - The new status for this process
    pub fn set_status(&mut self, status: ProcessStatus) {
        self.status = status;
    }

    /// Update the PTY snapshot with new captured output.
    ///
    /// # Arguments
    ///
    /// * `snapshot` - The new snapshot to store
    pub fn set_snapshot(&mut self, snapshot: PtySnapshot) {
        self.last_snapshot = Some(snapshot);
    }

    /// Reset the timeout, extending the process's lifetime.
    ///
    /// This is useful when the process shows activity and should not be
    /// considered expired yet.
    pub fn refresh_timeout(&mut self) {
        self.created_at = Instant::now();
        self.wall_clock_anchor = SystemTime::now();
    }

    /// Suspend the auto-termination deadline: the process is with a person.
    pub fn suspend_deadline(&mut self) {
        self.deadline_suspended = true;
    }

    /// Resume the auto-termination deadline with the **full** timeout,
    /// counted from now: the process is the agent's again, and the time it
    /// spent with a person is not held against it.
    pub fn resume_deadline(&mut self) {
        self.deadline_suspended = false;
        self.refresh_timeout();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test creating a new background process
    #[test]
    fn test_new_process() {
        let process =
            BackgroundProcess::new(12345, "test command".to_string(), Duration::from_secs(300));

        assert_eq!(process.pid, 12345);
        assert_eq!(process.name, "test command");
        assert_eq!(process.timeout, Duration::from_secs(300));
        assert!(matches!(process.status, ProcessStatus::Running));
        assert!(process.last_snapshot.is_none());
        assert!(!process.is_expired());
    }

    /// Test process with specific ID
    #[test]
    fn test_with_id() {
        let id = Uuid::new_v4();
        let process = BackgroundProcess::with_id(
            id,
            999,
            "specific id test".to_string(),
            Duration::from_secs(60),
        );

        assert_eq!(process.id, id);
        assert_eq!(process.pid, 999);
    }

    /// Test process expiration
    #[test]
    fn test_is_expired() {
        // Create a process with a very short timeout
        let mut process =
            BackgroundProcess::new(1, "short timeout".to_string(), Duration::from_millis(1));

        // Wait for it to expire
        std::thread::sleep(Duration::from_millis(10));

        assert!(process.is_expired());
        assert_eq!(process.time_remaining(), Duration::ZERO);

        // Refresh should reset the timeout
        process.refresh_timeout();
        assert!(!process.is_expired());
    }

    /// The deadline is wall-clock: time that passed on the wall clock but not
    /// on the monotonic clock (macOS sleep) still expires the process, and a
    /// wall clock set backwards does not postpone a monotonic expiry.
    #[test]
    fn test_expiry_counts_wall_clock_time() {
        let mut process =
            BackgroundProcess::new(1, "slept through".to_string(), Duration::from_secs(60));
        assert!(!process.is_expired());
        // The machine slept for two minutes: the wall clock moved, the
        // monotonic clock did not.
        process.wall_clock_anchor = SystemTime::now() - Duration::from_secs(120);
        assert!(process.is_expired(), "sleep time counts toward the timeout");
        assert_eq!(process.time_remaining(), Duration::ZERO);

        // A wall clock set backwards (anchor in the future) leaves the
        // monotonic reading in charge.
        let mut process =
            BackgroundProcess::new(2, "clock set back".to_string(), Duration::from_millis(1));
        process.wall_clock_anchor = SystemTime::now() + Duration::from_secs(3600);
        std::thread::sleep(Duration::from_millis(10));
        assert!(
            process.is_expired(),
            "a backwards wall clock does not postpone expiry"
        );

        // Interaction re-anchors both clocks.
        let mut process = BackgroundProcess::new(3, "touched".to_string(), Duration::from_secs(60));
        process.wall_clock_anchor = SystemTime::now() - Duration::from_secs(120);
        process.refresh_timeout();
        assert!(
            !process.is_expired(),
            "interaction resets the wall-clock anchor too"
        );
    }

    /// Test process status transitions
    #[test]
    fn test_status_transitions() {
        let mut process =
            BackgroundProcess::new(1, "status test".to_string(), Duration::from_secs(60));

        // Initial status should be Running
        assert!(process.status.is_active());
        assert!(!process.status.is_waiting_for_input());
        assert!(!process.status.is_terminated());

        // Transition to WaitingForInput
        process.set_status(ProcessStatus::WaitingForInput);
        assert!(process.status.is_active());
        assert!(process.status.is_waiting_for_input());

        // Transition to Terminated
        process.set_status(ProcessStatus::Terminated { exit_code: Some(0) });
        assert!(!process.status.is_active());
        assert!(process.status.is_terminated());
        assert_eq!(process.status.exit_code(), Some(0));
    }

    /// Test process snapshot update
    #[test]
    fn test_snapshot_update() {
        let mut process =
            BackgroundProcess::new(1, "snapshot test".to_string(), Duration::from_secs(60));

        assert!(process.last_snapshot.is_none());

        let snapshot = PtySnapshot::new(vec!["line 1".to_string(), "line 2".to_string()], 100);
        process.set_snapshot(snapshot);

        assert!(process.last_snapshot.is_some());
        let snap = process.last_snapshot.as_ref();
        // Use pattern matching to avoid clippy::unwrap_used
        if let Some(s) = snap {
            assert_eq!(s.recent_output.len(), 2);
            assert_eq!(s.total_bytes, 100);
        } else {
            panic!("Expected snapshot to be Some");
        }
    }

    /// Test ProcessStatus helper methods
    #[test]
    fn test_process_status_helpers() {
        let running = ProcessStatus::Running;
        assert!(running.is_active());
        assert!(!running.is_waiting_for_input());
        assert!(!running.is_terminated());
        assert_eq!(running.exit_code(), None);

        let waiting = ProcessStatus::WaitingForInput;
        assert!(waiting.is_active());
        assert!(waiting.is_waiting_for_input());
        assert!(!waiting.is_terminated());

        let terminated_success = ProcessStatus::Terminated { exit_code: Some(0) };
        assert!(!terminated_success.is_active());
        assert!(terminated_success.is_terminated());
        assert_eq!(terminated_success.exit_code(), Some(0));

        let terminated_signal = ProcessStatus::Terminated { exit_code: None };
        assert!(!terminated_signal.is_active());
        assert!(terminated_signal.is_terminated());
        assert_eq!(terminated_signal.exit_code(), None);

        let terminated_error = ProcessStatus::Terminated { exit_code: Some(1) };
        assert_eq!(terminated_error.exit_code(), Some(1));
    }

    /// Test process age tracking
    #[test]
    fn test_age_tracking() {
        let process = BackgroundProcess::new(1, "age test".to_string(), Duration::from_secs(300));

        // Age should be very small initially
        assert!(process.age() < Duration::from_millis(100));

        // Sleep a bit and verify age increases
        std::thread::sleep(Duration::from_millis(10));
        assert!(process.age() >= Duration::from_millis(10));
    }

    /// Test process status serialization
    #[test]
    fn test_status_serialization() {
        let statuses = vec![
            ProcessStatus::Running,
            ProcessStatus::WaitingForInput,
            ProcessStatus::Terminated { exit_code: Some(0) },
            ProcessStatus::Terminated {
                exit_code: Some(-1),
            },
            ProcessStatus::Terminated { exit_code: None },
        ];

        for status in statuses {
            let json = serde_json::to_string(&status);
            assert!(json.is_ok(), "Failed to serialize {:?}", status);

            let restored: Result<ProcessStatus, _> =
                serde_json::from_str(json.as_ref().map_or("", |s| s.as_str()));
            assert!(restored.is_ok(), "Failed to deserialize {:?}", status);
            assert_eq!(restored.ok(), Some(status));
        }
    }

    /// A suspended deadline never expires and reports the full timeout; a
    /// resumed one runs again from the full timeout, counted from the
    /// resumption rather than from the original anchor.
    #[test]
    fn a_suspended_deadline_never_expires_and_resumes_in_full() {
        let timeout = Duration::from_millis(50);
        let mut process = BackgroundProcess::new(1, "passwd".to_string(), timeout);
        process.suspend_deadline();
        std::thread::sleep(timeout * 3);
        assert!(!process.is_expired());
        assert_eq!(process.time_remaining(), timeout);

        process.resume_deadline();
        assert!(!process.deadline_suspended);
        assert!(
            !process.is_expired(),
            "the old anchor is not held against it"
        );
        std::thread::sleep(timeout * 2);
        assert!(process.is_expired(), "a resumed deadline runs again");
    }

    /// A process expires once it has *exceeded* its timeout: with exactly its
    /// whole timeout used, it is at its deadline, not past it; any time beyond
    /// that expires it. Both anchors are set ahead of now so that both clocks
    /// read no time used toward a zero timeout: the wall clock through the
    /// backwards-clock fallback in `elapsed_toward_timeout`, the monotonic
    /// clock because `Instant::elapsed` saturates at zero for a later instant.
    #[test]
    fn a_process_at_its_deadline_has_not_yet_exceeded_it() {
        let mut process = BackgroundProcess::new(1, "on its deadline".to_string(), Duration::ZERO);
        process.created_at = Instant::now() + Duration::from_secs(3600);
        process.wall_clock_anchor = SystemTime::now() + Duration::from_secs(3600);
        assert_eq!(process.time_remaining(), Duration::ZERO);
        assert!(
            !process.is_expired(),
            "a used-up timeout is not yet exceeded"
        );

        process.created_at = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .expect("an instant a millisecond ago");
        assert!(
            process.is_expired(),
            "a millisecond past the deadline expires it"
        );
    }
}
