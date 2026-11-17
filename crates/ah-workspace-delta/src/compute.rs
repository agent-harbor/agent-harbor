// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Working copy delta computation.
//!
//! This module computes a layered delta from an ancestor commit to the current
//! working copy state. The delta has up to four layers:
//!
//! 1. **Committed changes** — a unified diff from the ancestor commit to HEAD
//! 2. **Staged changes** — a unified diff of the index (staging area) vs HEAD
//! 3. **Unstaged changes** — a unified diff of the working tree vs the index
//! 4. **Untracked files** — non-ignored files not yet tracked by VCS
//!    (controlled by the `include_untracked` config option)
//!
//! Binary files that cannot be represented as unified diffs are captured
//! separately as raw byte blobs with their delta layer metadata.
//!
//! # Architecture
//!
//! All VCS operations go through the `ah-repo` crate's `VcsRepo` abstraction.
//! This module never calls git (or any other VCS) commands directly.
//!
//! # Usage
//!
//! ```ignore
//! use ah_workspace_delta::compute::{DeltaConfig, compute_workspace_delta};
//! use ah_repo::VcsRepo;
//!
//! let repo = VcsRepo::new(".")?;
//! let config = DeltaConfig::default();
//! let delta = compute_workspace_delta(&repo, "abc1234", &config)?;
//! println!("Delta has {} binary files", delta.binary_files.len());
//! ```

use ah_repo::VcsRepo;
use serde::{Deserialize, Serialize};
use tracing::{debug, trace, warn};

/// Configuration for delta computation.
///
/// Controls which layers are included in the computed delta and provides
/// size limits to prevent excessively large delta payloads.
///
/// # Defaults
///
/// - `include_untracked`: `false` — untracked files are excluded
/// - `max_file_size`: `None` — no size limit
#[derive(Debug, Clone, Default)]
pub struct DeltaConfig {
    /// Include untracked (non-ignored) files in the delta.
    ///
    /// When `true`, files that are not tracked by VCS and not matched by
    /// `.gitignore` will be bundled into the delta as raw content. When
    /// `false` (the default), untracked files are excluded.
    pub include_untracked: bool,

    /// Maximum size in bytes for individual file content in the delta.
    ///
    /// Files larger than this limit are omitted from the delta with a
    /// warning. This prevents delta payloads from becoming too large
    /// when the working copy contains large generated files.
    ///
    /// `None` means no limit is applied.
    pub max_file_size: Option<u64>,
}

/// A layered delta representing all changes from an ancestor commit to
/// the current working copy state.
///
/// Each field represents one layer of the delta. The layers are ordered
/// from oldest to newest:
///
/// 1. `committed_patch` — changes already committed between the ancestor
///    and HEAD
/// 2. `staged_patch` — changes staged in the index but not yet committed
/// 3. `unstaged_patch` — modifications to tracked files that have not been
///    staged
/// 4. `untracked_files` — new files not yet tracked by VCS
///
/// To reconstruct the full working copy state from the ancestor commit,
/// apply the layers in order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceDelta {
    /// The ancestor commit this delta is relative to.
    pub ancestor_commit: String,

    /// The HEAD commit at time of computation.
    pub head_commit: String,

    /// Committed changes: unified diff from ancestor to HEAD.
    ///
    /// `None` if the ancestor and HEAD are the same commit (no committed
    /// changes to include).
    pub committed_patch: Option<String>,

    /// Staged changes: unified diff of the index vs HEAD.
    ///
    /// `None` if no changes are staged.
    pub staged_patch: Option<String>,

    /// Unstaged changes: unified diff of working tree vs index.
    ///
    /// `None` if no tracked files have unstaged modifications.
    pub unstaged_patch: Option<String>,

    /// Untracked files bundled as content (path -> bytes).
    ///
    /// Empty when `include_untracked` is `false` or when there are no
    /// untracked files.
    pub untracked_files: Vec<UntrackedFile>,

    /// Binary files that changed between ancestor and working copy.
    ///
    /// These files cannot be represented as unified diffs, so their full
    /// content is captured as raw bytes along with metadata about which
    /// delta layer the change belongs to.
    pub binary_files: Vec<BinaryFileEntry>,
}

/// An untracked file's path and content.
///
/// Captures a file that is not tracked by VCS (and not ignored) so it
/// can be included in the delta for transfer to a new environment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UntrackedFile {
    /// Path relative to the repository root.
    pub path: String,

    /// Raw file content (may be text or binary).
    pub content: Vec<u8>,

    /// Whether the file has the executable permission bit set.
    pub is_executable: bool,
}

