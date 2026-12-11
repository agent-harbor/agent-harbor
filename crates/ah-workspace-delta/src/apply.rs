// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local delta application.
//!
//! This module applies a computed [`WorkspaceDelta`] to a target repository
//! that has been checked out at the ancestor commit. The application proceeds
//! in strict layer order:
//!
//! 1. **Committed changes** — the unified diff from ancestor to HEAD is applied
//!    to both the working tree and index.
//! 2. **Staged changes** — applied to both the working tree and the index so
//!    that `git diff --cached` on the target matches the source.
//! 3. **Unstaged changes** — applied to the working tree only (NOT staged),
//!    so that `git diff` on the target matches the source.
//! 4. **Untracked files** — written directly to the filesystem at their
//!    relative paths. Executable permission bits are preserved.
//! 5. **Binary files** — written directly to the filesystem at their
//!    respective paths.
//!
//! # Conflict Handling
//!
//! Each layer records its own success or failure independently. When a layer
//! fails, the error includes the layer name and the VCS error details so the
//! caller can provide actionable diagnostics. Subsequent layers are NOT
//! attempted after a failure, since later layers depend on earlier ones
//! having applied cleanly.
//!
//! # Architecture
//!
//! All VCS operations go through the `ah-repo` crate's `VcsRepo` abstraction.
//! This module never calls git (or any other VCS) commands directly.

use ah_repo::VcsRepo;
use std::path::{Component, Path, PathBuf};
use tracing::{debug, trace, warn};

use crate::compute::{BinaryFileEntry, DeltaLayer, UntrackedFile, WorkspaceDelta};

/// Result of applying a delta to a workspace.
///
/// Contains per-layer results and summary counts for untracked and binary
/// files written. Even when `success` is `true`, the caller should inspect
/// the layer results for details.
#[derive(Debug)]
pub struct DeltaApplicationResult {
    /// Whether the application was fully successful across all layers.
    pub success: bool,

    /// Per-layer application results, in application order.
    ///
    /// A layer that was not present in the delta (e.g., no staged changes)
    /// is omitted from this list — only layers that were actually applied
    /// (or failed to apply) appear here.
    pub layers: Vec<LayerApplicationResult>,

    /// Number of untracked files successfully written to the filesystem.
    pub untracked_files_written: usize,

    /// Number of binary files successfully written to the filesystem.
    pub binary_files_written: usize,
}

/// Result of applying a single delta layer.
///
/// Records which layer was applied and whether it succeeded or failed.
/// On failure, the `error` field contains a human-readable description
/// of what went wrong.
#[derive(Debug)]
pub struct LayerApplicationResult {
    /// Which delta layer this result is for.
    pub layer: DeltaLayer,

    /// Whether this layer applied successfully.
    pub success: bool,

    /// Error details if the layer failed to apply.
    ///
    /// `None` when `success` is `true`.
    pub error: Option<String>,
}

/// Errors that can occur during delta application.
///
/// The error variants carry enough context to produce actionable diagnostics:
/// which layer failed, what the VCS reported, and so on.
#[derive(thiserror::Error, Debug)]
pub enum DeltaApplyError {
    /// A patch failed to apply due to conflicts or incompatible state.
    ///
    /// This typically means the target repository's working tree does not
    /// match the expected baseline for this layer. The `layer` field
    /// indicates which layer failed, and `details` contains the VCS
    /// error message.
    #[error("patch conflict in {layer} layer: {details}")]
    PatchConflict {
        /// The delta layer that failed to apply.
        layer: DeltaLayer,
        /// Human-readable details from the VCS about why the patch failed.
        details: String,
    },

