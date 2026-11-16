// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Status View Model - for displaying fence status and per-host summaries.
//!
//! This module provides the view model types for the TUI's fleet status display,
//! supporting the M9 Observability milestone's "read-only mode" requirements.
//!
//! # Overview
//!
//! The fleet status display shows:
//! - Fence synchronization status (pending, in-progress, completed, failed, timeout)
//! - Per-host execution summaries in a table format
//! - Session metadata (fleet name, leader, timestamps)
//!
//! # REST API Integration
//!
//! Data is fetched from:
//! - `GET /api/v1/sessions/{id}/info` - Returns `SessionInfoResponse` with fleet info
//!
//! The view model converts REST API types to display-friendly representations.
//!
//! # References
//!
//! - Multi-OS Testing spec: `specs/Multi-OS-Testing.md`
//! - Fence types: `ah_domain_types::FenceState`, `ah_domain_types::FenceMetadata`
//! - REST types: `ah_rest_api_contract::{SessionInfoResponse, FleetInfo, FollowerInfo}`

use ah_domain_types::{FenceMetadata, FenceState, HostExecutionResult, OperatingSystem};
use ah_rest_api_contract::{FleetInfo, FollowerInfo, SessionInfoResponse, SessionStatus};
use ah_rest_client::RestClient;
use chrono::{DateTime, Utc};

/// View model for the overall fleet status display.
///
/// This is the top-level type that aggregates all fleet status information
/// for rendering in the TUI.
#[derive(Debug, Clone, PartialEq)]
pub struct FleetStatusViewModel {
    /// Session identifier
    pub session_id: String,

    /// Current session status
    pub session_status: SessionStatusVM,

    /// Fleet metadata (leader, name)
    pub fleet_info: FleetInfoVM,

    /// Current fence synchronization status
    pub fence_status: FenceStatusVM,

    /// Per-host execution summaries
    pub host_summaries: Vec<HostSummaryVM>,

    /// Timestamp when the data was last fetched
    pub last_updated: Option<DateTime<Utc>>,

    /// Error message if the last fetch failed
    pub error: Option<String>,

    /// Whether a refresh is in progress
    pub is_refreshing: bool,
}

impl Default for FleetStatusViewModel {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            session_status: SessionStatusVM::Unknown,
            fleet_info: FleetInfoVM::default(),
            fence_status: FenceStatusVM::default(),
            host_summaries: Vec::new(),
            last_updated: None,
            error: None,
            is_refreshing: false,
        }
    }
}

impl FleetStatusViewModel {
    /// Create a new view model for the given session ID.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Default::default()
        }
    }

    /// Update from a REST API response.
    pub fn update_from_response(&mut self, response: SessionInfoResponse) {
        self.session_id = response.id;
        self.session_status = SessionStatusVM::from(response.status);
        self.fleet_info = FleetInfoVM::from(response.fleet);
        self.last_updated = Some(Utc::now());
        self.error = None;
        self.is_refreshing = false;
    }

    /// Update fence metadata from domain types.
    pub fn update_fence(&mut self, fence: Option<&FenceMetadata>) {
        self.fence_status = match fence {
            Some(f) => FenceStatusVM::from(f),
            None => FenceStatusVM::default(),
        };
    }

    /// Update host summaries from execution results.
    pub fn update_host_results(&mut self, results: &[HostExecutionResult]) {
        self.host_summaries = results.iter().map(HostSummaryVM::from).collect();
    }

    /// Set an error message.
    pub fn set_error(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
        self.is_refreshing = false;
    }

    /// Mark as refreshing.
    pub fn set_refreshing(&mut self, refreshing: bool) {
        self.is_refreshing = refreshing;
    }

    /// Check if any host has failed.
    pub fn has_failures(&self) -> bool {
        self.host_summaries.iter().any(|h| h.exit_code != 0)
    }

    /// Get the count of successful hosts.
    pub fn success_count(&self) -> usize {
        self.host_summaries.iter().filter(|h| h.exit_code == 0).count()
    }

    /// Get the count of failed hosts.
    pub fn failure_count(&self) -> usize {
        self.host_summaries.iter().filter(|h| h.exit_code != 0).count()
    }

    /// Get the total host count.
    pub fn total_hosts(&self) -> usize {
        self.host_summaries.len()
    }

    /// Update host summaries from the fleet info's follower list.
    ///
    /// This is used when we have a REST API response but no direct execution results.
    pub fn update_from_followers(&mut self, followers: &[FollowerInfo]) {
        self.host_summaries = followers.iter().map(HostSummaryVM::from).collect();
    }

    /// Fetch session info from the REST API and update the view model.
    ///
    /// This is an async operation that fetches data from the REST server
    /// and updates the view model with the response.
    ///
    /// # Arguments
    ///
    /// * `client` - The REST client to use for fetching data
    ///
    /// # Returns
    ///
    /// * `Ok(())` if the fetch and update succeeded
    /// * `Err(String)` with an error message if the fetch failed
    ///
    /// # Example
    ///
    /// ```ignore
    /// let mut vm = FleetStatusViewModel::new("session-123");
    /// if let Err(e) = vm.fetch_session_info(&rest_client).await {
    ///     eprintln!("Failed to fetch session info: {}", e);
    /// }
    /// ```
    pub async fn fetch_session_info(&mut self, client: &RestClient) -> Result<(), String> {
        self.set_refreshing(true);

        match client.get_session_info(&self.session_id).await {
            Ok(response) => {
                // Also update host summaries from the fleet's followers
                let followers: Vec<FollowerInfo> = response.fleet.followers.clone();
                self.update_from_response(response);
                self.update_from_followers(&followers);
                Ok(())
            }
            Err(e) => {
                let error_msg = format!("Failed to fetch session info: {}", e);
                self.set_error(&error_msg);
                Err(error_msg)
            }
        }
    }
}

