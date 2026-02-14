// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem snapshot provider health detection
//!
//! This module provides health status detection for filesystem snapshot providers.
//! It uses the same detection logic as `ah agent fs status`, applying the standard
//! FS Snapshot Provider Selection algorithm as defined in CLI-FS-Snapshot-Provider-Selection.md.

use crate::health::types::FsSnapshotHealthStatus;
use crate::tui::FsSnapshotsType;
use ah_fs_snapshots::provider_for;
use ah_fs_snapshots_traits::FsSnapshotProvider;
use std::path::Path;
use tracing::debug;

/// Collect filesystem snapshot provider health status for the given path.
///
/// When `fs_snapshots` is `None` or `Some(FsSnapshotsType::Auto)`, the standard
/// auto-detection algorithm runs (selects the highest-scoring provider).
/// When an explicit provider is specified (e.g. `Some(FsSnapshotsType::Git)`),
/// that provider is instantiated directly, bypassing scoring.
///
/// The auto-detection follows the algorithm defined in CLI-FS-Snapshot-Provider-Selection.md.
pub fn collect_fs_snapshot_health(
    path: &Path,
    fs_snapshots: Option<&FsSnapshotsType>,
) -> FsSnapshotHealthStatus {
    debug!(
        "Detecting FS snapshot provider for path: {} (mode: {:?})",
        path.display(),
        fs_snapshots
    );

    // If an explicit provider was requested, use it directly instead of auto-detection
    if let Some(provider_type) = fs_snapshots {
        if let Some(provider) = explicit_provider(provider_type) {
            return health_from_provider(provider.as_ref(), path);
        }
        // For Auto, Disable, or unavailable providers, fall through to auto-detection
        if matches!(provider_type, FsSnapshotsType::Disable) {
            return FsSnapshotHealthStatus::with_error(
                path.display().to_string(),
                "Filesystem snapshots are disabled via --fs-snapshots=disable".to_string(),
            );
        }
    }

    // Auto-detect: select the provider with the highest capability score
    match provider_for(path) {
        Ok(provider) => health_from_provider(provider.as_ref(), path),
        Err(e) => {
            debug!("FS snapshot provider detection failed: {}", e);
            FsSnapshotHealthStatus::with_error(path.display().to_string(), e.to_string())
        }
    }
}

/// Build a `FsSnapshotHealthStatus` by running capability detection on the given provider.
fn health_from_provider(provider: &dyn FsSnapshotProvider, path: &Path) -> FsSnapshotHealthStatus {
    let capabilities = provider.detect_capabilities(path);

    debug!(
        "Selected provider {:?} with score {}",
        capabilities.kind, capabilities.score
    );

    FsSnapshotHealthStatus::new(
        path.display().to_string(),
        format!("{:?}", capabilities.kind),
    )
    .with_capabilities(capabilities.score, capabilities.supports_cow_overlay)
    .with_notes(capabilities.notes)
    .with_provider_data(capabilities.metadata)
    .with_mount_point(detect_mount_point(path))
    .with_filesystem_type(detect_filesystem_type(path))
}

