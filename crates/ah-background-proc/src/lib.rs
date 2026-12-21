// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive background process management for agent systems.
//!
//! This crate provides infrastructure for managing processes that have been
//! moved to the background, typically because they are waiting for user input
//! (password prompts, confirmations, interactive menus) or are long-running
//! tasks that need to be monitored without blocking.
//!
//! # Overview
//!
//! When an AI agent runs commands that require interaction, those processes
//! can be moved to the background and tracked by the [`BackgroundProcessManager`].
//! The manager provides:
//!
//! - **Process tracking**: Register processes with unique IDs and track their state
//! - **PTY snapshots**: Capture recent terminal output for agent review
//! - **Key sending**: Send keyboard input (text and control keys) to processes
//! - **Response generation**: Create structured responses to help agents interact
//! - **Automatic cleanup**: Expire processes that exceed their timeout
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                        Agent System                                      │
//! │                                                                          │
//! │  ┌───────────────────────────────────────────────────────────────────┐  │
//! │  │                   BackgroundProcessManager                        │  │
//! │  │                                                                    │  │
//! │  │  ┌─────────────────────────────────────────────────────────────┐  │  │
//! │  │  │  processes: HashMap<Uuid, BackgroundProcess>                 │  │  │
//! │  │  │                                                              │  │  │
//! │  │  │  ┌────────────────┐  ┌────────────────┐  ┌────────────────┐ │  │  │
//! │  │  │  │ BackgroundProc │  │ BackgroundProc │  │ BackgroundProc │ │  │  │
//! │  │  │  │                │  │                │  │                │ │  │  │
//! │  │  │  │ - id: Uuid     │  │ - id: Uuid     │  │ - id: Uuid     │ │  │  │
//! │  │  │  │ - pid: u32     │  │ - pid: u32     │  │ - pid: u32     │ │  │  │
//! │  │  │  │ - name: String │  │ - name: String │  │ - name: String │ │  │  │
//! │  │  │  │ - status       │  │ - status       │  │ - status       │ │  │  │
//! │  │  │  │ - snapshot     │  │ - snapshot     │  │ - snapshot     │ │  │  │
//! │  │  │  └────────────────┘  └────────────────┘  └────────────────┘ │  │  │
//! │  │  └─────────────────────────────────────────────────────────────┘  │  │
//! │  │                                                                    │  │
//! │  │  Operations:                                                       │  │
//! │  │  - register(pid, name) -> Uuid                                     │  │
//! │  │  - get(id) -> Option<&BackgroundProcess>                          │  │
//! │  │  - list() -> Vec<&BackgroundProcess>                              │  │
//! │  │  - remove(id) -> Option<BackgroundProcess>                        │  │
//! │  │  - cleanup_expired() -> Vec<BackgroundProcess>                    │  │
//! │  └───────────────────────────────────────────────────────────────────┘  │
//! │                                                                          │
//! │  ┌───────────────────┐  ┌───────────────────┐  ┌───────────────────┐   │
//! │  │    PtySnapshot    │  │    Key Sending    │  │  Agent Response   │   │
//! │  │                   │  │                   │  │                   │   │
//! │  │ - recent_output   │  │ - send_keys()     │  │ - summary         │   │
//! │  │ - total_bytes     │  │ - send_special_key│  │ - instructions    │   │
//! │  │ - timestamp       │  │ - SpecialKey enum │  │ - available_acts  │   │
//! │  └───────────────────┘  └───────────────────┘  └───────────────────┘   │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Quick Start
//!
//! ```
//! use ah_background_proc::{
//!     BackgroundProcessManager, ManagerConfig, ProcessStatus, PtySnapshot,
//! };
//! use std::time::Duration;
//!
//! // Create a manager with custom configuration
//! let config = ManagerConfig::default()
//!     .with_timeout(Duration::from_secs(300))
//!     .with_max_processes(50);
//!
//! let mut manager = BackgroundProcessManager::new(config);
//!
//! // Register a process that's waiting for a password
//! let id = manager.register(12345, "ssh user@host".to_string());
//!
//! // Update with snapshot showing the prompt
//! let snapshot = PtySnapshot::new(
//!     vec!["Password: ".to_string()],
//!     100,
//! );
//! manager.update_snapshot(id, snapshot);
//! manager.update_status(id, ProcessStatus::WaitingForInput);
//!
//! // Get the process and generate an agent response
//! if let Some(process) = manager.get(id) {
//!     let response = process.generate_agent_response();
//!     println!("Status: {}", response.summary);
//!     for action in &response.available_actions {
//!         println!("  - {}", action);
//!     }
//! }
//! ```
//!
//! # Sending Input
//!
//! Once you have a PTY file descriptor, you can send input to a process:
//!
//! ```no_run
//! use ah_background_proc::keys::{send_keys, send_special_key, send_response, SpecialKey};
//!
//! // Assume pty_fd is the PTY master file descriptor
//! let pty_fd = 3;
//!
//! // Send a password followed by Enter
//! send_response(pty_fd, "my_password").expect("Failed to send password");
//!
//! // Or send raw text without Enter
//! send_keys(pty_fd, "some text").expect("Failed to send text");
//!
//! // Send Ctrl-C to interrupt
//! send_special_key(pty_fd, SpecialKey::CtrlC).expect("Failed to send Ctrl-C");
//! ```
//!
//! # Process Lifecycle
//!
//! Processes go through the following states:
//!
//! 1. **Running**: Process is executing normally
//! 2. **WaitingForInput**: Process is blocked waiting for user input
//! 3. **Terminated**: Process has exited (with or without an exit code)
//!
//! The manager can automatically clean up expired and terminated processes
//! via [`BackgroundProcessManager::cleanup_expired`].
//!
//! # Safety
//!
//! This crate denies the use of `unwrap` and `expect` to ensure robust
//! error handling throughout the codebase.
//!
//! # Related Crates
//!
//! - `ah-recorder`: Session recording and PTY management
//! - `ah-proc-contain`: Process containment and group management
//! - `ah-proc-inspect`: Process inspection utilities

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod block;
pub mod keys;
pub mod manager;
pub mod process;
pub mod response;
pub mod snapshot;

