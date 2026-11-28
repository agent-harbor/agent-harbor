// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Practice-owned server resources: reconciliation keyed by ownership
//! (`specs/Enabled-Practices.md` § "Practice-owned server resources",
//! `specs/Extensions.md` § "Owned-resource reconciliation",
//! `specs/Scheduled-Tasks.md` § "Planned Changes: Extension-Owned
//! Schedules"; milestone EP5).
//!
//! A practice may stop being effective in ways the server never observes as
//! an event (a commit to `.agents/config.toml`, a pin, lapsed entitlement), so
//! owned resources are never created or removed by enable/disable hooks. One
//! path serves every way:
//!
//! 1. [`scopes::org_scopes`] resolves each instantiation scope's effective
//!    Extensions (IO);
//! 2. [`ah_extensions::owned_parts::desired_set`] computes what should exist,
//!    keyed by owner key (pure, generic over part kinds);
//! 3. each kind's [`PartApplier`] compares that with the rows it owns and
//!    creates, updates in place, records a part's failure, or retires.
//!
//! The applier registry is the one extension point for new kinds: EP11 adds
//! the persistent-agent applier with [`PracticeResources::register`] and
//! changes nothing here.
//!
//! **When it runs.** The server reconciles every organization at startup,
//! before its scheduler starts, so nothing fires first. Then
//! [`PracticeResources::spawn_worker`]'s worker reconciles every organization
//! on a periodic sweep ([`DEFAULT_SWEEP_INTERVAL`]), and one organization on
//! request:
//! configuration-fragment writes and reloads, Extension install, update and
//! removal through the server ([`PracticeResources::request`]), and the
//! deletion of a workspace (the workspace-deleted event). Two servers on one
//! database reconcile independently and converge: every write is keyed by
//! owner key and idempotent, and creation collides on the key-derived name.
//!
//! **At fire time** the scheduler asks [`owner_is_effective`] before
//! dispatching any run of an owned task, so a fire that races a disable
//! creates nothing even before reconciliation retires the task.

pub mod schedules;
pub mod scopes;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use ah_domain_types::practice_owner::{InstantiationScope, PracticeOwnerKey};
use ah_domain_types::scheduled_task::ScheduledTask;
use ah_extensions::EntitlementSource;
use ah_extensions::owned_parts::{DesiredResource, DesiredSet, PartError, PartKind, desired_set};
use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::state::AppState;
use crate::workspace_events::WorkspaceEvent;

/// How often the worker reconciles every organization when nothing asked it
/// to: the sweep that catches repository-file changes and anything missed.
pub const DEFAULT_SWEEP_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// A resource a part kind's applier owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedResource {
    /// Its owner key.
    pub key: PracticeOwnerKey,
    /// The row's id.
    pub id: String,
    /// Whether it is retired.
    pub retired: bool,
}

/// What an applier may need about the scopes of one reconciliation beyond
/// the desired resource itself.
#[derive(Clone, Debug, Default)]
pub struct ApplyContext {
    repository_roots: BTreeMap<i64, String>,
}

impl ApplyContext {
    /// The checkout root of catalog repository `repository_id`, when one of
    /// the reconciled scopes is that repository.
    pub fn repository_root(&self, repository_id: i64) -> Option<&str> {
        self.repository_roots.get(&repository_id).map(String::as_str)
    }
}

/// The server half of one part kind: reads and writes the rows it owns. Its
/// [`PartKind`] says which parts of an effective Extension it wants.
#[async_trait]
pub trait PartApplier: Send + Sync {
    /// The pure part kind.
    fn part_kind(&self) -> &dyn PartKind;

    /// Every resource of this kind organization `org_id` owns, retired or
    /// not.
    async fn owned(&self, state: &AppState, org_id: &str) -> Result<Vec<OwnedResource>>;

    /// Create, update in place or revive `desired`. `Ok(Err(_))` is the
    /// part's own failure (recorded on the resource like a materialization
    /// failure); `Err(_)` a failure of the server.
    async fn apply(
        &self,
        state: &AppState,
        org_id: &str,
        desired: &DesiredResource,
        ctx: &ApplyContext,
    ) -> Result<std::result::Result<(), PartError>>;

    /// Record that `owned`'s part fails reconciliation; the resource keeps
    /// its last materialized form.
    async fn record_failure(
        &self,
        state: &AppState,
        org_id: &str,
        owned: &OwnedResource,
        error: &PartError,
    ) -> Result<()>;

