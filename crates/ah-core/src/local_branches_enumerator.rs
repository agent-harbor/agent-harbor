// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Branch Enumerator - Local Database Branch Discovery
//!
//! This module implements branch discovery from local repositories stored in the database.
//! It uses `VcsRepo::list_branches_with_info()` to get rich branch metadata including:
//! - Current branch detection (✓ indicator)
//! - Default/protected branch flags
//! - Ahead/behind counts relative to upstream
//! - Tip commit timestamps for recency sorting
//! - Branch state (active, merged, stale)

use std::time::UNIX_EPOCH;

use ah_domain_types::Branch;
use async_trait::async_trait;
use std::path::Path;

use crate::DatabaseManager;

/// Local database-based branch enumerator
///
/// Discovers branches from local repositories by:
/// 1. Querying repository information from the database
/// 2. Using ah-repo to get rich branch metadata from the actual repository
/// 3. Constructing Branch objects with full metadata for display
pub struct LocalBranchesEnumerator {
    /// Database manager for accessing repository records
    db_manager: DatabaseManager,
}

impl LocalBranchesEnumerator {
    /// Create a new local branch enumerator with a database manager
    pub fn new(db_manager: DatabaseManager) -> Self {
        Self { db_manager }
    }
}

#[async_trait]
impl super::BranchesEnumerator for LocalBranchesEnumerator {
    async fn list_branches(&self, repository_id: &str) -> Vec<Branch> {
        let repository_id = repository_id.trim();
        if repository_id.is_empty() {
            return Vec::new();
        }

        // Resolve repository root path and a best-effort default branch name.
        //
        // `repository_id` can be:
        // - a numeric DB repository ID (legacy/local mode)
        // - a filesystem path (current TUI draft value, custom path input)
        // - a stored remote URL (as exposed by LocalRepositoriesEnumerator)
        let root_path = match repository_id.parse::<i64>() {
            Ok(repo_id) => {
                let repo_record = match self.db_manager.get_repository_by_id(repo_id).await {
                    Ok(Some(record)) => record,
                    Ok(None) => {
                        tracing::warn!("Repository with ID {} not found", repo_id);
                        return Vec::new();
                    }
                    Err(e) => {
                        tracing::warn!("Failed to get repository {}: {}", repo_id, e);
                        return Vec::new();
                    }
                };

                match repo_record.root_path {
                    Some(path) => path,
                    None => {
                        tracing::warn!("Repository {} has no root path", repo_id);
                        return Vec::new();
                    }
                }
            }
            Err(_) => {
                // Prefer using the identifier as a path when it exists.
                if Path::new(repository_id).exists() {
                    match ah_repo::VcsRepo::new(repository_id) {
                        Ok(repo) => repo.root().to_string_lossy().to_string(),
                        Err(e) => {
                            tracing::warn!("Failed to open repository at {}: {}", repository_id, e);
                            return Vec::new();
                        }
                    }
                } else {
                    // Fall back to DB lookup by root_path or remote_url so repository pickers
                    // that display URLs still support branch selection.
                    let repo_record = match self.db_manager.list_repositories().await {
                        Ok(records) => records.into_iter().find(|record| {
                            record.root_path.as_deref() == Some(repository_id)
                                || record.remote_url.as_deref() == Some(repository_id)
                        }),
                        Err(e) => {
                            tracing::warn!("Failed to list repositories: {}", e);
                            None
                        }
                    };

                    let Some(repo_record) = repo_record else {
                        tracing::warn!(
                            "Could not resolve repository identifier '{}' to a local repository",
                            repository_id
                        );
                        return Vec::new();
                    };

                    match repo_record.root_path {
                        Some(path) => path,
                        None => {
                            tracing::warn!(
                                "Repository record for '{}' has no root path",
                                repository_id
                            );
                            return Vec::new();
                        }
                    }
                }
            }
        };

        // Open VCS repository (root_path already resolved).
        let repo = match ah_repo::VcsRepo::new(&root_path) {
            Ok(repo) => repo,
            Err(e) => {
                tracing::warn!("Failed to open repository at {}: {}", root_path, e);
                return Vec::new();
            }
        };

        // Try to get rich branch info first (Git only), fall back to simple branch names
        match repo.list_branches_with_info() {
            Ok(branches) => {
                tracing::debug!(
                    "Got {} branches with rich metadata from {}",
                    branches.len(),
                    root_path
                );
                branches
                    .into_iter()
                    .map(|vcs_branch| {
                        // Convert SystemTime to Unix timestamp (seconds since epoch)
                        let tip_commit_time = vcs_branch.tip_commit_time.and_then(|t| {
                            t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
                        });

                        Branch {
                            name: vcs_branch.name,
                            is_default: vcs_branch.is_default,
                            is_current: vcs_branch.is_current,
                            is_protected: vcs_branch.is_protected,
                            state: vcs_branch.state.to_string(),
                            ahead_count: vcs_branch.ahead_count,
                            behind_count: vcs_branch.behind_count,
                            tip_commit_time,
                            tip_commit_message: vcs_branch.tip_commit_message,
                            last_commit: vcs_branch.tip_commit,
                        }
                    })
                    .collect()
            }
            Err(e) => {
                // Fall back to simple branch names (for non-Git VCS or errors)
                tracing::debug!(
                    "Falling back to simple branch list for {}: {}",
                    root_path,
                    e
                );

                let branch_names = match repo.branches() {
                    Ok(names) => names,
                    Err(e) => {
                        tracing::warn!(
                            "Failed to get branches from repository {}: {}",
                            root_path,
                            e
                        );
                        return Vec::new();
                    }
                };

                // Use the current branch for is_current detection
                let current_branch = repo.current_branch().ok();

                branch_names
                    .into_iter()
                    .map(|name| {
                        let is_current =
                            current_branch.as_ref().map(|c| c == &name).unwrap_or(false);
                        let is_default = name == "main" || name == "master";

                        Branch {
                            name,
                            is_default,
                            is_current,
                            is_protected: is_default,
                            state: "active".to_string(),
                            ahead_count: None,
                            behind_count: None,
                            tip_commit_time: None,
                            tip_commit_message: None,
                            last_commit: None,
                        }
                    })
                    .collect()
            }
        }
    }

    fn description(&self) -> &str {
        "Local database branch discovery"
    }
}
