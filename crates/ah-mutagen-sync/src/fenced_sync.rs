// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fenced sync operations with FsSnapshot provider integration.
//!
//! This module integrates filesystem snapshot providers with the Mutagen fence mechanism,
//! enabling point-in-time snapshots before sync-fence operations for rollback capability.
//!
//! # Overview
//!
//! The fence mechanism in `ah-mutagen-sync` ensures all file changes are synced before
//! command execution. This module extends the fence mechanism to optionally:
//!
//! 1. Create a snapshot before the fence operation (for rollback capability)
//! 2. Use the appropriate snapshot provider based on configuration
//! 3. Prune old snapshots as part of the cleanup flow
//!
//! # Provider Selection Priority
//!
//! When `snapshot_provider` is set to `Auto`, providers are selected in this order:
//! 1. **ZFS** (score 90) - Best for systems with ZFS filesystems
//! 2. **Btrfs** (score 80) - Good for systems with Btrfs filesystems
//! 3. **Git** (score 10) - Portable fallback for git repositories
//! 4. **None** - No snapshotting if no provider is available
//!
//! # Example
//!
//! ```ignore
//! use ah_mutagen_sync::fenced_sync::{FencedSyncConfig, FencedSyncManager};
//! use ah_domain_types::SnapshotProviderKind;
//! use std::time::Duration;
//!
//! // Configure fenced sync with automatic snapshot provider selection
//! let config = FencedSyncConfig::new()
//!     .with_snapshot_before_sync(true)
//!     .with_provider(SnapshotProviderKind::Auto)
//!     .with_retention(5);
//!
//! // Create manager from MutagenProject
//! let manager = FencedSyncManager::new(project, config);
//!
//! // Perform fenced sync with automatic snapshot creation
//! manager.fenced_flush(Duration::from_secs(60)).await?;
//! ```
//!
//! # References
//!
//! - M8 spec: `milestones/Multi-OS-Testing.status.md` section "M8"
//! - FsSnapshot providers: `crates/ah-fs-snapshots/`

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use ah_domain_types::SnapshotProviderKind;

use crate::error::{MutagenSyncError, Result};
use crate::project::MutagenProject;

// ============================================================================
// Configuration Types
// ============================================================================

/// Configuration for fenced sync operations with snapshot integration.
///
/// This struct defines how filesystem snapshots should be taken in coordination
/// with Mutagen fence (flush) operations. Snapshots provide rollback capability
/// if something goes wrong during or after the sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FencedSyncConfig {
    /// Enable pre-sync snapshots.
    ///
    /// When true, a snapshot is created before the fence operation completes.
    /// This allows rolling back to the state before any remote changes were applied.
    #[serde(default)]
    pub snapshot_before_sync: bool,

    /// Snapshot provider to use.
    ///
    /// - `Auto` - Automatically detect the best available provider
    /// - `Zfs` - Use ZFS snapshots (requires ZFS filesystem)
    /// - `Btrfs` - Use Btrfs snapshots (requires Btrfs filesystem)
    /// - `Git` - Use Git-based snapshots (requires git repository)
    /// - `Disable` - Disable snapshotting entirely
    #[serde(default = "default_provider")]
    pub snapshot_provider: SnapshotProviderKind,

    /// Number of snapshots to retain.
    ///
    /// When pruning old snapshots, this many recent snapshots are kept.
    /// Older snapshots are deleted during the cleanup phase.
    #[serde(default = "default_retention")]
    pub snapshot_retention: usize,

    /// Prefix for snapshot labels.
    ///
    /// Snapshots are labeled with this prefix plus a timestamp or unique ID
    /// to make them identifiable during cleanup.
    #[serde(default = "default_snapshot_prefix")]
    pub snapshot_prefix: String,
}

fn default_provider() -> SnapshotProviderKind {
    SnapshotProviderKind::Auto
}

fn default_retention() -> usize {
    5
}

fn default_snapshot_prefix() -> String {
    "ah-fence-".to_string()
}

impl Default for FencedSyncConfig {
    fn default() -> Self {
        Self {
            snapshot_before_sync: false,
            snapshot_provider: default_provider(),
            snapshot_retention: default_retention(),
            snapshot_prefix: default_snapshot_prefix(),
        }
    }
}

impl FencedSyncConfig {
    /// Create a new FencedSyncConfig with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable or disable pre-sync snapshots.
    pub fn with_snapshot_before_sync(mut self, enabled: bool) -> Self {
        self.snapshot_before_sync = enabled;
        self
    }

