// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sync-fence helpers and validation for fleet E2E tests.
//!
//! This module provides utilities for testing sync-fence behavior in fleet orchestration.
//! The sync-fence ensures that all file changes are propagated from the leader to all
//! followers before command execution proceeds.
//!
//! # Overview
//!
//! The sync-fence is a critical coordination point in fleet orchestration:
//! 1. Leader creates/modifies files in the workspace
//! 2. Leader triggers sync-fence (Mutagen flush)
//! 3. Sync-fence waits for all followers to receive the files
//! 4. Only after sync completes does leader execute `ah agent followers run`
//!
//! # Mock Implementation
//!
//! Since real Mutagen integration requires infrastructure setup, this module provides
//! mock/stub implementations that validate the sync-fence protocol and can be replaced
//! with real Mutagen integration later.
//!
//! # References
//!
//! - Multi-OS Testing spec: `specs/Public/Multi-OS-Testing.status.md` (M13.2)
//! - Fenced sync: `crates/ah-mutagen-sync/src/fenced_sync.rs`

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ============================================================================
// Sync-Fence Result Types
// ============================================================================

/// Result of a sync-fence operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncFenceResult {
    /// Whether the sync-fence completed successfully.
    pub success: bool,
    /// Duration of the sync-fence operation.
    pub duration: Duration,
    /// Snapshot ID (if snapshots were enabled).
    pub snapshot_id: Option<String>,
    /// Per-follower sync status.
    pub follower_status: HashMap<String, FollowerSyncStatus>,
    /// Error message if the sync-fence failed.
    pub error: Option<String>,
}

impl SyncFenceResult {
    /// Create a successful sync-fence result.
    pub fn success(duration: Duration) -> Self {
        Self {
            success: true,
            duration,
            snapshot_id: None,
            follower_status: HashMap::new(),
            error: None,
        }
    }

    /// Create a failed sync-fence result.
    pub fn failure(duration: Duration, error: impl Into<String>) -> Self {
        Self {
            success: false,
            duration,
            snapshot_id: None,
            follower_status: HashMap::new(),
            error: Some(error.into()),
        }
    }

    /// Add a snapshot ID to the result.
    pub fn with_snapshot_id(mut self, id: impl Into<String>) -> Self {
        self.snapshot_id = Some(id.into());
        self
    }

    /// Add a follower status to the result.
    pub fn with_follower_status(
        mut self,
        name: impl Into<String>,
        status: FollowerSyncStatus,
    ) -> Self {
        self.follower_status.insert(name.into(), status);
        self
    }

    /// Check if all followers synced successfully.
    pub fn all_followers_synced(&self) -> bool {
        self.success && self.follower_status.values().all(|s| s.synced)
    }
}

/// Sync status for a single follower.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowerSyncStatus {
    /// Whether the follower received all files.
    pub synced: bool,
    /// Number of files synced to this follower.
    pub files_synced: usize,
    /// Sync duration for this follower.
    pub sync_duration: Duration,
    /// Error message if sync failed.
    pub error: Option<String>,
}

impl FollowerSyncStatus {
    /// Create a successful follower sync status.
    pub fn success(files_synced: usize, duration: Duration) -> Self {
        Self {
            synced: true,
            files_synced,
            sync_duration: duration,
            error: None,
        }
    }

    /// Create a failed follower sync status.
    pub fn failure(error: impl Into<String>, duration: Duration) -> Self {
        Self {
            synced: false,
            files_synced: 0,
            sync_duration: duration,
            error: Some(error.into()),
        }
    }
}

// ============================================================================
// Sync-Fence Error Types
// ============================================================================

/// Errors that can occur during sync-fence operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SyncFenceError {
    /// Sync-fence operation timed out.
    Timeout {
        /// How long we waited before timing out.
        elapsed: Duration,
        /// The configured timeout.
        timeout: Duration,
        /// Followers that had not yet synced.
        pending_followers: Vec<String>,
    },
    /// One or more followers failed to sync.
    FollowerSyncFailed {
        /// Followers that failed to sync.
        failed_followers: Vec<String>,
        /// Detailed error messages per follower.
        errors: HashMap<String, String>,
    },
    /// Mutagen project error.
    MutagenError {
        /// Error message from Mutagen.
        message: String,
    },
    /// No followers available for sync.
    NoFollowers,
    /// Workspace path does not exist.
    WorkspaceNotFound {
        /// The path that was not found.
        path: PathBuf,
    },
}

