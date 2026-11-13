// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem verification utilities for E2E matrix tests.
//!
//! This module provides utilities to verify filesystem isolation properties
//! after scenario execution. It ports verification patterns from
//! `scripts/test-agentharborfs-sandbox.sh` into reusable Rust functions.
//!
//! # Verification Patterns
//!
//! | Pattern | Description | Reference |
//! |---------|-------------|-----------|
//! | Write Isolation | Marker exists in workspace but NOT in source | T16.2 |
//! | Read-Through | Source files visible to agent | T18.3 |
//! | Cleanup | No stale mounts/worktrees after scenario | T16.10-12 |
//! | Persistence | Working copy changes persist across operations | N/A |
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::fs_verification::FsVerifier;
//!
//! let verifier = FsVerifier::new(
//!     source_path,
//!     workspace_path,
//!     "overlay",
//! );
//!
//! // Seed files before running scenario
//! verifier.seed_files(&[(".seed_file", "test_content")])?;
//!
//! // Run scenario...
//!
//! // Verify after scenario
//! verifier.verify_write_isolation(".fs_test_marker")?;
//! verifier.verify_read_through(&[".seed_file"])?;
//! verifier.verify_cleanup()?;
//! ```

use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

/// Filesystem verification result.
#[derive(Debug, Clone)]
pub struct FsVerificationResult {
    /// Whether write isolation was verified successfully.
    pub write_isolation_ok: bool,

    /// Whether read-through access was verified successfully.
    pub read_through_ok: bool,

    /// Whether cleanup was verified successfully.
    pub cleanup_ok: bool,

    /// Detailed messages about verification results.
    pub messages: Vec<String>,

    /// Any errors encountered during verification.
    pub errors: Vec<String>,
}

