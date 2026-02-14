// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch information types for VCS operations.
//!
//! This module provides types for representing branch metadata extracted from
//! VCS repositories. The types are designed to be lightweight and focused on
//! the data that can be directly queried from the VCS.
//!
//! # Note
//!
//! This module is intentionally self-contained within `ah-repo` to avoid
//! circular dependencies with `ah-core` which depends on this crate.
//! Conversion to/from `ah_core::repository::BranchInfo` should be done
//! at the call site.

use serde::{Deserialize, Serialize};
use std::time::SystemTime;

/// State of a branch indicating its lifecycle status.
///
/// Mirrors `ah_core::repository::BranchState` for use within the `ah-repo` crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum VcsBranchState {
    /// Branch is actively being worked on.
    #[default]
    Active,

    /// Branch has been merged into the default branch.
    Merged,

    /// Branch has not been updated in a long time.
    Stale,

    /// Branch state cannot be determined.
    Unknown,
}

impl std::fmt::Display for VcsBranchState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Active => write!(f, "active"),
            Self::Merged => write!(f, "merged"),
            Self::Stale => write!(f, "stale"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// Comprehensive metadata about a branch within a repository.
///
/// This structure contains all information that can be directly queried from
/// a VCS about a branch. It supports both local and remote branches, including
/// tracking relationships and ahead/behind counts.
///
/// # Example
///
/// ```ignore
/// use ah_repo::branch::VcsBranchInfo;
///
/// let branch = VcsBranchInfo::new("feature/new-ui".to_string());
/// assert_eq!(branch.name, "feature/new-ui");
/// assert!(!branch.is_current);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VcsBranchInfo {
    /// The full branch name (e.g., "main", "feature/new-ui").
    ///
    /// For remote branches, this does NOT include the remote prefix.
    /// Use `remote` field to determine the remote name.
    pub name: String,

    /// Whether this is the currently checked-out branch.
    pub is_current: bool,

    /// Whether this is the default/primary branch for the repository.
    ///
    /// Typically "main", "master", "trunk", or "default" depending on VCS type.
    pub is_default: bool,

    /// Whether this branch is protected from direct pushes.
    ///
    /// Protected branches typically require pull requests and may have
    /// additional CI requirements before merging.
    pub is_protected: bool,

    /// SHA or commit identifier for the branch tip.
    ///
    /// For Git, this is the 40-character SHA-1 hash.
    pub tip_commit: Option<String>,

    /// Summary message of the tip commit (first line only).
    pub tip_commit_message: Option<String>,

    /// Timestamp of the tip commit.
    ///
    /// Used for sorting branches by recency and detecting stale branches.
    pub tip_commit_time: Option<SystemTime>,

    /// Number of commits this branch is ahead of the upstream/tracking branch.
    ///
    /// `None` if no upstream is configured or if the count cannot be determined.
    pub ahead_count: Option<usize>,

    /// Number of commits this branch is behind the upstream/tracking branch.
    ///
    /// `None` if no upstream is configured or if the count cannot be determined.
    pub behind_count: Option<usize>,

    /// Whether this is a remote-tracking branch (e.g., origin/main).
    pub is_remote: bool,

    /// Name of the remote this branch belongs to or tracks.
    ///
    /// For local branches with an upstream, this is the remote name (e.g., "origin").
    /// For remote-tracking branches, this is the remote they belong to.
    pub remote: Option<String>,

    /// Full name of the upstream branch this branch tracks.
    ///
    /// For example, "origin/main" or "upstream/develop".
    pub upstream: Option<String>,

    /// Current lifecycle state of the branch.
    pub state: VcsBranchState,
}

impl VcsBranchInfo {
    /// Create a new branch info with minimal required fields.
    ///
    /// Other fields are initialized with sensible defaults.
    pub fn new(name: String) -> Self {
        Self {
            name,
            is_current: false,
            is_default: false,
            is_protected: false,
            tip_commit: None,
            tip_commit_message: None,
            tip_commit_time: None,
            ahead_count: None,
            behind_count: None,
            is_remote: false,
            remote: None,
            upstream: None,
            state: VcsBranchState::Active,
        }
    }

    /// Create a new branch info for the current branch.
    pub fn new_current(name: String) -> Self {
        let mut branch = Self::new(name);
        branch.is_current = true;
        branch
    }

    /// Create a new branch info for a default/primary branch.
    pub fn new_default(name: String) -> Self {
        let mut branch = Self::new(name);
        branch.is_default = true;
        branch.is_protected = true; // Default branches are typically protected
        branch
    }

    /// Create a new branch info for a remote-tracking branch.
    pub fn new_remote(name: String, remote: String) -> Self {
        let mut branch = Self::new(name);
        branch.is_remote = true;
        branch.remote = Some(remote);
        branch
    }

    /// Set the tip commit information.
    pub fn with_tip_commit(
        mut self,
        commit: String,
        message: Option<String>,
        time: Option<SystemTime>,
    ) -> Self {
        self.tip_commit = Some(commit);
        self.tip_commit_message = message;
        self.tip_commit_time = time;
        self
    }

    /// Set the ahead/behind counts relative to upstream.
    pub fn with_ahead_behind(mut self, ahead: usize, behind: usize) -> Self {
        self.ahead_count = Some(ahead);
        self.behind_count = Some(behind);
        self
    }