/// A command the agent backgrounded itself: registered, never taken over.
#[cfg(unix)]
pub(crate) mod agent_owned;
/// Process-tree containment for taken-over commands (`ah-proc-contain`).
#[cfg(unix)]
pub mod containment;
/// The recorder control endpoint the `ah agent` background commands speak to.
#[cfg(unix)]
pub mod control;
/// Handing a taken-over command to a person and back (`ah agent ask-user`).
#[cfg(unix)]
pub mod handover;
/// Crash-recovery process leases and the orphan-reaping sweep.
#[cfg(unix)]
pub mod lease;
/// The terminal (PTY screen buffer + writable master) of a taken-over command.
#[cfg(unix)]
pub mod pty_screen;
#[cfg(unix)]
pub(crate) mod taken_over;

// Re-export commonly used types for convenience
pub use block::{AntiHaltBlock, SYNTHETIC_EXIT_CODE};
pub use keys::{
    KeySegment, KeySendError, KeySequence, MAX_PERSON_KEYS_BYTES, PersonKeys, RawFd, SpecialKey,
    key_to_bytes, send_keys, send_response, send_special_key,
};
pub use manager::{
    BackgroundProcessManager, DEFAULT_MAX_PROCESSES, DEFAULT_TIMEOUT, ManagerConfig,
};
pub use process::{BackgroundProcess, ProcessStatus};
pub use response::{AgentResponse, DetailedAgentResponse, SnapshotInfo, available_special_keys};
pub use snapshot::{DEFAULT_MAX_LINES, PtySnapshot, PtySnapshotData};

