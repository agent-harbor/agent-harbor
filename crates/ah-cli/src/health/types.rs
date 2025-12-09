// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core types for health check reporting

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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
