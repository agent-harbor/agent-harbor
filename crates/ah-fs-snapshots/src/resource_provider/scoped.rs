// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A ledger-scoped inventory view over any [`ResourceProvider`].
//!
//! The daemon runs the M4 re-establishment, M3 reconcile, and M10
//! cleanup-candidate passes as it starts (in the background since issue
//! `2026-10-29-hot-upgrade-successor-stuck-starting`; before that it awaited
//! them before writing its PID file), and each of those calls
//! [`ResourceProvider::inventory`]. For ZFS that is a **whole-pool** `zfs list`,
//! which the kernel serves behind a pool-wide lock: concurrent daemons queue
//! rather than overlap, so the enumeration lands directly on how long the
//! startup passes take and on every other ZFS client on the host.
//!
//! None of those startup passes need a full enumeration. They consult the
//! inventory **per ledger row** — M4 as a membership test
//! (`discovered.iter().any(|d| reestablish_matches(&target, d))`) and M3
//! through `classify`, whose `matched`/`unmatched_intents` are decided entirely
//! by the rows the caller asked about. [`ScopedInventoryProvider`] wraps a
//! provider so its `inventory` answers only about a fixed set of substrate
//! names — the names the ledger's active intents already authorize — and the
//! enumeration those passes do not need never happens.
//!
//! What a scoped pass cannot produce is `classify`'s `unknown_resources`: AH-
//! owned resources that no intent claims. Those are a *discovery* concern, not
//! a re-establishment one, and deferring them is safe because nothing is ever
//! destroyed on first sighting — `decide_quarantine` requires a resource to
//! persist across `min_scans` inventories and meet a minimum age first. Moving
//! the first sighting off the readiness path shifts when that counter starts,
//! not whether the guard holds. The daemon therefore runs one **full** pass in
//! the background immediately after the startup passes (see
//! [`crate::reestablish::spawn_local_reconciler`]), so discovery is prompt
//! without slowing them down.
//!
//! The decorator is deliberately *inside* any
//! [`CachingResourceProvider`](super::caching::CachingResourceProvider): a
//! scoped answer must never be cached where a later full `inventory` could
//! serve it as though nothing else existed.

use std::time::SystemTime;

use ah_fs_snapshots_traits::Result;

use super::{
    DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, RecoverOutcome,
    ReestablishOutcome, ReestablishTarget, ResourceHandle, ResourcePlan, ResourceProvider,
    ResourceProviderKind,
};

/// A [`ResourceProvider`] decorator whose `inventory` is restricted to a fixed
/// set of substrate names (see the [module docs](self)).
pub struct ScopedInventoryProvider {
    inner: Box<dyn ResourceProvider>,
    targets: Vec<String>,
}

impl ScopedInventoryProvider {
    /// Restrict `inner`'s inventory to exactly `targets`.
    pub fn new(inner: Box<dyn ResourceProvider>, targets: Vec<String>) -> Self {
        Self { inner, targets }
    }

    /// The substrate names this view answers about.
    pub fn targets(&self) -> &[String] {
        &self.targets
    }
}

impl std::fmt::Debug for ScopedInventoryProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedInventoryProvider")
            .field("kind", &self.inner.kind())
            .field("targets", &self.targets.len())
            .finish()
    }
}

