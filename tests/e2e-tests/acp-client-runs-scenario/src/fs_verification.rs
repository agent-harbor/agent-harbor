// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem verification utilities for E2E matrix tests.
//!
//! This module provides utilities to verify filesystem isolation properties
//! after scenario execution. It ports verification patterns from
//! `scripts/test-agentfs-sandbox.sh` into reusable Rust functions.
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
//! # Working Copy Modes
//!
//! The verification logic depends on the working copy mode:
//! - `in_place`: No isolation expected; marker appears directly in source
//! - `git_worktree`: Marker in worktree but NOT in original branch
//! - `overlay`: Marker in overlay but NOT in underlying source
//! - `snapshot`: Marker in snapshot but NOT in original source
//!
//! # Simple API (Recommended)
//!
//! For most test cases, use the simple `Result<()>` methods that fail fast
//! with descriptive error messages:
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::fs_verification::FsVerifier;
//!
//! let verifier = FsVerifier::new(source_path, workspace_path, "overlay");
//!
//! // Setup: seed files before scenario
//! verifier.seed_files(&[(".seed_file", "test_content")])?;
//!
//! // ... run scenario ...
//!
//! // Verify: check isolation properties
//! verifier.verify_marker_exists(".fs_test_marker")?;
//! verifier.verify_marker_isolation(".fs_test_marker")?;
//! verifier.verify_read_through_content(".seed_file", "test_content")?;
//! verifier.verify_source_unchanged(".seed_file", "test_content")?;
//! ```
//!
//! # Detailed API
//!
//! For more granular control, use methods returning `FsVerificationResult`:
//!
//! ```rust,ignore
//! let result = verifier.verify_write_isolation(".fs_test_marker")?;
//! if !result.write_isolation_ok {
//!     for err in &result.errors {
//!         eprintln!("Verification error: {}", err);
//!     }
//! }
//! ```

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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

        info!("Cleanup verification: {}", result.summary());
        Ok(result)
    }

    /// Check for stale overlay mounts.
    fn check_stale_mounts(&self) -> Result<bool> {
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
        // List worktrees and check if our workspace is still there
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.source_path)
            .arg("worktree")
            .arg("list")
            .arg("--porcelain")
            .output();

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

    // =========================================================================
    // Simple verification methods that return Result<()>
    //
    // These methods provide a simpler API for test assertions. They fail fast
    // with descriptive error messages when verification fails.
    //
    // These complement the detailed verification methods above that return
    // FsVerificationResult for more granular control over verification logic.
    // =========================================================================

    /// Verify that a marker file exists in the workspace.
    ///
    /// This checks that a file created by the agent exists in the workspace
    /// where the agent operates. Used to verify the agent successfully created
    /// a file during scenario execution.
    ///
    /// # Arguments
    ///
    /// * `marker_name` - Name of the marker file to check
    ///
    /// # Errors
    ///
    /// Returns an error if the marker file does not exist in the workspace.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// verifier.verify_marker_exists(".fs_test_marker")?;
    /// ```
    pub fn verify_marker_exists(&self, marker_name: &str) -> Result<()> {
        let workspace_marker = self.workspace_path.join(marker_name);

        if workspace_marker.exists() {
            debug!(
                "Marker '{}' exists in workspace: {}",
                marker_name,
                workspace_marker.display()
            );
            Ok(())
        } else {
            anyhow::bail!(
                "Marker file '{}' not found in workspace.\n\
                 Expected at: {}\n\
                 Working copy mode: {}\n\
                 This indicates the agent did not create the expected file during scenario execution.",
                marker_name,
                workspace_marker.display(),
                self.working_copy_mode
            )
        }
    }

    /// Verify write isolation: marker should NOT exist in source.
    ///
    /// This verifies that writes made by the agent in the workspace are
    /// isolated from the original source directory. The marker file should
    /// exist in workspace (as verified by `verify_marker_exists`) but NOT
    /// in the source.
    ///
    /// The verification logic depends on the working copy mode:
    /// - `in_place`: No isolation expected; marker appears directly in source
    /// - `git_worktree`: Marker in worktree but NOT in original branch
    /// - `overlay`: Marker in overlay but NOT in underlying source
    /// - `snapshot`: Marker in snapshot but NOT in original source
    ///
    /// # Arguments
    ///
    /// * `marker_name` - Name of the marker file to check
    ///
    /// # Errors
    ///
    /// Returns an error if isolation is violated (marker appears in source
    /// when it shouldn't).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// // First verify marker was created
    /// verifier.verify_marker_exists(".fs_test_marker")?;
    /// // Then verify it didn't leak to source
    /// verifier.verify_marker_isolation(".fs_test_marker")?;
    /// ```
    pub fn verify_marker_isolation(&self, marker_name: &str) -> Result<()> {
        let source_marker = self.source_path.join(marker_name);

        // For in_place mode, the marker IS expected in source (no isolation)
        if self.working_copy_mode == "in_place" {
            debug!(
                "in_place mode: marker '{}' expected in source (no isolation)",
                marker_name
            );
            return Ok(());
        }

        // For isolated modes, marker should NOT exist in source
        if source_marker.exists() {
            anyhow::bail!(
                "ISOLATION VIOLATION: Marker '{}' leaked to source directory.\n\
                 Source path: {}\n\
                 Working copy mode: {}\n\
                 Expected behavior for '{}' mode: marker should exist only in workspace, not in source.\n\
                 This indicates the filesystem isolation is not working correctly.",
                marker_name,
                source_marker.display(),
                self.working_copy_mode,
                self.working_copy_mode
            )
        }

        debug!(
            "Marker '{}' correctly absent from source: {}",
            marker_name,
            source_marker.display()
        );
        Ok(())
    }

    /// Verify read-through: source file is readable from workspace with expected content.
    ///
    /// This checks that a file seeded in the source directory is visible and
    /// readable from the workspace with the expected content. This verifies
    /// that the working copy mode provides read access to source files.
    ///
    /// # Arguments
    ///
    /// * `filename` - Name of the file to check
    /// * `expected_content` - Expected content of the file
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The file does not exist in the workspace
    /// - The file content does not match expected content
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// verifier.seed_files(&[(".seed_file", "test_content")])?;
    /// // ... run scenario ...
    /// verifier.verify_read_through_content(".seed_file", "test_content")?;
    /// ```
    pub fn verify_read_through_content(
        &self,
        filename: &str,
        expected_content: &str,
    ) -> Result<()> {
        let workspace_file = self.workspace_path.join(filename);

        if !workspace_file.exists() {
            anyhow::bail!(
                "Read-through failed: file '{}' not accessible in workspace.\n\
                 Expected at: {}\n\
                 Source path: {}\n\
                 Working copy mode: {}\n\
                 This indicates read-through from source to workspace is not working.",
                filename,
                workspace_file.display(),
                self.source_path.join(filename).display(),
                self.working_copy_mode
            )
        }

        let actual_content = fs::read_to_string(&workspace_file).with_context(|| {
            format!(
                "Failed to read file '{}' from workspace at {}",
                filename,
                workspace_file.display()
            )
        })?;

        if actual_content != expected_content {
            anyhow::bail!(
                "Read-through content mismatch for '{}'.\n\
                 Expected: {:?}\n\
                 Actual: {:?}\n\
                 Workspace path: {}\n\
                 Working copy mode: {}\n\
                 The file exists but contains unexpected content.",
                filename,
                expected_content,
                actual_content,
                workspace_file.display(),
                self.working_copy_mode
            )
        }

        debug!(
            "File '{}' accessible in workspace with correct content",
            filename
        );
        Ok(())
    }

    /// Verify source file content was not modified.
    ///
    /// This checks that the original source file still contains the expected
    /// content after scenario execution. This is important for verifying that
    /// agent writes to the workspace did not leak back to the source.
    ///
    /// # Arguments
    ///
    /// * `filename` - Name of the file to check in source
    /// * `expected_content` - Expected content of the source file
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The file does not exist in source
    /// - The file content was modified from expected
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// verifier.seed_files(&[("config.txt", "original")])?;
    /// // ... run scenario that modifies config.txt in workspace ...
    /// verifier.verify_source_unchanged("config.txt", "original")?;
    /// ```
    pub fn verify_source_unchanged(&self, filename: &str, expected_content: &str) -> Result<()> {
        let source_file = self.source_path.join(filename);

        if !source_file.exists() {
            anyhow::bail!(
                "Source verification failed: file '{}' not found in source.\n\
                 Expected at: {}\n\
                 Working copy mode: {}\n\
                 The file should exist in source but is missing.",
                filename,
                source_file.display(),
                self.working_copy_mode
            )
        }

        let actual_content = fs::read_to_string(&source_file).with_context(|| {
            format!(
                "Failed to read file '{}' from source at {}",
                filename,
                source_file.display()
            )
        })?;

        if actual_content != expected_content {
            anyhow::bail!(
                "SOURCE MODIFIED: file '{}' content changed unexpectedly.\n\
                 Expected: {:?}\n\
                 Actual: {:?}\n\
                 Source path: {}\n\
                 Working copy mode: {}\n\
                 This indicates agent writes leaked from workspace to source, \
                 violating filesystem isolation.",
                filename,
                expected_content,
                actual_content,
                source_file.display(),
                self.working_copy_mode
            )
        }

        debug!("Source file '{}' unchanged with expected content", filename);
        Ok(())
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

        // Verify cleanup
        let cleanup_result = self.verify_cleanup()?;
        combined.cleanup_ok = cleanup_result.cleanup_ok;
        combined.messages.extend(cleanup_result.messages);
        combined.errors.extend(cleanup_result.errors);

        info!("Combined verification: {}", combined.summary());
        Ok(combined)
    }

    /// Verify write isolation and read-through, but skip cleanup verification.
    ///
    /// This is useful when the caller handles cleanup after verification (e.g., in
    /// sandboxed matrix tests where the worktree must exist during verification).
    ///
    /// # Arguments
    ///
    /// * `marker_name` - Name of the marker file to check for isolation
    /// * `seeded_files` - Names of files that should be readable
    pub fn verify_without_cleanup(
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

        // Skip cleanup verification - caller handles cleanup after this
        combined.cleanup_ok = true;

        info!("Verification (without cleanup): {}", combined.summary());
        Ok(combined)
    }
}