impl std::fmt::Display for SyncFenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout {
                elapsed,
                timeout,
                pending_followers,
            } => {
                write!(
                    f,
                    "Sync-fence timed out after {:?} (timeout: {:?}). Pending followers: {:?}",
                    elapsed, timeout, pending_followers
                )
            }
            Self::FollowerSyncFailed {
                failed_followers,
                errors,
            } => {
                write!(
                    f,
                    "Sync-fence failed for {} follower(s): {}. Errors: {:?}",
                    failed_followers.len(),
                    failed_followers.join(", "),
                    errors
                )
            }
            Self::MutagenError { message } => {
                write!(f, "Mutagen error: {}", message)
            }
            Self::NoFollowers => {
                write!(f, "No followers available for sync-fence")
            }
            Self::WorkspaceNotFound { path } => {
                write!(f, "Workspace path not found: {}", path.display())
            }
        }
    }
}

impl std::error::Error for SyncFenceError {}

// ============================================================================
// Mock Sync-Fence Provider
// ============================================================================

/// Mock sync-fence provider for testing.
///
/// This provider simulates Mutagen sync behavior for deterministic testing.
/// It tracks which files should be synced and validates that the sync-fence
/// protocol is followed correctly.
///
/// # Example
///
/// ```
/// use fleet_e2e::sync_fence::{MockSyncFenceProvider, SyncBehavior};
/// use std::time::Duration;
///
/// let mut provider = MockSyncFenceProvider::new();
///
/// // Configure expected sync behavior
/// provider.expect_sync_success("linux-1", 5, Duration::from_millis(100));
/// provider.expect_sync_success("macos-1", 5, Duration::from_millis(150));
///
/// // Execute sync-fence
/// let result = provider.execute_sync_fence(Duration::from_secs(5));
/// assert!(result.success);
/// ```
#[derive(Debug, Clone)]
pub struct MockSyncFenceProvider {
    /// Expected sync behaviors per follower.
    expected_behaviors: Arc<Mutex<HashMap<String, SyncBehavior>>>,
    /// Files that should be synced.
    files_to_sync: Arc<Mutex<Vec<PathBuf>>>,
    /// Whether sync-fence has been triggered.
    fence_triggered: Arc<Mutex<bool>>,
    /// Sync history for verification.
    sync_history: Arc<Mutex<Vec<SyncEvent>>>,
    /// Simulated workspace path.
    workspace_path: PathBuf,
}

/// Sync behavior configuration for a follower.
#[derive(Debug, Clone)]
pub struct SyncBehavior {
    /// Whether the sync should succeed.
    pub should_succeed: bool,
    /// Number of files to sync (if successful).
    pub files_count: usize,
    /// Simulated sync duration.
    pub sync_duration: Duration,
    /// Error message (if sync should fail).
    pub error_message: Option<String>,
    /// Delay before starting sync (for testing timeouts).
    pub delay: Duration,
}

impl SyncBehavior {
    /// Create a successful sync behavior.
    pub fn success(files_count: usize, sync_duration: Duration) -> Self {
        Self {
            should_succeed: true,
            files_count,
            sync_duration,
            error_message: None,
            delay: Duration::ZERO,
        }
    }

    /// Create a failed sync behavior.
    pub fn failure(error: impl Into<String>) -> Self {
        Self {
            should_succeed: false,
            files_count: 0,
            sync_duration: Duration::ZERO,
            error_message: Some(error.into()),
            delay: Duration::ZERO,
        }
    }

    /// Add a delay before sync starts (for testing timeouts).
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

/// Record of a sync event for verification.
#[derive(Debug, Clone)]
pub struct SyncEvent {
    /// Follower name.
    pub follower: String,
    /// Whether sync succeeded.
    pub success: bool,
    /// When the sync started.
    pub started_at: Instant,
    /// When the sync completed.
    pub completed_at: Instant,
    /// Files that were synced.
    pub files: Vec<PathBuf>,
}

impl MockSyncFenceProvider {
    /// Create a new mock sync-fence provider.
    pub fn new() -> Self {
        Self {
            expected_behaviors: Arc::new(Mutex::new(HashMap::new())),
            files_to_sync: Arc::new(Mutex::new(Vec::new())),
            fence_triggered: Arc::new(Mutex::new(false)),
            sync_history: Arc::new(Mutex::new(Vec::new())),
            workspace_path: PathBuf::from("/tmp/mock-workspace"),
        }
    }

