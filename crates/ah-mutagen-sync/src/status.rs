// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Status types for Mutagen synchronization sessions.
//!
//! This module provides types for representing the sync status of Mutagen
//! sessions, including the current state, conflict information, and parsing
//! utilities for Mutagen CLI output.
//!
//! # Mutagen Status Output
//!
//! Mutagen provides status information in both text and JSON formats. This
//! module can parse both formats, with JSON being preferred for reliability.
//!
//! # References
//!
//! - Mutagen sync status: <https://mutagen.io/documentation/synchronization/monitoring>

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{MutagenSyncError, Result};

/// State of a Mutagen sync session.
///
/// These states map to the Mutagen session lifecycle and status reporting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncState {
    /// Session is actively watching for changes.
    ///
    /// This is the normal "ready" state where the session is synchronized
    /// and waiting for new changes to appear.
    Watching,

    /// Session is currently synchronizing changes.
    ///
    /// Changes have been detected and are being transferred/applied.
    Syncing,

    /// Session is paused (explicitly or due to configuration).
    Paused,

    /// Session has conflicts that need resolution.
    ///
    /// Conflicts occur when the same file is modified on both alpha and beta
    /// sides before synchronization can occur.
    Conflicted,

    /// Session is disconnected from the remote endpoint.
    ///
    /// This typically indicates an SSH connection failure or network issue.
    #[default]
    Disconnected,

    /// Session is in an error state.
    ///
    /// The associated string contains the error message from Mutagen.
    Error(String),
}

impl SyncState {
    /// Check if this state indicates the session is healthy and operational.
    pub fn is_healthy(&self) -> bool {
        matches!(self, Self::Watching | Self::Syncing)
    }

    /// Check if this state indicates an issue that may need attention.
    pub fn needs_attention(&self) -> bool {
        matches!(self, Self::Conflicted | Self::Disconnected | Self::Error(_))
    }

    /// Check if the session is actively processing.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Syncing)
    }

    /// Get a human-readable description of this state.
    pub fn description(&self) -> String {
        match self {
            Self::Watching => "Watching for changes".to_string(),
            Self::Syncing => "Synchronizing changes".to_string(),
            Self::Paused => "Paused".to_string(),
            Self::Conflicted => "Has conflicts".to_string(),
            Self::Disconnected => "Disconnected".to_string(),
            Self::Error(msg) => format!("Error: {}", msg),
        }
    }
}


impl std::fmt::Display for SyncState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Watching => write!(f, "watching"),
            Self::Syncing => write!(f, "syncing"),
            Self::Paused => write!(f, "paused"),
            Self::Conflicted => write!(f, "conflicted"),
            Self::Disconnected => write!(f, "disconnected"),
            Self::Error(msg) => write!(f, "error: {}", msg),
        }
    }
}

/// Status of a single sync entry.
///
/// This represents the current synchronization status for one Mutagen
/// session, including its state, any conflicts, and timing information.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SyncStatus {
    /// Name of the sync entry (matches the entry name in configuration).
    pub name: String,

    /// Current synchronization state.
    pub state: SyncState,

    /// List of conflicting paths, if any.
    ///
    /// Empty unless `state` is `SyncState::Conflicted`.
    #[serde(default)]
    pub conflicts: Vec<String>,

    /// Timestamp of the last successful synchronization.
    ///
    /// May be `None` if the session has never successfully synchronized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<DateTime<Utc>>,

    /// Alpha (local) staging status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpha_status: Option<EndpointStatus>,

    /// Beta (remote) staging status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beta_status: Option<EndpointStatus>,
}