    /// A VCS operation failed for reasons other than a patch conflict.
    #[error("VCS error: {0}")]
    Vcs(#[from] ah_repo::VcsError),

    /// An I/O error occurred while writing files to the filesystem.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// A delta entry tried to write outside the repository.
    #[error("invalid delta path '{path}': {reason}")]
    InvalidPath {
        /// The attacker-controlled path from the delta payload.
        path: String,
        /// Why the path was rejected.
        reason: String,
    },
}

/// Apply a workspace delta to a target repository.
///
/// The target repository must be checked out at the delta's ancestor commit.
/// This function applies each layer of the delta in order, reconstructing
/// the full working copy state (committed changes, staged changes, unstaged
/// changes, untracked files, and binary files).
///
/// # Layer Application Order
///
/// 1. **Committed patch** (`ancestor..HEAD`): Applied to the working tree,
///    then all changes are staged and committed (via stage + reset) so the
///    repository's HEAD reflects the committed state. Actually, for local
///    application, we apply to the working tree and leave the index alone —
///    the committed patch represents changes that are already part of the
///    commit history, so applying them to the working tree is sufficient.
///
/// 2. **Staged patch**: Applied to both the working tree AND the index
///    (via `apply_patch` + `apply_patch_to_index`), so that `git diff --cached`
///    shows the correct staged changes.
///
/// 3. **Unstaged patch**: Applied to the working tree only (NOT the index),
///    so that `git diff` (unstaged) shows the correct unstaged changes.
///
/// 4. **Untracked files**: Written directly to the filesystem at their
///    relative paths within the repository. Executable permission bits are
///    set where applicable.
///
/// 5. **Binary files**: Written directly to the filesystem. Files in the
///    committed or staged layers are also staged in the index if needed.
///
/// # Error Handling
///
/// On failure, the returned `DeltaApplyError` indicates which layer failed
/// and why. The function does NOT attempt to apply subsequent layers after
/// a failure, since later layers depend on earlier ones having applied
/// cleanly.
///
/// # Arguments
///
/// * `repo` - The target VCS repository, checked out at the ancestor commit
/// * `delta` - The workspace delta to apply
///
/// # Returns
///
/// A `DeltaApplicationResult` on success, or a `DeltaApplyError` on failure.
///
/// # Example
///
/// ```ignore
/// use ah_workspace_delta::apply::apply_delta;
/// use ah_repo::VcsRepo;
///
/// let repo = VcsRepo::new("/path/to/target")?;
/// let result = apply_delta(&repo, &delta)?;
/// assert!(result.success, "delta application failed");
/// ```
pub fn apply_delta(
    repo: &VcsRepo,
    delta: &WorkspaceDelta,
) -> Result<DeltaApplicationResult, DeltaApplyError> {
    debug!(
        ancestor = delta.ancestor_commit.as_str(),
        head = delta.head_commit.as_str(),
        has_committed = delta.committed_patch.is_some(),
        has_staged = delta.staged_patch.is_some(),
        has_unstaged = delta.unstaged_patch.is_some(),
        untracked_count = delta.untracked_files.len(),
        binary_count = delta.binary_files.len(),
        "applying workspace delta"
    );

    let mut layers = Vec::new();

    // Layer 1: Committed changes (ancestor..HEAD).
    //
    // Apply the committed patch to the working tree. This brings the
    // working tree from the ancestor state to the HEAD state. We do NOT
    // stage these changes — they represent committed history, and the
    // target repo's HEAD is at the ancestor. The working tree gets the
    // HEAD content, the index stays at ancestor for now.
    if let Some(ref patch) = delta.committed_patch {
        trace!(patch_len = patch.len(), "applying committed patch");
        match repo.apply_patch(patch) {
            Ok(()) => {
                debug!("committed patch applied successfully");
                layers.push(LayerApplicationResult {
                    layer: DeltaLayer::Committed,
                    success: true,
                    error: None,
                });
            }
            Err(e) => {
                let details = format!("{}", e);
                warn!(error = details.as_str(), "committed patch failed to apply");
                layers.push(LayerApplicationResult {
                    layer: DeltaLayer::Committed,
                    success: false,
                    error: Some(details.clone()),
                });
                return Err(DeltaApplyError::PatchConflict {
                    layer: DeltaLayer::Committed,
                    details,
                });
            }
        }
    }

    // Layer 2: Staged changes.
    //
    // Apply the staged patch to both the working tree and the index.
    // The staged patch is relative to HEAD (the committed state). At this
    // point the working tree is at HEAD state (after applying committed
    // patch), but the index is still at the ancestor. We need the index
    // to reflect HEAD + staged changes, and the working tree also needs
    // the staged changes applied.
    //
    // Strategy:
    // 1. First, update the index to match the working tree (which is at
    //    HEAD state) by staging all committed changes.
    // 2. Then apply the staged patch to both working tree and index.
    if let Some(ref patch) = delta.staged_patch {
        trace!(patch_len = patch.len(), "applying staged patch");

        // If we applied committed changes, we need the index to be at
        // HEAD state before applying the staged patch (since the staged
        // patch is relative to HEAD). Stage all current working tree
        // changes to bring the index up to HEAD.
        if delta.committed_patch.is_some() {
            trace!("staging committed changes to bring index to HEAD state");
            repo.stage_file(".")?;
        }

        // Apply staged patch to working tree first...
        match repo.apply_patch(patch) {
            Ok(()) => {
                // ...then apply the same patch to the index.
                match repo.apply_patch_to_index(patch) {
                    Ok(()) => {
                        debug!("staged patch applied successfully");
                        layers.push(LayerApplicationResult {
                            layer: DeltaLayer::Staged,
                            success: true,
                            error: None,
                        });
                    }
                    Err(e) => {
                        let details = format!("{}", e);
                        warn!(
                            error = details.as_str(),
                            "staged patch failed to apply to index"
                        );
                        layers.push(LayerApplicationResult {
                            layer: DeltaLayer::Staged,
                            success: false,
                            error: Some(details.clone()),
                        });
                        return Err(DeltaApplyError::PatchConflict {
                            layer: DeltaLayer::Staged,
                            details,
                        });
                    }
                }
            }
            Err(e) => {
                let details = format!("{}", e);
                warn!(
                    error = details.as_str(),
                    "staged patch failed to apply to working tree"
                );
                layers.push(LayerApplicationResult {
                    layer: DeltaLayer::Staged,
                    success: false,
                    error: Some(details.clone()),
                });
                return Err(DeltaApplyError::PatchConflict {
                    layer: DeltaLayer::Staged,
                    details,
                });
            }
        }
    } else if delta.committed_patch.is_some() {
        // No staged patch, but we applied committed changes. We still
        // need the index to reflect HEAD state (committed changes should
        // be in the index).
        trace!("staging committed changes to bring index to HEAD state (no staged patch)");
        repo.stage_file(".")?;
    }

    // Layer 3: Unstaged changes.
    //
    // Apply the unstaged patch to the working tree only (NOT the index).
    // The unstaged patch is relative to the index (HEAD + staged changes),
    // which is exactly the state we have now.
    if let Some(ref patch) = delta.unstaged_patch {
        trace!(patch_len = patch.len(), "applying unstaged patch");
        match repo.apply_patch(patch) {
            Ok(()) => {
                debug!("unstaged patch applied successfully");
                layers.push(LayerApplicationResult {
                    layer: DeltaLayer::Unstaged,
                    success: true,
                    error: None,
                });
            }
            Err(e) => {
                let details = format!("{}", e);
                warn!(error = details.as_str(), "unstaged patch failed to apply");
                layers.push(LayerApplicationResult {
                    layer: DeltaLayer::Unstaged,
                    success: false,
                    error: Some(details.clone()),
                });
                return Err(DeltaApplyError::PatchConflict {
                    layer: DeltaLayer::Unstaged,
                    details,
                });
            }
        }
    }

    // Layer 4: Untracked files.
    //
    // Write untracked file content directly to the filesystem. These files
    // are not tracked by VCS, so we simply create them at their relative
    // paths within the repository.
    let untracked_files_written = write_untracked_files(repo, &delta.untracked_files)?;
    debug!(count = untracked_files_written, "untracked files written");

    // Layer 5: Binary files.
    //
    // Write binary file content directly to the filesystem. Binary files
    // in the committed or staged layers need to be staged in the index
    // as well.
    let binary_files_written = write_binary_files(repo, &delta.binary_files)?;
    debug!(count = binary_files_written, "binary files written");

    let success = layers.iter().all(|l| l.success);

    debug!(
        success = success,
        layer_count = layers.len(),
        untracked = untracked_files_written,
        binary = binary_files_written,
        "delta application complete"
    );

    Ok(DeltaApplicationResult {
        success,
        layers,
        untracked_files_written,
        binary_files_written,
    })
}

/// Write untracked files to the filesystem within the repository.
///
/// Creates parent directories as needed. Sets the executable permission
/// bit on Unix systems when the source file was executable.
///
/// Returns the number of files successfully written.
fn write_untracked_files(
    repo: &VcsRepo,
    files: &[UntrackedFile],
) -> Result<usize, DeltaApplyError> {
    let mut count = 0;

    for file in files {
        let target_path = prepare_delta_file_target(repo, &file.path)?;

        std::fs::write(&target_path, &file.content)?;

        // Set executable permission bit on Unix if the source file was executable.
        #[cfg(unix)]
        if file.is_executable {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&target_path)?.permissions();
            // Add execute bits for owner, group, and others where read
            // is already set (mimicking chmod +x behavior).
            let mode = perms.mode();
            let exec_bits = (mode & 0o444) >> 2; // derive exec from read bits
            perms.set_mode(mode | exec_bits);
            std::fs::set_permissions(&target_path, perms)?;
        }

        trace!(
            path = file.path.as_str(),
            size = file.content.len(),
            executable = file.is_executable,
            "wrote untracked file"
        );
        count += 1;
    }

