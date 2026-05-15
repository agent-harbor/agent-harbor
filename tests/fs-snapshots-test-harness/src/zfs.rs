// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZFS-specific helpers used by the harness driver.
//!
//! This module mirrors the legacy ZFS test utilities so that we can stand up
//! temporary pools inside the external harness process and exercise the ZFS
//! snapshot provider end-to-end in the same way the original Rust tests did.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// ZFS harness environment that manages ephemeral pools and handles cleanup.
pub struct ZfsHarnessEnvironment {
    /// Base directory used for device images and mountpoints.
    pub test_dir: PathBuf,
    pools: Vec<ZfsPoolInfo>,
    _temp_dir: TempDir,
}

#[derive(Debug)]
struct ZfsPoolInfo {
    pool_name: String,
    device_file: PathBuf,
}

impl ZfsHarnessEnvironment {
    /// Create a new harness environment backed by a temporary directory.
    pub fn new() -> Result<Self> {
        let temp_dir = TempDir::new().context("failed to create temporary directory")?;
        let test_dir = temp_dir.path().to_path_buf();

        Ok(Self {
            test_dir,
            pools: Vec::new(),
            _temp_dir: temp_dir,
        })
    }

    /// Create a ZFS pool backed by a sparse file, returning the dataset mountpoint.
    pub fn create_zfs_test_pool(&mut self, pool_name: &str, size_mb: u32) -> Result<PathBuf> {
        let device_file = self.test_dir.join(format!("{pool_name}_device.img"));
        let mount_point = self.test_dir.join(format!("{pool_name}_mount"));

        // Create sparse device file
        let dd_status = Command::new("dd")
            .arg("if=/dev/zero")
            .arg(format!("of={}", device_file.display()))
            .arg("bs=1M")
            .arg(format!("count={size_mb}"))
            .status()
            .context("failed to invoke dd")?;
        if !dd_status.success() {
            anyhow::bail!("dd failed while creating ZFS device image");
        }

        // Create the pool
        let zpool_status = Command::new("zpool")
            .arg("create")
            .arg("-f")
            .arg(pool_name)
            .arg(device_file.display().to_string())
            .status()
            .context("failed to invoke zpool create")?;
        if !zpool_status.success() {
            anyhow::bail!("zpool create failed");
        }

        // Create a dataset inside the pool
        let dataset_name = format!("{pool_name}/test_dataset");
        let zfs_status = Command::new("zfs")
            .arg("create")
            .arg(&dataset_name)
            .status()
            .context("failed to invoke zfs create")?;
        if !zfs_status.success() {
            let _ = Command::new("zpool").arg("destroy").arg(pool_name).status();
            anyhow::bail!("zfs create failed");
        }

        // Set mount point to the temp directory
        let mount_status = Command::new("zfs")
            .arg("set")
            .arg(format!("mountpoint={}", mount_point.display()))
            .arg(&dataset_name)
            .status()
            .context("failed to invoke zfs set mountpoint")?;
        if !mount_status.success() {
            let _ = Command::new("zfs").arg("destroy").arg("-r").arg(&dataset_name).status();
            let _ = Command::new("zpool").arg("destroy").arg(pool_name).status();
            anyhow::bail!("zfs set mountpoint failed");
        }

        self.pools.push(ZfsPoolInfo {
            pool_name: pool_name.to_owned(),
            device_file,
        });

        Ok(mount_point)
    }

    /// Helper to compute the used space for a mount point (best effort).
    pub fn get_used_space(&self, mount_point: &Path) -> Result<u64> {
        let output = Command::new("df")
            .arg("-B1")
            .arg(mount_point)
            .output()
            .context("failed to invoke df")?;
        if !output.status.success() {
            return Ok(0);
        }

        let stdout = String::from_utf8(output.stdout).context("df output not valid utf-8")?;
        let mut lines = stdout.lines();
        let _header = lines.next();
        if let Some(data) = lines.next() {
            let fields: Vec<&str> = data.split_whitespace().collect();
            if fields.len() >= 3 {
                return fields[2]
                    .parse::<u64>()
                    .map_err(|e| anyhow::anyhow!("failed to parse df used field: {e}"));
            }
        }
        Ok(0)
    }

    fn cleanup_pool(&self, pool: &ZfsPoolInfo) -> Result<()> {
        let dataset = format!("{}/test_dataset", pool.pool_name);
        let _ = Command::new("zfs").arg("destroy").arg("-r").arg(&dataset).status();

        Command::new("zpool")
            .arg("destroy")
            .arg("-f")
            .arg(&pool.pool_name)
            .status()
            .context("failed to invoke zpool destroy")?;

        Ok(())
    }
}

impl Drop for ZfsHarnessEnvironment {
    fn drop(&mut self) {
        for pool in &self.pools {
            let _ = self.cleanup_pool(pool);
            let _ = fs::remove_file(&pool.device_file);
        }
        self.pools.clear();
    }
}

/// ZFS pool name used by the shared test filesystem (from `just create-test-filesystems`).
/// Must match `scripts/test-filesystems-config.sh` and `ah-cli/src/test_config.rs`.
pub const TEST_ZFS_POOL: &str = "AH_test_zfs";

/// ZFS dataset name within the test pool.
pub const TEST_ZFS_DATASET: &str = "test_dataset";