impl SyncStatus {
    /// Create a new sync status in the watching state.
    pub fn watching(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            state: SyncState::Watching,
            conflicts: Vec::new(),
            last_sync: None,
            alpha_status: None,
            beta_status: None,
        }
    }

    /// Create a new sync status in a disconnected state.
    pub fn disconnected(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            state: SyncState::Disconnected,
            conflicts: Vec::new(),
            last_sync: None,
            alpha_status: None,
            beta_status: None,
        }
    }

    /// Create a new sync status in an error state.
    pub fn error(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            state: SyncState::Error(message.into()),
            conflicts: Vec::new(),
            last_sync: None,
            alpha_status: None,
            beta_status: None,
        }
    }

    /// Create a new sync status with conflicts.
    pub fn conflicted(name: impl Into<String>, conflicts: Vec<String>) -> Self {
        Self {
            name: name.into(),
            state: SyncState::Conflicted,
            conflicts,
            last_sync: None,
            alpha_status: None,
            beta_status: None,
        }
    }

    /// Check if this status indicates a healthy session.
    pub fn is_healthy(&self) -> bool {
        self.state.is_healthy()
    }

    /// Check if this status has conflicts.
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty() || matches!(self.state, SyncState::Conflicted)
    }

    /// Set the last sync timestamp.
    pub fn with_last_sync(mut self, timestamp: DateTime<Utc>) -> Self {
        self.last_sync = Some(timestamp);
        self
    }

    /// Set the endpoint statuses.
    pub fn with_endpoints(
        mut self,
        alpha: Option<EndpointStatus>,
        beta: Option<EndpointStatus>,
    ) -> Self {
        self.alpha_status = alpha;
        self.beta_status = beta;
        self
    }
}

/// Status of a sync endpoint (alpha or beta).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct EndpointStatus {
    /// Whether the endpoint is connected.
    pub connected: bool,

    /// Number of staged files awaiting transfer.
    #[serde(default)]
    pub staged_files: u64,

    /// Total size of staged changes in bytes.
    #[serde(default)]
    pub staged_bytes: u64,
}

impl EndpointStatus {
    /// Create a connected endpoint status.
    pub fn connected() -> Self {
        Self {
            connected: true,
            staged_files: 0,
            staged_bytes: 0,
        }
    }

    /// Create a disconnected endpoint status.
    pub fn disconnected() -> Self {
        Self {
            connected: false,
            staged_files: 0,
            staged_bytes: 0,
        }
    }

    /// Set the staged changes.
    pub fn with_staged(mut self, files: u64, bytes: u64) -> Self {
        self.staged_files = files;
        self.staged_bytes = bytes;
        self
    }
}

/// Represents the JSON output from `mutagen project list --json`.
///
/// This is an internal type used for parsing Mutagen output.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MutagenProjectListOutput {
    /// List of sync sessions in the project.
    #[serde(default)]
    pub sessions: Vec<MutagenSessionJson>,
}

/// JSON representation of a Mutagen sync session.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MutagenSessionJson {
    /// Session identifier (Mutagen's internal ID).
    pub identifier: Option<String>,

    /// Session name (from the mutagen.yml configuration).
    pub name: Option<String>,

    /// Status string (e.g., "Watching for changes", "Connecting...", etc.).
    pub status: Option<String>,

    /// Alpha endpoint information.
    pub alpha: Option<MutagenEndpointJson>,

    /// Beta endpoint information.
    pub beta: Option<MutagenEndpointJson>,

    /// List of conflicts.
    #[serde(default)]
    pub conflicts: Vec<MutagenConflictJson>,
}

/// JSON representation of a Mutagen endpoint.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MutagenEndpointJson {
    /// Connection state.
    pub connected: Option<bool>,

    /// Staging status.
    pub staging_status: Option<MutagenStagingJson>,
}

/// JSON representation of staging status.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MutagenStagingJson {
    /// Number of files staged.
    pub files: Option<u64>,

    /// Total bytes staged.
    pub total_size: Option<u64>,
}

/// JSON representation of a conflict.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MutagenConflictJson {
    /// Path to the conflicting file.
    pub path: Option<String>,
}