    Ok(count)
}

/// Write binary files to the filesystem within the repository.
///
/// For binary files in the committed or staged layers, the files are also
/// staged in the index via `repo.stage_file()`. Binary files in the
/// unstaged layer are written to the working tree only.
///
/// Returns the number of files successfully written.
fn write_binary_files(repo: &VcsRepo, files: &[BinaryFileEntry]) -> Result<usize, DeltaApplyError> {
    let mut count = 0;

    for file in files {
        let target_path = prepare_delta_file_target(repo, &file.path)?;

        std::fs::write(&target_path, &file.content)?;

        // Binary files that belong to committed or staged layers should
        // also be reflected in the index.
        match file.layer {
            DeltaLayer::Committed | DeltaLayer::Staged => {
                repo.stage_file(&file.path)?;
            }
            DeltaLayer::Unstaged => {
                // Unstaged binary changes should NOT be in the index.
            }
        }

        trace!(
            path = file.path.as_str(),
            layer = %file.layer,
            size = file.content.len(),
            "wrote binary file"
        );
        count += 1;
    }

    Ok(count)
}

fn prepare_delta_file_target(repo: &VcsRepo, path: &str) -> Result<PathBuf, DeltaApplyError> {
    validate_relative_delta_path(path)?;

    let repo_root = repo.root().canonicalize()?;
    let target_path = repo_root.join(path);
    let parent = target_path.parent().ok_or_else(|| DeltaApplyError::InvalidPath {
        path: path.to_string(),
        reason: "path has no parent directory".to_string(),
    })?;

    create_delta_parent_dirs(&repo_root, Path::new(path), path)?;
    let parent_root = parent.canonicalize()?;
    if !parent_root.starts_with(&repo_root) {
        return Err(DeltaApplyError::InvalidPath {
            path: path.to_string(),
            reason: "resolved parent escapes repository root".to_string(),
        });
    }

    if target_path
        .symlink_metadata()
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(DeltaApplyError::InvalidPath {
            path: path.to_string(),
            reason: "target path is a symlink".to_string(),
        });
    }

    Ok(target_path)
}

