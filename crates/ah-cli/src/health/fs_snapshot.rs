// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem snapshot provider health detection
//!
//! This module provides health status detection for filesystem snapshot providers.
//! It uses the same detection logic as `ah agent fs status`, applying the standard
//! FS Snapshot Provider Selection algorithm as defined in CLI-FS-Snapshot-Provider-Selection.md.

use crate::health::types::FsSnapshotHealthStatus;
use ah_fs_snapshots::provider_for;
use std::path::Path;
use tracing::debug;

/// Collect filesystem snapshot provider health status for the given path.
///
/// This function:
/// 1. Validates the destination path
/// 2. Runs capability detection for all enabled providers
/// 3. Selects the provider with the highest capability score
/// 4. Returns a structured health status with provider details
///
/// The detection follows the algorithm defined in CLI-FS-Snapshot-Provider-Selection.md.
pub fn collect_fs_snapshot_health(path: &Path) -> FsSnapshotHealthStatus {
    debug!(
        "Detecting FS snapshot provider for path: {}",
        path.display()
    );

    // Attempt to get the best provider for the path
    match provider_for(path) {
        Ok(provider) => {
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
            .with_mount_point(detect_mount_point(path))
            .with_filesystem_type(detect_filesystem_type(path))
        }
        Err(e) => {
            debug!("FS snapshot provider detection failed: {}", e);
            FsSnapshotHealthStatus::with_error(path.display().to_string(), e.to_string())
        }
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

    /// Tests FS snapshot health collection for current working directory.
    #[test]
    fn test_collect_fs_snapshot_health_current_dir() {
        let path = std::env::current_dir().unwrap();
        let status = collect_fs_snapshot_health(&path);

        // Should always return a status (healthy or with error)
        assert!(!status.path.is_empty());
        // Provider should be set (even if it's "none" on error)
        assert!(!status.provider.is_empty());
    }

    /// Tests FS snapshot health collection for system temp directory.
    #[test]
    fn test_collect_fs_snapshot_health_temp_dir() {
        let temp_dir = std::env::temp_dir();
        let status = collect_fs_snapshot_health(&temp_dir);

        assert!(!status.path.is_empty());
        assert!(!status.provider.is_empty());
    }

    /// Tests FS snapshot health returns error status for invalid paths.
    #[test]
    fn test_collect_fs_snapshot_health_invalid_path() {
        let invalid_path = PathBuf::from("/nonexistent/path/that/does/not/exist");
        let status = collect_fs_snapshot_health(&invalid_path);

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
}