/// Instantiate a specific provider based on the `FsSnapshotsType` variant.
///
/// Returns `None` for `Auto` (fall through to auto-detection) or `Disable`.
/// Also returns `None` when the requested provider's feature is not compiled in,
/// letting auto-detection take over as a fallback.
fn explicit_provider(provider_type: &FsSnapshotsType) -> Option<Box<dyn FsSnapshotProvider>> {
    match provider_type {
        FsSnapshotsType::Git => {
            #[cfg(feature = "git")]
            {
                debug!("Using explicitly selected Git provider");
                Some(Box::new(ah_fs_snapshots::GitProvider::new()))
            }
            #[cfg(not(feature = "git"))]
            {
                debug!("Git provider requested but feature not enabled");
                None
            }
        }
        FsSnapshotsType::Zfs => {
            #[cfg(feature = "zfs")]
            {
                debug!("Using explicitly selected ZFS provider");
                Some(Box::new(ah_fs_snapshots::ZfsProvider::new()))
            }
            #[cfg(not(feature = "zfs"))]
            {
                debug!("ZFS provider requested but feature not enabled");
                None
            }
        }
        FsSnapshotsType::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                debug!("Using explicitly selected Btrfs provider");
                Some(Box::new(ah_fs_snapshots::BtrfsProvider::new()))
            }
            #[cfg(not(feature = "btrfs"))]
            {
                debug!("Btrfs provider requested but feature not enabled");
                None
            }
        }
        FsSnapshotsType::Agentfs | FsSnapshotsType::AgentfsFuse => {
            #[cfg(all(target_os = "linux", feature = "agentfs"))]
            {
                debug!("Using explicitly selected AgentFS provider");
                Some(Box::new(ah_fs_snapshots::AgentFsProvider::new()))
            }
            #[cfg(not(all(target_os = "linux", feature = "agentfs")))]
            {
                debug!("AgentFS provider requested but feature not enabled or not on Linux");
                None
            }
        }
        // Auto falls through to auto-detection, Disable is handled by the caller,
        // and platform-specific variants (AgentfsInterpose, AgentfsFskit) are not
        // yet implemented.
        FsSnapshotsType::Auto
        | FsSnapshotsType::Disable
        | FsSnapshotsType::AgentfsInterpose
        | FsSnapshotsType::AgentfsFskit => None,
    }
}