fn create_delta_parent_dirs(
    repo_root: &Path,
    relative_path: &Path,
    original_path: &str,
) -> Result<(), DeltaApplyError> {
    let Some(parent) = relative_path.parent() else {
        return Err(DeltaApplyError::InvalidPath {
            path: original_path.to_string(),
            reason: "path has no parent directory".to_string(),
        });
    };

    let mut current = repo_root.to_path_buf();
    for component in parent.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => {
                current.push(name);
                match std::fs::symlink_metadata(&current) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        return Err(DeltaApplyError::InvalidPath {
                            path: original_path.to_string(),
                            reason: "parent path contains a symlink".to_string(),
                        });
                    }
                    Ok(metadata) if metadata.is_dir() => {}
                    Ok(_) => {
                        return Err(DeltaApplyError::InvalidPath {
                            path: original_path.to_string(),
                            reason: "parent path contains a non-directory entry".to_string(),
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        std::fs::create_dir(&current)?;
                    }
                    Err(error) => return Err(DeltaApplyError::Io(error)),
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DeltaApplyError::InvalidPath {
                    path: original_path.to_string(),
                    reason: "parent path contains invalid components".to_string(),
                });
            }
        }
    }

    Ok(())
}

fn validate_relative_delta_path(path: &str) -> Result<(), DeltaApplyError> {
    if path.is_empty() {
        return Err(DeltaApplyError::InvalidPath {
            path: path.to_string(),
            reason: "path is empty".to_string(),
        });
    }

    let parsed = Path::new(path);
    if parsed.is_absolute() {
        return Err(DeltaApplyError::InvalidPath {
            path: path.to_string(),
            reason: "absolute paths are not allowed".to_string(),
        });
    }

    for component in parsed.components() {
        match component {
            // The repository's own metadata is never delta content: a written
            // `.git/config` or `.git/hooks/*` would redirect or run the next git
            // command. Case-insensitive, as git's own `verify_path` is on
            // case-insensitive filesystems.
            Component::Normal(name) if name.eq_ignore_ascii_case(".git") => {
                return Err(DeltaApplyError::InvalidPath {
                    path: path.to_string(),
                    reason: "paths inside the repository's .git directory are not allowed"
                        .to_string(),
                });
            }
            Component::Normal(_) => {}
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(DeltaApplyError::InvalidPath {
                    path: path.to_string(),
                    reason: "parent directory components are not allowed".to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(DeltaApplyError::InvalidPath {
                    path: path.to_string(),
                    reason: "rooted paths are not allowed".to_string(),
                });
            }
        }
    }

    Ok(())
}

// =========================================================================
// Tests
// =========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::{DeltaConfig, compute_workspace_delta};
    use ah_process_output::ReliableOutput;

    use std::path::Path;
    use std::process::Stdio;

    use ah_repo::test_helpers::{create_git_repo, git_available};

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

    /// Helper: stage a file change without committing.
    ///
    /// Writes the file content and adds it to the index.
    fn stage_change(repo_path: &Path, filename: &str, content: &str) {
        std::fs::write(repo_path.join(filename), content).expect("failed to write file");
        git_cmd(repo_path, &["add", filename]);
    }

    /// Helper: create an unstaged modification to a tracked file.
    ///
    /// The file must already be tracked (committed or staged previously).
    /// Writes new content but does NOT stage it.
    fn make_unstaged_change(repo_path: &Path, filename: &str, content: &str) {
        std::fs::write(repo_path.join(filename), content).expect("failed to write file");
    }

    /// Helper: create an untracked file (not added to VCS).
    fn create_untracked_file(repo_path: &Path, filename: &str, content: &str) {
        std::fs::write(repo_path.join(filename), content).expect("failed to write file");
    }

    /// Helper: clone a git repository into a new temporary directory.
    ///
    /// Uses `git clone --no-hardlinks` to create a fully independent copy.
    /// Returns the path to the clone and the TempDir guard.
    fn clone_repo(source_path: &Path) -> (tempfile::TempDir, std::path::PathBuf) {
        let temp = tempfile::TempDir::new().expect("failed to create temp dir");
        let clone_path = temp.path().join("clone");

        let output = std::process::Command::new("git")
            .args([
                "clone",
                "--no-hardlinks",
                &source_path.to_string_lossy(),
                &clone_path.to_string_lossy(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("failed to clone repo");

        assert!(
            output.status.success(),
            "git clone failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        // Configure the clone for commits (needed for some operations).
        git_cmd(&clone_path, &["config", "user.email", "test@example.com"]);
        git_cmd(&clone_path, &["config", "user.name", "Test User"]);
        git_cmd(&clone_path, &["config", "commit.gpgsign", "false"]);

        (temp, clone_path)
    }

    /// Helper: read the content of a file in the working copy.
    fn read_file(repo_path: &Path, filename: &str) -> String {
        std::fs::read_to_string(repo_path.join(filename)).expect("failed to read file")
    }

    /// Helper: get the staged content of a file (from the index).
    ///
    /// Uses `git show :filename` to read the version in the index.
    fn read_staged_file(repo_path: &Path, filename: &str) -> String {
        let output = std::process::Command::new("git")
            .args(["show", &format!(":{}", filename)])
            .current_dir(repo_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("failed to execute git show");

        assert!(
            output.status.success(),
            "git show :{} failed: {}",
            filename,
            String::from_utf8_lossy(&output.stderr)
        );

        String::from_utf8_lossy(&output.stdout).to_string()
    }

    fn write_test_log(test_name: &str, details: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from("target/test-logs/ah-workspace-delta");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let path = dir.join(format!("{}-{}-{nanos}.log", test_name, std::process::id()));
        std::fs::write(&path, details).expect("write test log");
        path
    }

    // =====================================================================
    // Verification Test 1: test_delta_application_clean
    // =====================================================================

    /// Delta applies cleanly to ancestor starting point.
    ///
    /// Creates a repo with a committed change from the ancestor. Computes
    /// the delta, clones the repo, checks out the ancestor in the clone,
    /// and applies the delta. The clone's working tree should match the
    /// source's HEAD state.
    #[tokio::test]
    async fn test_delta_application_clean() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        // Create source repo with an ancestor commit and a new commit.
        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);
        let _commit_b = make_commit(
            src_path,
            "feature.txt",
            "feature content here",
            "Add feature",
        )
        .await;

        // Record expected file state at HEAD.
        let expected_feature = read_file(src_path, "feature.txt");

        // Compute delta from ancestor to current state.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        assert!(
            delta.committed_patch.is_some(),
            "committed patch should be present"
        );

        // Clone the repo and checkout the ancestor commit.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        // Apply the delta to the clone.
        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let result = apply_delta(&target_vcs, &delta).expect("delta application failed");

        // Verify success.
        assert!(result.success, "delta application should succeed");
        assert!(
            !result.layers.is_empty(),
            "at least one layer should have been applied"
        );
        assert!(result.layers[0].success, "committed layer should succeed");

        // Verify the working tree matches the source.
        let actual_feature = read_file(&clone_path, "feature.txt");
        assert_eq!(
            actual_feature, expected_feature,
            "feature.txt in clone should match source after delta application"
        );
    }

    // =====================================================================
    // Verification Test 2: test_delta_application_multi_commit
    // =====================================================================

    /// Delta spanning multiple commits applies correctly.
    ///
    /// Creates a repo with commits A -> B -> C -> D (HEAD). Ancestor is A.
    /// Computes delta, clones at ancestor, applies delta. All files from
    /// B, C, D should be present in the clone.
    #[tokio::test]
    async fn test_delta_application_multi_commit() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        // A is the initial commit.
        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);

        // Create commits B, C, D.
        let _commit_b = make_commit(src_path, "b.txt", "content of b", "Commit B").await;
        let _commit_c = make_commit(src_path, "c.txt", "content of c", "Commit C").await;
        let _commit_d = make_commit(src_path, "d.txt", "content of d", "Commit D").await;

        // Record expected file states.
        let expected_b = read_file(src_path, "b.txt");
        let expected_c = read_file(src_path, "c.txt");
        let expected_d = read_file(src_path, "d.txt");

        // Compute delta from ancestor.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        // Clone and checkout ancestor.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        // Apply delta.
        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let result = apply_delta(&target_vcs, &delta).expect("delta application failed");

        assert!(result.success, "delta application should succeed");

        // Verify all three files from commits B, C, D are present.
        let actual_b = read_file(&clone_path, "b.txt");
        let actual_c = read_file(&clone_path, "c.txt");
        let actual_d = read_file(&clone_path, "d.txt");

        assert_eq!(actual_b, expected_b, "b.txt should match after delta");
        assert_eq!(actual_c, expected_c, "c.txt should match after delta");
        assert_eq!(actual_d, expected_d, "d.txt should match after delta");
    }

    // =====================================================================
    // Verification Test 3: test_delta_application_staged_changes
    // =====================================================================

    /// Staged changes layer applies after committed changes.
    ///
    /// Creates a repo with a committed file, then stages a modification.
    /// Computes the delta, clones at ancestor, applies delta. After
    /// application, the staged content should be in the index and the
    /// working tree.
    #[tokio::test]
    async fn test_delta_application_staged_changes() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        // Create a file and commit it.
        let _commit_a = make_commit(src_path, "app.txt", "original app code", "Add app").await;
        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);

        // Stage a modification.
        stage_change(src_path, "app.txt", "staged app code");

        // Compute delta from ancestor (ancestor == HEAD since no new commits).
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        assert!(
            delta.staged_patch.is_some(),
            "staged_patch should be present"
        );
        assert!(
            delta.committed_patch.is_none(),
            "committed_patch should be None (ancestor == HEAD)"
        );

        // Clone and checkout ancestor.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        // Apply delta.
        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let result = apply_delta(&target_vcs, &delta).expect("delta application failed");

        assert!(result.success, "delta application should succeed");

        // The working tree should have the staged content.
        let actual_working = read_file(&clone_path, "app.txt");
        assert_eq!(
            actual_working, "staged app code",
            "working tree should have staged content"
        );

        // The index should also have the staged content.
        let actual_staged = read_staged_file(&clone_path, "app.txt");
        assert_eq!(
            actual_staged, "staged app code",
            "index should have staged content"
        );

        // `git diff --cached` should show changes from HEAD to staged state.
        let staged_diff = git_cmd(&clone_path, &["diff", "--cached"]);
        assert!(
            staged_diff.contains("staged app code"),
            "staged diff should reflect the staged change"
        );
    }

    // =====================================================================
    // Verification Test 4: test_delta_application_unstaged_changes
    // =====================================================================

    /// Unstaged changes layer applies after staged changes.
    ///
    /// Creates a repo with a committed file, stages a modification, then
    /// makes a further unstaged change. Computes delta, clones at ancestor,
    /// applies delta. After application:
    /// - The working tree has the unstaged content
    /// - The index has the staged content (not the unstaged content)
    #[tokio::test]
    async fn test_delta_application_unstaged_changes() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        // Create a file and commit it.
        let _commit_a = make_commit(src_path, "data.txt", "original data", "Add data").await;
        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);

        // Stage a modification.
        stage_change(src_path, "data.txt", "staged data");

        // Make a further unstaged change on top.
        make_unstaged_change(src_path, "data.txt", "unstaged data on top");

        // Compute delta.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        assert!(
            delta.staged_patch.is_some(),
            "staged_patch should be present"
        );
        assert!(
            delta.unstaged_patch.is_some(),
            "unstaged_patch should be present"
        );

        // Clone and checkout ancestor.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        // Apply delta.
        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let result = apply_delta(&target_vcs, &delta).expect("delta application failed");

        assert!(result.success, "delta application should succeed");

        // Working tree should have the UNSTAGED content (staged + unstaged applied).
        let actual_working = read_file(&clone_path, "data.txt");
        assert_eq!(
            actual_working, "unstaged data on top",
            "working tree should have the unstaged (final) content"
        );

        // Index should have the STAGED content only (not the unstaged change).
        let actual_staged = read_staged_file(&clone_path, "data.txt");
        assert_eq!(
            actual_staged, "staged data",
            "index should have the staged content (not the unstaged change)"
        );
    }

    #[tokio::test]
    async fn test_delta_application_accepts_unstaged_patch_without_final_newline() {
        let log_path = write_test_log(
            "delta-unstaged-patch-without-final-newline",
            "verifies workspace-delta apply tolerates serialized git patches without a final newline\n",
        );
        assert!(
            git_available(),
            "git command is required for this regression test; log={}",
            log_path.display()
        );

        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let _commit = make_commit(src_path, "config.toml", "enabled = false\n", "Add config").await;
        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);
        make_unstaged_change(src_path, "config.toml", "enabled = true\n");

        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let mut delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");
        let patch = delta.unstaged_patch.as_mut().expect("unstaged patch should be present");
        while patch.ends_with('\n') {
            patch.pop();
        }
        assert!(
            !patch.ends_with('\n'),
            "test fixture must remove the final patch newline; log={}",
            log_path.display()
        );

        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let result = apply_delta(&target_vcs, &delta).unwrap_or_else(|error| {
            panic!(
                "delta application should tolerate missing final patch newline: {error}; log={}",
                log_path.display()
            )
        });

        assert!(
            result.success,
            "delta application should succeed; log={}",
            log_path.display()
        );
        assert_eq!(
            read_file(&clone_path, "config.toml"),
            "enabled = true\n",
            "working tree should match source unstaged content; log={}",
            log_path.display()
        );
    }

    // =====================================================================
    // Verification Test 5: test_delta_application_untracked_files
    // =====================================================================

    /// Untracked files are copied when included.
    ///
    /// Creates a repo with an untracked file, computes delta with
    /// include_untracked=true, clones at ancestor, applies delta.
    /// The untracked file should appear in the clone.
    #[tokio::test]
    async fn test_delta_application_untracked_files() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);

        // Create an untracked file.
        create_untracked_file(src_path, "notes.txt", "my untracked notes");

        // Create an untracked file in a subdirectory to test parent dir creation.
        let subdir = src_path.join("subdir");
        std::fs::create_dir_all(&subdir).expect("failed to create subdir");
        create_untracked_file(src_path, "subdir/nested.txt", "nested content");

        // Compute delta with untracked files included.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig {
            include_untracked: true,
            max_file_size: None,
        };
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        assert!(
            !delta.untracked_files.is_empty(),
            "untracked files should be present in the delta"
        );

        // Clone and checkout ancestor.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        // Apply delta.
        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let result = apply_delta(&target_vcs, &delta).expect("delta application failed");

        assert!(result.success, "delta application should succeed");
        assert!(
            result.untracked_files_written >= 2,
            "at least 2 untracked files should have been written"
        );

        // Verify untracked files are present.
        let actual_notes = read_file(&clone_path, "notes.txt");
        assert_eq!(actual_notes, "my untracked notes", "notes.txt should match");

        let actual_nested = read_file(&clone_path, "subdir/nested.txt");
        assert_eq!(
            actual_nested, "nested content",
            "subdir/nested.txt should match"
        );

        // Verify the files are actually untracked (not staged).
        let status = git_cmd(&clone_path, &["status", "--porcelain"]);
        assert!(
            status.contains("?? notes.txt"),
            "notes.txt should be untracked in clone"
        );
    }

    #[tokio::test]
    async fn test_delta_application_rejects_paths_that_escape_repo() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);
        let outside_path = repo_path
            .parent()
            .expect("test repo should have a parent")
            .join("delta-escape.txt");

        let delta = WorkspaceDelta {
            ancestor_commit: ancestor_commit.clone(),
            head_commit: ancestor_commit,
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: vec![UntrackedFile {
                path: "../delta-escape.txt".to_string(),
                content: b"outside repo".to_vec(),
                is_executable: false,
            }],
            binary_files: Vec::new(),
        };

        let target_vcs = VcsRepo::new(repo_path).expect("failed to open target VcsRepo");
        let err = apply_delta(&target_vcs, &delta)
            .expect_err("delta application should reject path traversal");

        match err {
            DeltaApplyError::InvalidPath { path, reason } => {
                assert_eq!(path, "../delta-escape.txt");
                assert!(
                    reason.contains("parent directory"),
                    "unexpected invalid path reason: {reason}"
                );
            }
            other => panic!("expected invalid path error, got {other:?}"),
        }

        assert!(
            !outside_path.exists(),
            "malicious delta must not create files outside the repository"
        );
    }

    #[tokio::test]
    async fn test_delta_application_rejects_symlink_escape_targets() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);
        let outside_dir = tempfile::TempDir::new().expect("outside temp dir");
        let outside_file = outside_dir.path().join("owned.txt");

        #[cfg(unix)]
        std::os::unix::fs::symlink(outside_dir.path(), repo_path.join("escape-link"))
            .expect("create symlink escape");

        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(outside_dir.path(), repo_path.join("escape-link"))
            .expect("create symlink escape");

        let delta = WorkspaceDelta {
            ancestor_commit: ancestor_commit.clone(),
            head_commit: ancestor_commit,
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: Vec::new(),
            binary_files: vec![BinaryFileEntry {
                path: "escape-link/owned.txt".to_string(),
                content: b"outside repo".to_vec(),
                layer: DeltaLayer::Unstaged,
            }],
        };

        let target_vcs = VcsRepo::new(repo_path).expect("failed to open target VcsRepo");
        let err = apply_delta(&target_vcs, &delta)
            .expect_err("delta application should reject symlink escape");

        match err {
            DeltaApplyError::InvalidPath { path, reason } => {
                assert_eq!(path, "escape-link/owned.txt");
                assert!(
                    reason.contains("symlink"),
                    "unexpected invalid path reason: {reason}"
                );
            }
            other => panic!("expected invalid path error, got {other:?}"),
        }

        assert!(
            !outside_file.exists(),
            "malicious delta must not write through symlinked directories"
        );
    }

    #[tokio::test]
    async fn test_delta_application_rejects_symlinked_parent_without_creating_outside_dirs() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }
        let log_path = write_test_log(
            "delta-application-symlinked-parent-no-outside-dir",
            "verifies malicious deltas cannot create directories through symlinked parents\n",
        );

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);
        let outside_dir = tempfile::TempDir::new().expect("outside temp dir");
        let outside_created_dir = outside_dir.path().join("created-outside");

        #[cfg(unix)]
        std::os::unix::fs::symlink(outside_dir.path(), repo_path.join("escape-link"))
            .expect("create symlink escape");

        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(outside_dir.path(), repo_path.join("escape-link"))
            .expect("create symlink escape");

        let delta = WorkspaceDelta {
            ancestor_commit: ancestor_commit.clone(),
            head_commit: ancestor_commit,
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: vec![UntrackedFile {
                path: "escape-link/created-outside/owned.txt".to_string(),
                content: b"outside repo".to_vec(),
                is_executable: false,
            }],
            binary_files: Vec::new(),
        };

        let target_vcs = VcsRepo::new(repo_path).expect("failed to open target VcsRepo");
        let err = apply_delta(&target_vcs, &delta)
            .expect_err("delta application should reject symlinked parent escape");

        match err {
            DeltaApplyError::InvalidPath { path, reason } => {
                assert_eq!(path, "escape-link/created-outside/owned.txt");
                assert!(
                    reason.contains("symlink") || reason.contains("escapes repository root"),
                    "unexpected invalid path reason: {reason}; log={}",
                    log_path.display()
                );
            }
            other => panic!(
                "expected invalid path error, got {other:?}; log={}",
                log_path.display()
            ),
        }

        assert!(
            !outside_created_dir.exists(),
            "malicious delta must not create directories through symlinked parents; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    async fn test_delta_application_stages_leading_dash_path_as_file() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }
        let log_path = write_test_log(
            "delta-application-leading-dash-path",
            "verifies malicious delta paths are not interpreted as git add options\n",
        );

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);
        std::fs::write(repo_path.join("README.md"), "unrelated local edit\n")
            .expect("write unrelated tracked edit");

        let delta = WorkspaceDelta {
            ancestor_commit: ancestor_commit.clone(),
            head_commit: ancestor_commit,
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: Vec::new(),
            binary_files: vec![BinaryFileEntry {
                path: "--all".to_string(),
                content: b"literal leading-dash file\n".to_vec(),
                layer: DeltaLayer::Staged,
            }],
        };

        let target_vcs = VcsRepo::new(repo_path).expect("failed to open target VcsRepo");
        let result = apply_delta(&target_vcs, &delta).unwrap_or_else(|err| {
            panic!(
                "delta application should succeed: {err}; log={}",
                log_path.display()
            )
        });
        assert!(
            result.success,
            "delta application should succeed; log={}",
            log_path.display()
        );

        let staged_dash_file = read_staged_file(repo_path, "--all");
        assert_eq!(
            staged_dash_file,
            "literal leading-dash file\n",
            "the leading-dash path should be staged as a literal file; log={}",
            log_path.display()
        );

        let staged_readme = git_cmd(
            repo_path,
            &["diff", "--cached", "--name-only", "--", "README.md"],
        );
        assert!(
            staged_readme.is_empty(),
            "unrelated tracked file must not be staged after applying malicious delta path; staged={staged_readme:?}; log={}",
            log_path.display()
        );
        let unstaged_readme = git_cmd(repo_path, &["diff", "--name-only", "--", "README.md"]);
        assert_eq!(
            unstaged_readme,
            "README.md",
            "unrelated tracked file should remain only in the working tree; log={}",
            log_path.display()
        );
    }

    // =====================================================================
    // Verification Test 6: test_delta_application_conflict
    // =====================================================================

    /// Conflict is reported with useful message indicating which layer failed.
    ///
    /// Creates a delta that cannot apply cleanly to the target (the target
    /// has been modified in a way that conflicts with the patch). Verifies
    /// that the error includes the layer name and a meaningful message.
    #[tokio::test]
    async fn test_delta_application_conflict() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let src_path = &test_repo.path;

        // Create a file and commit it — this is the ancestor.
        let _commit_a = make_commit(
            src_path,
            "conflict.txt",
            "line 1\nline 2\nline 3\n",
            "Add conflict file",
        )
        .await;
        let ancestor_commit = git_cmd(src_path, &["rev-parse", "HEAD"]);

        // Modify the file and commit — this creates a committed patch.
        let _commit_b = make_commit(
            src_path,
            "conflict.txt",
            "line 1\nmodified line 2\nline 3\n",
            "Modify conflict file",
        )
        .await;

        // Compute the delta.
        let src_vcs = VcsRepo::new(src_path).expect("failed to open source VcsRepo");
        let config = DeltaConfig::default();
        let delta = compute_workspace_delta(&src_vcs, &ancestor_commit, &config)
            .expect("delta computation failed");

        assert!(
            delta.committed_patch.is_some(),
            "committed patch should be present"
        );

        // Clone and checkout ancestor, then make a CONFLICTING change
        // to the same file before applying the delta.
        let (_clone_guard, clone_path) = clone_repo(src_path);
        git_cmd(&clone_path, &["checkout", &ancestor_commit]);

        // Make a conflicting modification to the same line.
        std::fs::write(
            clone_path.join("conflict.txt"),
            "line 1\nCONFLICTING line 2\nline 3\n",
        )
        .expect("failed to write conflicting file");

        // Apply delta — should fail with a conflict in the committed layer.
        let target_vcs = VcsRepo::new(&clone_path).expect("failed to open target VcsRepo");
        let err = apply_delta(&target_vcs, &delta)
            .expect_err("delta application should fail due to conflict");

        // Verify the error is a PatchConflict with the right layer.
        match &err {
            DeltaApplyError::PatchConflict { layer, details } => {
                assert_eq!(
                    *layer,
                    DeltaLayer::Committed,
                    "conflict should be reported in the committed layer"
                );
                assert!(!details.is_empty(), "conflict details should not be empty");
            }
            other => {
                panic!("expected DeltaApplyError::PatchConflict, got: {:?}", other);
            }
        }

        // Verify the error message includes useful information.
        let error_msg = format!("{}", err);
        assert!(
            error_msg.contains("committed"),
            "error message should indicate the committed layer: {}",
            error_msg
        );
    }
}
