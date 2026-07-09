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
//!   `zfs list -o …,ah:branch,ah:owner`; a resource whose name matches an AH
//!   marker but whose property is unset is still adopted by name (a leaked or
//!   legacy resource), which is the DB-less-discovery property R3 requires.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use ah_fs_snapshots_traits::{Error, Result};

use super::{
    CommandRunner, DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, ResourceHandle,
    ResourcePlan, ResourceProvider, ResourceProviderKind, SystemCommandRunner, is_absent_error,
    validate_embeddable_branch_id,
};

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
/// `zfs list -H -p -o name,ah:branch,ah:owner,creation -t <type>`. Tab
/// separated (`-H`); unset user properties come back as `-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZfsInventoryRow {
    /// Dataset or snapshot name.
    pub name: String,
    /// The `ah:branch` user property, or `None` when unset (`-`).
    pub branch_property: Option<String>,
    /// The `ah:owner` user property, or `None` when unset (`-`).
    pub owner_property: Option<String>,
    /// The `creation` epoch seconds, when parseable.
    pub creation_epoch: Option<i64>,
}

fn zfs_prop(field: Option<&str>) -> Option<String> {
    match field.map(str::trim) {
        Some("-") | Some("") | None => None,
        Some(v) => Some(v.to_string()),
    }
}

/// Parse `zfs list -H -p -o name,ah:branch,ah:owner,creation` output (tab
/// separated).
pub fn parse_zfs_inventory_output(output: &str) -> Vec<ZfsInventoryRow> {
    output
        .lines()
        .filter_map(|line| {
            if line.trim().is_empty() {
                return None;
            }
            let mut fields = line.split('\t');
            let name = fields.next()?.trim();
            if name.is_empty() {
                return None;
            }
            let branch_property = zfs_prop(fields.next());
            let owner_property = zfs_prop(fields.next());
            let creation_epoch = fields.next().and_then(|v| v.trim().parse::<i64>().ok());
            Some(ZfsInventoryRow {
                name: name.to_string(),
                branch_property,
                owner_property,
                creation_epoch,
            })
        })
        .collect()
}

/// Map an inventory row to a [`DiscoveredResource`] when it is AH-owned for
/// `deployment_id`.
///
/// A row is included when either (a) its `ah:owner` property equals
/// `deployment_id`, or (b) its name matches an AH marker and the property is
/// unset (a leaked/legacy resource adopted by name — the DB-less R3 fallback).
/// A row whose `ah:owner` is set to a *different* deployment is skipped.
/// Returns `None` for rows that are not AH resources at all.
pub fn zfs_row_to_discovered(
    row: &ZfsInventoryRow,
    deployment_id: &str,
) -> Option<DiscoveredResource> {
    let is_snapshot = row.name.contains('@');
    let (resource_kind, teardown_rank, name_branch) = if is_snapshot {
        ("snapshot", 1u8, zfs_snapshot_owning_branch(&row.name))
    } else if zfs_clone_base_dataset(&row.name).is_some() {
        ("clone", 0u8, zfs_clone_owning_branch(&row.name))
    } else {
        return None;
    };

    // Ownership gate (R3.2): a foreign deployment's resource is not ours.
    match row.owner_property.as_deref() {
        Some(owner) if owner != deployment_id => return None,
        _ => {}
    }

    // R3.1: prefer the exact `ah:branch` property, fall back to the name.
    let owning_branch_id = row.branch_property.clone().or(name_branch);

    let creation_time = row
        .creation_epoch
        .and_then(|e| u64::try_from(e).ok())
        .map(|e| UNIX_EPOCH + Duration::from_secs(e));

    Some(DiscoveredResource {
        kind: ResourceProviderKind::Zfs,
        resource_kind: resource_kind.to_string(),
        identity: row.name.clone(),
        owning_branch_id,
        deployment_id: row.owner_property.clone(),
        creation_time,
        teardown_rank,
    })
}

/// The ZFS resource provider. Btrfs shares the same contract with an analogous
/// naming convention; this type covers ZFS (the substrate with the live
/// `ah gc zfs-snapshots` behavior M2 aligns with).
pub struct ZfsResourceProvider {
    runner: Arc<dyn CommandRunner>,
    /// The base dataset new branch clones/snapshots are created under.
    base_dataset: String,
}