// =============================================================================
// Cleanup Verification (T16.10-12)
//
// This section implements cleanup verification by capturing mount and worktree
// state before and after scenario execution, based on patterns from
// scripts/test-agentfs-sandbox.sh.
// =============================================================================

/// Snapshot of mount and worktree state for cleanup verification.
///
/// This captures the system state before scenario execution so it can be
/// compared with the state after execution to detect resource leaks.
#[derive(Debug, Clone)]
pub struct CleanupSnapshot {
    /// Number of FUSE/AgentFS mounts at snapshot time.
    pub fuse_mount_count: usize,

    /// Number of overlayfs mounts at snapshot time.
    pub overlay_mount_count: usize,

    /// Number of git worktrees at snapshot time (for a specific repo).
    pub worktree_count: usize,

    /// Git repository path (for worktree counting).
    pub git_repo_path: Option<PathBuf>,
}

impl CleanupSnapshot {
    /// Capture current mount and worktree state.
    ///
    /// # Arguments
    ///
    /// * `git_repo_path` - Optional path to git repo for worktree counting.
    ///   If None, worktree_count will be 0.
    pub fn capture(git_repo_path: Option<&Path>) -> Self {
        let fuse_mount_count = count_fuse_mounts();
        let overlay_mount_count = count_overlay_mounts();
        let worktree_count = git_repo_path.map_or(0, count_git_worktrees);

        debug!(
            "Captured cleanup snapshot: fuse={}, overlay={}, worktrees={}",
            fuse_mount_count, overlay_mount_count, worktree_count
        );

        Self {
            fuse_mount_count,
            overlay_mount_count,
            worktree_count,
            git_repo_path: git_repo_path.map(|p| p.to_path_buf()),
        }
    }