    /// Create a provider with a specific workspace path.
    pub fn with_workspace_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.workspace_path = path.into();
        self
    }

    /// Configure expected sync behavior for a follower.
    pub fn expect_sync(&mut self, follower: impl Into<String>, behavior: SyncBehavior) {
        let mut behaviors = self.expected_behaviors.lock().unwrap();
        behaviors.insert(follower.into(), behavior);
    }

    /// Configure a successful sync for a follower.
    pub fn expect_sync_success(
        &mut self,
        follower: impl Into<String>,
        files_count: usize,
        sync_duration: Duration,
    ) {
        self.expect_sync(follower, SyncBehavior::success(files_count, sync_duration));
    }

    /// Configure a failed sync for a follower.
    pub fn expect_sync_failure(&mut self, follower: impl Into<String>, error: impl Into<String>) {
        self.expect_sync(follower, SyncBehavior::failure(error));
    }

    /// Configure a delayed sync for a follower (for timeout testing).
    pub fn expect_sync_delayed(
        &mut self,
        follower: impl Into<String>,
        delay: Duration,
        files_count: usize,
    ) {
        let behavior =
            SyncBehavior::success(files_count, Duration::from_millis(10)).with_delay(delay);
        self.expect_sync(follower, behavior);
    }

    /// Register files that should be synced.
    pub fn register_files(&mut self, files: Vec<PathBuf>) {
        let mut registered = self.files_to_sync.lock().unwrap();
        registered.extend(files);
    }

    /// Register a single file that should be synced.
    pub fn register_file(&mut self, path: impl Into<PathBuf>) {
        let mut registered = self.files_to_sync.lock().unwrap();
        registered.push(path.into());
    }

    /// Execute the sync-fence operation.
    ///
    /// This simulates the Mutagen flush operation, waiting for all followers
    /// to receive the registered files.
    pub fn execute_sync_fence(&self, timeout: Duration) -> SyncFenceResult {
        let start = Instant::now();

        // Mark fence as triggered
        {
            let mut triggered = self.fence_triggered.lock().unwrap();
            *triggered = true;
        }

        let behaviors = self.expected_behaviors.lock().unwrap().clone();
        let files_to_sync = self.files_to_sync.lock().unwrap().clone();

        if behaviors.is_empty() {
            return SyncFenceResult::failure(
                start.elapsed(),
                "No followers configured for sync-fence",
            );
        }

        let mut result = SyncFenceResult::success(Duration::ZERO);
        let mut any_failed = false;

        for (follower, behavior) in behaviors {
            let elapsed = start.elapsed();

            // Check if we've exceeded the timeout
            if elapsed >= timeout {
                result.success = false;
                result.error = Some(format!(
                    "Sync-fence timed out after {:?} (timeout: {:?})",
                    elapsed, timeout
                ));
                return result;
            }

            // Simulate delay if configured
            if !behavior.delay.is_zero() {
                // In mock mode, we just check if the delay would exceed timeout
                if elapsed + behavior.delay >= timeout {
                    result = result.with_follower_status(
                        &follower,
                        FollowerSyncStatus::failure(
                            format!("Sync would timeout (delay: {:?})", behavior.delay),
                            behavior.delay,
                        ),
                    );
                    any_failed = true;
                    continue;
                }
            }

            // Record sync event
            let event_start = Instant::now();

            if behavior.should_succeed {
                let status =
                    FollowerSyncStatus::success(behavior.files_count, behavior.sync_duration);
                result = result.with_follower_status(&follower, status);

                // Record in history
                let mut history = self.sync_history.lock().unwrap();
                history.push(SyncEvent {
                    follower: follower.clone(),
                    success: true,
                    started_at: event_start,
                    completed_at: Instant::now(),
                    files: files_to_sync.clone(),
                });
            } else {
                let error_msg =
                    behavior.error_message.clone().unwrap_or_else(|| "Sync failed".to_string());
                let status = FollowerSyncStatus::failure(&error_msg, behavior.sync_duration);
                result = result.with_follower_status(&follower, status);
                any_failed = true;

                // Record in history
                let mut history = self.sync_history.lock().unwrap();
                history.push(SyncEvent {
                    follower: follower.clone(),
                    success: false,
                    started_at: event_start,
                    completed_at: Instant::now(),
                    files: vec![],
                });
            }
        }

        result.duration = start.elapsed();

        if any_failed {
            result.success = false;
            if result.error.is_none() {
                let failed: Vec<_> = result
                    .follower_status
                    .iter()
                    .filter(|(_, s)| !s.synced)
                    .map(|(n, _)| n.clone())
                    .collect();
                result.error = Some(format!(
                    "Sync-fence failed for follower(s): {}",
                    failed.join(", ")
                ));
            }
        }

        result
    }

