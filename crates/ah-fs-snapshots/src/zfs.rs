// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZFS snapshot provider implementation for Agent Harbor.

use ah_fs_snapshots_daemon::client::{DaemonClient, DaemonError};
use ah_fs_snapshots_daemon::types::{
    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZFS_LIFECYCLE_RETAINED_SNAPSHOT, ZfsResourceIdentity,
    ZfsResourcePolicy,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result, SnapshotProviderKind,
    SnapshotRef, WorkingCopyMode,
};
use std::collections::HashMap;
use std::path::Component;
use std::path::{Path, PathBuf};
use std::process::Stdio;
/// ZFS snapshot provider implementation.
pub struct ZfsProvider {
    daemon_client: DaemonClient,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ZfsDaemonDatasetAccess {
    Allowed,
    Unavailable(String),
    Denied(String),
}

impl ZfsProvider {
    const DEFAULT_LEASE_TTL_SECS: u64 = 24 * 60 * 60;

    /// Create a new ZFS provider.
    pub fn new() -> Self {
        Self {
            daemon_client: DaemonClient::new(),
        }
    }

    /// Check if ZFS is available on this system.
    fn zfs_available() -> bool {
        // Available on Linux and macOS (OpenZFS)
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return false;
        }

        // Check if zfs command exists
        std::process::Command::new("which")
            .arg("zfs")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Get the filesystem type for a given path.
    fn fs_type(path: &Path) -> Result<String> {
        // Try Linux syntax first (stat -f -c %T)
        let stat_fs_name = {
            let linux_output = std::process::Command::new("stat")
                .args(["-f", "-c", "%T"])
                .arg(path)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .output()?;

            if linux_output.status.success() {
                let name = String::from_utf8_lossy(&linux_output.stdout).trim().to_string();
                // stat(2) reports the f_type magic number as a human-readable name.
                // ZFS is recognised natively on kernels with built-in ZFS support,
                // so trust the answer immediately when it says "zfs".
                if name == "zfs" {
                    return Ok(name);
                }
                // For other filesystem types (e.g. "tmpfs", "ext2/ext3"), remember
                // the result but don't return yet — file-backed or ZVOL-backed ZFS
                // test pools often report a misleading underlying fs type. We need
                // to probe the ZFS dataset list before concluding this isn't ZFS.
                Some(name)
            } else {
                None
            }
        };

        // Fall back to checking mount output for ZFS (works on macOS and Linux)
        let mount_output = std::process::Command::new("mount")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if mount_output.status.success() {
            let mount_stdout = String::from_utf8_lossy(&mount_output.stdout);
            // Find the *most specific* (longest) mount point that contains our
            // path, and report ZFS only if that winning mount is a ZFS mount.
            // A naive "first zfs line whose mountpoint is a prefix" check is
            // wrong on ZFS-root systems: the root dataset is mounted at "/",
            // which is an ancestor of every path (including /proc), so it would
            // misclassify non-ZFS pseudo-filesystems as ZFS. The kernel resolves
            // a path to the deepest matching mount, so we must do the same.
            let mut best_len: Option<usize> = None;
            let mut best_is_zfs = false;
            for line in mount_stdout.lines() {
                // Linux `mount` format: "<dev> on <mountpoint> type <fstype> (...)"
                let mut parts = line.split_whitespace();
                let _dev = parts.next();
                if parts.next() != Some("on") {
                    continue;
                }
                let Some(mount_point) = parts.next() else {
                    continue;
                };
                let is_zfs = parts.next() == Some("type") && parts.next() == Some("zfs");
                if Path::new(path).starts_with(mount_point) {
                    let len = mount_point.len();
                    if best_len.map(|b| len > b).unwrap_or(true) {
                        best_len = Some(len);
                        best_is_zfs = is_zfs;
                    }
                }
            }
            if best_is_zfs {
                return Ok("zfs".to_string());
            }
            // If the deepest matching mount is explicitly non-ZFS, trust that and
            // don't fall through to the dataset-list probe below.
            if best_len.is_some() {
                if let Some(name) = stat_fs_name {
                    return Ok(name);
                }
            }
        }

        // Final fallback: query ZFS directly for datasets whose mountpoint
        // contains our path. This catches file-backed or ZVOL-backed pools
        // whose mounts don't appear in `/proc/mounts` with a "zfs" type.
        // See https://github.com/openzfs/zfs/issues/4984
        let zfs_list = std::process::Command::new("zfs")
            .args(["list", "-H", "-o", "mountpoint"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output();

        if let Ok(output) = zfs_list {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines() {
                    let mountpoint = line.trim();
                    if !mountpoint.is_empty()
                        && mountpoint != "-"
                        && mountpoint != "none"
                        && path.starts_with(mountpoint)
                    {
                        return Ok("zfs".to_string());
                    }
                }
            }
        }

        // Return the stat result if we got one, otherwise report failure.
        match stat_fs_name {
            Some(name) => Ok(name),
            None => Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to determine filesystem type",
            )),
        }
    }

