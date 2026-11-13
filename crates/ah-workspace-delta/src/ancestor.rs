// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ancestor commit search and environment compatibility checking.
//!
//! This module provides the core algorithm for finding the nearest ancestor
//! commit in VCS history that has a cached starting point. The search walks
//! backwards through commit history (using BFS to handle merge commits),
//! querying a `StartingPointProvider` at each commit until a match is found
//! or the search depth is exhausted.
//!
//! # Algorithm
//!
//! The ancestor search uses `git rev-list` (via `VcsRepo::ancestor_commits`)
//! which performs a reverse-chronological traversal. This naturally handles
//! merge commits by visiting all reachable ancestors in timestamp order.
//! At each visited commit, we query the `StartingPointProvider` to check
//! if a cached starting point exists.
//!
//! # Environment Compatibility
//!
//! When transferring workspace state between environments (e.g., host to
//! container, or between different VMs), "dirty mode" (direct working copy
//! transfer including build artifacts) is only safe when the environments
//! have matching architecture, OS, and distribution. The
//! `is_dirty_mode_compatible` function encodes this policy.

use ah_domain_types::starting_point::StartingPoint;
use ah_repo::VcsRepo;
use ah_starting_point::StartingPointProvider;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, trace, warn};

/// Errors that can occur during ancestor search.
#[derive(Debug, Error)]
pub enum AncestorSearchError {
    /// The VCS repository could not be accessed or a VCS command failed.
    #[error("VCS error: {0}")]
    Vcs(#[from] ah_repo::VcsError),

    /// The starting point provider returned an error.
    #[error("starting point provider error: {0}")]
    Provider(#[source] anyhow::Error),
}

/// Environment descriptor for cross-environment compatibility checking.
///
/// Captures the key properties of an execution environment that affect
/// binary compatibility of build artifacts. When host and target
/// environments differ in any of these properties, dirty mode (direct
/// working copy transfer including compiled artifacts) cannot be used
/// safely — only VCS-tracked file deltas should be applied.
///
/// # Examples
///
/// ```
/// use ah_workspace_delta::EnvironmentInfo;
///
/// let host = EnvironmentInfo {
///     arch: "x86_64".to_string(),
///     os: "linux".to_string(),
///     distro: Some("ubuntu".to_string()),
/// };
///
/// let target = EnvironmentInfo {
///     arch: "x86_64".to_string(),
///     os: "linux".to_string(),
///     distro: Some("ubuntu".to_string()),
/// };
///
/// assert!(ah_workspace_delta::is_dirty_mode_compatible(&host, &target));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentInfo {
    /// CPU architecture identifier (e.g., "x86_64", "aarch64", "arm").
    pub arch: String,

    /// Operating system identifier (e.g., "linux", "macos", "windows").
    pub os: String,

    /// Linux distribution or OS variant (e.g., "ubuntu", "alpine", "fedora").
    ///
    /// `None` for non-Linux systems or when the distro is irrelevant. When
    /// both environments have `None`, they are considered compatible on
    /// this dimension. When one has `Some` and the other has `None`, they
    /// are considered incompatible to err on the side of caution.
    pub distro: Option<String>,
}

/// Result of a successful ancestor search.
///
/// Contains the matching commit hash, the associated starting point, and
/// how far back in history the match was found.
#[derive(Debug)]
pub struct AncestorMatch {
    /// The commit hash that has a cached starting point.
    pub commit: String,

    /// The starting point associated with this commit.
    pub starting_point: StartingPoint,

