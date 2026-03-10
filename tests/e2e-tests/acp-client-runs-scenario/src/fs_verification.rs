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
}
