// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch durability + reboot re-establishment — Task-Resource-Management M4
//! (§6, §7).
//!
//! A branch survives host reboots and process death until it is explicitly
//! removed: its **durable data** persists on disk (the FSKit backing image, the
//! ZFS dataset, the FUSE backing dir, the container volume), but its
//! **ephemeral handles** (mounts, attachments, running containers) are wiped by
//! a reboot. On daemon startup (in a background task; the local daemon does not
//! hold its PID file for it, see `specs/Task-Resource-Management.md` § 7) this
//! pass walks every `running` resource intent (the M1 ledger) and, per M2
//! provider:
//!
//! 1. **Re-establishes** the ephemeral handle (re-mount FSKit / re-attach
//!    device / re-mount FUSE / re-create container) for a branch whose durable
//!    data still exists, so a branch created with `ah branch` is usable after a
//!    reboot with **no manual re-provisioning**.
//! 2. **Reaps** an intent whose on-disk durable data is *gone* (the backing
//!    image/dataset/dir/volume no longer exists) rather than half-re-establishing
//!    it — composing with the reaper's **confirm-before-terminal** (M1's
//!    `mark_terminated(confirm_gone)`).
//!
//! # Pure decision core
//!
//! The whole re-establish-vs-reap choice is a single pure function,
//! [`decide_reestablish`], keyed on "durable data present?" + "handle already
//! up?". It is deterministically unit-tested with fakes (mirroring M0–M3); the
//! async engine ([`Reconciler::reestablish_once`]) merely probes the real
//! provider for those two booleans and executes the returned decision against
//! the real providers and ledger.

use std::time::{Duration, SystemTime};

use ah_local_db::AnyPool;
use ah_local_db::resource_intents::{ResourceIntentState, ResourceIntentStore};

use crate::reconciler::{ReconcileConfig, Reconciler, ledger_provider};
use crate::resource_provider::{
    DiscoveredResource, HandleState, ReestablishOutcome, ReestablishTarget, ResourceProvider,
    ResourceProviderKind, local_resource_providers_with_branch_control,
};

// ---------------------------------------------------------------------------
// Pure decision core
// ---------------------------------------------------------------------------

/// What the daemon-startup pass should do about one branch's resource, keyed on
/// "durable data present?" and "handle already up?".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReestablishDecision {
    /// The ephemeral handle is already up (idempotent no-op) — the branch is
    /// usable as-is.
    AlreadyEstablished,
    /// Durable data present but the handle is missing (the reboot case) —
    /// re-mount / re-attach.
    Reestablish,
    /// The durable on-disk data is gone — there is nothing to re-establish, so
    /// reap the intent (confirm-before-terminal) rather than leaving a
    /// half-established branch.
    ReapMissingData,
}

/// Decide whether a branch's resource should be re-established or reaped (§6).
/// Pure — the two inputs are probed from the provider by the engine.
///
/// - Durable data **absent** ⇒ [`ReestablishDecision::ReapMissingData`] (the
///   backing store is gone; a re-mount would fail or resurrect nothing).
/// - Durable data present + handle **up** ⇒
///   [`ReestablishDecision::AlreadyEstablished`] (idempotent).
/// - Durable data present + handle **down** ⇒
///   [`ReestablishDecision::Reestablish`] (the reboot case).
pub fn decide_reestablish(state: &HandleState) -> ReestablishDecision {
    if !state.durable_data_present {
        return ReestablishDecision::ReapMissingData;
    }
    if state.handle_established {
        ReestablishDecision::AlreadyEstablished
    } else {
        ReestablishDecision::Reestablish
    }
}

/// Whether `res` is the substrate realization of `target`: it matches by
/// recorded ephemeral identity, by planned durable name, or by the R3
/// owning-branch id recovered from the substrate. Pure.
pub fn reestablish_matches(target: &ReestablishTarget, res: &DiscoveredResource) -> bool {
    if let Some(id) = &target.identity {
        if id == &res.identity {
            return true;
        }
    }
    if target.planned_name == res.identity {
        return true;
    }
    if let Some(branch) = &res.owning_branch_id {
        if branch == &target.branch_id {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// One branch's ephemeral handle re-established this pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReestablishedBranch {
    /// The re-established intent's id.
    pub intent_id: String,
    /// The owning branch id.
    pub branch_id: String,
    /// The provider's re-establishment outcome.
    pub outcome: ReestablishOutcome,
}

/// Per-provider re-establishment outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderReestablishReport {
    /// Which provider this report is for.
    pub kind: ResourceProviderKind,
    /// Intents whose handle was already up (renewed, nothing to do).
    pub already_established: Vec<String>,
    /// Branches whose ephemeral handle was re-established this pass.
    pub reestablished: Vec<ReestablishedBranch>,
    /// Intents reaped because their durable data was gone (confirmed
    /// terminated).
    pub reaped_missing_data: Vec<String>,
    /// Intents whose reap was deferred because the durable data reappeared
    /// before the confirming re-probe (left `terminating`, never optimistically
    /// terminal).
    pub reap_deferred: Vec<String>,
}

impl ProviderReestablishReport {
    fn new(kind: ResourceProviderKind) -> Self {
        Self {
            kind,
            already_established: Vec::new(),
            reestablished: Vec::new(),
            reaped_missing_data: Vec::new(),
            reap_deferred: Vec::new(),
        }
    }
}

/// One re-establishment pass's full report, across all providers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReestablishReport {
    /// One entry per provider.
    pub providers: Vec<ProviderReestablishReport>,
}

// ---------------------------------------------------------------------------
// Engine (drives the pure core against real providers + the ledger)
// ---------------------------------------------------------------------------

impl Reconciler {
    /// Run one daemon-startup re-establishment pass over every provider (§6/§7).
    /// The caller invokes this **once at startup** (the local daemon runs it in a
    /// background task while it serves); the
    /// ongoing drift is then handled by the periodic [`reconcile_once`](Self::reconcile_once).
    pub async fn reestablish_once(
        &self,
        pool: &AnyPool,
        providers: &[Box<dyn ResourceProvider>],
        _now: SystemTime,
    ) -> anyhow::Result<ReestablishReport> {
        let mut report = ReestablishReport::default();
        for provider in providers {
            let pr = self.reestablish_provider(pool, provider.as_ref()).await?;
            report.providers.push(pr);
        }
        Ok(report)
    }