    /// How many commits back from the search origin this match was found.
    ///
    /// A depth of 0 means the search origin itself has a cached starting
    /// point. A depth of 1 means its immediate parent has one, etc.
    pub depth: usize,
}

/// Find the nearest ancestor commit that has a cached starting point.
///
/// Walks backwards through commit history from `from_commit`, querying
/// the `StartingPointProvider` at each commit. Returns the first match
/// or `None` if no ancestor within `max_depth` commits has a starting point.
///
/// The traversal is performed by `VcsRepo::ancestor_commits` which uses
/// `git rev-list` under the hood. This handles merge commits correctly by
/// visiting all reachable ancestors in reverse chronological order, ensuring
/// that the most recent ancestor with a cached starting point is found
/// regardless of which branch it was on.
///
/// # Arguments
///
/// * `repo` - The VCS repository to search in
/// * `provider` - The starting point provider to query for cached starting points
/// * `repo_url` - The repository URL used to query the provider
/// * `from_commit` - The commit hash or ref to start searching from
/// * `max_depth` - Maximum number of commits to examine (must be > 0)
///
/// # Returns
///
/// * `Ok(Some(AncestorMatch))` - Found an ancestor with a cached starting point
/// * `Ok(None)` - No ancestor within `max_depth` has a cached starting point
/// * `Err(AncestorSearchError)` - VCS or provider error
///
/// # Examples
///
/// ```ignore
/// let repo = VcsRepo::new(".")?;
/// let provider = InMemoryStartingPointProvider::new();
///
/// if let Some(ancestor) = find_nearest_ancestor_with_starting_point(
///     &repo, &provider, "https://github.com/example/repo", "HEAD", 100
/// ).await? {
///     println!("Found cached state at commit {} (depth {})",
///         ancestor.commit, ancestor.depth);
/// }
/// ```
pub async fn find_nearest_ancestor_with_starting_point(
    repo: &VcsRepo,
    provider: &dyn StartingPointProvider,
    repo_url: &str,
    from_commit: &str,
    max_depth: usize,
) -> Result<Option<AncestorMatch>, AncestorSearchError> {
    if max_depth == 0 {
        debug!("ancestor search skipped: max_depth is 0");
        return Ok(None);
    }

    // Get the list of ancestor commits from the VCS. This includes
    // from_commit itself as the first entry, followed by its ancestors
    // in reverse chronological order.
    let ancestors = repo.ancestor_commits(from_commit, max_depth)?;

    debug!(
        from_commit = from_commit,
        ancestor_count = ancestors.len(),
        max_depth = max_depth,
        "starting ancestor search"
    );

    for (depth, commit) in ancestors.iter().enumerate() {
        trace!(
            commit = commit.as_str(),
            depth = depth,
            "checking commit for cached starting point"
        );

        // Query the provider for any starting point at this commit.
        // We pass kind=None to match any kind (CleanClone, CleanBuild, Dirty).
        match provider.find(repo_url, commit, None).await {
            Ok(Some(starting_point)) => {
                debug!(
                    commit = commit.as_str(),
                    depth = depth,
                    kind = ?starting_point.kind,
                    "found cached starting point at ancestor"
                );
                return Ok(Some(AncestorMatch {
                    commit: commit.clone(),
                    starting_point,
                    depth,
                }));
            }
            Ok(None) => {
                // No starting point at this commit, continue searching.
            }
            Err(e) => {
                // Log the error but continue searching. A transient provider
                // failure for one commit should not abort the entire search.
                warn!(
                    commit = commit.as_str(),
                    depth = depth,
                    error = %e,
                    "provider error while checking commit, continuing search"
                );
            }
        }
    }

    debug!(
        from_commit = from_commit,
        max_depth = max_depth,
        "no ancestor with cached starting point found"
    );
    Ok(None)
}

/// Check if dirty mode (direct working copy transfer) is compatible
/// between host and target environments.
///
/// Dirty mode transfers the entire working copy state including build
/// artifacts, object files, cached dependencies, and other binary data.
/// This is only safe when the target environment can execute the same
/// binaries as the host — i.e., when architecture, OS, and distribution
/// all match.
///
/// When environments differ, only VCS-tracked file deltas (source code
/// changes) should be transferred, and the target environment should
/// rebuild from its own cached starting point.
///
/// # Rules
///
/// - Architecture must match exactly (e.g., "x86_64" != "aarch64")
/// - OS must match exactly (e.g., "linux" != "macos")
/// - Distro must match when both are specified. If one is `None` and
///   the other is `Some`, they are considered incompatible to err on
///   the side of caution (different base libraries, different ABIs).
///
/// # Examples
///
/// ```
/// use ah_workspace_delta::EnvironmentInfo;
/// use ah_workspace_delta::is_dirty_mode_compatible;
///
/// // Same environment: compatible
/// let env_a = EnvironmentInfo {
///     arch: "x86_64".to_string(),
///     os: "linux".to_string(),
///     distro: Some("ubuntu".to_string()),
/// };
/// assert!(is_dirty_mode_compatible(&env_a, &env_a));
///
/// // Different arch: incompatible
/// let env_b = EnvironmentInfo {
///     arch: "aarch64".to_string(),
///     os: "linux".to_string(),
///     distro: Some("ubuntu".to_string()),
/// };
/// assert!(!is_dirty_mode_compatible(&env_a, &env_b));
/// ```
pub fn is_dirty_mode_compatible(host: &EnvironmentInfo, target: &EnvironmentInfo) -> bool {
    // Architecture must match exactly. Cross-architecture builds produce
    // incompatible binaries (e.g., x86_64 ELF vs aarch64 ELF).
    if host.arch != target.arch {
        return false;
    }

    // OS must match exactly. Build artifacts on Linux vs macOS vs Windows
    // use entirely different binary formats and dynamic library systems.
    if host.os != target.os {
        return false;
    }

    // Distribution check: when specified, must match. Different Linux
    // distros may have different libc versions (glibc vs musl), different
    // system library versions, and different ABI conventions. Err on the
    // side of caution when either side lacks distro info.
    match (&host.distro, &target.distro) {
        (Some(h), Some(t)) => h == t,
        (None, None) => true,
        // One has distro info, the other does not — consider incompatible
        // to avoid subtle binary incompatibilities.
        _ => false,
    }
}

// =========================================================================
// Tests
// =========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    use std::collections::HashSet;
    use std::path::Path;
    use std::process::Stdio;