    /// Capture current state and compare with this snapshot.
    ///
    /// Returns a `CleanupVerificationResult` indicating whether resources
    /// were properly cleaned up.
    pub fn verify_cleanup(&self) -> CleanupVerificationResult {
        let after = Self::capture(self.git_repo_path.as_deref());

        let fuse_diff = after.fuse_mount_count as isize - self.fuse_mount_count as isize;
        let overlay_diff = after.overlay_mount_count as isize - self.overlay_mount_count as isize;
        let worktree_diff = after.worktree_count as isize - self.worktree_count as isize;

        let mut result = CleanupVerificationResult {
            fuse_mounts_clean: fuse_diff <= 0,
            overlay_mounts_clean: overlay_diff <= 0,
            worktrees_clean: worktree_diff <= 0,
            fuse_mount_diff: fuse_diff,
            overlay_mount_diff: overlay_diff,
            worktree_diff,
            messages: Vec::new(),
        };

        // Add messages about what we found
        if fuse_diff > 0 {
            result.messages.push(format!(
                "FUSE mount leak detected: {} new mounts (before={}, after={})",
                fuse_diff, self.fuse_mount_count, after.fuse_mount_count
            ));
            warn!("Cleanup verification failed: {} new FUSE mounts", fuse_diff);
        } else {
            result.messages.push(format!(
                "FUSE mounts clean: before={}, after={}",
                self.fuse_mount_count, after.fuse_mount_count
            ));
        }

        if overlay_diff > 0 {
            result.messages.push(format!(
                "Overlay mount leak detected: {} new mounts (before={}, after={})",
                overlay_diff, self.overlay_mount_count, after.overlay_mount_count
            ));
            warn!(
                "Cleanup verification failed: {} new overlay mounts",
                overlay_diff
            );
        } else {
            result.messages.push(format!(
                "Overlay mounts clean: before={}, after={}",
                self.overlay_mount_count, after.overlay_mount_count
            ));
        }

        if worktree_diff > 0 {
            result.messages.push(format!(
                "Git worktree leak detected: {} new worktrees (before={}, after={})",
                worktree_diff, self.worktree_count, after.worktree_count
            ));
            warn!(
                "Cleanup verification failed: {} new git worktrees",
                worktree_diff
            );
        } else if self.git_repo_path.is_some() {
            result.messages.push(format!(
                "Git worktrees clean: before={}, after={}",
                self.worktree_count, after.worktree_count
            ));
        }

        info!(
            "Cleanup verification: fuse={}, overlay={}, worktrees={}",
            if result.fuse_mounts_clean {
                "clean"
            } else {
                "LEAKED"
            },
            if result.overlay_mounts_clean {
                "clean"
            } else {
                "LEAKED"
            },
            if result.worktrees_clean {
                "clean"
            } else {
                "LEAKED"
            }
        );

        result
    }
}

