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
use thiserror::Error;
use uuid::Uuid;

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
#[derive(Debug)]
pub struct TestZfsChildDataset {
    /// Full ZFS dataset name (e.g., `AH_test_zfs/test_dataset/sp_zfs_list_12345`).
    pub dataset: String,
    /// Filesystem mount point of the child dataset.
    pub mount_point: PathBuf,
    armed: bool,
}

/// A host capability needed by a ZFS integration test is unavailable.
///
/// Callers may convert only this typed error into a tracked test skip. Other
/// errors (malformed command output, invariant failures, or failed cleanup)
/// remain hard failures so product defects are not hidden as environment gaps.
#[derive(Debug, Error)]
#[error("ZFS test capability unavailable: {reason}")]
pub struct ZfsCapabilityUnavailable {
    reason: String,
}

/// Return whether a ZFS harness error represents a genuine host capability gap.
pub fn is_zfs_capability_unavailable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ZfsCapabilityUnavailable>().is_some()
}

#[derive(Debug)]
struct ZfsCommandResult {
    success: bool,
    stdout: String,
    stderr: String,
}

trait ZfsCommandRunner {
    fn run(&mut self, args: &[&str]) -> Result<ZfsCommandResult>;
}

struct SystemZfsCommandRunner;

impl ZfsCommandRunner for SystemZfsCommandRunner {
    fn run(&mut self, args: &[&str]) -> Result<ZfsCommandResult> {
        let output = Command::new("zfs")
            .args(args)
            .output()
            .with_context(|| format!("failed to run `zfs {}`", args.join(" ")))?;
        Ok(ZfsCommandResult {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

fn query_zfs_property(
    runner: &mut impl ZfsCommandRunner,
    dataset: &str,
    property: &str,
) -> Result<String> {
    let output = runner.run(&["get", "-H", "-o", "value", property, dataset])?;
    if !output.success {
        anyhow::bail!(
            "failed to query ZFS {property} for '{dataset}': {}",
            output.stderr.trim()
        );
    }
    Ok(output.stdout.trim().to_string())
}

/// Return whether a ZFS diagnostic describes a genuine host capability gap.
///
/// Keep this deliberately narrow: data corruption, I/O errors, quota failures,
/// and malformed configuration must remain hard test failures.
pub fn is_zfs_capability_diagnostic(stderr: &str) -> bool {
    let diagnostic = stderr.to_ascii_lowercase();
    [
        "permission denied",
        "insufficient privileges",
        "operation not permitted",
        "not supported",
        "unsupported",
        "must be run as root",
        "only be mounted by root",
        "requires root",
    ]
    .iter()
    .any(|needle| diagnostic.contains(needle))
}

fn ensure_dataset_mounted_with_runner(
    runner: &mut impl ZfsCommandRunner,
    dataset: &str,
) -> Result<PathBuf> {
    let mountpoint = query_zfs_property(runner, dataset, "mountpoint")?;
    if mountpoint.is_empty() || matches!(mountpoint.as_str(), "-" | "legacy" | "none") {
        anyhow::bail!("ZFS dataset '{dataset}' has unusable mountpoint {mountpoint:?}");
    }

    let mut mounted = query_zfs_property(runner, dataset, "mounted")?;
    let mut mount_result = None;
    if mounted != "yes" {
        let mount = runner.run(&["mount", dataset])?;
        mount_result = Some(mount);
        mounted = query_zfs_property(runner, dataset, "mounted")?;
    }

    if mounted != "yes" {
        let mount = mount_result.as_ref().expect("unmounted dataset attempted a mount");
        if !mount.success && is_zfs_capability_diagnostic(&mount.stderr) {
            return Err(ZfsCapabilityUnavailable {
                reason: format!(
                    "dataset '{dataset}' was created but remains mounted={mounted:?}; \
                     this host cannot mount delegated child datasets (`zfs mount` stderr={:?})",
                    mount.stderr.trim()
                ),
            }
            .into());
        }
        anyhow::bail!(
            "ZFS dataset '{dataset}' remains mounted={mounted:?} after `zfs mount` \
             (success={}, stderr={:?})",
            mount.success,
            mount.stderr.trim()
        );
    }

    let mount_point = PathBuf::from(mountpoint);
    if !mount_point.is_dir() {
        anyhow::bail!(
            "ZFS dataset '{dataset}' reports mounted=yes but mountpoint {} is not a directory",
            mount_point.display()
        );
    }
    Ok(mount_point)
}

fn destroy_dataset_with_runner(runner: &mut impl ZfsCommandRunner, dataset: &str) -> Result<()> {
    let output = runner.run(&["destroy", "-r", dataset])?;
    if !output.success {
        anyhow::bail!(
            "failed to destroy ZFS test dataset '{dataset}': {}",
            output.stderr.trim()
        );
    }
    Ok(())
}

fn cleanup_created_dataset_after_error(
    runner: &mut impl ZfsCommandRunner,
    dataset: &str,
    error: anyhow::Error,
) -> anyhow::Error {
    match destroy_dataset_with_runner(runner, dataset) {
        Ok(()) => error,
        Err(cleanup_error) => anyhow::anyhow!(
            "{error:#}; additionally failed to clean ZFS dataset '{dataset}': {cleanup_error:#}"
        ),
    }
}

fn create_child_dataset_with_runner(
    runner: &mut impl ZfsCommandRunner,
    parent_dataset: &str,
    unique_name: &str,
) -> Result<TestZfsChildDataset> {
    let dataset = format!("{parent_dataset}/{unique_name}");
    let create = runner.run(&["create", &dataset])?;
    if !create.success {
        if is_zfs_capability_diagnostic(&create.stderr) {
            return Err(ZfsCapabilityUnavailable {
                reason: format!(
                    "cannot create child dataset '{dataset}' under '{parent_dataset}': {}",
                    create.stderr.trim()
                ),
            }
            .into());
        }
        anyhow::bail!(
            "failed to create ZFS child dataset '{dataset}' under '{parent_dataset}': {}",
            create.stderr.trim()
        );
    }

    let mount_point = match ensure_dataset_mounted_with_runner(runner, &dataset) {
        Ok(path) => path,
        Err(error) => {
            return Err(cleanup_created_dataset_after_error(runner, &dataset, error));
        }
    };

    Ok(TestZfsChildDataset {
        dataset,
        mount_point,
        armed: true,
    })
}

impl TestZfsChildDataset {
    /// Create a new child dataset with a UUID-derived unique name.
    ///
    /// Requires the shared test filesystem to be available (via `just create-test-filesystems`)
    /// and the current user to have delegated ZFS permissions on the test dataset.
    pub fn new(name: &str) -> Result<Self> {
        // This validates that the shared parent itself is mounted before trying
        // to create a child. Child mountability is checked independently below:
        // delegated `zfs create` can succeed while the kernel denies mounting.
        let _parent_mount = get_zfs_test_mount_point()?;
        let parent_dataset = test_zfs_dataset_path();
        let unique_name = format!("{name}_{}", Uuid::new_v4().simple());
        create_child_dataset_with_runner(&mut SystemZfsCommandRunner, &parent_dataset, &unique_name)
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

    /// Destroy the child dataset now and report cleanup failures.
    ///
    /// Drop remains an unwind/early-return fallback, but successful tests use
    /// this method so cleanup is part of the asserted result.
    pub fn destroy(mut self) -> Result<()> {
        destroy_dataset_with_runner(&mut SystemZfsCommandRunner, &self.dataset)?;
        self.armed = false;
        Ok(())
    }
}

/// Validate that an existing dataset is mounted and return its mountpoint.
///
/// This is used for clones, which are created separately from the source child
/// dataset and therefore need their own mount-capability check.
pub fn ensure_zfs_dataset_mounted(dataset: &str) -> Result<PathBuf> {
    ensure_dataset_mounted_with_runner(&mut SystemZfsCommandRunner, dataset)
}

impl Drop for TestZfsChildDataset {
    fn drop(&mut self) {
        if self.armed {
            let _ = Command::new("zfs").args(["destroy", "-r", &self.dataset]).status();
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct FakeZfsRunner {
        responses: VecDeque<ZfsCommandResult>,
        commands: Vec<String>,
    }

    impl ZfsCommandRunner for FakeZfsRunner {
        fn run(&mut self, args: &[&str]) -> Result<ZfsCommandResult> {
            self.commands.push(format!("zfs {}", args.join(" ")));
            self.responses
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("unexpected command: zfs {}", args.join(" ")))
        }
    }

    fn output(
        success: bool,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) -> ZfsCommandResult {
        ZfsCommandResult {
            success,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn write_zfs_test_log(test_name: &str, contents: &str) -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("test harness must be nested below the workspace root");
        let log_dir = workspace.join("target/test-logs/fs-snapshots-test-harness");
        std::fs::create_dir_all(&log_dir).expect("create ZFS test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let path = log_dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write ZFS test log");
        path
    }

    #[test]
    fn child_create_success_but_mounted_no_is_unavailable_and_destroyed() {
        let mount = tempfile::tempdir().expect("create fake ZFS mountpoint");
        let dataset = "pool/tests/child";
        let mut runner = FakeZfsRunner {
            responses: VecDeque::from([
                output(true, "", ""),
                output(true, format!("{}\n", mount.path().display()), ""),
                output(true, "no\n", ""),
                output(false, "", "Insufficient privileges"),
                output(true, "no\n", ""),
                output(true, "", ""),
            ]),
            commands: Vec::new(),
        };

        let result = create_child_dataset_with_runner(&mut runner, "pool/tests", "child");
        let error = result.expect_err("unmounted child must not be returned as usable");
        let mut unknown_mount_runner = FakeZfsRunner {
            responses: VecDeque::from([
                output(true, "", ""),
                output(true, format!("{}\n", mount.path().display()), ""),
                output(true, "no\n", ""),
                output(false, "", "I/O error while mounting dataset"),
                output(true, "no\n", ""),
                output(true, "", ""),
            ]),
            commands: Vec::new(),
        };
        let unknown_mount_error =
            create_child_dataset_with_runner(&mut unknown_mount_runner, "pool/tests", "io-child")
                .expect_err("unknown mount failures must remain hard errors");
        let mut unknown_create_runner = FakeZfsRunner {
            responses: VecDeque::from([output(false, "", "dataset quota exceeded")]),
            commands: Vec::new(),
        };
        let unknown_create_error = create_child_dataset_with_runner(
            &mut unknown_create_runner,
            "pool/tests",
            "quota-child",
        )
        .expect_err("unknown create failures must remain hard errors");
        let transcript = format!(
            "capability_case_commands:\n{}\ncapability_error:\n{error:#}\n\n\
             unknown_mount_commands:\n{}\nunknown_mount_error:\n{unknown_mount_error:#}\n\n\
             unknown_create_commands:\n{}\nunknown_create_error:\n{unknown_create_error:#}\n",
            runner.commands.join("\n"),
            unknown_mount_runner.commands.join("\n"),
            unknown_create_runner.commands.join("\n"),
        );
        let log = write_zfs_test_log("zfs-child-mount-state", &transcript);
        let size = std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0);
        let hint = format!("test log available at {} ({size} bytes)", log.display());
        let expected_cleanup = format!("zfs destroy -r {dataset}");

        assert!(
            is_zfs_capability_unavailable(&error),
            "unmounted delegated child must be classified as a capability gap; {hint}"
        );
        assert_eq!(
            runner.commands.last().map(String::as_str),
            Some(expected_cleanup.as_str()),
            "failed mount validation must destroy the created dataset; {hint}"
        );
        assert!(
            runner.responses.is_empty(),
            "the regression must exercise every simulated command; {hint}"
        );
        assert!(
            !is_zfs_capability_unavailable(&unknown_mount_error),
            "I/O mount failures must not become capability skips; {hint}"
        );
        assert_eq!(
            unknown_mount_runner.commands.last().map(String::as_str),
            Some("zfs destroy -r pool/tests/io-child"),
            "unknown mount failures must still clean their dataset; {hint}"
        );
        assert!(
            !is_zfs_capability_unavailable(&unknown_create_error),
            "quota/create failures must not become capability skips; {hint}"
        );
        assert_eq!(
            unknown_create_runner.commands,
            vec!["zfs create pool/tests/quota-child".to_string()],
            "failed create must not claim or destroy a dataset it never created; {hint}"
        );
    }
}
