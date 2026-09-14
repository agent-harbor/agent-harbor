// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The logical-branch resource provider — Task-Resource-Management M16.
//!
//! # The gap this closes
//!
//! An AgentHarborFS *logical* branch (`<mount>/branches/<id>`) is created over the
//! control transport, not by allocating a host-visible mount/backing image. The
//! path-based FSKit ([`super::fskit`]) and FUSE ([`super::fuse`]) inventories
//! recover ownership from the substrate *path* (`agentharborfs-fskit-<branch>`,
//! `FUSE_MOUNT_PREFIX<branch>`) and therefore **never see** a logical branch. So
//! before M16 the substrate reconciler could neither SEE, MATCH, nor
//! `confirm_absent` a logical branch, which is the single root cause behind both
//! (a) R3 owner-stamping being unprovable for a branch substrate and (b) a
//! server-side branch obligation recorded under the FSKit/FUSE bucket being
//! *falsely discharged* (permanently unmatched → reaped past salvage →
//! `confirm_absent` trivially true → terminated while the branch still lives).
//!
//! [`AgentHarborFsBranchProvider`] gives logical branches a first-class
//! control-protocol inventory: `inventory` lists branches via the injected
//! [`BranchControl`] transport and maps each to a
//! [`DiscoveredResource`] carrying its **owning-branch id** (the R3.1 stamp),
//! `destroy` deletes the branch over the transport, and a confirming
//! re-inventory (the reconciler's `confirm_absent`) is a real list-back rather
//! than a trivially-true check.
//!
//! # Identity mechanism (R3)
//!
//! - **Owning branch (R3.1)** is a label the branch carries — surfaced by
//!   [`BranchListEntry::owner`]. The `ah agent branch` / REST create paths stamp
//!   the ledger owner id into the branch (via the branch name, absent a
//!   dedicated proto label), so [`intent_matches_resource`] can match a branch
//!   *substrate* by owning-branch id.
//! - **`ah-owner` (R3.2)** — all branches listed by a host's control transport
//!   belong to that host's deployment, so `inventory` stamps the reconciler's
//!   `deployment_id` onto each discovered resource.
//!
//! # Layering (dependency inversion)
//!
//! `ah-fs-snapshots` must not depend on the crate that owns the AgentHarborFS
//! control-transport client (`ah-cli`) — that would be a dependency cycle. So
//! the transport is abstracted behind [`BranchControl`], which the CLI/daemon
//! side implements and injects when it constructs the reconciler's provider set
//! (`local_resource_providers_with_branch_control`).

use std::sync::Arc;
use std::time::SystemTime;

use ah_fs_snapshots_traits::{Error, Result};

use super::{
    DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, ResourceHandle, ResourcePlan,
    ResourceProvider, ResourceProviderKind,
};

/// The substrate resource kind logical branches are inventoried under.
pub const BRANCH_RESOURCE_KIND: &str = "branch";

/// One logical branch as seen by the control transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchListEntry {
    /// The branch id (`<mount>/branches/<id>`) — the substrate identity used to
    /// match against a recorded intent and to `destroy`.
    pub id: String,
    /// The owning-branch id recovered from the branch's stamp (R3.1), when the
    /// branch was created with the M16 owner stamp; `None` for a branch created
    /// before the stamp (a quarantine candidate rather than an owner match).
    pub owner: Option<String>,
}

/// The minimal AgentHarborFS control-transport surface [`AgentHarborFsBranchProvider`]
/// needs. Implemented on the CLI/daemon side (which owns the transport) and
/// injected here (dependency inversion — see the module docs).
#[async_trait::async_trait]
pub trait BranchControl: Send + Sync {
    /// List the logical branches currently present, each with its owner stamp.
    ///
    /// Implementations MUST inventory **gracefully** — return an empty list (not
    /// an error) when the AgentHarborFS control plane is simply not present on this
    /// host — so registering the provider on a host with no mount is a safe
    /// no-op, exactly like the other providers.
    async fn list(&self) -> Result<Vec<BranchListEntry>>;

    /// Delete the branch `id` over the control transport. **Idempotent**: a
    /// branch that is already gone is a safe no-op.
    async fn delete(&self, id: &str) -> Result<()>;

    /// Whether `id` is still present in the branch listing (the list-back that
    /// makes `confirm_absent` meaningful). Defaults to scanning [`list`](Self::list).
    async fn is_present(&self, id: &str) -> Result<bool> {
        Ok(self.list().await?.iter().any(|b| b.id == id))
    }
}

/// The logical-branch resource provider (M16).
pub struct AgentHarborFsBranchProvider {
    control: Arc<dyn BranchControl>,
}

impl AgentHarborFsBranchProvider {
    /// Create a provider over an injected control transport.
    pub fn new(control: Arc<dyn BranchControl>) -> Self {
        Self { control }
    }
}