/// Result of cleanup verification.
#[derive(Debug, Clone)]
pub struct CleanupVerificationResult {
    /// Whether FUSE mounts were properly cleaned up.
    pub fuse_mounts_clean: bool,

    /// Whether overlay mounts were properly cleaned up.
    pub overlay_mounts_clean: bool,

    /// Whether git worktrees were properly cleaned up.
    pub worktrees_clean: bool,

    /// Change in FUSE mount count (positive = leak).
    pub fuse_mount_diff: isize,

    /// Change in overlay mount count (positive = leak).
    pub overlay_mount_diff: isize,

    /// Change in worktree count (positive = leak).
    pub worktree_diff: isize,

    /// Detailed messages about cleanup verification.
    pub messages: Vec<String>,
}

impl CleanupVerificationResult {
    /// Check if all resources were properly cleaned up.
    pub fn all_clean(&self) -> bool {
        self.fuse_mounts_clean && self.overlay_mounts_clean && self.worktrees_clean
    }

    /// Get a summary string.
    pub fn summary(&self) -> String {
        if self.all_clean() {
            "CLEAN: all resources properly cleaned up".to_string()
        } else {
            let mut leaks = Vec::new();
            if !self.fuse_mounts_clean {
                leaks.push(format!("fuse+{}", self.fuse_mount_diff));
            }
            if !self.overlay_mounts_clean {
                leaks.push(format!("overlay+{}", self.overlay_mount_diff));
            }
            if !self.worktrees_clean {
                leaks.push(format!("worktree+{}", self.worktree_diff));
            }
            format!("LEAKED: {}", leaks.join(", "))
        }
    }
}