/// Session status for display purposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionStatusVM {
    /// Session is queued for execution
    Queued,
    /// Session is provisioning resources
    Provisioning,
    /// Session is actively running
    Running,
    /// Session is pausing
    Pausing,
    /// Session is paused
    Paused,
    /// Session is resuming
    Resuming,
    /// Session is stopping
    Stopping,
    /// Session has stopped
    Stopped,
    /// Session completed successfully
    Completed,
    /// Session failed
    Failed,
    /// Session was cancelled
    Cancelled,
    /// The session's work ended and its resources have not been released.
    Finished,
    /// The session's resources were released, with no outcome recorded.
    Reclaimed,
    /// The session's execution was lost (host, recorder or agent process
    /// gone) and nobody decided it: dormant and resumable, like `Stopped`.
    Interrupted,
    /// Status is unknown
    #[default]
    Unknown,
}

impl SessionStatusVM {
    /// Get a display label for this status.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Provisioning => "Provisioning",
            Self::Running => "Running",
            Self::Pausing => "Pausing",
            Self::Paused => "Paused",
            Self::Resuming => "Resuming",
            Self::Stopping => "Stopping",
            Self::Stopped => "Stopped",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::Finished => "Finished",
            Self::Reclaimed => "Reclaimed",
            Self::Interrupted => "Interrupted",
            Self::Unknown => "Unknown",
        }
    }

    /// Get a status indicator symbol.
    ///
    /// Returns an ASCII-safe indicator:
    /// - `[ ]` for pending/queued states
    /// - `[>]` for in-progress states
    /// - `[+]` for success states
    /// - `[!]` for failure/error states
    /// - `[?]` for unknown states
    pub fn indicator(&self) -> &'static str {
        match self {
            Self::Queued => "[ ]",
            Self::Provisioning => "[>]",
            Self::Running => "[>]",
            Self::Pausing => "[>]",
            Self::Paused => "[-]",
            Self::Resuming => "[>]",
            Self::Stopping => "[>]",
            Self::Stopped => "[-]",
            Self::Completed => "[+]",
            Self::Failed => "[!]",
            // `[+]`, not `[!]`: the work ended and nothing went wrong that
            // this status knows about. The verdict, if there is one, arrives
            // as a separate status.
            Self::Finished => "[+]",
            // `[-]`, matching `Stopped`: the substrate is gone, which is a
            // dormant end rather than a successful one.
            Self::Reclaimed => "[-]",
            // `[-]`, matching `Stopped`: dormant, not ended.
            Self::Interrupted => "[-]",
            Self::Cancelled => "[x]",
            Self::Unknown => "[?]",
        }
    }

    /// Check if this is a terminal state (no more updates expected).
    ///
    /// Mirrors `ah_rest_api_contract::SessionStatus::is_terminal`. It is a
    /// separate `matches!` because this is a *display* enum with its own
    /// `Unknown` variant, which the contract has no counterpart for; keep the
    /// two in step.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Stopped
                | Self::Completed
                | Self::Failed
                | Self::Cancelled
                | Self::Finished
                | Self::Reclaimed
                | Self::Interrupted
        )
    }

    /// Check if this is an active/running state.
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Provisioning | Self::Running | Self::Pausing | Self::Resuming | Self::Stopping
        )
    }
}