#[async_trait::async_trait]
impl ResourceProvider for AgentHarborFsBranchProvider {
    fn kind(&self) -> ResourceProviderKind {
        ResourceProviderKind::AgentHarborFsBranch
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: ResourceProviderKind::AgentHarborFsBranch,
            resource_kind: BRANCH_RESOURCE_KIND.to_string(),
            // The planned name carries the owning-branch id (R3.1) so an intent
            // can be matched by planned name before the R2 identity write-back.
            planned_name: format!("agentharborfs-branch-{branch_id}"),
            idempotency_token: format!("agentharborfs-branch:{branch_id}"),
        }
    }

    /// Allocation for logical branches happens over the control transport at the
    /// `ah branch create` entry point (which owns the snapshot id and name), not
    /// through this reconciler-facing provider. The provider participates in
    /// inventory / destroy / confirm only, so `create` is unsupported here.
    async fn create(&self, _plan: &ResourcePlan, _owner: &OwnerTags) -> Result<ResourceHandle> {
        Err(Error::provider(
            "AgentHarborFsBranchProvider does not allocate branches; create them via the \
             control transport (`ah branch create`)",
        ))
    }

    async fn inventory(&self, deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
        let branches = self.control.list().await?;
        Ok(branches
            .into_iter()
            .map(|b| DiscoveredResource {
                kind: ResourceProviderKind::AgentHarborFsBranch,
                resource_kind: BRANCH_RESOURCE_KIND.to_string(),
                identity: b.id,
                owning_branch_id: b.owner,
                // Every branch this host's control transport lists belongs to
                // this host's deployment (R3.2).
                deployment_id: Some(deployment_id.to_string()),
                lease_id: None,
                lease_expires_at: None,
                creation_time: None,
                teardown_rank: 0,
            })
            .collect())
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        // Idempotent: only report `Destroyed` if the branch was actually present
        // before the delete; an already-gone branch is `AlreadyGone`.
        let present_before = self.control.is_present(&target.identity).await?;
        self.control.delete(&target.identity).await?;
        Ok(if present_before {
            DestroyOutcome::Destroyed
        } else {
            DestroyOutcome::AlreadyGone
        })
    }

    fn renews_owner_on_match(&self) -> bool {
        // A logical branch IS its own ownership root: its presence in the branch
        // listing is the heartbeat that proves the owner lives (M16). See the
        // trait-method docs on `ResourceProvider::renews_owner_on_match`.
        true
    }

    fn creation_time(&self, resource: &DiscoveredResource) -> Option<SystemTime> {
        resource.creation_time
    }

    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// An in-memory [`BranchControl`] for tests: a branch table plus a record of
    /// delete calls, so a test can drive inventory/destroy/list-back without a
    /// real AgentHarborFS mount.
    #[derive(Clone, Default)]
    struct FakeBranchControl {
        branches: Arc<Mutex<Vec<BranchListEntry>>>,
        deletes: Arc<Mutex<Vec<String>>>,
    }

    impl FakeBranchControl {
        fn new(branches: Vec<BranchListEntry>) -> Self {
            Self {
                branches: Arc::new(Mutex::new(branches)),
                deletes: Arc::new(Mutex::new(Vec::new())),
            }
        }
        fn deletes(&self) -> Vec<String> {
            self.deletes.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl BranchControl for FakeBranchControl {
        async fn list(&self) -> Result<Vec<BranchListEntry>> {
            Ok(self.branches.lock().unwrap().clone())
        }
        async fn delete(&self, id: &str) -> Result<()> {
            self.deletes.lock().unwrap().push(id.to_string());
            self.branches.lock().unwrap().retain(|b| b.id != id);
            Ok(())
        }
    }

    fn entry(id: &str, owner: Option<&str>) -> BranchListEntry {
        BranchListEntry {
            id: id.to_string(),
            owner: owner.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn inventory_surfaces_owning_branch_and_deployment() {
        let control = FakeBranchControl::new(vec![
            entry("br-1", Some("branch-owner-1")),
            entry("br-2", None),
        ]);
        let provider = AgentHarborFsBranchProvider::new(Arc::new(control));
        let discovered = provider.inventory("dep-A").await.expect("inventory");
        assert_eq!(discovered.len(), 2);
        assert_eq!(discovered[0].identity, "br-1");
        assert_eq!(discovered[0].resource_kind, "branch");
        assert_eq!(
            discovered[0].owning_branch_id.as_deref(),
            Some("branch-owner-1")
        );
        assert_eq!(discovered[0].deployment_id.as_deref(), Some("dep-A"));
        assert_eq!(discovered[1].owning_branch_id, None);
    }

    #[tokio::test]
    async fn destroy_deletes_then_list_back_confirms_absent() {
        let control = FakeBranchControl::new(vec![entry("br-1", Some("owner-1"))]);
        let provider = AgentHarborFsBranchProvider::new(Arc::new(control.clone()));
        let target = provider.inventory("dep-A").await.expect("inventory")[0].clone();

        assert_eq!(
            provider.destroy(&target).await.expect("destroy"),
            DestroyOutcome::Destroyed
        );
        assert_eq!(control.deletes(), vec!["br-1".to_string()]);

        // A real list-back now shows the branch gone; a second destroy is a
        // safe idempotent no-op.
        let post = provider.inventory("dep-A").await.expect("inventory");
        assert!(post.is_empty(), "list-back confirms the branch is gone");
        assert_eq!(
            provider.destroy(&target).await.expect("destroy again"),
            DestroyOutcome::AlreadyGone
        );
    }

    #[test]
    fn plan_carries_owner_and_kind() {
        let provider = AgentHarborFsBranchProvider::new(Arc::new(FakeBranchControl::default()));
        let plan = provider.plan("branch-owner-7");
        assert_eq!(plan.planned_name, "agentharborfs-branch-branch-owner-7");
        assert_eq!(plan.resource_kind, "branch");
        assert!(provider.renews_owner_on_match());
    }
}