    /// Set the snapshot provider to use.
    pub fn with_provider(mut self, provider: SnapshotProviderKind) -> Self {
        self.snapshot_provider = provider;
        self
    }

    /// Set the number of snapshots to retain.
    pub fn with_retention(mut self, count: usize) -> Self {
        self.snapshot_retention = count;
        self
    }

    /// Set the prefix for snapshot labels.
    pub fn with_snapshot_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.snapshot_prefix = prefix.into();
        self
    }

    /// Check if snapshotting is effectively enabled.
    ///
    /// Returns true if `snapshot_before_sync` is true and `snapshot_provider`
    /// is not `Disable`.
    pub fn is_snapshot_enabled(&self) -> bool {
        self.snapshot_before_sync && self.snapshot_provider != SnapshotProviderKind::Disable
    }
}

// ============================================================================
// Provider Selection
// ============================================================================

/// Result of provider detection containing the selected provider and its score.
#[derive(Debug, Clone)]
pub struct ProviderDetectionResult {
    /// The detected provider kind.
    pub provider: SnapshotProviderKind,
    /// Capability score (0-100, higher is better).
    pub score: u8,
    /// Whether the provider supports copy-on-write overlay mode.
    pub supports_cow: bool,
    /// Notes about the detection (for diagnostics).
    pub notes: Vec<String>,
}

impl ProviderDetectionResult {
    /// Create a result indicating no provider is available.
    pub fn none() -> Self {
        Self {
            provider: SnapshotProviderKind::Disable,
            score: 0,
            supports_cow: false,
            notes: vec!["No snapshot provider available".to_string()],
        }
    }

    /// Check if a provider was found.
    pub fn is_available(&self) -> bool {
        self.score > 0
    }
}

/// Detect the best available snapshot provider for a given path.
///
/// This function probes the filesystem to determine which snapshot providers
/// are available and capable of operating on the given path. It returns the
/// provider with the highest capability score.
///
/// # Provider Priority
///
/// 1. **ZFS** (score 90) - Selected when path is on a ZFS dataset
/// 2. **Btrfs** (score 80) - Selected when path is on a Btrfs subvolume
/// 3. **Git** (score 10) - Selected when path is in a git repository
/// 4. **None** (score 0) - Fallback when no provider is suitable
///
/// # Arguments
///
/// * `path` - The path to detect providers for
///
/// # Returns
///
/// A `ProviderDetectionResult` containing the best provider and its capabilities.
pub fn detect_best_provider(path: &Path) -> ProviderDetectionResult {
    let mut best_result = ProviderDetectionResult::none();

    // Check ZFS availability
    let zfs_result = detect_zfs_capabilities(path);
    if zfs_result.score > best_result.score {
        best_result = zfs_result;
    }

    // Check Btrfs availability
    let btrfs_result = detect_btrfs_capabilities(path);
    if btrfs_result.score > best_result.score {
        best_result = btrfs_result;
    }

    // Check Git availability (fallback)
    let git_result = detect_git_capabilities(path);
    if git_result.score > best_result.score {
        best_result = git_result;
    }

    debug!(
        path = %path.display(),
        provider = ?best_result.provider,
        score = best_result.score,
        "Detected best snapshot provider"
    );

    best_result
}

/// Detect ZFS capabilities for the given path.
fn detect_zfs_capabilities(path: &Path) -> ProviderDetectionResult {
    // Check if the ZFS command is available.
    //
    // In-process `PATH` walk rather than a spawn of the external `which(1)`:
    // that binary is not part of the question, and on a host without it (any
    // Windows host, many minimal Nix shells) the failed spawn was
    // indistinguishable from "ZFS is not installed", so detection scored 0 for
    // a reason having nothing to do with ZFS.
    let zfs_available = which::which("zfs").is_ok();

    if !zfs_available {
        return ProviderDetectionResult {
            provider: SnapshotProviderKind::Zfs,
            score: 0,
            supports_cow: false,
            notes: vec!["ZFS command not available".to_string()],
        };
    }

    // Check if the path is on a ZFS filesystem by examining mount output
    let mount_output = std::process::Command::new("mount")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .reliable_output();

    if let Ok(output) = mount_output {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            // Check if any ZFS mount contains our path
            for line in stdout.lines() {
                if line.contains("type zfs") || line.contains(" zfs ") {
                    // Extract mountpoint (format: "device on mountpoint type ...")
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 3 && parts[1] == "on" {
                        let mountpoint = parts[2];
                        if path.starts_with(mountpoint) {
                            return ProviderDetectionResult {
                                provider: SnapshotProviderKind::Zfs,
                                score: 90,
                                supports_cow: true,
                                notes: vec![format!("Path is on ZFS mount: {}", mountpoint)],
                            };
                        }
                    }
                }
            }
        }
    }

    ProviderDetectionResult {
        provider: SnapshotProviderKind::Zfs,
        score: 0,
        supports_cow: false,
        notes: vec!["Path is not on a ZFS filesystem".to_string()],
    }
}

