// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core types for health check reporting

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Information about the user's current shell
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellInfo {
    /// Shell name (e.g., "bash", "zsh", "fish", "pwsh")
    pub name: String,
    /// Fully qualified path to the shell executable when known
    pub path: Option<String>,
    /// How the shell was detected (e.g., process tree or environment variable)
    pub detected_via: String,
}

impl ShellInfo {
    /// Only called from the `#[cfg(unix)]` `detect_shell_from_process_tree`
    /// implementations (Linux `/proc/{pid}/comm`, other-unix `ps`); the
    /// Windows detector uses `ShellInfo::from_path` via env-var lookup.
    #[cfg(unix)]
    pub fn new(
        name: impl Into<String>,
        path: Option<String>,
        detected_via: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            path,
            detected_via: detected_via.into(),
        }
    }

    /// Construct shell info from an executable path, inferring the shell name from the filename.
    pub fn from_path(path: impl Into<String>, detected_via: impl Into<String>) -> Self {
        let path_string = path.into();
        let inferred_name = std::path::Path::new(&path_string)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&path_string)
            .to_string();

        Self {
            name: inferred_name,
            path: Some(path_string),
            detected_via: detected_via.into(),
        }
    }

    /// Human readable representation for consoles
    pub fn display(&self) -> String {
        if let Some(path) = &self.path {
            format!("{} ({})", self.name, path)
        } else {
            self.name.clone()
        }
    }
}

/// Terminal environment information with version and compatibility
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalEnvironmentInfo {
    /// Display name of the environment (e.g., "Kitty (terminal)", "Tmux (multiplexer)")
    pub name: String,
    /// Version string if available
    pub version: Option<String>,
    /// Compatibility flag (for now always true)
    pub compatibility: bool,
}

impl TerminalEnvironmentInfo {
    pub fn new(name: String, version: Option<String>) -> Self {
        Self {
            name,
            version,
            compatibility: true, // For now, all detected environments are compatible
        }
    }

    /// Format for human-readable display
    pub fn display(&self) -> String {
        if let Some(ref version) = self.version {
            format!("{} (v{})", self.name, version)
        } else {
            self.name.clone()
        }
    }
}

/// FS Snapshot provider health status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsSnapshotHealthStatus {
    /// Path that was analyzed
    pub path: String,
    /// Selected provider name (e.g., "Zfs", "Btrfs", "Git")
    pub provider: String,
    /// Mount point if detected
    pub mount_point: Option<String>,
    /// Filesystem type if detected
    pub filesystem_type: Option<String>,
    /// Provider capability score (0-100)
    pub score: u8,
    /// Whether the provider supports CoW overlay
    pub supports_cow_overlay: bool,
    /// Detection notes from the provider
    pub detection_notes: Vec<String>,
    /// Provider-specific metadata
    pub provider_data: HashMap<String, String>,
    /// Whether detection was successful
    pub healthy: bool,
    /// Error message if detection failed
    pub error: Option<String>,
    /// Every other provider that was probed, in selection order.
    ///
    /// Their notes say why they lost — e.g. a ZFS dataset whose snapshots
    /// daemon is unreachable scores 0 and loses to Git, and without this the
    /// report would only ever say "Git"
    /// (specs/CLI-FS-Snapshot-Provider-Selection.md: commands reporting on
    /// selection SHOULD surface every probed provider's notes).
    pub other_providers: Vec<ProbedProviderSummary>,
}

/// A provider that was probed but not selected, as reported by `ah health`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbedProviderSummary {
    /// Provider name (e.g., "Zfs")
    pub provider: String,
    /// Capability score (0 means unusable on this path)
    pub score: u8,
    /// Whether the provider supports CoW overlay here
    pub supports_cow_overlay: bool,
    /// Detection notes explaining the score
    pub notes: Vec<String>,
}

impl FsSnapshotHealthStatus {
    /// Create a new healthy FS snapshot status
    pub fn new(path: String, provider: String) -> Self {
        Self {
            path,
            provider,
            mount_point: None,
            filesystem_type: None,
            score: 0,
            supports_cow_overlay: false,
            detection_notes: Vec::new(),
            provider_data: HashMap::new(),
            healthy: true,
            error: None,
            other_providers: Vec::new(),
        }
    }

    /// Create an error status
    pub fn with_error(path: String, error: String) -> Self {
        Self {
            path,
            provider: "none".to_string(),
            mount_point: None,
            filesystem_type: None,
            score: 0,
            supports_cow_overlay: false,
            detection_notes: Vec::new(),
            provider_data: HashMap::new(),
            healthy: false,
            error: Some(error),
            other_providers: Vec::new(),
        }
    }

    /// Set the mount point
    pub fn with_mount_point(mut self, mount_point: Option<String>) -> Self {
        self.mount_point = mount_point;
        self
    }

    /// Set the filesystem type
    pub fn with_filesystem_type(mut self, filesystem_type: Option<String>) -> Self {
        self.filesystem_type = filesystem_type;
        self
    }

    /// Set capability information
    pub fn with_capabilities(mut self, score: u8, supports_cow_overlay: bool) -> Self {
        self.score = score;
        self.supports_cow_overlay = supports_cow_overlay;
        self
    }

    /// Set detection notes
    pub fn with_notes(mut self, notes: Vec<String>) -> Self {
        self.detection_notes = notes;
        self
    }

    /// Set provider-specific metadata (e.g., git version, shadow repo path).
    ///
    /// This data is surfaced in both human-readable and JSON health output.
    pub fn with_provider_data(mut self, provider_data: HashMap<String, String>) -> Self {
        self.provider_data = provider_data;
        self
    }

