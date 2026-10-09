// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A self-invalidating inventory cache over any [`ResourceProvider`].
//!
//! The daemon runs three full substrate passes back-to-back at startup — the M4
//! re-establishment pass, the M3 reconcile pass, and the M10 cleanup-candidate
//! publish — and each pass calls [`ResourceProvider::inventory`] on every
//! provider. A ZFS inventory is one `zfs list` over the whole pool plus one
//! `zfs get` per row, so three passes triple that cost on every daemon start,
//! even when nothing changed between the passes.
//!
//! [`CachingResourceProvider`] decorates any provider and serves `inventory`
//! from a cache that it invalidates **itself** whenever a mutation it performs
//! actually changed the substrate:
//!
//! - [`DestroyOutcome::Destroyed`](super::DestroyOutcome::Destroyed) (but not
//!   `AlreadyGone` — an idempotent no-op leaves the substrate untouched),
//! - [`ReestablishOutcome::Reestablished`](super::ReestablishOutcome::Reestablished)
//!   (but not `AlreadyEstablished` / `NoHandleNeeded`),
//! - [`RecoverOutcome::Recovered`](super::RecoverOutcome::Recovered) (but not
//!   `NotSupported` / `NoActionNeeded`),
//! - a successful `create` (a new resource exists) or `renew_lease` (the
//!   `ah:lease-expires` properties inventory reads were rewritten).
//!
//! `destroy_all` is delegated to the inner provider (so providers with closure
//! validation, like ZFS, keep their exact semantics) and invalidates when any
//! member reports `Destroyed`.
//!
//! No-op outcomes keep the cache: the M4→M3→M10 startup sequence shares ONE
//! inventory scan per provider whenever the passes change nothing — the common
//! case — while any pass that reaps, re-mounts, recovers, creates, or renews
//! forces the next pass to re-scan. The cache is keyed by `deployment_id`, and
//! [`ResourceProvider::invalidate_inventory_cache`] drops it explicitly; the
//! periodic reconcile loop calls that at the top of every tick so externally
//! caused substrate drift (an operator destroying a dataset between ticks) is
//! never hidden by a stale cache.

use std::sync::Mutex;
use std::time::SystemTime;

use ah_fs_snapshots_traits::Result;

use super::{
    DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, RecoverOutcome,
    ReestablishOutcome, ReestablishTarget, ResourceHandle, ResourcePlan, ResourceProvider,
    ResourceProviderKind,
};

/// One cached inventory scan.
#[derive(Debug, Clone)]
struct CachedInventory {
    /// The `deployment_id` the scan was taken for.
    deployment_id: String,
    /// The scan result.
    resources: Vec<DiscoveredResource>,
}

/// A [`ResourceProvider`] decorator that caches `inventory` and invalidates the
/// cache on exactly the mutation outcomes that change the substrate (see the
/// [module docs](self)).
pub struct CachingResourceProvider {
    inner: Box<dyn ResourceProvider>,
    cached: Mutex<Option<CachedInventory>>,
}

impl CachingResourceProvider {
    /// Wrap `inner` with a self-invalidating inventory cache.
    pub fn new(inner: Box<dyn ResourceProvider>) -> Self {
        Self {
            inner,
            cached: Mutex::new(None),
        }
    }

    /// Drop the cached inventory, if any.
    fn clear(&self) {
        // The critical sections below never panic (plain clone/store), so a
        // poisoned mutex can only come from a panic elsewhere; recover the
        // guard rather than failing the pass.
        self.cached.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
    }
}

impl std::fmt::Debug for CachingResourceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachingResourceProvider")
            .field("kind", &self.inner.kind())
            .field(
                "cached",
                &self
                    .cached
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .as_ref()
                    .map(|c| c.resources.len()),
            )
            .finish()
    }
}