/// Parse sync status from Mutagen JSON output.
///
/// This function parses the JSON output from `mutagen project list --json`
/// and converts it to a list of `SyncStatus` structures.
///
/// # Arguments
///
/// * `json_output` - Raw JSON string from Mutagen CLI
///
/// # Returns
///
/// A vector of `SyncStatus` for each session in the project.
///
/// # Errors
///
/// Returns `MutagenSyncError::StatusParseFailed` if the JSON cannot be parsed.
pub fn parse_status_json(json_output: &str) -> Result<Vec<SyncStatus>> {
    let output: MutagenProjectListOutput = serde_json::from_str(json_output).map_err(|e| {
        MutagenSyncError::status_parse_failed(
            format!("Failed to parse Mutagen JSON output: {}", e),
            Some(json_output.to_string()),
        )
    })?;

    let mut statuses = Vec::new();

    for session in output.sessions {
        let name = session.name.unwrap_or_else(|| {
            session.identifier.clone().unwrap_or_else(|| "unknown".to_string())
        });

        // Parse conflicts
        let conflicts: Vec<String> = session
            .conflicts
            .iter()
            .filter_map(|c| c.path.clone())
            .collect();

        // Determine state from status string
        let state = parse_state_from_status(session.status.as_deref(), &conflicts);

        // Parse endpoint statuses
        let alpha_status = session.alpha.as_ref().map(|ep| EndpointStatus {
            connected: ep.connected.unwrap_or(false),
            staged_files: ep
                .staging_status
                .as_ref()
                .and_then(|s| s.files)
                .unwrap_or(0),
            staged_bytes: ep
                .staging_status
                .as_ref()
                .and_then(|s| s.total_size)
                .unwrap_or(0),
        });

        let beta_status = session.beta.as_ref().map(|ep| EndpointStatus {
            connected: ep.connected.unwrap_or(false),
            staged_files: ep
                .staging_status
                .as_ref()
                .and_then(|s| s.files)
                .unwrap_or(0),
            staged_bytes: ep
                .staging_status
                .as_ref()
                .and_then(|s| s.total_size)
                .unwrap_or(0),
        });

        statuses.push(SyncStatus {
            name,
            state,
            conflicts,
            last_sync: None, // Mutagen doesn't expose this in JSON
            alpha_status,
            beta_status,
        });
    }

    Ok(statuses)
}

/// Parse sync status from Mutagen text output.
///
/// This function parses the text output from `mutagen project list` when
/// JSON output is not available or not requested.
///
/// # Arguments
///
/// * `text_output` - Raw text output from Mutagen CLI
///
/// # Returns
///
/// A vector of `SyncStatus` for each session in the project.
pub fn parse_status_text(text_output: &str) -> Result<Vec<SyncStatus>> {
    let mut statuses = Vec::new();
    let mut current_name: Option<String> = None;
    let mut current_status: Option<String> = None;
    let mut current_conflicts: Vec<String> = Vec::new();

    for line in text_output.lines() {
        let line = line.trim();

        // Session name line (indented section header)
        if line.ends_with(':') && !line.contains("Status") && !line.contains("Conflicts") {
            // Save previous session if exists
            if let Some(name) = current_name.take() {
                let state = parse_state_from_status(current_status.as_deref(), &current_conflicts);
                statuses.push(SyncStatus {
                    name,
                    state,
                    conflicts: current_conflicts.clone(),
                    last_sync: None,
                    alpha_status: None,
                    beta_status: None,
                });
                current_conflicts.clear();
                current_status = None;
            }
            current_name = Some(line.trim_end_matches(':').to_string());
        }
        // Status line
        else if line.starts_with("Status:") {
            current_status = Some(line.trim_start_matches("Status:").trim().to_string());
        }
        // Conflict line (path listed under Conflicts section)
        else if line.starts_with("- ") && current_name.is_some() {
            current_conflicts.push(line.trim_start_matches("- ").to_string());
        }
    }

    // Save last session
    if let Some(name) = current_name {
        let state = parse_state_from_status(current_status.as_deref(), &current_conflicts);
        statuses.push(SyncStatus {
            name,
            state,
            conflicts: current_conflicts,
            last_sync: None,
            alpha_status: None,
            beta_status: None,
        });
    }

    Ok(statuses)
}