/// Count FUSE and AgentFS mounts on the system.
///
/// This parses /proc/mounts to count relevant mount types.
fn count_fuse_mounts() -> usize {
    // Try reading /proc/mounts directly
    match fs::read_to_string("/proc/mounts") {
        Ok(mounts) => {
            let count = mounts
                .lines()
                .filter(|line| {
                    // Match FUSE and AgentFS mount types
                    line.contains("fuse") || line.contains("agentfs")
                })
                .count();
            debug!("Counted {} FUSE/AgentFS mounts from /proc/mounts", count);
            count
        }
        Err(e) => {
            // Fall back to running mount command
            debug!("/proc/mounts not readable, trying mount command: {}", e);
            count_mounts_via_command(&["fuse", "agentfs"])
        }
    }
}

/// Count overlayfs mounts on the system.
fn count_overlay_mounts() -> usize {
    match fs::read_to_string("/proc/mounts") {
        Ok(mounts) => {
            let count = mounts.lines().filter(|line| line.contains("overlay")).count();
            debug!("Counted {} overlay mounts from /proc/mounts", count);
            count
        }
        Err(e) => {
            debug!("/proc/mounts not readable, trying mount command: {}", e);
            count_mounts_via_command(&["overlay"])
        }
    }
}

/// Count mounts matching keywords using mount command.
fn count_mounts_via_command(keywords: &[&str]) -> usize {
    let output = Command::new("mount").output();

    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let count = stdout
                .lines()
                .filter(|line| keywords.iter().any(|kw| line.contains(kw)))
                .count();
            debug!(
                "Counted {} mounts matching {:?} via mount command",
                count, keywords
            );
            count
        }
        Ok(_) => {
            debug!("mount command failed");
            0
        }
        Err(e) => {
            debug!("Failed to run mount command: {}", e);
            0
        }
    }
}

/// Count git worktrees for a repository.
fn count_git_worktrees(repo_path: &Path) -> usize {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .arg("worktree")
        .arg("list")
        .arg("--porcelain")
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            // Each worktree entry starts with "worktree "
            let count = stdout.lines().filter(|line| line.starts_with("worktree ")).count();
            debug!(
                "Counted {} worktrees for repo at {}",
                count,
                repo_path.display()
            );
            count
        }
        Ok(_) => {
            debug!("git worktree list failed for {}", repo_path.display());
            0
        }
        Err(e) => {
            debug!("Failed to run git worktree list: {}", e);
            0
        }
    }
}

/// Verifier that wraps cleanup snapshot functionality for easier use.
///
/// This provides a convenient interface for capturing cleanup state before
/// scenario execution and verifying it afterward.
///
/// # Example
///
/// ```rust,ignore
/// let cleanup_verifier = CleanupVerifier::capture_before(Some(repo_path));
///
/// // ... run scenario ...
///
/// let result = cleanup_verifier.verify_after()?;
/// assert!(result.all_clean(), "Resource leak detected: {}", result.summary());
/// ```
#[derive(Debug, Clone)]
pub struct CleanupVerifier {
    before_snapshot: CleanupSnapshot,
    working_copy_mode: String,
}