    use ah_repo::test_helpers::{create_git_repo, git_available};
    use ah_starting_point::InMemoryStartingPointProvider;

    /// Helper: create a commit in a git repo by writing a file and committing it.
    ///
    /// Returns the full commit hash of the newly created commit.
    async fn make_commit(repo_path: &Path, filename: &str, content: &str, message: &str) -> String {
        ah_repo::test_helpers::create_commit(repo_path, filename, content, message)
            .await
            .expect("failed to create commit")
    }

    /// Helper: run a git command in a directory and return stdout.
    fn git_cmd(repo_path: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("failed to execute git command");

        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );

        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Helper: create an InMemoryStartingPointProvider pre-loaded with
    /// starting points for the specified commit hashes.
    async fn provider_with_commits(
        repo_url: &str,
        commits: &[&str],
    ) -> InMemoryStartingPointProvider {
        let provider = InMemoryStartingPointProvider::new();
        for commit in commits {
            provider
                .create_clean_clone(repo_url, commit)
                .await
                .expect("failed to create starting point in test provider");
        }
        provider
    }

    // =====================================================================
    // Verification Test 1: test_ancestor_search_linear_history
    // =====================================================================

    /// Finds ancestor in linear git history.
    ///
    /// Creates a repo with linear history: A -> B -> C -> D (HEAD).
    /// Provider has a starting point for commit B.
    /// Search from D should find B at depth 2.
    #[tokio::test]
    async fn test_ancestor_search_linear_history() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let repo_url = "https://example.com/test-repo";

        // The initial commit from create_git_repo is commit A.
        // Create commits B, C, D.
        let commit_b = make_commit(repo_path, "b.txt", "content b", "Commit B").await;
        let _commit_c = make_commit(repo_path, "c.txt", "content c", "Commit C").await;
        let commit_d = make_commit(repo_path, "d.txt", "content d", "Commit D").await;

        // Set up the provider with a starting point at commit B.
        let provider = provider_with_commits(repo_url, &[&commit_b]).await;

        // Open the repo through ah-repo's VcsRepo abstraction.
        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");

        // Search from commit D (HEAD). Should find commit B at depth 2.
        let result = find_nearest_ancestor_with_starting_point(
            &vcs_repo, &provider, repo_url, &commit_d, 100,
        )
        .await
        .expect("ancestor search failed");