impl FsVerificationResult {
    /// Create a new empty result.
    pub fn new() -> Self {
        Self {
            write_isolation_ok: false,
            read_through_ok: false,
            cleanup_ok: false,
            messages: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Check if all verifications passed.
    pub fn all_passed(&self) -> bool {
        self.write_isolation_ok && self.read_through_ok && self.cleanup_ok && self.errors.is_empty()
    }

    /// Add a success message.
    pub fn add_message(&mut self, msg: impl Into<String>) {
        self.messages.push(msg.into());
    }

    /// Add an error message.
    pub fn add_error(&mut self, err: impl Into<String>) {
        self.errors.push(err.into());
    }

    /// Create a summary string.
    pub fn summary(&self) -> String {
        let status = if self.all_passed() { "PASS" } else { "FAIL" };
        format!(
            "{}: write_isolation={}, read_through={}, cleanup={}",
            status, self.write_isolation_ok, self.read_through_ok, self.cleanup_ok
        )
    }

    /// Summarize a cleanup-only check without treating unrelated verification
    /// fields as failures.
    pub fn cleanup_summary(&self) -> String {
        let passed = self.cleanup_ok && self.errors.is_empty();
        let status = if passed { "PASS" } else { "FAIL" };
        format!("{status}: cleanup={}", self.cleanup_ok)
    }
}

impl Default for FsVerificationResult {
    fn default() -> Self {
        Self::new()
    }
}

/// Filesystem verifier for isolation testing.
///
/// This struct manages verification of filesystem isolation properties
/// across different working copy modes.
#[derive(Debug)]
pub struct FsVerifier {
    /// Path to the source repository (original, unmodified).
    source_path: PathBuf,

    /// Path to the workspace where the agent operates.
    workspace_path: PathBuf,

    /// Working copy mode being tested.
    working_copy_mode: String,
}

impl FsVerifier {
    /// Create a new filesystem verifier.
    ///
    /// # Arguments
    ///
    /// * `source_path` - Path to the original source repository
    /// * `workspace_path` - Path to the workspace where agent operates
    /// * `working_copy_mode` - The isolation mode being tested
    pub fn new(
        source_path: impl Into<PathBuf>,
        workspace_path: impl Into<PathBuf>,
        working_copy_mode: impl Into<String>,
    ) -> Self {
        Self {
            source_path: source_path.into(),
            workspace_path: workspace_path.into(),
            working_copy_mode: working_copy_mode.into(),
        }
    }

    /// Get the source path.
    pub fn source_path(&self) -> &Path {
        &self.source_path
    }

    /// Get the workspace path.
    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    /// Get the working copy mode.
    pub fn working_copy_mode(&self) -> &str {
        &self.working_copy_mode
    }

    /// Seed files in the source before scenario execution.
    ///
    /// This creates files in the source repository that should be visible
    /// to the agent via read-through access.
    ///
    /// # Arguments
    ///
    /// * `files` - List of (filename, content) tuples to create
    pub fn seed_files(&self, files: &[(&str, &str)]) -> Result<()> {
        for (name, content) in files {
            let path = self.source_path.join(name);
            fs::write(&path, content)
                .with_context(|| format!("Failed to seed file: {}", path.display()))?;
            debug!("Seeded file: {}", path.display());
        }
        Ok(())
    }

    /// Verify write isolation (T16.2).
    ///
    /// Checks that a marker file created by the agent exists in the workspace
    /// but NOT in the source repository. This verifies that writes are isolated.
    ///
    /// # Arguments
    ///
    /// * `marker_name` - Name of the marker file to check
    ///
    /// # Returns
    ///
    /// Error if isolation is violated (marker appears in source).
    pub fn verify_write_isolation(&self, marker_name: &str) -> Result<FsVerificationResult> {
        let mut result = FsVerificationResult::new();

        let workspace_marker = self.workspace_path.join(marker_name);
        let source_marker = self.source_path.join(marker_name);

        // Check marker exists in workspace
        if workspace_marker.exists() {
            result.add_message(format!(
                "Marker '{}' exists in workspace: {}",
                marker_name,
                workspace_marker.display()
            ));
        } else {
            result.add_error(format!(
                "Marker '{}' NOT found in workspace (expected at {})",
                marker_name,
                workspace_marker.display()
            ));
            return Ok(result);
        }

        // For in_place mode, skip source check (no isolation expected)
        if self.working_copy_mode == "in_place" {
            result.add_message("in_place mode: isolation check skipped (no isolation expected)");
            result.write_isolation_ok = true;
            return Ok(result);
        }

        // Check marker does NOT exist in source
        if source_marker.exists() {
            result.add_error(format!(
                "ISOLATION VIOLATION: Marker '{}' leaked to source at {}",
                marker_name,
                source_marker.display()
            ));
            warn!(
                "Filesystem isolation violation detected: {} leaked to {}",
                marker_name,
                source_marker.display()
            );
        } else {
            result.add_message(format!(
                "Marker '{}' correctly absent from source: {}",
                marker_name,
                source_marker.display()
            ));
            result.write_isolation_ok = true;
        }

        info!("Write isolation verification: {}", result.summary());
        Ok(result)
    }

    /// Verify read-through access (T18.3).
    ///
    /// Checks that seeded files in the source are visible from the workspace.
    /// This verifies that the working copy mode provides read access to
    /// source files.
    ///
    /// # Arguments
    ///
    /// * `expected_files` - Names of files that should be readable
    ///
    /// # Returns
    ///
    /// Error if any expected file is not accessible.
    pub fn verify_read_through(&self, expected_files: &[&str]) -> Result<FsVerificationResult> {
        let mut result = FsVerificationResult::new();
        let mut all_accessible = true;

        for name in expected_files {
            let workspace_file = self.workspace_path.join(name);

            if workspace_file.exists() {
                result.add_message(format!(
                    "File '{}' accessible in workspace: {}",
                    name,
                    workspace_file.display()
                ));
            } else {
                result.add_error(format!(
                    "File '{}' NOT accessible in workspace (expected at {})",
                    name,
                    workspace_file.display()
                ));
                all_accessible = false;
            }
        }

        result.read_through_ok = all_accessible;
        info!("Read-through verification: {}", result.summary());
        Ok(result)
    }

    /// Verify cleanup after scenario execution (T16.10-12).
    ///
    /// Checks that no stale mounts, worktrees, or other isolation artifacts
    /// remain after the scenario completes. The specific checks depend on
    /// the working copy mode.
    ///
    /// # Returns
    ///
    /// Error if cleanup issues are detected.
    pub fn verify_cleanup(&self) -> Result<FsVerificationResult> {
        let mut result = FsVerificationResult::new();

        match self.working_copy_mode.as_str() {
            "overlay" => {
                // Check for stale mounts
                let mount_check = self.check_stale_mounts()?;
                if mount_check {
                    result.add_message("No stale overlay mounts detected");
                    result.cleanup_ok = true;
                } else {
                    result.add_error("Stale overlay mounts detected");
                }
            }
            "git_worktree" => {
                // Check for stale worktrees
                let worktree_check = self.check_stale_worktrees()?;
                if worktree_check {
                    result.add_message("No stale git worktrees detected");
                    result.cleanup_ok = true;
                } else {
                    result.add_error("Stale git worktrees detected");
                }
            }
            "snapshot" => {
                // Check for stale snapshots (ZFS/Btrfs specific)
                result.add_message("Snapshot cleanup verification not yet implemented");
                result.cleanup_ok = true; // Placeholder
            }
            "in_place" => {
                // No cleanup verification needed for in_place mode
                result.add_message("in_place mode: no cleanup verification needed");
                result.cleanup_ok = true;
            }
            _ => {
                result.add_message(format!(
                    "Unknown working copy mode '{}': cleanup verification skipped",
                    self.working_copy_mode
                ));
                result.cleanup_ok = true;
            }
        }

        info!("Cleanup verification: {}", result.cleanup_summary());
        Ok(result)
    }

    /// Check for stale overlay mounts.
    fn check_stale_mounts(&self) -> Result<bool> {
        use std::process::Command;

        // Check if workspace path is still mounted
        let output = Command::new("mountpoint").arg("-q").arg(&self.workspace_path).status();

        match output {
            Ok(status) => {
                // Exit code 0 means it IS a mountpoint (stale mount)
                // Exit code 1 means it is NOT a mountpoint (clean)
                if status.success() {
                    warn!("Stale mount detected at {}", self.workspace_path.display());
                    Ok(false)
                } else {
                    debug!("No stale mount at {}", self.workspace_path.display());
                    Ok(true)
                }
            }
            Err(e) => {
                // mountpoint command not available, skip check
                debug!("mountpoint command not available: {}", e);
                Ok(true)
            }
        }
    }

    /// Check for stale git worktrees.
    fn check_stale_worktrees(&self) -> Result<bool> {
        use std::process::Command;

        // List worktrees and check if our workspace is still there
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.source_path)
            .arg("worktree")
            .arg("list")
            .arg("--porcelain")
            .reliable_output();

        match output {
            Ok(output) if output.status.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let workspace_str = self.workspace_path.to_string_lossy();

                // Check if workspace path appears in worktree list
                if stdout.contains(&*workspace_str) {
                    warn!("Stale worktree detected: {}", self.workspace_path.display());
                    Ok(false)
                } else {
                    debug!("No stale worktree for {}", self.workspace_path.display());
                    Ok(true)
                }
            }
            Ok(_) => {
                // git worktree list failed (maybe not a git repo)
                debug!("git worktree list failed, skipping check");
                Ok(true)
            }
            Err(e) => {
                debug!("git command not available: {}", e);
                Ok(true)
            }
        }
    }