    /// Set the upstream tracking branch.
    pub fn with_upstream(mut self, upstream: String, remote: Option<String>) -> Self {
        self.upstream = Some(upstream);
        if let Some(r) = remote {
            self.remote = Some(r);
        }
        self
    }

    /// Mark this branch as protected.
    pub fn with_protected(mut self, protected: bool) -> Self {
        self.is_protected = protected;
        self
    }

    /// Set the branch state.
    pub fn with_state(mut self, state: VcsBranchState) -> Self {
        self.state = state;
        self
    }

    /// Mark this as the current branch.
    pub fn with_current(mut self, is_current: bool) -> Self {
        self.is_current = is_current;
        self
    }

    /// Mark this as the default branch.
    pub fn with_default(mut self, is_default: bool) -> Self {
        self.is_default = is_default;
        self
    }

    /// Check if the branch has commits ahead of upstream.
    pub fn has_unpushed_commits(&self) -> bool {
        self.ahead_count.map(|c| c > 0).unwrap_or(false)
    }

    /// Check if the branch is behind upstream.
    pub fn needs_pull(&self) -> bool {
        self.behind_count.map(|c| c > 0).unwrap_or(false)
    }

    /// Get the display string for ahead/behind counts.
    ///
    /// Returns something like "+3 -2" or "+0 -0" if both are zero.
    /// Returns `None` if no upstream is configured.
    pub fn ahead_behind_display(&self) -> Option<String> {
        match (self.ahead_count, self.behind_count) {
            (Some(ahead), Some(behind)) => Some(format!("+{} -{}", ahead, behind)),
            _ => None,
        }
    }
}

impl PartialEq for VcsBranchInfo {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.is_remote == other.is_remote
    }
}

impl Eq for VcsBranchInfo {}

impl std::hash::Hash for VcsBranchInfo {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.is_remote.hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_branch_info_new() {
        let branch = VcsBranchInfo::new("feature/test".to_string());
        assert_eq!(branch.name, "feature/test");
        assert!(!branch.is_current);
        assert!(!branch.is_default);
        assert!(!branch.is_protected);
        assert!(!branch.is_remote);
        assert!(branch.tip_commit.is_none());
        assert!(branch.ahead_count.is_none());
        assert!(branch.behind_count.is_none());
        assert_eq!(branch.state, VcsBranchState::Active);
    }

    #[test]
    fn test_branch_info_new_current() {
        let branch = VcsBranchInfo::new_current("main".to_string());
        assert!(branch.is_current);
        assert!(!branch.is_default);
    }

    #[test]
    fn test_branch_info_new_default() {
        let branch = VcsBranchInfo::new_default("main".to_string());
        assert!(branch.is_default);
        assert!(branch.is_protected);
    }

    #[test]
    fn test_branch_info_new_remote() {
        let branch = VcsBranchInfo::new_remote("main".to_string(), "origin".to_string());
        assert!(branch.is_remote);
        assert_eq!(branch.remote, Some("origin".to_string()));
    }

    #[test]
    fn test_branch_info_with_tip_commit() {
        let branch = VcsBranchInfo::new("test".to_string()).with_tip_commit(
            "abc123".to_string(),
            Some("Test commit".to_string()),
            None,
        );
        assert_eq!(branch.tip_commit, Some("abc123".to_string()));
        assert_eq!(branch.tip_commit_message, Some("Test commit".to_string()));
    }

    #[test]
    fn test_branch_info_with_ahead_behind() {
        let branch = VcsBranchInfo::new("test".to_string()).with_ahead_behind(3, 2);
        assert_eq!(branch.ahead_count, Some(3));
        assert_eq!(branch.behind_count, Some(2));
        assert_eq!(branch.ahead_behind_display(), Some("+3 -2".to_string()));
    }

    #[test]
    fn test_branch_info_has_unpushed_commits() {
        let branch = VcsBranchInfo::new("test".to_string()).with_ahead_behind(3, 0);
        assert!(branch.has_unpushed_commits());

        let branch2 = VcsBranchInfo::new("test".to_string()).with_ahead_behind(0, 0);
        assert!(!branch2.has_unpushed_commits());

        let branch3 = VcsBranchInfo::new("test".to_string());
        assert!(!branch3.has_unpushed_commits());
    }

    #[test]
    fn test_branch_info_needs_pull() {
        let branch = VcsBranchInfo::new("test".to_string()).with_ahead_behind(0, 5);
        assert!(branch.needs_pull());

        let branch2 = VcsBranchInfo::new("test".to_string()).with_ahead_behind(0, 0);
        assert!(!branch2.needs_pull());
    }

    #[test]
    fn test_branch_state_display() {
        assert_eq!(VcsBranchState::Active.to_string(), "active");
        assert_eq!(VcsBranchState::Merged.to_string(), "merged");
        assert_eq!(VcsBranchState::Stale.to_string(), "stale");
        assert_eq!(VcsBranchState::Unknown.to_string(), "unknown");
    }

    #[test]
    fn test_branch_info_equality() {
        let branch1 = VcsBranchInfo::new("main".to_string());
        let branch2 = VcsBranchInfo::new("main".to_string()).with_ahead_behind(1, 0);
        // Equality is based on name and is_remote only
        assert_eq!(branch1, branch2);

        let branch3 = VcsBranchInfo::new_remote("main".to_string(), "origin".to_string());
        assert_ne!(branch1, branch3);
    }
}