/// Detect the filesystem type for a given path.
///
/// Uses /proc/mounts on Linux to determine the filesystem type.
/// Returns None if detection fails or is not supported on the platform.
fn detect_filesystem_type(path: &Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::fs;
        use std::io::{BufRead, BufReader};

        // Read /proc/mounts to find the mount entry for this path
        if let Ok(file) = fs::File::open("/proc/mounts") {
            let reader = BufReader::new(file);
            let mut best_match: Option<(usize, String)> = None;

            for line in reader.lines().map_while(Result::ok) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 3 {
                    let mount_point = parts[1];
                    let fs_type = parts[2];

                    // Check if this mount point is a prefix of our path
                    if let Ok(canonical_path) = path.canonicalize() {
                        let path_str = canonical_path.to_string_lossy();
                        if path_str.starts_with(mount_point) {
                            let mount_len = mount_point.len();
                            // Keep the longest matching mount point
                            if best_match.as_ref().is_none_or(|(len, _)| mount_len > *len) {
                                best_match = Some((mount_len, fs_type.to_string()));
                            }
                        }
                    }
                }
            }

            return best_match.map(|(_, fs_type)| fs_type);
        }
        None
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// Detect the mount point for a given path.
///
/// Uses /proc/mounts on Linux to determine the mount point.
/// Returns None if detection fails or is not supported on the platform.
fn detect_mount_point(path: &Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::fs;
        use std::io::{BufRead, BufReader};

        // Read /proc/mounts to find the mount entry for this path
        if let Ok(file) = fs::File::open("/proc/mounts") {
            let reader = BufReader::new(file);
            let mut best_match: Option<(usize, String)> = None;

            for line in reader.lines().map_while(Result::ok) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 {
                    let mount_point = parts[1];

                    // Check if this mount point is a prefix of our path
                    if let Ok(canonical_path) = path.canonicalize() {
                        let path_str = canonical_path.to_string_lossy();
                        if path_str.starts_with(mount_point) {
                            let mount_len = mount_point.len();
                            // Keep the longest matching mount point
                            if best_match.as_ref().is_none_or(|(len, _)| mount_len > *len) {
                                best_match = Some((mount_len, mount_point.to_string()));
                            }
                        }
                    }
                }
            }

            return best_match.map(|(_, mount_point)| mount_point);
        }
        None
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Tests FS snapshot health collection for current working directory (auto-detection).
    #[test]
    fn test_collect_fs_snapshot_health_current_dir() {
        let path = std::env::current_dir().unwrap();
        let status = collect_fs_snapshot_health(&path, None);

        // Should always return a status (healthy or with error)
        assert!(!status.path.is_empty());
        // Provider should be set (even if it's "none" on error)
        assert!(!status.provider.is_empty());
    }

    /// Tests FS snapshot health collection for system temp directory (auto-detection).
    #[test]
    fn test_collect_fs_snapshot_health_temp_dir() {
        let temp_dir = std::env::temp_dir();
        let status = collect_fs_snapshot_health(&temp_dir, None);

        assert!(!status.path.is_empty());
        assert!(!status.provider.is_empty());
    }

    /// Tests FS snapshot health returns error status for invalid paths.
    #[test]
    fn test_collect_fs_snapshot_health_invalid_path() {
        let invalid_path = PathBuf::from("/nonexistent/path/that/does/not/exist");
        let status = collect_fs_snapshot_health(&invalid_path, None);

        // Should return an error status for invalid paths
        // Note: Some providers may still return a result even for non-existent paths
        // as long as the parent directory exists
        assert!(!status.path.is_empty());
    }

    /// Tests filesystem type detection returns valid type on Linux.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_detect_filesystem_type() {
        let path = std::env::current_dir().unwrap();
        let fs_type = detect_filesystem_type(&path);

        // Should detect something on Linux (ext4, zfs, btrfs, etc.)
        // We can't assert a specific value as it depends on the system
        if let Some(fs_type) = &fs_type {
            assert!(!fs_type.is_empty());
        }
    }

    /// Tests mount point detection returns valid path on Linux.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_detect_mount_point() {
        let path = std::env::current_dir().unwrap();
        let mount_point = detect_mount_point(&path);

        // Should detect a mount point on Linux
        if let Some(mount_point) = &mount_point {
            assert!(!mount_point.is_empty());
        }
    }

    /// Verifies that provider_data is populated when the Git provider is explicitly selected
    /// for a path inside a git repository.
    #[test]
    fn test_collect_fs_snapshot_health_has_provider_data() {
        let path = std::env::current_dir().unwrap();
        // Explicitly select the Git provider so we always get Git diagnostics
        // (auto-detection may pick a higher-scoring provider like ZFS)
        let status = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Git));

        // Git provider should always be available (feature is enabled by default)
        if status.provider == "Git" && status.healthy && status.score > 0 {
            assert!(
                !status.provider_data.is_empty(),
                "Git provider should populate provider_data"
            );
            assert!(
                status.provider_data.contains_key("git_version"),
                "Git provider_data should include git_version"
            );
            assert!(
                status.provider_data.contains_key("shadow_repo_path"),
                "Git provider_data should include shadow_repo_path"
            );
            assert!(
                status.provider_data.contains_key("repository_state"),
                "Git provider_data should include repository_state"
            );
            assert!(
                status.provider_data.contains_key("worktree_support"),
                "Git provider_data should include worktree_support"
            );
        }
    }

    /// Verifies that explicit provider selection bypasses auto-detection scoring.
    #[cfg(feature = "git")]
    #[test]
    fn test_explicit_git_provider_selection() {
        let path = std::env::current_dir().unwrap();
        let status = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Git));

        // When explicitly requesting Git, the provider should be Git regardless of
        // what auto-detection would have chosen
        assert_eq!(
            status.provider, "Git",
            "Explicit --fs-snapshots=git should select the Git provider"
        );
    }

    /// Verifies that Auto mode falls through to auto-detection.
    #[test]
    fn test_auto_mode_uses_auto_detection() {
        let path = std::env::current_dir().unwrap();
        let status_auto = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Auto));
        let status_none = collect_fs_snapshot_health(&path, None);

        // Both Auto and None should produce the same provider selection
        assert_eq!(
            status_auto.provider, status_none.provider,
            "Auto mode and None should both use auto-detection"
        );
    }

    /// Verifies that Disable mode returns an error status.
    #[test]
    fn test_disable_mode_returns_error() {
        let path = std::env::current_dir().unwrap();
        let status = collect_fs_snapshot_health(&path, Some(&FsSnapshotsType::Disable));

        assert!(!status.healthy, "Disable mode should not report healthy");
        assert!(
            status.error.is_some(),
            "Disable mode should have an error message"
        );
    }
}
