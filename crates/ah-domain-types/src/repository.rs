// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository-related domain types
//!
//! Types related to version control repositories and their metadata.

use serde::{Deserialize, Serialize};

/// Repository information
///
/// This is the domain type used throughout the application for representing
/// repository data. It contains essential fields for display and selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Repository {
    /// Unique identifier from the repository catalog
    pub id: String,
    /// Human-readable display name
    pub name: String,
    /// Absolute filesystem path to the repository root.
    ///
    /// This is the actual path on disk (e.g., "/home/user/repos/my-repo")
    /// used for task execution and file operations. It differs from `name`
    /// which is just a human-readable display name.
    pub path: String,
    /// Remote URL (empty string if local-only)
    pub url: String,
    /// Current/default branch name
    pub default_branch: String,
    /// Unix timestamp (seconds since epoch) when the repository was last accessed.
    /// Used for "recently used" sorting in repository selectors.
    /// Defaults to 0 if unknown.
    #[serde(default)]
    pub last_accessed: i64,
}

/// Branch information
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    pub name: String,
    pub is_default: bool,
    pub last_commit: Option<String>,
}