    async fn reestablish_provider(
        &self,
        pool: &AnyPool,
        provider: &dyn ResourceProvider,
    ) -> anyhow::Result<ProviderReestablishReport> {
        let kind = provider.kind();
        let mut report = ProviderReestablishReport::new(kind);
        let deployment_id = &self.config().deployment_id;

        let store = ResourceIntentStore::new(pool);
        let ledger = ledger_provider(kind);
        let raw = store.list_active(ledger).await?;

        // Inventory once: which ephemeral handles are currently up.
        let discovered = provider
            .inventory(deployment_id)
            .await
            .map_err(|e| anyhow::anyhow!("provider {} inventory failed: {e}", kind.as_tag()))?;

        for r in &raw {
            // Only established branches (a completed create with durable data)
            // are re-established here; `creating`/`terminating` intents are left
            // to the reconciler's own logic.
            if r.state != ResourceIntentState::Running {
                continue;
            }

            let target = ReestablishTarget {
                branch_id: r.branch_id.clone(),
                deployment_id: deployment_id.clone(),
                identity: r.resource_identity.clone(),
                planned_name: r.planned_name.clone(),
                resource_kind: r.resource_kind.clone(),
            };

            // Probe the two booleans the pure decision needs. An inventoried
            // handle implies its durable data is present, so we only fall back
            // to the (possibly slower) durable-data probe when the handle is
            // down.
            let handle_established = discovered.iter().any(|d| reestablish_matches(&target, d));
            let durable_data_present = handle_established
                || provider.durable_data_present(&target).await.map_err(|e| {
                    anyhow::anyhow!(
                        "provider {} durable_data_present({}) failed: {e}",
                        kind.as_tag(),
                        target.branch_id
                    )
                })?;
            let state = HandleState {
                durable_data_present,
                handle_established,
            };

            match decide_reestablish(&state) {
                ReestablishDecision::AlreadyEstablished => {
                    store.renew_last_seen(&r.id).await?;
                    report.already_established.push(r.id.clone());
                }
                ReestablishDecision::Reestablish => {
                    let outcome = provider.reestablish(&target).await.map_err(|e| {
                        anyhow::anyhow!(
                            "provider {} reestablish({}) failed: {e}",
                            kind.as_tag(),
                            target.branch_id
                        )
                    })?;
                    // Record the (possibly new) ephemeral identity so future
                    // passes match by id; else just renew last_seen. Either way
                    // the intent stays `running`.
                    let post = provider.inventory(deployment_id).await.map_err(|e| {
                        anyhow::anyhow!(
                            "provider {} post-reestablish inventory failed: {e}",
                            kind.as_tag()
                        )
                    })?;
                    match post.iter().find(|d| reestablish_matches(&target, d)) {
                        Some(d) if r.resource_identity.as_deref() != Some(d.identity.as_str()) => {
                            store.record_identity(&r.id, &d.identity).await?;
                        }
                        _ => {
                            store.renew_last_seen(&r.id).await?;
                        }
                    }
                    tracing::info!(
                        provider = kind.as_tag(),
                        branch = %target.branch_id,
                        "re-established ephemeral handle for a durable branch after restart"
                    );
                    report.reestablished.push(ReestablishedBranch {
                        intent_id: r.id.clone(),
                        branch_id: r.branch_id.clone(),
                        outcome,
                    });
                }
                ReestablishDecision::ReapMissingData => {
                    // The durable data is gone: reap rather than half-establish.
                    store.mark_terminating(&r.id).await?;
                    // Confirm-before-terminal: re-probe that the data really is
                    // gone (and no handle materialized) before the terminal
                    // write. If it reappeared, leave the intent `terminating`.
                    let inventory_reappeared = provider
                        .inventory(deployment_id)
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!(
                                "provider {} confirm inventory failed: {e}",
                                kind.as_tag()
                            )
                        })?
                        .iter()
                        .any(|d| reestablish_matches(&target, d));
                    let durable_data_reappeared =
                        provider.durable_data_present(&target).await.map_err(|e| {
                            anyhow::anyhow!(
                                "provider {} confirmation probe for {} failed: {e}",
                                kind.as_tag(),
                                target.branch_id
                            )
                        })?;
                    let reappeared = inventory_reappeared || durable_data_reappeared;
                    if reappeared {
                        tracing::warn!(
                            provider = kind.as_tag(),
                            branch = %target.branch_id,
                            "durable data reappeared during reap; leaving intent terminating"
                        );
                        report.reap_deferred.push(r.id.clone());
                    } else {
                        store.mark_terminated(&r.id, true).await?;
                        tracing::warn!(
                            provider = kind.as_tag(),
                            branch = %target.branch_id,
                            "reaped intent whose durable on-disk data no longer exists"
                        );
                        report.reaped_missing_data.push(r.id.clone());
                    }
                }
            }
        }

        Ok(report)
    }
}

// ---------------------------------------------------------------------------
// Startup + periodic driver (the daemon-lifecycle wiring)
// ---------------------------------------------------------------------------

/// The daemon's switch for this reconciler (`0`/`false`/`no`/`off` turns it
/// off; read by `ah-cli`'s daemon runtime). Under the test harness it is also
/// the explicit opt-in for the host-wide ZFS inventory ([`full_inventory_includes`]).
pub const FS_RECONCILE_ENABLED_ENV: &str = "AH_FS_RECONCILE_ENABLED";

/// Whether the background and periodic **full-inventory** passes include the
/// provider of `kind`.
///
/// Every provider, except ZFS when `host_wide_zfs` is false. The ZFS full
/// inventory is one `zfs list -t filesystem,snapshot` over the whole host plus
/// two `zfs get` per Agent Harbor object, every interval. A test daemon that
/// outlived its test ran it for as long as it lived; that was one of the two
/// host-wide ZFS pollers behind the 2026-11-05 meltdown, so under the test
/// harness it runs only when the test sets [`FS_RECONCILE_ENABLED_ENV`]`=1`
/// (`ah_domain_types::test_harness::host_wide_zfs_pass_allowed`).
pub fn full_inventory_includes(kind: ResourceProviderKind, host_wide_zfs: bool) -> bool {
    host_wide_zfs || kind != ResourceProviderKind::Zfs
}