    fn sanitize_mount_dir_component(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for c in value.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                out.push(c);
            } else {
                out.push('_');
            }
        }
        out.truncate(128);
        out
    }

    fn temporary_clone_mountpoint(clone_dataset: &str) -> PathBuf {
        PathBuf::from("/tmp/ah-zfs-clones").join(Self::sanitize_mount_dir_component(clone_dataset))
    }

    fn zfs_clone_suffix(dataset: &str) -> Option<&str> {
        dataset
            .rsplit('-')
            .next()
            .filter(|suffix| suffix.starts_with("ah_clone_") || suffix.starts_with("ah_branch_"))
    }

    fn running_as_root() -> bool {
        #[cfg(unix)]
        {
            unsafe { libc::geteuid() == 0 }
        }

        #[cfg(not(unix))]
        {
            false
        }
    }

    fn run_privileged_command(program: &str, args: &[&str]) -> Result<std::process::Output> {
        if Self::running_as_root() {
            std::process::Command::new(program)
                .args(args)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .output()
                .map_err(|e| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to execute {}: {}",
                        program, e
                    ))
                })
        } else {
            let mut full_args: Vec<String> = Vec::with_capacity(args.len() + 2);
            full_args.push("-n".to_string());
            full_args.push(program.to_string());
            full_args.extend(args.iter().map(|s| s.to_string()));

            let output = std::process::Command::new("sudo")
                .args(&full_args)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .output()
                .map_err(|e| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to execute sudo {}: {}",
                        program, e
                    ))
                })?;

            Ok(output)
        }
    }

    fn get_mounted_dataset_mountpoint(dataset: &str) -> Result<Option<PathBuf>> {
        let output = Self::run_privileged_command("zfs", &["mount"])?;
        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to list ZFS mounts: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        for (idx, line) in stdout.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            // Skip header line: "Filesystem Mountpoint"
            if idx == 0 && line.starts_with("Filesystem") {
                continue;
            }

            let mut parts = line.split_whitespace();
            let Some(fs) = parts.next() else { continue };
            let Some(mountpoint) = parts.next() else {
                continue;
            };

            if fs == dataset {
                return Ok(Some(PathBuf::from(mountpoint)));
            }
        }

        Ok(None)
    }

    fn mount_clone_dataset(clone_dataset: &str) -> Result<PathBuf> {
        if let Some(mountpoint) = Self::get_mounted_dataset_mountpoint(clone_dataset)? {
            return Ok(mountpoint);
        }

        let mountpoint = Self::temporary_clone_mountpoint(clone_dataset);

        std::fs::create_dir_all(&mountpoint).map_err(|e| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to create ZFS clone mountpoint {}: {}",
                mountpoint.display(),
                e
            ))
        })?;

        let mountpoint_arg = format!("mountpoint={}", mountpoint.display());
        let output = Self::run_privileged_command("zfs", &["set", &mountpoint_arg, clone_dataset])?;
        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to set ZFS clone mountpoint: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        // Ensure the clone is mountable, then mount it at the configured mountpoint.
        let _ = Self::run_privileged_command("zfs", &["set", "canmount=on", clone_dataset]);

        let output = Self::run_privileged_command("zfs", &["mount", clone_dataset])?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("filesystem already mounted") {
                if let Some(mountpoint) = Self::get_mounted_dataset_mountpoint(clone_dataset)? {
                    return Ok(mountpoint);
                }
            }

            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to mount ZFS clone: {}",
                stderr.trim()
            )));
        }

        Self::get_mounted_dataset_mountpoint(clone_dataset)?
            .or_else(|| Some(mountpoint.clone()))
            .ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider(
                    "ZFS clone mounted but mountpoint could not be discovered",
                )
            })
    }

    fn normalize_dataset_relpath(relpath: &Path) -> Result<PathBuf> {
        if relpath.as_os_str().is_empty() {
            return Ok(PathBuf::new());
        }

        if relpath.is_absolute() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid workspace relpath '{}': must be relative",
                relpath.display()
            )));
        }

        let mut normalized = PathBuf::new();
        for component in relpath.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => normalized.push(part),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Invalid workspace relpath '{}': contains disallowed component {:?}",
                        relpath.display(),
                        component
                    )));
                }
            }
        }

        Ok(normalized)
    }

    fn parse_workspace_relpath(meta: &HashMap<String, String>) -> Result<Option<PathBuf>> {
        let Some(value) = meta.get("workspace_relpath") else {
            return Ok(None);
        };
        let raw = value.trim();
        if raw.is_empty() {
            return Ok(None);
        }

        let relpath = PathBuf::from(raw);
        let normalized = Self::normalize_dataset_relpath(&relpath)?;
        Ok(Some(normalized))
    }

    /// Get the ZFS dataset and mountpoint for a given path.
    fn get_dataset_and_mountpoint_for_path(&self, path: &Path) -> Result<(String, PathBuf)> {
        fn best_match_for_path<'a>(
            path: &Path,
            candidates: impl IntoIterator<Item = (String, PathBuf)> + 'a,
        ) -> Option<(String, PathBuf)> {
            candidates
                .into_iter()
                .filter(|(_, mount)| path.starts_with(mount))
                .max_by_key(|(_, mount)| mount.to_string_lossy().len())
        }

        // First try using `zfs mount` to find mounted datasets and their mountpoints.
        let mount_output = std::process::Command::new("zfs")
            .args(["mount"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if mount_output.status.success() {
            let mut candidates = Vec::new();
            for (idx, line) in String::from_utf8_lossy(&mount_output.stdout).lines().enumerate() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }

                // Skip header line: "Filesystem Mountpoint"
                if idx == 0 && line.starts_with("Filesystem") {
                    continue;
                }

                let mut parts = line.split_whitespace();
                let Some(dataset) = parts.next() else {
                    continue;
                };
                let Some(mountpoint) = parts.next() else {
                    continue;
                };

                if mountpoint == "-" || mountpoint == "none" || mountpoint == "legacy" {
                    continue;
                }

                candidates.push((dataset.to_string(), PathBuf::from(mountpoint)));
            }

            if let Some(best) = best_match_for_path(path, candidates) {
                return Ok(best);
            }
        }

        // Fallback to `zfs list` for datasets that might not be mounted (or when `zfs mount`
        // output isn't accessible to the current user).
        let output = std::process::Command::new("zfs")
            .args(["list", "-H", "-o", "name,mountpoint"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to list ZFS datasets",
            ));
        }

        // Build a map of actual mounts for legacy datasets
        let actual_mounts = Self::get_actual_zfs_mounts()?;

        let datasets: Vec<(String, String)> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() == 2 {
                    let (name, mount) = (parts[0].to_string(), parts[1].to_string());

                    // Handle legacy mountpoints by checking actual mount table
                    let effective_mount = if mount == "legacy" {
                        // Look up actual mount point from /proc/mounts
                        actual_mounts.get(&name).map(|s| s.as_str()).unwrap_or("")
                    } else {
                        &mount
                    };

                    // Filter out non-mounted datasets and root
                    if !effective_mount.is_empty()
                        && effective_mount != "none"
                        && effective_mount != "/"
                        && path.starts_with(effective_mount)
                    {
                        tracing::debug!(
                            dataset = %name,
                            mountpoint = %effective_mount,
                            "Found matching ZFS dataset for path"
                        );
                        Some((name, effective_mount.to_string()))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();

        // Find the dataset with the longest mountpoint that contains the path
        let best_match = datasets
            .into_iter()
            .filter(|(_, mount)| path.starts_with(Path::new(mount)))
            .max_by_key(|(_, mount)| mount.len());

        match best_match {
            Some((dataset, mountpoint)) => Ok((dataset, PathBuf::from(mountpoint))),
            None => Err(ah_fs_snapshots_traits::Error::UnsupportedFilesystem {
                path: path.to_path_buf(),
            }),
        }
    }

    /// Get the ZFS dataset for a given path.
    fn get_dataset_for_path(&self, path: &Path) -> Result<String> {
        Ok(self.get_dataset_and_mountpoint_for_path(path)?.0)
    }

    fn capabilities_for_detected_dataset(
        dataset: String,
        daemon_access: ZfsDaemonDatasetAccess,
    ) -> ProviderCapabilities {
        let mut metadata = HashMap::new();
        metadata.insert("dataset".to_string(), dataset.clone());

        match daemon_access {
            ZfsDaemonDatasetAccess::Allowed => ProviderCapabilities {
                kind: SnapshotProviderKind::Zfs,
                score: 90,
                supports_cow_overlay: true,
                notes: vec![format!("Using ZFS dataset: {dataset}")],
                metadata,
            },
            ZfsDaemonDatasetAccess::Unavailable(reason) => ProviderCapabilities {
                kind: SnapshotProviderKind::Zfs,
                score: 0,
                supports_cow_overlay: false,
                notes: vec![
                    format!("ZFS dataset detected: {dataset}"),
                    "ZFS snapshots daemon is not available; start it with \
                     `just start-ah-fs-snapshots-daemon` or enable the \
                     ah-fs-snapshots-daemon system service"
                        .to_string(),
                    reason,
                ],
                metadata,
            },
            ZfsDaemonDatasetAccess::Denied(reason) => ProviderCapabilities {
                kind: SnapshotProviderKind::Zfs,
                score: 0,
                supports_cow_overlay: false,
                notes: vec![
                    format!("ZFS dataset detected: {dataset}"),
                    format!("ZFS snapshots daemon cannot manage this dataset: {reason}"),
                ],
                metadata,
            },
        }
    }

    /// Check if daemon is available and responsive.
    fn daemon_available(&self) -> bool {
        self.daemon_client.ping().is_ok()
    }

    fn daemon_dataset_access(&self, dataset: &str) -> ZfsDaemonDatasetAccess {
        match self.daemon_client.validate_zfs_dataset(dataset) {
            Ok(()) => ZfsDaemonDatasetAccess::Allowed,
            Err(DaemonError::DaemonError(reason)) => ZfsDaemonDatasetAccess::Denied(reason),
            Err(error) => ZfsDaemonDatasetAccess::Unavailable(error.to_string()),
        }
    }

    /// Get the mountpoint for a specific ZFS dataset.
    fn get_dataset_mountpoint(&self, dataset: &str) -> Result<PathBuf> {
        // Try `zfs mount` first to get active mounts
        let mount_output = std::process::Command::new("zfs")
            .args(["mount"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if mount_output.status.success() {
            for line in String::from_utf8_lossy(&mount_output.stdout).lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 && parts[0] == dataset {
                    return Ok(PathBuf::from(parts[1]));
                }
            }
        }

        // Fallback to `zfs get` for the specific dataset
        let output = std::process::Command::new("zfs")
            .args(["get", "-H", "-o", "value", "mountpoint", dataset])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if output.status.success() {
            let mountpoint = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if mountpoint != "none" && mountpoint != "-" {
                // Handle legacy mountpoints by checking actual mount table
                if mountpoint == "legacy" {
                    let actual_mounts = Self::get_actual_zfs_mounts()?;
                    if let Some(actual_mount) = actual_mounts.get(dataset) {
                        return Ok(PathBuf::from(actual_mount));
                    }
                } else {
                    return Ok(PathBuf::from(mountpoint));
                }
            }
        }

        Err(ah_fs_snapshots_traits::Error::provider(format!(
            "Could not determine mountpoint for ZFS dataset: {}",
            dataset
        )))
    }

    /// Get actual ZFS mount points from the mount table.
    /// This is needed to support legacy mountpoints which are managed outside ZFS.
    fn get_actual_zfs_mounts() -> Result<HashMap<String, String>> {
        // Read /proc/mounts to find actual ZFS mounts
        let mount_output = std::process::Command::new("mount")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()?;

        if mount_output.status.success() {
            let mount_stdout = String::from_utf8_lossy(&mount_output.stdout);
            Ok(parse_zfs_mounts_from_output(&mount_stdout))
        } else {
            Ok(HashMap::new())
        }
    }

    /// Generate a unique identifier for ZFS resources.
    fn generate_unique_id(&self) -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        format!("ah_{}_{}", std::process::id(), timestamp)
    }

    fn resource_identity(resource_id: &str, lifecycle: &str) -> ZfsResourceIdentity {
        let owner = Self::resource_owner();
        let ttl = std::env::var("AH_ZFS_LEASE_TTL_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|ttl| *ttl > 0)
            .unwrap_or(Self::DEFAULT_LEASE_TTL_SECS);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        ZfsResourceIdentity {
            owner: owner.into_bytes(),
            branch: resource_id.as_bytes().to_vec(),
            lease_id: resource_id.as_bytes().to_vec(),
            lease_expires_epoch: now.saturating_add(ttl),
            lifecycle: lifecycle.as_bytes().to_vec(),
        }
    }

    fn resource_owner() -> String {
        std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string())
    }

    fn resource_policy(lifecycle: &str) -> ZfsResourcePolicy {
        ZfsResourcePolicy {
            owner: Self::resource_owner().into_bytes(),
            lifecycle: lifecycle.as_bytes().to_vec(),
        }
    }

    /// Find the dataset that contains the given path.
    fn find_dataset_for_path(&self, path: &Path) -> Result<String> {
        let output = std::process::Command::new("zfs")
            .args(["list", "-H", "-o", "name", "-t", "filesystem"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to list ZFS datasets",
            ));
        }

        let datasets = String::from_utf8(output.stdout)
            .map_err(|_| ah_fs_snapshots_traits::Error::provider("Invalid ZFS output"))?;

        let path_str = path.to_string_lossy();

        // Find the most specific dataset that contains this path
        let mut best_match: Option<String> = None;
        for dataset in datasets.lines() {
            let dataset = dataset.trim();
            if dataset.is_empty() {
                continue;
            }

            // Get mountpoint for this dataset
            let mountpoint_output = std::process::Command::new("zfs")
                .args(["get", "-H", "-o", "value", "mountpoint", dataset])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()?;

            if mountpoint_output.status.success() {
                let mountpoint = String::from_utf8(mountpoint_output.stdout)
                    .unwrap_or_default()
                    .trim()
                    .to_string();

                if !mountpoint.is_empty() && mountpoint != "-" && path_str.starts_with(&mountpoint)
                {
                    // Check if this is a better match (longer mountpoint path)
                    if let Some(ref current_best) = best_match {
                        if mountpoint.len() > current_best.len() {
                            best_match = Some(dataset.to_string());
                        }
                    } else {
                        best_match = Some(dataset.to_string());
                    }
                }
            }
        }

        best_match.ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "No ZFS dataset found for path: {}",
                path.display()
            ))
        })
    }

    /// Parse timestamp from snapshot name if it follows a pattern like "snapshot_1234567890"
    fn parse_snapshot_timestamp(&self, snapshot_name: &str) -> Option<u64> {
        // Try to extract timestamp from common patterns
        if snapshot_name.starts_with("snapshot_") {
            snapshot_name.strip_prefix("snapshot_")?.parse::<u64>().ok()
        } else if snapshot_name.chars().all(|c| c.is_ascii_digit()) {
            snapshot_name.parse::<u64>().ok()
        } else {
            None
        }
    }
}

