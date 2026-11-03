// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZFS / Btrfs resource provider and the **canonical** ZFS naming-convention
//! parse (R3.1) — Task-Resource-Management M2.
//!
//! The pure functions here ([`zfs_clone_base_dataset`], [`parse_zfs_list_output`],
//! [`zfs_clone_owning_branch`], [`zfs_snapshot_owning_branch`]) are the single
//! source of truth for the AH ZFS naming convention. `ah gc zfs-snapshots`
//! (`crates/ah-cli/src/gc.rs`) delegates to them rather than keeping its own
//! copy, so the reaper and the GC command can never drift apart.
//!
//! # Identity mechanism (R3)
//!
//! - **Owning branch (R3.1)** is embedded in the *name*: a branch clone is
//!   `<base>-ah_branch_<branch>` and its snapshot is
//!   `<dataset>@ah_snapshot_<branch>`. Because the marker is fixed and the
//!   branch id is `[A-Za-z0-9_.-]`, the id is recoverable by taking everything
//!   after the marker.
//! - **`ah-owner` (R3.2)** is a ZFS **user property** `ah:owner=<deployment>`
//!   (plus `ah:branch=<branch>` as the authoritative, exact copy of the branch
//!   id), set with `zfs clone -o` / `zfs set`. Inventory reads it via
//!   `zfs list -o …,ah:branch,ah:owner,ah:lease-id,ah:lease-expires,ah:lifecycle`.
//!   Lifecycle is authoritative: `ephemeral-workspace` members may form a
//!   teardown closure, while `retained-snapshot` means a protected SnapshotRef.
//!   A name
//!   is never ownership proof: incomplete or absent properties fail closed and
//!   are left for an explicitly scoped operator/test recovery path.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::types::{
    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZFS_LIFECYCLE_PROPERTY, ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
    ZfsExactResourcePolicy, ZfsResourceIdentity,
};
use ah_fs_snapshots_traits::{Error, Result};
#[cfg(not(unix))]
use non_posix_daemon_stub::DaemonClient;

use super::{
    CommandRunner, DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth,
    ReestablishTarget, ResourceHandle, ResourcePlan, ResourceProvider, ResourceProviderKind,
    SystemCommandRunner, run_read_only_query, validate_embeddable_branch_id,
};

/// Stand-in for the privileged snapshot daemon's client on non-POSIX hosts.
///
/// ZFS is a POSIX-only substrate, so `ah-fs-snapshots-daemon` compiles its
/// privileged client behind `#[cfg(unix)] pub mod client`. This module, however,
/// is NOT unix-only: its naming and marker helpers (`ZFS_BRANCH_MARKER`,
/// `plan_snapshot_name`, …) are consumed by `ah-cli` on every platform, so the
/// module must still compile on Windows. Mirroring the crate's existing
/// `zfs_stub` pattern, the privileged seam therefore fails closed here instead of
/// breaking the build. Every method is unreachable in practice — reaching one
/// requires a live ZFS pool, which cannot exist on a host without the daemon.
#[cfg(not(unix))]
mod non_posix_daemon_stub {
    use ah_fs_snapshots_daemon::types::{ZfsExactResourcePolicy, ZfsResourceIdentity};

    #[derive(Debug)]
    pub(super) struct DaemonClient;

    #[derive(Debug)]
    pub(super) struct DaemonError;

    impl std::fmt::Display for DaemonError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("the privileged ZFS snapshot daemon is POSIX-only")
        }
    }

    impl DaemonClient {
        pub(super) fn new() -> Self {
            Self
        }

        pub(super) fn unmount_zfs_exact(
            &self,
            _target: &str,
            _policy: ZfsExactResourcePolicy,
        ) -> Result<(), DaemonError> {
            Err(DaemonError)
        }

        pub(super) fn delete_zfs_exact(
            &self,
            _target: &str,
            _policy: ZfsExactResourcePolicy,
        ) -> Result<(), DaemonError> {
            Err(DaemonError)
        }

        pub(super) fn renew_zfs_lease(
            &self,
            _targets: Vec<String>,
            _identity: ZfsResourceIdentity,
        ) -> Result<(), DaemonError> {
            Err(DaemonError)
        }
    }
}

/// Marker for a temporary (per-session) AH clone dataset.
pub const ZFS_CLONE_MARKER: &str = "-ah_clone_";
/// Marker for a persistent AH branch clone dataset (R3.1 owning-branch id
/// follows).
pub const ZFS_BRANCH_MARKER: &str = "-ah_branch_";
/// Marker for a temporary AH workspace snapshot (R3.1 owning-branch id follows).
pub const ZFS_SNAPSHOT_MARKER: &str = "ah_snapshot_";
/// Marker for an AH session time-travel snapshot.
pub const ZFS_SESSION_MARKER: &str = "ah_session_";
/// ZFS user property carrying the `ah-owner` deployment id (R3.2).
pub const ZFS_OWNER_PROPERTY: &str = "ah:owner";
/// ZFS user property carrying the exact owning-branch id (R3.1, authoritative).
pub const ZFS_BRANCH_PROPERTY: &str = "ah:branch";
/// ZFS user property carrying the identity shared by a resource closure.
pub const ZFS_LEASE_ID_PROPERTY: &str = "ah:lease-id";
/// ZFS user property carrying the lease deadline as a Unix epoch second.
pub const ZFS_LEASE_EXPIRES_PROPERTY: &str = "ah:lease-expires";
/// Column list for the inventory `zfs list` scans. The AH user properties
/// ride along so rows without any of them can be skipped without a per-row
/// `zfs get` round-trip.
const ZFS_INVENTORY_COLUMNS: &str =
    "name,ah:branch,ah:owner,ah:lease-id,ah:lease-expires,ah:lifecycle,creation";

/// Arguments of the inventory `zfs list`: the whole pool when `targets` is
/// empty, otherwise exactly the named datasets and snapshots.
fn zfs_inventory_list_args<'a>(targets: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    [
        "list",
        "-H",
        "-p",
        "-t",
        "filesystem,snapshot",
        "-o",
        ZFS_INVENTORY_COLUMNS,
    ]
    .into_iter()
    .chain(targets)
    .map(str::to_string)
    .collect()
}

/// Exact-target absence diagnostics emitted by OpenZFS. This deliberately does
/// not accept generic `not found` / `no such` text because an absent executable
/// or helper is an observation failure, not proof that a dataset is gone.
fn is_zfs_target_absent_error(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    [
        "dataset does not exist",
        "snapshot does not exist",
        "no such pool",
        "no such dataset",
    ]
    .iter()
    .any(|needle| stderr.contains(needle))
}

/// Whether **every** diagnostic in `stderr` is an exact-target absence.
///
/// `zfs list <names…>` exits **1** when any named target is missing, yet still
/// prints the rows for the names that do exist. For a ledger-scoped inventory
/// an absent target is the normal answer — it is precisely the signal the
/// re-establishment pass looks for — so that exit must be read as success.
/// Anything else on stderr (an unloaded module, a missing binary, permission
/// denied) is an observation failure and must still fail loudly, so a single
/// unrecognized line rejects the whole result. An empty stderr with a non-zero
/// exit is unexplained and therefore also rejected.
fn zfs_list_stderr_is_only_absences(stderr: &str) -> bool {
    let mut saw_absence = false;
    for line in stderr.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !is_zfs_target_absent_error(line) {
            return false;
        }
        saw_absence = true;
    }
    saw_absence
}

/// How many substrate names one targeted `zfs list` may carry. Dataset names
/// are short, so this stays far inside `ARG_MAX` while keeping the common case
/// (a handful of active branches) to a single call.
const ZFS_INVENTORY_TARGET_CHUNK: usize = 256;
/// Stable lifecycle values shared with the daemon protocol.
pub use ah_fs_snapshots_daemon::types::{
    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE as ZFS_EPHEMERAL_WORKSPACE,
    ZFS_LIFECYCLE_RETAINED_SNAPSHOT as ZFS_RETAINED_SNAPSHOT,
};

/// The two kinds of AH ZFS clone dataset distinguished by the naming
/// convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZfsCloneKind {
    /// A temporary per-session workspace clone (`-ah_clone_`).
    TemporaryWorkspace,
    /// A persistent branch clone (`-ah_branch_`).
    Branch,
}

/// Split an AH clone dataset name into its `(base_dataset, kind)`. Returns
/// `None` for a name that carries no AH clone marker.
///
/// This is the canonical implementation `ah gc zfs-snapshots` delegates to.
pub fn zfs_clone_base_dataset(name: &str) -> Option<(&str, ZfsCloneKind)> {
    for (marker, kind) in [
        (ZFS_CLONE_MARKER, ZfsCloneKind::TemporaryWorkspace),
        (ZFS_BRANCH_MARKER, ZfsCloneKind::Branch),
    ] {
        if let Some(index) = name.find(marker) {
            return Some((&name[..index], kind));
        }
    }
    None
}

/// Recover the owning-branch id (R3.1) from a persistent branch clone dataset
/// name (`<base>-ah_branch_<branch>`). `None` for a non-branch clone.
pub fn zfs_clone_owning_branch(name: &str) -> Option<String> {
    name.find(ZFS_BRANCH_MARKER)
        .map(|i| name[i + ZFS_BRANCH_MARKER.len()..].to_string())
        .filter(|s| !s.is_empty())
}

/// Recover the owning-branch id (R3.1) from a workspace-snapshot name
/// (`<dataset>@ah_snapshot_<branch>`). `None` when the `@`-suffix is not an
/// `ah_snapshot_` snapshot.
pub fn zfs_snapshot_owning_branch(full_name: &str) -> Option<String> {
    let (_, snap) = full_name.split_once('@')?;
    snap.strip_prefix(ZFS_SNAPSHOT_MARKER)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// The name of the branch clone dataset for `branch_id` under `base_dataset`
/// (R1: chosen before creation; R3.1: carries the branch id).
pub fn plan_clone_name(base_dataset: &str, branch_id: &str) -> String {
    format!("{base_dataset}{ZFS_BRANCH_MARKER}{branch_id}")
}

/// The name of the workspace snapshot for `branch_id` on `dataset`.
pub fn plan_snapshot_name(dataset: &str, branch_id: &str) -> String {
    format!("{dataset}@{ZFS_SNAPSHOT_MARKER}{branch_id}")
}

/// Every substrate name the ledger row behind `target` can occupy, or `None`
/// when the row does not name its closure completely.
///
/// A ledger-scoped startup inventory is only correct if it asks about *all* of
/// an intent's resources. That is more than `planned_name`: a ZFS workspace
/// **closure** owns both the planned clone and a private origin snapshot, and
/// the snapshot's name lives in the ledger only implicitly — derived from the
/// clone exactly as [`crate::zfs_tokens::zfs_workspace_cleanup_token_from_intent`]
/// derives it for cleanup. Missing it would leave the snapshot out of the
/// reconciler's `matched` set, so a reap would destroy the clone and leak its
/// origin.
///
/// Over-naming is harmless — an absent target simply does not come back — so
/// the snapshot is derived whenever the planned clone carries its branch
/// marker. Under-naming is not, so a row whose kind promises a closure but
/// whose planned name does not carry that marker, or a starting point whose
/// closure identity will not parse, returns `None` and the caller falls back
/// to a full enumeration.
pub fn zfs_intent_substrate_names(target: &ReestablishTarget) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let kind = target.resource_kind.as_str();
    let push_closure_identity = |names: &mut Vec<String>, value: &str| -> bool {
        match ah_local_db::ZfsStartingPointClosureIdentity::from_resource_identity(value) {
            Ok(closure) => {
                names.push(closure.dataset);
                names.push(closure.snapshot);
                true
            }
            Err(_) => false,
        }
    };

    if matches!(
        kind,
        ah_local_db::ZFS_STARTING_POINT_CANDIDATE_KIND
            | ah_local_db::ZFS_STARTING_POINT_CLOSURE_KIND
    ) {
        // A starting point's planned name IS its JSON dataset/snapshot closure.
        if !push_closure_identity(&mut names, &target.planned_name) {
            return None;
        }
    } else {
        names.push(target.planned_name.clone());
        let branch_suffix = format!("{ZFS_BRANCH_MARKER}{}", target.branch_id);
        match target.planned_name.strip_suffix(&branch_suffix) {
            Some(dataset) => names.push(plan_snapshot_name(dataset, &target.branch_id)),
            // A closure whose planned clone is outside its durable branch
            // identity cannot be derived; cleanup rejects such a row too.
            None if kind.ends_with("workspace-closure") || kind == "closure" => return None,
            None => {}
        }
    }

    // The R2 write-back may have recorded a different substrate identity (or,
    // for a starting point, the resolved closure).
    if let Some(identity) = &target.identity {
        if !push_closure_identity(&mut names, identity) {
            names.push(identity.clone());
        }
    }
    Some(names)
}

/// One row of `zfs list -H -p -o name,used,creation` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZfsListEntry {
    /// Dataset or snapshot name.
    pub name: String,
    /// The `used` column, verbatim (bytes when `-p`).
    pub used: Option<String>,
    /// The `creation` column, verbatim (epoch seconds when `-p`).
    pub creation: Option<String>,
    /// `creation` parsed to epoch seconds when possible.
    pub creation_epoch: Option<i64>,
}

/// Parse `zfs list -H -p -o name,used,creation` output. Whitespace-separated
/// (ZFS emits tabs under `-H`); this is the canonical parser `ah gc` delegates
/// to.
pub fn parse_zfs_list_output(output: &str) -> Vec<ZfsListEntry> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.next()?.trim();
            if name.is_empty() {
                return None;
            }
            let used = fields.next().map(|v| v.trim().to_string());
            let creation = fields.next().map(|v| v.trim().to_string());
            let creation_epoch = creation.as_deref().and_then(|v| v.parse::<i64>().ok());
            Some(ZfsListEntry {
                name: name.to_string(),
                used,
                creation,
                creation_epoch,
            })
        })
        .collect()
}

/// One row of the richer inventory query
/// `zfs list -H -p -o name,ah:branch,ah:owner,ah:lease-id,ah:lease-expires,ah:lifecycle,creation -t <type>`. Tab
/// separated (`-H`); unset user properties come back as `-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZfsInventoryRow {
    /// Dataset or snapshot name.
    pub name: String,
    /// The `ah:branch` user property, or `None` when unset (`-`).
    pub branch_property: Option<String>,
    /// The `ah:owner` user property, or `None` when unset (`-`).
    pub owner_property: Option<String>,
    /// Shared resource-closure lease identity, or `None` when unset.
    pub lease_id_property: Option<String>,
    /// Lease deadline epoch second, when present and parseable.
    pub lease_expires_epoch: Option<i64>,
    /// Explicit lifecycle/purpose. Missing or unknown property values are
    /// intentionally indistinguishable here so recovery fails closed.
    pub lifecycle: Option<ZfsLifecycle>,
    /// The `creation` epoch seconds, when parseable.
    pub creation_epoch: Option<i64>,
    /// Whether the row had the exact seven-column shape requested from ZFS.
    pub metadata_well_formed: bool,
}

/// Valid ZFS resource lifecycle values. Dataset names never substitute for
/// this metadata when deciding ownership or deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZfsLifecycle {
    EphemeralWorkspace,
    RetainedSnapshot,
}