/// A binary file that changed between ancestor and working copy.
///
/// Binary files cannot be represented as unified diffs, so we capture
/// their full content along with which delta layer the change belongs
/// to. This allows the receiver to apply binary changes correctly when
/// reconstructing the working copy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BinaryFileEntry {
    /// Path relative to the repository root.
    pub path: String,

    /// Raw file content at the current state.
    pub content: Vec<u8>,

    /// Which delta layer this binary change belongs to.
    pub layer: DeltaLayer,
}

/// Identifies which layer of the delta a change belongs to.
///
/// Used to tag binary file entries so the receiver knows at which
/// stage the binary change occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeltaLayer {
    /// The change was committed between the ancestor and HEAD.
    Committed,
    /// The change is staged in the index but not yet committed.
    Staged,
    /// The change is in the working tree but not staged.
    Unstaged,
}

impl std::fmt::Display for DeltaLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeltaLayer::Committed => write!(f, "committed"),
            DeltaLayer::Staged => write!(f, "staged"),
            DeltaLayer::Unstaged => write!(f, "unstaged"),
        }
    }
}

/// Errors that can occur during workspace delta computation.
#[derive(Debug, thiserror::Error)]
pub enum DeltaComputeError {
    /// A VCS operation failed.
    #[error("VCS error during delta computation: {0}")]
    Vcs(#[from] ah_repo::VcsError),

    /// An I/O error occurred while reading working copy files.
    #[error("I/O error during delta computation: {0}")]
    Io(#[from] std::io::Error),
}

/// Compute the full workspace delta from an ancestor commit to the current
/// working copy state.
///
/// This function produces a [`WorkspaceDelta`] by querying the VCS for:
/// 1. The diff between `ancestor_commit` and HEAD (committed changes)
/// 2. The diff of staged changes (index vs HEAD)
/// 3. The diff of unstaged changes (working tree vs index)
/// 4. Optionally, untracked non-ignored files
///
/// Binary files that appear in any diff are detected and bundled as raw
/// byte blobs in `binary_files`, since unified diffs cannot represent
/// binary content.
///
/// # Arguments
///
/// * `repo` - The VCS repository to compute the delta for
/// * `ancestor_commit` - The base commit hash to diff against
/// * `config` - Configuration controlling which layers to include
///
/// # Returns
///
/// A `WorkspaceDelta` containing all layers of changes, or an error
/// if a VCS operation fails.
///
/// # Example
///
/// ```ignore
/// use ah_workspace_delta::compute::{DeltaConfig, compute_workspace_delta};
/// use ah_repo::VcsRepo;
///
/// let repo = VcsRepo::new(".")?;
/// let config = DeltaConfig {
///     include_untracked: true,
///     max_file_size: Some(10 * 1024 * 1024), // 10MB limit
/// };
/// let delta = compute_workspace_delta(&repo, "abc1234", &config)?;
/// ```
pub fn compute_workspace_delta(
    repo: &VcsRepo,
    ancestor_commit: &str,
    config: &DeltaConfig,
) -> Result<WorkspaceDelta, DeltaComputeError> {
    debug!(
        ancestor_commit = ancestor_commit,
        include_untracked = config.include_untracked,
        "computing workspace delta"
    );

    // Resolve HEAD to its full hash for the delta metadata.
    let head_commit = repo.tip_commit("HEAD")?;
    trace!(head_commit = head_commit.as_str(), "resolved HEAD commit");

    // Layer 1: Committed changes (ancestor..HEAD)
    let committed_patch = compute_committed_patch(repo, ancestor_commit, &head_commit)?;

    // Layer 2: Staged changes (index vs HEAD)
    let staged_patch = compute_staged_patch(repo)?;

    // Layer 3: Unstaged changes (working tree vs index)
    let unstaged_patch = compute_unstaged_patch(repo)?;

    // Layer 4: Untracked files (optional, controlled by config)
    let untracked_files = if config.include_untracked {
        collect_untracked_files(repo, config)?
    } else {
        trace!("untracked files excluded by config");
        Vec::new()
    };

    // Detect binary files across all layers. Binary files appear in diffs
    // as "Binary files ... differ" lines, so we parse the patches to find
    // them and bundle their content separately.
    let binary_files =
        collect_binary_files(repo, &committed_patch, &staged_patch, &unstaged_patch)?;

    debug!(
        has_committed = committed_patch.is_some(),
        has_staged = staged_patch.is_some(),
        has_unstaged = unstaged_patch.is_some(),
        untracked_count = untracked_files.len(),
        binary_count = binary_files.len(),
        "workspace delta computation complete"
    );

    Ok(WorkspaceDelta {
        ancestor_commit: ancestor_commit.to_string(),
        head_commit,
        committed_patch,
        staged_patch,
        unstaged_patch,
        untracked_files,
        binary_files,
    })
}

/// Compute the committed changes layer (ancestor..HEAD).
///
/// Returns `None` if the ancestor and HEAD are the same commit, or if the
/// diff is empty.
fn compute_committed_patch(
    repo: &VcsRepo,
    ancestor_commit: &str,
    head_commit: &str,
) -> Result<Option<String>, DeltaComputeError> {
    if ancestor_commit == head_commit {
        trace!("ancestor == HEAD, no committed changes");
        return Ok(None);
    }

    let diff = repo.diff_commits(ancestor_commit, head_commit)?;
    let patch = normalize_patch(&diff);

    if patch.is_empty() {
        trace!("committed diff is empty");
        Ok(None)
    } else {
        trace!(
            patch_len = patch.len(),
            "computed committed patch (ancestor..HEAD)"
        );
        Ok(Some(patch))
    }
}

/// Compute the staged changes layer (index vs HEAD).
///
/// Returns `None` if there are no staged changes.
fn compute_staged_patch(repo: &VcsRepo) -> Result<Option<String>, DeltaComputeError> {
    let diff = repo.diff_staged()?;
    let patch = normalize_patch(&diff);

    if patch.is_empty() {
        trace!("no staged changes");
        Ok(None)
    } else {
        trace!(patch_len = patch.len(), "computed staged patch");
        Ok(Some(patch))
    }
}

/// Compute the unstaged changes layer (working tree vs index).
///
/// Returns `None` if there are no unstaged changes to tracked files.
fn compute_unstaged_patch(repo: &VcsRepo) -> Result<Option<String>, DeltaComputeError> {
    let diff = repo.diff_unstaged()?;
    let patch = normalize_patch(&diff);

    if patch.is_empty() {
        trace!("no unstaged changes");
        Ok(None)
    } else {
        trace!(patch_len = patch.len(), "computed unstaged patch");
        Ok(Some(patch))
    }
}

/// Collect untracked, non-ignored files from the working copy.
///
/// Reads each untracked file's content and executable permission bit.
/// Files exceeding `config.max_file_size` are skipped with a warning.
fn collect_untracked_files(
    repo: &VcsRepo,
    config: &DeltaConfig,
) -> Result<Vec<UntrackedFile>, DeltaComputeError> {
    let paths = repo.list_untracked_files()?;
    let mut files = Vec::new();

    for path in paths {
        let full_path = repo.root().join(&path);
        let metadata = std::fs::symlink_metadata(&full_path)?;
        let file_type = metadata.file_type();

        if file_type.is_symlink() {
            warn!(
                path = path.as_str(),
                "skipping untracked symlink: dirty delta capture does not follow links"
            );
            continue;
        }

        if !file_type.is_file() {
            warn!(path = path.as_str(), "skipping untracked non-file entry");
            continue;
        }

        // Check file size against the configured limit.
        if let Some(max_size) = config.max_file_size {
            if metadata.len() > max_size {
                warn!(
                    path = path.as_str(),
                    size = metadata.len(),
                    max_size = max_size,
                    "skipping untracked file: exceeds max_file_size"
                );
                continue;
            }
        }

        let content = std::fs::read(&full_path)?;
        let is_executable = is_file_executable(&full_path);

        trace!(
            path = path.as_str(),
            size = content.len(),
            is_executable = is_executable,
            "collected untracked file"
        );

        files.push(UntrackedFile {
            path,
            content,
            is_executable,
        });
    }

    Ok(files)
}

/// Detect binary files referenced in patches and collect their content.
///
/// Git diff output indicates binary files with lines matching the pattern
/// `Binary files a/<path> and b/<path> differ`. We parse each patch layer
/// for these markers and capture the current file content as a raw blob.
fn collect_binary_files(
    repo: &VcsRepo,
    committed_patch: &Option<String>,
    staged_patch: &Option<String>,
    unstaged_patch: &Option<String>,
) -> Result<Vec<BinaryFileEntry>, DeltaComputeError> {
    let mut entries = Vec::new();

    if let Some(ref patch) = committed_patch {
        collect_binary_from_patch(repo, patch, DeltaLayer::Committed, &mut entries)?;
    }
    if let Some(ref patch) = staged_patch {
        collect_binary_from_patch(repo, patch, DeltaLayer::Staged, &mut entries)?;
    }
    if let Some(ref patch) = unstaged_patch {
        collect_binary_from_patch(repo, patch, DeltaLayer::Unstaged, &mut entries)?;
    }

    Ok(entries)
}

/// Parse a single patch for binary file markers and collect their content.
///
/// Binary files in `git diff` output appear as:
///   `Binary files a/<path> and b/<path> differ`
/// or for newly added binary files:
///   `Binary files /dev/null and b/<path> differ`
fn collect_binary_from_patch(
    repo: &VcsRepo,
    patch: &str,
    layer: DeltaLayer,
    entries: &mut Vec<BinaryFileEntry>,
) -> Result<(), DeltaComputeError> {
    for line in patch.lines() {
        // Match git's binary file diff markers.
        // Format: "Binary files a/<path> and b/<path> differ"
        // or:     "Binary files /dev/null and b/<path> differ"
        if let Some(path) = parse_binary_diff_line(line) {
            let full_path = repo.root().join(&path);

            if full_path.exists() {
                let content = std::fs::read(&full_path)?;
                trace!(
                    path = path.as_str(),
                    layer = ?layer,
                    size = content.len(),
                    "collected binary file from patch"
                );
                entries.push(BinaryFileEntry {
                    path,
                    content,
                    layer,
                });
            } else {
                // File was deleted — we don't need to capture content for
                // deletions since the receiver starts from the ancestor and
                // the deletion is already encoded in the patch.
                trace!(
                    path = path.as_str(),
                    layer = ?layer,
                    "binary file was deleted, skipping content capture"
                );
            }
        }
    }
    Ok(())
}

/// Parse a git binary diff line to extract the file path.
///
/// Recognizes these formats from `git diff` output:
/// - `Binary files a/<path> and b/<path> differ`
/// - `Binary files /dev/null and b/<path> differ` (new file)
/// - `Binary files a/<path> and /dev/null differ` (deleted file — returns None)
///
/// Returns the file path (without `b/` prefix) for non-deletion cases.
fn parse_binary_diff_line(line: &str) -> Option<String> {
    if !line.starts_with("Binary files ") || !line.ends_with(" differ") {
        return None;
    }

    // Strip the prefix "Binary files " and suffix " differ"
    let middle = &line["Binary files ".len()..line.len() - " differ".len()];

    // Split on " and " to get the two paths.
    let parts: Vec<&str> = middle.splitn(2, " and ").collect();
    if parts.len() != 2 {
        return None;
    }

    let target = parts[1].trim();

    // If the target is /dev/null, the file was deleted — no content to capture.
    if target == "/dev/null" {
        return None;
    }

    // Strip the "b/" prefix that git uses for the target path.
    if let Some(path) = target.strip_prefix("b/") {
        Some(path.to_string())
    } else {
        // Unexpected format, but try to use it anyway.
        Some(target.to_string())
    }
}

/// Normalize a patch string by ensuring a trailing newline.
///
/// `git apply` requires patch content to end with a newline character.
/// Without one, `git apply` reports "error: corrupt patch" and exits
/// with code 128. Do not trim patch whitespace: a trailing blank context
/// line is represented as `" \n"`, and removing that leading space corrupts
/// otherwise valid diffs.
///
/// Returns an empty string if the patch is whitespace-only.
fn normalize_patch(patch: &str) -> String {
    if patch.trim().is_empty() {
        return String::new();
    }
    if patch.ends_with('\n') {
        patch.to_string()
    } else {
        format!("{patch}\n")
    }
}

/// Check if a file has the executable permission bit set (Unix only).
///
/// On non-Unix platforms, always returns `false`.
#[cfg(unix)]
fn is_file_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_file_executable(_path: &std::path::Path) -> bool {
    false
}

// =========================================================================
// Tests
// =========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use ah_process_output::ReliableWaitWithOutput;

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

    /// Helper: read the content of a file in the working copy.
    fn read_working_copy_file(repo_path: &Path, filename: &str) -> String {
        std::fs::read_to_string(repo_path.join(filename)).expect("failed to read file")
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

    #[test]
    fn test_normalize_patch_preserves_trailing_blank_context_line() {
        let log_path = write_test_log(
            "normalize-patch-trailing-blank-context-line",
            "verifies patch normalization does not trim a trailing blank context line\n",
        );
        let patch = "diff --git a/doc.md b/doc.md\n\
index 1111111..2222222 100644\n\
--- a/doc.md\n\
+++ b/doc.md\n\
@@ -1,2 +1,3 @@\n\
 line\n\
+added\n\
 \n";

        let normalized = normalize_patch(patch);
        assert_eq!(
            normalized.as_bytes(),
            patch.as_bytes(),
            "normalization must preserve the leading context-space on the final blank line; log={}",
            log_path.display()
        );
    }

    /// Helper: apply a unified diff patch to a repo directory.
    ///
    /// Uses `git apply` to apply the patch. Returns `true` if the patch
    /// applied cleanly, `false` otherwise.
    fn apply_patch(repo_path: &Path, patch: &str) -> bool {
        if patch.is_empty() {
            return true;
        }

        let mut child = std::process::Command::new("git")
            .args(["apply", "--whitespace=nowarn", "-"])
            .current_dir(repo_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn git apply");

        {
            use std::io::Write;
            let stdin = child.stdin.as_mut().expect("failed to get stdin");
            stdin.write_all(patch.as_bytes()).expect("failed to write patch");
        }

        let output = child.reliable_wait_with_output().expect("failed to wait on git apply");
        output.status.success()
    }

    // =====================================================================
    // Verification Test 1: test_delta_computation_commits_only
    // =====================================================================

    /// Computes delta for committed changes only.
    ///
    /// Creates a repo with commits A -> B -> C (HEAD). The ancestor is A.
    /// The delta should contain a committed_patch covering B+C changes,
    /// with no staged, unstaged, or untracked layers.
    #[tokio::test]
    async fn test_delta_computation_commits_only() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // A is the initial commit from create_git_repo.
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Create commits B and C.
        let _commit_b = make_commit(repo_path, "b.txt", "content of b", "Commit B").await;
        let _commit_c = make_commit(repo_path, "c.txt", "content of c", "Commit C").await;

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default();

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // The committed patch should contain changes from A to HEAD (B+C).
        assert!(
            delta.committed_patch.is_some(),
            "committed_patch should be present for committed changes"
        );
        let committed = delta.committed_patch.as_ref().unwrap();
        assert!(
            committed.contains("b.txt"),
            "committed patch should reference b.txt"
        );
        assert!(
            committed.contains("c.txt"),
            "committed patch should reference c.txt"
        );

        // No staged, unstaged, or untracked changes.
        assert!(
            delta.staged_patch.is_none(),
            "staged_patch should be None when nothing is staged"
        );
        assert!(
            delta.unstaged_patch.is_none(),
            "unstaged_patch should be None when no tracked files are modified"
        );
        assert!(
            delta.untracked_files.is_empty(),
            "untracked_files should be empty with default config"
        );

        // Metadata should be correct.
        assert_eq!(delta.ancestor_commit, ancestor_commit);
    }

    // =====================================================================
    // Verification Test 2: test_delta_computation_staged_changes
    // =====================================================================

    /// Staged changes captured as separate layer.
    ///
    /// Creates a repo with a committed file, then stages a modification.
    /// The delta should have staged_patch but no committed_patch (ancestor == HEAD).
    #[tokio::test]
    async fn test_delta_computation_staged_changes() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // Create a file and commit it, then use HEAD as the ancestor.
        let _commit_a = make_commit(repo_path, "file.txt", "original content", "Add file").await;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Stage a modification to file.txt (but do not commit).
        stage_change(repo_path, "file.txt", "modified content");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default();

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // No committed changes because ancestor == HEAD.
        assert!(
            delta.committed_patch.is_none(),
            "committed_patch should be None when ancestor == HEAD"
        );

        // Staged patch should contain the modification.
        assert!(
            delta.staged_patch.is_some(),
            "staged_patch should be present for staged changes"
        );
        let staged = delta.staged_patch.as_ref().unwrap();
        assert!(
            staged.contains("file.txt"),
            "staged patch should reference file.txt"
        );
        assert!(
            staged.contains("modified content"),
            "staged patch should contain the new content"
        );

        // No unstaged changes.
        assert!(
            delta.unstaged_patch.is_none(),
            "unstaged_patch should be None"
        );
    }

    // =====================================================================
    // Verification Test 3: test_delta_computation_unstaged_changes
    // =====================================================================

    /// Unstaged tracked file changes captured as separate layer.
    ///
    /// Creates a repo with a committed file, then modifies it without staging.
    /// The delta should have unstaged_patch but no staged_patch.
    #[tokio::test]
    async fn test_delta_computation_unstaged_changes() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // Create a file and commit it, then use HEAD as the ancestor.
        let _commit_a = make_commit(
            repo_path,
            "tracked.txt",
            "tracked content",
            "Add tracked file",
        )
        .await;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Modify the tracked file without staging.
        make_unstaged_change(repo_path, "tracked.txt", "unstaged modification");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default();

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // No committed or staged changes.
        assert!(
            delta.committed_patch.is_none(),
            "committed_patch should be None"
        );
        assert!(delta.staged_patch.is_none(), "staged_patch should be None");

        // Unstaged patch should contain the modification.
        assert!(
            delta.unstaged_patch.is_some(),
            "unstaged_patch should be present for unstaged tracked changes"
        );
        let unstaged = delta.unstaged_patch.as_ref().unwrap();
        assert!(
            unstaged.contains("tracked.txt"),
            "unstaged patch should reference tracked.txt"
        );
        assert!(
            unstaged.contains("unstaged modification"),
            "unstaged patch should contain the new content"
        );
    }