/// Parse the output of the `mount` command to extract ZFS mount points.
///
/// This function parses the standard mount command output format:
/// `<device> on <mountpoint> type <fstype> (<options>)`
///
/// Only lines with `type zfs` are included in the result.
/// The device (ZFS dataset name) is used as the key and the mountpoint as the value.
///
/// # Arguments
/// * `output` - The stdout from the `mount` command
///
/// # Returns
/// A HashMap mapping ZFS dataset names to their mount points.
///
/// # Example
/// Given input: `tank/data on /mnt/data type zfs (rw,xattr,noacl)`
/// Returns: `{"tank/data": "/mnt/data"}`
fn parse_zfs_mounts_from_output(output: &str) -> HashMap<String, String> {
    let mut mounts = HashMap::new();

    for line in output.lines() {
        // Expected format: "device on /mount/point type fstype (options)"
        // Example: "tank/data on /mnt/data type zfs (rw,xattr,noacl)"
        let parts: Vec<&str> = line.split_whitespace().collect();

        // We need at least 5 parts: device, "on", mountpoint, "type", fstype
        if parts.len() >= 5 && parts[1] == "on" && parts[3] == "type" && parts[4] == "zfs" {
            let device = parts[0].to_string();
            let mountpoint = parts[2].to_string();
            mounts.insert(device, mountpoint);
        }
    }

    mounts
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ZfsCleanupAction {
    Unmount(String),
    RemoveDirectory(PathBuf),
    Delete(String),
}

trait ZfsCleanupExecutor {
    fn execute_zfs_cleanup_action(&self, action: &ZfsCleanupAction, lifecycle: &str) -> Result<()>;
}

impl ZfsCleanupExecutor for DaemonClient {
    fn execute_zfs_cleanup_action(&self, action: &ZfsCleanupAction, lifecycle: &str) -> Result<()> {
        match action {
            ZfsCleanupAction::Unmount(dataset) => {
                self.unmount_zfs_owned(dataset, ZfsProvider::resource_policy(lifecycle))
                    .map_err(|err| {
                        ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                            "failed to unmount ZFS dataset {dataset}: {err}"
                        ))
                    })?;
            }
            ZfsCleanupAction::RemoveDirectory(path) => match std::fs::remove_dir_all(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                        "failed to remove temporary ZFS mountpoint {}: {err}",
                        path.display()
                    )));
                }
            },
            ZfsCleanupAction::Delete(target) => {
                self.delete_zfs_owned(target, ZfsProvider::resource_policy(lifecycle)).map_err(
                    |err| {
                        ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                            "failed to delete ZFS target {target}: {err}"
                        ))
                    },
                )?;
            }
        }
        Ok(())
    }
}

fn zfs_clone_cleanup_actions(clone: &str) -> Vec<ZfsCleanupAction> {
    let mut actions = vec![ZfsCleanupAction::Unmount(clone.to_string())];
    if ZfsProvider::zfs_clone_suffix(clone).is_some() {
        actions.push(ZfsCleanupAction::RemoveDirectory(
            ZfsProvider::temporary_clone_mountpoint(clone),
        ));
    }
    actions.push(ZfsCleanupAction::Delete(clone.to_string()));
    actions
}

fn zfs_partial_cleanup_plan(
    snapshot_to_delete: Option<&str>,
    clone_to_delete: Option<&str>,
) -> Result<Vec<ZfsCleanupAction>> {
    let mut actions = Vec::new();
    if let Some(clone) = clone_to_delete {
        if clone.trim().is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Invalid empty ZFS ephemeral workspace clone token",
            ));
        }
        actions.extend(zfs_clone_cleanup_actions(clone));
    }
    if let Some(snapshot) = snapshot_to_delete {
        if snapshot.trim().is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Invalid empty ZFS ephemeral workspace snapshot token",
            ));
        }
        actions.push(ZfsCleanupAction::Delete(snapshot.to_string()));
    }
    Ok(actions)
}

fn zfs_cow_cleanup_plan(snapshot: &str, clone: &str) -> Result<Vec<ZfsCleanupAction>> {
    zfs_partial_cleanup_plan(Some(snapshot), Some(clone))
}

fn zfs_branch_cleanup_plan(clone: &str) -> Result<Vec<ZfsCleanupAction>> {
    zfs_partial_cleanup_plan(None, Some(clone))
}

fn zfs_snapshot_cleanup_plan(snapshot: &str) -> Result<Vec<ZfsCleanupAction>> {
    if snapshot.trim().is_empty() {
        return Err(ah_fs_snapshots_traits::Error::provider(
            "Invalid empty ZFS retained snapshot token",
        ));
    }
    Ok(vec![ZfsCleanupAction::Delete(snapshot.to_string())])
}

fn validate_zfs_snapshot_client_lifecycle(snap: &SnapshotRef) -> Result<()> {
    if snap
        .meta
        .get("zfs_lifecycle")
        .is_some_and(|lifecycle| lifecycle != ZFS_LIFECYCLE_RETAINED_SNAPSHOT)
    {
        return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(
            "refusing to delete ZFS snapshot with conflicting client lifecycle metadata",
        ));
    }
    Ok(())
}

fn execute_zfs_cleanup_plan<E: ZfsCleanupExecutor + ?Sized>(
    executor: &E,
    actions: &[ZfsCleanupAction],
    lifecycle: &str,
) -> Result<()> {
    let mut failures = Vec::new();
    for action in actions {
        if let Err(error) = executor.execute_zfs_cleanup_action(action, lifecycle) {
            failures.push(format!("{action:?}: {error}"));
            // The origin snapshot is authorized as part of the closure, but it
            // must never be attempted while its exact clone still exists.
            if matches!(action, ZfsCleanupAction::Delete(_)) {
                break;
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(
            failures.join("; "),
        ))
    }
}

struct PartialZfsCleanup<'a, E: ZfsCleanupExecutor + ?Sized> {
    executor: &'a E,
    snapshot_to_delete: Option<String>,
    clone_to_delete: Option<String>,
}

impl<'a, E: ZfsCleanupExecutor + ?Sized> PartialZfsCleanup<'a, E> {
    fn new(executor: &'a E) -> Self {
        Self {
            executor,
            snapshot_to_delete: None,
            clone_to_delete: None,
        }
    }

    fn track_snapshot(&mut self, snapshot: impl Into<String>) {
        self.snapshot_to_delete = Some(snapshot.into());
    }

    fn track_clone(&mut self, clone: impl Into<String>) {
        self.clone_to_delete = Some(clone.into());
    }

    fn disarm(mut self) {
        self.snapshot_to_delete = None;
        self.clone_to_delete = None;
    }
}