/// Wire the local resource reconciler into a long-running privileged daemon:
/// run the **startup re-establishment pass** (M4) and the **startup reconcile
/// pass** (M3), then spawn the **periodic reconcile** loop on `interval`.
///
/// The returned future completes when the startup passes do. The daemon
/// (`ah-cli`) runs it in a background task and does not hold its PID file for
/// it: the passes do substrate work per ledger row, which on a busy host took
/// longer than ten minutes (issue
/// `2026-10-29-hot-upgrade-successor-stuck-starting`).
///
/// This is the concrete driver the M3 pass primitive was factored to accept:
/// the daemon entry point (which links this crate, e.g. via `ah-cli`) opens the
/// pool, chooses a [`ReconcileConfig`], and calls this once. All passes are
/// best-effort — a substrate/inventory error is logged and never blocks daemon
/// startup. Returns the periodic task's [`JoinHandle`](tokio::task::JoinHandle).
pub async fn spawn_local_reconciler(
    pool: AnyPool,
    config: ReconcileConfig,
    interval: Duration,
    notif_store_url: Option<String>,
    branch_control: Option<std::sync::Arc<dyn crate::resource_provider::BranchControl>>,
) -> tokio::task::JoinHandle<()> {
    spawn_local_reconciler_send(pool, config, interval, notif_store_url, branch_control)
        .await
        .0
}

// Keep the established public `async fn -> JoinHandle` API while erasing the
// higher-ranked SQLx/provider lifetimes from the daemon's startup future. The
// private wrapper deliberately is not itself awaitable, so the boxed future
// does not expose a nested-awaitable contract.
struct SpawnedLocalReconciler(tokio::task::JoinHandle<()>);

