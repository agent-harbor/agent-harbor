// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core types for health check reporting

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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

/// Database connection pool statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabasePoolStats {
    /// Total number of connections in the pool
    pub pool_size: u32,
    /// Number of idle (available) connections
    pub idle_connections: u32,
}

/// Database health status information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseHealthStatus {
    /// Whether the database is healthy and accessible
    pub healthy: bool,
    /// Database backend type (e.g., "SQLite", "PostgreSQL")
    pub backend: String,
    /// Database location (path for SQLite, sanitized connection string for PostgreSQL)
    pub location: String,
    /// Whether the database file exists (SQLite) or connection is valid (PostgreSQL)
    pub exists: bool,
    /// Whether the database schema is valid and accessible
    pub valid: bool,
    /// Current schema version (number of applied migrations)
    pub schema_version: Option<u32>,
    /// Expected schema version from SCHEMA_VERSION constant
    pub expected_schema_version: u32,
    /// Whether there are pending migrations to be applied
    pub has_pending_migrations: bool,
    /// Number of pending migrations (if any)
    pub pending_migrations_count: Option<usize>,
    /// Query execution latency in milliseconds
    pub latency_ms: Option<u64>,
    /// Connection pool statistics
    pub pool_stats: Option<DatabasePoolStats>,
    /// Error message if the health check failed
    pub error: Option<String>,
    /// Additional notes or warnings
    pub notes: Vec<String>,
}

impl DatabaseHealthStatus {
    /// Create a new healthy database status
    pub fn new(backend: String, location: String, expected_schema_version: u32) -> Self {
        Self {
            healthy: true,
            backend,
            location,
            exists: true,
            valid: true,
            schema_version: None,
            expected_schema_version,
            has_pending_migrations: false,
            pending_migrations_count: None,
            latency_ms: None,
            pool_stats: None,
            error: None,
            notes: Vec::new(),
        }
    }

    /// Create an error status for when the database file doesn't exist
    pub fn not_found(backend: String, location: String, expected_schema_version: u32) -> Self {
        Self {
            healthy: false,
            backend,
            location,
            exists: false,
            valid: false,
            schema_version: None,
            expected_schema_version,
            has_pending_migrations: false,
            pending_migrations_count: None,
            latency_ms: None,
            pool_stats: None,
            error: None,
            notes: vec![
                "This appears to be a new installation. The database will be created on first use."
                    .to_string(),
            ],
        }
    }

    /// Create an error status
    pub fn with_error(backend: String, location: String, error: String) -> Self {
        Self {
            healthy: false,
            backend,
            location,
            exists: false,
            valid: false,
            schema_version: None,
            expected_schema_version: 0,
            has_pending_migrations: false,
            pending_migrations_count: None,
            latency_ms: None,
            pool_stats: None,
            error: Some(error),
            notes: Vec::new(),
        }
    }

    /// Set the schema version
    pub fn with_schema_version(mut self, version: u32) -> Self {
        self.schema_version = Some(version);
        // Check for pending migrations
        if version < self.expected_schema_version {
            self.has_pending_migrations = true;
            self.pending_migrations_count = Some((self.expected_schema_version - version) as usize);
        }
        self
    }

    /// Set the query latency
    pub fn with_latency(mut self, latency_ms: u64) -> Self {
        self.latency_ms = Some(latency_ms);
        self
    }

    /// Set the pool statistics
    pub fn with_pool_stats(mut self, pool_size: u32, idle_connections: u32) -> Self {
        self.pool_stats = Some(DatabasePoolStats {
            pool_size,
            idle_connections,
        });
        self
    }

    /// Add a note
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Get health status level
    pub fn status_level(&self) -> HealthStatusLevel {
        if !self.healthy || self.error.is_some() {
            HealthStatusLevel::Error
        } else if self.has_pending_migrations || !self.notes.is_empty() {
            HealthStatusLevel::Warning
        } else {
            HealthStatusLevel::Ok
        }
    }
}