    /// Execute sync-fence asynchronously (for use with tokio).
    pub async fn execute_sync_fence_async(&self, timeout: Duration) -> SyncFenceResult {
        // In the mock implementation, we just call the sync version
        // A real implementation would use async I/O
        self.execute_sync_fence(timeout)
    }

    /// Check if the sync-fence has been triggered.
    pub fn was_fence_triggered(&self) -> bool {
        *self.fence_triggered.lock().unwrap()
    }

    /// Get the sync history for verification.
    pub fn sync_history(&self) -> Vec<SyncEvent> {
        self.sync_history.lock().unwrap().clone()
    }

    /// Get the registered files.
    pub fn registered_files(&self) -> Vec<PathBuf> {
        self.files_to_sync.lock().unwrap().clone()
    }

    /// Reset the provider state.
    pub fn reset(&mut self) {
        *self.fence_triggered.lock().unwrap() = false;
        self.sync_history.lock().unwrap().clear();
        self.files_to_sync.lock().unwrap().clear();
        self.expected_behaviors.lock().unwrap().clear();
    }

    /// Verify that all expected syncs occurred.
    pub fn verify(&self) -> Result<()> {
        let behaviors = self.expected_behaviors.lock().unwrap();
        let history = self.sync_history.lock().unwrap();

        for (follower, _) in behaviors.iter() {
            let synced = history.iter().any(|e| e.follower == *follower);
            if !synced {
                anyhow::bail!(
                    "Expected sync for follower '{}' but it was not synced",
                    follower
                );
            }
        }

        Ok(())
    }
}

impl Default for MockSyncFenceProvider {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Sync-Fence Validation Helpers
// ============================================================================

/// Validates that files exist on a follower after sync-fence.
///
/// This helper is used in tests to verify that the sync-fence correctly
/// propagated files from the leader to followers.
pub struct SyncFenceValidator {
    /// Expected files on each follower.
    expected_files: HashMap<String, Vec<ExpectedFile>>,
}

/// Expected file on a follower.
#[derive(Debug, Clone)]
pub struct ExpectedFile {
    /// Relative path within the workspace.
    pub path: PathBuf,
    /// Expected content (if verifying content).
    pub expected_content: Option<String>,
    /// Whether the file should exist.
    pub should_exist: bool,
}

impl ExpectedFile {
    /// Create an expected file that should exist.
    pub fn exists(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            expected_content: None,
            should_exist: true,
        }
    }

    /// Create an expected file with specific content.
    pub fn with_content(path: impl Into<PathBuf>, content: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            expected_content: Some(content.into()),
            should_exist: true,
        }
    }

    /// Create an expected file that should NOT exist.
    pub fn not_exists(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            expected_content: None,
            should_exist: false,
        }
    }
}

impl SyncFenceValidator {
    /// Create a new validator.
    pub fn new() -> Self {
        Self {
            expected_files: HashMap::new(),
        }
    }

    /// Add expected files for a follower.
    pub fn expect_on_follower(
        mut self,
        follower: impl Into<String>,
        files: Vec<ExpectedFile>,
    ) -> Self {
        self.expected_files.insert(follower.into(), files);
        self
    }

    /// Add a single expected file for a follower.
    pub fn expect_file_on_follower(
        mut self,
        follower: impl Into<String>,
        file: ExpectedFile,
    ) -> Self {
        let follower = follower.into();
        self.expected_files.entry(follower).or_default().push(file);
        self
    }