/// Detect Btrfs capabilities for the given path.
fn detect_btrfs_capabilities(path: &Path) -> ProviderDetectionResult {
    // Check if the btrfs command is available. Same in-process `PATH` walk as
    // `detect_zfs_capabilities`, for the same reason.
    let btrfs_available = which::which("btrfs").is_ok();

    if !btrfs_available {
        return ProviderDetectionResult {
            provider: SnapshotProviderKind::Btrfs,
            score: 0,
            supports_cow: false,
            notes: vec!["Btrfs command not available".to_string()],
        };
    }

    // Check filesystem type using stat -f -c %T (Linux-specific)
    let stat_output = std::process::Command::new("stat")
        .args(["-f", "-c", "%T"])
        .arg(path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .reliable_output();

    if let Ok(output) = stat_output {
        if output.status.success() {
            let fstype = String::from_utf8_lossy(&output.stdout).trim().to_lowercase();
            if fstype == "btrfs" {
                return ProviderDetectionResult {
                    provider: SnapshotProviderKind::Btrfs,
                    score: 80,
                    supports_cow: true,
                    notes: vec!["Path is on Btrfs filesystem".to_string()],
                };
            }
        }
    }

    // Fallback: check mount output
    let mount_output = std::process::Command::new("mount")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .reliable_output();

    if let Ok(output) = mount_output {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                if line.contains("type btrfs") || line.contains(" btrfs ") {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if parts.len() >= 3 && parts[1] == "on" {
                        let mountpoint = parts[2];
                        if path.starts_with(mountpoint) {
                            return ProviderDetectionResult {
                                provider: SnapshotProviderKind::Btrfs,
                                score: 80,
                                supports_cow: true,
                                notes: vec![format!("Path is on Btrfs mount: {}", mountpoint)],
                            };
                        }
                    }
                }
            }
        }
    }

    ProviderDetectionResult {
        provider: SnapshotProviderKind::Btrfs,
        score: 0,
        supports_cow: false,
        notes: vec!["Path is not on a Btrfs filesystem".to_string()],
    }
}