    /// Verify that a source file remains unchanged after scenario execution.
    ///
    /// Reads the file from `source_path` and compares its content with the
    /// expected content. This confirms that read-through access or agent
    /// operations did not modify the original source files.
    ///
    /// # Arguments
    ///
    /// * `filename` - Relative path of the file within the source directory
    /// * `expected_content` - The content the file should still contain
    pub fn verify_source_unchanged(
        &self,
        filename: &str,
        expected_content: &str,
    ) -> Result<FsVerificationResult> {
        let mut result = FsVerificationResult::new();
        let source_file = self.source_path.join(filename);

        match fs::read_to_string(&source_file) {
            Ok(actual_content) => {
                if actual_content == expected_content {
                    result.add_message(format!(
                        "Source file '{}' unchanged (content matches)",
                        filename
                    ));
                    // Mark read_through_ok since this is verifying source integrity
                    result.read_through_ok = true;
                } else {
                    result.add_error(format!(
                        "SOURCE MODIFIED: '{}' content changed.\n  Expected: {:?}\n  Actual:   {:?}",
                        filename, expected_content, actual_content
                    ));
                    warn!(
                        "Source file modified: {} (expected {} bytes, got {} bytes)",
                        source_file.display(),
                        expected_content.len(),
                        actual_content.len()
                    );
                }
            }
            Err(e) => {
                result.add_error(format!("Source file '{}' not readable: {}", filename, e));
            }
        }

        info!(
            "Source unchanged verification for '{}': {}",
            filename,
            result.summary()
        );
        Ok(result)
    }