impl<E: ZfsCleanupExecutor + ?Sized> Drop for PartialZfsCleanup<'_, E> {
    fn drop(&mut self) {
        let plan = match zfs_partial_cleanup_plan(
            self.snapshot_to_delete.as_deref(),
            self.clone_to_delete.as_deref(),
        ) {
            Ok(plan) => plan,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    snapshot = ?self.snapshot_to_delete,
                    clone = ?self.clone_to_delete,
                    "refusing to roll back unowned ZFS cleanup target"
                );
                return;
            }
        };
        if !plan.is_empty() {
            tracing::warn!(
                actions = ?plan,
                "rolling back partially prepared ZFS resources"
            );
            if let Err(error) =
                execute_zfs_cleanup_plan(self.executor, &plan, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE)
            {
                tracing::warn!(
                    error = %error,
                    actions = ?plan,
                    "failed to roll back partially prepared ZFS resources"
                );
            }
        }
    }
}

impl Default for ZfsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FsSnapshotProvider for ZfsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::Zfs
    }

    fn prepare_writable_workspace_with_branch(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::CowOverlay => {
                // For ZFS, the branch_id can be:
                // 1. A dataset/clone name (e.g., "pool/dataset-ah_clone_xxx")
                // 2. A mount path of an existing clone
                //
                // First, try to interpret branch_id as a path directly
                let path = PathBuf::from(branch_id);
                if path.is_absolute() && path.exists() && path.is_dir() {
                    tracing::info!(
                        branch_id = %branch_id,
                        "Reusing existing ZFS clone by path"
                    );
                    return Ok(PreparedWorkspace {
                        exec_path: path,
                        working_copy: mode,
                        provider: self.kind(),
                        cleanup_token: format!("zfs:reuse:{}", branch_id),
                    });
                }

                // Try to interpret branch_id as a dataset name and get its mountpoint
                let output = std::process::Command::new("zfs")
                    .args(["get", "-H", "-o", "value", "mountpoint", branch_id])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .output()?;

                if !output.status.success() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS clone '{}' not found",
                        branch_id
                    )));
                }

                let mountpoint = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if mountpoint.is_empty() || mountpoint == "none" || mountpoint == "legacy" {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS clone '{}' is not mounted",
                        branch_id
                    )));
                }

                let exec_path = PathBuf::from(&mountpoint);
                if !exec_path.exists() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS clone mountpoint '{}' does not exist",
                        mountpoint
                    )));
                }

                tracing::info!(
                    branch_id = %branch_id,
                    exec_path = %exec_path.display(),
                    "Reusing existing ZFS clone"
                );

                Ok(PreparedWorkspace {
                    exec_path,
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("zfs:reuse:{}", branch_id),
                })
            }
            _ => Err(ah_fs_snapshots_traits::Error::provider(
                "ZFS branch reuse only supports CowOverlay mode",
            )),
        }
    }

    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities {
        if !Self::zfs_available() {
            return ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec!["ZFS command not available".to_string()],
                metadata: HashMap::new(),
            };
        }

        match Self::fs_type(repo) {
            Ok(fs_type) if fs_type == "zfs" => match self.get_dataset_for_path(repo) {
                Ok(dataset) => {
                    let daemon_access = self.daemon_dataset_access(&dataset);
                    Self::capabilities_for_detected_dataset(dataset, daemon_access)
                }
                Err(_) => ProviderCapabilities {
                    kind: self.kind(),
                    score: 0,
                    supports_cow_overlay: false,
                    notes: vec!["No ZFS dataset found for path".to_string()],
                    metadata: HashMap::new(),
                },
            },
            Ok(fs_type) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![format!("Path is on {} filesystem, not ZFS", fs_type)],
                metadata: HashMap::new(),
            },
            Err(e) => ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec![format!("Failed to detect filesystem: {}", e)],
                metadata: HashMap::new(),
            },
        }
    }

    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::InPlace => {
                // For in-place mode, just return the repo path directly
                Ok(PreparedWorkspace {
                    exec_path: repo.to_path_buf(),
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("zfs:inplace:{}", repo.display()),
                })
            }
            WorkingCopyMode::CowOverlay => {
                // Check if daemon is available before proceeding
                if !self.daemon_available() {
                    return Err(ah_fs_snapshots_traits::Error::provider(
                        "ZFS daemon not available - required for privileged operations",
                    ));
                }

                // ZFS CoW overlay mode: create snapshot + clone
                let (dataset, dataset_mountpoint) =
                    self.get_dataset_and_mountpoint_for_path(repo)?;
                self.daemon_client.validate_zfs_dataset(&dataset).map_err(|e| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS daemon cannot manage dataset '{}': {}",
                        dataset, e
                    ))
                })?;
                let workspace_relpath = repo.strip_prefix(&dataset_mountpoint).map_err(|e| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to compute dataset-relative workspace path for {} (mountpoint={}): {}",
                        repo.display(),
                        dataset_mountpoint.display(),
                        e
                    ))
                })?;
                let workspace_relpath = Self::normalize_dataset_relpath(workspace_relpath)?;

                let unique_id = ah_fs_snapshots_traits::generate_unique_id();
                let snapshot_name = format!("{}@ah_snapshot_{}", dataset, unique_id);
                let clone_name = format!("{}-ah_clone_{}", dataset, unique_id);
                let resource_identity =
                    Self::resource_identity(&unique_id, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE);
                // Crash-leak root cause: this guard only runs during Rust unwinding/Drop.
                // SIGKILL or host loss between either ZFS create and cleanup-token handoff
                // bypasses it, so both resources also need durable substrate identity that
                // the startup/periodic reconciler can discover without this process.
                let mut partial_cleanup = PartialZfsCleanup::new(&self.daemon_client);

                // Create snapshot via daemon
                tracing::debug!("Requesting ZFS snapshot {} -> {}", dataset, snapshot_name);
                self.daemon_client
                    .snapshot_zfs_owned(&dataset, &snapshot_name, resource_identity.clone())
                    .map_err(|e| {
                        ah_fs_snapshots_traits::Error::provider(format!(
                            "Failed to create ZFS snapshot: {}",
                            e
                        ))
                    })?;
                partial_cleanup.track_snapshot(snapshot_name.clone());

                // Create clone via daemon
                tracing::debug!("Requesting ZFS clone {} -> {}", snapshot_name, clone_name);
                let mountpoint = match self.daemon_client.clone_zfs_owned(
                    &snapshot_name,
                    &clone_name,
                    resource_identity,
                ) {
                    Ok(mountpoint) => {
                        partial_cleanup.track_clone(clone_name.clone());
                        mountpoint
                    }
                    Err(err) => {
                        let message = err.to_string();
                        if message.to_ascii_lowercase().contains("already mounted")
                            || message.contains("could not be mounted")
                        {
                            partial_cleanup.track_clone(clone_name.clone());
                            tracing::warn!(
                                clone = %clone_name,
                                error = %message,
                                "ZFS clone reported mount error; attempting provider-side recovery"
                            );
                            None
                        } else {
                            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                                "Failed to create ZFS clone: {}",
                                err
                            )));
                        }
                    }
                };
                tracing::debug!("Clone mountpoint result: {:?}", mountpoint);

                let clone_mountpoint = match mountpoint {
                    Some(path) if path != "none" && path != "legacy" => PathBuf::from(path),
                    _ => Self::mount_clone_dataset(&clone_name)?,
                };

                let exec_path = clone_mountpoint.join(&workspace_relpath);
                if !exec_path.is_dir() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS clone mounted at '{}' but workspace path '{}' was not found inside it",
                        clone_mountpoint.display(),
                        exec_path.display()
                    )));
                }

                let workspace = PreparedWorkspace {
                    exec_path,
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("zfs:cow:{}:{}", snapshot_name, clone_name),
                };
                partial_cleanup.disarm();
                Ok(workspace)
            }
            WorkingCopyMode::Isolated => {
                // Isolated maps to CowOverlay for ZFS (CoW clone).
                self.prepare_writable_workspace(repo, WorkingCopyMode::CowOverlay)
            }
            WorkingCopyMode::Worktree => Err(ah_fs_snapshots_traits::Error::provider(
                "ZFS worktree mode not implemented - use CowOverlay or Isolated",
            )),
        }
    }

    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef> {
        let (dataset, dataset_mountpoint) =
            self.get_dataset_and_mountpoint_for_path(&ws.exec_path)?;
        let workspace_relpath = ws.exec_path.strip_prefix(&dataset_mountpoint).map_err(|e| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to compute dataset-relative workspace path for {} (mountpoint={}): {}",
                ws.exec_path.display(),
                dataset_mountpoint.display(),
                e
            ))
        })?;
        let workspace_relpath = Self::normalize_dataset_relpath(workspace_relpath)?;

        let unique_id = ah_fs_snapshots_traits::generate_unique_id();
        let snapshot_name = format!("{}@ah_session_{}", dataset, unique_id);

        // Create snapshot via daemon
        self.daemon_client
            .snapshot_zfs_owned(
                &dataset,
                &snapshot_name,
                Self::resource_identity(&unique_id, ZFS_LIFECYCLE_RETAINED_SNAPSHOT),
            )
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to create ZFS snapshot: {}",
                    e
                ))
            })?;

        // Find the dataset mountpoint to calculate workspace_path relative to it.
        // This is needed because ZFS snapshots are dataset-level, not workspace-level.
        let mountpoint = self.get_dataset_mountpoint(&dataset)?;

        let mut meta = HashMap::new();
        meta.insert("dataset".to_string(), dataset.clone());
        meta.insert(
            "mountpoint".to_string(),
            mountpoint.to_string_lossy().to_string(),
        );
        meta.insert(
            "workspace_path".to_string(),
            ws.exec_path.to_string_lossy().to_string(),
        );
        meta.insert("timestamp".to_string(), chrono::Utc::now().to_rfc3339());
        meta.insert(
            "zfs_lifecycle".to_string(),
            ZFS_LIFECYCLE_RETAINED_SNAPSHOT.to_string(),
        );
        if !workspace_relpath.as_os_str().is_empty() {
            meta.insert(
                "workspace_relpath".to_string(),
                workspace_relpath.to_string_lossy().to_string(),
            );
        }

        Ok(SnapshotRef {
            id: snapshot_name,
            label: label.map(|s| s.to_string()),
            provider: self.kind(),
            meta,
        })
    }

    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf> {
        // ZFS exposes readonly snapshot views via `<dataset mountpoint>/.zfs/snapshot/<snapname>`.
        // The `SnapshotRef` metadata includes both the dataset name and the workspace path
        // relative to that dataset's mountpoint so we can return the workspace root rather
        // than the dataset root (callers typically join paths relative to the workspace).

        let dataset = snap
            .meta
            .get("dataset")
            .cloned()
            .or_else(|| snap.id.split('@').next().map(|s| s.to_string()))
            .unwrap_or_default();

        if dataset.is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "ZFS snapshot metadata missing dataset name",
            ));
        }

        let snap_name =
            snap.id.split('@').nth(1).filter(|s| !s.trim().is_empty()).ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Invalid ZFS snapshot id '{}' (expected '<dataset>@<name>')",
                    snap.id
                ))
            })?;

        let dataset_mountpoint =
            Self::get_mounted_dataset_mountpoint(&dataset)?.ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "ZFS dataset '{}' is not mounted; cannot access snapshot via .zfs",
                    dataset
                ))
            })?;

        let snapshot_root = dataset_mountpoint.join(".zfs").join("snapshot").join(snap_name);
        if !snapshot_root.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot view not accessible at '{}' (is 'snapdir' enabled and visible?)",
                snapshot_root.display()
            )));
        }

        let exec_path = match Self::parse_workspace_relpath(&snap.meta)? {
            Some(relpath) => snapshot_root.join(relpath),
            None => snapshot_root,
        };

        if !exec_path.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "ZFS snapshot view exists but workspace path '{}' was not found inside it",
                exec_path.display()
            )));
        }

        Ok(exec_path)
    }

    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::CowOverlay => {
                let unique_id = self.generate_unique_id();
                let dataset = snap
                    .meta
                    .get("dataset")
                    .cloned()
                    .or_else(|| snap.id.split('@').next().map(|s| s.to_string()))
                    .unwrap_or_default();
                let clone_name = format!("{}-ah_branch_{}", dataset, unique_id);
                let resource_identity =
                    Self::resource_identity(&unique_id, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE);
                let mut partial_cleanup = PartialZfsCleanup::new(&self.daemon_client);

                // Create clone from the snapshot via daemon
                let mountpoint = match self.daemon_client.clone_zfs_owned(
                    &snap.id,
                    &clone_name,
                    resource_identity,
                ) {
                    Ok(mountpoint) => {
                        partial_cleanup.track_clone(clone_name.clone());
                        mountpoint
                    }
                    Err(err) => {
                        let message = err.to_string();
                        if message.to_ascii_lowercase().contains("already mounted")
                            || message.contains("could not be mounted")
                        {
                            partial_cleanup.track_clone(clone_name.clone());
                            tracing::warn!(
                                clone = %clone_name,
                                error = %message,
                                "ZFS clone reported mount error; attempting provider-side recovery"
                            );
                            None
                        } else {
                            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                                "Failed to create ZFS clone: {}",
                                err
                            )));
                        }
                    }
                };

                let clone_mountpoint = match mountpoint {
                    Some(path) if path != "none" && path != "legacy" => PathBuf::from(path),
                    _ => Self::mount_clone_dataset(&clone_name)?,
                };

                let exec_path = match Self::parse_workspace_relpath(&snap.meta)? {
                    Some(relpath) => clone_mountpoint.join(relpath),
                    None => clone_mountpoint.clone(),
                };

                if !exec_path.is_dir() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "ZFS clone mounted at '{}' but workspace path '{}' was not found inside it",
                        clone_mountpoint.display(),
                        exec_path.display()
                    )));
                }

                let workspace = PreparedWorkspace {
                    exec_path,
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("zfs:branch:{}", clone_name),
                };
                partial_cleanup.disarm();
                Ok(workspace)
            }
            _ => Err(ah_fs_snapshots_traits::Error::provider(
                "ZFS branching only supports CowOverlay mode",
            )),
        }
    }

    fn list_snapshots(
        &self,
        directory: &Path,
    ) -> Result<Vec<ah_fs_snapshots_traits::SnapshotInfo>> {
        use ah_fs_snapshots_traits::SnapshotInfo;

        // Find the dataset for this directory
        let dataset = self.find_dataset_for_path(directory)?;
        let snapshots = self.daemon_client.list_zfs_snapshots(&dataset).map_err(|e| {
            ah_fs_snapshots_traits::Error::provider(format!("Failed to list ZFS snapshots: {}", e))
        })?;

        let mut result = Vec::new();
        for snap_name in snapshots {
            if let Some(snapshot_part) = snap_name.split('@').nth(1) {
                let created_at =
                    self.parse_snapshot_timestamp(snapshot_part).unwrap_or_else(|| {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs()
                    });

                let snapshot_ref = SnapshotRef {
                    id: snap_name.clone(),
                    label: Some(snapshot_part.to_string()),
                    provider: SnapshotProviderKind::Zfs,
                    meta: HashMap::new(),
                };

                result.push(SnapshotInfo {
                    snapshot: snapshot_ref,
                    created_at,
                    session_id: None,
                });
            }
        }

        Ok(result)
    }

    fn snapshot_usage(&self, snap: &SnapshotRef) -> Result<ah_fs_snapshots_traits::SnapshotUsage> {
        // `zfs list -t snapshot <pool>/<ds>@<label> -H -p -o used,referenced`
        // returns two tab-separated integers (bytes when `-p`). `used` is the
        // delta unique to this snapshot — what would be freed if it were
        // destroyed; `referenced` is the total content visible through it.
        //
        // Try the direct shell-out first — works when the caller is root or
        // has ZFS-delegated perms (host shell, integration tests). When that
        // fails — typically because the in-sandbox user can't see any
        // datasets without ZFS delegation — fall back to the privileged
        // daemon, same pattern as M4's btrfs qgroup query. The daemon runs
        // as root and applies the same `--allowed-zfs-dataset` restriction
        // it does for snapshot creation, so this doesn't widen the
        // dataset-visibility blast radius.
        let direct = std::process::Command::new("zfs")
            .args([
                "list",
                "-t",
                "snapshot",
                "-H",
                "-p",
                "-o",
                "used,referenced",
                &snap.id,
            ])
            .output();

        if let Ok(out) = &direct {
            if out.status.success() {
                let line = String::from_utf8_lossy(&out.stdout);
                let mut fields = line.split_whitespace();
                let used = fields.next().and_then(|s| s.parse::<u64>().ok());
                let referenced = fields.next().and_then(|s| s.parse::<u64>().ok());
                if let (Some(u), Some(r)) = (used, referenced) {
                    return Ok(ah_fs_snapshots_traits::SnapshotUsage {
                        used_bytes: Some(u),
                        referenced_bytes: Some(r),
                        captures_content: true,
                        notes: None,
                    });
                }
            }
        }

        // Direct call failed (no perms, no datasets visible, or shape
        // mismatch). Route through the daemon.
        match self.daemon_client.zfs_list_snapshot(&snap.id) {
            Ok((used, referenced)) => Ok(ah_fs_snapshots_traits::SnapshotUsage {
                used_bytes: Some(used),
                referenced_bytes: Some(referenced),
                captures_content: true,
                notes: None,
            }),
            Err(daemon_err) => {
                let direct_summary = match direct {
                    Ok(out) if !out.status.success() => format!(
                        "exit {}: {}",
                        out.status,
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                    Ok(_) => "succeeded but output shape unexpected".to_string(),
                    Err(e) => format!("invocation failed: {}", e),
                };
                Ok(ah_fs_snapshots_traits::SnapshotUsage {
                    used_bytes: None,
                    referenced_bytes: None,
                    captures_content: true,
                    notes: Some(format!(
                        "zfs list unavailable: direct call ({}); daemon fallback failed ({})",
                        direct_summary, daemon_err
                    )),
                })
            }
        }
    }

    fn delete_snapshot(&self, snap: &SnapshotRef) -> Result<()> {
        // Route the reclaim through the privileged daemon's `zfs destroy`
        // (Session-Analytics M2). The snapshot id is the fully-qualified
        // ZFS snapshot name (`dataset@snap`), the same identifier
        // `snapshot_usage` queries via `zfs list`.
        validate_zfs_snapshot_client_lifecycle(snap)?;
        let plan = zfs_snapshot_cleanup_plan(&snap.id)?;
        execute_zfs_cleanup_plan(&self.daemon_client, &plan, ZFS_LIFECYCLE_RETAINED_SNAPSHOT)
    }

    fn cleanup(&self, token: &str) -> Result<()> {
        if token.starts_with("zfs:inplace:") {
            // Nothing to cleanup for in-place mode
            Ok(())
        } else if token.starts_with("zfs:cow:") {
            // Format: zfs:cow:snapshot_name:clone_name
            let parts: Vec<&str> = token.split(':').collect();
            if parts.len() >= 4 {
                let snapshot = parts[2];
                let clone = parts[3];
                let plan = zfs_cow_cleanup_plan(snapshot, clone)?;
                execute_zfs_cleanup_plan(
                    &self.daemon_client,
                    &plan,
                    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
                )?;
            }
            Ok(())
        } else if token.starts_with("zfs:branch:") {
            // Format: zfs:branch:clone_name
            let clone = token.strip_prefix("zfs:branch:").unwrap_or(token);
            let plan = zfs_branch_cleanup_plan(clone)?;
            execute_zfs_cleanup_plan(
                &self.daemon_client,
                &plan,
                ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            )?;
            Ok(())
        } else if token.starts_with("zfs:reuse:") {
            // Format: zfs:reuse:branch_id
            // For reused branches, we don't destroy them - they are meant to persist
            tracing::debug!(
                token = %token,
                "Skipping cleanup for reused ZFS clone (persistence intended)"
            );
            Ok(())
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid ZFS cleanup token: {}",
                token
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Default)]
    struct RecordingZfsCleanupExecutor {
        actions: Mutex<Vec<ZfsCleanupAction>>,
    }

    impl RecordingZfsCleanupExecutor {
        fn actions(&self) -> Vec<ZfsCleanupAction> {
            self.actions.lock().expect("cleanup actions mutex").clone()
        }
    }

    impl ZfsCleanupExecutor for RecordingZfsCleanupExecutor {
        fn execute_zfs_cleanup_action(
            &self,
            action: &ZfsCleanupAction,
            _lifecycle: &str,
        ) -> Result<()> {
            self.actions.lock().expect("cleanup actions mutex").push(action.clone());
            Ok(())
        }
    }

    struct FailingZfsCleanupExecutor {
        actions: Mutex<Vec<ZfsCleanupAction>>,
        fail_unmount: bool,
        fail_delete: bool,
    }

    impl FailingZfsCleanupExecutor {
        fn new(fail_unmount: bool, fail_delete: bool) -> Self {
            Self {
                actions: Mutex::new(Vec::new()),
                fail_unmount,
                fail_delete,
            }
        }

        fn actions(&self) -> Vec<ZfsCleanupAction> {
            self.actions.lock().expect("cleanup actions mutex").clone()
        }
    }

    impl ZfsCleanupExecutor for FailingZfsCleanupExecutor {
        fn execute_zfs_cleanup_action(
            &self,
            action: &ZfsCleanupAction,
            _lifecycle: &str,
        ) -> Result<()> {
            self.actions.lock().expect("cleanup actions mutex").push(action.clone());
            match action {
                ZfsCleanupAction::Unmount(_) if self.fail_unmount => Err(
                    ah_fs_snapshots_traits::Error::snapshot_cleanup("simulated unmount failure"),
                ),
                ZfsCleanupAction::Delete(_) if self.fail_delete => Err(
                    ah_fs_snapshots_traits::Error::snapshot_cleanup("simulated delete failure"),
                ),
                _ => Ok(()),
            }
        }
    }

    fn write_test_log(test_name: &str, body: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-test-zfs-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(&path, body).expect("write test log");
        path
    }

    /// Verifies that ZfsProvider is created with correct kind.
    #[test]
    fn test_zfs_provider_creation() {
        let provider = ZfsProvider::new();
        assert_eq!(provider.kind(), SnapshotProviderKind::Zfs);
    }

    #[test]
    fn zfs_workspace_and_snapshotref_identities_have_distinct_lifecycles() {
        let _log_path = write_test_log(
            "workspace-and-snapshotref-lifecycles",
            "verifies ephemeral workspace and branch-clone identities remain distinct from retained SnapshotRef identities\n",
        );
        let workspace =
            ZfsProvider::resource_identity("workspace-closure", ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE);
        let retained =
            ZfsProvider::resource_identity("snapshotref", ZFS_LIFECYCLE_RETAINED_SNAPSHOT);
        let branch_clone = ZfsProvider::resource_identity(
            "branch-from-snapshot",
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
        );

        assert_eq!(
            workspace.lifecycle,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes(),
            "workspace closure members must be ephemeral"
        );
        assert_eq!(
            retained.lifecycle,
            ZFS_LIFECYCLE_RETAINED_SNAPSHOT.as_bytes(),
            "SnapshotRef snapshots must remain retained"
        );
        assert_eq!(
            branch_clone.lifecycle,
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes(),
            "branch clone from a retained SnapshotRef must be ephemeral"
        );
    }

    /// Verifies that non-ZFS paths report zero capability score.
    #[test]
    fn test_zfs_capabilities_on_non_zfs_path() {
        let provider = ZfsProvider::new();
        // Use /proc which is never on ZFS (unlike /boot which may be on ZFS-root systems)
        let capabilities = provider.detect_capabilities(Path::new("/proc"));

        // On a non-ZFS path, should have low score
        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 0);
        assert!(!capabilities.supports_cow_overlay);
    }

    /// Verifies that auto-detection does not advertise ZFS CoW support unless
    /// the privileged snapshots daemon is reachable.
    #[test]
    fn test_zfs_capabilities_require_daemon_for_cow_overlay() {
        let _log_path = write_test_log(
            "capabilities-require-daemon",
            "verifies missing daemon prevents ZFS from being selected by Auto mode\n",
        );
        let capabilities = ZfsProvider::capabilities_for_detected_dataset(
            "pool/test".to_string(),
            ZfsDaemonDatasetAccess::Unavailable("socket not reachable".to_string()),
        );

        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 0);
        assert!(!capabilities.supports_cow_overlay);
        assert_eq!(
            capabilities.metadata.get("dataset").map(String::as_str),
            Some("pool/test")
        );
        assert!(
            capabilities.notes.iter().any(|note| note.contains("daemon")),
            "notes should explain the missing daemon: {:?}",
            capabilities.notes
        );
    }

    /// Verifies that Auto mode does not select ZFS when the daemon is running
    /// but its allowlist rejects the repository dataset.
    #[test]
    fn test_zfs_capabilities_denied_dataset_do_not_offer_cow_overlay() {
        let _log_path = write_test_log(
            "capabilities-denied-dataset",
            "verifies daemon dataset policy denials make ZFS non-viable for Auto mode\n",
        );
        let capabilities = ZfsProvider::capabilities_for_detected_dataset(
            "rpool/userdata/home".to_string(),
            ZfsDaemonDatasetAccess::Denied(
                "Dataset restriction: ZFS dataset 'rpool/userdata/home' is not within any allowed dataset"
                    .to_string(),
            ),
        );

        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 0);
        assert!(!capabilities.supports_cow_overlay);
        assert_eq!(
            capabilities.metadata.get("dataset").map(String::as_str),
            Some("rpool/userdata/home")
        );
        assert!(
            capabilities
                .notes
                .iter()
                .any(|note| note.contains("cannot manage this dataset")),
            "notes should explain the daemon policy denial: {:?}",
            capabilities.notes
        );
    }

    /// Verifies that a detected ZFS dataset remains preferred when the daemon
    /// needed for privileged clone/snapshot operations is available.
    #[test]
    fn test_zfs_capabilities_with_daemon_offer_cow_overlay() {
        let _log_path = write_test_log(
            "capabilities-daemon-allowed",
            "verifies allowed daemon policy keeps ZFS preferred for CoW overlay\n",
        );
        let capabilities = ZfsProvider::capabilities_for_detected_dataset(
            "pool/test".to_string(),
            ZfsDaemonDatasetAccess::Allowed,
        );

        assert_eq!(capabilities.kind, SnapshotProviderKind::Zfs);
        assert_eq!(capabilities.score, 90);
        assert!(capabilities.supports_cow_overlay);
        assert!(
            capabilities.notes.iter().any(|note| note.contains("pool/test")),
            "notes should include the selected dataset: {:?}",
            capabilities.notes
        );
    }

    /// Verifies that InPlace workspace mode succeeds without ZFS filesystem.
    #[test]
    fn test_zfs_inplace_workspace_creation() {
        let provider = ZfsProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::InPlace);

        // Should succeed even without ZFS
        assert!(result.is_ok());
        let ws = result.unwrap();
        assert_eq!(ws.working_copy, WorkingCopyMode::InPlace);
        assert_eq!(ws.provider, SnapshotProviderKind::Zfs);
        assert!(ws.cleanup_token.starts_with("zfs:inplace:"));
    }

    /// Verifies that Worktree mode fails with not-implemented error.
    #[test]
    fn test_zfs_worktree_mode_not_implemented() {
        let provider = ZfsProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::Worktree);

        // Should fail with not implemented error
        assert!(result.is_err());
    }

    /// Verifies that Auto mode falls back to Worktree and fails.
    #[test]
    fn test_zfs_auto_mode_falls_back_to_worktree() {
        let provider = ZfsProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::Isolated);

        // Should fail with not implemented error (same as worktree)
        assert!(result.is_err());
    }

    /// Verifies that cleanup rejects tokens with invalid format.
    #[test]
    fn test_cleanup_invalid_token() {
        let provider = ZfsProvider::new();
        let result = provider.cleanup("invalid:token");

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid ZFS cleanup token"));
    }

    /// Verifies that cleanup succeeds for inplace tokens (no-op).
    #[test]
    fn test_cleanup_inplace_token() {
        let provider = ZfsProvider::new();
        let result = provider.cleanup("zfs:inplace:/some/path");

        // Should succeed (no-op)
        assert!(result.is_ok());
    }

    /// Verifies that cleanup removes the temporary clone mountpoint path used
    /// by the ZFS daemon/provider fallback even when the fake dataset cannot
    /// ultimately be destroyed.
    #[test]
    fn test_cleanup_removes_temporary_clone_mountpoint() {
        let _log = std::fs::File::create(format!(
            "/tmp/ah-test-zfs-cleanup-mountpoint-{}.log",
            std::process::id()
        ))
        .expect("create test log");
        let provider = ZfsProvider::new();
        let clone = format!("pool/ds-ah_branch_cleanup_{}", std::process::id());
        let mountpoint = ZfsProvider::temporary_clone_mountpoint(&clone);
        std::fs::create_dir_all(&mountpoint).expect("create temporary clone mountpoint");
        std::fs::write(mountpoint.join("marker"), "temporary mount").expect("write marker");

        let result = provider.cleanup(&format!("zfs:branch:{clone}"));

        assert!(
            result.is_err(),
            "fake ZFS clone deletion should fail instead of being silently ignored"
        );
        assert!(
            !mountpoint.exists(),
            "cleanup must remove temporary ZFS clone mountpoint {}",
            mountpoint.display()
        );
    }

    /// Verifies cleanup executes the whole teardown plan but reports any
    /// failing action instead of returning success while leaving ZFS resources
    /// behind.
    #[test]
    fn zfs_cleanup_plan_reports_failures_after_attempting_all_actions() {
        let _log_path = write_test_log(
            "cleanup-plan-reports-failures",
            "verifies failed cleanup actions are surfaced after the full plan is attempted\n",
        );
        let clone = "pool/work-ah_clone_cleanup_failure";
        let plan = zfs_branch_cleanup_plan(clone).expect("AH-owned clone is cleanable");
        let executor = FailingZfsCleanupExecutor::new(true, true);

        let error = execute_zfs_cleanup_plan(&executor, &plan, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE)
            .expect_err("failed unmount/delete actions must make cleanup fail");

        assert_eq!(executor.actions(), plan);
        let message = error.to_string();
        assert!(
            message.contains("simulated unmount failure"),
            "cleanup error should include unmount failure: {message}"
        );
        assert!(
            message.contains("simulated delete failure"),
            "cleanup error should include delete failure: {message}"
        );
    }

    #[test]
    fn zfs_cow_cleanup_stops_before_origin_after_clone_delete_failure() {
        let log = write_test_log(
            "cow-clone-failure-preserves-origin",
            "failed exact clone deletion must suppress the origin delete action\n",
        );
        let clone = "pool/work-ah_clone_failure";
        let snapshot = "pool/work@origin";
        let plan = zfs_cow_cleanup_plan(snapshot, clone).expect("valid closure plan");
        let executor = FailingZfsCleanupExecutor::new(false, true);

        execute_zfs_cleanup_plan(&executor, &plan, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE)
            .expect_err("clone deletion failure must fail cleanup");

        assert_eq!(
            executor.actions(),
            vec![
                ZfsCleanupAction::Unmount(clone.to_string()),
                ZfsCleanupAction::RemoveDirectory(ZfsProvider::temporary_clone_mountpoint(clone)),
                ZfsCleanupAction::Delete(clone.to_string()),
            ],
            "origin delete must not be attempted; log={}",
            log.display()
        );
    }

    /// Verifies that a failed CoW preparation after snapshot creation rolls
    /// back the snapshot even though no cleanup token was returned.
    #[test]
    fn partial_zfs_cleanup_rolls_back_snapshot_without_token() {
        let recorder = RecordingZfsCleanupExecutor::default();
        let snapshot = "pool/work@ah_snapshot_partial";

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_snapshot(snapshot);
        }

        let actions = recorder.actions();
        write_test_log(
            "partial-snapshot-rollback",
            &format!("actions={actions:#?}\n"),
        );
        assert_eq!(
            actions,
            vec![ZfsCleanupAction::Delete(snapshot.to_string())]
        );
    }

    /// Verifies rollback ordering for a failed CoW preparation after the clone
    /// name has been reserved: unmount/remove/delete clone, then delete snapshot.
    #[test]
    fn partial_zfs_cleanup_deletes_clone_before_snapshot_without_token() {
        let recorder = RecordingZfsCleanupExecutor::default();
        let snapshot = "pool/work@ah_snapshot_partial";
        let clone = "pool/work-ah_clone_partial";

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_snapshot(snapshot);
            partial.track_clone(clone);
        }

        let actions = recorder.actions();
        write_test_log("partial-cow-rollback", &format!("actions={actions:#?}\n"));
        assert_eq!(
            actions,
            zfs_cow_cleanup_plan(snapshot, clone).expect("AH-owned CoW resources are cleanable")
        );
        assert_eq!(
            actions.last(),
            Some(&ZfsCleanupAction::Delete(snapshot.to_string())),
            "snapshot must be destroyed after its clone"
        );
    }

    /// Verifies that successfully prepared workspaces transfer cleanup
    /// responsibility to the returned token instead of rolling back immediately.
    #[test]
    fn partial_zfs_cleanup_disarms_after_success() {
        let recorder = RecordingZfsCleanupExecutor::default();

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_snapshot("pool/work@ah_snapshot_success");
            partial.track_clone("pool/work-ah_clone_success");
            partial.disarm();
        }

        let actions = recorder.actions();
        write_test_log("partial-disarm", &format!("actions={actions:#?}\n"));
        assert!(
            actions.is_empty(),
            "disarmed cleanup must not execute actions"
        );
    }

    /// Verifies that branch rollback deletes only the transient branch clone
    /// and never the source snapshot that the caller asked to branch from.
    #[test]
    fn partial_zfs_branch_cleanup_preserves_source_snapshot() {
        let recorder = RecordingZfsCleanupExecutor::default();
        let source_snapshot = "pool/work@source_snapshot";
        let branch_clone = "pool/work-ah_branch_partial";

        {
            let mut partial = PartialZfsCleanup::new(&recorder);
            partial.track_clone(branch_clone);
        }

        let actions = recorder.actions();
        write_test_log(
            "partial-branch-rollback",
            &format!("source_snapshot={source_snapshot}\nactions={actions:#?}\n"),
        );
        assert_eq!(
            actions,
            zfs_branch_cleanup_plan(branch_clone).expect("AH-owned branch clone is cleanable")
        );
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, ZfsCleanupAction::Delete(target) if target == source_snapshot)),
            "branch rollback must not delete the source snapshot"
        );
    }

    /// Cleanup plans are authorized by their internally-generated lifecycle
    /// token, not a clone name spelling. The daemon allowlist remains the
    /// command boundary for the target itself.
    #[test]
    fn zfs_branch_cleanup_does_not_infer_lifecycle_from_clone_name() {
        let _log_path = write_test_log(
            "branch-cleanup-no-name-lifecycle",
            "verifies branch cleanup token lifecycle, not clone spelling, selects teardown\n",
        );
        let clone = "pool/important_dataset";
        let actions = zfs_branch_cleanup_plan(clone).expect("lifecycle token plans clone cleanup");
        assert_eq!(
            actions,
            vec![
                ZfsCleanupAction::Unmount(clone.to_string()),
                ZfsCleanupAction::Delete(clone.to_string()),
            ],
            "clone spelling must not be used as lifecycle authority"
        );
    }

    /// CoW closure membership is carried by the `zfs:cow:` token emitted at
    /// allocation, not inferred from either member's name.
    #[test]
    fn zfs_cow_cleanup_does_not_infer_lifecycle_from_member_names() {
        let _log_path = write_test_log(
            "cow-cleanup-no-name-lifecycle",
            "verifies CoW lifecycle token retains clone-before-origin ordering\n",
        );
        let actions = zfs_cow_cleanup_plan("pool/work@manual_backup", "pool/important_dataset")
            .expect("lifecycle token plans ephemeral closure");
        assert_eq!(
            actions.last(),
            Some(&ZfsCleanupAction::Delete(
                "pool/work@manual_backup".to_string()
            ))
        );
        assert!(
            matches!(actions.first(), Some(ZfsCleanupAction::Unmount(target)) if target == "pool/important_dataset")
        );
    }

    /// Retained snapshot cleanup receives lifecycle from `SnapshotRef` metadata
    /// rather than classifying a raw snapshot ID by its name.
    #[test]
    fn zfs_retained_snapshot_cleanup_plan_does_not_classify_names() {
        let _log_path = write_test_log(
            "retained-snapshot-cleanup-no-name-lifecycle",
            "verifies retained snapshot plans accept opaque identifiers supplied by SnapshotRef metadata\n",
        );
        let snapshot = "pool/work@manual-label";
        let actions =
            zfs_snapshot_cleanup_plan(snapshot).expect("retained snapshot identifier is nonempty");

        assert_eq!(
            actions,
            vec![ZfsCleanupAction::Delete(snapshot.to_string())]
        );
    }

    /// Empty lifecycle tokens are rejected before an action can be planned.
    #[test]
    fn zfs_retained_snapshot_cleanup_rejects_empty_identifier() {
        let _log_path = write_test_log(
            "retained-snapshot-cleanup-empty-identifier",
            "verifies empty retained SnapshotRef identifiers are rejected\n",
        );
        let result = zfs_snapshot_cleanup_plan("");

        assert!(
            result.is_err(),
            "empty retained identifier must not produce a delete action"
        );
    }

    /// Verifies that generated unique IDs are distinct and contain process ID.
    #[test]
    fn test_generate_unique_id() {
        let id1 = ah_fs_snapshots_traits::generate_unique_id();
        let id2 = ah_fs_snapshots_traits::generate_unique_id();

        // IDs should be different
        assert_ne!(id1, id2);

        // Should contain process ID
        let pid = std::process::id().to_string();
        assert!(id1.contains(&pid));
    }

    // =========================================================================
    // Tests for parse_zfs_mounts_from_output()
    // =========================================================================

    /// Verifies parsing of a single ZFS mount line.
    #[test]
    fn test_parse_zfs_mounts_single_entry() {
        let output = "tank/data on /mnt/data type zfs (rw,xattr,noacl)";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
    }

    /// Verifies parsing of multiple ZFS mounts.
    #[test]
    fn test_parse_zfs_mounts_multiple_entries() {
        let output = "\
tank/data on /mnt/data type zfs (rw,xattr,noacl)
tank/home on /home type zfs (rw,xattr,noacl)
rpool/ROOT/ubuntu on / type zfs (rw,relatime,xattr,posixacl)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
        assert_eq!(mounts.get("tank/home"), Some(&"/home".to_string()));
        assert_eq!(mounts.get("rpool/ROOT/ubuntu"), Some(&"/".to_string()));
    }

    /// Verifies that non-ZFS mount lines are ignored.
    #[test]
    fn test_parse_zfs_mounts_ignores_non_zfs() {
        let output = "\
/dev/sda1 on /boot type ext4 (rw,relatime)
tank/data on /mnt/data type zfs (rw,xattr,noacl)
tmpfs on /tmp type tmpfs (rw,nosuid,nodev)
/dev/sdb1 on /mnt/backup type xfs (rw,relatime)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        // Only the ZFS mount should be included
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
    }

    /// Verifies handling of empty input.
    #[test]
    fn test_parse_zfs_mounts_empty_input() {
        let output = "";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert!(mounts.is_empty());
    }

    /// Verifies handling of input with only whitespace.
    #[test]
    fn test_parse_zfs_mounts_whitespace_only() {
        let output = "   \n\t\n   ";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert!(mounts.is_empty());
    }

    /// Verifies handling of malformed mount lines.
    #[test]
    fn test_parse_zfs_mounts_malformed_lines() {
        let output = "\
this is not a valid mount line
tank/data on /mnt/data type zfs (rw,xattr,noacl)
incomplete mount line
on /somewhere type
/dev/sda1 type ext4";

        let mounts = super::parse_zfs_mounts_from_output(output);

        // Only the valid ZFS line should be parsed
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts.get("tank/data"), Some(&"/mnt/data".to_string()));
    }

    /// Verifies handling of ZFS pools with nested datasets.
    #[test]
    fn test_parse_zfs_mounts_nested_datasets() {
        let output = "\
rpool on /rpool type zfs (rw,relatime)
rpool/data on /rpool/data type zfs (rw,relatime)
rpool/data/subdir on /rpool/data/subdir type zfs (rw,relatime)
rpool/data/subdir/deep on /custom/mount type zfs (rw,relatime)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 4);
        assert_eq!(mounts.get("rpool"), Some(&"/rpool".to_string()));
        assert_eq!(mounts.get("rpool/data"), Some(&"/rpool/data".to_string()));
        assert_eq!(
            mounts.get("rpool/data/subdir"),
            Some(&"/rpool/data/subdir".to_string())
        );
        // Legacy mountpoint - different from dataset path
        assert_eq!(
            mounts.get("rpool/data/subdir/deep"),
            Some(&"/custom/mount".to_string())
        );
    }

    /// Verifies that mount options don't affect parsing.
    #[test]
    fn test_parse_zfs_mounts_various_options() {
        let output = "\
tank/simple on /simple type zfs (rw)
tank/full on /full type zfs (rw,relatime,xattr,posixacl,atime,compression=lz4)
tank/ro on /readonly type zfs (ro,noexec,nosuid)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts.get("tank/simple"), Some(&"/simple".to_string()));
        assert_eq!(mounts.get("tank/full"), Some(&"/full".to_string()));
        assert_eq!(mounts.get("tank/ro"), Some(&"/readonly".to_string()));
    }

    /// Verifies handling of mountpoints with special characters.
    /// Note: Real mount output doesn't have spaces in paths as-is, but we test robustness.
    #[test]
    fn test_parse_zfs_mounts_special_mountpoint_chars() {
        // Mountpoints with dashes and underscores work fine
        let output = "tank/user-data on /mnt/user-data_backup type zfs (rw)";
        let mounts = super::parse_zfs_mounts_from_output(output);

        assert_eq!(mounts.len(), 1);
        assert_eq!(
            mounts.get("tank/user-data"),
            Some(&"/mnt/user-data_backup".to_string())
        );
    }

    /// Verifies that input with no ZFS mounts returns empty map.
    #[test]
    fn test_parse_zfs_mounts_no_zfs_in_system() {
        let output = "\
/dev/nvme0n1p1 on /boot/efi type vfat (rw,relatime,fmask=0077,dmask=0077)
/dev/nvme0n1p2 on / type ext4 (rw,relatime,errors=remount-ro)
tmpfs on /run type tmpfs (rw,nosuid,nodev,mode=755)
/dev/sda1 on /mnt/data type ext4 (rw,relatime)";

        let mounts = super::parse_zfs_mounts_from_output(output);

        assert!(mounts.is_empty());
    }

    #[test]
    fn listed_snapshot_without_client_lifecycle_reaches_authoritative_cleanup() {
        let log = write_test_log(
            "listed-snapshot-without-client-lifecycle",
            "missing client metadata must not preempt the daemon local-property check\n",
        );
        let mut snap = SnapshotRef {
            id: "pool/work@listed".to_string(),
            label: Some("listed".to_string()),
            provider: SnapshotProviderKind::Zfs,
            meta: HashMap::new(),
        };
        validate_zfs_snapshot_client_lifecycle(&snap).unwrap_or_else(|error| {
            panic!(
                "missing metadata must reach authoritative cleanup: {error}; log={}",
                log.display()
            )
        });

        snap.meta.insert(
            "zfs_lifecycle".to_string(),
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.to_string(),
        );
        assert!(
            validate_zfs_snapshot_client_lifecycle(&snap).is_err(),
            "explicit conflicting metadata must add protection; log={}",
            log.display()
        );
    }
}