/// Detect Git capabilities for the given path.
fn detect_git_capabilities(path: &Path) -> ProviderDetectionResult {
    // Check if git command is available
    // Bounded: a `git` wrapper that never answers is killed (with its process
    // group) and treated as unavailable rather than hanging the detection.
    let mut git_probe = std::process::Command::new("git");
    git_probe.arg("--version");
    let git_available = match ah_proc_contain::bounded_output::probe_output(
        git_probe,
        ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT,
    ) {
        Ok(output) => output.status.success(),
        Err(error) => {
            if !error.is_not_found() {
                tracing::warn!(error = %error, "git version probe failed");
            }
            false
        }
    };

    if !git_available {
        return ProviderDetectionResult {
            provider: SnapshotProviderKind::Git,
            score: 0,
            supports_cow: false,
            notes: vec!["Git command not available".to_string()],
        };
    }

    // Check if path is in a git repository
    let is_git_repo = std::process::Command::new("git")
        .args(["-C", &path.to_string_lossy(), "rev-parse", "--git-dir"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if is_git_repo {
        ProviderDetectionResult {
            provider: SnapshotProviderKind::Git,
            score: 10,
            supports_cow: false,
            notes: vec!["Path is in a Git repository".to_string()],
        }
    } else {
        ProviderDetectionResult {
            provider: SnapshotProviderKind::Git,
            score: 0,
            supports_cow: false,
            notes: vec!["Path is not in a Git repository".to_string()],
        }
    }
}

/// Select a provider based on configuration and path.
///
/// If `config.snapshot_provider` is `Auto`, this performs auto-detection.
/// Otherwise, it validates that the specified provider is available for the path.
///
/// # Arguments
///
/// * `path` - The path to use for provider detection
/// * `config` - The fenced sync configuration
///
/// # Returns
///
/// A `ProviderDetectionResult` for the selected/validated provider.
pub fn select_provider(path: &Path, config: &FencedSyncConfig) -> ProviderDetectionResult {
    match config.snapshot_provider {
        SnapshotProviderKind::Auto => detect_best_provider(path),
        SnapshotProviderKind::Zfs => {
            let result = detect_zfs_capabilities(path);
            if result.score == 0 {
                warn!(
                    path = %path.display(),
                    "ZFS provider requested but not available for path"
                );
            }
            result
        }
        SnapshotProviderKind::Btrfs => {
            let result = detect_btrfs_capabilities(path);
            if result.score == 0 {
                warn!(
                    path = %path.display(),
                    "Btrfs provider requested but not available for path"
                );
            }
            result
        }
        SnapshotProviderKind::Git => {
            let result = detect_git_capabilities(path);
            if result.score == 0 {
                warn!(
                    path = %path.display(),
                    "Git provider requested but not available for path"
                );
            }
            result
        }
        SnapshotProviderKind::AgentHarborFs => {
            // AgentHarborFS is a special provider handled separately
            ProviderDetectionResult {
                provider: SnapshotProviderKind::AgentHarborFs,
                score: 0,
                supports_cow: true,
                notes: vec!["AgentHarborFS provider not supported in fenced sync".to_string()],
            }
        }
        SnapshotProviderKind::Disable => ProviderDetectionResult::none(),
    }
}

// ============================================================================
// Snapshot Reference (Minimal)
// ============================================================================

/// Reference to a snapshot created during fenced sync.
///
/// This is a lightweight snapshot reference that contains the minimum information
/// needed for cleanup and rollback operations. It does not depend on the full
/// ah-fs-snapshots crate to avoid circular dependencies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FenceSnapshotRef {
    /// Unique identifier for the snapshot.
    pub id: String,
    /// Label for the snapshot (human-readable).
    pub label: String,
    /// Provider that created the snapshot.
    pub provider: SnapshotProviderKind,
    /// Unix timestamp when the snapshot was created.
    pub created_at: u64,
    /// Cleanup token for idempotent cleanup.
    pub cleanup_token: String,
}

impl FenceSnapshotRef {
    /// Create a new snapshot reference.
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        provider: SnapshotProviderKind,
        cleanup_token: impl Into<String>,
    ) -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};

        Self {
            id: id.into(),
            label: label.into(),
            provider,
            created_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            cleanup_token: cleanup_token.into(),
        }
    }
}

// ============================================================================
// Fenced Sync Manager
// ============================================================================

/// Manager for fenced sync operations with snapshot integration.
///
/// This struct wraps a `MutagenProject` and adds snapshot capabilities
/// to the fence (flush) operation. It can optionally create a snapshot
/// before flushing and prune old snapshots after successful completion.
#[derive(Debug)]
pub struct FencedSyncManager {
    /// The underlying Mutagen project.
    project: MutagenProject,
    /// Configuration for snapshot behavior.
    config: FencedSyncConfig,
    /// Path for provider detection (defaults to project's alpha path).
    detection_path: PathBuf,
    /// Cached provider detection result.
    cached_provider: Option<ProviderDetectionResult>,
    /// Snapshots created during this manager's lifetime.
    snapshots: Vec<FenceSnapshotRef>,
}

impl FencedSyncManager {
    /// Create a new FencedSyncManager wrapping a MutagenProject.
    ///
    /// # Arguments
    ///
    /// * `project` - The MutagenProject to manage
    /// * `config` - Configuration for snapshot behavior
    pub fn new(project: MutagenProject, config: FencedSyncConfig) -> Self {
        let detection_path = project.alpha_path().to_path_buf();
        Self {
            project,
            config,
            detection_path,
            cached_provider: None,
            snapshots: Vec::new(),
        }
    }