    /// Validate files on a follower's workspace.
    ///
    /// # Arguments
    ///
    /// * `follower` - The follower name
    /// * `workspace_path` - The path to the follower's workspace
    ///
    /// # Returns
    ///
    /// A vector of validation errors (empty if all files match).
    pub fn validate_follower(
        &self,
        follower: &str,
        workspace_path: &Path,
    ) -> Vec<FileValidationError> {
        let mut errors = Vec::new();

        let expected = match self.expected_files.get(follower) {
            Some(files) => files,
            None => return errors, // No expectations for this follower
        };

        for file in expected {
            let full_path = workspace_path.join(&file.path);

            if file.should_exist {
                if !full_path.exists() {
                    errors.push(FileValidationError::FileMissing {
                        follower: follower.to_string(),
                        path: file.path.clone(),
                    });
                } else if let Some(ref expected_content) = file.expected_content {
                    match std::fs::read_to_string(&full_path) {
                        Ok(actual) => {
                            if actual != *expected_content {
                                errors.push(FileValidationError::ContentMismatch {
                                    follower: follower.to_string(),
                                    path: file.path.clone(),
                                    expected: expected_content.clone(),
                                    actual,
                                });
                            }
                        }
                        Err(e) => {
                            errors.push(FileValidationError::ReadError {
                                follower: follower.to_string(),
                                path: file.path.clone(),
                                error: e.to_string(),
                            });
                        }
                    }
                }
            } else if full_path.exists() {
                errors.push(FileValidationError::UnexpectedFile {
                    follower: follower.to_string(),
                    path: file.path.clone(),
                });
            }
        }

        errors
    }

    /// Validate files on all followers.
    ///
    /// # Arguments
    ///
    /// * `workspace_paths` - Map of follower name to workspace path
    ///
    /// # Returns
    ///
    /// A map of follower name to validation errors.
    pub fn validate_all(
        &self,
        workspace_paths: &HashMap<String, PathBuf>,
    ) -> HashMap<String, Vec<FileValidationError>> {
        let mut all_errors = HashMap::new();

        for (follower, path) in workspace_paths {
            let errors = self.validate_follower(follower, path);
            if !errors.is_empty() {
                all_errors.insert(follower.clone(), errors);
            }
        }

        all_errors
    }
}

impl Default for SyncFenceValidator {
    fn default() -> Self {
        Self::new()
    }
}

/// File validation error.
#[derive(Debug, Clone)]
pub enum FileValidationError {
    /// Expected file is missing.
    FileMissing {
        /// Follower name.
        follower: String,
        /// Expected file path.
        path: PathBuf,
    },
    /// File content does not match.
    ContentMismatch {
        /// Follower name.
        follower: String,
        /// File path.
        path: PathBuf,
        /// Expected content.
        expected: String,
        /// Actual content.
        actual: String,
    },
    /// Could not read file.
    ReadError {
        /// Follower name.
        follower: String,
        /// File path.
        path: PathBuf,
        /// Error message.
        error: String,
    },
    /// File exists but should not.
    UnexpectedFile {
        /// Follower name.
        follower: String,
        /// File path.
        path: PathBuf,
    },
}

impl std::fmt::Display for FileValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FileMissing { follower, path } => {
                write!(f, "File missing on {}: {}", follower, path.display())
            }
            Self::ContentMismatch {
                follower,
                path,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "Content mismatch on {} at {}: expected '{}', got '{}'",
                    follower,
                    path.display(),
                    expected,
                    actual
                )
            }
            Self::ReadError {
                follower,
                path,
                error,
            } => {
                write!(
                    f,
                    "Read error on {} at {}: {}",
                    follower,
                    path.display(),
                    error
                )
            }
            Self::UnexpectedFile { follower, path } => {
                write!(f, "Unexpected file on {}: {}", follower, path.display())
            }
        }
    }
}

// ============================================================================
// Convenience Functions
// ============================================================================

/// Create a mock sync-fence provider with default success behavior for multiple followers.
pub fn mock_sync_fence_all_success(
    followers: Vec<&str>,
    files_per_follower: usize,
) -> MockSyncFenceProvider {
    let mut provider = MockSyncFenceProvider::new();
    for follower in followers {
        provider.expect_sync_success(follower, files_per_follower, Duration::from_millis(50));
    }
    provider
}