    // =====================================================================
    // Verification Test 4: test_delta_computation_staged_and_unstaged
    // =====================================================================

    /// Both staged and unstaged captured correctly when simultaneous.
    ///
    /// Creates a repo with two committed files. Stages a change to one,
    /// makes an unstaged change to the other. Verifies both layers are
    /// populated correctly.
    ///
    /// Note: file names are chosen carefully to avoid substring overlap
    /// (e.g., "only_staged.txt" does not contain "only_modified.txt" and
    /// vice versa) so that `contains()` assertions are reliable.
    #[tokio::test]
    async fn test_delta_computation_staged_and_unstaged() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // Create two files and commit them. Use names that do NOT share
        // substrings to make contains() checks unambiguous.
        let _commit = make_commit(
            repo_path,
            "only_staged.txt",
            "original staged",
            "Add only_staged",
        )
        .await;
        let _commit = make_commit(
            repo_path,
            "only_modified.txt",
            "original modified",
            "Add only_modified",
        )
        .await;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Stage a change to only_staged.txt.
        stage_change(repo_path, "only_staged.txt", "staged modification");

        // Make an unstaged change to only_modified.txt.
        make_unstaged_change(repo_path, "only_modified.txt", "unstaged modification");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default();

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // No committed changes (ancestor == HEAD).
        assert!(
            delta.committed_patch.is_none(),
            "committed_patch should be None when ancestor == HEAD"
        );

