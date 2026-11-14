// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared test configuration constants.
//!
//! This module centralizes configuration constants used for testing,
//! corresponding to the values defined in scripts/test-filesystems-config.sh.
//!
//! These constants ensure consistency across different test modules and avoid
//! duplication of hardcoded paths.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;

/// Cache directory for test filesystem backing files
pub fn cache_dir() -> PathBuf {
    std::env::var("HOME")
        .map(|home| PathBuf::from(home).join(".cache/agent-harbor"))
        .unwrap_or_else(|_| PathBuf::from("/tmp/agent-harbor-cache"))
}

/// ZFS configuration
pub mod zfs {
    use super::cache_dir;
    use ah_process_output::ReliableOutput;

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
        let output = match std::process::Command::new("zpool")
            .args(["list", "-H", "-o", "name"])
            .reliable_output()
        {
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
    let dataset_path = zfs::dataset_path();

    // Get the mountpoint using zfs get command (same as check-test-filesystems.sh)
    let output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint", &dataset_path])
        .reliable_output()?;

    let mountpoint = checked_zfs_property(&dataset_path, "mountpoint", output)?;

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
        .reliable_output()?;

    let mounted = checked_zfs_property(&dataset_path, "mounted", mounted_output)?;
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

    Ok(std::path::PathBuf::from(mountpoint))
}

fn checked_zfs_property(
    dataset_path: &str,
    property: &str,
    output: std::process::Output,
) -> Result<String, anyhow::Error> {
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "Failed to get ZFS {property} for dataset {dataset_path} (status {}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

/// A child dataset of the ZFS test dataset that one test owns, created through
/// the snapshots daemon with this deployment's AH identity.
///
/// A retained ZFS snapshot is taken only of a dataset the session owns
/// (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "What a retained ZFS
/// snapshot may capture"), so a test that snapshots a working directory needs
/// one of its own rather than a subdirectory of the shared test dataset — the
/// shape of the leak. Drop destroys the snapshots below it and then the
/// dataset, through the daemon's exact operations.
#[cfg(unix)]
pub struct OwnedZfsTestDataset {
    /// The child dataset's name.
    pub dataset: String,
    /// Where it is mounted.
    pub mountpoint: PathBuf,
    socket: PathBuf,
    owner: String,
    branch: String,
    lease_id: String,
}

#[cfg(unix)]
impl OwnedZfsTestDataset {
    /// Create `<test dataset>/ah_test_<tag>_<unique>` through the daemon at
    /// `socket`, owned by `AH_DEPLOYMENT_ID` (default `ah-local`).
    pub fn create(socket: &std::path::Path, tag: &str) -> Result<Self, anyhow::Error> {
        use ah_fs_snapshots_daemon::types::{
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsResourceIdentity,
        };
        let unique = format!(
            "{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let dataset = format!("{}/ah_test_{tag}_{unique}", zfs::dataset_path());
        let owner = std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string());
        let branch = format!("test-dataset-{tag}-{unique}");
        let lease_id = format!("zfs-test-dataset-{tag}-{unique}");
        let identity = ZfsResourceIdentity {
            owner: owner.clone().into_bytes(),
            branch: branch.clone().into_bytes(),
            lease_id: lease_id.clone().into_bytes(),
            lease_expires_epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                + 24 * 3600,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let mountpoint = ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(socket)
            .create_zfs_owned(&dataset, identity)
            .map_err(|error| anyhow::anyhow!("create owned test dataset {dataset}: {error}"))?;
        Ok(Self {
            dataset,
            mountpoint: PathBuf::from(mountpoint),
            socket: socket.to_path_buf(),
            owner,
            branch,
            lease_id,
        })
    }
}

#[cfg(unix)]
impl Drop for OwnedZfsTestDataset {
    fn drop(&mut self) {
        use ah_fs_snapshots_daemon::types::{
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsExactResourcePolicy,
        };
        let client = ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(&self.socket);
        // The snapshots first: a dataset with snapshots cannot be destroyed.
        if let Ok(out) = Command::new("zfs")
            .args([
                "list",
                "-H",
                "-p",
                "-r",
                "-t",
                "snapshot",
                "-o",
                "name,ah:owner,ah:branch,ah:lease-id,ah:lifecycle",
                &self.dataset,
            ])
            .reliable_output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let fields: Vec<&str> = line.split('\t').collect();
                if fields.len() != 5 || fields[1] == "-" {
                    continue;
                }
                let _ = client.delete_zfs_exact(
                    fields[0],
                    ZfsExactResourcePolicy {
                        owner: fields[1].as_bytes().to_vec(),
                        branch: fields[2].as_bytes().to_vec(),
                        lease_id: fields[3].as_bytes().to_vec(),
                        lifecycle: fields[4].as_bytes().to_vec(),
                    },
                );
            }
        }
        let policy = || ZfsExactResourcePolicy {
            owner: self.owner.clone().into_bytes(),
            branch: self.branch.clone().into_bytes(),
            lease_id: self.lease_id.clone().into_bytes(),
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let _ = client.unmount_zfs_exact(&self.dataset, policy());
        let _ = client.delete_zfs_exact(&self.dataset, policy());
    }
}

/// Require the current user to have the complete delegation needed by ZFS
/// snapshot integration tests.
///
/// The authoritative permission parser lives in the test-filesystem shell
/// tooling because `zfs allow` has no machine-readable output format. Keeping
/// this Rust preflight as a strict script invocation prevents the integration
/// test and the developer-facing readiness check from drifting apart.
pub fn require_zfs_test_delegation(dataset_path: &str) -> Result<(), anyhow::Error> {
    let checker = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("scripts/check-zfs-test-delegation.sh");
    require_zfs_test_delegation_with_checker(&checker, dataset_path)
}

fn require_zfs_test_delegation_with_checker(
    checker: &std::path::Path,
    dataset_path: &str,
) -> Result<(), anyhow::Error> {
    let output =
        Command::new("bash")
            .arg(checker)
            .arg(dataset_path)
            .reliable_output()
            .map_err(|error| {
                anyhow::anyhow!(
                    "Failed to execute ZFS delegation readiness checker {}: {error}",
                    checker.display()
                )
            })?;

    if output.status.success() {
        return Ok(());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let readiness = if output.status.code() == Some(1) {
        "has incomplete delegation"
    } else {
        "delegation could not be verified"
    };
    Err(anyhow::anyhow!(
        "ZFS test dataset {dataset_path} {readiness} for snapshot integration tests (checker status {}).\nstdout:\n{}\nstderr:\n{}",
        output.status,
        stdout.trim(),
        stderr.trim()
    ))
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

#[cfg(test)]
mod tests {
    use super::{checked_zfs_property, require_zfs_test_delegation_with_checker};
    use ah_process_output::ReliableOutput;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_test_log(test_name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/ah-cli-test-config");
        fs::create_dir_all(&directory).expect("create test log directory");
        directory.join(format!("{test_name}-{}-{nonce}.log", std::process::id()))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_delegation_preflight_propagates_incomplete_environment() {
        let temp = tempfile::tempdir().expect("create temporary checker directory");
        let checker = temp.path().join("checker.sh");
        let invocation_log = temp.path().join("checker.sh.args");
        fs::write(
            &checker,
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$1\" > \"$0.args\"\necho \"Missing delegated permissions: clone,userprop\" >&2\necho \"Run 'just create-test-filesystems' to repair the ZFS test environment.\" >&2\nexit 1\n",
        )
        .expect("write fake readiness checker");

        let result =
            require_zfs_test_delegation_with_checker(&checker, "rpool/AH_test_zfs/test_dataset");
        let error = result.expect_err("incomplete ZFS delegation must fail preflight");
        let invocation = fs::read_to_string(&invocation_log).expect("read checker invocation");
        let error_text = error.to_string();
        let test_log = unique_test_log("zfs-delegation-preflight-incomplete");
        fs::write(
            &test_log,
            format!("invocation={invocation}error={error_text}\n"),
        )
        .expect("write full test log");

        assert_eq!(invocation.trim(), "rpool/AH_test_zfs/test_dataset");
        assert!(
            error_text.contains("Missing delegated permissions: clone,userprop"),
            "preflight error must preserve the exact missing delegation; log={}",
            test_log.display()
        );
        assert!(
            error_text.contains("has incomplete delegation")
                && !error_text.contains("delegation could not be verified"),
            "preflight must classify a conclusive missing grant as incomplete; log={}",
            test_log.display()
        );
        assert!(
            error_text.contains("just create-test-filesystems"),
            "preflight error must preserve actionable remediation; log={}",
            test_log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_delegation_preflight_preserves_one_literal_dataset_argument() {
        let temp = tempfile::tempdir().expect("create temporary checker directory");
        let checker = temp.path().join("checker with spaces.sh");
        let invocation_log = temp.path().join("checker with spaces.sh.args");
        fs::write(
            &checker,
            "#!/usr/bin/env bash\nprintf '%s\\0' \"$@\" > \"$0.args\"\nexit 0\n",
        )
        .expect("write fake readiness checker");
        let marker = temp.path().join("injected");
        let dataset = format!("rpool/test dataset;touch {}", marker.display());

        require_zfs_test_delegation_with_checker(&checker, &dataset)
            .expect("successful checker must pass preflight");
        let invocation = fs::read(&invocation_log).expect("read checker invocation");
        let test_log = unique_test_log("zfs-delegation-preflight-literal-argument");
        fs::write(&test_log, &invocation).expect("write full test log");

        assert_eq!(invocation, format!("{dataset}\0").as_bytes());
        assert!(
            !marker.exists(),
            "dataset argument must never be interpreted by a shell; log={}",
            test_log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_delegation_preflight_preserves_inconclusive_checker_status() {
        let temp = tempfile::tempdir().expect("create temporary checker directory");
        let checker = temp.path().join("checker.sh");
        fs::write(
            &checker,
            "#!/usr/bin/env bash\necho 'Failed to inspect ZFS permissions' >&2\nexit 2\n",
        )
        .expect("write fake readiness checker");

        let error = require_zfs_test_delegation_with_checker(&checker, "rpool/test")
            .expect_err("inconclusive checker must fail preflight");
        let error_text = error.to_string();
        let test_log = unique_test_log("zfs-delegation-preflight-inconclusive");
        fs::write(&test_log, format!("{error_text}\n")).expect("write full test log");

        assert!(
            // Rust renders `ExitStatus` as "exit status: 2" on unix and
            // "exit code: 2" on Windows. Accept both spellings of the SAME
            // status rather than asserting one platform's wording — the
            // contract is that the distinct code survives, and
            // `agentharborfs-e2e-tests/src/lib.rs` already pins statuses this way.
            error_text.contains("exit status: 2") || error_text.contains("exit code: 2"),
            "preflight must preserve the distinct checker status; log={}",
            test_log.display()
        );
        assert!(
            error_text.contains("Failed to inspect ZFS permissions"),
            "preflight must preserve the inspection failure; log={}",
            test_log.display()
        );
        assert!(
            error_text.contains("delegation could not be verified")
                && !error_text.contains("has incomplete delegation"),
            "preflight must not misclassify inconclusive inspection as incomplete; log={}",
            test_log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_mounted_property_command_failure_is_not_treated_as_mounted() {
        let output = std::process::Command::new("bash")
            .args(["-c", "printf 'permission denied' >&2; exit 17"])
            .reliable_output()
            .expect("run property command fixture");

        // Capture the status's OWN rendering before `output` is moved: Rust
        // formats `ExitStatus` as "exit status: 17" on unix but "exit code: 17"
        // on Windows, so hardcoding either spelling asserts the platform rather
        // than the contract. Comparing against the same Display the production
        // code formats is exact on every platform and cannot drift.
        let status_text = output.status.to_string();

        let error = checked_zfs_property("rpool/test", "mounted", output)
            .expect_err("failed mounted inspection must not be treated as mounted");
        let error_text = error.to_string();
        let test_log = unique_test_log("zfs-mounted-property-command-failure");
        fs::write(&test_log, format!("{error_text}\n")).expect("write full test log");

        assert!(
            error_text.contains("ZFS mounted"),
            "error must identify the failed property; log={}",
            test_log.display()
        );
        assert!(
            error_text.contains(&status_text) && error_text.contains("permission denied"),
            "error must preserve command status and diagnostics; log={}",
            test_log.display()
        );
    }
}