/// Create a validator that expects the same files on all followers.
pub fn validate_same_files_on_followers(
    followers: Vec<&str>,
    files: Vec<ExpectedFile>,
) -> SyncFenceValidator {
    let mut validator = SyncFenceValidator::new();
    for follower in followers {
        validator = validator.expect_on_follower(follower, files.clone());
    }
    validator
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sync_fence_result_success() {
        let result = SyncFenceResult::success(Duration::from_millis(100));
        assert!(result.success);
        assert!(result.error.is_none());
    }

    #[test]
    fn test_sync_fence_result_failure() {
        let result = SyncFenceResult::failure(Duration::from_millis(100), "Test error");
        assert!(!result.success);
        assert_eq!(result.error, Some("Test error".to_string()));
    }

    #[test]
    fn test_follower_sync_status_success() {
        let status = FollowerSyncStatus::success(5, Duration::from_millis(50));
        assert!(status.synced);
        assert_eq!(status.files_synced, 5);
        assert!(status.error.is_none());
    }

    #[test]
    fn test_follower_sync_status_failure() {
        let status = FollowerSyncStatus::failure("Connection lost", Duration::from_millis(50));
        assert!(!status.synced);
        assert_eq!(status.error, Some("Connection lost".to_string()));
    }

    #[test]
    fn test_mock_sync_fence_provider_success() {
        let mut provider = MockSyncFenceProvider::new();
        provider.expect_sync_success("linux-1", 5, Duration::from_millis(50));
        provider.expect_sync_success("macos-1", 5, Duration::from_millis(50));

        let result = provider.execute_sync_fence(Duration::from_secs(5));

        assert!(result.success);
        assert!(result.all_followers_synced());
        assert_eq!(result.follower_status.len(), 2);
        assert!(provider.was_fence_triggered());
    }

    #[test]
    fn test_mock_sync_fence_provider_failure() {
        let mut provider = MockSyncFenceProvider::new();
        provider.expect_sync_success("linux-1", 5, Duration::from_millis(50));
        provider.expect_sync_failure("macos-1", "Connection refused");

        let result = provider.execute_sync_fence(Duration::from_secs(5));

        assert!(!result.success);
        assert!(!result.all_followers_synced());
        assert!(result.error.is_some());
    }

    #[test]
    fn test_mock_sync_fence_provider_timeout() {
        let mut provider = MockSyncFenceProvider::new();
        provider.expect_sync_delayed("linux-1", Duration::from_secs(10), 5);

        // Use a very short timeout
        let result = provider.execute_sync_fence(Duration::from_millis(1));

        assert!(!result.success);
    }

    #[test]
    fn test_mock_sync_fence_no_followers() {
        let provider = MockSyncFenceProvider::new();
        let result = provider.execute_sync_fence(Duration::from_secs(5));

        assert!(!result.success);
        assert!(result.error.is_some());
    }

    #[test]
    fn test_sync_fence_validator() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace = temp_dir.path();

        // Create a test file
        std::fs::write(workspace.join("test.txt"), "hello").unwrap();

        let validator = SyncFenceValidator::new()
            .expect_file_on_follower("linux-1", ExpectedFile::with_content("test.txt", "hello"))
            .expect_file_on_follower("linux-1", ExpectedFile::not_exists("missing.txt"));

        let errors = validator.validate_follower("linux-1", workspace);
        assert!(errors.is_empty(), "Expected no errors, got: {:?}", errors);
    }

    #[test]
    fn test_sync_fence_validator_missing_file() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace = temp_dir.path();

        let validator = SyncFenceValidator::new()
            .expect_file_on_follower("linux-1", ExpectedFile::exists("does-not-exist.txt"));

        let errors = validator.validate_follower("linux-1", workspace);
        assert_eq!(errors.len(), 1);
        assert!(matches!(errors[0], FileValidationError::FileMissing { .. }));
    }

    #[test]
    fn test_sync_fence_validator_content_mismatch() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace = temp_dir.path();

        std::fs::write(workspace.join("test.txt"), "actual content").unwrap();

        let validator = SyncFenceValidator::new().expect_file_on_follower(
            "linux-1",
            ExpectedFile::with_content("test.txt", "expected content"),
        );

        let errors = validator.validate_follower("linux-1", workspace);
        assert_eq!(errors.len(), 1);
        assert!(matches!(
            errors[0],
            FileValidationError::ContentMismatch { .. }
        ));
    }

    #[test]
    fn test_sync_fence_error_display() {
        let error = SyncFenceError::Timeout {
            elapsed: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
            pending_followers: vec!["linux-1".to_string()],
        };
        let display = error.to_string();
        assert!(display.contains("timed out"));
        assert!(display.contains("linux-1"));
    }

    #[test]
    fn test_mock_sync_fence_all_success_helper() {
        let provider = mock_sync_fence_all_success(vec!["linux-1", "macos-1"], 5);
        let result = provider.execute_sync_fence(Duration::from_secs(5));
        assert!(result.success);
    }
}