impl From<SessionStatus> for SessionStatusVM {
    fn from(status: SessionStatus) -> Self {
        match status {
            SessionStatus::Queued => Self::Queued,
            SessionStatus::Provisioning => Self::Provisioning,
            SessionStatus::Running => Self::Running,
            SessionStatus::Pausing => Self::Pausing,
            // A budget pause shows as a pause on the fleet status line.
            SessionStatus::Paused | SessionStatus::PausedByBudget => Self::Paused,
            SessionStatus::Resuming => Self::Resuming,
            SessionStatus::Stopping => Self::Stopping,
            SessionStatus::Stopped => Self::Stopped,
            SessionStatus::Completed => Self::Completed,
            SessionStatus::Failed => Self::Failed,
            SessionStatus::Cancelled => Self::Cancelled,
            SessionStatus::Finished => Self::Finished,
            SessionStatus::Reclaimed => Self::Reclaimed,
            SessionStatus::Interrupted => Self::Interrupted,
        }
    }
}

/// Fleet information for display.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FleetInfoVM {
    /// Name of the leader host
    pub leader: String,

    /// Number of followers
    pub follower_count: usize,
}

impl From<FleetInfo> for FleetInfoVM {
    fn from(info: FleetInfo) -> Self {
        Self {
            leader: info.leader,
            follower_count: info.followers.len(),
        }
    }
}

/// Fence synchronization status for display.
///
/// Represents the current state of the fence operation across the fleet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FenceStatusVM {
    /// Current fence state
    pub state: FenceStateVM,

    /// Fence identifier (if known)
    pub fence_id: Option<String>,

    /// Number of hosts that are lagging behind
    pub lagging_count: usize,

    /// Names of lagging hosts (for tooltip/detail view)
    pub lagging_hosts: Vec<String>,

    /// When the fence operation started
    pub started_at: Option<DateTime<Utc>>,

    /// When the fence operation completed
    pub completed_at: Option<DateTime<Utc>>,
}

impl FenceStatusVM {
    /// Get a display label for the fence status.
    pub fn label(&self) -> &'static str {
        self.state.label()
    }

    /// Get an indicator symbol for the fence status.
    pub fn indicator(&self) -> &'static str {
        self.state.indicator()
    }

    /// Calculate the duration of the fence operation.
    pub fn duration(&self) -> Option<chrono::Duration> {
        match (self.started_at, self.completed_at) {
            (Some(start), Some(end)) => Some(end - start),
            (Some(start), None) => Some(Utc::now() - start),
            _ => None,
        }
    }

    /// Format the duration as a human-readable string.
    pub fn format_duration(&self) -> String {
        match self.duration() {
            Some(d) => {
                let secs = d.num_seconds();
                if secs < 60 {
                    format!("{}s", secs)
                } else {
                    let mins = secs / 60;
                    let rem_secs = secs % 60;
                    format!("{}m {}s", mins, rem_secs)
                }
            }
            None => "-".to_string(),
        }
    }
}

impl From<&FenceMetadata> for FenceStatusVM {
    fn from(fence: &FenceMetadata) -> Self {
        Self {
            state: FenceStateVM::from(fence.state),
            fence_id: Some(fence.fence_id.clone()),
            lagging_count: fence.lagging_hosts.len(),
            lagging_hosts: fence.lagging_hosts.iter().map(|h| h.name.clone()).collect(),
            started_at: Some(fence.started_at),
            completed_at: fence.completed_at,
        }
    }
}

/// Fence state for display purposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FenceStateVM {
    /// Fence operation has not started
    #[default]
    Pending,
    /// Fence operation is in progress (syncing)
    InProgress,
    /// Fence operation completed successfully (synced)
    Completed,
    /// Fence operation failed
    Failed,
    /// Fence operation timed out
    Timeout,
}