#[cfg(unix)]
pub use containment::{ContainmentError, HostProcess, TreeContainment, host_process};
#[cfg(unix)]
pub use control::{
    BackgroundControl, BackgroundEntry, BackgroundOrigin, ControlAnswer, ControlClientError,
    ControlEndpoint, ControlOp, TerminalWatch, WatchFrame, WatchFrames, WatchOutcome,
};
#[cfg(unix)]
pub use handover::{
    CommandExit, EXIT_REPORT_GRACE, HandoverError, HandoverItem, HandoverObserver, HandoverRefusal,
    HandoverTransition,
};
#[cfg(unix)]
pub use lease::{
    DAEMON_SWEEP_PERIOD, LeaseJournal, Liveness, OWNER_PROBE_ATTEMPTS, ProcessIdentity,
    REAP_BUDGET_OVERRUN, ReapReport, SESSION_ID_ENV, SESSION_START_REAP_BUDGET,
    STARTUP_REAP_BUDGET, SWEEP_INTERVAL, SessionLease, current_boot_id, reap_orphaned_leases,
    reap_orphaned_leases_and_stamp, reap_orphaned_leases_and_stamp_in, reap_orphaned_leases_if_due,
    reap_orphaned_leases_if_due_in, reap_orphaned_leases_in,
};
#[cfg(unix)]
pub use manager::{InteractError, PreparedTakeover, TakeoverError};
#[cfg(unix)]
pub use pty_screen::{ScreenWatch, TerminalSession, WATCH_QUEUE_CHUNKS};

/// Resolving a helper program the tests spawn.
///
/// Nothing may hardcode `/bin/<tool>` or `/usr/bin/<tool>`: a NixOS host has
/// no `/bin` beyond `sh` and no `/usr/bin` at all, so such a path fails to
/// spawn with `NotFound` — which, where the result is an `Option`, reads
/// exactly like "the process is gone" and turns a liveness assertion into a
/// tautology. Every helper is resolved from `PATH` instead, and a missing
/// one is a broken environment rather than a test result.
#[cfg(all(test, unix))]
pub(crate) mod test_tools {
    use std::path::PathBuf;

    /// The first `name` on `PATH`, or `None`.
    pub(crate) fn on_path(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    }

