// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared test configuration constants.
//!
//! This module centralizes configuration constants used for testing,
//! corresponding to the values defined in scripts/test-filesystems-config.sh.
//!
//! These constants ensure consistency across different test modules and avoid
//! duplication of hardcoded paths.

use std::path::PathBuf;

/// Cache directory for test filesystem backing files
pub fn cache_dir() -> PathBuf {
    std::env::var("HOME")
        .map(|home| PathBuf::from(home).join(".cache/agent-harbor"))
        .unwrap_or_else(|_| PathBuf::from("/tmp/agent-harbor-cache"))
}

/// ZFS configuration
pub mod zfs {
    use super::cache_dir;

    /// ZFS backing file path
    pub fn backing_file() -> std::path::PathBuf {
        cache_dir().join("zfs_backing.img")
    }

    /// ZFS pool name
    pub const POOL_NAME: &str = "AH_test_zfs";

    /// ZFS dataset name within the pool
    pub const DATASET_NAME: &str = "test_dataset";

    /// Full ZFS dataset path (pool/dataset).
    ///
    /// Resolution order:
    /// 1. `AH_ZFS_TEST_DATASET` environment variable (allows reusing an
    ///    existing ZFS pool — e.g. NixOS / personal pools — without
    ///    needing the test setup to create a new top-level pool).
    /// 2. Auto-detection: probe ZFS for either the literal pool path
    ///    `AH_test_zfs/test_dataset` (created by
    ///    `just create-test-filesystems`) or a nested layout under an
    ///    existing pool such as `rpool/AH_test_zfs/test_dataset`.  This
    ///    keeps developer machines that already have a ZFS pool from
    ///    needing a dedicated top-level pool.
    /// 3. Fallback: `POOL_NAME/DATASET_NAME`.
    pub fn dataset_path() -> String {
        if let Ok(override_path) = std::env::var("AH_ZFS_TEST_DATASET") {
            if !override_path.is_empty() {
                return override_path;
            }
        }
        let primary = format!("{}/{}", POOL_NAME, DATASET_NAME);
        if zfs_dataset_exists(&primary) {
            return primary;
        }
        // Probe each existing pool for a matching nested layout
        // (e.g. `<existing_pool>/AH_test_zfs/test_dataset`).
        for pool in zfs_list_pools() {
            let candidate = format!("{}/{}/{}", pool, POOL_NAME, DATASET_NAME);
            if zfs_dataset_exists(&candidate) {
                return candidate;
            }
        }
        primary
    }

    fn zfs_dataset_exists(dataset: &str) -> bool {
        std::process::Command::new("zfs")
            .args(["list", "-H", "-o", "name", dataset])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn zfs_list_pools() -> Vec<String> {
        let output =
            match std::process::Command::new("zpool").args(["list", "-H", "-o", "name"]).output() {
                Ok(out) if out.status.success() => out,
                _ => return Vec::new(),
            };
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect()
    }
}

/// Btrfs configuration
pub mod btrfs {
    use super::cache_dir;

    /// Btrfs backing file path
    pub fn backing_file() -> std::path::PathBuf {
        cache_dir().join("btrfs_backing.img")
    }

    /// Btrfs mount point path
    pub fn mount_point() -> std::path::PathBuf {
        cache_dir().join("btrfs_mount")
    }

    /// Test subvolume path
    pub fn test_subvol() -> std::path::PathBuf {
        mount_point().join("test_subvol")
    }

    /// Btrfs loop device path
    pub const LOOP_DEVICE: &str = "/dev/loop99";
}

/// Get the mount point of the Btrfs test filesystem.
///
/// This function returns the mount point of the shared Btrfs test filesystem
/// created by the test setup scripts (`just create-test-filesystems`).
///
/// # Returns
/// The test subvolume path if Btrfs is mounted, otherwise an error.
pub fn get_btrfs_test_mount_point() -> Result<std::path::PathBuf, anyhow::Error> {
    use std::process::Command;

    let mount_point = btrfs::mount_point();
    let test_subvol = btrfs::test_subvol();

    // Check if the mount point is actually mounted
    let output = Command::new("mountpoint").arg("-q").arg(&mount_point).status();

    match output {
        Ok(status) if status.success() => {
            if test_subvol.exists() {
                Ok(test_subvol)
            } else {
                Err(anyhow::anyhow!(
                    "Btrfs test subvolume does not exist at {}. Run 'just create-test-filesystems'",
                    test_subvol.display()
                ))
            }
        }
        _ => Err(anyhow::anyhow!(
            "Btrfs filesystem not mounted at {}. Run 'just create-test-filesystems'",
            mount_point.display()
        )),
    }
}

/// Get the mount point of the ZFS test filesystem.
///
/// This function determines the platform-specific mount point of the shared ZFS test filesystem
/// created by the test setup scripts. On macOS, ZFS mounts under /Volumes/, while on Linux
/// it mounts under /mnt/ or other locations.
///
/// # Returns
/// The mount point path if the ZFS dataset exists and is mounted, otherwise an error.
pub fn get_zfs_test_mount_point() -> Result<std::path::PathBuf, anyhow::Error> {
    use std::process::Command;

    let dataset_path = zfs::dataset_path();

    // Get the mountpoint using zfs get command (same as check-test-filesystems.sh)
    let output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint", &dataset_path])
        .output()?;

    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "Failed to get ZFS mountpoint for dataset {}: {}",
            dataset_path,
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let mountpoint = String::from_utf8(output.stdout)?.trim().to_string();

    if mountpoint.is_empty() || mountpoint == "-" {
        return Err(anyhow::anyhow!(
            "ZFS dataset {} has no mountpoint configured",
            dataset_path
        ));
    }

    // Verify the dataset is actually mounted, not just that a mountpoint is
    // configured.  The `mountpoint` property returns a path even when the
    // dataset is not mounted — if the directory happens to exist on the root
    // filesystem, the test would silently run against the wrong backend
    // (e.g., git instead of ZFS).
    let mounted_output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mounted", &dataset_path])
        .output()?;

    if mounted_output.status.success() {
        let mounted = String::from_utf8(mounted_output.stdout)?.trim().to_string();
        if mounted != "yes" {
            return Err(anyhow::anyhow!(
                "ZFS dataset {} has mountpoint {} but is not mounted (mounted={}). \
                 Run 'sudo zfs mount {}' or 'just create-test-filesystems'",
                dataset_path,
                mountpoint,
                mounted,
                dataset_path
            ));
        }
    }

    Ok(std::path::PathBuf::from(mountpoint))
}

/// Determine the best available test filesystem root for integration tests.
///
/// Preference order:
/// 1. Explicit `AH_TEST_FILESYSTEM_ROOT` environment variable.
/// 2. Shared ZFS test filesystem created via `just create-test-filesystems`.
pub fn get_preferred_test_filesystem_root() -> Option<std::path::PathBuf> {
    if let Ok(path) = std::env::var("AH_TEST_FILESYSTEM_ROOT") {
        let candidate = std::path::PathBuf::from(path);
        if candidate.exists() {
            return Some(candidate);
        }
    }

    match get_zfs_test_mount_point() {
        Ok(mount) if mount.exists() => Some(mount),
        _ => None,
    }
}