/// Full ZFS dataset path for the shared test filesystem.
///
/// Resolution order:
/// 1. `AH_ZFS_TEST_DATASET` environment variable.
/// 2. Auto-detection: probes for either the dedicated pool layout
///    `AH_test_zfs/test_dataset` or a nested layout under an existing
///    pool such as `rpool/AH_test_zfs/test_dataset` (lets developer
///    machines reuse their main pool).
/// 3. Fallback: `TEST_ZFS_POOL/TEST_ZFS_DATASET`.
pub fn test_zfs_dataset_path() -> String {
    if let Ok(override_path) = std::env::var("AH_ZFS_TEST_DATASET") {
        if !override_path.is_empty() {
            return override_path;
        }
    }
    let primary = format!("{}/{}", TEST_ZFS_POOL, TEST_ZFS_DATASET);
    if zfs_dataset_exists(&primary) {
        return primary;
    }
    for pool in zfs_list_pools() {
        let candidate = format!("{}/{}/{}", pool, TEST_ZFS_POOL, TEST_ZFS_DATASET);
        if zfs_dataset_exists(&candidate) {
            return candidate;
        }
    }
    primary
}

fn zfs_dataset_exists(dataset: &str) -> bool {
    Command::new("zfs")
        .args(["list", "-H", "-o", "name", dataset])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn zfs_list_pools() -> Vec<String> {
    let output = match Command::new("zpool").args(["list", "-H", "-o", "name"]).output() {
        Ok(out) if out.status.success() => out,
        _ => return Vec::new(),
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect()
}

/// Get the mount point of the shared ZFS test dataset.
///
/// Returns `Err` if the dataset doesn't exist or isn't mounted.
pub fn get_zfs_test_mount_point() -> Result<PathBuf> {
    let dataset = test_zfs_dataset_path();

    let output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint", &dataset])
        .output()
        .context("failed to query ZFS mountpoint")?;

    if !output.status.success() {
        anyhow::bail!(
            "ZFS test dataset '{}' not found. Run 'just create-test-filesystems'",
            dataset
        );
    }

    let mountpoint = String::from_utf8(output.stdout)
        .context("ZFS mountpoint output not utf-8")?
        .trim()
        .to_string();

    if mountpoint.is_empty() || mountpoint == "-" {
        anyhow::bail!(
            "ZFS test dataset '{}' has no mountpoint configured",
            dataset
        );
    }

    // Verify the dataset is actually mounted
    let mounted_output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mounted", &dataset])
        .output()
        .context("failed to query ZFS mounted status")?;

    if mounted_output.status.success() {
        let mounted =
            String::from_utf8(mounted_output.stdout).unwrap_or_default().trim().to_string();
        if mounted != "yes" {
            anyhow::bail!(
                "ZFS test dataset '{}' is not mounted. Run 'just create-test-filesystems'",
                dataset
            );
        }
    }

    Ok(PathBuf::from(mountpoint))
}

/// An isolated child dataset within the shared `AH_test_zfs/test_dataset`.
///
/// This replaces `ZfsHarnessEnvironment` for tests that use the shared dev daemon.
/// Instead of creating a separate ZFS pool, this creates a child dataset within
/// the test dataset, ensuring all operations stay within the daemon's allowed
/// dataset prefix.
///
/// The child dataset is recursively destroyed on drop.
pub struct TestZfsChildDataset {
    /// Full ZFS dataset name (e.g., `AH_test_zfs/test_dataset/sp_zfs_list_12345`).
    pub dataset: String,
    /// Filesystem mount point of the child dataset.
    pub mount_point: PathBuf,
}

impl TestZfsChildDataset {
    /// Create a new child dataset with a unique name derived from `name` and the PID.
    ///
    /// Requires the shared test filesystem to be available (via `just create-test-filesystems`)
    /// and the current user to have delegated ZFS permissions on the test dataset.
    pub fn new(name: &str) -> Result<Self> {
        let parent_mount = get_zfs_test_mount_point()?;
        let parent_dataset = test_zfs_dataset_path();
        let unique_name = format!("{}_{}", name, std::process::id());
        let dataset = format!("{}/{}", parent_dataset, unique_name);
        let mount_point = parent_mount.join(&unique_name);

        // User has delegated create permission on test_dataset
        let status = Command::new("zfs")
            .args(["create", &dataset])
            .status()
            .with_context(|| format!("failed to create ZFS child dataset '{}'", dataset))?;

        if !status.success() {
            anyhow::bail!(
                "Failed to create ZFS child dataset '{}'. Ensure you have delegated \
                 permissions on '{}' (run 'just create-test-filesystems')",
                dataset,
                parent_dataset
            );
        }

        Ok(Self {
            dataset,
            mount_point,
        })
    }

    /// Helper to compute the used space for the child dataset mount point (best effort).
    pub fn get_used_space(&self) -> Result<u64> {
        let output = Command::new("df")
            .arg("-B1")
            .arg(&self.mount_point)
            .output()
            .context("failed to invoke df")?;
        if !output.status.success() {
            return Ok(0);
        }

        let stdout = String::from_utf8(output.stdout).context("df output not valid utf-8")?;
        let mut lines = stdout.lines();
        let _header = lines.next();
        if let Some(data) = lines.next() {
            let fields: Vec<&str> = data.split_whitespace().collect();
            if fields.len() >= 3 {
                return fields[2]
                    .parse::<u64>()
                    .map_err(|e| anyhow::anyhow!("failed to parse df used field: {e}"));
            }
        }
        Ok(0)
    }
}

impl Drop for TestZfsChildDataset {
    fn drop(&mut self) {
        let _ = Command::new("zfs").args(["destroy", "-r", &self.dataset]).status();
    }
}

/// Return true when the test is running with elevated privileges.
#[cfg(unix)]
pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
pub fn is_root() -> bool {
    false
}

/// Backwards-compatible helper exposed under the legacy name used by older tests.
pub fn zfs_is_root() -> bool {
    is_root()
}

/// Check whether the ZFS tooling is present on the PATH.
pub fn zfs_available() -> bool {
    Command::new("which").arg("zfs").output().is_ok_and(|o| o.status.success())
        && Command::new("which").arg("zpool").output().is_ok_and(|o| o.status.success())
}
