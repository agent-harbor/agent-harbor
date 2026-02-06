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
///
/// Rich metadata about a branch, including its current state, tracking info,
/// and commit details. Used for display in branch selectors and modals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    /// Branch name (e.g., "main", "feature/new-ui")
    pub name: String,

    /// Whether this is the default/primary branch (e.g., "main", "master")
    pub is_default: bool,

    /// Whether this is the currently checked-out branch in the VCS
    pub is_current: bool,

    /// Whether this branch is protected from direct pushes
    pub is_protected: bool,

    /// Branch lifecycle state: "active", "merged", "stale", or "unknown"
    pub state: String,

    /// Number of commits ahead of upstream (None if no upstream configured)
    pub ahead_count: Option<usize>,

    /// Number of commits behind upstream (None if no upstream configured)
    pub behind_count: Option<usize>,

    /// Unix timestamp (seconds since epoch) of the tip commit
    /// Used for sorting by recency and detecting stale branches
    pub tip_commit_time: Option<i64>,

    /// First line of the tip commit message (for display)
    pub tip_commit_message: Option<String>,

    /// Full SHA of the tip commit
    pub last_commit: Option<String>,
}

impl Default for Branch {
    fn default() -> Self {
        Self {
            name: String::new(),
            is_default: false,
            is_current: false,
            is_protected: false,
            state: "active".to_string(),
            ahead_count: None,
            behind_count: None,
            tip_commit_time: None,
            tip_commit_message: None,
            last_commit: None,
        }
    }
}