    /// The first `name` on `PATH`; panics with the `PATH` searched if there
    /// is none.
    pub(crate) fn require_on_path(name: &str) -> PathBuf {
        on_path(name).unwrap_or_else(|| {
            panic!(
                "these tests spawn `{name}`, which is not on PATH (PATH={:?})",
                std::env::var_os("PATH")
            )
        })
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use std::time::Duration;

    /// Integration test: Full workflow from registration to response generation.
    #[test]
    fn test_full_workflow() {
        // Create a manager
        let mut manager = BackgroundProcessManager::default();

        // Register a process
        let id = manager.register(12345, "npm install dependencies".to_string());

        // Verify it was registered
        assert_eq!(manager.len(), 1);
        let process = manager.get(id);
        assert!(process.is_some());

        // Update status to waiting for input
        manager.update_status(id, ProcessStatus::WaitingForInput);

        // Add a snapshot
        let snapshot = PtySnapshot::new(
            vec![
                "Installing packages...".to_string(),
                "Do you want to proceed? [y/N]".to_string(),
            ],
            100,
        );
        manager.update_snapshot(id, snapshot);

        // Generate a response
        if let Some(process) = manager.get(id) {
            let response = process.generate_agent_response();

            // Verify the response captures the state correctly
            assert!(response.summary.contains("waiting"));
            assert!(response.needs_attention());
            assert!(!response.available_actions.is_empty());

            // The detailed response should include the output
            let detailed = process.generate_detailed_response();
            assert_eq!(detailed.recent_output.len(), 2);
            assert!(detailed.snapshot_info.is_some());
            if let Some(ref info) = detailed.snapshot_info {
                assert!(info.appears_to_need_input);
            }
        } else {
            panic!("Process not found");
        }

        // Mark as terminated
        manager.update_status(id, ProcessStatus::Terminated { exit_code: Some(0) });

        // Cleanup should remove the terminated process
        let cleaned = manager.cleanup_expired();
        assert_eq!(cleaned.len(), 1);
        assert!(manager.is_empty());
    }

    /// Integration test: Key sending bytes are correct.
    #[test]
    fn test_key_bytes_correctness() {
        // Verify standard control character mappings
        assert_eq!(key_to_bytes(SpecialKey::Enter), &[0x0D]); // CR
        assert_eq!(key_to_bytes(SpecialKey::CtrlC), &[0x03]); // ETX
        assert_eq!(key_to_bytes(SpecialKey::CtrlD), &[0x04]); // EOT
        assert_eq!(key_to_bytes(SpecialKey::CtrlZ), &[0x1A]); // SUB
        assert_eq!(key_to_bytes(SpecialKey::Tab), &[0x09]); // HT
        assert_eq!(key_to_bytes(SpecialKey::Escape), &[0x1B]); // ESC
    }

    /// Integration test: Process expiration works correctly.
    #[test]
    fn test_process_expiration() {
        let config = ManagerConfig::default().with_timeout(Duration::from_millis(10));
        let mut manager = BackgroundProcessManager::new(config);

        // Register two processes
        let _id1 = manager.register(1, "process 1".to_string());
        let _id2 = manager.register(2, "process 2".to_string());

        assert_eq!(manager.len(), 2);

        // Wait for expiration
        std::thread::sleep(Duration::from_millis(50));

        // Both should be expired
        let expired = manager.cleanup_expired();
        assert_eq!(expired.len(), 2);
        assert!(manager.is_empty());
    }

    /// Integration test: Snapshot input detection.
    #[test]
    fn test_snapshot_input_detection() {
        // Various prompt patterns should be detected
        let prompts = [
            "Password: ",
            "Enter passphrase for key:",
            "Do you want to continue? [Y/n]",
            "Press Enter to continue...",
            "Username:",
        ];

        for prompt in prompts {
            let snapshot = PtySnapshot::new(vec![prompt.to_string()], 50);
            assert!(
                snapshot.appears_to_need_input(),
                "Should detect prompt: {}",
                prompt
            );
        }

        // Regular output should not be detected as a prompt
        let regular = PtySnapshot::new(vec!["Build successful".to_string()], 20);
        assert!(!regular.appears_to_need_input());
    }

    /// Integration test: Manager filtering methods.
    #[test]
    fn test_manager_filtering() {
        let mut manager = BackgroundProcessManager::default();

        // Register processes in different states
        let id1 = manager.register(1, "running".to_string());
        let id2 = manager.register(2, "waiting".to_string());
        let id3 = manager.register(3, "terminated".to_string());

        manager.update_status(id2, ProcessStatus::WaitingForInput);
        manager.update_status(id3, ProcessStatus::Terminated { exit_code: Some(0) });

        // Test list_active
        let active = manager.list_active();
        assert_eq!(active.len(), 2);

        // Test list_waiting_for_input
        let waiting = manager.list_waiting_for_input();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].id, id2);

        // Test find_by_pid
        let found = manager.find_by_pid(1);
        assert!(found.is_some());
        if let Some(p) = found {
            assert_eq!(p.id, id1);
        }
    }

    /// Integration test: Response serialization roundtrip.
    #[test]
    fn test_response_serialization() {
        let process =
            BackgroundProcess::new(12345, "test command".to_string(), Duration::from_secs(60));

        let response = process.generate_agent_response();

        // Serialize to JSON
        let json = serde_json::to_string(&response);
        assert!(json.is_ok(), "Failed to serialize response");

        // Deserialize back
        let json_str = match &json {
            Ok(s) => s.as_str(),
            Err(_) => "",
        };
        let restored: Result<AgentResponse, _> = serde_json::from_str(json_str);
        assert!(restored.is_ok(), "Failed to deserialize response");

        if let Ok(r) = restored {
            assert_eq!(r.summary, response.summary);
            assert_eq!(r.instructions.len(), response.instructions.len());
        }
    }

    /// Integration test: Detailed response includes timing info.
    #[test]
    fn test_detailed_response_timing() {
        let process = BackgroundProcess::new(12345, "test".to_string(), Duration::from_secs(300));

        let detailed = process.generate_detailed_response();

        // Time remaining should be close to timeout
        assert!(detailed.time_remaining_secs >= 299);
        assert!(detailed.time_remaining_secs <= 300);

        // Age should be very small
        assert!(detailed.age_secs < 1);
    }
}