    /// Set the providers that were probed but not selected
    pub fn with_other_providers(mut self, other_providers: Vec<ProbedProviderSummary>) -> Self {
        self.other_providers = other_providers;
        self
    }

    /// Get health status level
    #[allow(dead_code)]
    pub fn status_level(&self) -> HealthStatusLevel {
        if !self.healthy || self.error.is_some() {
            HealthStatusLevel::Error
        } else if self.score == 0 {
            HealthStatusLevel::Warning
        } else {
            HealthStatusLevel::Ok
        }
    }
}

/// Comprehensive health status for an agent
#[derive(Debug, Clone)]
pub struct AgentHealthStatus {
    /// Agent name (e.g., "Cursor CLI", "Gemini CLI")
    pub name: String,
    /// Stable machine key for the agent (e.g. "claude", "codex"), used for
    /// preference matching and provider selection — distinct from the
    /// human-facing `name` ("Claude CLI"). Set by `collect_agent_health`.
    pub agent_key: String,
    /// Whether the agent binary/tool is available
    pub available: bool,
    /// Version information if available
    pub version: Option<String>,
    /// Whether the agent is properly authenticated
    pub authenticated: bool,
    /// Authentication method used (e.g., "API Key", "OAuth", "Session Token")
    pub auth_method: Option<String>,
    /// Authentication source/details (may contain sensitive info)
    pub auth_source: Option<String>,
    /// Any errors encountered during status check
    pub error: Option<String>,
    /// Whether the status check timed out
    pub timed_out: bool,
    /// Additional notes or warnings
    pub notes: Vec<String>,
    /// Agent-specific metadata
    pub metadata: HashMap<String, String>,
}

impl AgentHealthStatus {
    /// Create a new health status with the given agent name
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            agent_key: String::new(),
            available: false,
            version: None,
            authenticated: false,
            auth_method: None,
            auth_source: None,
            error: None,
            timed_out: false,
            notes: Vec::new(),
            metadata: HashMap::new(),
        }
    }

    /// Set the stable machine key (agent type, e.g. "claude").
    pub fn with_agent_key(mut self, key: impl Into<String>) -> Self {
        self.agent_key = key.into();
        self
    }

    /// Mark the agent as available with optional version
    pub fn with_availability(mut self, available: bool, version: Option<String>) -> Self {
        self.available = available;
        self.version = version;
        self
    }

    /// Set authentication status and details
    pub fn with_auth(
        mut self,
        authenticated: bool,
        auth_method: Option<String>,
        auth_source: Option<String>,
    ) -> Self {
        self.authenticated = authenticated;
        self.auth_method = auth_method;
        self.auth_source = auth_source;
        self
    }

    /// Add an error
    pub fn with_error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(error.into());
        self
    }

    /// Mark as timed out
    #[allow(dead_code)]
    pub fn with_timeout(mut self) -> Self {
        self.timed_out = true;
        self.error = Some("Status check timed out".to_string());
        self
    }

    /// Add a note/warning
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Add metadata
    #[allow(dead_code)]
    pub fn with_metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    /// Check if the agent has any issues (unavailable, unauthenticated, or errors)
    #[allow(dead_code)]
    pub fn has_issues(&self) -> bool {
        !self.available || !self.authenticated || self.error.is_some() || self.timed_out
    }

    /// Get a summary status (OK, Warning, Error)
    pub fn status_level(&self) -> HealthStatusLevel {
        if !self.available || self.error.is_some() || self.timed_out {
            HealthStatusLevel::Error
        } else if !self.authenticated || !self.notes.is_empty() {
            HealthStatusLevel::Warning
        } else {
            HealthStatusLevel::Ok
        }
    }
}

/// Overall health status level
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthStatusLevel {
    Ok,
    Warning,
    Error,
}

impl HealthStatusLevel {
    #[allow(dead_code)]
    pub fn emoji(&self) -> &'static str {
        match self {
            HealthStatusLevel::Ok => "✅",
            HealthStatusLevel::Warning => "⚠️",
            HealthStatusLevel::Error => "❌",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            HealthStatusLevel::Ok => "ok",
            HealthStatusLevel::Warning => "warning",
            HealthStatusLevel::Error => "error",
        }
    }
}

/// Authentication status for a single service within a browser profile
#[derive(Debug, Clone)]
pub struct BrowserProfileServiceStatus {
    /// Service display name (e.g., "ChatGPT", "Claude", "Gemini", "Grok")
    pub service: String,
    /// Whether the profile appears to be logged in (based on cookie verification)
    pub authenticated: bool,
    /// Username from the login expectation, if present
    pub username: Option<String>,
    /// Result of checking session cookies in the Chromium Cookies database
    pub cookie_status: super::cookie_check::CookieVerification,
}

/// Health status for a single browser profile
#[derive(Debug, Clone)]
pub struct BrowserProfileStatus {
    /// Profile name (e.g., "default")
    pub name: String,
    /// Absolute path to the profile directory
    pub path: PathBuf,
    /// Per-service authentication status
    pub services: Vec<BrowserProfileServiceStatus>,
    /// Error encountered loading this profile
    pub error: Option<String>,
}

/// Overall browser profiles health
#[derive(Debug, Clone)]
pub struct BrowserProfilesHealth {
    /// Base directory for all profiles
    pub base_dir: PathBuf,
    /// Per-profile status
    pub profiles: Vec<BrowserProfileStatus>,
    /// Error resolving base dir or scanning profiles
    pub error: Option<String>,
}