impl ZfsLifecycle {
    fn parse(value: &str) -> Option<Self> {
        match value {
            ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE => Some(Self::EphemeralWorkspace),
            ZFS_LIFECYCLE_RETAINED_SNAPSHOT => Some(Self::RetainedSnapshot),
            _ => None,
        }
    }
}

fn zfs_prop(field: Option<&str>) -> Option<String> {
    match field.map(str::trim) {
        Some("-") | Some("") | None => None,
        Some(v) => Some(v.to_string()),
    }
}

/// Parse `zfs list -H -p -o name,ah:branch,ah:owner,ah:lease-id,ah:lease-expires,ah:lifecycle,creation` output (tab
/// separated).
pub fn parse_zfs_inventory_output(output: &str) -> Vec<ZfsInventoryRow> {
    output
        .lines()
        .filter_map(|line| {
            if line.trim().is_empty() {
                return None;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let name = fields.first()?.trim();
            if name.is_empty() {
                return None;
            }
            let branch_property = zfs_prop(fields.get(1).copied());
            let owner_property = zfs_prop(fields.get(2).copied());
            // Older/partial rows are accepted only so callers can report
            // incomplete metadata. They can never pass the lifecycle gate.
            let has_lease_columns = fields.len() >= 6;
            let lease_id_property =
                has_lease_columns.then(|| zfs_prop(fields.get(3).copied())).flatten();
            let lease_expires_epoch = has_lease_columns
                .then(|| fields.get(4).and_then(|v| v.trim().parse::<i64>().ok()))
                .flatten();
            let has_lifecycle_column = fields.len() >= 7;
            let lifecycle = has_lifecycle_column
                .then(|| zfs_prop(fields.get(5).copied()))
                .flatten()
                .as_deref()
                .and_then(ZfsLifecycle::parse);
            let creation_index = if has_lifecycle_column {
                6
            } else if has_lease_columns {
                5
            } else {
                3
            };
            let creation_epoch =
                fields.get(creation_index).and_then(|v| v.trim().parse::<i64>().ok());
            Some(ZfsInventoryRow {
                name: name.to_string(),
                branch_property,
                owner_property,
                lease_id_property,
                lease_expires_epoch,
                lifecycle,
                creation_epoch,
                metadata_well_formed: fields.len() == 7,
            })
        })
        .collect()
}

/// Map an inventory row to a [`DiscoveredResource`] when it is AH-owned for
/// `deployment_id`.
///
/// A row is included only when its `ah:owner` property equals
/// `deployment_id`. Names are an identity aid, never an ownership proof: an
/// administrator may legitimately create a dataset with an AH-looking name.
/// The old untagged resources predate durable ownership and require the
/// explicitly scoped test-cleanup path rather than automatic recovery.
pub fn zfs_row_to_discovered(
    row: &ZfsInventoryRow,
    deployment_id: &str,
) -> Option<DiscoveredResource> {
    let is_snapshot = row.name.contains('@');
    let (resource_kind, teardown_rank) = match (is_snapshot, row.lifecycle?) {
        (false, ZfsLifecycle::EphemeralWorkspace) => ("clone", 0u8),
        (true, ZfsLifecycle::EphemeralWorkspace) => ("snapshot", 1u8),
        // Retained SnapshotRefs are visible to explicit snapshot GC, not to
        // the intent-less resource reconciler's teardown inventory.
        (_, ZfsLifecycle::RetainedSnapshot) => return None,
    };

    // Ownership gate (R3.2): missing or foreign ownership is not ours.
    if row.owner_property.as_deref() != Some(deployment_id) {
        return None;
    }

    // A name cannot fill missing lifecycle/ownership metadata. This keeps
    // partial or legacy rows out of automatic recovery and deletion.
    let owning_branch_id = row.branch_property.clone().filter(|branch| !branch.is_empty());
    if owning_branch_id.is_none()
        || row.lease_id_property.as_deref().is_none_or(str::is_empty)
        || row.lease_expires_epoch.is_none_or(|expiry| expiry <= 0)
        || row.creation_epoch.is_none_or(|creation| creation <= 0)
        || !row.metadata_well_formed
    {
        return None;
    }

    let creation_time = row
        .creation_epoch
        .and_then(|e| u64::try_from(e).ok())
        .map(|e| UNIX_EPOCH + Duration::from_secs(e));
    let lease_expires_at = row
        .lease_expires_epoch
        .and_then(|e| u64::try_from(e).ok())
        .map(|e| UNIX_EPOCH + Duration::from_secs(e));

    Some(DiscoveredResource {
        kind: ResourceProviderKind::Zfs,
        resource_kind: resource_kind.to_string(),
        identity: row.name.clone(),
        owning_branch_id,
        deployment_id: row.owner_property.clone(),
        lease_id: row.lease_id_property.clone(),
        lease_expires_at,
        creation_time,
        teardown_rank,
    })
}

/// The ZFS resource provider. Btrfs shares the same contract with an analogous
/// naming convention; this type covers ZFS (the substrate with the live
/// `ah gc zfs-snapshots` behavior M2 aligns with).
#[derive(Clone)]
pub struct ZfsResourceProvider {
    runner: Arc<dyn CommandRunner>,
    /// The base dataset new branch clones/snapshots are created under.
    base_dataset: Option<String>,
    /// Whether the generic provider API may allocate resources.
    ///
    /// Production reconciliation only inventories and removes resources. Its
    /// provider is deliberately recovery-only even when a base dataset is
    /// configured, so callers cannot bypass the ledger-backed ZFS allocator.
    allocation_enabled: bool,
    /// Production teardown must pass through the privileged daemon, which
    /// serializes deletion with lease renewal. Injected-runner tests keep the
    /// command path local so exact argv and failure behavior remain testable.
    use_privileged_cleanup: bool,
}

impl ZfsResourceProvider {
    /// Create a recovery-only provider over the real system `zfs` command,
    /// scoped to one dataset tree. Production allocation uses
    /// `ZfsProvider`'s ledger-backed plan API.
    pub fn new(base_dataset: impl Into<String>) -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
            base_dataset: Some(base_dataset.into()),
            allocation_enabled: false,
            use_privileged_cleanup: true,
        }
    }

    /// Create an allocation-capable provider over an injected test runner.
    #[cfg(test)]
    fn with_runner(base_dataset: impl Into<String>, runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            base_dataset: Some(base_dataset.into()),
            allocation_enabled: true,
            use_privileged_cleanup: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn recovery_with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            base_dataset: None,
            allocation_enabled: false,
            use_privileged_cleanup: false,
        }
    }

    /// Create an inventory-only provider for durable, property-tagged AH ZFS
    /// resources. This lets crash recovery find resources created under any
    /// allowed dataset without turning an AH-looking name into ownership.
    pub fn recovery() -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
            base_dataset: None,
            allocation_enabled: false,
            use_privileged_cleanup: true,
        }
    }

    fn exact_resource_exists(&self, name: &str) -> Result<bool> {
        if name.trim().is_empty() {
            return Err(Error::provider("refusing empty ZFS existence probe"));
        }
        let out = self.runner.run("zfs", &["list", "-H", "-o", "name", name]);
        if out.success {
            Ok(true)
        } else if is_zfs_target_absent_error(&out.stderr) {
            Ok(false)
        } else {
            Err(Error::provider(format!(
                "zfs exact existence probe for {name} failed: {}",
                out.stderr.trim()
            )))
        }
    }

    fn observe_local_identity(&self, name: &str) -> Result<LocalAuthority<LocalZfsIdentity>> {
        let out = self.runner.run(
            "zfs",
            &[
                "get",
                "-H",
                "-p",
                "-o",
                "property,value,source",
                "ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle",
                name,
            ],
        );
        if !out.success {
            if is_zfs_target_absent_error(&out.stderr) {
                return Ok(LocalAuthority::Absent);
            }
            return Err(Error::provider(format!(
                "zfs get AH identity for {name} failed: {}",
                out.stderr.trim()
            )));
        }
        Ok(match parse_local_zfs_identity(&out.stdout, name) {
            Ok(identity) => LocalAuthority::Present(identity),
            Err(error) => LocalAuthority::Rejected(error),
        })
    }

    fn local_identity(&self, name: &str) -> Result<Option<LocalZfsIdentity>> {
        match self.observe_local_identity(name)? {
            LocalAuthority::Absent => Ok(None),
            LocalAuthority::Present(identity) => Ok(Some(identity)),
            LocalAuthority::Rejected(error) => Err(error),
        }
    }

    fn require_local_identity(&self, name: &str, expected: &LocalZfsIdentity) -> Result<()> {
        let actual = self.local_identity(name)?.ok_or_else(|| {
            Error::provider(format!(
                "ZFS resource {name} disappeared during identity validation"
            ))
        })?;
        if &actual != expected {
            return Err(Error::provider(format!(
                "refusing to adopt ZFS resource {name}: locally-set AH identity does not match"
            )));
        }
        Ok(())
    }

    fn local_origin(&self, clone: &str) -> Result<Option<String>> {
        let out = self.runner.run("zfs", &["get", "-H", "-p", "-o", "value", "origin", clone]);
        if !out.success {
            if is_zfs_target_absent_error(&out.stderr) {
                return Ok(None);
            }
            return Err(Error::provider(format!(
                "zfs get origin for {clone} failed: {}",
                out.stderr.trim()
            )));
        }
        let mut origins = out.stdout.lines();
        let origin = origins.next().unwrap_or_default().trim();
        if origins.next().is_some() {
            return Err(Error::provider(format!(
                "refusing ZFS clone {clone}: origin query returned multiple values"
            )));
        }
        if origin.is_empty() || origin == "-" {
            return Err(Error::provider(format!(
                "refusing ZFS clone {clone}: origin is missing"
            )));
        }
        Ok(Some(origin.to_string()))
    }

    fn observe_local_creation_epoch(&self, name: &str) -> Result<LocalAuthority<u64>> {
        let out = self.runner.run(
            "zfs",
            &[
                "get",
                "-H",
                "-p",
                "-o",
                "property,value,source",
                "creation",
                name,
            ],
        );
        if !out.success {
            if is_zfs_target_absent_error(&out.stderr) {
                return Ok(LocalAuthority::Absent);
            }
            return Err(Error::provider(format!(
                "zfs get creation for {name} failed: {}",
                out.stderr.trim()
            )));
        }
        Ok(match parse_local_zfs_creation(&out.stdout, name) {
            Ok(creation) => LocalAuthority::Present(creation),
            Err(error) => LocalAuthority::Rejected(error),
        })
    }

    fn local_creation_epoch(&self, name: &str) -> Result<Option<u64>> {
        match self.observe_local_creation_epoch(name)? {
            LocalAuthority::Absent => Ok(None),
            LocalAuthority::Present(creation) => Ok(Some(creation)),
            LocalAuthority::Rejected(error) => Err(error),
        }
    }

    fn dataset_is_managed(&self, dataset: &str) -> bool {
        self.base_dataset.as_deref().is_some_and(|base_dataset| {
            dataset == base_dataset
                || dataset.strip_prefix(base_dataset).is_some_and(|suffix| suffix.starts_with('/'))
        })
    }

    fn resource_is_managed(&self, name: &str) -> bool {
        if self.base_dataset.is_none() {
            true
        } else if let Some((dataset, _)) = name.split_once('@') {
            self.dataset_is_managed(dataset)
        } else {
            zfs_clone_base_dataset(name)
                .is_some_and(|(dataset, _)| self.dataset_is_managed(dataset))
        }
    }

    /// Turn one `zfs list -o <ZFS_INVENTORY_COLUMNS>` stdout into the AH-owned
    /// resources it describes. Shared by the full-pool [`inventory`] and the
    /// ledger-scoped [`inventory_targets`] so both apply the same ownership
    /// gate, the same strict local-authority validation, and the same error
    /// precedence to identical rows.
    ///
    /// Row processing is FILESYSTEM-FIRST and duplicate detection is per-type,
    /// obtained by splitting the single output on the snapshot `@` separator.
    fn discovered_from_inventory_rows(
        &self,
        stdout: &str,
        deployment_id: &str,
    ) -> Result<Vec<DiscoveredResource>> {
        let (snapshot_rows, filesystem_rows): (Vec<_>, Vec<_>) = parse_zfs_inventory_output(stdout)
            .into_iter()
            .partition(|row| row.name.contains('@'));
        let outputs = [("filesystem", filesystem_rows), ("snapshot", snapshot_rows)];
        let mut discovered = Vec::new();
        for (resource_type, rows) in outputs {
            let mut names = std::collections::HashSet::new();
            if rows.iter().any(|row| !names.insert(row.name.clone())) {
                return Err(Error::provider(format!(
                    "duplicate ZFS {resource_type} inventory row"
                )));
            }
            for row in rows {
                // Name-only recovery is intentionally available only inside
                // this provider's configured AH dataset tree. A user-created
                // `*-ah_clone_*` elsewhere in the pool is never ours to reap.
                if !self.resource_is_managed(&row.name) {
                    continue;
                }
                if !row.metadata_well_formed {
                    continue;
                }
                // Fast path: the `zfs list` output above already carries the
                // AH user properties. A row with NONE of them set can never
                // validate — `observe_local_identity` would re-read the same
                // absent properties and land in `Absent`/`Rejected`, both of
                // which `continue` below — so skip the two `zfs get`
                // subprocesses per such row. Without this, daemon startup
                // (which awaits the M3/M4 passes before writing the pid
                // file) shells out once per host dataset, which exceeds the
                // daemon-startup timeouts on hosts with large non-AH ZFS
                // inventories (docker/incus datasets). Rows carrying ANY AH
                // signal still take the strict authority path, so the
                // fail-closed posture is unchanged.
                if row.branch_property.is_none()
                    && row.owner_property.is_none()
                    && row.lease_id_property.is_none()
                    && row.lease_expires_epoch.is_none()
                    && row.lifecycle.is_none()
                {
                    continue;
                }
                let actual = match self.observe_local_identity(&row.name)? {
                    LocalAuthority::Present(identity) => identity,
                    LocalAuthority::Absent => continue,
                    LocalAuthority::Rejected(_) => {
                        tracing::warn!(
                            resource = %row.name,
                            "skipping ZFS inventory row without valid local AH authority"
                        );
                        continue;
                    }
                };
                let local_creation = match self.observe_local_creation_epoch(&row.name)? {
                    LocalAuthority::Present(creation) => creation,
                    LocalAuthority::Absent => continue,
                    LocalAuthority::Rejected(_) => {
                        tracing::warn!(
                            resource = %row.name,
                            "skipping ZFS inventory row without valid creation authority"
                        );
                        continue;
                    }
                };
                let row_matches_local = row.owner_property.as_deref() == Some(&actual.owner)
                    && row.branch_property.as_deref() == Some(&actual.branch)
                    && row.lease_id_property.as_deref() == Some(&actual.lease_id)
                    && row.lease_expires_epoch == i64::try_from(actual.lease_expires_epoch).ok()
                    && row.lifecycle == Some(actual.lifecycle)
                    && row.creation_epoch.and_then(|value| u64::try_from(value).ok())
                        == Some(local_creation);
                if row_matches_local {
                    if let Some(res) = zfs_row_to_discovered(&row, deployment_id) {
                        discovered.push(res);
                    }
                }
            }
        }
        Ok(discovered)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalZfsIdentity {
    owner: String,
    branch: String,
    lease_id: String,
    lease_expires_epoch: u64,
    lifecycle: ZfsLifecycle,
}

/// Result of observing local ZFS authority separately from contacting ZFS.
///
/// Inventory may quarantine a row whose properties fail strict authority
/// validation, but a failed `zfs get` still aborts the provider scan. Exact
/// allocation and deletion paths convert `Rejected` back into an error.
enum LocalAuthority<T> {
    Absent,
    Rejected(Error),
    Present(T),
}

impl LocalZfsIdentity {
    fn has_same_stable_authority(&self, other: &Self) -> bool {
        self.owner == other.owner
            && self.branch == other.branch
            && self.lease_id == other.lease_id
            && self.lifecycle == other.lifecycle
    }
}

fn parse_local_zfs_identity(output: &str, name: &str) -> Result<LocalZfsIdentity> {
    let mut values = std::collections::HashMap::new();
    for line in output.lines() {
        let mut fields = line.split('\t');
        let property = fields.next().unwrap_or_default();
        let value = fields.next().unwrap_or_default();
        let source = fields.next().unwrap_or_default();
        if property.is_empty()
            || fields.next().is_some()
            || values.insert(property, (value, source)).is_some()
        {
            return Err(Error::provider(format!(
                "malformed local AH identity returned for ZFS resource {name}"
            )));
        }
    }

    let expected_properties = [
        ZFS_OWNER_PROPERTY,
        ZFS_BRANCH_PROPERTY,
        ZFS_LEASE_ID_PROPERTY,
        ZFS_LEASE_EXPIRES_PROPERTY,
        ZFS_LIFECYCLE_PROPERTY,
    ];
    if values.len() != expected_properties.len()
        || expected_properties.iter().any(|property| !values.contains_key(property))
    {
        return Err(Error::provider(format!(
            "incomplete or unexpected local AH identity returned for ZFS resource {name}"
        )));
    }

    let local_value = |property: &str| -> Result<&str> {
        match values.get(property) {
            Some(&(value, "local")) if !value.is_empty() && value != "-" => Ok(value),
            Some(&(_, source)) if source != "local" => Err(Error::provider(format!(
                "refusing ZFS resource {name}: {property} is inherited rather than locally set"
            ))),
            _ => Err(Error::provider(format!(
                "refusing ZFS resource {name}: {property} is missing"
            ))),
        }
    };
    let lifecycle = ZfsLifecycle::parse(local_value(ZFS_LIFECYCLE_PROPERTY)?).ok_or_else(|| {
        Error::provider(format!(
            "refusing ZFS resource {name}: unknown {ZFS_LIFECYCLE_PROPERTY}"
        ))
    })?;
    let lease_expires_epoch = local_value(ZFS_LEASE_EXPIRES_PROPERTY)?
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0 && i64::try_from(*value).is_ok())
        .ok_or_else(|| {
            Error::provider(format!(
                "refusing ZFS resource {name}: invalid {ZFS_LEASE_EXPIRES_PROPERTY}"
            ))
        })?;
    Ok(LocalZfsIdentity {
        owner: local_value(ZFS_OWNER_PROPERTY)?.to_string(),
        branch: local_value(ZFS_BRANCH_PROPERTY)?.to_string(),
        lease_id: local_value(ZFS_LEASE_ID_PROPERTY)?.to_string(),
        lease_expires_epoch,
        lifecycle,
    })
}