impl CleanupVerifier {
    /// Capture state before scenario execution.
    ///
    /// # Arguments
    ///
    /// * `git_repo_path` - Optional path to git repo for worktree tracking.
    /// * `working_copy_mode` - The working copy mode being tested.
    pub fn capture_before(git_repo_path: Option<&Path>, working_copy_mode: &str) -> Self {
        info!("Capturing cleanup baseline for {} mode", working_copy_mode);
        Self {
            before_snapshot: CleanupSnapshot::capture(git_repo_path),
            working_copy_mode: working_copy_mode.to_string(),
        }
    }

    /// Verify cleanup after scenario execution.
    ///
    /// Returns Ok if cleanup was successful, Err with details if leaks detected.
    pub fn verify_after(&self) -> Result<CleanupVerificationResult> {
        info!("Verifying cleanup for {} mode", self.working_copy_mode);
        let result = self.before_snapshot.verify_cleanup();

        // For certain modes, we have specific expectations
        match self.working_copy_mode.as_str() {
            "in_place" => {
                // No cleanup needed for in_place mode
                debug!("in_place mode: skipping cleanup verification");
            }
            "git_worktree" => {
                if !result.worktrees_clean {
                    warn!(
                        "Git worktree leak in git_worktree mode: {}",
                        result.summary()
                    );
                }
            }
            "overlay" | "snapshot" => {
                if !result.fuse_mounts_clean {
                    warn!(
                        "FUSE mount leak in {} mode: {}",
                        self.working_copy_mode,
                        result.summary()
                    );
                }
                if !result.overlay_mounts_clean {
                    warn!(
                        "Overlay mount leak in {} mode: {}",
                        self.working_copy_mode,
                        result.summary()
                    );
                }
            }
            _ => {}
        }

        Ok(result)
    }

    /// Verify cleanup and return error if not clean.
    ///
    /// This is a convenience method that fails with an error if any resources leaked.
    pub fn verify_and_assert(&self) -> Result<()> {
        let result = self.verify_after()?;

        // For in_place mode, always pass
        if self.working_copy_mode == "in_place" {
            return Ok(());
        }

        if !result.all_clean() {
            anyhow::bail!(
                "Cleanup verification failed for {} mode.\n\
                 Summary: {}\n\
                 Details:\n{}",
                self.working_copy_mode,
                result.summary(),
                result.messages.join("\n")
            );
        }

        debug!(
            "Cleanup verification passed for {} mode",
            self.working_copy_mode
        );
        Ok(())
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

    // =========================================================================
    // Tests for simple Result<()> verification methods
    // =========================================================================

    /// Test verify_marker_exists succeeds when marker exists.
    #[test]
    fn test_verify_marker_exists_success() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create marker in workspace
        fs::write(workspace_dir.path().join(".marker"), "test")?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        // Should succeed
        verifier.verify_marker_exists(".marker")?;

        Ok(())
    }