/// Parse sync state from a Mutagen status string.
fn parse_state_from_status(status: Option<&str>, conflicts: &[String]) -> SyncState {
    // Check conflicts first
    if !conflicts.is_empty() {
        return SyncState::Conflicted;
    }

    let status = match status {
        Some(s) => s.to_lowercase(),
        None => return SyncState::Disconnected,
    };

    if status.contains("watching") {
        SyncState::Watching
    } else if status.contains("scanning")
        || status.contains("staging")
        || status.contains("transitioning")
        || status.contains("saving")
    {
        SyncState::Syncing
    } else if status.contains("paused") {
        SyncState::Paused
    } else if status.contains("conflict") {
        SyncState::Conflicted
    } else if status.contains("connecting")
        || status.contains("disconnected")
        || status.contains("halted")
    {
        SyncState::Disconnected
    } else if status.contains("error") {
        SyncState::Error(status)
    } else {
        // Unknown status, treat as syncing (transitional state)
        SyncState::Syncing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sync_state_is_healthy() {
        assert!(SyncState::Watching.is_healthy());
        assert!(SyncState::Syncing.is_healthy());
        assert!(!SyncState::Paused.is_healthy());
        assert!(!SyncState::Conflicted.is_healthy());
        assert!(!SyncState::Disconnected.is_healthy());
        assert!(!SyncState::Error("test".to_string()).is_healthy());
    }

    #[test]
    fn test_sync_state_needs_attention() {
        assert!(!SyncState::Watching.needs_attention());
        assert!(!SyncState::Syncing.needs_attention());
        assert!(!SyncState::Paused.needs_attention());
        assert!(SyncState::Conflicted.needs_attention());
        assert!(SyncState::Disconnected.needs_attention());
        assert!(SyncState::Error("test".to_string()).needs_attention());
    }

    #[test]
    fn test_sync_state_display() {
        assert_eq!(SyncState::Watching.to_string(), "watching");
        assert_eq!(SyncState::Syncing.to_string(), "syncing");
        assert_eq!(SyncState::Paused.to_string(), "paused");
        assert_eq!(SyncState::Conflicted.to_string(), "conflicted");
        assert_eq!(SyncState::Disconnected.to_string(), "disconnected");
        assert_eq!(
            SyncState::Error("connection failed".to_string()).to_string(),
            "error: connection failed"
        );
    }

    #[test]
    fn test_sync_status_watching() {
        let status = SyncStatus::watching("linux-vm");
        assert_eq!(status.name, "linux-vm");
        assert_eq!(status.state, SyncState::Watching);
        assert!(status.conflicts.is_empty());
        assert!(status.is_healthy());
        assert!(!status.has_conflicts());
    }

    #[test]
    fn test_sync_status_conflicted() {
        let conflicts = vec!["src/main.rs".to_string(), "Cargo.toml".to_string()];
        let status = SyncStatus::conflicted("linux-vm", conflicts.clone());

        assert_eq!(status.name, "linux-vm");
        assert_eq!(status.state, SyncState::Conflicted);
        assert_eq!(status.conflicts, conflicts);
        assert!(!status.is_healthy());
        assert!(status.has_conflicts());
    }

    #[test]
    fn test_sync_status_with_endpoints() {
        let status = SyncStatus::watching("test")
            .with_endpoints(
                Some(EndpointStatus::connected().with_staged(5, 1024)),
                Some(EndpointStatus::connected()),
            );

        assert!(status.alpha_status.is_some());
        let alpha = status.alpha_status.unwrap();
        assert!(alpha.connected);
        assert_eq!(alpha.staged_files, 5);
        assert_eq!(alpha.staged_bytes, 1024);
    }

    #[test]
    fn test_parse_state_from_status() {
        assert_eq!(
            parse_state_from_status(Some("Watching for changes"), &[]),
            SyncState::Watching
        );
        assert_eq!(
            parse_state_from_status(Some("Scanning files"), &[]),
            SyncState::Syncing
        );
        assert_eq!(
            parse_state_from_status(Some("Staging changes"), &[]),
            SyncState::Syncing
        );
        assert_eq!(
            parse_state_from_status(Some("Paused"), &[]),
            SyncState::Paused
        );
        assert_eq!(
            parse_state_from_status(Some("Connecting..."), &[]),
            SyncState::Disconnected
        );

        // Conflicts override status
        let conflicts = vec!["file.txt".to_string()];
        assert_eq!(
            parse_state_from_status(Some("Watching for changes"), &conflicts),
            SyncState::Conflicted
        );
    }

    #[test]
    fn test_parse_status_json() {
        let json = r#"{
            "sessions": [
                {
                    "identifier": "abc123",
                    "name": "linux-vm",
                    "status": "Watching for changes",
                    "alpha": {
                        "connected": true,
                        "stagingStatus": {
                            "files": 0,
                            "totalSize": 0
                        }
                    },
                    "beta": {
                        "connected": true,
                        "stagingStatus": {
                            "files": 0,
                            "totalSize": 0
                        }
                    },
                    "conflicts": []
                },
                {
                    "name": "macos-vm",
                    "status": "Scanning files",
                    "conflicts": [
                        {"path": "src/main.rs"}
                    ]
                }
            ]
        }"#;

        let statuses = parse_status_json(json).unwrap();
        assert_eq!(statuses.len(), 2);

        assert_eq!(statuses[0].name, "linux-vm");
        assert_eq!(statuses[0].state, SyncState::Watching);
        assert!(statuses[0].conflicts.is_empty());

        assert_eq!(statuses[1].name, "macos-vm");
        assert_eq!(statuses[1].state, SyncState::Conflicted);
        assert_eq!(statuses[1].conflicts, vec!["src/main.rs".to_string()]);
    }

    #[test]
    fn test_parse_status_json_empty() {
        let json = r#"{"sessions": []}"#;
        let statuses = parse_status_json(json).unwrap();
        assert!(statuses.is_empty());
    }

    #[test]
    fn test_parse_status_text() {
        let text = r#"
linux-vm:
    Status: Watching for changes

macos-vm:
    Status: Conflicts detected
    Conflicts:
    - src/main.rs
    - Cargo.toml
"#;

        let statuses = parse_status_text(text).unwrap();
        assert_eq!(statuses.len(), 2);

        assert_eq!(statuses[0].name, "linux-vm");
        assert_eq!(statuses[0].state, SyncState::Watching);

        assert_eq!(statuses[1].name, "macos-vm");
        assert_eq!(statuses[1].state, SyncState::Conflicted);
        assert_eq!(statuses[1].conflicts.len(), 2);
    }

    #[test]
    fn test_endpoint_status() {
        let connected = EndpointStatus::connected();
        assert!(connected.connected);
        assert_eq!(connected.staged_files, 0);

        let disconnected = EndpointStatus::disconnected();
        assert!(!disconnected.connected);

        let with_staged = EndpointStatus::connected().with_staged(10, 2048);
        assert_eq!(with_staged.staged_files, 10);
        assert_eq!(with_staged.staged_bytes, 2048);
    }

    #[test]
    fn test_sync_status_serde_roundtrip() {
        let status = SyncStatus::conflicted("test-vm", vec!["file1.txt".to_string()])
            .with_last_sync(Utc::now())
            .with_endpoints(
                Some(EndpointStatus::connected()),
                Some(EndpointStatus::disconnected()),
            );

        let json = serde_json::to_string(&status).unwrap();
        let parsed: SyncStatus = serde_json::from_str(&json).unwrap();

        assert_eq!(status.name, parsed.name);
        assert_eq!(status.conflicts, parsed.conflicts);
    }
}