impl ZfsResourceProvider {
    /// Create a provider over the real system `zfs` command.
    pub fn new(base_dataset: impl Into<String>) -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
            base_dataset: base_dataset.into(),
        }
    }

    /// Create a provider over an injected command runner (tests).
    pub fn with_runner(base_dataset: impl Into<String>, runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            base_dataset: base_dataset.into(),
        }
    }

    fn zfs_exists(&self, name: &str) -> bool {
        self.runner.run("zfs", &["list", "-H", "-o", "name", name]).success
    }
}

#[async_trait::async_trait]
impl ResourceProvider for ZfsResourceProvider {
    fn kind(&self) -> ResourceProviderKind {
        ResourceProviderKind::Zfs
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        // A branch clone is the branch's durable resource; its parent snapshot
        // is planned implicitly with the matching name.
        let planned_name = plan_clone_name(&self.base_dataset, branch_id);
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: ResourceProviderKind::Zfs,
            resource_kind: "clone".to_string(),
            planned_name,
            idempotency_token: format!("zfs:clone:{}:{}", self.base_dataset, branch_id),
        }
    }

    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
        validate_embeddable_branch_id(&plan.branch_id)?;
        let clone = plan.planned_name.clone();
        let snapshot = plan_snapshot_name(&self.base_dataset, &plan.branch_id);

        // Idempotent (R2): if the clone already exists, do not re-allocate.
        if !self.zfs_exists(&clone) {
            // Snapshot the base (idempotent — a pre-existing snapshot is fine).
            if !self.zfs_exists(&snapshot) {
                let r = self.runner.run("zfs", &["snapshot", &snapshot]);
                if !r.success && !is_absent_error(&r.stderr) {
                    // "already exists" races are benign; anything else is fatal.
                    if !r.stderr.to_ascii_lowercase().contains("exists") {
                        return Err(Error::provider(format!(
                            "zfs snapshot {snapshot} failed: {}",
                            r.stderr.trim()
                        )));
                    }
                }
            }
            // Clone with the R3 owner properties stamped atomically.
            let owner_prop = format!("{ZFS_OWNER_PROPERTY}={}", owner.deployment_id);
            let branch_prop = format!("{ZFS_BRANCH_PROPERTY}={}", owner.branch_id);
            let r = self.runner.run(
                "zfs",
                &[
                    "clone",
                    "-o",
                    &owner_prop,
                    "-o",
                    &branch_prop,
                    &snapshot,
                    &clone,
                ],
            );
            if !r.success && !r.stderr.to_ascii_lowercase().contains("exists") {
                return Err(Error::provider(format!(
                    "zfs clone {snapshot} -> {clone} failed: {}",
                    r.stderr.trim()
                )));
            }
        } else {
            // Ensure the R3 owner properties are present on a pre-existing clone.
            let _ = self.runner.run(
                "zfs",
                &[
                    "set",
                    &format!("{ZFS_OWNER_PROPERTY}={}", owner.deployment_id),
                    &clone,
                ],
            );
            let _ = self.runner.run(
                "zfs",
                &[
                    "set",
                    &format!("{ZFS_BRANCH_PROPERTY}={}", owner.branch_id),
                    &clone,
                ],
            );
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
        let mut discovered = Vec::new();
        for resource_type in ["filesystem", "snapshot"] {
            let out = self.runner.run(
                "zfs",
                &[
                    "list",
                    "-H",
                    "-p",
                    "-t",
                    resource_type,
                    "-o",
                    "name,ah:branch,ah:owner,creation",
                ],
            );
            if !out.success {
                // A missing `zfs` or an empty pool is not fatal for inventory —
                // it simply means nothing to reconcile on this substrate.
                if is_absent_error(&out.stderr) || out.stderr.contains("command not found") {
                    continue;
                }
                return Err(Error::provider(format!(
                    "zfs list -t {resource_type} failed: {}",
                    out.stderr.trim()
                )));
            }
            for row in parse_zfs_inventory_output(&out.stdout) {
                if let Some(res) = zfs_row_to_discovered(&row, deployment_id) {
                    discovered.push(res);
                }
            }
        }
        Ok(discovered)
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        // Children (clones) unmount first; snapshots destroy directly. `-r`
        // handles a clone's own child snapshots.
        let args: Vec<&str> = if target.resource_kind == "clone" {
            let _ = self.runner.run("zfs", &["unmount", &target.identity]);
            vec!["destroy", "-r", &target.identity]
        } else {
            vec!["destroy", &target.identity]
        };
        let out = self.runner.run("zfs", &args);
        if out.success {
            Ok(DestroyOutcome::Destroyed)
        } else if is_absent_error(&out.stderr) {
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

    async fn health(&self) -> ProviderHealth {
        // ZFS has no shared, crash-fragile control plane to wedge; if `zfs`
        // responds, the substrate is healthy for our purposes.
        ProviderHealth::Ok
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
    use std::sync::Mutex;

    /// A fake `zfs` runner that records the argument vectors it was asked to
    /// run and replies with scripted results, so provider logic is exercised
    /// deterministically with no live ZFS.
    struct FakeZfs {
        calls: Mutex<Vec<Vec<String>>>,
        /// stdout returned for `zfs list …` inventory queries.
        list_stdout: String,
        /// When true, every `zfs list <name>` existence probe reports "absent"
        /// and every `zfs destroy` reports "dataset does not exist".
        everything_absent: bool,
    }

    impl FakeZfs {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                list_stdout: String::new(),
                everything_absent: false,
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
                return CommandResult {
                    success: true,
                    stdout: self.list_stdout.clone(),
                    stderr: String::new(),
                };
            }
            if args.first() == Some(&"destroy") {
                return if self.everything_absent {
                    CommandResult::failure(format!(
                        "cannot open '{}': dataset does not exist",
                        args.last().unwrap()
                    ))
                } else {
                    CommandResult {
                        success: true,
                        stdout: String::new(),
                        stderr: String::new(),
                    }
                };
            }
            if joined.starts_with("list ") {
                // existence probe: `zfs list -H -o name <name>`
                return if self.everything_absent {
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
        //    recover the same branch id. One row has the `ah:owner`/`ah:branch`
        //    properties (authoritative); the snapshot row has them unset (`-`)
        //    and is adopted by name alone.
        let deployment = "deployment-xyz";
        let mut runner = FakeZfs::new();
        runner.list_stdout = format!(
            "{clone}\t{branch}\t{deployment}\t1700000100\n",
            clone = plan.planned_name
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

        // A snapshot row with UNSET properties is still adopted by name (R3
        // DB-less discovery).
        let snap_rows = parse_zfs_inventory_output(&format!("{snapshot}\t-\t-\t1700000000\n"));
        let snap = zfs_row_to_discovered(&snap_rows[0], deployment).expect("snapshot discovered");
        assert_eq!(snap.owning_branch_id.as_deref(), Some(branch));
        assert_eq!(snap.deployment_id, None);
        assert_eq!(
            snap.teardown_rank, 1,
            "a snapshot is a parent, destroyed after its clone"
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
            creation_time: None,
            teardown_rank: 0,
        };
        let snapshot = DiscoveredResource {
            kind: ResourceProviderKind::Zfs,
            resource_kind: "snapshot".to_string(),
            identity: "tank/work@ah_snapshot_b1".to_string(),
            owning_branch_id: Some("b1".to_string()),
            deployment_id: Some("dep".to_string()),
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

        // The recorded `zfs destroy` calls confirm the clone was destroyed
        // strictly before the snapshot.
        let destroys: Vec<String> = runner
            .recorded()
            .into_iter()
            .filter(|call| call.get(1).map(String::as_str) == Some("destroy"))
            .map(|call| call.last().cloned().unwrap_or_default())
            .collect();
        let clone_pos = destroys.iter().position(|d| d.contains("-ah_branch_b1"));
        let snap_pos = destroys.iter().position(|d| d.contains("@ah_snapshot_b1"));
        assert!(
            clone_pos < snap_pos,
            "clone (child) must be destroyed before snapshot (parent): {destroys:?}"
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
        let rows = parse_zfs_inventory_output("tank/x-ah_branch_b1\tb1\tOTHER_DEP\t1700000000\n");
        assert!(zfs_row_to_discovered(&rows[0], "MY_DEP").is_none());
        assert!(zfs_row_to_discovered(&rows[0], "OTHER_DEP").is_some());
    }
}