impl FenceStateVM {
    /// Get a display label for this state.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::InProgress => "Syncing",
            Self::Completed => "Synced",
            Self::Failed => "Failed",
            Self::Timeout => "Timeout",
        }
    }

    /// Get an indicator symbol for this state.
    ///
    /// Returns ASCII-safe indicators:
    /// - `[ ]` for pending
    /// - `[~]` for syncing/in-progress
    /// - `[+]` for synced/completed
    /// - `[!]` for failed
    /// - `[T]` for timeout
    pub fn indicator(&self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[~]",
            Self::Completed => "[+]",
            Self::Failed => "[!]",
            Self::Timeout => "[T]",
        }
    }

    /// Check if the fence is in a terminal state.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Timeout)
    }
}

impl From<FenceState> for FenceStateVM {
    fn from(state: FenceState) -> Self {
        match state {
            FenceState::Pending => Self::Pending,
            FenceState::InProgress => Self::InProgress,
            FenceState::Completed => Self::Completed,
            FenceState::Failed => Self::Failed,
            FenceState::Timeout => Self::Timeout,
        }
    }
}

/// Per-host execution summary for display.
///
/// This represents a single row in the host summary table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSummaryVM {
    /// Host name/identifier
    pub name: String,

    /// Operating system
    pub os: OperatingSystemVM,

    /// Current execution status
    pub status: HostStatusVM,

    /// Exit code from the command execution
    pub exit_code: i32,

    /// Formatted duration string (e.g., "2m 30s" or "45s")
    pub duration: String,

    /// Raw duration in seconds (for sorting)
    pub duration_secs: Option<u64>,

    /// Health status string (from REST API)
    pub health: String,
}

impl HostSummaryVM {
    /// Create a new host summary with default values.
    pub fn new(name: impl Into<String>, os: OperatingSystemVM) -> Self {
        Self {
            name: name.into(),
            os,
            status: HostStatusVM::Pending,
            exit_code: 0,
            duration: "-".to_string(),
            duration_secs: None,
            health: "unknown".to_string(),
        }
    }

    /// Check if this host's execution succeeded.
    pub fn is_success(&self) -> bool {
        self.exit_code == 0 && matches!(self.status, HostStatusVM::Completed)
    }

    /// Check if this host's execution failed.
    pub fn is_failure(&self) -> bool {
        self.exit_code != 0 || matches!(self.status, HostStatusVM::Failed)
    }

    /// Get a status indicator for this host.
    pub fn status_indicator(&self) -> &'static str {
        match self.status {
            HostStatusVM::Pending => "[ ]",
            HostStatusVM::Running => "[>]",
            HostStatusVM::Completed if self.exit_code == 0 => "[+]",
            HostStatusVM::Completed => "[!]",
            HostStatusVM::Failed => "[!]",
            HostStatusVM::Unknown => "[?]",
        }
    }
}

impl From<&HostExecutionResult> for HostSummaryVM {
    fn from(result: &HostExecutionResult) -> Self {
        let status = if result.exit_code == 0 {
            HostStatusVM::Completed
        } else {
            HostStatusVM::Failed
        };

        Self {
            name: result.host.name.clone(),
            os: OperatingSystemVM::from(result.os),
            status,
            exit_code: result.exit_code,
            duration: "-".to_string(), // Duration not available in HostExecutionResult
            duration_secs: None,
            health: if result.exit_code == 0 {
                "healthy".to_string()
            } else {
                "unhealthy".to_string()
            },
        }
    }
}

impl From<&FollowerInfo> for HostSummaryVM {
    fn from(info: &FollowerInfo) -> Self {
        let os = match info.os.to_lowercase().as_str() {
            "linux" => OperatingSystemVM::Linux,
            "macos" | "darwin" => OperatingSystemVM::Macos,
            "windows" | "win32" | "win64" => OperatingSystemVM::Windows,
            _ => OperatingSystemVM::Unknown,
        };

        let status = match info.health.to_lowercase().as_str() {
            "healthy" | "ok" => HostStatusVM::Completed,
            "unhealthy" | "degraded" => HostStatusVM::Failed,
            _ => HostStatusVM::Unknown,
        };

        Self {
            name: info.name.clone(),
            os,
            status,
            exit_code: if status == HostStatusVM::Completed {
                0
            } else {
                1
            },
            duration: "-".to_string(),
            duration_secs: None,
            health: info.health.clone(),
        }
    }
}

/// Host execution status for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostStatusVM {
    /// Host is pending execution
    #[default]
    Pending,
    /// Host is currently executing
    Running,
    /// Host has completed execution
    Completed,
    /// Host execution failed
    Failed,
    /// Host status is unknown
    Unknown,
}

