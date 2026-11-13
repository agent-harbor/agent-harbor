// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZFS-specific helpers used by the harness driver.
//!
//! This module mirrors the legacy ZFS test utilities so that we can stand up
//! temporary pools inside the external harness process and exercise the ZFS
//! snapshot provider end-to-end in the same way the original Rust tests did.

// The privileged snapshots daemon client is unix-only (its transport is gated
// `#[cfg(unix)]` in `ah-fs-snapshots-daemon`). ZFS itself is a unix filesystem,
// so every daemon-routed code path below is unix-only; Windows keeps the type
// (the `zfs` feature is enabled cross-platform for detection helpers) but its
// daemon-backed operations report the capability as unavailable.
#[cfg(unix)]
use ah_fs_snapshots_daemon::client::DaemonClient;
#[cfg(unix)]
use ah_fs_snapshots_daemon::types::{
    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsResourceIdentity, ZfsResourcePolicy,
};
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};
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

#[derive(Debug)]
struct ZfsCommandOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

trait ZfsCommandRunner {
    fn run(&self, args: &[&str]) -> Result<ZfsCommandOutput>;
}

struct SystemZfsCommandRunner;

impl ZfsCommandRunner for SystemZfsCommandRunner {
    fn run(&self, args: &[&str]) -> Result<ZfsCommandOutput> {
        let output = Command::new("zfs")
            .args(args)
            .reliable_output()
            .with_context(|| format!("failed to invoke zfs {}", args.join(" ")))?;
        Ok(ZfsCommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopedZfsResourceKind {
    Dataset,
    Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScopedZfsResource {
    name: String,
    kind: ScopedZfsResourceKind,
}

fn resource_dataset(name: &str) -> &str {
    name.split_once('@').map_or(name, |(dataset, _)| dataset)
}

fn dataset_is_within(dataset: &str, root: &str) -> bool {
    dataset == root || dataset.strip_prefix(root).is_some_and(|suffix| suffix.starts_with('/'))
}

fn dataset_is_strict_child(dataset: &str, parent: &str) -> bool {
    dataset != parent && dataset_is_within(dataset, parent)
}

fn parse_scoped_zfs_inventory(output: &str) -> Result<Vec<ScopedZfsResource>> {
    let mut seen = HashSet::new();
    let mut resources = Vec::new();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let name = line.trim();
        if name.split_whitespace().count() != 1 || !seen.insert(name.to_string()) {
            anyhow::bail!("malformed or duplicate ZFS test inventory row {name:?}");
        }
        resources.push(ScopedZfsResource {
            name: name.to_string(),
            kind: if name.contains('@') {
                ScopedZfsResourceKind::Snapshot
            } else {
                ScopedZfsResourceKind::Dataset
            },
        });
    }
    Ok(resources)
}

fn parse_zfs_origins(output: &str) -> Result<HashMap<String, String>> {
    let mut origins = HashMap::new();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 2 || fields[0].is_empty() || origins.contains_key(fields[0]) {
            anyhow::bail!("malformed or duplicate ZFS clone-origin row {line:?}");
        }
        if !fields[1].is_empty() && fields[1] != "-" {
            origins.insert(fields[0].to_string(), fields[1].to_string());
        }
    }
    Ok(origins)
}

fn scoped_zfs_cleanup_order(
    parent: &str,
    root: &str,
    inventory: &[ScopedZfsResource],
    origins: &HashMap<String, String>,
) -> Result<Vec<ScopedZfsResource>> {
    if parent.is_empty()
        || root.is_empty()
        || parent.contains('@')
        || root.contains('@')
        || !dataset_is_strict_child(root, parent)
    {
        anyhow::bail!(
            "refusing ZFS test cleanup outside a strict child of configured parent {parent:?}: {root:?}"
        );
    }

    let inventory_names: HashSet<&str> = inventory.iter().map(|item| item.name.as_str()).collect();
    let mut closure_roots = BTreeSet::from([root.to_string()]);
    let mut target_names = HashSet::new();

    loop {
        let mut changed = false;
        for resource in inventory {
            let dataset = resource_dataset(&resource.name);
            if closure_roots.iter().any(|closure| dataset_is_within(dataset, closure))
                && target_names.insert(resource.name.clone())
            {
                changed = true;
            }
        }
        for (clone, origin) in origins {
            if target_names.contains(origin)
                && dataset_is_strict_child(clone, parent)
                && inventory_names.contains(clone.as_str())
                && closure_roots.insert(clone.clone())
            {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let targets: Vec<ScopedZfsResource> = inventory
        .iter()
        .filter(|resource| target_names.contains(&resource.name))
        .cloned()
        .collect();
    if targets
        .iter()
        .any(|resource| !dataset_is_strict_child(resource_dataset(&resource.name), parent))
    {
        anyhow::bail!("computed ZFS test cleanup closure escaped configured parent {parent:?}");
    }

    // Build a dependency DAG where every edge points from the resource that
    // must be deleted first to the resource that depends on its absence.
    let mut edges: Vec<HashSet<usize>> = vec![HashSet::new(); targets.len()];
    let mut indegree = vec![0usize; targets.len()];
    let by_name: HashMap<&str, usize> = targets
        .iter()
        .enumerate()
        .map(|(index, resource)| (resource.name.as_str(), index))
        .collect();
    for (left_index, left) in targets.iter().enumerate() {
        if left.kind == ScopedZfsResourceKind::Snapshot {
            if let Some(&dataset_index) = by_name.get(resource_dataset(&left.name)) {
                if edges[left_index].insert(dataset_index) {
                    indegree[dataset_index] += 1;
                }
            }
        }
        if left.kind == ScopedZfsResourceKind::Dataset {
            for (right_index, right) in targets.iter().enumerate() {
                if right.kind == ScopedZfsResourceKind::Dataset
                    && dataset_is_strict_child(&left.name, &right.name)
                    && edges[left_index].insert(right_index)
                {
                    indegree[right_index] += 1;
                }
            }
            if let Some(origin) = origins.get(&left.name) {
                if let Some(&origin_index) = by_name.get(origin.as_str()) {
                    if edges[left_index].insert(origin_index) {
                        indegree[origin_index] += 1;
                    }
                }
            }
        }
    }

    let mut ready: BTreeSet<(std::cmp::Reverse<usize>, String, usize)> = targets
        .iter()
        .enumerate()
        .filter(|(index, _)| indegree[*index] == 0)
        .map(|(index, resource)| {
            (
                std::cmp::Reverse(resource_dataset(&resource.name).matches('/').count()),
                resource.name.clone(),
                index,
            )
        })
        .collect();
    let mut order = Vec::with_capacity(targets.len());
    while let Some(item) = ready.pop_first() {
        let index = item.2;
        order.push(targets[index].clone());
        let mut dependants: Vec<usize> = edges[index].iter().copied().collect();
        dependants.sort_unstable();
        for dependant in dependants {
            indegree[dependant] -= 1;
            if indegree[dependant] == 0 {
                let resource = &targets[dependant];
                ready.insert((
                    std::cmp::Reverse(resource_dataset(&resource.name).matches('/').count()),
                    resource.name.clone(),
                    dependant,
                ));
            }
        }
    }
    if order.len() != targets.len() {
        anyhow::bail!("cyclic ZFS test cleanup dependency graph; refusing mutation");
    }
    Ok(order)
}

fn scoped_zfs_cleanup_order_with_runner(
    parent: &str,
    root: &str,
    runner: &dyn ZfsCommandRunner,
) -> Result<Vec<ScopedZfsResource>> {
    // Validate the caller-supplied scope before invoking even a read command.
    if !dataset_is_strict_child(root, parent) || parent.contains('@') || root.contains('@') {
        anyhow::bail!("refusing unscoped ZFS test cleanup for {root:?} under {parent:?}");
    }
    let list_args = [
        "list",
        "-H",
        "-p",
        "-r",
        "-t",
        "filesystem,snapshot",
        "-o",
        "name",
        parent,
    ];
    let inventory_output = runner.run(&list_args)?;
    if !inventory_output.success {
        anyhow::bail!(
            "failed to inventory configured ZFS test parent {parent}: {}",
            inventory_output.stderr.trim()
        );
    }
    let origin_args = [
        "get",
        "-H",
        "-p",
        "-o",
        "name,value",
        "-t",
        "filesystem",
        "-r",
        "origin",
        parent,
    ];
    let origin_output = runner.run(&origin_args)?;
    if !origin_output.success {
        anyhow::bail!(
            "failed to inventory ZFS clone origins: {}",
            origin_output.stderr.trim()
        );
    }
    let inventory = parse_scoped_zfs_inventory(&inventory_output.stdout)?;
    let origins = parse_zfs_origins(&origin_output.stdout)?;
    scoped_zfs_cleanup_order(parent, root, &inventory, &origins)
}

fn cleanup_scoped_zfs_test_dataset_with_runner(
    parent: &str,
    root: &str,
    runner: &dyn ZfsCommandRunner,
) -> Result<()> {
    let order = scoped_zfs_cleanup_order_with_runner(parent, root, runner)?;
    let target_names: HashSet<String> =
        order.iter().map(|resource| resource.name.clone()).collect();
    for resource in order {
        if resource.kind == ScopedZfsResourceKind::Dataset {
            // Best-effort exact unmount; `zfs destroy` is the authoritative
            // operation and reports a busy target without widening scope.
            let _ = runner.run(&["unmount", &resource.name]);
        }
        let output = runner.run(&["destroy", &resource.name])?;
        if !output.success {
            anyhow::bail!(
                "exact ZFS test cleanup failed for {}: {}",
                resource.name,
                output.stderr.trim()
            );
        }
    }
    let confirmation = runner.run(&[
        "list",
        "-H",
        "-p",
        "-r",
        "-t",
        "filesystem,snapshot",
        "-o",
        "name",
        parent,
    ])?;
    if !confirmation.success {
        anyhow::bail!(
            "failed to confirm ZFS test cleanup under configured parent {parent}: {}",
            confirmation.stderr.trim()
        );
    }
    let remaining = parse_scoped_zfs_inventory(&confirmation.stdout)?;
    if let Some(resource) = remaining.iter().find(|resource| target_names.contains(&resource.name))
    {
        anyhow::bail!(
            "exact ZFS test cleanup left target {} under configured parent {parent}",
            resource.name
        );
    }
    Ok(())
}

fn cleanup_scoped_zfs_test_dataset(parent: &str, root: &str) -> Result<()> {
    cleanup_scoped_zfs_test_dataset_with_runner(parent, root, &SystemZfsCommandRunner)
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
            let _ = Command::new("zfs").args(["destroy", &dataset_name]).status();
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
            .reliable_output()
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
        cleanup_scoped_zfs_test_dataset(&pool.pool_name, &dataset)?;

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
    let output = match Command::new("zpool").args(["list", "-H", "-o", "name"]).reliable_output() {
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
        .reliable_output()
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
        .reliable_output()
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

/// A host capability needed by a ZFS integration test is unavailable.
///
/// Callers may convert only this typed error into a tracked test skip. Other
/// errors, including failed cleanup, remain hard failures.
#[derive(Debug, Error)]
#[error("ZFS test capability unavailable: {reason}")]
pub struct ZfsCapabilityUnavailable {
    reason: String,
}

/// Return whether a ZFS harness error represents a genuine host capability gap.
pub fn is_zfs_capability_unavailable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ZfsCapabilityUnavailable>().is_some()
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

fn query_zfs_property(
    runner: &dyn ZfsCommandRunner,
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

fn ensure_dataset_mounted_with_runner(
    runner: &dyn ZfsCommandRunner,
    dataset: &str,
) -> Result<PathBuf> {
    let mountpoint = query_zfs_property(runner, dataset, "mountpoint")?;
    if mountpoint.is_empty() || matches!(mountpoint.as_str(), "-" | "legacy" | "none") {
        anyhow::bail!("ZFS dataset '{dataset}' has unusable mountpoint {mountpoint:?}");
    }

    let mut mounted = query_zfs_property(runner, dataset, "mounted")?;
    let mut mount_result = None;
    if mounted != "yes" {
        mount_result = Some(runner.run(&["mount", dataset])?);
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

fn cleanup_new_dataset_after_error(
    runner: &dyn ZfsCommandRunner,
    parent_dataset: &str,
    dataset: &str,
    error: anyhow::Error,
) -> anyhow::Error {
    let cleanup = runner.run(&["destroy", dataset]).and_then(|output| {
        if !output.success {
            anyhow::bail!(
                "exact destroy of newly-created ZFS dataset '{dataset}' failed: {}",
                output.stderr.trim()
            )
        }
        let inventory = runner.run(&[
            "list",
            "-H",
            "-p",
            "-r",
            "-t",
            "filesystem,snapshot",
            "-o",
            "name",
            parent_dataset,
        ])?;
        if !inventory.success {
            anyhow::bail!(
                "failed to confirm cleanup below ZFS parent '{parent_dataset}': {}",
                inventory.stderr.trim()
            );
        }
        if inventory.stdout.lines().any(|name| name.trim() == dataset) {
            anyhow::bail!(
                "exact destroy reported success but newly-created ZFS dataset '{dataset}' remains"
            );
        }
        Ok(())
    });
    match cleanup {
        Ok(()) => error,
        Err(cleanup_error) => anyhow::anyhow!(
            "{error:#}; additionally failed to clean ZFS dataset '{dataset}': {cleanup_error:#}"
        ),
    }
}

fn create_child_dataset_with_runner(
    runner: &dyn ZfsCommandRunner,
    parent_dataset: &str,
    unique_name: &str,
) -> Result<TestZfsChildDataset> {
    let dataset = format!("{parent_dataset}/{unique_name}");
    let create = runner.run(&["create", &dataset])?;
    if !create.success {
        // OpenZFS can allocate the filesystem and then return nonzero because
        // the caller lacks privilege for the automatic mount. That is a
        // partial success, not a failed allocation, and must be reclaimed
        // before the capability error is returned.
        if create.stderr.to_ascii_lowercase().contains("filesystem successfully created") {
            let error: anyhow::Error = ZfsCapabilityUnavailable {
                reason: format!(
                    "child dataset '{dataset}' was allocated but this host cannot mount it: {}",
                    create.stderr.trim()
                ),
            }
            .into();
            return Err(cleanup_new_dataset_after_error(
                runner,
                parent_dataset,
                &dataset,
                error,
            ));
        }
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
            return Err(cleanup_new_dataset_after_error(
                runner,
                parent_dataset,
                &dataset,
                error,
            ));
        }
    };

    Ok(TestZfsChildDataset {
        dataset,
        mount_point,
        parent_dataset: parent_dataset.to_string(),
        #[cfg(unix)]
        daemon_cleanup: None,
        cleaned: false,
    })
}

/// An isolated child dataset within the shared `AH_test_zfs/test_dataset`.
///
/// This replaces `ZfsHarnessEnvironment` for tests that use the shared dev daemon.
/// Instead of creating a separate ZFS pool, this creates a child dataset within
/// the test dataset, ensuring all operations stay within the daemon's allowed
/// dataset prefix.
///
/// The complete test-owned closure is discovered and destroyed one exact
/// resource at a time on drop. External clones are deleted before their origin
/// snapshots, descendants before parents, and no recursive destroy is used.
#[derive(Debug)]
pub struct TestZfsChildDataset {
    /// Full ZFS dataset name (e.g., `AH_test_zfs/test_dataset/sp_zfs_list_12345`).
    pub dataset: String,
    /// Filesystem mount point of the child dataset.
    pub mount_point: PathBuf,
    parent_dataset: String,
    #[cfg(unix)]
    daemon_cleanup: Option<(DaemonClient, ZfsResourcePolicy)>,
    cleaned: bool,
}

impl TestZfsChildDataset {
    /// Create a new child dataset with a UUID-derived unique name.
    ///
    /// Requires the shared test filesystem to be available (via `just create-test-filesystems`)
    /// and the current user to have delegated ZFS permissions on the test dataset.
    pub fn new(name: &str) -> Result<Self> {
        // Validate the shared parent independently. A successful child create
        // does not prove the child itself can be mounted by this user.
        let _parent_mount = get_zfs_test_mount_point()?;
        let parent_dataset = test_zfs_dataset_path();
        let unique_name = format!("{name}_{}", Uuid::new_v4().simple());
        if is_root() {
            return create_child_dataset_with_runner(
                &SystemZfsCommandRunner,
                &parent_dataset,
                &unique_name,
            );
        }

        #[cfg(unix)]
        {
            let client = DaemonClient::new();
            if !client.socket_exists() {
                return Err(ZfsCapabilityUnavailable {
                    reason: "the privileged filesystem snapshots daemon is not running".to_string(),
                }
                .into());
            }
            client
            .validate_zfs_owned_create_protocol(&parent_dataset)
            .with_context(|| {
            format!(
                "filesystem snapshots daemon does not support or authorize owned ZFS child creation below '{parent_dataset}'"
            )
        })?;

            let dataset = format!("{parent_dataset}/{unique_name}");
            let lease_id = Uuid::new_v4().simple().to_string();
            let lease_expires_epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock is before the Unix epoch")?
                .as_secs()
                .saturating_add(3_600);
            let identity = ZfsResourceIdentity {
                owner: b"ah-test-harness".to_vec(),
                branch: unique_name.as_bytes().to_vec(),
                lease_id: lease_id.as_bytes().to_vec(),
                lease_expires_epoch,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            };
            let policy = ZfsResourcePolicy {
                owner: identity.owner.clone(),
                lifecycle: identity.lifecycle.clone(),
            };
            let mount_point = PathBuf::from(
                client.create_zfs_owned(&dataset, identity).with_context(|| {
                    format!("privileged creation of ZFS child '{dataset}' failed")
                })?,
            );
            if !mount_point.is_dir() {
                let cleanup =
                    client.delete_zfs_owned(&dataset, policy.clone()).map_err(anyhow::Error::from);
                return match cleanup {
                    Ok(()) => Err(anyhow::anyhow!(
                        "privileged ZFS create returned non-directory mountpoint {}",
                        mount_point.display()
                    )),
                    Err(cleanup_error) => Err(anyhow::anyhow!(
                        "privileged ZFS create returned non-directory mountpoint {}; additionally failed to clean '{dataset}': {cleanup_error:#}",
                        mount_point.display()
                    )),
                };
            }

            Ok(Self {
                dataset,
                mount_point,
                parent_dataset,
                daemon_cleanup: Some((client, policy)),
                cleaned: false,
            })
        }

        #[cfg(not(unix))]
        Err(ZfsCapabilityUnavailable {
            reason: "the privileged filesystem snapshots daemon is unavailable on this platform"
                .to_string(),
        }
        .into())
    }

    /// Snapshot this child and create a writable sibling clone.
    ///
    /// Root callers may invoke ZFS directly. Unprivileged callers route both
    /// allocations through the same privileged daemon that created the child,
    /// attaching a complete ephemeral identity in each allocating command.
    /// The child guard's cleanup closure discovers the snapshot and its
    /// origin-linked sibling clone, so callers retain one cleanup owner.
    pub fn create_snapshot_clone(&self) -> Result<PathBuf> {
        let token = Uuid::new_v4().simple().to_string();
        let snapshot = format!("{}@ah_test_{token}", self.dataset);
        let clone = format!("{}_ah_clone_{token}", self.dataset);

        #[cfg(unix)]
        let mount_point = if let Some((client, policy)) = &self.daemon_cleanup {
            let lease_expires_epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock is before the Unix epoch")?
                .as_secs()
                .saturating_add(3_600);
            let identity = ZfsResourceIdentity {
                owner: policy.owner.clone(),
                branch: token.as_bytes().to_vec(),
                lease_id: token.as_bytes().to_vec(),
                lease_expires_epoch,
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            };
            client
                .snapshot_zfs_owned(&self.dataset, &snapshot, identity.clone())
                .with_context(|| {
                    format!("privileged creation of ZFS snapshot '{snapshot}' failed")
                })?;
            PathBuf::from(
                client
                    .clone_zfs_owned(&snapshot, &clone, identity)
                    .with_context(|| format!("privileged creation of ZFS clone '{clone}' failed"))?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "privileged ZFS clone '{clone}' did not return a mountpoint"
                        )
                    })?,
            )
        } else {
            let runner = SystemZfsCommandRunner;
            let snapshot_output = runner.run(&["snapshot", &snapshot])?;
            if !snapshot_output.success {
                anyhow::bail!(
                    "failed to create ZFS snapshot '{snapshot}': {}",
                    snapshot_output.stderr.trim()
                );
            }
            let clone_output = runner.run(&["clone", &snapshot, &clone])?;
            if !clone_output.success {
                anyhow::bail!(
                    "failed to create ZFS clone '{clone}' from '{snapshot}': {}",
                    clone_output.stderr.trim()
                );
            }
            ensure_dataset_mounted_with_runner(&runner, &clone)?
        };

        // ZFS is a unix filesystem and every allocation path above is daemon- or
        // `zfs(8)`-driven; there is no Windows equivalent. `new()` already fails
        // as unavailable on Windows, so this is never reached at runtime, but the
        // function must still type-check for the cross-platform `zfs` feature.
        #[cfg(not(unix))]
        {
            let _ = (&snapshot, &clone);
            anyhow::bail!("ZFS snapshot clones are not supported on this platform");
        }

        #[cfg(unix)]
        {
            if !mount_point.is_dir() {
                anyhow::bail!(
                    "ZFS clone '{clone}' returned non-directory mountpoint {}",
                    mount_point.display()
                );
            }
            Ok(mount_point)
        }
    }

    /// Helper to compute the used space for the child dataset mount point (best effort).
    pub fn get_used_space(&self) -> Result<u64> {
        let output = Command::new("df")
            .arg("-B1")
            .arg(&self.mount_point)
            .reliable_output()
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

    /// Reclaim the complete test-owned ZFS closure and report failures to the
    /// test. Dropping the guard remains a best-effort fallback for panic/error
    /// exits, but successful tests should call this method so leaked residue is
    /// a hard failure rather than a warning.
    pub fn cleanup(mut self) -> Result<()> {
        self.cleanup_resources()?;
        self.cleaned = true;
        Ok(())
    }

    fn cleanup_resources(&self) -> Result<()> {
        #[cfg(unix)]
        let mut unmount_errors = Vec::new();
        #[cfg(not(unix))]
        let unmount_errors: Vec<String> = Vec::new();
        #[cfg(unix)]
        if let Some((client, root_policy)) = &self.daemon_cleanup {
            match scoped_zfs_cleanup_order_with_runner(
                &self.parent_dataset,
                &self.dataset,
                &SystemZfsCommandRunner,
            ) {
                Ok(order) => {
                    for resource in order {
                        if resource.kind != ScopedZfsResourceKind::Dataset {
                            continue;
                        }
                        let policy = if resource.name == self.dataset {
                            Some(root_policy.clone())
                        } else {
                            let owner = query_zfs_property(
                                &SystemZfsCommandRunner,
                                &resource.name,
                                "ah:owner",
                            );
                            let lifecycle = query_zfs_property(
                                &SystemZfsCommandRunner,
                                &resource.name,
                                "ah:lifecycle",
                            );
                            match (owner, lifecycle) {
                                (Ok(owner), Ok(lifecycle))
                                    if owner != "-"
                                        && lifecycle == ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE =>
                                {
                                    Some(ZfsResourcePolicy {
                                        owner: owner.into_bytes(),
                                        lifecycle: lifecycle.into_bytes(),
                                    })
                                }
                                _ => None,
                            }
                        };
                        if let Some(policy) = policy {
                            if let Err(error) = client.unmount_zfs_owned(&resource.name, policy) {
                                unmount_errors.push(format!("{}: {error}", resource.name));
                            }
                        }
                    }
                }
                Err(error) => {
                    unmount_errors.push(format!("failed to inventory owned closure: {error:#}"));
                }
            }
        }
        match cleanup_scoped_zfs_test_dataset(&self.parent_dataset, &self.dataset) {
            Ok(()) => Ok(()),
            Err(cleanup_error) => {
                if !unmount_errors.is_empty() {
                    Err(anyhow::anyhow!(
                        "privileged unmount failures: {}; exact cleanup also failed: {cleanup_error:#}",
                        unmount_errors.join("; ")
                    ))
                } else {
                    Err(cleanup_error)
                }
            }
        }
    }
}

/// Validate that an existing dataset is mounted and return its mountpoint.
///
/// This is used for clones, which are created separately from the source child
/// dataset and therefore need their own mount-capability check.
pub fn ensure_zfs_dataset_mounted(dataset: &str) -> Result<PathBuf> {
    ensure_dataset_mounted_with_runner(&SystemZfsCommandRunner, dataset)
}

impl Drop for TestZfsChildDataset {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        if let Err(error) = self.cleanup_resources() {
            tracing::warn!(
                dataset = %self.dataset,
                parent = %self.parent_dataset,
                error = %error,
                "exact ZFS test-scope cleanup left discoverable residue"
            );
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
    Command::new("which")
        .arg("zfs")
        .reliable_output()
        .is_ok_and(|o| o.status.success())
        && Command::new("which")
            .arg("zpool")
            .reliable_output()
            .is_ok_and(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct ScriptedZfsRunner {
        responses: Mutex<VecDeque<ZfsCommandOutput>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl ScriptedZfsRunner {
        fn new(responses: impl IntoIterator<Item = ZfsCommandOutput>) -> Self {
            Self {
                responses: Mutex::new(responses.into_iter().collect()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().expect("scripted ZFS calls mutex").clone()
        }

        fn exhausted(&self) -> bool {
            self.responses.lock().expect("scripted ZFS responses mutex").is_empty()
        }
    }

    impl ZfsCommandRunner for ScriptedZfsRunner {
        fn run(&self, args: &[&str]) -> Result<ZfsCommandOutput> {
            self.calls
                .lock()
                .expect("scripted ZFS calls mutex")
                .push(args.iter().map(|arg| (*arg).to_string()).collect());
            self.responses
                .lock()
                .expect("scripted ZFS responses mutex")
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("unexpected command: zfs {}", args.join(" ")))
        }
    }

    fn output(
        success: bool,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) -> ZfsCommandOutput {
        ZfsCommandOutput {
            success,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    struct FakeZfsRunner {
        inventory: String,
        origins: String,
        fail_destroy: Option<String>,
        fail_inventory_call: Option<u64>,
        fail_origin: bool,
        inventory_calls: AtomicU64,
        calls: Mutex<Vec<Vec<String>>>,
        destroyed: Mutex<HashSet<String>>,
    }

    impl FakeZfsRunner {
        fn new(inventory: &str, origins: &str) -> Self {
            Self {
                inventory: inventory.to_string(),
                origins: origins.to_string(),
                fail_destroy: None,
                fail_inventory_call: None,
                fail_origin: false,
                inventory_calls: AtomicU64::new(0),
                calls: Mutex::new(Vec::new()),
                destroyed: Mutex::new(HashSet::new()),
            }
        }

        fn failing_destroy(mut self, target: &str) -> Self {
            self.fail_destroy = Some(target.to_string());
            self
        }

        fn failing_inventory_call(mut self, call: u64) -> Self {
            self.fail_inventory_call = Some(call);
            self
        }

        fn failing_origin(mut self) -> Self {
            self.fail_origin = true;
            self
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().expect("fake ZFS calls mutex").clone()
        }
    }

    impl ZfsCommandRunner for FakeZfsRunner {
        fn run(&self, args: &[&str]) -> Result<ZfsCommandOutput> {
            self.calls
                .lock()
                .expect("fake ZFS calls mutex")
                .push(args.iter().map(|arg| (*arg).to_string()).collect());
            let (success, stdout, stderr) =
                if args.first() == Some(&"list") && args.contains(&"filesystem,snapshot") {
                    let call = self.inventory_calls.fetch_add(1, Ordering::Relaxed) + 1;
                    if self.fail_inventory_call == Some(call) {
                        (
                            false,
                            String::new(),
                            "simulated scoped inventory failure".to_string(),
                        )
                    } else {
                        let destroyed = self.destroyed.lock().expect("fake ZFS destroyed mutex");
                        let inventory = self
                            .inventory
                            .lines()
                            .filter(|line| !destroyed.contains(line.trim()))
                            .collect::<Vec<_>>()
                            .join("\n");
                        (true, format!("{inventory}\n"), String::new())
                    }
                } else if args.first() == Some(&"get") {
                    if self.fail_origin {
                        (
                            false,
                            String::new(),
                            "simulated scoped origin inventory failure".to_string(),
                        )
                    } else {
                        (true, self.origins.clone(), String::new())
                    }
                } else if args.first() == Some(&"destroy")
                    && self.fail_destroy.as_deref() == args.get(1).copied()
                {
                    (
                        false,
                        String::new(),
                        "simulated exact destroy failure".to_string(),
                    )
                } else {
                    if args.first() == Some(&"destroy") {
                        self.destroyed
                            .lock()
                            .expect("fake ZFS destroyed mutex")
                            .insert(args[1].to_string());
                    }
                    (true, String::new(), String::new())
                };
            Ok(ZfsCommandOutput {
                success,
                stdout,
                stderr,
            })
        }
    }

    fn write_test_log(name: &str, calls: &[Vec<String>]) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/fs-snapshots-test-harness-zfs");
        std::fs::create_dir_all(&dir).expect("create ZFS harness test log directory");
        let path = dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        let body = calls
            .iter()
            .map(|call| format!("zfs\t{}", call.join("\t")))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, format!("{body}\n")).expect("write ZFS harness test log");
        path
    }

    #[test]
    fn child_mount_capability_errors_cleanup_exactly_without_hiding_other_failures() {
        let mount = tempfile::tempdir().expect("create fake ZFS mountpoint");
        let capability_runner = ScriptedZfsRunner::new([
            output(true, "", ""),
            output(true, format!("{}\n", mount.path().display()), ""),
            output(true, "no\n", ""),
            output(false, "", "Insufficient privileges"),
            output(true, "no\n", ""),
            output(true, "", ""),
            output(true, "pool/tests\n", ""),
        ]);
        let capability_error =
            create_child_dataset_with_runner(&capability_runner, "pool/tests", "child")
                .expect_err("unmounted child must not be returned as usable");

        let unknown_mount_runner = ScriptedZfsRunner::new([
            output(true, "", ""),
            output(true, format!("{}\n", mount.path().display()), ""),
            output(true, "no\n", ""),
            output(false, "", "I/O error while mounting dataset"),
            output(true, "no\n", ""),
            output(true, "", ""),
            output(true, "pool/tests\n", ""),
        ]);
        let unknown_mount_error =
            create_child_dataset_with_runner(&unknown_mount_runner, "pool/tests", "io-child")
                .expect_err("unknown mount failures must remain hard errors");

        let unknown_create_runner =
            ScriptedZfsRunner::new([output(false, "", "dataset quota exceeded")]);
        let unknown_create_error =
            create_child_dataset_with_runner(&unknown_create_runner, "pool/tests", "quota-child")
                .expect_err("unknown create failures must remain hard errors");

        let partial_create_runner = ScriptedZfsRunner::new([
            output(
                false,
                "",
                "filesystem successfully created, but it may only be mounted by root",
            ),
            output(true, "", ""),
            output(true, "pool/tests\n", ""),
        ]);
        let partial_create_error =
            create_child_dataset_with_runner(&partial_create_runner, "pool/tests", "partial-child")
                .expect_err("partial create must be reclaimed before returning");

        let lying_cleanup_runner = ScriptedZfsRunner::new([
            output(
                false,
                "",
                "filesystem successfully created, but it may only be mounted by root",
            ),
            output(true, "", ""),
            output(true, "pool/tests\npool/tests/residue-child\n", ""),
        ]);
        let lying_cleanup_error =
            create_child_dataset_with_runner(&lying_cleanup_runner, "pool/tests", "residue-child")
                .expect_err("successful destroy status must not hide discoverable residue");

        let mut calls = capability_runner.calls();
        calls.extend(unknown_mount_runner.calls());
        calls.extend(unknown_create_runner.calls());
        calls.extend(partial_create_runner.calls());
        calls.extend(lying_cleanup_runner.calls());
        let log = write_test_log("child-mount-capability", &calls);
        assert!(
            is_zfs_capability_unavailable(&capability_error),
            "delegated mount denial must remain a typed capability error; log={}",
            log.display()
        );
        assert!(
            capability_runner
                .calls()
                .iter()
                .any(|call| call == &["destroy", "pool/tests/child"]),
            "failed validation must use an exact, nonrecursive destroy; log={}",
            log.display()
        );
        assert!(
            capability_runner.exhausted(),
            "the capability regression did not exercise every command; log={}",
            log.display()
        );
        assert!(
            !is_zfs_capability_unavailable(&unknown_mount_error),
            "I/O mount failures must not become capability skips; log={}",
            log.display()
        );
        assert!(
            unknown_mount_runner
                .calls()
                .iter()
                .any(|call| call == &["destroy", "pool/tests/io-child"]),
            "unknown mount failures still require exact cleanup; log={}",
            log.display()
        );
        assert!(
            !is_zfs_capability_unavailable(&unknown_create_error),
            "quota failures must not become capability skips; log={}",
            log.display()
        );
        assert_eq!(
            unknown_create_runner.calls(),
            vec![vec![
                "create".to_string(),
                "pool/tests/quota-child".to_string()
            ]],
            "a failed create must not destroy a dataset it never created; log={}",
            log.display()
        );
        assert!(
            is_zfs_capability_unavailable(&partial_create_error),
            "reclaimed mount-denied partial create should retain its capability type; log={}",
            log.display()
        );
        assert!(
            partial_create_runner
                .calls()
                .iter()
                .any(|call| call == &["destroy", "pool/tests/partial-child"]),
            "mount-denied partial create was not exactly reclaimed; log={}",
            log.display()
        );
        assert!(
            !is_zfs_capability_unavailable(&lying_cleanup_error)
                && lying_cleanup_error
                    .to_string()
                    .contains("reported success but newly-created ZFS dataset"),
            "discoverable residue must turn a capability skip into a hard failure: {lying_cleanup_error:#}; log={}",
            log.display()
        );
    }

    #[test]
    fn exact_test_scope_cleanup_orders_clone_before_origin_without_recursive_destroy() {
        let parent = "rpool/AH_test_zfs/test_dataset";
        let root = "rpool/AH_test_zfs/test_dataset/sp_zfs_build_42_100_0";
        let snapshot = format!("{root}@clean-build");
        let clone = format!("{root}-ah_clone_workspace");
        let coincidental_clone = format!("{root}-ah_clone_wrong-origin");
        let unrelated = format!("{parent}/unrelated");
        let runner = FakeZfsRunner::new(
            &format!("{parent}\n{root}\n{snapshot}\n{clone}\n{coincidental_clone}\n{unrelated}\n"),
            &format!(
                "{root}\t-\n{clone}\t{snapshot}\n{coincidental_clone}\t{unrelated}@manual\n{unrelated}\t-\n"
            ),
        );

        cleanup_scoped_zfs_test_dataset_with_runner(parent, root, &runner)
            .expect("exact scoped cleanup");

        let calls = runner.calls();
        let log = write_test_log("exact-order", &calls);
        assert_eq!(
            calls,
            vec![
                vec![
                    "list",
                    "-H",
                    "-p",
                    "-r",
                    "-t",
                    "filesystem,snapshot",
                    "-o",
                    "name",
                    parent,
                ],
                vec![
                    "get",
                    "-H",
                    "-p",
                    "-o",
                    "name,value",
                    "-t",
                    "filesystem",
                    "-r",
                    "origin",
                    parent,
                ],
                vec!["unmount", clone.as_str()],
                vec!["destroy", clone.as_str()],
                vec!["destroy", snapshot.as_str()],
                vec!["unmount", root],
                vec!["destroy", root],
                vec![
                    "list",
                    "-H",
                    "-p",
                    "-r",
                    "-t",
                    "filesystem,snapshot",
                    "-o",
                    "name",
                    parent,
                ],
            ],
            "cleanup argv/order changed; log={}",
            log.display()
        );
        assert!(
            calls.iter().all(|call| !(call.first() == Some(&"destroy".to_string())
                && call.iter().any(|arg| arg == "-r" || arg == "-R"))),
            "destructive recursion is forbidden; log={}",
            log.display()
        );
        assert!(
            calls.iter().all(|call| {
                call.first().is_none_or(|command| command != "destroy")
                    || (!call.iter().any(|arg| arg == &unrelated)
                        && !call.iter().any(|arg| arg == &coincidental_clone))
            }),
            "unrelated or wrong-origin sibling entered cleanup closure; log={}",
            log.display()
        );
    }

    #[test]
    fn exact_test_scope_cleanup_stops_before_origin_when_clone_destroy_fails() {
        let parent = "rpool/AH_test_zfs/test_dataset";
        let root = "rpool/AH_test_zfs/test_dataset/ah_sandbox_test_42_100_0";
        let snapshot = format!("{root}@workspace_test");
        let clone = format!("{root}_clone");
        let runner = FakeZfsRunner::new(
            &format!("{parent}\n{root}\n{snapshot}\n{clone}\n"),
            &format!("{root}\t-\n{clone}\t{snapshot}\n"),
        )
        .failing_destroy(&clone);

        let error = cleanup_scoped_zfs_test_dataset_with_runner(parent, root, &runner)
            .expect_err("clone deletion failure must abort exact closure cleanup");

        let calls = runner.calls();
        let log = write_test_log("clone-failure", &calls);
        assert!(
            error.to_string().contains("simulated exact destroy failure"),
            "unexpected error {error}; log={}",
            log.display()
        );
        assert!(
            calls.iter().any(|call| call == &["destroy", clone.as_str()]),
            "clone destroy was not attempted; log={}",
            log.display()
        );
        assert!(
            calls
                .iter()
                .all(|call| call != &["destroy", snapshot.as_str()] && call != &["destroy", root]),
            "origin or source was attempted after clone failure; log={}",
            log.display()
        );
    }

    #[test]
    fn exact_test_scope_cleanup_rejects_parent_or_sibling_before_any_zfs_command() {
        let parent = "rpool/AH_test_zfs/test_dataset";
        for root in [parent, "rpool/AH_test_zfs/unrelated"] {
            let runner = FakeZfsRunner::new("", "");
            cleanup_scoped_zfs_test_dataset_with_runner(parent, root, &runner)
                .expect_err("unscoped cleanup must fail closed");
            let calls = runner.calls();
            let log = write_test_log("scope-rejection", &calls);
            assert!(
                calls.is_empty(),
                "scope rejection invoked zfs for {root}; log={}",
                log.display()
            );
        }
    }

    #[test]
    fn exact_test_scope_cleanup_propagates_inventory_and_origin_failures() {
        let parent = "rpool/AH_test_zfs/test_dataset";
        let root = "rpool/AH_test_zfs/test_dataset/sp_zfs_list_42_100_0";
        let inventory = format!("{parent}\n{root}\n");

        for (name, runner) in [
            (
                "initial-inventory-failure",
                FakeZfsRunner::new(&inventory, "").failing_inventory_call(1),
            ),
            (
                "origin-inventory-failure",
                FakeZfsRunner::new(&inventory, "").failing_origin(),
            ),
        ] {
            let error = cleanup_scoped_zfs_test_dataset_with_runner(parent, root, &runner)
                .expect_err("control-plane inventory failure must fail cleanup closed");
            let calls = runner.calls();
            let log = write_test_log(name, &calls);
            assert!(
                error.to_string().contains("inventory"),
                "unexpected error {error}; log={}",
                log.display()
            );
            assert!(
                calls.iter().all(|call| call.first().is_none_or(|arg| arg != "destroy")),
                "inventory failure reached destructive command; log={}",
                log.display()
            );
        }

        let runner = FakeZfsRunner::new(&inventory, "").failing_inventory_call(2);
        let error = cleanup_scoped_zfs_test_dataset_with_runner(parent, root, &runner)
            .expect_err("confirmation inventory failure must not report successful cleanup");
        let calls = runner.calls();
        let log = write_test_log("confirmation-inventory-failure", &calls);
        assert!(
            error.to_string().contains("confirm ZFS test cleanup"),
            "unexpected error {error}; log={}",
            log.display()
        );
        assert!(
            calls.iter().any(|call| call == &["destroy", root]),
            "confirmation failure case never performed exact cleanup; log={}",
            log.display()
        );
    }
}