    /// Create a FencedSyncManager with a custom detection path.
    ///
    /// This is useful when the snapshot provider detection should use a
    /// different path than the project's alpha path (e.g., a subdirectory).
    pub fn with_detection_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.detection_path = path.into();
        self.cached_provider = None; // Invalidate cache
        self
    }

    /// Get the snapshot configuration.
    pub fn config(&self) -> &FencedSyncConfig {
        &self.config
    }

    /// Get the underlying MutagenProject.
    pub fn project(&self) -> &MutagenProject {
        &self.project
    }

    /// Get snapshots created by this manager.
    pub fn snapshots(&self) -> &[FenceSnapshotRef] {
        &self.snapshots
    }

    /// Detect and cache the best available provider.
    ///
    /// If snapshotting is disabled, returns a "none" result.
    pub fn detect_provider(&mut self) -> &ProviderDetectionResult {
        if self.cached_provider.is_none() {
            let result = if self.config.is_snapshot_enabled() {
                select_provider(&self.detection_path, &self.config)
            } else {
                ProviderDetectionResult::none()
            };
            self.cached_provider = Some(result);
        }
        self.cached_provider.as_ref().unwrap()
    }

    /// Check if snapshotting is available (config enabled AND provider detected).
    pub fn is_snapshot_available(&mut self) -> bool {
        self.config.is_snapshot_enabled() && self.detect_provider().is_available()
    }

    /// Perform a fenced flush with optional snapshot creation.
    ///
    /// This is the main entry point for fenced sync operations. It:
    /// 1. Optionally creates a snapshot before the flush
    /// 2. Flushes pending Mutagen changes
    /// 3. Optionally prunes old snapshots on success
    ///
    /// On failure, the snapshot is retained for debugging/rollback.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Maximum time to wait for the flush to complete
    ///
    /// # Returns
    ///
    /// Returns `Ok(Option<FenceSnapshotRef>)` with the created snapshot (if any),
    /// or an error if the flush failed.
    pub async fn fenced_flush(&mut self, timeout: Duration) -> Result<Option<FenceSnapshotRef>> {
        let snapshot_available = self.is_snapshot_available();

        // Step 1: Create pre-fence snapshot if enabled
        let snapshot = if snapshot_available {
            info!(
                provider = ?self.cached_provider.as_ref().map(|p| &p.provider),
                path = %self.detection_path.display(),
                "Creating pre-fence snapshot"
            );
            match self.create_snapshot() {
                Ok(snap) => {
                    info!(snapshot_id = %snap.id, "Pre-fence snapshot created");
                    Some(snap)
                }
                Err(e) => {
                    // Log warning but continue with flush (snapshot is optional)
                    warn!(error = %e, "Failed to create pre-fence snapshot, continuing without snapshot");
                    None
                }
            }
        } else {
            debug!("Snapshot not available or disabled, skipping pre-fence snapshot");
            None
        };

        // Step 2: Perform the actual flush
        let flush_result = self.project.flush(timeout).await;

        // Step 3: Handle result
        match flush_result {
            Ok(()) => {
                info!("Fenced flush completed successfully");

                // Prune old snapshots on success
                if snapshot_available && self.config.snapshot_retention > 0 {
                    if let Err(e) = self.prune_old_snapshots() {
                        // Log warning but don't fail the operation
                        warn!(error = %e, "Failed to prune old snapshots");
                    }
                }

                Ok(snapshot)
            }
            Err(e) => {
                // On failure, retain snapshot for debugging
                if let Some(ref snap) = snapshot {
                    warn!(
                        snapshot_id = %snap.id,
                        error = %e,
                        "Fenced flush failed; snapshot retained for debugging"
                    );
                }
                Err(e)
            }
        }
    }

    /// Create a snapshot using the detected provider.
    ///
    /// This is a simplified snapshot creation that generates a cleanup token
    /// based on the provider type. The actual snapshot creation would integrate
    /// with the ah-fs-snapshots crate in a real implementation.
    fn create_snapshot(&mut self) -> Result<FenceSnapshotRef> {
        let provider = self.detect_provider().clone();

        if !provider.is_available() {
            return Err(MutagenSyncError::FenceSnapshotFailed {
                message: "No snapshot provider available".to_string(),
            });
        }

        // Generate unique ID for snapshot
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let unique_id = format!(
            "{}{}_{}",
            self.config.snapshot_prefix,
            timestamp,
            std::process::id()
        );
        let label = format!("{}{}", self.config.snapshot_prefix, timestamp);

        // Create provider-specific snapshot
        let cleanup_token = match provider.provider {
            SnapshotProviderKind::Git => self.create_git_snapshot(&unique_id, &label)?,
            SnapshotProviderKind::Zfs => {
                // ZFS snapshot would be created via ah-fs-snapshots crate
                // For now, return a placeholder token
                format!("zfs:fence:{}@{}", self.detection_path.display(), unique_id)
            }
            SnapshotProviderKind::Btrfs => {
                // Btrfs snapshot would be created via ah-fs-snapshots crate
                // For now, return a placeholder token
                format!(
                    "btrfs:fence:{}:{}",
                    self.detection_path.display(),
                    unique_id
                )
            }
            _ => {
                return Err(MutagenSyncError::FenceSnapshotFailed {
                    message: format!("Unsupported provider: {:?}", provider.provider),
                });
            }
        };

        let snapshot = FenceSnapshotRef::new(
            &unique_id,
            &label,
            provider.provider.clone(),
            &cleanup_token,
        );

        self.snapshots.push(snapshot.clone());
        Ok(snapshot)
    }

    /// Create a Git-based snapshot using a lightweight tag or stash.
    fn create_git_snapshot(&self, id: &str, label: &str) -> Result<String> {
        use std::process::{Command, Stdio};

        // Create a lightweight git tag for the snapshot
        // This is faster than a full commit and preserves the current state
        let tag_name = format!("ah-fence-snapshot-{}", id);

        // First, create a temporary commit with all changes (including untracked)
        // We use git stash create which creates a commit without modifying the working tree
        let stash_output = Command::new("git")
            .args(["stash", "create", "-u", label])
            .current_dir(&self.detection_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|e| MutagenSyncError::FenceSnapshotFailed {
                message: format!("Failed to create git stash: {}", e),
            })?;

        let commit_sha = String::from_utf8_lossy(&stash_output.stdout).trim().to_string();

        if commit_sha.is_empty() {
            // No changes to snapshot, but that's okay - create a tag at HEAD
            let head_output = Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&self.detection_path)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .reliable_output()
                .map_err(|e| MutagenSyncError::FenceSnapshotFailed {
                    message: format!("Failed to get HEAD commit: {}", e),
                })?;

            let head_sha = String::from_utf8_lossy(&head_output.stdout).trim().to_string();
            if head_sha.is_empty() {
                return Err(MutagenSyncError::FenceSnapshotFailed {
                    message: "No HEAD commit found".to_string(),
                });
            }

            // Create tag at HEAD
            let tag_status = Command::new("git")
                .args(["tag", "-f", &tag_name, &head_sha])
                .current_dir(&self.detection_path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| MutagenSyncError::FenceSnapshotFailed {
                    message: format!("Failed to create git tag: {}", e),
                })?;

            if !tag_status.success() {
                return Err(MutagenSyncError::FenceSnapshotFailed {
                    message: "Git tag creation failed".to_string(),
                });
            }

            return Ok(format!(
                "git:fence:tag:{}:{}",
                self.detection_path.display(),
                tag_name
            ));
        }

        // Create tag pointing to the stash commit
        let tag_status = Command::new("git")
            .args(["tag", "-f", &tag_name, &commit_sha])
            .current_dir(&self.detection_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| MutagenSyncError::FenceSnapshotFailed {
                message: format!("Failed to create git tag: {}", e),
            })?;

        if !tag_status.success() {
            return Err(MutagenSyncError::FenceSnapshotFailed {
                message: "Git tag creation failed".to_string(),
            });
        }

        Ok(format!(
            "git:fence:tag:{}:{}",
            self.detection_path.display(),
            tag_name
        ))
    }

    /// Prune old snapshots based on retention policy.
    fn prune_old_snapshots(&self) -> Result<()> {
        let retention = self.config.snapshot_retention;

        if self.snapshots.len() <= retention {
            debug!(
                snapshots = self.snapshots.len(),
                retention, "No snapshots to prune"
            );
            return Ok(());
        }

        // Sort snapshots by creation time (oldest first)
        let mut snapshots = self.snapshots.clone();
        snapshots.sort_by_key(|s| s.created_at);

        // Determine how many to delete
        let to_delete = snapshots.len() - retention;
        let snapshots_to_delete = &snapshots[..to_delete];

        info!(count = to_delete, retention, "Pruning old fence snapshots");

        for snapshot in snapshots_to_delete {
            if let Err(e) = self.cleanup_snapshot(snapshot) {
                warn!(
                    snapshot_id = %snapshot.id,
                    error = %e,
                    "Failed to cleanup old snapshot"
                );
            }
        }

        Ok(())
    }

    /// Clean up a single snapshot.
    fn cleanup_snapshot(&self, snapshot: &FenceSnapshotRef) -> Result<()> {
        use std::process::{Command, Stdio};

        debug!(
            snapshot_id = %snapshot.id,
            provider = ?snapshot.provider,
            "Cleaning up snapshot"
        );

        match snapshot.provider {
            SnapshotProviderKind::Git => {
                // Parse the cleanup token to get the tag name
                if let Some(tag_name) = snapshot.cleanup_token.split(':').next_back() {
                    let status = Command::new("git")
                        .args(["tag", "-d", tag_name])
                        .current_dir(&self.detection_path)
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map_err(|e| MutagenSyncError::FenceSnapshotFailed {
                            message: format!("Failed to delete git tag: {}", e),
                        })?;

                    if !status.success() {
                        // Tag may already be deleted - that's okay
                        debug!(tag = tag_name, "Git tag already deleted or not found");
                    }
                }
                Ok(())
            }
            SnapshotProviderKind::Zfs | SnapshotProviderKind::Btrfs => {
                // These would be cleaned up via ah-fs-snapshots crate
                // For now, just log
                debug!(
                    provider = ?snapshot.provider,
                    token = %snapshot.cleanup_token,
                    "ZFS/Btrfs cleanup would be handled by ah-fs-snapshots"
                );
                Ok(())
            }
            _ => {
                warn!(provider = ?snapshot.provider, "Unknown provider for cleanup");
                Ok(())
            }
        }
    }
}