fn spawn_local_reconciler_send(
    pool: AnyPool,
    config: ReconcileConfig,
    interval: Duration,
    notif_store_url: Option<String>,
    branch_control: Option<std::sync::Arc<dyn crate::resource_provider::BranchControl>>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = SpawnedLocalReconciler> + Send + 'static>> {
    Box::pin(async move {
        let reconciler = Reconciler::new(config);

        // The startup passes run against a LEDGER-SCOPED view of each
        // substrate: they only ever ask "is *this* branch's resource up?", and
        // the ledger names every resource they can ask about. Enumerating the
        // whole substrate to answer that is pure cost on the startup passes — for ZFS, a whole-pool
        // `zfs list` the kernel serves behind a pool-wide lock, so concurrent
        // daemons serialize instead of overlapping. See
        // [`crate::resource_provider::scoped`] for why that is safe and what
        // the background pass below recovers.
        let StartupProviderStack {
            providers: startup_providers,
            scoped_kinds,
        } = scoped_startup_providers(
            &pool,
            &reconciler.config().deployment_id,
            branch_control.clone(),
        )
        .await;

        // Exactly the providers whose startup pass was scoped need the
        // catch-up full pass below. A provider that enumerated everything at
        // startup must NOT be scanned again straight away: `decide_quarantine`
        // requires an unknown resource to persist across `min_scans` DISTINCT
        // scans, and two scans seconds apart are far weaker evidence of a real
        // orphan than two an interval apart. So the catch-up pass covers the
        // scoped providers only, and is skipped entirely when none was scoped.
        // Under the test harness the host-wide ZFS enumeration is off unless
        // the test asked for it ([`full_inventory_includes`]). The startup
        // passes above stay: they are ledger-scoped, so a test's own ZFS
        // intents are still re-established and reconciled there.
        let host_wide_zfs =
            ah_domain_types::test_harness::host_wide_zfs_pass_allowed(FS_RECONCILE_ENABLED_ENV);
        if !host_wide_zfs {
            tracing::info!(
                "M3: host-wide ZFS inventory off under the test harness (set \
                 {FS_RECONCILE_ENABLED_ENV}=1 to run it)"
            );
        }
        let background_providers: Vec<Box<dyn ResourceProvider>> =
            local_resource_providers_with_branch_control(branch_control.clone())
                .into_iter()
                .filter(|p| full_inventory_includes(p.kind(), host_wide_zfs))
                .filter(|p| scoped_kinds.contains(&p.kind()))
                .map(|p| {
                    Box::new(crate::resource_provider::CachingResourceProvider::new(p))
                        as Box<dyn ResourceProvider>
                })
                .collect();

        // The background + periodic passes keep the FULL inventory: discovery
        // of resources no intent claims is exactly what they are for.
        //
        // Share ONE inventory scan per provider across the passes: the caching
        // decorator serves `inventory` from its cache and invalidates itself on
        // exactly the mutation outcomes that change the substrate
        // (Destroyed/Reestablished/Recovered/Ok-create/Ok-renew), so a pass
        // that changes nothing costs the next pass no re-scan, while a pass
        // that reaps, re-mounts, recovers, creates, or renews forces the next
        // pass to re-read. The periodic loop below invalidates up front every
        // tick so external drift between ticks is never hidden. This stack and
        // its cache are distinct objects from the scoped startup stack above,
        // so a scoped result can never be served here as a full inventory.
        let providers: Vec<Box<dyn crate::resource_provider::ResourceProvider>> =
            local_resource_providers_with_branch_control(branch_control)
                .into_iter()
                .filter(|p| full_inventory_includes(p.kind(), host_wide_zfs))
                .map(|p| {
                    Box::new(crate::resource_provider::CachingResourceProvider::new(p))
                        as Box<dyn crate::resource_provider::ResourceProvider>
                })
                .collect();
        let now = SystemTime::now();

        // M10: the level-triggered cleanup notification loop. Build a REAL
        // notification router (on-disk store + WebUiInbox sink) scoped to the
        // local single-user daemon; each reconcile pass collects the current
        // cleanup candidates and publishes/updates/retracts the inbox item, and
        // consumes any pending "Clean up selected" response by executing the
        // selected subset (children before parents) and republishing the
        // remainder — WITHOUT terminally completing the level-triggered item.
        //
        // Best-effort, mirroring the reconciler's own discipline: if the
        // notification store cannot be opened, log and continue reaping — the
        // cleanup surface is a courtesy, never a gate on reconciliation.
        let cleanup_scope = reconciler.config().deployment_id.clone();
        let cleanup_cfg = crate::cleanup::CleanupConfig {
            reconcile: reconciler.config().clone(),
            abandonment_threshold: crate::cleanup::CleanupConfig::new("").abandonment_threshold,
        };
        let cleanup_router = match notif_store_url.as_deref() {
            Some(url) => match crate::cleanup::open_local_notification_router(url).await {
                Ok(router) => Some(router),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "M10: could not open the notification store; cleanup-candidate inbox \
                         publishing disabled (reconciliation continues)"
                    );
                    None
                }
            },
            None => None,
        };

        // M4: startup re-establishment — re-mount/re-attach durable branches, reap
        // intents whose on-disk data is gone.
        match reconciler.reestablish_once(&pool, &startup_providers, now).await {
            Ok(report) => {
                let (reestablished, reaped): (usize, usize) =
                    report.providers.iter().fold((0, 0), |(re, rp), p| {
                        (re + p.reestablished.len(), rp + p.reaped_missing_data.len())
                    });
                tracing::info!(
                    providers = startup_providers.len(),
                    reestablished,
                    reaped_missing_data = reaped,
                    "M4: startup re-establishment pass complete"
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, "M4: startup re-establishment pass failed; continuing");
            }
        }

        // M3: startup reconcile — adopt/renew, reap past salvage, quarantine
        // unknowns, degraded→recover.
        match reconciler.reconcile_once(&pool, &startup_providers, SystemTime::now()).await {
            Ok(_) => {
                tracing::info!("M3: startup reconcile pass complete");
            }
            Err(e) => {
                tracing::warn!(error = %e, "M3: startup reconcile pass failed; continuing");
            }
        }

        // M10: startup cleanup-candidate publish, so a
        // fresh daemon surfaces the standing condition immediately rather than
        // waiting a full interval.
        if let Some(router) = cleanup_router.as_ref() {
            match crate::cleanup::run_cleanup_reconcile_pass(
                router,
                crate::cleanup::local_cleanup_recipient(),
                &cleanup_scope,
                &pool,
                &startup_providers,
                &cleanup_cfg,
                SystemTime::now(),
            )
            .await
            {
                Ok(action) => {
                    tracing::info!(?action, "M10: startup cleanup-candidate publish complete");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "M10: startup cleanup-candidate publish failed; continuing");
                }
            }
        }

        // The scoped stack has served its purpose; its cache must not outlive
        // the startup passes.
        drop(startup_providers);

        // M3: full discovery in the background, then periodically on a timer.
        SpawnedLocalReconciler(tokio::spawn(async move {
            // Whichever providers answered the startup passes from a scoped
            // view have not yet been asked about AH-owned resources that no
            // intent claims. Do that NOW, off the readiness path, rather than
            // leaving the first full sighting a whole `interval` (5 minutes by
            // default) away: an orphan is never destroyed on first sight —
            // `decide_quarantine` requires it to persist across `min_scans`
            // inventories and meet a minimum age — so what matters for the
            // guard is that the counter starts promptly, not that it starts
            // before the daemon serves work.
            if !background_providers.is_empty() {
                run_full_discovery_pass(
                    &reconciler,
                    &pool,
                    &background_providers,
                    cleanup_router.as_ref(),
                    &cleanup_scope,
                    &cleanup_cfg,
                    "background",
                )
                .await;
                tracing::info!(
                    providers = background_providers.len(),
                    "M3/M10: background full-inventory pass complete (orphan discovery, after \
                     readiness)"
                );
            }
            drop(background_providers);

            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // The first `interval` tick fires immediately; consume it so the first
            // *periodic* pass runs one interval AFTER the background pass above.
            tick.tick().await;
            loop {
                tick.tick().await;
                // Every periodic tick starts from a fresh substrate scan: drop
                // any cached inventory so externally caused drift since the
                // previous tick (an operator destroying a dataset, a mount
                // appearing/disappearing) is visible to this pass. No-op for
                // providers without a cache.
                for provider in &providers {
                    provider.invalidate_inventory_cache();
                }
                run_full_discovery_pass(
                    &reconciler,
                    &pool,
                    &providers,
                    cleanup_router.as_ref(),
                    &cleanup_scope,
                    &cleanup_cfg,
                    "periodic",
                )
                .await;
            }
        }))
    })
}

/// Build the provider stack the daemon's **awaited** startup passes run
/// against: each provider restricted to the substrate names the ledger's
/// active intents for it already authorize, when the provider can answer such
/// a query more cheaply than a full enumeration.
///
/// Best-effort, like every other step on this path: a provider that cannot
/// derive a complete target set, or a ledger read that fails, simply keeps the
/// full enumeration rather than risking an inventory that hides a resource.
///
/// The caching decorator goes **outside** the scoped view, and this stack is
/// built fresh and dropped when the startup passes finish, so the scoped
/// answers it caches can never be served to the background or periodic passes
/// as if they were a full inventory.
async fn scoped_startup_providers(
    pool: &AnyPool,
    deployment_id: &str,
    branch_control: Option<std::sync::Arc<dyn crate::resource_provider::BranchControl>>,
) -> StartupProviderStack {
    let store = ResourceIntentStore::new(pool);
    let mut stack: Vec<Box<dyn ResourceProvider>> = Vec::new();
    let mut scoped_kinds: Vec<ResourceProviderKind> = Vec::new();
    for provider in local_resource_providers_with_branch_control(branch_control) {
        let kind = provider.kind();
        let scope = match store.list_active(ledger_provider(kind)).await {
            Ok(rows) => {
                let intents: Vec<ReestablishTarget> = rows
                    .iter()
                    .map(|r| ReestablishTarget {
                        branch_id: r.branch_id.clone(),
                        deployment_id: deployment_id.to_string(),
                        identity: r.resource_identity.clone(),
                        planned_name: r.planned_name.clone(),
                        resource_kind: r.resource_kind.clone(),
                    })
                    .collect();
                provider.startup_inventory_scope(&intents)
            }
            Err(error) => {
                tracing::warn!(
                    provider = kind.as_tag(),
                    error = %error,
                    "could not read the ledger's active intents; startup inventory stays unscoped"
                );
                None
            }
        };
        if scope.is_some() {
            scoped_kinds.push(kind);
        }
        stack.push(scoped_startup_provider(provider, scope));
    }
    StartupProviderStack {
        providers: stack,
        scoped_kinds,
    }
}