    /// Retire `owned`: its owner is no longer effective.
    async fn retire(&self, state: &AppState, org_id: &str, owned: &OwnedResource) -> Result<()>;
}

/// What one organization's reconciliation did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Owner keys applied (created, updated or unchanged).
    pub applied: Vec<PracticeOwnerKey>,
    /// Owner keys retired by this pass.
    pub retired: Vec<PracticeOwnerKey>,
    /// Parts that failed, with why.
    pub failed: Vec<(PracticeOwnerKey, String)>,
    /// Scopes whose Extension set did not resolve, with why.
    pub unresolved: Vec<(InstantiationScope, String)>,
}

/// A request to the worker.
#[derive(Clone, Debug)]
enum Request {
    /// Reconcile one organization.
    Org(String),
    /// Reconcile every organization.
    All,
}

/// The server's practice-owned resource reconciler: the registry of part
/// appliers, the entitlement source scopes resolve through, and the request
/// channel into its worker. Cloned into every [`AppState`].
#[derive(Clone)]
pub struct PracticeResources {
    inner: Arc<Inner>,
}

struct Inner {
    appliers: RwLock<Vec<Arc<dyn PartApplier>>>,
    entitlement: RwLock<Option<Arc<dyn EntitlementSource + Send + Sync>>>,
    sweep_interval: RwLock<Duration>,
    requests: Mutex<Option<mpsc::UnboundedSender<Request>>>,
}

impl Default for PracticeResources {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                appliers: RwLock::new(vec![Arc::new(schedules::ScheduleApplier)]),
                entitlement: RwLock::new(None),
                sweep_interval: RwLock::new(DEFAULT_SWEEP_INTERVAL),
                requests: Mutex::new(None),
            }),
        }
    }
}

impl std::fmt::Debug for PracticeResources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PracticeResources").finish_non_exhaustive()
    }
}

impl PracticeResources {
    /// Register the applier of another part kind (EP11's persistent agents).
    /// Its kind must differ from every registered one.
    pub fn register(&self, applier: Arc<dyn PartApplier>) {
        let mut appliers = self.inner.appliers.write().unwrap_or_else(|e| e.into_inner());
        let kind = applier.part_kind().kind().to_string();
        assert!(
            appliers.iter().all(|a| a.part_kind().kind() != kind),
            "part kind {kind:?} is registered twice"
        );
        appliers.push(applier);
    }

    /// Resolve paid Extensions' entitlement through `source` (the server's
    /// platform source by default).
    pub fn set_entitlement_source(&self, source: Arc<dyn EntitlementSource + Send + Sync>) {
        *self.inner.entitlement.write().unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// Sweep every `interval` instead of [`DEFAULT_SWEEP_INTERVAL`]; read
    /// when the worker starts.
    pub fn set_sweep_interval(&self, interval: Duration) {
        *self.inner.sweep_interval.write().unwrap_or_else(|e| e.into_inner()) = interval;
    }

    fn appliers(&self) -> Vec<Arc<dyn PartApplier>> {
        self.inner.appliers.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn entitlement(&self, state: &AppState) -> Arc<dyn EntitlementSource + Send + Sync> {
        self.inner
            .entitlement
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| {
                crate::extensions_entitlement::platform_entitlement_source(&state.config)
            })
    }

    /// Ask the worker to reconcile organization `org_id` (a configuration
    /// write or reload, an Extension change). A server with no worker running
    /// ignores it.
    pub fn request(&self, org_id: &str) {
        self.send(Request::Org(org_id.to_string()));
    }

    /// Ask the worker to reconcile every organization (an Extension change
    /// in the server's own store, which every organization resolves).
    pub fn request_all(&self) {
        self.send(Request::All);
    }

    fn send(&self, request: Request) {
        if let Some(tx) = self.inner.requests.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(request);
        }
    }