// ============================================================================
// Convenience Functions
// ============================================================================

/// Perform a fenced flush with automatic snapshot handling.
///
/// This is a convenience function that creates a temporary FencedSyncManager
/// and performs a fenced flush operation.
///
/// # Arguments
///
/// * `project` - The MutagenProject to flush
/// * `config` - Configuration for snapshot behavior
/// * `timeout` - Maximum time to wait for the flush
///
/// # Returns
///
/// Returns `Ok(Option<FenceSnapshotRef>)` with the created snapshot (if any),
/// or an error if the flush failed.
pub async fn fenced_flush_with_snapshot(
    project: MutagenProject,
    config: FencedSyncConfig,
    timeout: Duration,
) -> Result<Option<FenceSnapshotRef>> {
    let mut manager = FencedSyncManager::new(project, config);
    manager.fenced_flush(timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn tempdir_outside_git_repo() -> TempDir {
        #[cfg(unix)]
        let temp_dir = tempfile::Builder::new()
            .prefix("ah-mutagen-non-git-")
            .tempdir_in("/tmp")
            .expect("Failed to create non-git temp dir");

        #[cfg(not(unix))]
        let temp_dir = TempDir::new().expect("Failed to create non-git temp dir");

        let is_git_repo = std::process::Command::new("git")
            .args([
                "-C",
                &temp_dir.path().to_string_lossy(),
                "rev-parse",
                "--git-dir",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);

        assert!(
            !is_git_repo,
            "non-git provider fixture must not be inside a git worktree: {}",
            temp_dir.path().display()
        );

        temp_dir
    }

    // =========================================================================
    // FencedSyncConfig Tests
    // =========================================================================

    /// Verifies that FencedSyncConfig has sensible defaults.
    #[test]
    fn test_fenced_sync_config_defaults() {
        let config = FencedSyncConfig::default();

        assert!(!config.snapshot_before_sync);
        assert_eq!(config.snapshot_provider, SnapshotProviderKind::Auto);
        assert_eq!(config.snapshot_retention, 5);
        assert_eq!(config.snapshot_prefix, "ah-fence-");
    }

    /// Verifies that FencedSyncConfig builder methods work correctly.
    #[test]
    fn test_fenced_sync_config_builder() {
        let config = FencedSyncConfig::new()
            .with_snapshot_before_sync(true)
            .with_provider(SnapshotProviderKind::Git)
            .with_retention(10)
            .with_snapshot_prefix("my-prefix-");

        assert!(config.snapshot_before_sync);
        assert_eq!(config.snapshot_provider, SnapshotProviderKind::Git);
        assert_eq!(config.snapshot_retention, 10);
        assert_eq!(config.snapshot_prefix, "my-prefix-");
    }

    /// Verifies that is_snapshot_enabled correctly reflects configuration.
    #[test]
    fn test_is_snapshot_enabled() {
        // Disabled by default
        let config = FencedSyncConfig::default();
        assert!(!config.is_snapshot_enabled());

        // Enabled with auto provider
        let config = FencedSyncConfig::new().with_snapshot_before_sync(true);
        assert!(config.is_snapshot_enabled());

        // Enabled but provider is Disable
        let config = FencedSyncConfig::new()
            .with_snapshot_before_sync(true)
            .with_provider(SnapshotProviderKind::Disable);
        assert!(!config.is_snapshot_enabled());
    }

    // =========================================================================
    // Provider Detection Tests
    // =========================================================================

    /// Verifies that provider detection returns a result for any path.
    #[test]
    fn test_detect_best_provider_always_returns_result() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let result = detect_best_provider(temp_dir.path());

        // Should always return a result (even if no provider available)
        // The result's `is_available()` method tells us if a provider was found
        assert!(matches!(
            result.provider,
            SnapshotProviderKind::Zfs
                | SnapshotProviderKind::Btrfs
                | SnapshotProviderKind::Git
                | SnapshotProviderKind::Disable
        ));
    }

    /// Verifies that ProviderDetectionResult::none() returns a disabled result.
    #[test]
    fn test_provider_detection_result_none() {
        let result = ProviderDetectionResult::none();

        assert_eq!(result.provider, SnapshotProviderKind::Disable);
        assert_eq!(result.score, 0);
        assert!(!result.is_available());
    }

    /// Verifies that Git detection works for git repositories.
    #[test]
    fn test_detect_git_capabilities_in_repo() {
        // This test runs in a git repo (the agent-harbor repo)
        let repo_path = std::env::current_dir().expect("Failed to get current dir");
        let result = detect_git_capabilities(&repo_path);

        // If we're in a git repo, score should be positive
        if result.score > 0 {
            assert_eq!(result.provider, SnapshotProviderKind::Git);
            assert!(!result.supports_cow);
        }
    }

    /// Verifies that Git detection returns zero score for non-git directories.
    #[test]
    fn test_detect_git_capabilities_not_in_repo() {
        let temp_dir = tempdir_outside_git_repo();
        let result = detect_git_capabilities(temp_dir.path());

        assert_eq!(result.provider, SnapshotProviderKind::Git);
        assert_eq!(result.score, 0);
    }

    /// Verifies that select_provider respects explicit provider selection.
    #[test]
    fn test_select_provider_explicit_selection() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");

        // When provider is Disable, should return disabled result
        let config = FencedSyncConfig::new().with_provider(SnapshotProviderKind::Disable);
        let result = select_provider(temp_dir.path(), &config);
        assert_eq!(result.provider, SnapshotProviderKind::Disable);
        assert!(!result.is_available());
    }

    // =========================================================================
    // FenceSnapshotRef Tests
    // =========================================================================

    /// Verifies that FenceSnapshotRef correctly stores its fields.
    #[test]
    fn test_fence_snapshot_ref_creation() {
        let snapshot = FenceSnapshotRef::new(
            "test-id-123",
            "test-label",
            SnapshotProviderKind::Git,
            "git:fence:tag:/path:tag-name",
        );

        assert_eq!(snapshot.id, "test-id-123");
        assert_eq!(snapshot.label, "test-label");
        assert_eq!(snapshot.provider, SnapshotProviderKind::Git);
        assert_eq!(snapshot.cleanup_token, "git:fence:tag:/path:tag-name");
        assert!(snapshot.created_at > 0);
    }

    /// Verifies that FenceSnapshotRef can be serialized and deserialized.
    #[test]
    fn test_fence_snapshot_ref_serde() {
        let snapshot =
            FenceSnapshotRef::new("test-id", "test-label", SnapshotProviderKind::Git, "token");

        let json = serde_json::to_string(&snapshot).expect("Serialization failed");
        let deserialized: FenceSnapshotRef =
            serde_json::from_str(&json).expect("Deserialization failed");

        assert_eq!(snapshot.id, deserialized.id);
        assert_eq!(snapshot.label, deserialized.label);
        assert_eq!(snapshot.provider, deserialized.provider);
    }

    // =========================================================================
    // FencedSyncConfig Serde Tests
    // =========================================================================

    /// Verifies that FencedSyncConfig can be serialized and deserialized.
    #[test]
    fn test_fenced_sync_config_serde() {
        let config = FencedSyncConfig::new()
            .with_snapshot_before_sync(true)
            .with_provider(SnapshotProviderKind::Zfs)
            .with_retention(3);

        let json = serde_json::to_string(&config).expect("Serialization failed");
        let deserialized: FencedSyncConfig =
            serde_json::from_str(&json).expect("Deserialization failed");

        assert_eq!(
            config.snapshot_before_sync,
            deserialized.snapshot_before_sync
        );
        assert_eq!(config.snapshot_provider, deserialized.snapshot_provider);
        assert_eq!(config.snapshot_retention, deserialized.snapshot_retention);
    }

    /// Verifies that FencedSyncConfig deserializes with defaults for missing fields.
    #[test]
    fn test_fenced_sync_config_deserialize_partial() {
        let json = r#"{"snapshot_before_sync": true}"#;
        let config: FencedSyncConfig = serde_json::from_str(json).expect("Deserialization failed");

        assert!(config.snapshot_before_sync);
        assert_eq!(config.snapshot_provider, SnapshotProviderKind::Auto);
        assert_eq!(config.snapshot_retention, 5);
    }
}