/// The provider stack the awaited startup passes run against, plus which
/// provider kinds were actually scoped (and therefore still owe a full
/// enumeration once the daemon is ready).
struct StartupProviderStack {
    providers: Vec<Box<dyn ResourceProvider>>,
    scoped_kinds: Vec<ResourceProviderKind>,
}

/// Compose one provider's startup stack from its derived `scope`.
///
/// The caching decorator goes **outside** the scoped view so the cache belongs
/// to the throwaway startup stack and holds scoped answers that the
/// background/periodic stack — a separate object with its own cache — can
/// never reach. A `None` scope leaves the provider enumerating as before.
fn scoped_startup_provider(
    provider: Box<dyn ResourceProvider>,
    scope: Option<Vec<String>>,
) -> Box<dyn ResourceProvider> {
    let kind = provider.kind();
    let provider: Box<dyn ResourceProvider> = match scope {
        Some(targets) => {
            tracing::debug!(
                provider = kind.as_tag(),
                targets = targets.len(),
                "startup inventory scoped to the ledger's active targets"
            );
            Box::new(crate::resource_provider::ScopedInventoryProvider::new(
                provider, targets,
            ))
        }
        None => provider,
    };
    Box::new(crate::resource_provider::CachingResourceProvider::new(
        provider,
    ))
}