    /// Start the worker on `state`. It first runs the startup sweep
    /// ([`reconcile_all`]) and then signals `startup_swept`, which the
    /// server's scheduler awaits before its first poll, so a schedule whose
    /// practice was disabled while the server was down is retired before it
    /// can fire. After that, a pass on every request, workspace deletion and
    /// sweep interval. Its handle aborts it; a worker that stops before the
    /// sweep completes drops `startup_swept`, which releases the scheduler
    /// (whose fire-time check still refuses an owner that is no longer
    /// effective).
    pub fn spawn_worker(
        &self,
        state: AppState,
        startup_swept: tokio::sync::oneshot::Sender<()>,
    ) -> tokio::task::JoinHandle<()> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        *self.inner.requests.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let interval = *self.inner.sweep_interval.read().unwrap_or_else(|e| e.into_inner());
        let mut deletions = state.workspace_events.subscribe();
        // Boxed before it is spawned: the task captures an `AppState` (several
        // kilobytes), and handing the unboxed future to `tokio::spawn` copies
        // it through every frame of the spawn path on the booting caller's
        // stack, which the server boot has little of to spare (see
        // `ServerFuture`).
        tokio::spawn(Box::pin(async move {
            Box::pin(reconcile_all(&state)).await;
            // The scheduler may have gone already; nothing waits then.
            let _ = startup_swept.send(());
            // The first periodic sweep is an interval after the startup one.
            let mut sweep =
                tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            loop {
                let request = tokio::select! {
                    _ = sweep.tick() => Request::All,
                    Some(request) = rx.recv() => request,
                    event = deletions.recv() => match event {
                        Ok(WorkspaceEvent::Deleted { org_id, .. }) => Request::Org(org_id),
                        // Missed deletions: everything may be stale.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => Request::All,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => continue,
                    },
                };
                tracing::debug!(?request, "practice-owned resource reconciliation requested");
                // Boxed: a reconciliation's future is large (it resolves
                // every scope's configuration), and an unboxed one would make
                // this worker's future — moved by value into `tokio::spawn` on
                // the booting caller's stack — as large.
                match request {
                    Request::All => Box::pin(reconcile_all(&state)).await,
                    Request::Org(org_id) => {
                        if let Err(error) = Box::pin(reconcile_org(&state, &org_id)).await {
                            tracing::warn!(org_id, error = %format!("{error:#}"), "practice-owned resource reconciliation failed");
                        }
                    }
                }
            }
        }))
    }
}

/// Start `state`'s reconciler worker ([`PracticeResources::spawn_worker`]);
/// its abort handle. Kept out of the server's boot future (a plain call, not
/// an await) so neither the state clone it moves nor the startup sweep's
/// future is part of that future's frame: the boot runs on the caller's
/// stack, which has little to spare (see `ServerFuture`).
#[inline(never)]
pub fn spawn_worker(
    state: &AppState,
    startup_swept: tokio::sync::oneshot::Sender<()>,
) -> tokio::task::AbortHandle {
    state
        .practice_resources
        .spawn_worker(state.clone(), startup_swept)
        .abort_handle()
}

/// Reconcile every organization that has an enrolled workspace or owns a
/// scheduled task (whose owned rows may need retiring).
pub async fn reconcile_all(state: &AppState) {
    let orgs = match list_orgs(state).await {
        Ok(orgs) => orgs,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "practice-owned resource sweep: listing organizations failed");
            return;
        }
    };
    for org_id in orgs {
        if let Err(error) = reconcile_org(state, &org_id).await {
            tracing::warn!(org_id, error = %format!("{error:#}"), "practice-owned resource reconciliation failed");
        }
    }
}

async fn list_orgs(state: &AppState) -> Result<Vec<String>> {
    let mut orgs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut conn = state.background_db.pool().acquire().await?;
    orgs.extend(ah_local_db::WorkspaceCatalog::list_active_org_ids(&mut conn).await?);
    drop(conn);
    orgs.extend(
        ah_local_db::ScheduledTasksStore::new(state.background_db.pool())
            .list_task_org_ids()
            .await?,
    );
    Ok(orgs.into_iter().collect())
}

/// Reconcile organization `org_id`: compute its desired set and bring every
/// part kind's owned resources in line with it.
pub async fn reconcile_org(state: &AppState, org_id: &str) -> Result<ReconcileReport> {
    let resources = &state.practice_resources;
    let appliers = resources.appliers();
    let entitlement = resources.entitlement(state);
    let scopes = scopes::org_scopes(state, org_id, &entitlement, None).await?;
    let kinds: Vec<&dyn PartKind> = appliers.iter().map(|a| a.part_kind()).collect();
    let inputs: Vec<_> = scopes.iter().map(|scope| scope.input.clone()).collect();
    let desired = desired_set(&inputs, &kinds);
    let ctx = ApplyContext {
        repository_roots: scopes
            .iter()
            .filter_map(|scope| {
                Some((
                    scope.input.scope.repository_id()?,
                    scope.repository_root.clone()?,
                ))
            })
            .collect(),
    };
    let mut report = ReconcileReport {
        unresolved: desired
            .unresolved_scopes
            .iter()
            .map(|(scope, why)| (scope.clone(), why.clone()))
            .collect(),
        ..ReconcileReport::default()
    };
    for (scope, why) in &report.unresolved {
        tracing::warn!(org_id, %scope, reason = %why, "practice scope does not resolve; its owned resources are left unchanged");
    }
    for applier in &appliers {
        apply_kind(state, org_id, applier.as_ref(), &desired, &ctx, &mut report).await?;
    }
    tracing::debug!(
        org_id,
        scopes = scopes.len(),
        desired = desired.resources.len(),
        applied = report.applied.len(),
        retired = report.retired.len(),
        failed = report.failed.len(),
        unresolved = report.unresolved.len(),
        "practice-owned resources reconciled"
    );
    Ok(report)
}