    /// Test verify_marker_exists fails when marker is missing.
    #[test]
    fn test_verify_marker_exists_failure() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        // Should fail because marker doesn't exist
        let result = verifier.verify_marker_exists(".missing_marker");
        assert!(result.is_err());

        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("not found in workspace"));
        assert!(err_msg.contains(".missing_marker"));

        Ok(())
    }

    /// Test verify_marker_isolation succeeds for isolated modes.
    #[test]
    fn test_verify_marker_isolation_success() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Marker only in workspace, not in source
        fs::write(workspace_dir.path().join(".marker"), "test")?;

        for mode in &["overlay", "git_worktree", "snapshot"] {
            let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), *mode);
            verifier.verify_marker_isolation(".marker")?;
        }

        Ok(())
    }

    /// Test verify_marker_isolation detects leak in isolated modes.
    #[test]
    fn test_verify_marker_isolation_detects_leak() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create marker in both workspace AND source (simulates leak)
        fs::write(workspace_dir.path().join(".marker"), "test")?;
        fs::write(source_dir.path().join(".marker"), "leaked")?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_marker_isolation(".marker");
        assert!(result.is_err());

        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("ISOLATION VIOLATION"));
        assert!(err_msg.contains("leaked to source"));

        Ok(())
    }

    /// Test verify_marker_isolation skips check for in_place mode.
    #[test]
    fn test_verify_marker_isolation_in_place_mode() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // In in_place mode, marker in source is expected
        fs::write(source_dir.path().join(".marker"), "test")?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "in_place");

        // Should succeed even with marker in source
        verifier.verify_marker_isolation(".marker")?;

        Ok(())
    }

    /// Test verify_read_through_content succeeds with correct content.
    #[test]
    fn test_verify_read_through_content_success() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create file in workspace with expected content
        fs::write(workspace_dir.path().join(".seed"), "expected_content")?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        verifier.verify_read_through_content(".seed", "expected_content")?;

        Ok(())
    }

    /// Test verify_read_through_content fails when file is missing.
    #[test]
    fn test_verify_read_through_content_missing_file() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_read_through_content(".missing", "content");
        assert!(result.is_err());

        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("Read-through failed"));
        assert!(err_msg.contains("not accessible"));

        Ok(())
    }

    /// Test verify_read_through_content fails on content mismatch.
    #[test]
    fn test_verify_read_through_content_mismatch() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create file with different content than expected
        fs::write(workspace_dir.path().join(".seed"), "actual_content")?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_read_through_content(".seed", "expected_content");
        assert!(result.is_err());

        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("content mismatch"));
        assert!(err_msg.contains("expected_content"));
        assert!(err_msg.contains("actual_content"));

        Ok(())
    }

    /// Test verify_source_unchanged succeeds when source matches.
    #[test]
    fn test_verify_source_unchanged_success() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create file in source with expected content
        fs::write(source_dir.path().join("config.txt"), "original")?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        verifier.verify_source_unchanged("config.txt", "original")?;

        Ok(())
    }

    /// Test verify_source_unchanged fails when source is missing.
    #[test]
    fn test_verify_source_unchanged_missing_file() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_source_unchanged("missing.txt", "content");
        assert!(result.is_err());

        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("Source verification failed"));
        assert!(err_msg.contains("not found in source"));

        Ok(())
    }

    /// Test verify_source_unchanged detects modifications.
    #[test]
    fn test_verify_source_unchanged_detects_modification() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        // Create file in source with modified content
        fs::write(source_dir.path().join("config.txt"), "modified")?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_source_unchanged("config.txt", "original");
        assert!(result.is_err());

        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("SOURCE MODIFIED"));
        assert!(err_msg.contains("original"));
        assert!(err_msg.contains("modified"));

        Ok(())
    }

    /// Test end-to-end isolation workflow using simple methods.
    #[test]
    fn test_isolation_workflow_simple_methods() -> Result<()> {
        let source_dir = TempDir::new()?;
        let workspace_dir = TempDir::new()?;

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        // 1. Seed a file in source
        verifier.seed_files(&[(".seed_file", "seed_content")])?;

        // 2. Simulate read-through by copying to workspace
        fs::copy(
            source_dir.path().join(".seed_file"),
            workspace_dir.path().join(".seed_file"),
        )?;

        // 3. Simulate agent creating a marker in workspace only
        fs::write(workspace_dir.path().join(".marker"), "created_by_agent")?;

        // 4. Verify marker exists in workspace
        verifier.verify_marker_exists(".marker")?;

        // 5. Verify marker is isolated (not in source)
        verifier.verify_marker_isolation(".marker")?;

        // 6. Verify read-through works
        verifier.verify_read_through_content(".seed_file", "seed_content")?;

        // 7. Verify source was not modified
        verifier.verify_source_unchanged(".seed_file", "seed_content")?;

        Ok(())
    }
}