#[async_trait::async_trait]
impl ResourceProvider for ScopedInventoryProvider {
    fn kind(&self) -> ResourceProviderKind {
        self.inner.kind()
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        self.inner.plan(branch_id)
    }

    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
        self.inner.create(plan, owner).await
    }

    async fn inventory(&self, deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
        self.inner.inventory_targets(deployment_id, &self.targets).await
    }

    async fn inventory_targets(
        &self,
        deployment_id: &str,
        targets: &[String],
    ) -> Result<Vec<DiscoveredResource>> {
        // Narrow to the intersection rather than widening the view: this type
        // exists to bound what the substrate is asked about, and a caller
        // naming something outside the scope must not reach past it.
        let narrowed: Vec<String> = targets
            .iter()
            .filter(|name| self.targets.iter().any(|scoped| scoped == *name))
            .cloned()
            .collect();
        self.inner.inventory_targets(deployment_id, &narrowed).await
    }

    fn startup_inventory_scope(&self, _intents: &[ReestablishTarget]) -> Option<Vec<String>> {
        // Already scoped; re-scoping a scoped view has no meaning.
        None
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        self.inner.destroy(target).await
    }

    async fn destroy_all(
        &self,
        resources: &[DiscoveredResource],
    ) -> Result<Vec<(String, DestroyOutcome)>> {
        // Delegate: providers such as ZFS override `destroy_all` with closure
        // validation and exact command sequences that must be preserved.
        self.inner.destroy_all(resources).await
    }

    fn creation_time(&self, resource: &DiscoveredResource) -> Option<SystemTime> {
        self.inner.creation_time(resource)
    }

    fn renews_owner_on_match(&self) -> bool {
        self.inner.renews_owner_on_match()
    }

    async fn health(&self) -> ProviderHealth {
        self.inner.health().await
    }

    async fn recover(&self) -> Result<RecoverOutcome> {
        self.inner.recover().await
    }

    async fn durable_data_present(&self, target: &ReestablishTarget) -> Result<bool> {
        self.inner.durable_data_present(target).await
    }

    async fn reestablish(&self, target: &ReestablishTarget) -> Result<ReestablishOutcome> {
        self.inner.reestablish(target).await
    }

    async fn renew_lease(
        &self,
        resources: &[DiscoveredResource],
        branch_id: &str,
        token: &str,
        deployment_id: &str,
        new_expiry: SystemTime,
    ) -> Result<()> {
        self.inner
            .renew_lease(resources, branch_id, token, deployment_id, new_expiry)
            .await
    }

    fn invalidate_inventory_cache(&self) {
        self.inner.invalidate_inventory_cache();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records every `inventory`/`inventory_targets` call so a test can prove
    /// the scoped view never issues an unrestricted enumeration.
    #[derive(Default)]
    struct RecordingProvider {
        full_scans: Mutex<usize>,
        scoped_calls: Mutex<Vec<Vec<String>>>,
        rows: Mutex<Vec<DiscoveredResource>>,
    }

    fn row(identity: &str) -> DiscoveredResource {
        DiscoveredResource {
            kind: ResourceProviderKind::Zfs,
            resource_kind: "clone".to_string(),
            identity: identity.to_string(),
            owning_branch_id: Some("b1".to_string()),
            deployment_id: Some("d1".to_string()),
            lease_id: None,
            lease_expires_at: None,
            creation_time: None,
            teardown_rank: 0,
        }
    }

    #[async_trait::async_trait]
    impl ResourceProvider for RecordingProvider {
        fn kind(&self) -> ResourceProviderKind {
            ResourceProviderKind::Zfs
        }

        fn plan(&self, branch_id: &str) -> ResourcePlan {
            ResourcePlan {
                branch_id: branch_id.to_string(),
                kind: self.kind(),
                resource_kind: "clone".to_string(),
                planned_name: format!("tank/work-ah_branch_{branch_id}"),
                idempotency_token: format!("tok-{branch_id}"),
            }
        }

        async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
            Ok(ResourceHandle {
                kind: self.kind(),
                resource_kind: plan.resource_kind.clone(),
                identity: plan.planned_name.clone(),
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            })
        }

        async fn inventory(&self, _deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
            *self.full_scans.lock().expect("full_scans") += 1;
            Ok(self.rows.lock().expect("rows").clone())
        }

        async fn inventory_targets(
            &self,
            _deployment_id: &str,
            targets: &[String],
        ) -> Result<Vec<DiscoveredResource>> {
            self.scoped_calls.lock().expect("scoped").push(targets.to_vec());
            Ok(self
                .rows
                .lock()
                .expect("rows")
                .iter()
                .filter(|r| targets.contains(&r.identity))
                .cloned()
                .collect())
        }

        async fn destroy(&self, _target: &DiscoveredResource) -> Result<DestroyOutcome> {
            Ok(DestroyOutcome::AlreadyGone)
        }
    }

    #[tokio::test]
    async fn scoped_inventory_never_enumerates_the_substrate() {
        let inner = std::sync::Arc::new(RecordingProvider::default());
        *inner.rows.lock().expect("rows") = vec![row("tank/kept"), row("tank/stranger")];
        let scoped = ScopedInventoryProvider::new(
            Box::new(SharedRecording(inner.clone())),
            vec!["tank/kept".to_string()],
        );

        let discovered = scoped.inventory("d1").await.expect("scoped inventory");

        assert_eq!(
            discovered.iter().map(|r| r.identity.as_str()).collect::<Vec<_>>(),
            vec!["tank/kept"],
            "a scoped view answers only about the names it was given"
        );
        assert_eq!(
            *inner.full_scans.lock().expect("full_scans"),
            0,
            "the scoped startup path must issue no full enumeration"
        );
        assert_eq!(
            *inner.scoped_calls.lock().expect("scoped"),
            vec![vec!["tank/kept".to_string()]]
        );
    }

    #[tokio::test]
    async fn empty_scope_asks_the_substrate_nothing() {
        let inner = std::sync::Arc::new(RecordingProvider::default());
        *inner.rows.lock().expect("rows") = vec![row("tank/stranger")];
        let scoped = ScopedInventoryProvider::new(Box::new(SharedRecording(inner.clone())), vec![]);

        assert!(scoped.inventory("d1").await.expect("empty scope").is_empty());
        assert_eq!(*inner.full_scans.lock().expect("full_scans"), 0);
    }

    #[tokio::test]
    async fn explicit_targets_cannot_widen_the_scope() {
        let inner = std::sync::Arc::new(RecordingProvider::default());
        *inner.rows.lock().expect("rows") = vec![row("tank/kept"), row("tank/stranger")];
        let scoped = ScopedInventoryProvider::new(
            Box::new(SharedRecording(inner.clone())),
            vec!["tank/kept".to_string()],
        );

        let discovered = scoped
            .inventory_targets(
                "d1",
                &["tank/kept".to_string(), "tank/stranger".to_string()],
            )
            .await
            .expect("narrowed targets");

        assert_eq!(
            discovered.iter().map(|r| r.identity.as_str()).collect::<Vec<_>>(),
            vec!["tank/kept"]
        );
        assert_eq!(
            *inner.scoped_calls.lock().expect("scoped"),
            vec![vec!["tank/kept".to_string()]],
            "a name outside the scope is never asked about"
        );
    }

    /// Shared handle so a test can keep the recorder while the decorator owns
    /// a `Box<dyn ResourceProvider>`.
    struct SharedRecording(std::sync::Arc<RecordingProvider>);

    #[async_trait::async_trait]
    impl ResourceProvider for SharedRecording {
        fn kind(&self) -> ResourceProviderKind {
            self.0.kind()
        }
        fn plan(&self, branch_id: &str) -> ResourcePlan {
            self.0.plan(branch_id)
        }
        async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
            self.0.create(plan, owner).await
        }
        async fn inventory(&self, deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
            self.0.inventory(deployment_id).await
        }
        async fn inventory_targets(
            &self,
            deployment_id: &str,
            targets: &[String],
        ) -> Result<Vec<DiscoveredResource>> {
            self.0.inventory_targets(deployment_id, targets).await
        }
        async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
            self.0.destroy(target).await
        }
    }
}