#[async_trait::async_trait]
impl ResourceProvider for CachingResourceProvider {
    fn kind(&self) -> ResourceProviderKind {
        self.inner.kind()
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        self.inner.plan(branch_id)
    }

    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
        let handle = self.inner.create(plan, owner).await?;
        // A new resource exists on the substrate; any cached scan is stale.
        self.clear();
        Ok(handle)
    }

    async fn inventory(&self, deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
        // Fast path: serve the cached scan. The guard is dropped before any
        // `.await` — the clone happens under the lock, the delegate call does
        // not hold it.
        if let Some(hit) = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|c| c.deployment_id == deployment_id)
            .map(|c| c.resources.clone())
        {
            return Ok(hit);
        }
        let resources = self.inner.inventory(deployment_id).await?;
        *self.cached.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(CachedInventory {
                deployment_id: deployment_id.to_string(),
                resources: resources.clone(),
            });
        Ok(resources)
    }

    async fn inventory_targets(
        &self,
        deployment_id: &str,
        targets: &[String],
    ) -> Result<Vec<DiscoveredResource>> {
        // A cached scan is a FULL one, so filtering it answers a targeted
        // question exactly and for free.
        if let Some(full) = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|c| c.deployment_id == deployment_id)
            .map(|c| c.resources.clone())
        {
            return Ok(full
                .into_iter()
                .filter(|resource| targets.contains(&resource.identity))
                .collect());
        }
        // Otherwise delegate — and deliberately do NOT store the answer. A
        // scoped result describes only the names the caller asked about, so
        // caching it would make the next `inventory()` serve a silently
        // truncated scan: the M4 -> M3 -> M10 startup passes share one cache,
        // and a truncated hit there would empty `classify`'s
        // `unknown_resources` for every later pass that reuses it.
        self.inner.inventory_targets(deployment_id, targets).await
    }

    fn startup_inventory_scope(&self, intents: &[ReestablishTarget]) -> Option<Vec<String>> {
        self.inner.startup_inventory_scope(intents)
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        let outcome = self.inner.destroy(target).await?;
        if outcome == DestroyOutcome::Destroyed {
            self.clear();
        }
        Ok(outcome)
    }

    async fn destroy_all(
        &self,
        resources: &[DiscoveredResource],
    ) -> Result<Vec<(String, DestroyOutcome)>> {
        // Delegate (do NOT use the default destroy-loop): providers such as ZFS
        // override `destroy_all` with closure validation and exact command
        // sequences that must be preserved.
        let outcomes = self.inner.destroy_all(resources).await?;
        if outcomes.iter().any(|(_, outcome)| *outcome == DestroyOutcome::Destroyed) {
            self.clear();
        }
        Ok(outcomes)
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
        let outcome = self.inner.recover().await?;
        if matches!(outcome, RecoverOutcome::Recovered(_)) {
            self.clear();
        }
        Ok(outcome)
    }

    async fn durable_data_present(&self, target: &ReestablishTarget) -> Result<bool> {
        self.inner.durable_data_present(target).await
    }

    async fn reestablish(&self, target: &ReestablishTarget) -> Result<ReestablishOutcome> {
        let outcome = self.inner.reestablish(target).await?;
        if matches!(outcome, ReestablishOutcome::Reestablished(_)) {
            self.clear();
        }
        Ok(outcome)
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
            .await?;
        // Renewal rewrites the lease properties inventory reads; rescan next.
        self.clear();
        Ok(())
    }

    fn invalidate_inventory_cache(&self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Fake provider with scripted mutation outcomes + an inventory call counter.
    struct FakeProvider {
        inventories: AtomicUsize,
        /// Targeted queries, counted apart from full scans so a test can tell
        /// which kind of question reached the substrate.
        scoped_queries: AtomicUsize,
        rows: Mutex<Vec<DiscoveredResource>>,
        destroy_outcome: Mutex<DestroyOutcome>,
        reestablish_outcome: Mutex<ReestablishOutcome>,
        recover_outcome: Mutex<RecoverOutcome>,
    }

    impl FakeProvider {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inventories: AtomicUsize::new(0),
                scoped_queries: AtomicUsize::new(0),
                rows: Mutex::new(Vec::new()),
                destroy_outcome: Mutex::new(DestroyOutcome::AlreadyGone),
                reestablish_outcome: Mutex::new(ReestablishOutcome::NoHandleNeeded),
                recover_outcome: Mutex::new(RecoverOutcome::NotSupported),
            })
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
    }

    #[async_trait::async_trait]
    impl ResourceProvider for FakeProvider {
        fn kind(&self) -> ResourceProviderKind {
            ResourceProviderKind::Zfs
        }

        fn plan(&self, branch_id: &str) -> ResourcePlan {
            ResourcePlan {
                branch_id: branch_id.to_string(),
                kind: self.kind(),
                resource_kind: "clone".to_string(),
                planned_name: format!("tank/ah_branch_{branch_id}"),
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
            self.inventories.fetch_add(1, Ordering::SeqCst);
            Ok(self.rows.lock().expect("rows").clone())
        }

        async fn inventory_targets(
            &self,
            _deployment_id: &str,
            targets: &[String],
        ) -> Result<Vec<DiscoveredResource>> {
            self.scoped_queries.fetch_add(1, Ordering::SeqCst);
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
            Ok(*self.destroy_outcome.lock().expect("destroy"))
        }

        async fn recover(&self) -> Result<RecoverOutcome> {
            Ok(self.recover_outcome.lock().expect("recover").clone())
        }

        async fn reestablish(&self, _target: &ReestablishTarget) -> Result<ReestablishOutcome> {
            Ok(self.reestablish_outcome.lock().expect("reestablish").clone())
        }

        async fn renew_lease(
            &self,
            _resources: &[DiscoveredResource],
            _branch_id: &str,
            _token: &str,
            _deployment_id: &str,
            _new_expiry: SystemTime,
        ) -> Result<()> {
            Ok(())
        }
    }

    // The decorator owns a `Box<dyn ResourceProvider>`, while each test keeps
    // its own handle on the fake to script outcomes and count scans. The
    // `SharedFake(Arc<FakeProvider>)` handle delegates to the shared fake, so
    // the box and the test both reach it.
    #[derive(Clone)]
    struct SharedFake(Arc<FakeProvider>);

    #[async_trait::async_trait]
    impl ResourceProvider for SharedFake {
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
        async fn recover(&self) -> Result<RecoverOutcome> {
            self.0.recover().await
        }
        async fn reestablish(&self, target: &ReestablishTarget) -> Result<ReestablishOutcome> {
            self.0.reestablish(target).await
        }
        async fn renew_lease(
            &self,
            resources: &[DiscoveredResource],
            branch_id: &str,
            token: &str,
            deployment_id: &str,
            new_expiry: SystemTime,
        ) -> Result<()> {
            self.0.renew_lease(resources, branch_id, token, deployment_id, new_expiry).await
        }
    }

    fn target() -> DiscoveredResource {
        FakeProvider::row("tank/ah_branch_b1")
    }

    fn reestablish_target() -> ReestablishTarget {
        ReestablishTarget {
            branch_id: "b1".to_string(),
            deployment_id: "d1".to_string(),
            identity: None,
            planned_name: "tank/ah_branch_b1".to_string(),
            resource_kind: "clone".to_string(),
        }
    }

    #[tokio::test]
    async fn repeated_inventory_shares_one_substrate_scan() {
        let fake = FakeProvider::new();
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));
        for _ in 0..3 {
            assert!(cached.inventory("d1").await.expect("inventory").is_empty());
        }
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cache_is_keyed_by_deployment() {
        let fake = FakeProvider::new();
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));
        cached.inventory("d1").await.expect("d1");
        cached.inventory("d1").await.expect("d1 again");
        cached.inventory("d2").await.expect("d2");
        cached.inventory("d2").await.expect("d2 again");
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn noop_outcomes_keep_the_cache() {
        let fake = FakeProvider::new();
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));
        cached.inventory("d1").await.expect("prime");
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 1);
        // All default scripted outcomes are no-ops.
        cached.destroy(&target()).await.expect("destroy");
        cached.reestablish(&reestablish_target()).await.expect("reestablish");
        cached.recover().await.expect("recover");
        cached.inventory("d1").await.expect("cached");
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn substrate_changing_outcomes_force_a_rescan() {
        let fake = FakeProvider::new();
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));
        cached.inventory("d1").await.expect("prime");

        *fake.destroy_outcome.lock().expect("w") = DestroyOutcome::Destroyed;
        cached.destroy(&target()).await.expect("destroy");
        cached.inventory("d1").await.expect("rescan 1");

        *fake.reestablish_outcome.lock().expect("w") =
            ReestablishOutcome::Reestablished("m".to_string());
        cached.reestablish(&reestablish_target()).await.expect("reestablish");
        cached.inventory("d1").await.expect("rescan 2");

        *fake.recover_outcome.lock().expect("w") = RecoverOutcome::Recovered("r".to_string());
        cached.recover().await.expect("recover");
        cached.inventory("d1").await.expect("rescan 3");

        assert_eq!(fake.inventories.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn create_and_renew_invalidate_next_inventory() {
        let fake = FakeProvider::new();
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));
        cached.inventory("d1").await.expect("prime");
        let plan = cached.plan("b1");
        cached
            .create(
                &plan,
                &OwnerTags {
                    branch_id: "b1".to_string(),
                    deployment_id: "d1".to_string(),
                },
            )
            .await
            .expect("create");
        cached.inventory("d1").await.expect("after create");
        cached
            .renew_lease(&[], "b1", "tok", "d1", SystemTime::now())
            .await
            .expect("renew");
        cached.inventory("d1").await.expect("after renew");
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn destroy_all_delegates_and_invalidates_on_destroyed() {
        let fake = FakeProvider::new();
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));
        cached.inventory("d1").await.expect("prime");
        // No-op destroy_all (inner destroy returns AlreadyGone via the default
        // loop): cache survives.
        let outcomes = cached.destroy_all(&[target()]).await.expect("destroy_all");
        assert_eq!(
            outcomes,
            vec![(target().identity, DestroyOutcome::AlreadyGone)]
        );
        cached.inventory("d1").await.expect("cached");
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 1);
        // A Destroyed member forces a rescan.
        *fake.destroy_outcome.lock().expect("w") = DestroyOutcome::Destroyed;
        cached.destroy_all(&[target()]).await.expect("destroy_all");
        cached.inventory("d1").await.expect("rescan");
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_scoped_answer_is_never_cached_as_a_full_inventory() {
        // The M4 -> M3 -> M10 startup passes share ONE cache. If a scoped
        // answer were stored in it, every later pass would be served a
        // silently truncated scan and `classify`'s `unknown_resources` would
        // come back empty for all of them.
        let fake = FakeProvider::new();
        *fake.rows.lock().expect("rows") = vec![
            FakeProvider::row("tank/known"),
            FakeProvider::row("tank/stranger"),
        ];
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));

        let scoped = cached
            .inventory_targets("d1", &["tank/known".to_string()])
            .await
            .expect("scoped");
        assert_eq!(scoped.len(), 1);

        let full = cached.inventory("d1").await.expect("full");
        assert_eq!(
            full.iter().map(|r| r.identity.as_str()).collect::<Vec<_>>(),
            vec!["tank/known", "tank/stranger"],
            "a later full inventory must still see resources no scoped call named"
        );
        assert_eq!(
            fake.scoped_queries.load(Ordering::SeqCst),
            1,
            "the scoped call must reach the substrate as a targeted query"
        );
        assert_eq!(
            fake.inventories.load(Ordering::SeqCst),
            1,
            "the scoped call must not have primed the cache with its own answer, so the \
             later full inventory had to scan"
        );
    }

    #[tokio::test]
    async fn a_cached_full_scan_answers_a_scoped_question_without_rescanning() {
        let fake = FakeProvider::new();
        *fake.rows.lock().expect("rows") = vec![
            FakeProvider::row("tank/known"),
            FakeProvider::row("tank/stranger"),
        ];
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));

        cached.inventory("d1").await.expect("prime");
        let scoped = cached
            .inventory_targets("d1", &["tank/known".to_string()])
            .await
            .expect("scoped from cache");

        assert_eq!(
            scoped.iter().map(|r| r.identity.as_str()).collect::<Vec<_>>(),
            vec!["tank/known"]
        );
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 1);
        assert_eq!(
            fake.scoped_queries.load(Ordering::SeqCst),
            0,
            "a cached full scan answers the targeted question without touching the substrate"
        );
    }

    #[tokio::test]
    async fn explicit_invalidate_drops_the_cache() {
        let fake = FakeProvider::new();
        let cached = CachingResourceProvider::new(Box::new(SharedFake(fake.clone())));
        cached.inventory("d1").await.expect("prime");
        cached.inventory("d1").await.expect("cached");
        cached.invalidate_inventory_cache();
        cached.inventory("d1").await.expect("rescan");
        assert_eq!(fake.inventories.load(Ordering::SeqCst), 2);
    }
}