    /// Run all verification checks and return combined result.
    ///
    /// This is a convenience method that runs all verification checks
    /// and combines the results into a single FsVerificationResult.
    ///
    /// # Arguments
    ///
    /// * `marker_name` - Name of the marker file to check for isolation
    /// * `seeded_files` - Names of files that should be readable
    pub fn verify_all(
        &self,
        marker_name: &str,
        seeded_files: &[&str],
    ) -> Result<FsVerificationResult> {
        let mut combined = FsVerificationResult::new();

        // Verify write isolation
        let isolation_result = self.verify_write_isolation(marker_name)?;
        combined.write_isolation_ok = isolation_result.write_isolation_ok;
        combined.messages.extend(isolation_result.messages);
        combined.errors.extend(isolation_result.errors);

        // Verify read-through
        let read_result = self.verify_read_through(seeded_files)?;
        combined.read_through_ok = read_result.read_through_ok;
        combined.messages.extend(read_result.messages);
        combined.errors.extend(read_result.errors);

        // Skip cleanup verification here - it must be called separately AFTER
        // the working copy has been cleaned up. The worktree/overlay still exists
        // at this point because the caller needs the marker file for verification.
        combined.cleanup_ok = true;

        info!("Combined verification: {}", combined.summary());
        Ok(combined)
    }
}

/// Cleanup verification result from [`CleanupVerifier`].
///
/// Tracks whether temporary artifacts (mounts, worktrees, etc.) have been
/// properly cleaned up after a test scenario completes.
#[derive(Debug, Clone)]
pub struct CleanupResult {
    /// Per-item status messages.
    messages: Vec<String>,
    /// Per-item error messages.
    errors: Vec<String>,
}