        let ancestor = result.expect("expected to find an ancestor match");
        assert_eq!(
            ancestor.commit, commit_b,
            "should find commit B as the nearest ancestor with a starting point"
        );
        assert_eq!(
            ancestor.depth, 2,
            "commit B is 2 steps back from D in the linear history"
        );
    }

    // =====================================================================
    // Verification Test 2: test_ancestor_search_with_merges
    // =====================================================================

    /// Handles merge commits correctly.
    ///
    /// Creates a repo with merge history:
    /// ```text
    /// A -> B -> C -> F (HEAD, merge of C+E)
    ///       \-> D -> E
    /// ```
    /// Provider has starting point for commit D.
    /// Search from F should find D (reachable via the E parent of the merge).
    #[tokio::test]
    async fn test_ancestor_search_with_merges() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let repo_url = "https://example.com/test-repo-merge";

        // A is the initial commit (from create_git_repo).
        // Create B on main.
        let commit_b = make_commit(repo_path, "b.txt", "content b", "Commit B").await;

        // Create a side branch from B for the D -> E chain.
        git_cmd(repo_path, &["checkout", "-b", "side-branch"]);
        let commit_d = make_commit(repo_path, "d.txt", "content d", "Commit D").await;
        let commit_e = make_commit(repo_path, "e.txt", "content e", "Commit E").await;

        // Go back to main and create C.
        git_cmd(repo_path, &["checkout", "main"]);
        let _commit_c = make_commit(repo_path, "c.txt", "content c", "Commit C").await;

        // Merge side-branch into main to create F.
        git_cmd(repo_path, &["merge", "side-branch", "-m", "Merge commit F"]);
        let commit_f = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Set up the provider with a starting point at commit D.
        let provider = provider_with_commits(repo_url, &[&commit_d]).await;

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");

        // Search from F. Should find D (reachable through the side branch
        // parent of the merge commit F).
        let result = find_nearest_ancestor_with_starting_point(
            &vcs_repo, &provider, repo_url, &commit_f, 100,
        )
        .await
        .expect("ancestor search failed");

        let ancestor = result.expect("expected to find an ancestor match");
        assert_eq!(
            ancestor.commit, commit_d,
            "should find commit D as the nearest ancestor with a starting point"
        );

        // Verify that D is indeed reachable from F. The exact depth depends
        // on git rev-list's traversal order (which is by timestamp), but D
        // must be found somewhere in the ancestors.
        assert!(
            ancestor.depth > 0,
            "commit D should be at depth > 0 from the merge commit F"
        );

        // Also verify that the ancestors from F include both branches.
        let all_ancestors =
            vcs_repo.ancestor_commits(&commit_f, 100).expect("ancestor_commits failed");
        let ancestor_set: HashSet<&str> = all_ancestors.iter().map(|s| s.as_str()).collect();
        assert!(
            ancestor_set.contains(commit_b.as_str()),
            "ancestors of F should include B"
        );
        assert!(
            ancestor_set.contains(commit_d.as_str()),
            "ancestors of F should include D"
        );
        assert!(
            ancestor_set.contains(commit_e.as_str()),
            "ancestors of F should include E"
        );
    }

    // =====================================================================
    // Verification Test 3: test_ancestor_search_no_match
    // =====================================================================

    /// Returns None when no ancestor has a cached starting point.
    ///
    /// Creates a repo with history A -> B -> C.
    /// Provider returns None for all commits.
    /// Search should return None.
    #[tokio::test]
    async fn test_ancestor_search_no_match() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let repo_url = "https://example.com/test-repo-no-match";

        // A is the initial commit. Create B and C.
        let _commit_b = make_commit(repo_path, "b.txt", "content b", "Commit B").await;
        let commit_c = make_commit(repo_path, "c.txt", "content c", "Commit C").await;

        // Empty provider — no starting points for any commit.
        let provider = InMemoryStartingPointProvider::new();

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");

        let result = find_nearest_ancestor_with_starting_point(
            &vcs_repo, &provider, repo_url, &commit_c, 100,
        )
        .await
        .expect("ancestor search failed");

        assert!(
            result.is_none(),
            "should return None when no ancestor has a cached starting point"
        );
    }

    // =====================================================================
    // Verification Test 4: test_cross_env_dirty_mode_rejected
    // =====================================================================

    /// Dirty mode is rejected when host and target environment differ
    /// in arch, OS, or distro.
    #[test]
    fn test_cross_env_dirty_mode_rejected() {
        let base = EnvironmentInfo {
            arch: "x86_64".to_string(),
            os: "linux".to_string(),
            distro: Some("ubuntu".to_string()),
        };

        // Same environment: should be compatible.
        assert!(
            is_dirty_mode_compatible(&base, &base),
            "identical environments should be compatible"
        );

        // Different architecture: should be incompatible.
        let diff_arch = EnvironmentInfo {
            arch: "aarch64".to_string(),
            os: "linux".to_string(),
            distro: Some("ubuntu".to_string()),
        };
        assert!(
            !is_dirty_mode_compatible(&base, &diff_arch),
            "different arch should be incompatible"
        );

        // Different OS: should be incompatible.
        let diff_os = EnvironmentInfo {
            arch: "x86_64".to_string(),
            os: "macos".to_string(),
            distro: Some("ubuntu".to_string()),
        };
        assert!(
            !is_dirty_mode_compatible(&base, &diff_os),
            "different OS should be incompatible"
        );

        // Different distro: should be incompatible.
        let diff_distro = EnvironmentInfo {
            arch: "x86_64".to_string(),
            os: "linux".to_string(),
            distro: Some("alpine".to_string()),
        };
        assert!(
            !is_dirty_mode_compatible(&base, &diff_distro),
            "different distro should be incompatible"
        );

        // One has distro, the other does not: should be incompatible.
        let no_distro = EnvironmentInfo {
            arch: "x86_64".to_string(),
            os: "linux".to_string(),
            distro: None,
        };
        assert!(
            !is_dirty_mode_compatible(&base, &no_distro),
            "distro present vs absent should be incompatible"
        );
        assert!(
            !is_dirty_mode_compatible(&no_distro, &base),
            "distro absent vs present should be incompatible"
        );

        // Both have no distro with matching arch/os: should be compatible.
        let no_distro_2 = EnvironmentInfo {
            arch: "x86_64".to_string(),
            os: "linux".to_string(),
            distro: None,
        };
        assert!(
            is_dirty_mode_compatible(&no_distro, &no_distro_2),
            "both without distro, same arch/os should be compatible"
        );

        // Non-Linux matching distro: should be compatible.
        let macos_a = EnvironmentInfo {
            arch: "aarch64".to_string(),
            os: "macos".to_string(),
            distro: None,
        };
        let macos_b = EnvironmentInfo {
            arch: "aarch64".to_string(),
            os: "macos".to_string(),
            distro: None,
        };
        assert!(
            is_dirty_mode_compatible(&macos_a, &macos_b),
            "matching macOS environments should be compatible"
        );
    }

    // =====================================================================
    // Additional tests for edge cases
    // =====================================================================

    /// Verifies that max_depth=0 returns None immediately without querying.
    #[tokio::test]
    async fn test_ancestor_search_zero_depth() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let repo_url = "https://example.com/test-repo-zero";

        let commit_a = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Provider has a starting point for the initial commit.
        let provider = provider_with_commits(repo_url, &[&commit_a]).await;

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");

        // max_depth=0 should return None without searching.
        let result =
            find_nearest_ancestor_with_starting_point(&vcs_repo, &provider, repo_url, &commit_a, 0)
                .await
                .expect("ancestor search failed");

        assert!(
            result.is_none(),
            "max_depth=0 should return None immediately"
        );
    }

    /// Verifies that the search finds the current commit (depth 0) if it
    /// has a cached starting point.
    #[tokio::test]
    async fn test_ancestor_search_current_commit_match() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let repo_url = "https://example.com/test-repo-current";

        let commit_b = make_commit(repo_path, "b.txt", "content b", "Commit B").await;

        // Provider has a starting point for the HEAD commit itself.
        let provider = provider_with_commits(repo_url, &[&commit_b]).await;

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");

        let result = find_nearest_ancestor_with_starting_point(
            &vcs_repo, &provider, repo_url, &commit_b, 100,
        )
        .await
        .expect("ancestor search failed");

        let ancestor = result.expect("expected to find a match at depth 0");
        assert_eq!(ancestor.commit, commit_b);
        assert_eq!(
            ancestor.depth, 0,
            "current commit match should be at depth 0"
        );
    }

    /// Verifies that parent_commits and ancestor_commits work correctly
    /// on VcsRepo (ah-repo integration).
    #[tokio::test]
    async fn test_vcs_repo_parent_and_ancestor_commits() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        let commit_a = git_cmd(repo_path, &["rev-parse", "HEAD"]);
        let commit_b = make_commit(repo_path, "b.txt", "content b", "Commit B").await;
        let commit_c = make_commit(repo_path, "c.txt", "content c", "Commit C").await;

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");

        // Test parent_commits: C's parent should be B.
        let parents_of_c = vcs_repo.parent_commits(&commit_c).expect("parent_commits failed");
        assert_eq!(parents_of_c.len(), 1, "C should have exactly one parent");
        assert_eq!(parents_of_c[0], commit_b, "C's parent should be B");

        // Test parent_commits: A (root commit) should have no parents.
        let parents_of_a = vcs_repo.parent_commits(&commit_a).expect("parent_commits failed");
        assert!(
            parents_of_a.is_empty(),
            "root commit should have no parents"
        );

        // Test ancestor_commits: from C with max_depth=3 should return C, B, A.
        let ancestors = vcs_repo.ancestor_commits(&commit_c, 3).expect("ancestor_commits failed");
        assert_eq!(ancestors.len(), 3, "should find 3 ancestors (C, B, A)");
        assert_eq!(ancestors[0], commit_c, "first ancestor should be C itself");
        assert_eq!(ancestors[1], commit_b, "second ancestor should be B");
        assert_eq!(ancestors[2], commit_a, "third ancestor should be A");

        // Test ancestor_commits with max_depth=1: should return only C.
        let limited = vcs_repo.ancestor_commits(&commit_c, 1).expect("ancestor_commits failed");
        assert_eq!(limited.len(), 1, "max_depth=1 should return only 1 commit");
        assert_eq!(limited[0], commit_c, "should be C itself");
    }
}