/// Bring one part kind's owned resources in line with `desired`.
async fn apply_kind(
    state: &AppState,
    org_id: &str,
    applier: &dyn PartApplier,
    desired: &DesiredSet,
    ctx: &ApplyContext,
    report: &mut ReconcileReport,
) -> Result<()> {
    let kind = applier.part_kind().kind().to_string();
    let owned: BTreeMap<PracticeOwnerKey, OwnedResource> = applier
        .owned(state, org_id)
        .await?
        .into_iter()
        .map(|resource| (resource.key.clone(), resource))
        .collect();
    let mut failures: Vec<(PracticeOwnerKey, PartError)> = desired
        .failures
        .iter()
        .filter(|(key, _)| key.part_kind == kind)
        .map(|(key, error)| (key.clone(), error.clone()))
        .collect();
    for (key, resource) in desired.resources.iter().filter(|(key, _)| key.part_kind == kind) {
        match applier.apply(state, org_id, resource, ctx).await {
            Ok(Ok(())) => report.applied.push(key.clone()),
            Ok(Err(error)) => failures.push((key.clone(), error)),
            // The server failed (not the part): the next pass retries, and
            // nothing else waits for this one.
            Err(error) => tracing::warn!(
                org_id,
                owner = %key,
                error = %format!("{error:#}"),
                "applying a practice-owned resource failed"
            ),
        }
    }
    for (key, error) in failures {
        tracing::warn!(
            target: "ah_audit",
            event = "practice_part_reconciliation_failed",
            org_id,
            owner = %key,
            option = error.option.as_deref().unwrap_or(""),
            error = %error.message,
            "a practice part fails reconciliation"
        );
        if let Some(resource) = owned.get(&key) {
            if let Err(failure) = applier.record_failure(state, org_id, resource, &error).await {
                tracing::warn!(org_id, owner = %key, error = %format!("{failure:#}"), "recording a part's failure failed");
            }
        }
        report.failed.push((key, error.message));
    }
    for (key, resource) in &owned {
        if !resource.retired && desired.retires(key) {
            match applier.retire(state, org_id, resource).await {
                Ok(()) => report.retired.push(key.clone()),
                Err(error) => tracing::warn!(
                    org_id,
                    owner = %key,
                    error = %format!("{error:#}"),
                    "retiring a practice-owned resource failed"
                ),
            }
        }
    }
    Ok(())
}

/// The fire-time check: whether `task`'s owner is still effective in its
/// scope. A manual task is always effective.
pub async fn owner_is_effective(state: &AppState, task: &ScheduledTask) -> Result<bool> {
    let Some(owner) = &task.owner else {
        return Ok(true);
    };
    let resources = &state.practice_resources;
    let appliers = resources.appliers();
    let Some(applier) = appliers.iter().find(|a| a.part_kind().kind() == owner.key.part_kind)
    else {
        // No applier for the kind: nothing could have materialized it here.
        return Ok(false);
    };
    let entitlement = resources.entitlement(state);
    let scopes =
        scopes::org_scopes(state, &task.org_id, &entitlement, Some(&owner.key.scope)).await?;
    let inputs: Vec<_> = scopes.into_iter().map(|scope| scope.input).collect();
    let desired = desired_set(&inputs, &[applier.part_kind()]);
    if let Some(why) = desired.unresolved_scopes.get(&owner.key.scope) {
        // The scope's configuration does not resolve: a session there would
        // be refused, so the schedule does not fire either.
        tracing::warn!(owner = %owner.key, reason = %why, "an owned schedule's scope does not resolve at fire time");
        return Ok(false);
    }
    Ok(desired.is_effective(&owner.key))
}