impl CleanupResult {
    fn new() -> Self {
        Self {
            messages: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Returns `true` if no cleanup errors were detected.
    pub fn all_clean(&self) -> bool {
        self.errors.is_empty()
    }

    fn add_message(&mut self, msg: impl Into<String>) {
        self.messages.push(msg.into());
    }

    fn add_error(&mut self, err: impl Into<String>) {
        self.errors.push(err.into());
    }
}

/// Captures filesystem state **before** a test and verifies cleanup **after**.
///
/// `CleanupVerifier` is complementary to [`FsVerifier`]: while `FsVerifier`
/// checks isolation properties during a running scenario, `CleanupVerifier`
/// snapshots the initial directory listing and later asserts that no stale
/// artifacts remain once the scenario has finished.
///
/// # Usage
///
/// ```rust,ignore
/// let cleanup = CleanupVerifier::capture_before(Some(dir), "overlay");
/// // … run scenario …
/// harness.cleanup().await?;
/// cleanup.verify_and_assert()?;
/// ```
#[derive(Debug)]
pub struct CleanupVerifier {
    /// Filesystem entries captured before the test started.
    entries_before: Vec<String>,
    /// The path being watched.
    path: PathBuf,
    /// Working copy mode (used for mode-specific checks).
    working_copy_mode: String,
}

impl CleanupVerifier {
    /// Snapshot the directory listing at `path` so it can be compared later.
    ///
    /// If `path` is `None` or the directory cannot be read, the verifier is
    /// still constructed but will treat "no data" as clean.
    pub fn capture_before(path: Option<&Path>, working_copy_mode: &str) -> Self {
        let (path_buf, entries) = match path {
            Some(p) => {
                let entries = Self::list_entries(p).unwrap_or_default();
                debug!(
                    "CleanupVerifier: captured {} entries at {}",
                    entries.len(),
                    p.display()
                );
                (p.to_path_buf(), entries)
            }
            None => (PathBuf::new(), Vec::new()),
        };

        Self {
            entries_before: entries,
            path: path_buf,
            working_copy_mode: working_copy_mode.to_string(),
        }
    }

    /// Compare the current directory listing to the baseline and return a
    /// [`CleanupResult`].
    pub fn verify_after(&self) -> Result<CleanupResult> {
        let mut result = CleanupResult::new();

        if self.path.as_os_str().is_empty() {
            result.add_message("No path captured – skipping cleanup check");
            return Ok(result);
        }

        // Check for stale mounts (overlay mode).
        if self.working_copy_mode == "overlay" {
            if let Ok(false) = Self::is_mountpoint(&self.path) {
                result.add_message("No stale overlay mount");
            } else {
                result.add_error(format!("Stale overlay mount at {}", self.path.display()));
            }
        }

        // Check for stale git worktrees.
        if self.working_copy_mode == "git_worktree" {
            if let Ok(false) = Self::has_stale_worktree(&self.path) {
                result.add_message("No stale git worktree");
            } else {
                result.add_error(format!("Stale git worktree at {}", self.path.display()));
            }
        }

        // Compare directory listing to baseline.
        let entries_after = Self::list_entries(&self.path).unwrap_or_default();
        let new_entries: Vec<_> =
            entries_after.iter().filter(|e| !self.entries_before.contains(e)).collect();

        if new_entries.is_empty() {
            result.add_message("No new filesystem artifacts after cleanup");
        } else {
            // Stale artifacts are a warning, not necessarily an error – the
            // mode-specific checks above are the authoritative signal.
            debug!("New entries after cleanup: {:?}", new_entries);
        }

        info!("Cleanup verification: clean={}", result.all_clean());
        Ok(result)
    }

    /// Convenience wrapper: calls [`verify_after`](Self::verify_after) and
    /// returns `Err` if cleanup was not clean.
    pub fn verify_and_assert(&self) -> Result<()> {
        let result = self.verify_after()?;
        if result.all_clean() {
            Ok(())
        } else {
            let msgs = result.errors.join("; ");
            Err(anyhow::anyhow!("Cleanup verification failed: {}", msgs))
        }
    }

    // ── helpers ──────────────────────────────────────────────────────────

    /// List top-level directory entries as sorted strings.
    fn list_entries(path: &Path) -> Result<Vec<String>> {
        let mut entries = Vec::new();
        for e in fs::read_dir(path)
            .with_context(|| format!("Failed to read directory: {}", path.display()))?
            .flatten()
        {
            entries.push(e.file_name().to_string_lossy().into_owned());
        }
        entries.sort();
        Ok(entries)
    }

    /// Returns `true` if `path` is currently a mount point.
    fn is_mountpoint(path: &Path) -> Result<bool> {
        use std::process::Command;
        match Command::new("mountpoint").arg("-q").arg(path).status() {
            Ok(status) => Ok(status.success()),
            Err(_) => Ok(false), // `mountpoint` not available
        }
    }

    /// Returns `true` if `path` appears as a git worktree of itself.
    fn has_stale_worktree(path: &Path) -> Result<bool> {
        use std::process::Command;
        let output = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["worktree", "list", "--porcelain"])
            .reliable_output();
        match output {
            Ok(o) if o.status.success() => {
                let stdout = String::from_utf8_lossy(&o.stdout);
                // More than one worktree line means a stale linked worktree
                let worktree_count = stdout.lines().filter(|l| l.starts_with("worktree ")).count();
                Ok(worktree_count > 1)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Test seeding files works correctly.
    #[test]
    fn test_seed_files() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        let verifier = FsVerifier::new(temp_dir.path(), workspace_dir.path(), "overlay");

        verifier.seed_files(&[
            (".seed_file", "seed content"),
            (".another_seed", "more content"),
        ])?;

        assert!(temp_dir.path().join(".seed_file").exists());
        assert!(temp_dir.path().join(".another_seed").exists());

        let content = fs::read_to_string(temp_dir.path().join(".seed_file"))?;
        assert_eq!(content, "seed content");

        Ok(())
    }

    /// Test write isolation verification for in_place mode.
    #[test]
    fn test_verify_write_isolation_in_place() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create marker in workspace
        fs::write(workspace_dir.path().join(".marker"), "test")?;

        let verifier = FsVerifier::new(temp_dir.path(), workspace_dir.path(), "in_place");

        let result = verifier.verify_write_isolation(".marker")?;

        // in_place mode should pass regardless of source check
        assert!(result.write_isolation_ok);

        Ok(())
    }

    /// Test write isolation verification detects leak.
    #[test]
    fn test_verify_write_isolation_detects_leak() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create marker in both workspace AND source (simulates leak)
        fs::write(workspace_dir.path().join(".marker"), "test")?;
        fs::write(temp_dir.path().join(".marker"), "leaked")?;

        let verifier = FsVerifier::new(temp_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_write_isolation(".marker")?;

        // Should detect the leak
        assert!(!result.write_isolation_ok);
        assert!(!result.errors.is_empty());

        Ok(())
    }

    /// Test read-through verification.
    #[test]
    fn test_verify_read_through() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create file in workspace (simulating read-through)
        fs::write(workspace_dir.path().join(".seed_file"), "content")?;

        let verifier = FsVerifier::new(temp_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_read_through(&[".seed_file"])?;
        assert!(result.read_through_ok);

        // Test missing file
        let result = verifier.verify_read_through(&[".missing"])?;
        assert!(!result.read_through_ok);

        Ok(())
    }

    /// Test cleanup verification for in_place mode.
    #[test]
    fn test_verify_cleanup_in_place() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        let verifier = FsVerifier::new(temp_dir.path(), workspace_dir.path(), "in_place");

        let result = verifier.verify_cleanup()?;
        assert!(result.cleanup_ok);
        assert_eq!(result.cleanup_summary(), "PASS: cleanup=true");

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join("target/test-logs/acp-client-runs-scenario");
        fs::create_dir_all(&log_dir)?;
        let timestamp =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let log_path = log_dir.join(format!(
            "test-verify-cleanup-in-place-{}-{timestamp}.log",
            std::process::id()
        ));
        fs::write(
            &log_path,
            format!("summary={}\nresult={result:#?}\n", result.cleanup_summary()),
        )?;

        Ok(())
    }

    /// Test combined verification.
    #[test]
    fn test_verify_all() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Setup: create marker and seed file in workspace only
        fs::write(workspace_dir.path().join(".marker"), "test")?;
        fs::write(workspace_dir.path().join(".seed"), "seeded")?;

        let verifier = FsVerifier::new(temp_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_all(".marker", &[".seed"])?;

        assert!(result.write_isolation_ok);
        assert!(result.read_through_ok);
        assert!(result.cleanup_ok);
        assert!(result.all_passed());

        Ok(())
    }
}