        // Staged patch should reference only_staged.txt.
        assert!(
            delta.staged_patch.is_some(),
            "staged_patch should be present"
        );
        let staged = delta.staged_patch.as_ref().unwrap();
        assert!(
            staged.contains("only_staged.txt"),
            "staged patch should reference only_staged.txt"
        );
        assert!(
            !staged.contains("only_modified.txt"),
            "staged patch should NOT reference only_modified.txt"
        );

        // Unstaged patch should reference only_modified.txt.
        assert!(
            delta.unstaged_patch.is_some(),
            "unstaged_patch should be present"
        );
        let unstaged = delta.unstaged_patch.as_ref().unwrap();
        assert!(
            unstaged.contains("only_modified.txt"),
            "unstaged patch should reference only_modified.txt"
        );
        assert!(
            !unstaged.contains("only_staged.txt"),
            "unstaged patch should NOT reference only_staged.txt"
        );
    }

    // =====================================================================
    // Verification Test 5: test_delta_computation_with_untracked_enabled
    // =====================================================================

    /// Untracked non-ignored files included when enabled.
    ///
    /// Creates an untracked file and a .gitignore'd file. With
    /// include_untracked=true, only the non-ignored untracked file
    /// should appear in the delta.
    #[tokio::test]
    async fn test_delta_computation_with_untracked_enabled() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // Set up a .gitignore to exclude *.log files.
        let _commit = make_commit(repo_path, ".gitignore", "*.log\n", "Add gitignore").await;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Create an untracked, non-ignored file.
        create_untracked_file(repo_path, "untracked.txt", "untracked content");

        // Create an untracked but ignored file.
        create_untracked_file(repo_path, "debug.log", "log output");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig {
            include_untracked: true,
            max_file_size: None,
        };

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // The non-ignored untracked file should be included.
        assert!(
            !delta.untracked_files.is_empty(),
            "untracked_files should not be empty when include_untracked=true"
        );

        let untracked_paths: Vec<&str> =
            delta.untracked_files.iter().map(|f| f.path.as_str()).collect();
        assert!(
            untracked_paths.contains(&"untracked.txt"),
            "untracked.txt should be in the delta"
        );

        // The ignored file should NOT be included.
        assert!(
            !untracked_paths.contains(&"debug.log"),
            "debug.log should be excluded by .gitignore"
        );

        // Verify the content of the untracked file.
        let untracked = delta
            .untracked_files
            .iter()
            .find(|f| f.path == "untracked.txt")
            .expect("untracked.txt should be in the delta");
        assert_eq!(
            String::from_utf8_lossy(&untracked.content),
            "untracked content",
            "untracked file content should match"
        );
    }

    /// Dirty delta capture must not dereference untracked symlinks.
    ///
    /// The host workspace may contain untracked symlinks to files outside the
    /// repository. Following those links would copy outside-workspace bytes
    /// into the VM/container starting-point payload.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_delta_computation_untracked_symlink_does_not_escape_workspace() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let log_path = write_test_log(
            "delta-computation-untracked-symlink-no-escape",
            "verifies dirty delta capture does not follow untracked symlinks outside the repo\n",
        );

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        let outside = tempfile::TempDir::new().expect("create outside tempdir");
        let outside_secret = outside.path().join("outside-secret.txt");
        std::fs::write(&outside_secret, b"outside workspace secret").expect("write outside secret");
        std::os::unix::fs::symlink(&outside_secret, repo_path.join("leak-link"))
            .expect("create untracked symlink");
        create_untracked_file(repo_path, "ordinary.txt", "ordinary content");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig {
            include_untracked: true,
            max_file_size: None,
        };

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        let untracked_paths: Vec<&str> =
            delta.untracked_files.iter().map(|f| f.path.as_str()).collect();
        assert!(
            untracked_paths.contains(&"ordinary.txt"),
            "regular untracked files should still be captured; log={}",
            log_path.display()
        );
        assert!(
            !untracked_paths.contains(&"leak-link"),
            "untracked symlink must not be included in dirty delta payload; log={}",
            log_path.display()
        );
        assert!(
            delta.untracked_files.iter().all(|f| f.content != b"outside workspace secret"),
            "dirty delta payload must not contain bytes read through an outside-workspace symlink; log={}",
            log_path.display()
        );
    }

    // =====================================================================
    // Verification Test 6: test_delta_computation_with_untracked_disabled
    // =====================================================================

    /// Untracked files excluded when disabled (default).
    ///
    /// Creates an untracked file. With the default config (include_untracked=false),
    /// the untracked file should NOT appear in the delta.
    #[tokio::test]
    async fn test_delta_computation_with_untracked_disabled() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Create an untracked file.
        create_untracked_file(repo_path, "untracked.txt", "should not be included");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default(); // include_untracked = false

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // Untracked files should be empty with the default config.
        assert!(
            delta.untracked_files.is_empty(),
            "untracked_files should be empty when include_untracked=false (default)"
        );
    }

    // =====================================================================
    // Verification Test 7: test_delta_computation_multi_commit_gap
    // =====================================================================

    /// Delta correctly spans multiple commits.
    ///
    /// Creates a repo with commits A -> B -> C -> D -> E (HEAD).
    /// Ancestor is B. The committed patch should span B..E and include
    /// changes from C, D, and E.
    #[tokio::test]
    async fn test_delta_computation_multi_commit_gap() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // A is the initial commit. Create B, C, D, E.
        let commit_b = make_commit(repo_path, "b.txt", "content b", "Commit B").await;
        let _commit_c = make_commit(repo_path, "c.txt", "content c", "Commit C").await;
        let _commit_d = make_commit(repo_path, "d.txt", "content d", "Commit D").await;
        let _commit_e = make_commit(repo_path, "e.txt", "content e", "Commit E").await;

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default();

        // Compute delta from B (ancestor) to current HEAD (E).
        let delta = compute_workspace_delta(&vcs_repo, &commit_b, &config)
            .expect("delta computation failed");

        // The committed patch should span B..E (3 commits of changes).
        assert!(
            delta.committed_patch.is_some(),
            "committed_patch should be present for multi-commit gap"
        );
        let committed = delta.committed_patch.as_ref().unwrap();

        // Should contain changes from C, D, and E (but not B, since that's
        // the ancestor baseline).
        assert!(
            committed.contains("c.txt"),
            "committed patch should include c.txt (from commit C)"
        );
        assert!(
            committed.contains("d.txt"),
            "committed patch should include d.txt (from commit D)"
        );
        assert!(
            committed.contains("e.txt"),
            "committed patch should include e.txt (from commit E)"
        );
        assert!(
            !committed.contains("b.txt"),
            "committed patch should NOT include b.txt (ancestor baseline)"
        );
    }

    // =====================================================================
    // Verification Test 8: test_delta_round_trip
    // =====================================================================

    /// Applying delta to ancestor produces working copy state.
    ///
    /// Creates a repo with committed changes from an ancestor. Computes the
    /// delta, then checks out the ancestor in a separate worktree and applies
    /// the delta. The result should match the original working copy.
    #[tokio::test]
    async fn test_delta_round_trip() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // A is the initial commit. Create some committed changes.
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);
        let _commit_b = make_commit(repo_path, "feature.txt", "feature code", "Add feature").await;
        let _commit_c = make_commit(
            repo_path,
            "README.md",
            "Updated README with feature docs",
            "Update README",
        )
        .await;

        // Record the expected state of files at HEAD.
        let expected_feature = read_working_copy_file(repo_path, "feature.txt");
        let expected_readme = read_working_copy_file(repo_path, "README.md");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default();

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // Create a fresh clone of the repo at the ancestor commit to apply
        // the delta to. We use a separate temp directory for this.
        let restore_repo = create_git_repo(None).await.unwrap();
        let restore_path = &restore_repo.path;

        // The restore repo has its own initial commit. We need to set it up
        // to match the ancestor state. Copy the README.md (which is "Initial content"
        // from the initial commit) and commit it.
        // Actually, both repos start from create_git_repo which makes an
        // "Initial commit" with README.md containing "Initial content".
        // We just need to apply the committed_patch to get to HEAD state.

        if let Some(ref patch) = delta.committed_patch {
            let applied = apply_patch(restore_path, patch);
            assert!(
                applied,
                "committed_patch should apply cleanly to ancestor state"
            );
        }

        // Verify the restored files match the expected state.
        let restored_feature = read_working_copy_file(restore_path, "feature.txt");
        assert_eq!(
            restored_feature, expected_feature,
            "feature.txt should match after applying delta"
        );

        let restored_readme = read_working_copy_file(restore_path, "README.md");
        assert_eq!(
            restored_readme, expected_readme,
            "README.md should match after applying delta"
        );
    }

    // =====================================================================
    // Verification Test 9: test_delta_round_trip_staged_unstaged
    // =====================================================================

    /// Round-trip preserves staged vs unstaged distinction.
    ///
    /// Creates a repo with both staged and unstaged changes. Computes the
    /// delta, then applies it layer by layer to the ancestor. Verifies that
    /// applying only the staged patch produces the staged state, and applying
    /// both staged and unstaged patches produces the full working copy state.
    #[tokio::test]
    async fn test_delta_round_trip_staged_unstaged() {
        if !git_available() {
            tracing::warn!("skipping test: git command not available");
            return;
        }

        let test_repo = create_git_repo(None).await.unwrap();
        let repo_path = &test_repo.path;

        // Create a file and commit it, then use HEAD as the ancestor.
        let _commit = make_commit(repo_path, "app.txt", "original app code", "Add app").await;
        let ancestor_commit = git_cmd(repo_path, &["rev-parse", "HEAD"]);

        // Stage a change to app.txt.
        stage_change(repo_path, "app.txt", "staged app code");

        // Then make a further unstaged change on top.
        make_unstaged_change(repo_path, "app.txt", "unstaged app code on top of staged");

        let vcs_repo = VcsRepo::new(repo_path).expect("failed to open VcsRepo");
        let config = DeltaConfig::default();

        let delta = compute_workspace_delta(&vcs_repo, &ancestor_commit, &config)
            .expect("delta computation failed");

        // Both staged and unstaged patches should be present.
        assert!(
            delta.staged_patch.is_some(),
            "staged_patch should be present"
        );
        assert!(
            delta.unstaged_patch.is_some(),
            "unstaged_patch should be present"
        );

        // --- Step 1: Apply only staged patch to ancestor ---
        // Start from the ancestor state.
        let staged_restore_repo = create_git_repo(None).await.unwrap();
        let staged_restore_path = &staged_restore_repo.path;

        // Write the ancestor file state.
        std::fs::write(staged_restore_path.join("app.txt"), "original app code")
            .expect("failed to write ancestor file");
        git_cmd(staged_restore_path, &["add", "app.txt"]);
        git_cmd(staged_restore_path, &["commit", "-m", "Set ancestor state"]);

        // Apply staged patch.
        let staged_applied = apply_patch(staged_restore_path, delta.staged_patch.as_ref().unwrap());
        assert!(staged_applied, "staged patch should apply cleanly");

        let after_staged = read_working_copy_file(staged_restore_path, "app.txt");
        assert_eq!(
            after_staged, "staged app code",
            "after applying staged patch, file should have staged content"
        );

        // --- Step 2: Apply unstaged patch on top ---
        let unstaged_applied =
            apply_patch(staged_restore_path, delta.unstaged_patch.as_ref().unwrap());
        assert!(
            unstaged_applied,
            "unstaged patch should apply cleanly on top of staged"
        );

        let after_both = read_working_copy_file(staged_restore_path, "app.txt");
        assert_eq!(
            after_both, "unstaged app code on top of staged",
            "after applying both patches, file should have full working copy content"
        );
    }

    // =====================================================================
    // Additional helper test: parse_binary_diff_line
    // =====================================================================

    #[test]
    fn test_parse_binary_diff_line() {
        // Standard binary file change
        assert_eq!(
            parse_binary_diff_line("Binary files a/image.png and b/image.png differ"),
            Some("image.png".to_string())
        );

        // New binary file
        assert_eq!(
            parse_binary_diff_line("Binary files /dev/null and b/new.bin differ"),
            Some("new.bin".to_string())
        );

        // Deleted binary file — should return None (no content to capture)
        assert_eq!(
            parse_binary_diff_line("Binary files a/old.bin and /dev/null differ"),
            None
        );

        // Not a binary diff line
        assert_eq!(
            parse_binary_diff_line("diff --git a/foo.txt b/foo.txt"),
            None
        );

        // Nested path
        assert_eq!(
            parse_binary_diff_line(
                "Binary files a/src/assets/logo.png and b/src/assets/logo.png differ"
            ),
            Some("src/assets/logo.png".to_string())
        );
    }
}