fn parse_local_zfs_creation(output: &str, name: &str) -> Result<u64> {
    let mut lines = output.lines();
    let line = lines.next().unwrap_or_default();
    if lines.next().is_some() {
        return Err(Error::provider(format!(
            "malformed creation authority returned for ZFS resource {name}"
        )));
    }
    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() != 3 || fields[0] != "creation" || fields[2] != "-" {
        return Err(Error::provider(format!(
            "refusing ZFS resource {name}: creation is missing or has an unexpected source"
        )));
    }
    fields[1]
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0 && i64::try_from(*value).is_ok())
        .ok_or_else(|| {
            Error::provider(format!("refusing ZFS resource {name}: creation is invalid"))
        })
}

#[async_trait::async_trait]
impl ResourceProvider for ZfsResourceProvider {
    fn kind(&self) -> ResourceProviderKind {
        ResourceProviderKind::Zfs
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        // A branch clone is the branch's durable resource; its parent snapshot
        // is planned implicitly with the matching name.
        let planned_name = plan_clone_name(
            self.base_dataset.as_deref().unwrap_or("ah-recovery-only"),
            branch_id,
        );
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: ResourceProviderKind::Zfs,
            resource_kind: "clone".to_string(),
            planned_name,
            idempotency_token: format!(
                "zfs:clone:{}:{branch_id}",
                self.base_dataset.as_deref().unwrap_or("ah-recovery-only")
            ),
        }
    }

    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
        if !self.allocation_enabled {
            return Err(Error::provider(
                "ZFS recovery-only provider cannot allocate resources; use the ledger-backed durable allocator",
            ));
        }
        let base_dataset = self
            .base_dataset
            .as_deref()
            .ok_or_else(|| Error::provider("ZFS recovery provider cannot allocate resources"))?;
        validate_embeddable_branch_id(&plan.branch_id)?;
        let clone = plan.planned_name.clone();
        let snapshot = plan_snapshot_name(base_dataset, &plan.branch_id);
        let lease_id = plan.idempotency_token.clone();
        let identity_matches_allocation = |identity: &LocalZfsIdentity| {
            identity.owner == owner.deployment_id
                && identity.branch == owner.branch_id
                && identity.lease_id == lease_id
                && identity.lifecycle == ZfsLifecycle::EphemeralWorkspace
        };

        // A replay adopts the positive expiry already stamped on the first
        // closure member. Recomputing it would make the same allocation intent
        // fail identity validation or silently extend its lease.
        let clone_existed = self.exact_resource_exists(&clone)?;
        let snapshot_existed = !clone_existed && self.exact_resource_exists(&snapshot)?;
        let mut replayed = clone_existed || snapshot_existed;
        let expected_identity = if clone_existed {
            let clone_identity = self.local_identity(&clone)?.ok_or_else(|| {
                Error::provider(format!("ZFS clone {clone} disappeared during replay"))
            })?;
            if !identity_matches_allocation(&clone_identity) {
                return Err(Error::provider(format!(
                    "refusing to adopt ZFS resource {clone}: locally-set AH identity does not match"
                )));
            }
            let snapshot_identity = self.local_identity(&snapshot)?.ok_or_else(|| {
                Error::provider(format!(
                    "refusing to adopt incomplete ZFS closure: origin snapshot {snapshot} is missing"
                ))
            })?;
            if snapshot_identity != clone_identity
                || self.local_origin(&clone)?.as_deref() != Some(snapshot.as_str())
            {
                return Err(Error::provider(format!(
                    "refusing to adopt ZFS clone {clone}: origin snapshot identity or relation does not match"
                )));
            }
            clone_identity
        } else if snapshot_existed {
            let snapshot_identity = self.local_identity(&snapshot)?.ok_or_else(|| {
                Error::provider(format!("ZFS snapshot {snapshot} disappeared during replay"))
            })?;
            if !identity_matches_allocation(&snapshot_identity) {
                return Err(Error::provider(format!(
                    "refusing to adopt ZFS resource {snapshot}: locally-set AH identity does not match"
                )));
            }
            snapshot_identity
        } else {
            let lease_expires_epoch = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .saturating_add(24 * 60 * 60);
            let identity = LocalZfsIdentity {
                owner: owner.deployment_id.clone(),
                branch: owner.branch_id.clone(),
                lease_id: lease_id.clone(),
                lease_expires_epoch,
                lifecycle: ZfsLifecycle::EphemeralWorkspace,
            };
            let owner_prop = format!("{ZFS_OWNER_PROPERTY}={}", identity.owner);
            let branch_prop = format!("{ZFS_BRANCH_PROPERTY}={}", identity.branch);
            let lease_id_prop = format!("{ZFS_LEASE_ID_PROPERTY}={}", identity.lease_id);
            let lease_expires_prop = format!(
                "{ZFS_LEASE_EXPIRES_PROPERTY}={}",
                identity.lease_expires_epoch
            );
            let lifecycle_prop = format!("{ZFS_LIFECYCLE_PROPERTY}={ZFS_EPHEMERAL_WORKSPACE}");
            let r = self.runner.run(
                "zfs",
                &[
                    "snapshot",
                    "-o",
                    &owner_prop,
                    "-o",
                    &branch_prop,
                    "-o",
                    &lease_id_prop,
                    "-o",
                    &lease_expires_prop,
                    "-o",
                    &lifecycle_prop,
                    &snapshot,
                ],
            );
            if !r.success {
                if r.stderr.to_ascii_lowercase().contains("exists") {
                    replayed = true;
                    let existing = self.local_identity(&snapshot)?.ok_or_else(|| {
                        Error::provider(format!(
                            "ZFS snapshot {snapshot} disappeared after allocation collision"
                        ))
                    })?;
                    if !identity_matches_allocation(&existing) {
                        return Err(Error::provider(format!(
                            "refusing to adopt ZFS snapshot collision {snapshot}: locally-set AH identity does not match"
                        )));
                    }
                    existing
                } else {
                    return Err(Error::provider(format!(
                        "zfs snapshot {snapshot} failed: {}",
                        r.stderr.trim()
                    )));
                }
            } else {
                identity
            }
        };

        // An already-complete replay was fully validated above.
        if !clone_existed {
            let owner_prop = format!("{ZFS_OWNER_PROPERTY}={}", expected_identity.owner);
            let branch_prop = format!("{ZFS_BRANCH_PROPERTY}={}", expected_identity.branch);
            let lease_id_prop = format!("{ZFS_LEASE_ID_PROPERTY}={}", expected_identity.lease_id);
            let lease_expires_prop = format!(
                "{ZFS_LEASE_EXPIRES_PROPERTY}={}",
                expected_identity.lease_expires_epoch
            );
            let lifecycle_prop = format!("{ZFS_LIFECYCLE_PROPERTY}={ZFS_EPHEMERAL_WORKSPACE}");
            // Clone with the same complete ownership closure stamped atomically.
            let r = self.runner.run(
                "zfs",
                &[
                    "clone",
                    "-o",
                    &owner_prop,
                    "-o",
                    &branch_prop,
                    "-o",
                    &lease_id_prop,
                    "-o",
                    &lease_expires_prop,
                    "-o",
                    &lifecycle_prop,
                    &snapshot,
                    &clone,
                ],
            );
            if !r.success {
                if r.stderr.to_ascii_lowercase().contains("exists") {
                    replayed = true;
                    self.require_local_identity(&clone, &expected_identity)?;
                    if self.local_origin(&clone)?.as_deref() != Some(snapshot.as_str()) {
                        return Err(Error::provider(format!(
                            "refusing to adopt ZFS clone {clone}: origin does not match {snapshot}"
                        )));
                    }
                } else {
                    return Err(Error::provider(format!(
                        "zfs clone {snapshot} -> {clone} failed: {}",
                        r.stderr.trim()
                    )));
                }
            }
        }

        if replayed {
            self.require_local_identity(&snapshot, &expected_identity)?;
            self.require_local_identity(&clone, &expected_identity)?;
            if self.local_origin(&clone)?.as_deref() != Some(snapshot.as_str()) {
                return Err(Error::provider(format!(
                    "refusing to adopt ZFS clone {clone}: origin does not match {snapshot}"
                )));
            }
        }

        Ok(ResourceHandle {
            kind: ResourceProviderKind::Zfs,
            resource_kind: "clone".to_string(),
            identity: clone,
            token: plan.idempotency_token.clone(),
            owning_branch_id: owner.branch_id.clone(),
            deployment_id: owner.deployment_id.clone(),
        })
    }

    async fn inventory(&self, deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
        // ONE `zfs list` for both types. Each full-pool enumeration costs
        // ~0.5-2s on its own, and the cost is paid in the kernel behind a
        // pool-wide lock, so two scans do not overlap even when they are
        // issued concurrently — they queue, and on a host whose ZFS control
        // plane is already busy they queue behind everyone else's scans too.
        // Since this inventory runs inside the M3/M4 startup passes, every
        // avoidable enumeration is added directly to how long they take (the
        // daemon used to await them before publishing its PID file). `-t filesystem,snapshot` returns exactly the union of
        // the two separate listings, so the rows below are identical; they
        // simply arrive interleaved (each dataset followed by its snapshots)
        // instead of grouped.
        //
        // Row processing stays FILESYSTEM-FIRST, and duplicate detection stays
        // per-type, by splitting the single output on the snapshot `@`
        // separator. That keeps both the ordering and the error precedence the
        // two-scan version had.
        //
        // On a large or busy pool this scan takes minutes, so it runs as a
        // killable query (`run_read_only_query`): a daemon that is shutting
        // down must not wait for it.
        let out = run_read_only_query(
            self.runner.clone(),
            "zfs",
            zfs_inventory_list_args(std::iter::empty()),
        )
        .await;
        if !out.success {
            return Err(Error::provider(format!(
                "zfs list -t filesystem,snapshot failed: {}",
                out.stderr.trim()
            )));
        }
        self.discovered_from_inventory_rows(&out.stdout, deployment_id)
    }

    /// A **ledger-scoped** inventory: one `zfs list` naming exactly the
    /// substrate targets the caller already knows about, instead of enumerating
    /// the whole pool.
    ///
    /// This is what takes the whole-pool scan off the daemon's readiness path.
    /// A full `zfs list -t filesystem,snapshot` over this project's reference
    /// host enumerates 763 rows in ~0.5-0.7 s behind a pool-wide lock (so
    /// concurrent daemons serialize), while naming the targets answers in
    /// ~10 ms. The startup passes only ever ask "is *this* branch's resource
    /// up?", so the enumeration they pay for buys them nothing.
    ///
    /// A named target that does not exist is the **normal** answer here, not a
    /// failure: `zfs list` exits 1 and writes `cannot open '<name>': dataset
    /// does not exist` to stderr while still printing the rows for the names
    /// that do exist. Those rows are parsed and the exit accepted; a stderr
    /// carrying anything else still fails the query
    /// (see [`zfs_list_stderr_is_only_absences`]).
    async fn inventory_targets(
        &self,
        deployment_id: &str,
        targets: &[String],
    ) -> Result<Vec<DiscoveredResource>> {
        // Duplicate names would make ZFS print a row twice and trip the
        // duplicate-row guard below, so collapse them first. The order is
        // irrelevant to the caller and deterministic for the test suite.
        let unique: Vec<String> = targets
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            // Nothing in the ledger to ask about: the substrate is not
            // consulted at all, which is the common case on a fresh daemon.
            return Ok(Vec::new());
        }
        let mut stdout = String::new();
        for chunk in unique.chunks(ZFS_INVENTORY_TARGET_CHUNK) {
            let out = run_read_only_query(
                self.runner.clone(),
                "zfs",
                zfs_inventory_list_args(chunk.iter().map(String::as_str)),
            )
            .await;
            if !out.success && !zfs_list_stderr_is_only_absences(&out.stderr) {
                return Err(Error::provider(format!(
                    "zfs list -t filesystem,snapshot <targets> failed: {}",
                    out.stderr.trim()
                )));
            }
            stdout.push_str(&out.stdout);
        }
        self.discovered_from_inventory_rows(&stdout, deployment_id)
    }

    /// The substrate names a daemon-startup inventory may be restricted to for
    /// `intents` — every name those ledger rows authorize, or `None` when one
    /// of them cannot be derived completely (then the caller keeps the full
    /// enumeration rather than risking a hidden resource).
    fn startup_inventory_scope(&self, intents: &[ReestablishTarget]) -> Option<Vec<String>> {
        let mut names = std::collections::BTreeSet::new();
        for intent in intents {
            names.extend(zfs_intent_substrate_names(intent)?);
        }
        Some(names.into_iter().collect())
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        if target.resource_kind == "retained-snapshot" {
            return Err(Error::snapshot_cleanup(format!(
                "refusing reconciler deletion of retained ZFS snapshot {}",
                target.identity
            )));
        }
        let expected_kind_matches = match target.resource_kind.as_str() {
            "clone" => !target.identity.contains('@'),
            "snapshot" => target.identity.contains('@'),
            _ => false,
        };
        if !expected_kind_matches {
            return Err(Error::snapshot_cleanup(format!(
                "refusing ZFS deletion with inconsistent resource kind for {}",
                target.identity
            )));
        }
        let Some(actual) = self.local_identity(&target.identity)? else {
            return Ok(DestroyOutcome::AlreadyGone);
        };
        let lease_expires_epoch = target
            .lease_expires_at
            .and_then(|expiry| expiry.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs());
        let expected = match (
            target.deployment_id.as_ref(),
            target.owning_branch_id.as_ref(),
            target.lease_id.as_ref(),
            lease_expires_epoch,
        ) {
            (Some(owner), Some(branch), Some(lease_id), Some(lease_expires_epoch)) => {
                LocalZfsIdentity {
                    owner: owner.clone(),
                    branch: branch.clone(),
                    lease_id: lease_id.clone(),
                    lease_expires_epoch,
                    lifecycle: ZfsLifecycle::EphemeralWorkspace,
                }
            }
            _ => {
                return Err(Error::snapshot_cleanup(format!(
                    "refusing ZFS deletion without complete durable identity for {}",
                    target.identity
                )));
            }
        };
        if actual != expected {
            return Err(Error::snapshot_cleanup(format!(
                "refusing ZFS deletion after local identity changed for {}",
                target.identity
            )));
        }
        let expected_creation = target
            .creation_time
            .and_then(|creation| creation.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .filter(|creation| *creation > 0)
            .ok_or_else(|| {
                Error::snapshot_cleanup(format!(
                    "refusing ZFS deletion without positive creation evidence for {}",
                    target.identity
                ))
            })?;
        if self.local_creation_epoch(&target.identity)? != Some(expected_creation) {
            return Err(Error::snapshot_cleanup(format!(
                "refusing ZFS deletion after creation evidence changed for {}",
                target.identity
            )));
        }

        if self.use_privileged_cleanup {
            let policy = ZfsExactResourcePolicy {
                owner: actual.owner.as_bytes().to_vec(),
                branch: actual.branch.as_bytes().to_vec(),
                lease_id: actual.lease_id.as_bytes().to_vec(),
                lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
            };
            let identity = target.identity.clone();
            let is_clone = target.resource_kind == "clone";
            tokio::task::spawn_blocking(move || {
                let client = DaemonClient::new();
                if is_clone {
                    client.unmount_zfs_exact(&identity, policy.clone()).map_err(|error| {
                        Error::snapshot_cleanup(format!(
                            "failed to unmount exact ZFS clone {identity}: {error}"
                        ))
                    })?;
                }
                client.delete_zfs_exact(&identity, policy).map_err(|error| {
                    Error::snapshot_cleanup(format!(
                        "failed to delete exact ZFS resource {identity}: {error}"
                    ))
                })
            })
            .await
            .map_err(|error| {
                Error::snapshot_cleanup(format!("ZFS cleanup worker failed: {error}"))
            })??;
            return Ok(DestroyOutcome::Destroyed);
        }

        // Exact targets only. Descendants are never authorized by this
        // resource's identity and therefore must never be recursively removed.
        let args: Vec<&str> = if target.resource_kind == "clone" {
            let _ = self.runner.run("zfs", &["unmount", &target.identity]);
            vec!["destroy", &target.identity]
        } else {
            vec!["destroy", &target.identity]
        };
        let out = self.runner.run("zfs", &args);
        if out.success {
            Ok(DestroyOutcome::Destroyed)
        } else if is_zfs_target_absent_error(&out.stderr) {
            // Idempotent: already gone.
            Ok(DestroyOutcome::AlreadyGone)
        } else {
            Err(Error::snapshot_cleanup(format!(
                "zfs destroy {} failed: {}",
                target.identity,
                out.stderr.trim()
            )))
        }
    }

    async fn destroy_all(
        &self,
        resources: &[DiscoveredResource],
    ) -> Result<Vec<(String, DestroyOutcome)>> {
        // A restored workspace can own only its ephemeral clone. Conversely, a
        // retried private-closure cleanup can have already removed the clone and
        // leave only its ephemeral origin snapshot. Retained snapshots never
        // enter this inventory, so either exact singleton is safe to resume.
        if let [resource] = resources {
            if !matches!(resource.resource_kind.as_str(), "clone" | "snapshot") {
                return Err(Error::snapshot_cleanup(
                    "refusing singleton ZFS cleanup for an unknown resource kind",
                ));
            }
            let outcome = self.destroy(resource).await?;
            return Ok(vec![(resource.identity.clone(), outcome)]);
        }
        let clone = resources.iter().find(|resource| resource.resource_kind == "clone");
        let snapshot = resources.iter().find(|resource| resource.resource_kind == "snapshot");
        if resources.len() != 2 || clone.is_none() || snapshot.is_none() {
            return Err(Error::snapshot_cleanup(
                "refusing to destroy mixed or incomplete ZFS resource closure",
            ));
        }
        let clone = clone.expect("checked above");
        let snapshot = snapshot.expect("checked above");
        let snapshot_is_direct_child = snapshot
            .identity
            .strip_prefix(&clone.identity)
            .and_then(|suffix| suffix.strip_prefix('@'))
            .is_some_and(|component| !component.is_empty() && !component.contains('@'));
        let expected = |resource: &DiscoveredResource| -> Result<LocalZfsIdentity> {
            let lease_expires_epoch = resource
                .lease_expires_at
                .and_then(|expiry| expiry.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .filter(|expiry| *expiry > 0);
            match (
                resource.deployment_id.as_ref(),
                resource.owning_branch_id.as_ref(),
                resource.lease_id.as_ref(),
                lease_expires_epoch,
            ) {
                (Some(owner), Some(branch), Some(lease_id), Some(lease_expires_epoch))
                    if !owner.is_empty() && !branch.is_empty() && !lease_id.is_empty() =>
                {
                    Ok(LocalZfsIdentity {
                        owner: owner.clone(),
                        branch: branch.clone(),
                        lease_id: lease_id.clone(),
                        lease_expires_epoch,
                        lifecycle: ZfsLifecycle::EphemeralWorkspace,
                    })
                }
                _ => Err(Error::snapshot_cleanup(
                    "refusing to destroy ZFS closure without complete positive identity",
                )),
            }
        };
        let clone_expected = expected(clone)?;
        let snapshot_expected = expected(snapshot)?;
        // Lease renewal is deliberately retryable and updates exact targets one
        // at a time. A crash between those `zfs set` calls can leave different
        // (but individually valid) expiries on members of the same closure.
        // Expiry is mutable liveness data, not ownership authority; require the
        // immutable owner/branch/token/lifecycle tuple to match instead.
        if !clone_expected.has_same_stable_authority(&snapshot_expected) {
            return Err(Error::snapshot_cleanup(
                "refusing to destroy ZFS closure with mixed member identity",
            ));
        }

        let clone_actual = self.local_identity(&clone.identity)?;
        let snapshot_actual = self.local_identity(&snapshot.identity)?;
        match (clone_actual, snapshot_actual) {
            (None, None) => {
                return Ok(vec![
                    (clone.identity.clone(), DestroyOutcome::AlreadyGone),
                    (snapshot.identity.clone(), DestroyOutcome::AlreadyGone),
                ]);
            }
            (Some(clone_actual), Some(snapshot_actual))
                if clone_actual == clone_expected && snapshot_actual == snapshot_expected =>
            {
                let expected_creation = |resource: &DiscoveredResource| {
                    resource
                        .creation_time
                        .and_then(|creation| creation.duration_since(UNIX_EPOCH).ok())
                        .map(|duration| duration.as_secs())
                        .filter(|creation| *creation > 0)
                        .ok_or_else(|| {
                            Error::snapshot_cleanup(
                                "refusing to destroy ZFS closure without positive creation evidence",
                            )
                        })
                };
                let clone_creation = expected_creation(clone)?;
                let snapshot_creation = expected_creation(snapshot)?;
                if self.local_creation_epoch(&clone.identity)? != Some(clone_creation)
                    || self.local_creation_epoch(&snapshot.identity)? != Some(snapshot_creation)
                {
                    return Err(Error::snapshot_cleanup(
                        "refusing to destroy ZFS closure after creation mismatch",
                    ));
                }
                if !snapshot_is_direct_child
                    && self.local_origin(&clone.identity)?.as_deref()
                        != Some(snapshot.identity.as_str())
                {
                    return Err(Error::snapshot_cleanup(
                        "refusing to destroy ZFS closure after origin mismatch",
                    ));
                }
            }
            _ => {
                return Err(Error::snapshot_cleanup(
                    "refusing to destroy ZFS closure after identity or origin mismatch",
                ));
            }
        }

        if snapshot_is_direct_child {
            let snapshot_outcome = self.destroy(snapshot).await?;
            let dataset_outcome = self.destroy(clone).await?;
            Ok(vec![
                (snapshot.identity.clone(), snapshot_outcome),
                (clone.identity.clone(), dataset_outcome),
            ])
        } else {
            let clone_outcome = self.destroy(clone).await?;
            let snapshot_outcome = self.destroy(snapshot).await?;
            Ok(vec![
                (clone.identity.clone(), clone_outcome),
                (snapshot.identity.clone(), snapshot_outcome),
            ])
        }
    }

    async fn renew_lease(
        &self,
        resources: &[DiscoveredResource],
        branch_id: &str,
        token: &str,
        deployment_id: &str,
        new_expiry: SystemTime,
    ) -> Result<()> {
        if resources.is_empty() || resources.len() > 2 {
            return Err(Error::provider(
                "refusing ZFS renewal for an incomplete or oversized closure",
            ));
        }
        if resources.iter().any(|resource| {
            resource.kind != ResourceProviderKind::Zfs
                || resource.owning_branch_id.as_deref() != Some(branch_id)
                || resource.lease_id.as_deref() != Some(token)
                || resource.deployment_id.as_deref() != Some(deployment_id)
                || resource.resource_kind == "retained-snapshot"
        }) {
            return Err(Error::provider(
                "refusing ZFS renewal for mixed or incomplete stable identity",
            ));
        }
        let has_clone = resources.iter().any(|resource| resource.resource_kind == "clone");
        let snapshots =
            resources.iter().filter(|resource| resource.resource_kind == "snapshot").count();
        if !has_clone || snapshots + 1 != resources.len() {
            return Err(Error::provider(
                "refusing ZFS renewal without one clone and at most one private snapshot",
            ));
        }
        let expiry = new_expiry
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::provider("invalid ZFS renewal deadline"))?
            .as_secs();
        let resources = resources.iter().map(|resource| resource.identity.clone()).collect();
        let identity = ZfsResourceIdentity {
            owner: deployment_id.as_bytes().to_vec(),
            branch: branch_id.as_bytes().to_vec(),
            lease_id: token.as_bytes().to_vec(),
            lease_expires_epoch: expiry,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        tokio::task::spawn_blocking(move || {
            DaemonClient::new()
                .renew_zfs_lease(resources, identity)
                .map_err(|error| Error::provider(format!("ZFS lease renewal failed: {error}")))
        })
        .await
        .map_err(|error| Error::provider(format!("ZFS lease renewal worker failed: {error}")))?
    }

    async fn durable_data_present(&self, target: &ReestablishTarget) -> Result<bool> {
        if matches!(
            target.resource_kind.as_str(),
            ah_local_db::ZFS_STARTING_POINT_CANDIDATE_KIND
                | ah_local_db::ZFS_STARTING_POINT_CLOSURE_KIND
        ) {
            let planned = ah_local_db::ZfsStartingPointClosureIdentity::from_resource_identity(
                &target.planned_name,
            )
            .map_err(|error| {
                Error::provider(format!(
                    "invalid durable ZFS starting-point closure plan: {error}"
                ))
            })?;
            if let Some(identity) = target.identity.as_deref() {
                let published =
                    ah_local_db::ZfsStartingPointClosureIdentity::from_resource_identity(identity)
                        .map_err(|error| {
                            Error::provider(format!(
                                "invalid published ZFS starting-point closure identity: {error}"
                            ))
                        })?;
                if published != planned {
                    return Err(Error::provider(
                        "published ZFS starting-point closure differs from its write-ahead plan",
                    ));
                }
            }
            return Ok(self.exact_resource_exists(&planned.snapshot)?
                || self.exact_resource_exists(&planned.dataset)?);
        }

        let mut candidates = Vec::new();
        if let Some(identity) = target.identity.as_deref().filter(|value| !value.trim().is_empty())
        {
            candidates.push(identity.to_string());
        }
        if !target.planned_name.trim().is_empty()
            && !candidates.iter().any(|name| name == &target.planned_name)
        {
            candidates.push(target.planned_name.clone());
        }
        if let Some((dataset, _)) = zfs_clone_base_dataset(&target.planned_name) {
            let snapshot = plan_snapshot_name(dataset, &target.branch_id);
            if !candidates.iter().any(|name| name == &snapshot) {
                candidates.push(snapshot);
            }
        }

        for candidate in candidates {
            if self.exact_resource_exists(&candidate)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn health(&self) -> ProviderHealth {
        // A host without the `zfs` executable has no ZFS control plane at all,
        // which is not a fault: it is the normal state of an ext4/APFS/NTFS
        // host. Report it as `Unavailable` without running the probe, so the
        // reconciler can skip this provider quietly while the ledger holds no
        // ZFS intent (issue
        // 2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled).
        if !self.runner.program_available("zfs") {
            return ProviderHealth::Unavailable(
                "the `zfs` executable is not on PATH (ZFS is not installed on this host)"
                    .to_string(),
            );
        }
        // Treat an unreachable or unauthorized control plane as degraded. The
        // reconciler may still inventory for diagnostics, but its health gate
        // will prohibit a false "absent" observation from authorizing terminal
        // state when the `zfs` executable or permissions are missing.
        //
        // `-d 0` keeps the probe O(pools) instead of O(every dataset and
        // snapshot on the host). The question this asks is only "can we reach
        // and are we allowed to use the ZFS control plane" — the pool roots
        // answer it through the exact same libzfs/ioctl path a full listing
        // takes, so a missing binary, a missing module and a permission denial
        // all still surface identically. Enumerating the whole pool to answer
        // it is a third full-pool scan on top of the two the inventory already
        // runs, and it sits inside the startup reconcile pass (which the daemon
        // awaited before publishing its PID file until it moved to the
        // background): on a host whose ZFS control plane is busy, that scan
        // alone pushed daemon startup past the budget its callers wait on.
        let output = self.runner.run("zfs", &["list", "-H", "-o", "name", "-d", "0"]);
        if output.success {
            ProviderHealth::Ok
        } else {
            ProviderHealth::Degraded(format!(
                "ZFS control-plane probe failed: {}",
                output.stderr.trim()
            ))
        }
    }
}

/// The `ah:branch`/`ah:owner` property key pair a caller can splat into a
/// `zfs clone -o …` / `zfs set` invocation (exposed for the CLI/reaper).
pub fn zfs_owner_properties(owner: &OwnerTags) -> Vec<String> {
    vec![
        format!("{ZFS_OWNER_PROPERTY}={}", owner.deployment_id),
        format!("{ZFS_BRANCH_PROPERTY}={}", owner.branch_id),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::CommandResult;
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    fn test_log(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX_EPOCH")
            .as_nanos();
        let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-fs-snapshots-zfs-identity");
        std::fs::create_dir_all(&directory).expect("create persistent ZFS identity log directory");
        let path = directory.join(format!(
            "ah-test-zfs-identity-{name}-{}-{nanos}.log",
            std::process::id()
        ));
        std::fs::write(&path, format!("zfs identity regression: {name}\n"))
            .expect("write test log");
        path
    }

    /// A fake `zfs` runner that records the argument vectors it was asked to
    /// run and replies with scripted results, so provider logic is exercised
    /// deterministically with no live ZFS.
    struct FakeZfs {
        calls: Mutex<Vec<Vec<String>>>,
        /// stdout returned for `zfs list …` inventory queries.
        list_stdout: String,
        /// Optional inventory stdout keyed by the requested ZFS resource type.
        list_stdout_by_type: std::collections::HashMap<String, String>,
        /// Inventory command failures keyed by the requested ZFS resource type.
        list_error_by_type: std::collections::HashMap<String, String>,
        /// stdout returned for exact `zfs get` identity validation.
        get_stdout: String,
        /// Optional per-target identity responses for mixed-closure tests.
        get_stdout_by_name: std::collections::HashMap<String, String>,
        /// Exact identity-query failures keyed by target.
        get_error_by_name: std::collections::HashMap<String, String>,
        /// stdout returned for exact clone-origin validation.
        origin_stdout: String,
        /// stdout returned for exact creation-time validation.
        creation_stdout: String,
        /// Optional per-target creation responses for inventory tests.
        creation_stdout_by_name: std::collections::HashMap<String, String>,
        /// Exact creation-query failures keyed by target.
        creation_error_by_name: std::collections::HashMap<String, String>,
        /// When set, exact existence probes succeed only for these names.
        existing_names: Option<HashSet<String>>,
        /// Exact existence probes that must fail with a control-plane error.
        existence_errors: std::collections::HashMap<String, String>,
        /// When true, every `zfs list <name>` existence probe reports "absent"
        /// and every `zfs destroy` reports "dataset does not exist".
        everything_absent: bool,
        /// Exact destroy targets that should fail after being recorded.
        fail_destroy_targets: HashSet<String>,
        /// Verbatim result for a `zfs list` that NAMES explicit targets. Lets a
        /// test model what real ZFS does when one named dataset is absent
        /// (exit 1, valid rows on stdout) and a genuine control-plane failure.
        targeted_list_result: Option<CommandResult>,
    }

    impl FakeZfs {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                list_stdout: String::new(),
                list_stdout_by_type: std::collections::HashMap::new(),
                list_error_by_type: std::collections::HashMap::new(),
                get_stdout: String::new(),
                get_stdout_by_name: std::collections::HashMap::new(),
                get_error_by_name: std::collections::HashMap::new(),
                origin_stdout: String::new(),
                creation_stdout: "creation\t1700000000\t-\n".to_string(),
                creation_stdout_by_name: std::collections::HashMap::new(),
                creation_error_by_name: std::collections::HashMap::new(),
                existing_names: None,
                existence_errors: std::collections::HashMap::new(),
                everything_absent: false,
                fail_destroy_targets: HashSet::new(),
                targeted_list_result: None,
            }
        }
        fn absent() -> Self {
            Self {
                everything_absent: true,
                ..Self::new()
            }
        }
        fn recorded(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommandRunner for FakeZfs {
        fn run(&self, program: &str, args: &[&str]) -> CommandResult {
            self.calls.lock().unwrap().push(
                std::iter::once(program.to_string())
                    .chain(args.iter().map(|s| s.to_string()))
                    .collect(),
            );
            let joined = args.join(" ");
            if joined.starts_with("list ") && args.contains(&"-t") {
                // `-t` carries a comma-separated type list (the inventory asks
                // for `filesystem,snapshot` in ONE call), so resolve each
                // requested type against the per-type fixtures and concatenate
                // them in the order the caller asked for. A per-type error
                // anywhere in the list fails the whole call, which is what a
                // single `zfs list` does.
                let requested: Vec<&str> = args
                    .iter()
                    .position(|arg| *arg == "-t")
                    .and_then(|index| args.get(index + 1))
                    .map(|types| types.split(',').collect())
                    .unwrap_or_default();
                if let Some(error) =
                    requested.iter().find_map(|kind| self.list_error_by_type.get(*kind))
                {
                    return CommandResult::failure(error.clone());
                }
                // Everything after the `-o <columns>` pair is an explicit
                // target name: a LEDGER-SCOPED query rather than a whole-pool
                // enumeration.
                let targets: Vec<&str> = args
                    .iter()
                    .position(|arg| *arg == "-o")
                    .map(|index| args[index.saturating_add(2)..].to_vec())
                    .unwrap_or_default();
                if !targets.is_empty() {
                    if let Some(forced) = &self.targeted_list_result {
                        return forced.clone();
                    }
                }
                let per_type: Vec<&String> = requested
                    .iter()
                    .filter_map(|kind| self.list_stdout_by_type.get(*kind))
                    .collect();
                let stdout = if per_type.is_empty() {
                    self.list_stdout.clone()
                } else {
                    per_type.into_iter().cloned().collect::<Vec<String>>().concat()
                };
                if targets.is_empty() {
                    return CommandResult {
                        success: true,
                        stdout,
                        stderr: String::new(),
                    };
                }
                // Model `zfs list <names…>`: only the named rows come back,
                // and a name with no row makes the command exit non-zero while
                // still printing the rows that do exist.
                let kept: Vec<&str> = stdout
                    .lines()
                    .filter(|line| {
                        line.split('\t').next().is_some_and(|name| targets.contains(&name))
                    })
                    .collect();
                let missing: Vec<&&str> = targets
                    .iter()
                    .filter(|name| {
                        !stdout.lines().any(|line| line.split('\t').next() == Some(**name))
                    })
                    .collect();
                return CommandResult {
                    success: missing.is_empty(),
                    stdout: kept.iter().map(|line| format!("{line}\n")).collect(),
                    stderr: missing
                        .iter()
                        .map(|name| format!("cannot open '{name}': dataset does not exist\n"))
                        .collect(),
                };
            }
            if args.first() == Some(&"get") {
                return if self.everything_absent {
                    CommandResult::failure("dataset does not exist")
                } else if args.contains(&"origin") {
                    CommandResult {
                        success: true,
                        stdout: self.origin_stdout.clone(),
                        stderr: String::new(),
                    }
                } else if args.contains(&"creation") {
                    if let Some(error) =
                        args.last().and_then(|name| self.creation_error_by_name.get(*name))
                    {
                        return CommandResult::failure(error.clone());
                    }
                    CommandResult {
                        success: true,
                        stdout: args
                            .last()
                            .and_then(|name| self.creation_stdout_by_name.get(*name))
                            .cloned()
                            .unwrap_or_else(|| self.creation_stdout.clone()),
                        stderr: String::new(),
                    }
                } else {
                    if let Some(error) =
                        args.last().and_then(|name| self.get_error_by_name.get(*name))
                    {
                        return CommandResult::failure(error.clone());
                    }
                    CommandResult {
                        success: true,
                        stdout: args
                            .last()
                            .and_then(|name| self.get_stdout_by_name.get(*name))
                            .cloned()
                            .unwrap_or_else(|| self.get_stdout.clone()),
                        stderr: String::new(),
                    }
                };
            }
            if args.first() == Some(&"destroy") {
                return if self.everything_absent {
                    CommandResult::failure(format!(
                        "cannot open '{}': dataset does not exist",
                        args.last().unwrap()
                    ))
                } else if args
                    .last()
                    .is_some_and(|target| self.fail_destroy_targets.contains(*target))
                {
                    CommandResult::failure("simulated exact destroy failure")
                } else {
                    CommandResult {
                        success: true,
                        stdout: String::new(),
                        stderr: String::new(),
                    }
                };
            }
            if joined.starts_with("list ") {
                // Control-plane liveness probe: `zfs list -H -o name -d 0`
                // names no dataset, so it is not an existence probe and must
                // not be answered out of `existing_names`. A reachable fake
                // control plane answers it.
                if args.contains(&"-d") {
                    return CommandResult {
                        success: true,
                        stdout: String::new(),
                        stderr: String::new(),
                    };
                }
                // existence probe: `zfs list -H -o name <name>`
                if let Some(error) = args.last().and_then(|name| self.existence_errors.get(*name)) {
                    return CommandResult::failure(error.clone());
                }
                let target_exists = self
                    .existing_names
                    .as_ref()
                    .is_none_or(|names| args.last().is_some_and(|name| names.contains(*name)));
                return if self.everything_absent || !target_exists {
                    CommandResult::failure("dataset does not exist")
                } else {
                    CommandResult {
                        success: true,
                        stdout: String::new(),
                        stderr: String::new(),
                    }
                };
            }
            // snapshot / clone / unmount / set: succeed.
            CommandResult {
                success: true,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    }

    /// M2 verification: a created ZFS clone/snapshot name carries a parseable
    /// owning-branch id recoverable by inventory — a full round-trip through
    /// the naming convention (R3.1), pure and with no live ZFS.
    #[tokio::test]
    async fn test_zfs_provider_identity_naming_roundtrip() {
        let branch = "ah_42_1700000000_7";
        let provider = ZfsResourceProvider::new("tank/agent-harbor/work");

        // 1. plan() chooses the branch clone name up front (R1) and embeds the
        //    branch id (R3.1).
        let plan = provider.plan(branch);
        assert_eq!(
            plan.planned_name,
            "tank/agent-harbor/work-ah_branch_ah_42_1700000000_7"
        );
        // The parallel snapshot name embeds the same id.
        let snapshot = plan_snapshot_name("tank/agent-harbor/work", branch);
        assert_eq!(
            snapshot,
            "tank/agent-harbor/work@ah_snapshot_ah_42_1700000000_7"
        );

        // 2. The name-level parse recovers the exact branch id from both the
        //    clone and the snapshot — the DB-less R3 fallback.
        assert_eq!(
            zfs_clone_owning_branch(&plan.planned_name).as_deref(),
            Some(branch)
        );
        assert_eq!(
            zfs_snapshot_owning_branch(&snapshot).as_deref(),
            Some(branch)
        );

        // 3. Round-trip through inventory: feed a `zfs list` fixture containing
        //    the planned names back through the provider's inventory parse and
        //    recover the same branch id from complete durable ownership.
        let deployment = "deployment-xyz";
        let mut runner = FakeZfs::new();
        runner.list_stdout = format!(
            "{clone}\t{branch}\t{deployment}\tlease-1\t1700000200\t{ZFS_EPHEMERAL_WORKSPACE}\t1700000000\n",
            clone = plan.planned_name
        );
        runner.get_stdout = format!(
            "ah:owner\t{deployment}\tlocal\n\
             ah:branch\t{branch}\tlocal\n\
             ah:lease-id\tlease-1\tlocal\n\
             ah:lease-expires\t1700000200\tlocal\n\
             ah:lifecycle\t{ZFS_EPHEMERAL_WORKSPACE}\tlocal\n"
        );
        let clone_provider =
            ZfsResourceProvider::with_runner("tank/agent-harbor/work", Arc::new(runner));
        let inv = clone_provider.inventory(deployment).await.expect("inventory");
        // The filesystem query yields the clone; the (empty) snapshot query
        // yields nothing here.
        let clone = inv.iter().find(|r| r.resource_kind == "clone").expect("clone discovered");
        assert_eq!(clone.identity, plan.planned_name);
        assert_eq!(clone.owning_branch_id.as_deref(), Some(branch));
        assert_eq!(clone.deployment_id.as_deref(), Some(deployment));
        assert_eq!(
            clone.teardown_rank, 0,
            "a clone is a child, destroyed before its snapshot"
        );

        // An untagged AH-looking snapshot is not recovered automatically: a
        // user may use the same spelling, so name-only deletion is unsafe.
        let snap_rows =
            parse_zfs_inventory_output(&format!("{snapshot}\t-\t-\t-\t-\t-\t1700000000\n"));
        assert!(zfs_row_to_discovered(&snap_rows[0], deployment).is_none());

        let snap_rows = parse_zfs_inventory_output(&format!(
            "{snapshot}\t{branch}\t{deployment}\tlease-1\t1700000200\t{ZFS_EPHEMERAL_WORKSPACE}\t1700000000\n"
        ));
        let snap = zfs_row_to_discovered(&snap_rows[0], deployment).expect("snapshot discovered");
        assert_eq!(snap.owning_branch_id.as_deref(), Some(branch));
        assert_eq!(snap.deployment_id.as_deref(), Some(deployment));
        assert_eq!(
            snap.teardown_rank, 1,
            "a snapshot is a parent, destroyed after its clone"
        );
        let retained_rows = parse_zfs_inventory_output(&format!(
            "{snapshot}\t{branch}\t{deployment}\tretained-lease\t1700000200\t{ZFS_RETAINED_SNAPSHOT}\t1700000000\n"
        ));
        assert!(
            zfs_row_to_discovered(&retained_rows[0], deployment).is_none(),
            "retained SnapshotRefs must not enter reconciler teardown inventory"
        );
    }

    #[tokio::test]
    async fn zfs_resource_provider_stamps_ephemeral_lifecycle_in_atomic_create_commands() {
        let _log = std::fs::File::create(format!(
            "/tmp/ah-test-zfs-atomic-lifecycle-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after UNIX_EPOCH")
                .as_nanos(),
        ))
        .expect("create test log");
        let runner = Arc::new(FakeZfs::absent());
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());
        let plan = provider.plan("branch-1");
        provider
            .create(
                &plan,
                &OwnerTags {
                    branch_id: "branch-1".to_string(),
                    deployment_id: "ah-local".to_string(),
                },
            )
            .await
            .expect("atomic ZFS allocation");
        let allocations: Vec<Vec<String>> = runner
            .recorded()
            .into_iter()
            .filter(|call| matches!(call.get(1).map(String::as_str), Some("snapshot" | "clone")))
            .collect();
        assert_eq!(allocations.len(), 2);
        for command in allocations {
            assert!(
                command
                    .windows(2)
                    .any(|args| args == ["-o", "ah:lifecycle=ephemeral-workspace"]),
                "lifecycle must be part of the allocating zfs command: {command:?}"
            );
        }
    }

    #[tokio::test]
    async fn create_fails_closed_when_exact_existence_probe_fails() {
        let log = test_log("create-existence-probe-failure");
        let mut fake = FakeZfs::new();
        let clone = plan_clone_name("tank/work", "branch-1");
        fake.existence_errors.insert(
            clone.clone(),
            "cannot open 'tank/work-ah_branch_branch-1': permission denied".to_string(),
        );
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());
        let plan = provider.plan("branch-1");

        let error = provider
            .create(
                &plan,
                &OwnerTags {
                    deployment_id: "ah-local".to_string(),
                    branch_id: "branch-1".to_string(),
                },
            )
            .await
            .expect_err("uncertain exact existence must stop allocation");

        assert!(
            error.to_string().contains("exact existence probe"),
            "unexpected error: {error}; log={}",
            log.display()
        );
        let calls = runner.recorded();
        assert_eq!(
            calls,
            vec![vec![
                "zfs".to_string(),
                "list".to_string(),
                "-H".to_string(),
                "-o".to_string(),
                "name".to_string(),
                clone,
            ]],
            "probe failure must issue no snapshot or clone command; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_resource_provider_never_retags_a_name_collision() {
        let log = test_log("name-collision-not-retagged");
        let mut fake = FakeZfs::new();
        fake.get_stdout = "ah:owner\tother-deployment\tlocal\n\
                           ah:branch\tother-branch\tlocal\n\
                           ah:lease-id\tother-lease\tlocal\n\
                           ah:lease-expires\t1700000000\tlocal\n\
                           ah:lifecycle\tephemeral-workspace\tlocal\n"
            .to_string();
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());
        let plan = provider.plan("branch-1");
        let error = provider
            .create(
                &plan,
                &OwnerTags {
                    branch_id: "branch-1".to_string(),
                    deployment_id: "ah-local".to_string(),
                },
            )
            .await
            .expect_err("foreign name collision must fail closed");
        assert!(
            error.to_string().contains("refusing to adopt"),
            "unexpected collision error: {error}; log={}",
            log.display()
        );
        assert!(
            !runner
                .recorded()
                .iter()
                .any(|call| call.get(1).map(String::as_str) == Some("set")),
            "a matching name must never be retagged into AH ownership; log={}",
            log.display()
        );
    }

    #[test]
    fn local_identity_parser_rejects_inherited_lifecycle_authority() {
        let log = test_log("inherited-lifecycle-rejected");
        let output = "ah:owner\tah-local\tlocal\n\
                      ah:branch\tbranch\tlocal\n\
                      ah:lease-id\tlease\tlocal\n\
                      ah:lease-expires\t1700000000\tlocal\n\
                      ah:lifecycle\tephemeral-workspace\tinherited from tank/work\n";
        let error = parse_local_zfs_identity(output, "tank/work/child")
            .expect_err("inherited lifecycle must not authorize deletion");
        assert!(
            error.to_string().contains("inherited"),
            "unexpected inherited-property error: {error}; log={}",
            log.display()
        );
    }

    /// M2 verification: destroy() on an already-gone resource returns Ok
    /// (idempotent), and destroy_all() destroys children before parents.
    #[tokio::test]
    async fn test_provider_destroy_is_idempotent_on_absent_resource() {
        let runner = Arc::new(FakeZfs::absent());
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        let clone = DiscoveredResource {
            kind: ResourceProviderKind::Zfs,
            resource_kind: "clone".to_string(),
            identity: "tank/work-ah_branch_b1".to_string(),
            owning_branch_id: Some("b1".to_string()),
            deployment_id: Some("dep".to_string()),
            lease_id: Some("lease-1".to_string()),
            lease_expires_at: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_200)),
            creation_time: None,
            teardown_rank: 0,
        };
        let snapshot = DiscoveredResource {
            kind: ResourceProviderKind::Zfs,
            resource_kind: "snapshot".to_string(),
            identity: "tank/work@ah_snapshot_b1".to_string(),
            owning_branch_id: Some("b1".to_string()),
            deployment_id: Some("dep".to_string()),
            lease_id: Some("lease-1".to_string()),
            lease_expires_at: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_200)),
            creation_time: None,
            teardown_rank: 1,
        };

        // 1. Idempotent on an absent resource: destroy returns AlreadyGone, Ok.
        let outcome = provider.destroy(&snapshot).await.expect("absent destroy is Ok");
        assert_eq!(outcome, DestroyOutcome::AlreadyGone);

        // 2. Children before parents: on a FRESH provider (so recorded calls
        //    reflect only this closure), pass the closure PARENT-FIRST and
        //    assert destroy_all reorders so the clone (child) is destroyed
        //    before the snapshot (parent). Both are absent, so both are
        //    AlreadyGone.
        let runner = Arc::new(FakeZfs::absent());
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());
        let outcomes = provider
            .destroy_all(&[snapshot.clone(), clone.clone()])
            .await
            .expect("destroy_all");
        assert_eq!(
            outcomes,
            vec![
                (
                    "tank/work-ah_branch_b1".to_string(),
                    DestroyOutcome::AlreadyGone
                ),
                (
                    "tank/work@ah_snapshot_b1".to_string(),
                    DestroyOutcome::AlreadyGone
                ),
            ]
        );

        // The identity probes confirm destroy_all visits the clone before the
        // snapshot even though both have already disappeared. No unchecked
        // destroy command may run after an absent identity probe.
        let probes: Vec<String> = runner
            .recorded()
            .into_iter()
            .filter(|call| call.get(1).map(String::as_str) == Some("get"))
            .map(|call| call.last().cloned().unwrap_or_default())
            .collect();
        assert_eq!(
            probes,
            vec!["tank/work-ah_branch_b1", "tank/work@ah_snapshot_b1"],
            "clone (child) must be checked before snapshot (parent)"
        );
        assert!(
            !runner
                .recorded()
                .iter()
                .any(|call| call.get(1).map(String::as_str) == Some("destroy")),
            "an absent identity probe must not be followed by an unchecked destroy"
        );
    }

    #[tokio::test]
    async fn durable_probe_finds_snapshot_when_strict_inventory_omits_the_closure() {
        let log = test_log("durable-probe-snapshot-only-closure");
        let branch = "branch-1";
        let clone = plan_clone_name("tank/work", branch);
        let snapshot = plan_snapshot_name("tank/work", branch);
        let mut fake = FakeZfs::new();
        fake.existing_names = Some([snapshot.clone()].into_iter().collect());
        let provider = ZfsResourceProvider::with_runner("tank/work", Arc::new(fake));
        let target = ReestablishTarget {
            branch_id: branch.to_string(),
            deployment_id: "ah-local".to_string(),
            identity: Some(clone.clone()),
            planned_name: clone,
            resource_kind: "clone".to_string(),
        };

        assert!(
            provider.durable_data_present(&target).await.expect("exact durable-data probe"),
            "an origin snapshot that survives its clone must keep the durable intent non-terminal; log={}",
            log.display()
        );
    }

    #[test]
    fn parse_zfs_list_output_matches_gc_shape() {
        let out = "tank/a-ah_clone_x\t4096\t1700000000\ntank/b\t8192\t1700000001\n";
        let rows = parse_zfs_list_output(out);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "tank/a-ah_clone_x");
        assert_eq!(rows[0].creation_epoch, Some(1700000000));
    }

    #[test]
    fn clone_base_and_kind_detection() {
        assert_eq!(
            zfs_clone_base_dataset("pool/ds-ah_clone_abc"),
            Some(("pool/ds", ZfsCloneKind::TemporaryWorkspace))
        );
        assert_eq!(
            zfs_clone_base_dataset("pool/ds-ah_branch_b1"),
            Some(("pool/ds", ZfsCloneKind::Branch))
        );
        assert_eq!(zfs_clone_base_dataset("pool/ds"), None);
    }

    #[test]
    fn foreign_deployment_rows_are_skipped() {
        let rows = parse_zfs_inventory_output(
            "tank/x-ah_branch_b1\tb1\tOTHER_DEP\tlease\t1700000000\tephemeral-workspace\t1700000000\n",
        );
        assert!(zfs_row_to_discovered(&rows[0], "MY_DEP").is_none());
        assert!(zfs_row_to_discovered(&rows[0], "OTHER_DEP").is_some());
    }

    #[test]
    fn inventory_parser_fails_closed_for_partial_or_unknown_lifecycle_rows() {
        let _log = std::fs::File::create(format!(
            "/tmp/ah-test-zfs-inventory-lifecycle-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after UNIX_EPOCH")
                .as_nanos(),
        ))
        .expect("create test log");
        let rows = parse_zfs_inventory_output(
            "tank/work@ah_session_keep\tbranch\tdep\tlease\t1\tretained-snapshot\t2\n\
             tank/work@ah_snapshot_old\tbranch\tdep\tlease\t1\t-\t2\n\
             tank/work@ah_snapshot_unknown\tbranch\tdep\tlease\t1\tunsafe\t2\n\
             tank/work@ah_snapshot_legacy\tbranch\tdep\tlease\t1\t2\n",
        );
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].lifecycle, Some(ZfsLifecycle::RetainedSnapshot));
        assert!(rows[1].lifecycle.is_none());
        assert!(rows[2].lifecycle.is_none());
        assert!(rows[3].lifecycle.is_none());
        assert!(zfs_row_to_discovered(&rows[1], "dep").is_none());
        assert!(zfs_row_to_discovered(&rows[2], "dep").is_none());
        assert!(zfs_row_to_discovered(&rows[3], "dep").is_none());
    }

    fn local_identity_fixture(expiry: &str) -> String {
        format!(
            "ah:owner\tah-local\tlocal\n\
             ah:branch\tbranch-1\tlocal\n\
             ah:lease-id\tzfs:clone:tank/work:branch-1\tlocal\n\
             ah:lease-expires\t{expiry}\tlocal\n\
             ah:lifecycle\tephemeral-workspace\tlocal\n"
        )
    }

    fn closure_member(kind: &str, identity: &str) -> DiscoveredResource {
        DiscoveredResource {
            kind: ResourceProviderKind::Zfs,
            resource_kind: kind.to_string(),
            identity: identity.to_string(),
            owning_branch_id: Some("branch-1".to_string()),
            deployment_id: Some("ah-local".to_string()),
            lease_id: Some("zfs:clone:tank/work:branch-1".to_string()),
            lease_expires_at: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_200)),
            creation_time: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            teardown_rank: if kind == "clone" { 0 } else { 1 },
        }
    }

    #[tokio::test]
    async fn allocation_replay_reuses_snapshot_lease_expiry_verbatim() {
        let log = test_log("replay-stable-expiry");
        let snapshot = "tank/work@ah_snapshot_branch-1";
        let clone = "tank/work-ah_branch_branch-1";
        let mut fake = FakeZfs::new();
        fake.existing_names = Some(HashSet::from([snapshot.to_string()]));
        fake.get_stdout = local_identity_fixture("1700000200");
        fake.origin_stdout = format!("{snapshot}\n");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());
        let plan = provider.plan("branch-1");

        provider
            .create(
                &plan,
                &OwnerTags {
                    branch_id: "branch-1".to_string(),
                    deployment_id: "ah-local".to_string(),
                },
            )
            .await
            .expect("snapshot-only replay must complete the closure");

        let allocations: Vec<Vec<String>> = runner
            .recorded()
            .into_iter()
            .filter(|call| matches!(call.get(1).map(String::as_str), Some("snapshot" | "clone")))
            .collect();
        assert_eq!(
            allocations,
            vec![vec![
                "zfs",
                "clone",
                "-o",
                "ah:owner=ah-local",
                "-o",
                "ah:branch=branch-1",
                "-o",
                "ah:lease-id=zfs:clone:tank/work:branch-1",
                "-o",
                "ah:lease-expires=1700000200",
                "-o",
                "ah:lifecycle=ephemeral-workspace",
                snapshot,
                clone,
            ]],
            "replay must preserve the literal persisted expiry; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn existing_clone_replay_rejects_wrong_origin_without_allocation() {
        let log = test_log("replay-wrong-origin-no-command");
        let snapshot = "tank/work@ah_snapshot_branch-1";
        let clone = "tank/work-ah_branch_branch-1";
        let mut fake = FakeZfs::new();
        fake.existing_names = Some(HashSet::from([snapshot.to_string(), clone.to_string()]));
        fake.get_stdout = local_identity_fixture("1700000200");
        fake.origin_stdout = "tank/work@unrelated\n".to_string();
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        let error = provider
            .create(
                &provider.plan("branch-1"),
                &OwnerTags {
                    branch_id: "branch-1".to_string(),
                    deployment_id: "ah-local".to_string(),
                },
            )
            .await
            .expect_err("wrong origin must fail closed");
        assert!(error.to_string().contains("origin snapshot identity or relation"));
        assert!(
            !runner.recorded().iter().any(|call| {
                matches!(
                    call.get(1).map(String::as_str),
                    Some("snapshot" | "clone" | "destroy" | "unmount")
                )
            }),
            "wrong-origin replay must issue no mutating command; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn existing_clone_replay_rejects_origin_identity_mismatch_without_allocation() {
        let log = test_log("replay-origin-identity-mismatch-no-command");
        let snapshot = "tank/work@ah_snapshot_branch-1";
        let clone = "tank/work-ah_branch_branch-1";
        let mut fake = FakeZfs::new();
        fake.existing_names = Some(HashSet::from([snapshot.to_string(), clone.to_string()]));
        fake.get_stdout = local_identity_fixture("1700000200");
        fake.get_stdout_by_name.insert(
            snapshot.to_string(),
            local_identity_fixture("1700000200").replace(
                "ah:branch\tbranch-1\tlocal",
                "ah:branch\tdifferent-branch\tlocal",
            ),
        );
        fake.origin_stdout = format!("{snapshot}\n");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        provider
            .create(
                &provider.plan("branch-1"),
                &OwnerTags {
                    branch_id: "branch-1".to_string(),
                    deployment_id: "ah-local".to_string(),
                },
            )
            .await
            .expect_err("origin identity mismatch must fail closed");
        assert!(
            !runner.recorded().iter().any(|call| {
                matches!(
                    call.get(1).map(String::as_str),
                    Some("snapshot" | "clone" | "destroy" | "unmount")
                )
            }),
            "identity-mismatched replay must issue no mutating command; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn reconciler_inventory_quarantines_inherited_row_and_keeps_valid_resource() {
        let log = test_log("inventory-mixed-inherited-and-valid");
        let _failure_log = FailureLog(log.clone());
        let unsafe_name = "rpool";
        let valid_name = "rpool/agent-harbor/work-ah_branch_branch-1";
        let mut fake = FakeZfs::new();
        fake.list_stdout_by_type.insert(
            "filesystem".to_string(),
            format!(
                "{unsafe_name}\tbranch-unsafe\tah-local\tunsafe-lease\t1700000200\tephemeral-workspace\t1700000000\n\
                 {valid_name}\tbranch-1\tah-local\tzfs:clone:tank/work:branch-1\t1700000200\tephemeral-workspace\t1700000000\n"
            ),
        );
        fake.list_stdout_by_type.insert("snapshot".to_string(), String::new());
        fake.get_stdout_by_name.insert(
            unsafe_name.to_string(),
            "ah:owner\tah-local\tinherited from rpool/ancestor\n\
             ah:branch\tbranch-unsafe\tinherited from rpool/ancestor\n\
             ah:lease-id\tunsafe-lease\tinherited from rpool/ancestor\n\
             ah:lease-expires\t1700000200\tinherited from rpool/ancestor\n\
             ah:lifecycle\tephemeral-workspace\tinherited from rpool/ancestor\n"
                .to_string(),
        );
        fake.get_stdout_by_name
            .insert(valid_name.to_string(), local_identity_fixture("1700000200"));
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::recovery_with_runner(runner.clone());

        let inventory = provider.inventory("ah-local").await;
        let calls = runner.recorded();
        std::fs::write(
            &log,
            format!("inventory={inventory:#?}\ncalls={calls:#?}\n"),
        )
        .expect("write mixed inventory regression log");
        let discovered = inventory.expect("one invalid row must not abort valid ZFS inventory");
        assert_eq!(discovered.len(), 1, "log={}", log.display());
        assert_eq!(discovered[0].identity, valid_name, "log={}", log.display());

        let intent = crate::reconciler::IntentView {
            intent_id: "intent-1".to_string(),
            branch_id: "branch-1".to_string(),
            identity: Some(valid_name.to_string()),
            planned_name: valid_name.to_string(),
            token: "zfs:clone:tank/work:branch-1".to_string(),
            has_identity: true,
            owner_last_seen: UNIX_EPOCH,
            desired_terminated: false,
        };
        let plan = crate::reconciler::classify(&[intent], &discovered);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(file, "reconcile_plan={plan:#?}")
            })
            .expect("append reconcile classification to regression log");
        assert_eq!(plan.matched, vec![(0, 0)], "log={}", log.display());
        assert!(plan.unmatched_intents.is_empty(), "log={}", log.display());
        assert!(
            plan.unknown_resources.is_empty(),
            "inherited row must not be reclassified as an AH-owned unknown; log={}",
            log.display()
        );
        assert!(
            !calls.iter().any(|call| {
                matches!(call.get(1).map(String::as_str), Some("destroy" | "unmount"))
            }),
            "inventory quarantine must not mutate ZFS; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn inherited_inventory_row_cannot_authorize_forged_deletion() {
        let log = test_log("inherited-row-forged-delete-rejected");
        let _failure_log = FailureLog(log.clone());
        let unsafe_name = "rpool";
        let mut fake = FakeZfs::new();
        fake.get_stdout_by_name.insert(
            unsafe_name.to_string(),
            local_identity_fixture("1700000200").replace(
                "ah:lifecycle\tephemeral-workspace\tlocal",
                "ah:lifecycle\tephemeral-workspace\tinherited from rpool/ancestor",
            ),
        );
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::recovery_with_runner(runner.clone());
        let forged = closure_member("clone", unsafe_name);

        let deletion = provider.destroy(&forged).await;
        let calls = runner.recorded();
        std::fs::write(&log, format!("deletion={deletion:#?}\ncalls={calls:#?}\n"))
            .expect("write forged deletion regression log");
        let error = deletion.expect_err("inherited lifecycle must never authorize deletion");
        assert!(
            error.to_string().contains("inherited"),
            "log={}",
            log.display()
        );
        assert!(
            !calls.iter().any(|call| {
                matches!(call.get(1).map(String::as_str), Some("destroy" | "unmount"))
            }),
            "inherited authority must issue no mutating command; log={}",
            log.display()
        );
    }

    #[test]
    fn local_identity_rejects_zero_negative_and_malformed_expiry() {
        let log = test_log("invalid-expiries");
        for expiry in ["0", "-1", "not-an-epoch", "9223372036854775808"] {
            let error = parse_local_zfs_identity(&local_identity_fixture(expiry), "tank/work")
                .expect_err("invalid expiry must fail closed");
            assert!(
                error.to_string().contains("invalid ah:lease-expires"),
                "expiry={expiry}; error={error}; log={}",
                log.display()
            );
        }
    }

    #[test]
    fn local_authority_parsers_reject_duplicate_received_default_and_ambiguous_rows() {
        let log = test_log("local-authority-adversarial-parser");
        for source in ["received", "default"] {
            let output = local_identity_fixture("1700000200").replace(
                "ah:owner\tah-local\tlocal",
                &format!("ah:owner\tah-local\t{source}"),
            );
            assert!(
                parse_local_zfs_identity(&output, "tank/work").is_err(),
                "source={source}; log={}",
                log.display()
            );
        }

        let duplicate = format!(
            "{}ah:owner\tah-local\tlocal\n",
            local_identity_fixture("1700000200")
        );
        assert!(
            parse_local_zfs_identity(&duplicate, "tank/work").is_err(),
            "duplicate authority row must fail; log={}",
            log.display()
        );
        assert!(
            parse_local_zfs_identity(
                &local_identity_fixture("1700000200").replace(
                    "ah:branch\tbranch-1\tlocal",
                    "ah:branch\tbranch-1\tlocal\textra",
                ),
                "tank/work",
            )
            .is_err(),
            "extra tab field must fail; log={}",
            log.display()
        );

        for creation in [
            "creation\t0\t-\n",
            "creation\t-1\t-\n",
            "creation\t9223372036854775808\t-\n",
            "creation\t1700000000\tdefault\n",
            "creation\t1700000000\t-\ncreation\t1700000000\t-\n",
        ] {
            assert!(
                parse_local_zfs_creation(creation, "tank/work").is_err(),
                "creation={creation:?}; log={}",
                log.display()
            );
        }
    }

    #[tokio::test]
    async fn reconciler_inventory_rejects_duplicate_rows_before_authority_commands() {
        let log = test_log("inventory-duplicate-exact-no-mutation");
        let row = "tank/work-ah_branch_branch-1\tbranch-1\tah-local\tlease\t1700000200\tephemeral-workspace\t1700000000\n";
        let mut fake = FakeZfs::new();
        fake.list_stdout = format!("{row}{row}");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        provider
            .inventory("ah-local")
            .await
            .expect_err("duplicate rows must fail closed");
        // The inventory is ONE `zfs list` covering both types, and nothing
        // else may run: no per-row `zfs get` authority probe and no mutating
        // command.
        let calls = runner.recorded();
        assert_eq!(
            calls,
            vec![vec![
                "zfs",
                "list",
                "-H",
                "-p",
                "-t",
                "filesystem,snapshot",
                "-o",
                "name,ah:branch,ah:owner,ah:lease-id,ah:lease-expires,ah:lifecycle,creation",
            ]],
            "duplicate inventory must stop before any authority or mutation command; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn inventory_skips_property_less_rows_without_authority_commands() {
        let log = test_log("inventory-property-less-no-get");
        let _failure_log = FailureLog(log.clone());
        // A host dataset carrying no AH user properties (`-` in every AH
        // column) can never validate, so it must not trigger per-row
        // `zfs get` authority probes: probing every such row makes daemon
        // startup (which awaits the M3/M4 passes before writing the pid
        // file) exceed its timeouts on hosts with large non-AH ZFS
        // inventories (docker/incus datasets).
        let plain = "rpool/var/lib/docker/abc123";
        let valid_name = "rpool/agent-harbor/work-ah_branch_branch-1";
        let mut fake = FakeZfs::new();
        fake.list_stdout_by_type.insert(
            "filesystem".to_string(),
            format!(
                "{plain}\t-\t-\t-\t-\t-\t1700000000\n\
                 {valid_name}\tbranch-1\tah-local\tzfs:clone:tank/work:branch-1\t1700000200\tephemeral-workspace\t1700000000\n"
            ),
        );
        fake.list_stdout_by_type.insert("snapshot".to_string(), String::new());
        fake.get_stdout_by_name
            .insert(valid_name.to_string(), local_identity_fixture("1700000200"));
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::recovery_with_runner(runner.clone());

        let discovered = provider
            .inventory("ah-local")
            .await
            .expect("property-less rows must not abort ZFS inventory");
        let calls = runner.recorded();
        std::fs::write(
            &log,
            format!("inventory={discovered:#?}\ncalls={calls:#?}\n"),
        )
        .expect("write property-less inventory regression log");
        assert_eq!(discovered.len(), 1, "log={}", log.display());
        assert_eq!(discovered[0].identity, valid_name, "log={}", log.display());
        assert!(
            !calls.iter().any(|call| {
                call.get(1).map(String::as_str) == Some("get")
                    && call.last().map(String::as_str) == Some(plain)
            }),
            "property-less row must issue no `zfs get`; log={}",
            log.display()
        );
    }

    // ------------------------------------------------------------------
    // Ledger-scoped startup inventory: the whole-pool enumeration must stay
    // off the path the daemon awaits before writing its PID file.
    // ------------------------------------------------------------------

    fn reestablish_target(resource_kind: &str, planned_name: &str) -> ReestablishTarget {
        ReestablishTarget {
            branch_id: "branch-1".to_string(),
            deployment_id: "ah-local".to_string(),
            identity: None,
            planned_name: planned_name.to_string(),
            resource_kind: resource_kind.to_string(),
        }
    }

    /// The fixture a scoped inventory is expected to find: one AH clone plus
    /// the private origin snapshot of its closure.
    fn scoped_inventory_fixture() -> (FakeZfs, String, String) {
        let clone = "tank/work-ah_branch_branch-1".to_string();
        let snapshot = "tank/work@ah_snapshot_branch-1".to_string();
        let mut fake = FakeZfs::new();
        fake.list_stdout_by_type.insert(
            "filesystem".to_string(),
            format!(
                "{clone}\tbranch-1\tah-local\tzfs:clone:tank/work:branch-1\t1700000200\tephemeral-workspace\t1700000000\n"
            ),
        );
        fake.list_stdout_by_type.insert(
            "snapshot".to_string(),
            format!(
                "{snapshot}\tbranch-1\tah-local\tzfs:clone:tank/work:branch-1\t1700000200\tephemeral-workspace\t1700000000\n"
            ),
        );
        fake.get_stdout_by_name
            .insert(clone.clone(), local_identity_fixture("1700000200"));
        fake.get_stdout_by_name
            .insert(snapshot.clone(), local_identity_fixture("1700000200"));
        (fake, clone, snapshot)
    }

    #[test]
    fn startup_scope_covers_a_workspace_closures_private_origin_snapshot() {
        // A `workspace-closure` intent owns BOTH the planned clone and a
        // private origin snapshot the ledger names only implicitly. Scoping to
        // `planned_name` alone would hide the snapshot from the reconciler's
        // `matched` set, so a reap would destroy the clone and leak its origin.
        let provider = ZfsResourceProvider::recovery_with_runner(Arc::new(FakeZfs::new()));
        let scope = provider
            .startup_inventory_scope(&[reestablish_target(
                "persistent-workspace-closure",
                "tank/work-ah_branch_branch-1",
            )])
            .expect("a derivable closure must be scopable");
        assert_eq!(
            scope,
            vec![
                "tank/work-ah_branch_branch-1".to_string(),
                "tank/work@ah_snapshot_branch-1".to_string(),
            ]
        );
    }

    #[test]
    fn startup_scope_keeps_the_full_scan_when_a_closure_cannot_be_derived() {
        // A closure whose planned clone sits outside its durable branch
        // identity cannot be derived (cleanup rejects such a row too), so the
        // scope must degrade to the full enumeration rather than to a
        // silently incomplete answer.
        let provider = ZfsResourceProvider::recovery_with_runner(Arc::new(FakeZfs::new()));
        assert!(
            provider
                .startup_inventory_scope(&[reestablish_target(
                    "persistent-workspace-closure",
                    "tank/work-ah_branch_someone-else",
                )])
                .is_none()
        );
        // Likewise an unparseable starting-point closure identity.
        assert!(
            provider
                .startup_inventory_scope(&[reestablish_target(
                    ah_local_db::ZFS_STARTING_POINT_CLOSURE_KIND,
                    "not-json",
                )])
                .is_none()
        );
    }

    #[test]
    fn startup_scope_expands_a_starting_points_dataset_and_snapshot() {
        let provider = ZfsResourceProvider::recovery_with_runner(Arc::new(FakeZfs::new()));
        let identity = ah_local_db::ZfsStartingPointClosureIdentity::new(
            "tank/starting-points/base",
            "tank/starting-points/base@ah_starting_point",
        )
        .expect("valid closure")
        .to_resource_identity()
        .expect("serializable closure");
        let scope = provider
            .startup_inventory_scope(&[reestablish_target(
                ah_local_db::ZFS_STARTING_POINT_CLOSURE_KIND,
                &identity,
            )])
            .expect("a parseable closure must be scopable");
        assert_eq!(
            scope,
            vec![
                "tank/starting-points/base".to_string(),
                "tank/starting-points/base@ah_starting_point".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn startup_provider_stack_issues_no_full_pool_enumeration() {
        let log = test_log("startup-scoped-no-full-scan");
        let _failure_log = FailureLog(log.clone());
        // This is the test that makes the change stick: build the exact
        // decorator stack `spawn_local_reconciler` builds for the AWAITED
        // startup passes, drive it the M4 -> M3 -> M10 number of times, and
        // assert on the recorded argv that the whole-pool `zfs list` never
        // happens.
        let (fake, clone, snapshot) = scoped_inventory_fixture();
        let runner = Arc::new(fake);
        let zfs = ZfsResourceProvider::recovery_with_runner(runner.clone());
        let scope = zfs
            .startup_inventory_scope(&[reestablish_target("persistent-workspace-closure", &clone)])
            .expect("scopable intent");
        let stack = crate::resource_provider::CachingResourceProvider::new(Box::new(
            crate::resource_provider::ScopedInventoryProvider::new(Box::new(zfs), scope),
        ));

        for _ in 0..3 {
            let discovered = stack.inventory("ah-local").await.expect("scoped inventory");
            let mut names: Vec<&str> = discovered.iter().map(|r| r.identity.as_str()).collect();
            names.sort_unstable();
            assert_eq!(
                names,
                vec![clone.as_str(), snapshot.as_str()],
                "log={}",
                log.display()
            );
        }

        let calls = runner.recorded();
        std::fs::write(&log, format!("calls={calls:#?}\n")).expect("write scoped startup log");
        let list_calls: Vec<&Vec<String>> = calls
            .iter()
            .filter(|call| call.get(1).map(String::as_str) == Some("list"))
            .collect();
        assert!(
            !list_calls.is_empty(),
            "the scoped pass must still consult ZFS; log={}",
            log.display()
        );
        for call in &list_calls {
            let named_targets = call
                .iter()
                .position(|arg| arg == "-o")
                .is_some_and(|index| call.len() > index + 2);
            assert!(
                named_targets,
                "every startup `zfs list` must name its targets (this one enumerates the whole \
                 pool): {call:?}; log={}",
                log.display()
            );
        }
        // One scan, shared across the three passes by the caching decorator.
        assert_eq!(list_calls.len(), 1, "log={}", log.display());
        assert_eq!(
            list_calls[0],
            &vec![
                "zfs".to_string(),
                "list".to_string(),
                "-H".to_string(),
                "-p".to_string(),
                "-t".to_string(),
                "filesystem,snapshot".to_string(),
                "-o".to_string(),
                ZFS_INVENTORY_COLUMNS.to_string(),
                clone.clone(),
                snapshot.clone(),
            ],
            "log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn targeted_inventory_tolerates_an_absent_target() {
        let log = test_log("targeted-inventory-absent-target");
        let _failure_log = FailureLog(log.clone());
        // `zfs list` exits 1 when a named dataset is gone, yet still prints the
        // rows for the names that exist. An absent target is the NORMAL signal
        // a re-establishment pass is looking for, so that exit must be read as
        // success and the printed rows parsed.
        let (fake, clone, _snapshot) = scoped_inventory_fixture();
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::recovery_with_runner(runner.clone());

        let discovered = provider
            .inventory_targets(
                "ah-local",
                &[clone.clone(), "tank/work-ah_branch_vanished".to_string()],
            )
            .await
            .expect("an absent target must not fail the query");

        std::fs::write(&log, format!("discovered={discovered:#?}\n")).expect("write absent log");
        assert_eq!(discovered.len(), 1, "log={}", log.display());
        assert_eq!(discovered[0].identity, clone, "log={}", log.display());
    }

    #[tokio::test]
    async fn targeted_inventory_fails_loudly_on_a_real_control_plane_error() {
        // The absence tolerance must not swallow a genuine failure: an
        // unloaded module or a permission denial is an observation failure,
        // not proof that a dataset is gone.
        let (mut fake, clone, _snapshot) = scoped_inventory_fixture();
        fake.targeted_list_result = Some(CommandResult::failure(
            "The ZFS modules are not loaded.\nTry running '/sbin/modprobe zfs'.",
        ));
        let provider = ZfsResourceProvider::recovery_with_runner(Arc::new(fake));
        provider
            .inventory_targets("ah-local", std::slice::from_ref(&clone))
            .await
            .expect_err("an unloaded ZFS module must fail the scoped query");

        // Nor may one absent name excuse a second, genuine diagnostic in the
        // same stderr.
        let (mut fake, clone, _snapshot) = scoped_inventory_fixture();
        fake.targeted_list_result = Some(CommandResult {
            success: false,
            stdout: String::new(),
            stderr: "cannot open 'tank/gone': dataset does not exist\n\
                     cannot open 'tank/locked': permission denied\n"
                .to_string(),
        });
        let provider = ZfsResourceProvider::recovery_with_runner(Arc::new(fake));
        provider
            .inventory_targets("ah-local", &[clone])
            .await
            .expect_err("a non-absence diagnostic must still fail the scoped query");
    }

    #[tokio::test]
    async fn targeted_inventory_with_no_targets_touches_no_substrate() {
        // A daemon whose ledger holds no active ZFS intent must not run `zfs`
        // at all on its startup path.
        let runner = Arc::new(FakeZfs::new());
        let provider = ZfsResourceProvider::recovery_with_runner(runner.clone());
        assert!(provider.inventory_targets("ah-local", &[]).await.expect("empty").is_empty());
        assert!(runner.recorded().is_empty());
    }

    #[tokio::test]
    async fn destroy_all_rejects_mixed_closure_before_any_zfs_command() {
        let log = test_log("destroy-all-mixed-no-command");
        let runner = Arc::new(FakeZfs::new());
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());
        let clone = closure_member("clone", "tank/work-ah_branch_branch-1");
        let mut snapshot = closure_member("snapshot", "tank/work@ah_snapshot_branch-1");
        snapshot.lease_id = Some("different-lease".to_string());

        provider
            .destroy_all(&[clone, snapshot])
            .await
            .expect_err("mixed closure must fail closed");
        assert!(
            runner.recorded().is_empty(),
            "mixed closure must issue no command at all; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn destroy_all_accepts_retryable_partial_renewal_expiry_skew() {
        let log = test_log("destroy-all-partial-renewal-expiry-skew");
        let _failure_log = FailureLog(log.clone());
        let clone_name = "tank/work-ah_branch_branch-1";
        let snapshot_name = "tank/work@ah_snapshot_branch-1";
        let mut clone = closure_member("clone", clone_name);
        clone.lease_expires_at = Some(UNIX_EPOCH + Duration::from_secs(1_700_000_300));
        let snapshot = closure_member("snapshot", snapshot_name);

        let mut fake = FakeZfs::new();
        fake.get_stdout_by_name
            .insert(clone_name.to_string(), local_identity_fixture("1700000300"));
        fake.get_stdout_by_name.insert(
            snapshot_name.to_string(),
            local_identity_fixture("1700000200"),
        );
        fake.origin_stdout = format!("{snapshot_name}\n");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        provider
            .destroy_all(&[snapshot, clone])
            .await
            .expect("partial renewal expiry skew must remain cleanup-retryable");
        let mutations: Vec<Vec<String>> = runner
            .recorded()
            .into_iter()
            .filter(|call| matches!(call.get(1).map(String::as_str), Some("unmount" | "destroy")))
            .collect();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut output| {
                use std::io::Write as _;
                writeln!(output, "mutations={mutations:?}")
            })
            .expect("append partial-renewal cleanup evidence");
        assert_eq!(
            mutations,
            vec![
                vec!["zfs", "unmount", clone_name],
                vec!["zfs", "destroy", clone_name],
                vec!["zfs", "destroy", snapshot_name],
            ],
            "expiry skew must not weaken exact clone-before-origin cleanup; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn destroy_all_rejects_creation_mismatch_before_mutation() {
        let log = test_log("destroy-all-creation-mismatch-no-mutation");
        let clone_name = "tank/work-ah_branch_branch-1";
        let snapshot_name = "tank/work@ah_snapshot_branch-1";
        let mut fake = FakeZfs::new();
        fake.get_stdout = local_identity_fixture("1700000200");
        fake.creation_stdout = "creation\t1700000001\t-\n".to_string();
        fake.origin_stdout = format!("{snapshot_name}\n");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        provider
            .destroy_all(&[
                closure_member("clone", clone_name),
                closure_member("snapshot", snapshot_name),
            ])
            .await
            .expect_err("creation mismatch must fail whole-closure preflight");
        assert!(
            !runner.recorded().iter().any(|call| {
                matches!(call.get(1).map(String::as_str), Some("unmount" | "destroy"))
            }),
            "creation mismatch must issue no mutating command; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn destroy_all_uses_exact_non_recursive_clone_then_origin_commands() {
        let log = test_log("destroy-all-exact-argv");
        let clone_name = "tank/work-ah_branch_branch-1";
        let snapshot_name = "tank/work@ah_snapshot_branch-1";
        let mut fake = FakeZfs::new();
        fake.get_stdout = local_identity_fixture("1700000200");
        fake.origin_stdout = format!("{snapshot_name}\n");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        provider
            .destroy_all(&[
                closure_member("snapshot", snapshot_name),
                closure_member("clone", clone_name),
            ])
            .await
            .expect("valid exact closure deletion");
        let mutations: Vec<Vec<String>> = runner
            .recorded()
            .into_iter()
            .filter(|call| matches!(call.get(1).map(String::as_str), Some("unmount" | "destroy")))
            .collect();
        assert_eq!(
            mutations,
            vec![
                vec!["zfs", "unmount", clone_name],
                vec!["zfs", "destroy", clone_name],
                vec!["zfs", "destroy", snapshot_name],
            ],
            "valid teardown must be exact, clone-first, and non-recursive; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn destroy_all_uses_exact_snapshot_then_dataset_for_starting_point_closure() {
        let log = test_log("destroy-all-starting-point-exact-order");
        let _failure_log = FailureLog(log.clone());
        let dataset = "tank/work/ah_starting_point_branch-1";
        let snapshot = "tank/work/ah_starting_point_branch-1@ah_snapshot_branch-1";
        let mut fake = FakeZfs::new();
        fake.get_stdout = local_identity_fixture("1700000200");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        let outcomes = provider
            .destroy_all(&[
                closure_member("clone", dataset),
                closure_member("snapshot", snapshot),
            ])
            .await
            .expect("valid direct-snapshot starting-point closure deletion");
        assert_eq!(
            outcomes,
            vec![
                (snapshot.to_string(), DestroyOutcome::Destroyed),
                (dataset.to_string(), DestroyOutcome::Destroyed),
            ],
            "log={}",
            log.display()
        );
        let calls = runner.recorded();
        let mutations: Vec<Vec<String>> = calls
            .iter()
            .filter(|call| matches!(call.get(1).map(String::as_str), Some("unmount" | "destroy")))
            .cloned()
            .collect();
        assert_eq!(
            mutations,
            vec![
                vec!["zfs", "destroy", snapshot],
                vec!["zfs", "unmount", dataset],
                vec!["zfs", "destroy", dataset],
            ],
            "starting-point teardown must be exact, child-first, and non-recursive; log={}",
            log.display()
        );
        assert!(
            !calls.iter().any(|call| call.iter().any(|arg| arg == "-r" || arg == "-R")),
            "starting-point recovery must never issue recursive ZFS mutation; log={}",
            log.display()
        );
        assert!(
            !calls.iter().any(|call| call.contains(&"origin".to_string())),
            "a direct child snapshot is not a clone origin; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn starting_point_durable_probe_checks_typed_members_not_json_as_a_zfs_name() {
        let log = test_log("starting-point-durable-probe-typed-members");
        let _failure_log = FailureLog(log.clone());
        let dataset = "tank/work/ah_starting_point_probe";
        let snapshot = "tank/work/ah_starting_point_probe@ah_snapshot_probe";
        let closure = ah_local_db::ZfsStartingPointClosureIdentity::new(dataset, snapshot)
            .expect("valid starting-point closure")
            .to_resource_identity()
            .expect("canonical closure identity");
        let mut fake = FakeZfs::new();
        fake.existing_names = Some(HashSet::from([dataset.to_string()]));
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());
        let target = ReestablishTarget {
            branch_id: "starting-point-probe".to_string(),
            deployment_id: "ah-local".to_string(),
            identity: None,
            planned_name: closure.clone(),
            resource_kind: ah_local_db::ZFS_STARTING_POINT_CANDIDATE_KIND.to_string(),
        };

        assert!(
            provider
                .durable_data_present(&target)
                .await
                .expect("probe canonical starting-point closure"),
            "the surviving dataset must keep its candidate non-terminal; log={}",
            log.display()
        );
        let probes: Vec<String> = runner
            .recorded()
            .into_iter()
            .filter(|call| call.get(1).map(String::as_str) == Some("list"))
            .filter_map(|call| call.last().cloned())
            .collect();
        assert_eq!(probes, vec![snapshot, dataset], "log={}", log.display());
        assert!(
            !probes.contains(&closure),
            "canonical JSON authority must never be passed to zfs(8) as a resource name; log={}",
            log.display()
        );

        let malformed = ReestablishTarget {
            planned_name: "{\"dataset\":\"tank/work/foreign\"}".to_string(),
            ..target
        };
        let before = runner.recorded().len();
        provider
            .durable_data_present(&malformed)
            .await
            .expect_err("malformed closure authority must fail closed");
        assert_eq!(
            runner.recorded().len(),
            before,
            "malformed authority must issue no ZFS command; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn destroy_all_clone_failure_never_attempts_snapshot_destroy() {
        let log = test_log("destroy-all-clone-failure-preserves-origin");
        let clone_name = "tank/work-ah_branch_branch-1";
        let snapshot_name = "tank/work@ah_snapshot_branch-1";
        let mut fake = FakeZfs::new();
        fake.get_stdout = local_identity_fixture("1700000200");
        fake.origin_stdout = format!("{snapshot_name}\n");
        fake.fail_destroy_targets.insert(clone_name.to_string());
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        provider
            .destroy_all(&[
                closure_member("snapshot", snapshot_name),
                closure_member("clone", clone_name),
            ])
            .await
            .expect_err("clone failure must fail closure teardown");
        let mutations: Vec<Vec<String>> = runner
            .recorded()
            .into_iter()
            .filter(|call| matches!(call.get(1).map(String::as_str), Some("unmount" | "destroy")))
            .collect();
        assert_eq!(
            mutations,
            vec![
                vec!["zfs", "unmount", clone_name],
                vec!["zfs", "destroy", clone_name],
            ],
            "snapshot destroy must not be attempted after clone failure; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn destroy_all_retries_private_snapshot_after_clone_was_already_removed() {
        let log = test_log("destroy-all-retries-private-snapshot-singleton");
        let _failure_log = FailureLog(log.clone());
        let snapshot_name = "tank/work@ah_snapshot_branch-1";
        let mut fake = FakeZfs::new();
        fake.get_stdout = local_identity_fixture("1700000200");
        let runner = Arc::new(fake);
        let provider = ZfsResourceProvider::with_runner("tank/work", runner.clone());

        let outcomes = provider
            .destroy_all(&[closure_member("snapshot", snapshot_name)])
            .await
            .expect("partial cleanup retry must remove the remaining private origin");
        assert_eq!(
            outcomes,
            vec![(snapshot_name.to_string(), DestroyOutcome::Destroyed)],
            "singleton private-origin retry outcome changed; log={}",
            log.display()
        );
        let mutations: Vec<Vec<String>> = runner
            .recorded()
            .into_iter()
            .filter(|call| matches!(call.get(1).map(String::as_str), Some("unmount" | "destroy")))
            .collect();
        assert_eq!(
            mutations,
            vec![vec!["zfs", "destroy", snapshot_name]],
            "retry must delete only the exact remaining snapshot; log={}",
            log.display()
        );
    }

    /// A host without the `zfs` executable: the health probe is not run and
    /// the provider reports `Unavailable`, not `Degraded`.
    #[tokio::test]
    async fn health_is_unavailable_when_zfs_is_not_installed() {
        struct NoZfs(Mutex<Vec<String>>);
        impl CommandRunner for NoZfs {
            fn run(&self, program: &str, _args: &[&str]) -> CommandResult {
                self.0.lock().unwrap().push(program.to_string());
                CommandResult::failure(format!(
                    "failed to spawn {program}: No such file or directory (os error 2)"
                ))
            }
            fn program_available(&self, _program: &str) -> bool {
                false
            }
        }
        let runner = Arc::new(NoZfs(Mutex::new(Vec::new())));
        let provider = ZfsResourceProvider::recovery_with_runner(runner.clone());

        let health = provider.health().await;
        assert!(
            matches!(&health, ProviderHealth::Unavailable(reason) if reason.contains("zfs")),
            "{health:?}"
        );
        assert!(runner.0.lock().unwrap().is_empty(), "no probe is spawned");
    }

    /// An installed `zfs` whose probe fails is still `Degraded`.
    #[tokio::test]
    async fn health_is_degraded_when_the_installed_zfs_probe_fails() {
        struct FailingZfs;
        impl CommandRunner for FailingZfs {
            fn run(&self, _program: &str, _args: &[&str]) -> CommandResult {
                CommandResult::failure("permission denied")
            }
        }
        let provider = ZfsResourceProvider::recovery_with_runner(Arc::new(FailingZfs));
        assert!(matches!(
            provider.health().await,
            ProviderHealth::Degraded(_)
        ));
    }
}