impl HostStatusVM {
    /// Get a display label for this status.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Unknown => "Unknown",
        }
    }
}

/// Operating system for display purposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OperatingSystemVM {
    Linux,
    Macos,
    Windows,
    #[default]
    Unknown,
}

impl OperatingSystemVM {
    /// Get a short label for this OS.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Macos => "macOS",
            Self::Windows => "Windows",
            Self::Unknown => "Unknown",
        }
    }

    /// Get a short abbreviation for this OS.
    pub fn abbrev(&self) -> &'static str {
        match self {
            Self::Linux => "LNX",
            Self::Macos => "MAC",
            Self::Windows => "WIN",
            Self::Unknown => "???",
        }
    }
}

impl From<OperatingSystem> for OperatingSystemVM {
    fn from(os: OperatingSystem) -> Self {
        match os {
            OperatingSystem::Linux => Self::Linux,
            OperatingSystem::Macos => Self::Macos,
            OperatingSystem::Windows => Self::Windows,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{HostRef, TransportMethod};

    // =========================================================================
    // SessionStatusVM Tests
    // =========================================================================

    /// Tests that all session status variants have non-empty labels.
    #[test]
    fn test_session_status_labels_not_empty() {
        let statuses = [
            SessionStatusVM::Queued,
            SessionStatusVM::Provisioning,
            SessionStatusVM::Running,
            SessionStatusVM::Pausing,
            SessionStatusVM::Paused,
            SessionStatusVM::Resuming,
            SessionStatusVM::Stopping,
            SessionStatusVM::Stopped,
            SessionStatusVM::Completed,
            SessionStatusVM::Failed,
            SessionStatusVM::Cancelled,
            SessionStatusVM::Interrupted,
            SessionStatusVM::Unknown,
        ];

        for status in statuses {
            assert!(
                !status.label().is_empty(),
                "Status {:?} has empty label",
                status
            );
            assert!(
                !status.indicator().is_empty(),
                "Status {:?} has empty indicator",
                status
            );
        }
    }

    /// Tests that terminal status detection works correctly.
    #[test]
    fn test_session_status_terminal_detection() {
        assert!(SessionStatusVM::Completed.is_terminal());
        assert!(SessionStatusVM::Failed.is_terminal());
        assert!(SessionStatusVM::Cancelled.is_terminal());
        assert!(SessionStatusVM::Stopped.is_terminal());
        assert!(SessionStatusVM::Interrupted.is_terminal());

        assert!(!SessionStatusVM::Running.is_terminal());
        assert!(!SessionStatusVM::Queued.is_terminal());
        assert!(!SessionStatusVM::Provisioning.is_terminal());
    }

    /// Tests that active status detection works correctly.
    #[test]
    fn test_session_status_active_detection() {
        assert!(SessionStatusVM::Running.is_active());
        assert!(SessionStatusVM::Provisioning.is_active());
        assert!(SessionStatusVM::Pausing.is_active());
        assert!(SessionStatusVM::Resuming.is_active());
        assert!(SessionStatusVM::Stopping.is_active());

        assert!(!SessionStatusVM::Completed.is_active());
        assert!(!SessionStatusVM::Failed.is_active());
        assert!(!SessionStatusVM::Queued.is_active());
        assert!(!SessionStatusVM::Paused.is_active());
    }

    /// Tests conversion from REST API SessionStatus.
    #[test]
    fn test_session_status_from_rest() {
        assert_eq!(
            SessionStatusVM::from(SessionStatus::Running),
            SessionStatusVM::Running
        );
        assert_eq!(
            SessionStatusVM::from(SessionStatus::Completed),
            SessionStatusVM::Completed
        );
        assert_eq!(
            SessionStatusVM::from(SessionStatus::Failed),
            SessionStatusVM::Failed
        );
    }

    // =========================================================================
    // FenceStateVM Tests
    // =========================================================================

    /// Tests that all fence state variants have non-empty labels.
    #[test]
    fn test_fence_state_labels_not_empty() {
        let states = [
            FenceStateVM::Pending,
            FenceStateVM::InProgress,
            FenceStateVM::Completed,
            FenceStateVM::Failed,
            FenceStateVM::Timeout,
        ];

        for state in states {
            assert!(
                !state.label().is_empty(),
                "FenceState {:?} has empty label",
                state
            );
            assert!(
                !state.indicator().is_empty(),
                "FenceState {:?} has empty indicator",
                state
            );
        }
    }

    /// Tests fence state terminal detection.
    #[test]
    fn test_fence_state_terminal_detection() {
        assert!(FenceStateVM::Completed.is_terminal());
        assert!(FenceStateVM::Failed.is_terminal());
        assert!(FenceStateVM::Timeout.is_terminal());

        assert!(!FenceStateVM::Pending.is_terminal());
        assert!(!FenceStateVM::InProgress.is_terminal());
    }

    /// Tests conversion from domain FenceState.
    #[test]
    fn test_fence_state_from_domain() {
        assert_eq!(
            FenceStateVM::from(FenceState::Pending),
            FenceStateVM::Pending
        );
        assert_eq!(
            FenceStateVM::from(FenceState::InProgress),
            FenceStateVM::InProgress
        );
        assert_eq!(
            FenceStateVM::from(FenceState::Completed),
            FenceStateVM::Completed
        );
        assert_eq!(FenceStateVM::from(FenceState::Failed), FenceStateVM::Failed);
        assert_eq!(
            FenceStateVM::from(FenceState::Timeout),
            FenceStateVM::Timeout
        );
    }

    // =========================================================================
    // FenceStatusVM Tests
    // =========================================================================

    /// Tests fence status duration formatting.
    #[test]
    fn test_fence_status_duration_format() {
        let now = Utc::now();
        let started = now - chrono::Duration::seconds(90);

        let status = FenceStatusVM {
            state: FenceStateVM::Completed,
            fence_id: Some("fence-1".to_string()),
            lagging_count: 0,
            lagging_hosts: vec![],
            started_at: Some(started),
            completed_at: Some(now),
        };

        let duration_str = status.format_duration();
        assert!(
            duration_str.contains("1m"),
            "Expected '1m' in duration: {}",
            duration_str
        );
    }

    /// Tests fence status with no duration information.
    #[test]
    fn test_fence_status_no_duration() {
        let status = FenceStatusVM::default();
        assert_eq!(status.format_duration(), "-");
    }

    // =========================================================================
    // HostSummaryVM Tests
    // =========================================================================

    /// Tests host summary success/failure detection.
    #[test]
    fn test_host_summary_success_failure() {
        let success = HostSummaryVM {
            name: "host-1".to_string(),
            os: OperatingSystemVM::Linux,
            status: HostStatusVM::Completed,
            exit_code: 0,
            duration: "10s".to_string(),
            duration_secs: Some(10),
            health: "healthy".to_string(),
        };

        let failure = HostSummaryVM {
            name: "host-2".to_string(),
            os: OperatingSystemVM::Macos,
            status: HostStatusVM::Failed,
            exit_code: 1,
            duration: "5s".to_string(),
            duration_secs: Some(5),
            health: "unhealthy".to_string(),
        };

        assert!(success.is_success());
        assert!(!success.is_failure());
        assert!(!failure.is_success());
        assert!(failure.is_failure());
    }

    /// Tests conversion from HostExecutionResult.
    #[test]
    fn test_host_summary_from_execution_result() {
        let result = HostExecutionResult {
            host: HostRef {
                name: "linux-vm".to_string(),
                os: Some(OperatingSystem::Linux),
            },
            os: OperatingSystem::Linux,
            transport: TransportMethod::Direct,
            path: None,
            exit_code: 0,
            stdout: Some("output".to_string()),
            stderr: None,
            filesets: vec![],
        };

        let summary = HostSummaryVM::from(&result);
        assert_eq!(summary.name, "linux-vm");
        assert_eq!(summary.os, OperatingSystemVM::Linux);
        assert_eq!(summary.exit_code, 0);
        assert!(summary.is_success());
    }

    /// Tests conversion from FollowerInfo.
    #[test]
    fn test_host_summary_from_follower_info() {
        let info = FollowerInfo {
            name: "mac-host".to_string(),
            os: "macos".to_string(),
            health: "healthy".to_string(),
        };

        let summary = HostSummaryVM::from(&info);
        assert_eq!(summary.name, "mac-host");
        assert_eq!(summary.os, OperatingSystemVM::Macos);
        assert_eq!(summary.health, "healthy");
    }

    // =========================================================================
    // OperatingSystemVM Tests
    // =========================================================================

    /// Tests OS label and abbreviation methods.
    #[test]
    fn test_operating_system_labels() {
        assert_eq!(OperatingSystemVM::Linux.label(), "Linux");
        assert_eq!(OperatingSystemVM::Linux.abbrev(), "LNX");

        assert_eq!(OperatingSystemVM::Macos.label(), "macOS");
        assert_eq!(OperatingSystemVM::Macos.abbrev(), "MAC");

        assert_eq!(OperatingSystemVM::Windows.label(), "Windows");
        assert_eq!(OperatingSystemVM::Windows.abbrev(), "WIN");

        assert_eq!(OperatingSystemVM::Unknown.label(), "Unknown");
        assert_eq!(OperatingSystemVM::Unknown.abbrev(), "???");
    }

    /// Tests OS conversion from domain type.
    #[test]
    fn test_operating_system_from_domain() {
        assert_eq!(
            OperatingSystemVM::from(OperatingSystem::Linux),
            OperatingSystemVM::Linux
        );
        assert_eq!(
            OperatingSystemVM::from(OperatingSystem::Macos),
            OperatingSystemVM::Macos
        );
        assert_eq!(
            OperatingSystemVM::from(OperatingSystem::Windows),
            OperatingSystemVM::Windows
        );
    }

    // =========================================================================
    // FleetStatusViewModel Tests
    // =========================================================================

    /// Tests FleetStatusViewModel aggregation methods.
    #[test]
    fn test_fleet_status_aggregation() {
        let mut vm = FleetStatusViewModel::new("session-1");

        vm.host_summaries = vec![
            HostSummaryVM {
                name: "host-1".to_string(),
                os: OperatingSystemVM::Linux,
                status: HostStatusVM::Completed,
                exit_code: 0,
                duration: "10s".to_string(),
                duration_secs: Some(10),
                health: "healthy".to_string(),
            },
            HostSummaryVM {
                name: "host-2".to_string(),
                os: OperatingSystemVM::Macos,
                status: HostStatusVM::Failed,
                exit_code: 1,
                duration: "5s".to_string(),
                duration_secs: Some(5),
                health: "unhealthy".to_string(),
            },
            HostSummaryVM {
                name: "host-3".to_string(),
                os: OperatingSystemVM::Windows,
                status: HostStatusVM::Completed,
                exit_code: 0,
                duration: "15s".to_string(),
                duration_secs: Some(15),
                health: "healthy".to_string(),
            },
        ];

        assert!(vm.has_failures());
        assert_eq!(vm.success_count(), 2);
        assert_eq!(vm.failure_count(), 1);
        assert_eq!(vm.total_hosts(), 3);
    }

    /// Tests FleetStatusViewModel update from REST response.
    #[test]
    fn test_fleet_status_update_from_response() {
        let mut vm = FleetStatusViewModel::new("session-1");
        vm.set_refreshing(true);

        let response = SessionInfoResponse {
            id: "updated-session".to_string(),
            status: SessionStatus::Running,
            workspace_path: None,
            working_copy_mode: None,
            fleet: FleetInfo {
                leader: "leader-host".to_string(),
                followers: vec![
                    FollowerInfo {
                        name: "follower-1".to_string(),
                        os: "linux".to_string(),
                        health: "healthy".to_string(),
                    },
                    FollowerInfo {
                        name: "follower-2".to_string(),
                        os: "macos".to_string(),
                        health: "healthy".to_string(),
                    },
                ],
            },
            endpoints: ah_rest_api_contract::SessionEndpoints {
                events: "/events".to_string(),
            },
            executor_id: None,
        };

        vm.update_from_response(response);

        assert_eq!(vm.session_id, "updated-session");
        assert_eq!(vm.session_status, SessionStatusVM::Running);
        assert_eq!(vm.fleet_info.leader, "leader-host");
        assert_eq!(vm.fleet_info.follower_count, 2);
        assert!(!vm.is_refreshing);
        assert!(vm.error.is_none());
        assert!(vm.last_updated.is_some());
    }

    /// Tests error handling in FleetStatusViewModel.
    #[test]
    fn test_fleet_status_error_handling() {
        let mut vm = FleetStatusViewModel::new("session-1");
        vm.set_refreshing(true);

        vm.set_error("Connection failed");

        assert!(!vm.is_refreshing);
        assert_eq!(vm.error, Some("Connection failed".to_string()));
    }
}