/// One **full** reconcile + cleanup-candidate pass over `providers`: the pass
/// that both adopts/reaps known intents and discovers AH-owned resources no
/// intent claims. Best-effort throughout, mirroring the startup passes.
async fn run_full_discovery_pass(
    reconciler: &Reconciler,
    pool: &AnyPool,
    providers: &[Box<dyn ResourceProvider>],
    cleanup_router: Option<&ah_notification_routing::BasicNotificationRouter>,
    cleanup_scope: &str,
    cleanup_cfg: &crate::cleanup::CleanupConfig,
    phase: &'static str,
) {
    if let Err(e) = reconciler.reconcile_once(pool, providers, SystemTime::now()).await {
        tracing::warn!(phase, error = %e, "M3: full reconcile pass failed; continuing");
    }
    // M10: each pass, publish/update/retract the cleanup inbox item and
    // consume any pending "Clean up selected" response.
    if let Some(router) = cleanup_router {
        if let Err(e) = crate::cleanup::run_cleanup_reconcile_pass(
            router,
            crate::cleanup::local_cleanup_recipient(),
            cleanup_scope,
            pool,
            providers,
            cleanup_cfg,
            SystemTime::now(),
        )
        .await
        {
            tracing::warn!(phase, error = %e, "M10: cleanup pass failed; continuing");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_provider::{
        DestroyOutcome, OwnerTags, ProviderHealth, RecoverOutcome, ResourceHandle, ResourcePlan,
    };
    use ah_fs_snapshots_traits::Result as ProviderResult;
    use ah_local_db::Database;
    use ah_local_db::resource_intents::{
        ResourceIntentPlan, ResourceIntentStore, ResourceProvider as LedgerProvider,
    };
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    // ------------------------------------------------------------------
    // Pure-decision unit tests
    // ------------------------------------------------------------------

    /// A test daemon's full-inventory passes leave the host's ZFS alone unless
    /// the test opted in; every other provider, and the user's daemon's ZFS
    /// provider, stay.
    #[test]
    fn full_inventory_drops_only_zfs_when_host_wide_zfs_is_off() {
        for kind in [
            ResourceProviderKind::AgentHarborFsFskit,
            ResourceProviderKind::Btrfs,
            ResourceProviderKind::AgentHarborFsFuse,
            ResourceProviderKind::AgentHarborFsBranch,
        ] {
            assert!(full_inventory_includes(kind, false), "{kind:?}");
            assert!(full_inventory_includes(kind, true), "{kind:?}");
        }
        assert!(!full_inventory_includes(ResourceProviderKind::Zfs, false));
        assert!(full_inventory_includes(ResourceProviderKind::Zfs, true));
    }

    #[test]
    fn decide_reestablish_covers_the_three_branches() {
        // Durable data gone -> reap (regardless of handle state).
        assert_eq!(
            decide_reestablish(&HandleState {
                durable_data_present: false,
                handle_established: false,
            }),
            ReestablishDecision::ReapMissingData
        );
        assert_eq!(
            decide_reestablish(&HandleState {
                durable_data_present: false,
                handle_established: true,
            }),
            ReestablishDecision::ReapMissingData
        );
        // Data present + handle down (the reboot case) -> re-establish.
        assert_eq!(
            decide_reestablish(&HandleState {
                durable_data_present: true,
                handle_established: false,
            }),
            ReestablishDecision::Reestablish
        );
        // Data present + handle up -> already established (idempotent).
        assert_eq!(
            decide_reestablish(&HandleState {
                durable_data_present: true,
                handle_established: true,
            }),
            ReestablishDecision::AlreadyEstablished
        );
    }

    // ------------------------------------------------------------------
    // Fake provider modelling durable data vs. ephemeral handles across a
    // simulated reboot.
    // ------------------------------------------------------------------

    /// Shared, cloneable state for a [`FakeReestablishProvider`]: durable data
    /// (survives reboot) and established handles (wiped by reboot) are separate
    /// sets keyed by branch id, so a test can model a reboot by clearing the
    /// handles while keeping the data.
    #[derive(Clone)]
    struct FakeState {
        /// Branch ids whose durable on-disk data exists.
        durable_data: Arc<Mutex<HashSet<String>>>,
        /// Branch ids whose ephemeral handle is currently up.
        established: Arc<Mutex<HashSet<String>>>,
        /// Branch ids that had `reestablish()` called on them this run.
        reestablish_calls: Arc<Mutex<Vec<String>>>,
        /// Substrate identities that had `destroy()` called on them.
        destroy_calls: Arc<Mutex<Vec<String>>>,
        /// Number of durable-data probes issued by the startup pass.
        durable_probe_calls: Arc<AtomicUsize>,
        /// Optional zero-based call index from which probes fail.
        durable_probe_failure_after: Arc<Mutex<Option<usize>>>,
    }

    impl FakeState {
        fn new(durable: &[&str], established: &[&str]) -> Self {
            Self {
                durable_data: Arc::new(Mutex::new(durable.iter().map(|s| s.to_string()).collect())),
                established: Arc::new(Mutex::new(
                    established.iter().map(|s| s.to_string()).collect(),
                )),
                reestablish_calls: Arc::new(Mutex::new(Vec::new())),
                destroy_calls: Arc::new(Mutex::new(Vec::new())),
                durable_probe_calls: Arc::new(AtomicUsize::new(0)),
                durable_probe_failure_after: Arc::new(Mutex::new(None)),
            }
        }
        /// Model a reboot: every ephemeral handle is wiped; durable data stays.
        fn reboot(&self) {
            self.established.lock().unwrap().clear();
        }
        fn reestablished(&self) -> Vec<String> {
            self.reestablish_calls.lock().unwrap().clone()
        }
        fn is_established(&self, branch: &str) -> bool {
            self.established.lock().unwrap().contains(branch)
        }
        fn fail_durable_probe_after(&self, successful_calls: usize) {
            *self.durable_probe_failure_after.lock().unwrap() = Some(successful_calls);
        }
    }

    /// A fake provider whose `inventory` lists exactly the branches with an
    /// established handle (identity `disk-<branch>`, R3 owning-branch id
    /// `<branch>`), whose `durable_data_present` consults the durable set, and
    /// whose `reestablish` brings a durable branch's handle back up.
    struct FakeReestablishProvider {
        state: FakeState,
    }

    impl FakeReestablishProvider {
        fn new(state: FakeState) -> Self {
            Self { state }
        }
        fn disc(branch: &str) -> DiscoveredResource {
            DiscoveredResource {
                kind: ResourceProviderKind::AgentHarborFsFskit,
                resource_kind: "attachment".to_string(),
                identity: format!("disk-{branch}"),
                owning_branch_id: Some(branch.to_string()),
                deployment_id: None,
                lease_id: None,
                lease_expires_at: None,
                creation_time: None,
                teardown_rank: 1,
            }
        }
    }

    #[async_trait::async_trait]
    impl ResourceProvider for FakeReestablishProvider {
        fn kind(&self) -> ResourceProviderKind {
            ResourceProviderKind::AgentHarborFsFskit
        }
        fn plan(&self, branch_id: &str) -> ResourcePlan {
            ResourcePlan {
                branch_id: branch_id.to_string(),
                kind: ResourceProviderKind::AgentHarborFsFskit,
                resource_kind: "attachment".to_string(),
                planned_name: format!("/data/agentharborfs-fskit-{branch_id}/backing.img"),
                idempotency_token: format!("fskit:{branch_id}"),
            }
        }
        async fn create(
            &self,
            plan: &ResourcePlan,
            owner: &OwnerTags,
        ) -> ProviderResult<ResourceHandle> {
            Ok(ResourceHandle {
                kind: ResourceProviderKind::AgentHarborFsFskit,
                resource_kind: "attachment".to_string(),
                identity: format!("disk-{}", plan.branch_id),
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            })
        }
        async fn inventory(&self, _deployment_id: &str) -> ProviderResult<Vec<DiscoveredResource>> {
            Ok(self.state.established.lock().unwrap().iter().map(|b| Self::disc(b)).collect())
        }
        async fn destroy(&self, target: &DiscoveredResource) -> ProviderResult<DestroyOutcome> {
            self.state.destroy_calls.lock().unwrap().push(target.identity.clone());
            if let Some(b) = &target.owning_branch_id {
                self.state.established.lock().unwrap().remove(b);
                self.state.durable_data.lock().unwrap().remove(b);
            }
            Ok(DestroyOutcome::Destroyed)
        }
        async fn health(&self) -> ProviderHealth {
            ProviderHealth::Ok
        }
        async fn recover(&self) -> ProviderResult<RecoverOutcome> {
            Ok(RecoverOutcome::NotSupported)
        }
        async fn durable_data_present(&self, target: &ReestablishTarget) -> ProviderResult<bool> {
            let call = self.state.durable_probe_calls.fetch_add(1, Ordering::SeqCst);
            if self
                .state
                .durable_probe_failure_after
                .lock()
                .unwrap()
                .is_some_and(|failure_after| call >= failure_after)
            {
                return Err(ah_fs_snapshots_traits::Error::provider(
                    "simulated durable-data probe failure",
                ));
            }
            Ok(self.state.durable_data.lock().unwrap().contains(&target.branch_id))
        }
        async fn reestablish(
            &self,
            target: &ReestablishTarget,
        ) -> ProviderResult<ReestablishOutcome> {
            self.state.reestablish_calls.lock().unwrap().push(target.branch_id.clone());
            // Durable data present -> bring the ephemeral handle back up.
            if self.state.durable_data.lock().unwrap().contains(&target.branch_id) {
                self.state.established.lock().unwrap().insert(target.branch_id.clone());
                Ok(ReestablishOutcome::Reestablished(format!(
                    "disk-{}",
                    target.branch_id
                )))
            } else {
                Ok(ReestablishOutcome::NoHandleNeeded)
            }
        }
    }

    /// Seed a branch + a `running` intent whose recorded identity is
    /// `disk-<branch>` (the shape [`FakeReestablishProvider`] inventories).
    async fn seed_running_intent(store: &ResourceIntentStore, branch: &str) -> String {
        store.ensure_branch(branch).await.expect("ensure branch");
        let plan = ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: LedgerProvider::AgentHarborFsFskit,
            resource_kind: "attachment".to_string(),
            planned_name: format!("/data/agentharborfs-fskit-{branch}/backing.img"),
            idempotency_token: format!("fskit:{branch}"),
        };
        let identity = format!("disk-{branch}");
        let intent = store
            .provision(&plan, move |_i| {
                let identity = identity.clone();
                async move { Ok(identity) }
            })
            .await
            .expect("provision");
        intent.id
    }

    fn cfg() -> ReconcileConfig {
        ReconcileConfig::new("dep-m4")
    }

    /// M4 verification: a branch and its durable data remain usable after the
    /// local daemon is restarted (reboot proxy). The handle is wiped by the
    /// reboot; the startup re-establishment pass re-mounts it, the intent stays
    /// `running`, and a subsequent reconcile adopts (never reaps) it.
    #[tokio::test]
    async fn e2e_branch_survives_simulated_reboot() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let intent_id = seed_running_intent(&store, "b-durable").await;

        // Durable data exists for the branch; before the reboot the handle is up.
        let fstate = FakeState::new(&["b-durable"], &["b-durable"]);

        // --- Reboot: process death wipes the ephemeral handle; data persists.
        fstate.reboot();
        assert!(
            !fstate.is_established("b-durable"),
            "the reboot must wipe the ephemeral handle"
        );

        // Reboot proxy: build a FRESH reconciler + providers (a restarted
        // daemon process) and drive the startup path directly.
        let providers: [Box<dyn ResourceProvider>; 1] =
            [Box::new(FakeReestablishProvider::new(fstate.clone()))];
        let reconciler = Reconciler::new(cfg());

        let now = SystemTime::now();
        let report = reconciler
            .reestablish_once(db.pool(), &providers, now)
            .await
            .expect("reestablish");

        // The handle was re-established for the durable branch.
        assert_eq!(fstate.reestablished(), vec!["b-durable".to_string()]);
        assert!(
            fstate.is_established("b-durable"),
            "the branch's ephemeral handle is usable again after restart"
        );
        assert_eq!(report.providers[0].reestablished.len(), 1);
        assert!(report.providers[0].reaped_missing_data.is_empty());

        // The intent is still `running` — the branch was NOT reaped.
        let intent = store.get(&intent_id).await.expect("get").expect("intent present");
        assert_eq!(intent.state, ResourceIntentState::Running);

        // A subsequent reconcile pass adopts (renews) the re-established branch
        // rather than reaping it — proof the branch is fully usable post-reboot.
        reconciler.reconcile_once(db.pool(), &providers, now).await.expect("reconcile");
        let intent = store.get(&intent_id).await.expect("get").expect("intent present");
        assert_eq!(
            intent.state,
            ResourceIntentState::Running,
            "the branch stays running (adopted, never reaped) after re-establishment"
        );
    }

    /// M4 verification: a branch whose backing durable data is gone is reaped
    /// (intent -> terminated after confirm), NOT half-re-established.
    #[tokio::test]
    async fn test_reestablish_skips_branch_with_missing_data() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let intent_id = seed_running_intent(&store, "b-lost").await;

        // The reboot wiped the handle AND the durable data is gone (empty
        // durable set): there is nothing to re-establish.
        let fstate = FakeState::new(&[], &[]);
        let providers: [Box<dyn ResourceProvider>; 1] =
            [Box::new(FakeReestablishProvider::new(fstate.clone()))];
        let reconciler = Reconciler::new(cfg());

        let report = reconciler
            .reestablish_once(db.pool(), &providers, SystemTime::now())
            .await
            .expect("reestablish");

        // The branch was NOT re-established (its data is gone) — it was reaped.
        assert!(
            fstate.reestablished().is_empty(),
            "a branch with missing data must NOT be half-re-established"
        );
        assert_eq!(
            report.providers[0].reaped_missing_data,
            vec![intent_id.clone()]
        );
        assert!(report.providers[0].reestablished.is_empty());

        // Confirm-before-terminal: the intent reached `terminated`.
        let intent = store.get(&intent_id).await.expect("get").expect("intent present");
        assert_eq!(
            intent.state,
            ResourceIntentState::Terminated,
            "an intent whose durable data is gone is reaped to terminated"
        );
    }

    #[tokio::test]
    async fn reestablish_confirmation_error_never_marks_intent_terminal() {
        let log_dir = std::path::Path::new("target/test-logs/ah-fs-snapshots-reestablish");
        std::fs::create_dir_all(log_dir).expect("create reestablish test log directory");
        let log = log_dir.join(format!(
            "confirmation-error-nonterminal-{}-{}.log",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("system time after Unix epoch")
                .as_nanos()
        ));
        std::fs::write(
            &log,
            "the second durable-data probe fails after initial absence\n",
        )
        .expect("write reestablish test log");
        let db = Database::open_in_memory().await.expect("open db");
        let store = ResourceIntentStore::new(db.pool());
        let intent_id = seed_running_intent(&store, "b-uncertain").await;
        let state = FakeState::new(&[], &[]);
        state.fail_durable_probe_after(1);
        let providers: [Box<dyn ResourceProvider>; 1] =
            [Box::new(FakeReestablishProvider::new(state))];

        let error = Reconciler::new(cfg())
            .reestablish_once(db.pool(), &providers, SystemTime::now())
            .await
            .expect_err("failed confirmation must stop terminal transition");
        assert!(
            error.to_string().contains("confirmation probe"),
            "unexpected error: {error}; log={}",
            log.display()
        );
        let intent = store.get(&intent_id).await.expect("get intent").expect("intent present");
        assert_eq!(
            intent.state,
            ResourceIntentState::Terminating,
            "uncertain absence must remain retryable, never terminal; log={}",
            log.display()
        );
    }

    // ------------------------------------------------------------------
    // Startup scoping: the AWAITED passes must never enumerate a substrate
    // that can answer a targeted query.
    // ------------------------------------------------------------------

    /// A provider that records whether it was asked to enumerate everything or
    /// only about named targets.
    #[derive(Default)]
    struct ScopeProbeProvider {
        full_scans: AtomicUsize,
        scoped_calls: Mutex<Vec<Vec<String>>>,
        supports_scoping: bool,
    }

    #[async_trait::async_trait]
    impl ResourceProvider for ScopeProbeProvider {
        fn kind(&self) -> ResourceProviderKind {
            ResourceProviderKind::Zfs
        }
        fn plan(&self, branch_id: &str) -> ResourcePlan {
            ResourcePlan {
                branch_id: branch_id.to_string(),
                kind: ResourceProviderKind::Zfs,
                resource_kind: "clone".to_string(),
                planned_name: format!("tank/work-ah_branch_{branch_id}"),
                idempotency_token: format!("zfs:{branch_id}"),
            }
        }
        async fn create(
            &self,
            plan: &ResourcePlan,
            owner: &OwnerTags,
        ) -> ProviderResult<ResourceHandle> {
            Ok(ResourceHandle {
                kind: ResourceProviderKind::Zfs,
                resource_kind: "clone".to_string(),
                identity: plan.planned_name.clone(),
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            })
        }
        async fn inventory(&self, _deployment_id: &str) -> ProviderResult<Vec<DiscoveredResource>> {
            self.full_scans.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
        async fn inventory_targets(
            &self,
            _deployment_id: &str,
            targets: &[String],
        ) -> ProviderResult<Vec<DiscoveredResource>> {
            self.scoped_calls.lock().unwrap().push(targets.to_vec());
            Ok(Vec::new())
        }
        fn startup_inventory_scope(&self, intents: &[ReestablishTarget]) -> Option<Vec<String>> {
            self.supports_scoping
                .then(|| intents.iter().map(|i| i.planned_name.clone()).collect())
        }
        async fn destroy(&self, _target: &DiscoveredResource) -> ProviderResult<DestroyOutcome> {
            Ok(DestroyOutcome::AlreadyGone)
        }
    }

    struct SharedScopeProbe(Arc<ScopeProbeProvider>);

    #[async_trait::async_trait]
    impl ResourceProvider for SharedScopeProbe {
        fn kind(&self) -> ResourceProviderKind {
            self.0.kind()
        }
        fn plan(&self, branch_id: &str) -> ResourcePlan {
            self.0.plan(branch_id)
        }
        async fn create(
            &self,
            plan: &ResourcePlan,
            owner: &OwnerTags,
        ) -> ProviderResult<ResourceHandle> {
            self.0.create(plan, owner).await
        }
        async fn inventory(&self, deployment_id: &str) -> ProviderResult<Vec<DiscoveredResource>> {
            self.0.inventory(deployment_id).await
        }
        async fn inventory_targets(
            &self,
            deployment_id: &str,
            targets: &[String],
        ) -> ProviderResult<Vec<DiscoveredResource>> {
            self.0.inventory_targets(deployment_id, targets).await
        }
        fn startup_inventory_scope(&self, intents: &[ReestablishTarget]) -> Option<Vec<String>> {
            self.0.startup_inventory_scope(intents)
        }
        async fn destroy(&self, target: &DiscoveredResource) -> ProviderResult<DestroyOutcome> {
            self.0.destroy(target).await
        }
    }

    fn startup_intent(planned_name: &str) -> ReestablishTarget {
        ReestablishTarget {
            branch_id: "b1".to_string(),
            deployment_id: "ah-local".to_string(),
            identity: None,
            planned_name: planned_name.to_string(),
            resource_kind: "workspace-clone".to_string(),
        }
    }

    #[tokio::test]
    async fn the_awaited_startup_stack_never_enumerates_a_scopable_substrate() {
        let probe = Arc::new(ScopeProbeProvider {
            supports_scoping: true,
            ..Default::default()
        });
        let intents = [startup_intent("tank/work-ah_branch_b1")];
        let scope = probe.startup_inventory_scope(&intents);
        let stack = scoped_startup_provider(Box::new(SharedScopeProbe(probe.clone())), scope);

        // M4 -> M3 -> M10.
        for _ in 0..3 {
            stack.inventory("ah-local").await.expect("startup inventory");
        }

        assert_eq!(
            probe.full_scans.load(Ordering::SeqCst),
            0,
            "the startup path must issue no full enumeration"
        );
        assert_eq!(
            *probe.scoped_calls.lock().unwrap(),
            vec![vec!["tank/work-ah_branch_b1".to_string()]],
            "one targeted query, shared across the three startup passes"
        );
    }

    #[tokio::test]
    async fn only_scoped_providers_owe_a_catch_up_enumeration() {
        // A provider that enumerated everything at startup must not be
        // re-scanned seconds later: `decide_quarantine` counts DISTINCT scans,
        // and two back-to-back scans are far weaker evidence of a real orphan
        // than two an interval apart. So the catch-up pass is keyed on exactly
        // the kinds whose startup inventory WAS scoped.
        let db = Database::open_in_memory().await.expect("open db");
        let stack = scoped_startup_providers(db.pool(), "ah-local", None).await;

        assert_eq!(
            stack.providers.len(),
            crate::resource_provider::local_resource_providers().len(),
            "every provider must still be present in the startup stack"
        );
        assert_eq!(
            stack.scoped_kinds,
            vec![ResourceProviderKind::Zfs],
            "only ZFS can answer a targeted inventory today, so only ZFS owes a catch-up scan"
        );
    }

    #[tokio::test]
    async fn a_provider_without_targeted_inventory_keeps_enumerating() {
        // The scoping is an optimization a provider opts into. One that cannot
        // answer a targeted query more cheaply keeps its startup behavior
        // bit-for-bit, including the orphan set `classify` derives from it.
        let probe = Arc::new(ScopeProbeProvider::default());
        let intents = [startup_intent("tank/work-ah_branch_b1")];
        let scope = probe.startup_inventory_scope(&intents);
        assert!(scope.is_none());
        let stack = scoped_startup_provider(Box::new(SharedScopeProbe(probe.clone())), scope);

        for _ in 0..3 {
            stack.inventory("ah-local").await.expect("startup inventory");
        }

        assert_eq!(probe.full_scans.load(Ordering::SeqCst), 1);
        assert!(probe.scoped_calls.lock().unwrap().is_empty());
    }
}
