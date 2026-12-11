// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// CLI commands intentionally print to stdout.
#![allow(clippy::disallowed_methods)]

//! Garbage collection for session starting points.
//!
//! The `ah gc --starting-points` subcommand performs a multi-phase cleanup of
//! the starting-point cache:
//!
//! 1. **Reconciliation sweep** — verifies all active records against their
//!    backing snapshots and tombstones any whose snapshot is missing.
//! 2. **Purge expired tombstones** — removes tombstoned records that have
//!    exceeded the configured retention period.
//! 3. **Remove orphaned starting points** — removes starting points whose
//!    associated repository is no longer in the known-repos list.
//! 4. **Remove stale starting points** — removes entries older than the
//!    configured max-age.
//! 5. **Detect and remove corrupted starting points** — removes entries with
//!    missing or invalid storage metadata.
//! 6. **LRU eviction** — if total cache size exceeds the eviction threshold,
//!    evicts least-recently-used entries until within budget.
//! 7. **Per-repo quota eviction** — if a single repository's starting points
//!    exceed the per-repo quota, evicts the oldest entries for that repo.
//!
//! ## Example Usage
//!
//! ```sh
//! # Run GC with default settings
//! ah gc --starting-points
//!
//! # Dry run to see what would be removed
//! ah gc --starting-points --dry-run
//!
//! # Custom retention and age limits
//! ah gc --starting-points --tombstone-retention 7 --max-age 30
//!
//! # JSON output for scripting
//! ah gc --starting-points --json
//!
//! # Detect orphaned starting points
//! ah gc --starting-points --known-repos https://github.com/org/repo1.git,https://github.com/org/repo2.git
//! ```

use ah_process_output::ReliableOutput;
pub mod agent_home_caches;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ah_cloud_vm::azure::AzureVmConfig;
use ah_cloud_vm::gcp::GcpComputeConfig;
use ah_cloud_vm::{
    AwsEc2Orchestrator, AzureVmOrchestrator, CloudImageOperationMapper, CloudOrchestrator,
    DigitalOceanOrchestrator, GcpComputeOrchestrator, HetznerCloudOrchestrator,
    ProviderCloudImageOperationMapper, ProviderImageLookup, ProviderImageSource,
};
use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArtifact, StartingPointArtifactKind,
    StartingPointRetentionClass, StorageBackend,
};
use ah_domain_types::zfs_clone_mount_component;
use ah_fs_snapshots::cleanup::{GcDisposition, gc_providers};
use ah_fs_snapshots::resource_provider::local_resource_providers;
use ah_fs_snapshots::resource_provider::zfs_identity::{
    ZFS_BRANCH_MARKER, ZFS_CLONE_MARKER, zfs_snapshot_owning_branch,
};
use ah_fs_snapshots::{FsSnapshotProvider, SnapshotPresence, SnapshotProviderKind, SnapshotRef};
use ah_local_db::{
    CloudImageIntentRecordStore, Database, PersistedStartingPointBacking, SessionStore,
    StartingPointRecord, StartingPointStore, TenantContext,
};
use ah_starting_point::{
    CloudImageArtifact, CloudImageCreateRequest, CloudImageCreateResult, CloudImageDeleteOutcome,
    CloudImageIntent, CloudImageIntentStatus, CloudImageIntentStore, CloudImageNativeKind,
    CloudImageOperationStatus, CloudImageOperations, CloudImageOrphanPolicy, CloudImageQuota,
    CloudImageReplicaState, CloudImageReplicaStatus, CloudImageResolveRequest,
    ImageAdapterReconcileOptions, LimaImageAdapter, OciImageAdapter, Qcow2ImageAdapter,
    StartingPointImageAdapter, SystemImageCommandRunner, TartImageAdapter,
    cloud_vm_create_mapping_request, cloud_vm_delete_mapping_request,
    cloud_vm_resolve_mapping_request, decode_cloud_image_replicas_metadata,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde::Serialize;
use tracing::{debug, info, warn};

use crate::agent::cloud_vm_session_launcher::async_safe_cloud_orchestrator;
use crate::starting_points::{format_bytes, format_size};

// ---------------------------------------------------------------------------
// Default configuration constants
// ---------------------------------------------------------------------------

/// Default number of days to retain tombstoned records before purging.
const DEFAULT_TOMBSTONE_RETENTION_DAYS: u32 = 30;

/// Default maximum age (in days) for starting points before they are considered stale.
const DEFAULT_MAX_AGE_DAYS: u32 = 90;

/// Default total cache size threshold (in bytes) to trigger LRU eviction (50 GiB).
const DEFAULT_EVICTION_THRESHOLD_BYTES: u64 = 50 * 1024 * 1024 * 1024;

/// Default per-repository size quota (in bytes) (10 GiB).
const DEFAULT_PER_REPO_QUOTA_BYTES: u64 = 10 * 1024 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Traits for testability
// ---------------------------------------------------------------------------

/// Trait for authoritatively checking a filesystem starting point's backing snapshot.
#[async_trait::async_trait]
pub trait SnapshotVerifier: Send + Sync {
    /// Return `Missing` only when provider-native observation conclusively
    /// establishes absence. Operational uncertainty remains an error.
    async fn snapshot_presence(&self, snapshot: &SnapshotRef) -> Result<SnapshotPresence>;
}

/// Test verifier that treats every filesystem snapshot as present.
pub struct DefaultSnapshotVerifier;

#[async_trait::async_trait]
impl SnapshotVerifier for DefaultSnapshotVerifier {
    async fn snapshot_presence(&self, _snapshot: &SnapshotRef) -> Result<SnapshotPresence> {
        Ok(SnapshotPresence::Present)
    }
}

/// Production verifier backed by each concrete [`FsSnapshotProvider`].
pub struct ProviderSnapshotVerifier;

#[async_trait::async_trait]
impl SnapshotVerifier for ProviderSnapshotVerifier {
    async fn snapshot_presence(&self, snapshot: &SnapshotRef) -> Result<SnapshotPresence> {
        let snapshot = snapshot.clone();
        tokio::task::spawn_blocking(move || {
            let provider: Box<dyn FsSnapshotProvider> = match snapshot.provider {
                SnapshotProviderKind::Git => Box::new(ah_fs_snapshots::GitProvider::new()),
                SnapshotProviderKind::AgentHarborFs => {
                    Box::new(ah_fs_snapshots::AgentHarborFsProvider::new())
                }
                SnapshotProviderKind::Zfs => {
                    #[cfg(feature = "zfs")]
                    {
                        Box::new(ah_fs_snapshots::ZfsProvider::new())
                    }
                    #[cfg(not(feature = "zfs"))]
                    {
                        bail!("ZFS snapshot presence verification is not enabled in this build");
                    }
                }
                SnapshotProviderKind::Btrfs => {
                    #[cfg(feature = "btrfs")]
                    {
                        Box::new(ah_fs_snapshots::BtrfsProvider::new())
                    }
                    #[cfg(not(feature = "btrfs"))]
                    {
                        bail!("Btrfs snapshot presence verification is not enabled in this build");
                    }
                }
                SnapshotProviderKind::Auto => {
                    bail!("persisted snapshots cannot use the Auto provider kind");
                }
                SnapshotProviderKind::Disable => {
                    bail!("persisted snapshots cannot use the Disable provider kind");
                }
            };
            provider.snapshot_presence(&snapshot).map_err(anyhow::Error::from)
        })
        .await
        .context("Filesystem snapshot presence worker failed")?
    }
}

/// Whether the hub's sessions use a starting point, on a hub whose state is in
/// PostgreSQL, where the claims stay in the file and the sessions do not
/// (`specs/Auto-Daemonization.md` § "Work that runs once per host", the
/// starting-point bullet). Asked of the hub's daemon; any doubt (no daemon, a
/// refusal, an answer that does not decode) is "in use" (fails closed).
#[derive(Clone)]
pub struct HubStartingPointUse {
    database: std::path::PathBuf,
    route: crate::session_write::SessionWriteRoute,
    /// Tests only: run between the first check and the re-check.
    #[cfg(test)]
    between_checks: Option<BetweenChecks>,
}

/// Tests only: what runs between a hub claim's first check and its re-check.
#[cfg(test)]
pub(crate) type BetweenChecks = std::sync::Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

impl std::fmt::Debug for HubStartingPointUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubStartingPointUse")
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

impl HubStartingPointUse {
    /// The hub's daemon, when the daemon database at `database` holds no
    /// registry (a hub whose state is in PostgreSQL, or a marker that cannot
    /// be used: [`crate::run_sessions::hub_reason`]); `None` on a SQLite host.
    pub fn for_host(database: &std::path::Path) -> Option<Self> {
        crate::run_sessions::hub_reason(database)?;
        Some(Self::through(
            database,
            crate::session_write::SessionWriteRoute::for_database(database),
        ))
    }

    /// The hub's daemon by `route`.
    pub(crate) fn through(
        database: &std::path::Path,
        route: crate::session_write::SessionWriteRoute,
    ) -> Self {
        Self {
            database: database.to_path_buf(),
            route,
            #[cfg(test)]
            between_checks: None,
        }
    }

    /// Tests only: run `hook` between the first check and the re-check.
    #[cfg(test)]
    pub(crate) fn with_between_checks(mut self, hook: BetweenChecks) -> Self {
        self.between_checks = Some(hook);
        self
    }

    /// Whether a live or resumable session on the hub uses the starting
    /// point `id`, or its image artifact. Fails closed.
    pub async fn in_use(&self, id: &str, artifact_identity: Option<&str>) -> bool {
        use crate::run_sessions::{RegistryAnswer, RunSessions};
        use crate::session_write::RegistryOp;
        let Some(hub) = RunSessions::registry_handle_with(
            &self.database,
            "starting-point-gc",
            self.route.clone(),
        ) else {
            // The marker no longer says hub: do not decide here.
            return true;
        };
        let mut ops = vec![RegistryOp::StartingPointInUse {
            starting_point_id: id.to_string(),
        }];
        if let Some(artifact_identity) = artifact_identity {
            ops.push(RegistryOp::StartingPointArtifactInUse {
                artifact_identity: artifact_identity.to_string(),
            });
        }
        for op in ops {
            match hub.registry(op).await {
                RegistryAnswer::Value(serde_json::Value::Bool(false)) => {}
                RegistryAnswer::Value(serde_json::Value::Bool(true)) => return true,
                doubt => {
                    warn!(
                        starting_point_id = %id,
                        "cannot tell whether the hub's sessions use the starting point; treating \
                         it as in use: {doubt:?}"
                    );
                    return true;
                }
            }
        }
        false
    }
}

/// Claim a starting point for garbage collection on a hub: check with the
/// hub, claim locally, and check again before anything is deleted. Any doubt
/// gives the claim back. `None`: not claimed (in use, a doubt, or the local
/// claim refused it).
pub(crate) async fn claim_on_hub(
    store: &StartingPointStore,
    id: &str,
    artifact_identity: Option<&str>,
    hub: &HubStartingPointUse,
) -> Result<Option<String>> {
    if hub.in_use(id, artifact_identity).await {
        return Ok(None);
    }
    let Some(claim) = store
        .claim_for_gc_if_not_in_use(id, artifact_identity)
        .await
        .with_context(|| format!("Failed to claim starting point '{id}' for garbage collection"))?
    else {
        return Ok(None);
    };
    #[cfg(test)]
    if let Some(hook) = &hub.between_checks {
        hook().await;
    }
    if hub.in_use(id, artifact_identity).await {
        let restored = store.restore_gc_claim(id, &claim).await.with_context(|| {
            format!("Failed to give back the garbage-collection claim of starting point '{id}'")
        })?;
        if !restored {
            bail!(
                "the garbage-collection claim of starting point '{id}' changed before it could be \
                 given back"
            );
        }
        return Ok(None);
    }
    Ok(Some(claim))
}

/// Trait for checking whether a starting point is currently in use by an
/// active session.
///
/// The default implementation always returns `false` (no active sessions).
/// Tests can provide a mock that reports specific IDs as in-use.
#[async_trait::async_trait]
pub trait InUseChecker: Send + Sync {
    /// Returns `true` if the starting point with the given ID is currently
    /// being used by an active session and must not be removed.
    async fn is_in_use(&self, id: &str) -> bool;

    /// Returns `true` if an artifact identity is referenced by an active or
    /// resumable session and must not be removed.
    async fn is_artifact_in_use(&self, _artifact_identity: &str) -> bool {
        false
    }

    /// The hub's daemon, when this host's sessions are a PostgreSQL hub's: a
    /// claim is then checked, made and checked again ([`claim_on_hub`]).
    fn hub(&self) -> Option<&HubStartingPointUse> {
        None
    }
}

/// Default in-use checker that reports no starting points as in use.
///
/// In a production system with session tracking, this would check the session
/// store for active sessions referencing the given starting point.
pub struct DefaultInUseChecker;

#[async_trait::async_trait]
impl InUseChecker for DefaultInUseChecker {
    async fn is_in_use(&self, _id: &str) -> bool {
        false
    }
}

/// In-use checker that adds the starting points held by the daemon's sandbox
/// jobs (Direct-Sandbox-Launch.md § Starting a job from a starting point,
/// "Cleanup": a starting point a live job's branch descends from is in use
/// and never evicted) to another checker.
///
/// The held set is read once from the durable sandbox-job ledger when the
/// checker is built. When the ledger cannot be read, every starting point is
/// treated as in use (fail closed).
pub struct SandboxJobsInUseChecker<C> {
    inner: C,
    held: Option<std::collections::BTreeSet<String>>,
}

impl<C: InUseChecker> SandboxJobsInUseChecker<C> {
    /// Read the ledger at `ledger_dir` (a missing ledger holds nothing).
    pub fn new(inner: C, ledger_dir: &std::path::Path) -> Self {
        let held = match ah_rest_server::sandbox_jobs::starting_points_in_use(ledger_dir) {
            Ok(held) => Some(held),
            Err(err) => {
                warn!(
                    error = %format!("{err:#}"),
                    ledger = %ledger_dir.display(),
                    "cannot read the sandbox-job ledger; treating every starting point as in use"
                );
                None
            }
        };
        Self { inner, held }
    }
}

#[async_trait::async_trait]
impl<C: InUseChecker> InUseChecker for SandboxJobsInUseChecker<C> {
    async fn is_in_use(&self, id: &str) -> bool {
        self.held.as_ref().is_none_or(|held| held.contains(id)) || self.inner.is_in_use(id).await
    }

    async fn is_artifact_in_use(&self, artifact_identity: &str) -> bool {
        self.inner.is_artifact_in_use(artifact_identity).await
    }

    fn hub(&self) -> Option<&HubStartingPointUse> {
        self.inner.hub()
    }
}

/// Production in-use checker backed by the local session store, or on a hub
/// whose state is in PostgreSQL by the hub's sessions ([`HubStartingPointUse`]).
pub struct SessionStoreInUseChecker {
    sessions: SessionStore,
    hub: Option<HubStartingPointUse>,
}

impl SessionStoreInUseChecker {
    pub fn new(db: &Database, tenant: &TenantContext) -> Self {
        Self {
            sessions: SessionStore::new(db.pool(), tenant),
            hub: None,
        }
    }

    /// [`Self::new`], asking the hub instead where the daemon database at
    /// `daemon_database` holds no registry.
    pub fn for_host(
        db: &Database,
        tenant: &TenantContext,
        daemon_database: Option<&std::path::Path>,
    ) -> Self {
        Self {
            hub: daemon_database.and_then(HubStartingPointUse::for_host),
            ..Self::new(db, tenant)
        }
    }

    /// [`Self::new`] asking `hub` (tests).
    #[cfg(test)]
    pub(crate) fn with_hub(
        db: &Database,
        tenant: &TenantContext,
        hub: HubStartingPointUse,
    ) -> Self {
        Self {
            hub: Some(hub),
            ..Self::new(db, tenant)
        }
    }
}

#[async_trait::async_trait]
impl InUseChecker for SessionStoreInUseChecker {
    fn hub(&self) -> Option<&HubStartingPointUse> {
        self.hub.as_ref()
    }

    async fn is_in_use(&self, id: &str) -> bool {
        if let Some(hub) = &self.hub {
            return hub.in_use(id, None).await;
        }
        self.sessions.starting_point_in_use(id).await.unwrap_or_else(|err| {
            warn!(
                error = %err,
                starting_point_id = %id,
                "failed to query session starting-point references; treating as in use"
            );
            true
        })
    }

    async fn is_artifact_in_use(&self, artifact_identity: &str) -> bool {
        if let Some(hub) = &self.hub {
            return hub.in_use("", Some(artifact_identity)).await;
        }
        self.sessions
            .starting_point_artifact_in_use(artifact_identity)
            .await
            .unwrap_or_else(|err| {
                warn!(
                    error = %err,
                    artifact_identity = %artifact_identity,
                    "failed to query session artifact references; treating as in use"
                );
                true
            })
    }
}

/// Provider-neutral backend for image artifact cleanup.
#[async_trait::async_trait]
pub trait ImageGcBackend: Send + Sync {
    /// Reconcile interrupted image builds and remove stale local lock/temp
    /// artifacts before retention deletion runs.
    async fn reconcile(
        &self,
        active_refs: &[ProviderNativeArtifactRef],
        dry_run: bool,
    ) -> Result<ImageGcReconcileOutcome>;

    /// Delete one image-backed artifact. Implementations must treat missing
    /// provider-native resources as idempotent success.
    async fn delete_artifact(
        &self,
        artifact: &StartingPointArtifact,
        reason: &str,
        dry_run: bool,
    ) -> Result<ImageGcDeleteOutcome>;
}

/// Default image GC backend used when no provider-native adapters are wired.
pub struct DefaultImageGcBackend;

#[async_trait::async_trait]
impl ImageGcBackend for DefaultImageGcBackend {
    async fn reconcile(
        &self,
        _active_refs: &[ProviderNativeArtifactRef],
        _dry_run: bool,
    ) -> Result<ImageGcReconcileOutcome> {
        Ok(ImageGcReconcileOutcome::default())
    }

    async fn delete_artifact(
        &self,
        artifact: &StartingPointArtifact,
        _reason: &str,
        dry_run: bool,
    ) -> Result<ImageGcDeleteOutcome> {
        if !dry_run && artifact.kind != StartingPointArtifactKind::FilesystemSnapshot {
            bail!(
                "no provider-native image GC backend configured for {} artifact '{}' (provider '{}', reference '{}')",
                artifact.kind.as_str(),
                artifact.id,
                artifact.provider_native_artifact_ref.provider,
                artifact.provider_native_artifact_ref.reference,
            );
        }
        Ok(ImageGcDeleteOutcome::default())
    }
}

/// Production image GC backend for local provider-native image adapters.
pub struct LocalImageGcBackend {
    adapters: Vec<Arc<dyn StartingPointImageAdapter>>,
}

impl LocalImageGcBackend {
    pub fn new(adapters: Vec<Arc<dyn StartingPointImageAdapter>>) -> Self {
        Self { adapters }
    }

    pub fn with_default_local_adapters() -> Result<Self> {
        let runner = Arc::new(SystemImageCommandRunner);
        let image_root = Database::default_base_dir()
            .context("resolve AH base directory for local image GC")?
            .join("images");
        Ok(Self::new(vec![
            Arc::new(Qcow2ImageAdapter::new(image_root.join("qcow2"))),
            Arc::new(OciImageAdapter::new("docker", runner.clone())),
            Arc::new(TartImageAdapter::new(runner.clone())),
            Arc::new(LimaImageAdapter::new(runner)),
        ]))
    }

    fn adapter_for(
        &self,
        artifact: &StartingPointArtifact,
    ) -> Option<&dyn StartingPointImageAdapter> {
        self.adapters
            .iter()
            .find(|adapter| adapter.provider() == artifact.provider_native_artifact_ref.provider)
            .map(|adapter| adapter.as_ref())
    }
}

#[async_trait::async_trait]
impl ImageGcBackend for LocalImageGcBackend {
    async fn reconcile(
        &self,
        active_refs: &[ProviderNativeArtifactRef],
        dry_run: bool,
    ) -> Result<ImageGcReconcileOutcome> {
        if dry_run {
            return Ok(ImageGcReconcileOutcome::default());
        }

        let mut outcome = ImageGcReconcileOutcome::default();
        for adapter in &self.adapters {
            let adapter_active_refs = active_refs
                .iter()
                .filter(|reference| reference.provider == adapter.provider())
                .cloned()
                .collect();
            let report = adapter
                .reconcile(ImageAdapterReconcileOptions {
                    active_refs: adapter_active_refs,
                    ..ImageAdapterReconcileOptions::default()
                })
                .await
                .with_context(|| {
                    format!(
                        "reconcile local image adapter provider '{}'",
                        adapter.provider()
                    )
                })?;
            outcome.stale_locks_removed += report.stale_locks_removed.len() as u64;
            outcome.partial_finalizations_removed +=
                report.interrupted_finalizations_removed.len() as u64;
            outcome.stale_create_intents_removed +=
                report.stale_create_intents_removed.len() as u64;
        }
        Ok(outcome)
    }

    async fn delete_artifact(
        &self,
        artifact: &StartingPointArtifact,
        _reason: &str,
        dry_run: bool,
    ) -> Result<ImageGcDeleteOutcome> {
        if artifact.kind == StartingPointArtifactKind::FilesystemSnapshot {
            return Ok(ImageGcDeleteOutcome::default());
        }

        if dry_run {
            return Ok(ImageGcDeleteOutcome::default());
        }

        let Some(adapter) = self.adapter_for(artifact) else {
            bail!(
                "no provider-native image GC backend configured for {} artifact '{}' (provider '{}', reference '{}')",
                artifact.kind.as_str(),
                artifact.id,
                artifact.provider_native_artifact_ref.provider,
                artifact.provider_native_artifact_ref.reference,
            );
        };

        let outcome =
            adapter.delete(&artifact.provider_native_artifact_ref).await.with_context(|| {
                format!(
                    "delete {} image reference '{}:{}'",
                    artifact.kind.as_str(),
                    artifact.provider_native_artifact_ref.provider,
                    artifact.provider_native_artifact_ref.reference,
                )
            })?;

        Ok(ImageGcDeleteOutcome {
            deleted: outcome.deleted,
            reclaimed_actual_size_bytes: outcome
                .deleted
                .then_some(())
                .and(artifact.actual_size_bytes),
            reclaimed_logical_size_bytes: outcome
                .deleted
                .then_some(())
                .and(artifact.logical_size_bytes),
            reclaimed_cloud_storage_cost_micros: None,
        })
    }
}

/// Durable store for cloud image create/delete intents.
///
/// This implements the provider-neutral starting-point adapter's intent store
/// against the daemon DB, on SQLite or on a hub's single-owner PostgreSQL,
/// through `ah_local_db::CloudImageIntentRecordStore`, which owns the SQL.
/// The table is tenant-scoped so multi-tenant daemon deployments do not
/// reconcile another tenant's unfinished image mutations.
#[derive(Clone)]
pub struct SqliteCloudImageIntentStore {
    records: CloudImageIntentRecordStore,
}

impl SqliteCloudImageIntentStore {
    pub fn new(db: &Database, tenant: &TenantContext) -> Self {
        Self {
            records: CloudImageIntentRecordStore::new(db, tenant),
        }
    }
}

#[async_trait::async_trait]
impl CloudImageIntentStore for SqliteCloudImageIntentStore {
    async fn put_intent(&self, intent: CloudImageIntent) -> Result<()> {
        let intent_json = serde_json::to_string(&intent)?;
        self.records
            .put_intent_json(
                &intent.logical_artifact_id,
                &intent_json,
                &intent.updated_at.to_rfc3339(),
            )
            .await?;
        Ok(())
    }

    async fn get_intent(&self, logical_artifact_id: &str) -> Result<Option<CloudImageIntent>> {
        self.records
            .get_intent_json(logical_artifact_id)
            .await?
            .map(|json| Ok(serde_json::from_str(&json)?))
            .transpose()
    }

    async fn list_unfinished_intents(&self) -> Result<Vec<CloudImageIntent>> {
        let mut intents = Vec::new();
        for json in self.records.list_intent_json().await? {
            let intent: CloudImageIntent = serde_json::from_str(&json)?;
            if !matches!(
                intent.status,
                CloudImageIntentStatus::Ready
                    | CloudImageIntentStatus::Deleted
                    | CloudImageIntentStatus::Failed
            ) {
                intents.push(intent);
            }
        }
        Ok(intents)
    }
}

/// Provider-specific cloud image operations registered with image GC.
#[async_trait::async_trait]
pub trait ProviderCloudImageOperations: CloudImageOperations {
    /// Provider id this implementation can safely mutate, such as `aws-ec2`.
    fn provider(&self) -> &str;
}

/// Provider-native cloud image operations backed by an `ah-cloud-vm`
/// orchestrator.
///
/// This adapter deliberately exposes only the operations that the live
/// orchestrator surface can execute safely today. Create-from-VM, direct
/// resolution, and provider image deletion use `finalize_as_image`,
/// `image_digest`, and `delete_image`; unsupported creation flows and async
/// operation handles fail closed so GC does not drop durable ownership rows
/// before a provider mutation is proven.
pub struct CloudOrchestratorImageOperations {
    provider: &'static str,
    native_kind: CloudImageNativeKind,
    orchestrator: Arc<dyn CloudOrchestrator + Send + Sync>,
    mapper: ProviderCloudImageOperationMapper,
}

impl CloudOrchestratorImageOperations {
    pub fn new(orchestrator: Arc<dyn CloudOrchestrator + Send + Sync>) -> Result<Self> {
        let provider = orchestrator.cloud_id();
        let native_kind = cloud_image_native_kind_for_provider(provider).ok_or_else(|| {
            anyhow::anyhow!(
                "cloud provider '{provider}' has no production cloud image operations adapter"
            )
        })?;
        Ok(Self {
            provider,
            native_kind,
            orchestrator,
            mapper: ProviderCloudImageOperationMapper,
        })
    }

    fn artifact(
        &self,
        reference: String,
        target_name: String,
        primary_region: String,
        digest: Option<String>,
    ) -> CloudImageArtifact {
        let mut metadata = std::collections::BTreeMap::from([
            ("name".to_string(), target_name.clone()),
            ("region".to_string(), primary_region.clone()),
        ]);
        if let Some(digest) = digest {
            metadata.insert("digest".to_string(), digest);
        }
        CloudImageArtifact {
            kind: StartingPointArtifactKind::CloudVmImage,
            provider_native_ref: ProviderNativeArtifactRef {
                provider: self.provider.to_string(),
                reference: reference.clone(),
                metadata,
            },
            native_kind: self.native_kind,
            primary_region: primary_region.clone(),
            replicas: vec![CloudImageReplicaStatus {
                region: primary_region.clone(),
                state: CloudImageReplicaState::Available,
                provider_native_id: Some(reference.clone()),
                message: None,
            }],
            provider_native_ids: std::collections::BTreeMap::from([(primary_region, reference)]),
            cost: Default::default(),
            size_bytes: None,
            created_at: None,
        }
    }
}

#[async_trait::async_trait]
impl CloudImageOperations for CloudOrchestratorImageOperations {
    async fn check_quota(&self, _request: &CloudImageCreateRequest) -> Result<CloudImageQuota> {
        Ok(CloudImageQuota::default())
    }

    async fn create_image(&self, intent: &CloudImageIntent) -> Result<CloudImageCreateResult> {
        let operation = self
            .mapper
            .map_create_image(&cloud_vm_create_mapping_request(&intent.request))
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        let request = operation.request();
        if request.replica_regions.is_empty() {
            match &request.source {
                ProviderImageSource::VmId(vm_id) => {
                    let image_id = self
                        .orchestrator
                        .finalize_as_image(vm_id, &request.image_name)
                        .map_err(|err| anyhow::anyhow!("{err}"))?;
                    let digest = self.orchestrator.image_digest(&image_id).ok();
                    let artifact = self.artifact(
                        image_id,
                        request.image_name.clone(),
                        request.region.clone(),
                        digest,
                    );
                    return Ok(CloudImageCreateResult::Ready(Box::new(artifact)));
                }
                ProviderImageSource::NativeReference(native_id) => {
                    let resolve_request = CloudImageResolveRequest {
                        provider: intent.request.provider.clone(),
                        target_name: request.image_name.clone(),
                        primary_region: request.region.clone(),
                        reference: Some(ProviderNativeArtifactRef {
                            provider: intent.request.provider.clone(),
                            reference: native_id.clone(),
                            metadata: std::collections::BTreeMap::from([
                                ("name".to_string(), request.image_name.clone()),
                                ("region".to_string(), request.region.clone()),
                            ]),
                        }),
                    };
                    if let Some(artifact) = self.resolve_image(&resolve_request).await? {
                        return Ok(CloudImageCreateResult::Ready(Box::new(artifact)));
                    }
                    bail!(
                        "provider {} could not resolve existing cloud image reference '{}'",
                        self.provider,
                        native_id
                    );
                }
                ProviderImageSource::Url { .. }
                | ProviderImageSource::VolumeSnapshotId(_)
                | ProviderImageSource::ContainerDiskPullSpec(_) => {}
            }
        }
        bail!(
            "provider {} cloud image create operation '{}' is not wired to a live API for source {:?}",
            self.provider,
            request.operation,
            request.source
        )
    }

    async fn resolve_image(
        &self,
        request: &CloudImageResolveRequest,
    ) -> Result<Option<CloudImageArtifact>> {
        let operation = self
            .mapper
            .map_resolve_image(&cloud_vm_resolve_mapping_request(request))
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        let provider_request = operation.request();
        let lookup = match &provider_request.lookup {
            ProviderImageLookup::ByName(name)
            | ProviderImageLookup::ByNativeId(name)
            | ProviderImageLookup::ByFamily(name) => name,
        };
        match self.orchestrator.image_digest(lookup) {
            Ok(digest) => {
                let reference = request
                    .reference
                    .as_ref()
                    .map(|reference| reference.reference.clone())
                    .unwrap_or_else(|| lookup.clone());
                Ok(Some(self.artifact(
                    reference,
                    request.target_name.clone(),
                    request.primary_region.clone(),
                    Some(digest),
                )))
            }
            Err(ah_vm::VmError::NotFound(_)) => Ok(None),
            Err(err) => Err(anyhow::anyhow!("{err}")),
        }
    }

    async fn wait_operation(&self, operation_handle: &str) -> Result<CloudImageOperationStatus> {
        bail!(
            "provider {} cloud image async operation wait is not wired for handle '{}'",
            self.provider,
            operation_handle
        )
    }

    async fn delete_image(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<CloudImageDeleteOutcome> {
        let delete_request = self
            .mapper
            .map_delete_image(&cloud_vm_delete_mapping_request(reference))
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        match self.orchestrator.delete_image_in_region(
            &delete_request.request().native_id,
            delete_request.request().region.as_deref(),
        ) {
            Ok(()) => Ok(CloudImageDeleteOutcome { deleted: true }),
            Err(ah_vm::VmError::NotFound(_)) => Ok(CloudImageDeleteOutcome { deleted: false }),
            Err(err) => Err(anyhow::anyhow!("{err}")),
        }
    }
}

impl ProviderCloudImageOperations for CloudOrchestratorImageOperations {
    fn provider(&self) -> &str {
        self.provider
    }
}

fn cloud_image_native_kind_for_provider(provider: &str) -> Option<CloudImageNativeKind> {
    match provider {
        "aws-ec2" => Some(CloudImageNativeKind::AwsAmi),
        "gcp-compute" => Some(CloudImageNativeKind::GcpCustomImage),
        "azure-vm" | "azure-managed-image" => Some(CloudImageNativeKind::AzureManagedImage),
        "hetzner-cloud" => Some(CloudImageNativeKind::HetznerSnapshot),
        "digitalocean" => Some(CloudImageNativeKind::DigitalOceanCustomImage),
        _ => None,
    }
}

pub fn default_provider_cloud_image_operations() -> Vec<Arc<dyn ProviderCloudImageOperations>> {
    let mut operations: Vec<Arc<dyn ProviderCloudImageOperations>> = Vec::new();

    match AwsEc2Orchestrator::from_default_chain() {
        Ok(orchestrator) => {
            match CloudOrchestratorImageOperations::new(async_safe_cloud_orchestrator(orchestrator))
            {
                Ok(adapter) => operations.push(Arc::new(adapter)),
                Err(err) => warn!("AWS cloud image GC adapter unavailable: {err:#}"),
            }
        }
        Err(err) => debug!("AWS cloud image GC adapter not configured: {err}"),
    }

    if let Ok(project) =
        std::env::var("GOOGLE_CLOUD_PROJECT").or_else(|_| std::env::var("GCP_PROJECT"))
    {
        let bearer_token = std::env::var("GOOGLE_OAUTH_ACCESS_TOKEN")
            .ok()
            .or_else(|| std::env::var("GCP_BEARER_TOKEN").ok())
            .filter(|token| !token.is_empty());
        let endpoint_override = std::env::var("GCP_COMPUTE_ENDPOINT")
            .ok()
            .filter(|endpoint| !endpoint.is_empty());
        if bearer_token.is_some() {
            let zone = std::env::var("GCP_ZONE").unwrap_or_else(|_| "us-central1-a".to_string());
            let mut config = GcpComputeConfig::new(project, zone);
            config.bearer_token = bearer_token;
            config.endpoint_override = endpoint_override;
            match GcpComputeOrchestrator::new(config) {
                Ok(orchestrator) => match CloudOrchestratorImageOperations::new(
                    async_safe_cloud_orchestrator(orchestrator),
                ) {
                    Ok(adapter) => operations.push(Arc::new(adapter)),
                    Err(err) => warn!("GCP cloud image GC adapter unavailable: {err:#}"),
                },
                Err(err) => warn!("GCP cloud image GC adapter unavailable: {err}"),
            }
        } else {
            debug!(
                "GCP cloud image GC adapter not configured: GOOGLE_OAUTH_ACCESS_TOKEN or GCP_BEARER_TOKEN not set"
            );
        }
    } else {
        debug!(
            "GCP cloud image GC adapter not configured: GOOGLE_CLOUD_PROJECT or GCP_PROJECT not set"
        );
    }

    let azure_subscription = std::env::var("AZURE_SUBSCRIPTION_ID")
        .ok()
        .filter(|subscription| !subscription.is_empty());
    let azure_token = std::env::var("AZURE_ACCESS_TOKEN").ok().filter(|token| !token.is_empty());
    match (azure_subscription, azure_token) {
        (Some(subscription_id), Some(token)) => {
            let resource_group =
                std::env::var("AZURE_RESOURCE_GROUP").unwrap_or_else(|_| "ah-rg".to_string());
            let location = std::env::var("AZURE_LOCATION").unwrap_or_else(|_| "eastus".to_string());
            let endpoint_override =
                std::env::var("AZURE_ENDPOINT").ok().filter(|endpoint| !endpoint.is_empty());
            let mut config = AzureVmConfig::new(subscription_id, resource_group, location);
            config.endpoint_override = endpoint_override;
            config.bearer_token = Some(token);
            match AzureVmOrchestrator::new(config) {
                Ok(orchestrator) => match CloudOrchestratorImageOperations::new(
                    async_safe_cloud_orchestrator(orchestrator),
                ) {
                    Ok(adapter) => operations.push(Arc::new(adapter)),
                    Err(err) => warn!("Azure managed image GC adapter unavailable: {err:#}"),
                },
                Err(err) => warn!("Azure managed image GC adapter unavailable: {err}"),
            }
        }
        _ => debug!(
            "Azure managed image GC adapter not configured: AZURE_SUBSCRIPTION_ID and AZURE_ACCESS_TOKEN must be set"
        ),
    }

    match std::env::var("HCLOUD_TOKEN").ok().filter(|token| !token.is_empty()) {
        Some(token) => {
            let location = std::env::var("HCLOUD_LOCATION").unwrap_or_else(|_| "fsn1".to_string());
            let orchestrator =
                match std::env::var("HCLOUD_ENDPOINT").ok().filter(|endpoint| !endpoint.is_empty())
                {
                    Some(endpoint) => {
                        HetznerCloudOrchestrator::with_endpoint(token, location, endpoint)
                    }
                    None => HetznerCloudOrchestrator::new(token, location),
                };
            match CloudOrchestratorImageOperations::new(async_safe_cloud_orchestrator(orchestrator))
            {
                Ok(adapter) => operations.push(Arc::new(adapter)),
                Err(err) => warn!("Hetzner Cloud image GC adapter unavailable: {err:#}"),
            }
        }
        None => debug!("Hetzner Cloud image GC adapter not configured: HCLOUD_TOKEN not set"),
    }

    match std::env::var("DIGITALOCEAN_TOKEN").ok().filter(|token| !token.is_empty()) {
        Some(token) => {
            let region = std::env::var("DO_REGION").unwrap_or_else(|_| "nyc3".to_string());
            let orchestrator = match std::env::var("DO_ENDPOINT")
                .ok()
                .filter(|endpoint| !endpoint.is_empty())
            {
                Some(endpoint) => DigitalOceanOrchestrator::with_endpoint(token, region, endpoint),
                None => DigitalOceanOrchestrator::new(token, region),
            };
            match CloudOrchestratorImageOperations::new(async_safe_cloud_orchestrator(orchestrator))
            {
                Ok(adapter) => operations.push(Arc::new(adapter)),
                Err(err) => warn!("DigitalOcean image GC adapter unavailable: {err:#}"),
            }
        }
        None => debug!("DigitalOcean image GC adapter not configured: DIGITALOCEAN_TOKEN not set"),
    }

    operations
}

/// Production cloud image GC and restart reconciliation backend.
pub struct CloudImageGcBackend<S> {
    store: S,
    operations: Vec<Arc<dyn ProviderCloudImageOperations>>,
    orphan_policy: CloudImageOrphanPolicy,
    max_reconcile_intents: usize,
}

impl<S> CloudImageGcBackend<S> {
    pub fn new(store: S, operations: Vec<Arc<dyn ProviderCloudImageOperations>>) -> Self {
        Self {
            store,
            operations,
            orphan_policy: CloudImageOrphanPolicy::Delete,
            max_reconcile_intents: 100,
        }
    }

    pub fn with_orphan_policy(mut self, orphan_policy: CloudImageOrphanPolicy) -> Self {
        self.orphan_policy = orphan_policy;
        self
    }

    pub fn with_max_reconcile_intents(mut self, max_reconcile_intents: usize) -> Self {
        self.max_reconcile_intents = max_reconcile_intents.max(1);
        self
    }

    pub fn configured_provider_count(&self) -> usize {
        self.operations.len()
    }

    fn operation_for(&self, provider: &str) -> Option<&dyn ProviderCloudImageOperations> {
        self.operations
            .iter()
            .find(|operation| operation.provider() == provider)
            .map(|operation| operation.as_ref())
    }
}

#[async_trait::async_trait]
impl<S> ImageGcBackend for CloudImageGcBackend<S>
where
    S: CloudImageIntentStore,
{
    async fn reconcile(
        &self,
        active_refs: &[ProviderNativeArtifactRef],
        dry_run: bool,
    ) -> Result<ImageGcReconcileOutcome> {
        if dry_run {
            return Ok(ImageGcReconcileOutcome::default());
        }

        let mut outcome = ImageGcReconcileOutcome::default();
        let intents = self.store.list_unfinished_intents().await?;
        for mut intent in intents.into_iter().take(self.max_reconcile_intents) {
            let provider = intent.request.provider.clone();
            let operations = self.operation_for(&provider).ok_or_else(|| {
                anyhow::anyhow!(
                    "no provider-native cloud image operations configured for unfinished intent '{}' (provider '{}')",
                    intent.logical_artifact_id,
                    provider
                )
            })?;
            reconcile_cloud_image_intent(
                &self.store,
                operations,
                active_refs,
                self.orphan_policy,
                &mut intent,
                &mut outcome,
            )
            .await?;
        }
        Ok(outcome)
    }

    async fn delete_artifact(
        &self,
        artifact: &StartingPointArtifact,
        _reason: &str,
        dry_run: bool,
    ) -> Result<ImageGcDeleteOutcome> {
        if artifact.kind == StartingPointArtifactKind::FilesystemSnapshot {
            return Ok(ImageGcDeleteOutcome::default());
        }
        if artifact.kind != StartingPointArtifactKind::CloudVmImage {
            bail!(
                "cloud image GC backend cannot delete {} artifact '{}' (provider '{}')",
                artifact.kind.as_str(),
                artifact.id,
                artifact.provider_native_artifact_ref.provider,
            );
        }

        let provider = &artifact.provider_native_artifact_ref.provider;
        if dry_run {
            return Ok(ImageGcDeleteOutcome::default());
        }

        let operations = self.operation_for(provider).ok_or_else(|| {
            anyhow::anyhow!(
                "no provider-native cloud image operations configured for cloud artifact '{}' (provider '{}', reference '{}')",
                artifact.id,
                provider,
                artifact.provider_native_artifact_ref.reference,
            )
        })?;

        let deleted =
            delete_cloud_artifact_refs(operations, artifact).await.with_context(|| {
                format!(
                    "delete cloud image reference '{}:{}'",
                    artifact.provider_native_artifact_ref.provider,
                    artifact.provider_native_artifact_ref.reference,
                )
            })?;

        Ok(ImageGcDeleteOutcome {
            deleted,
            reclaimed_actual_size_bytes: deleted.then_some(()).and(artifact.actual_size_bytes),
            reclaimed_logical_size_bytes: deleted.then_some(()).and(artifact.logical_size_bytes),
            reclaimed_cloud_storage_cost_micros: deleted.then_some(()).and(
                artifact
                    .cloud_storage_cost
                    .as_ref()
                    .and_then(|cost| cost.estimated_monthly_storage_cost_micros),
            ),
        })
    }
}

/// Production image GC backend that routes local and cloud artifacts to their
/// provider-native operation surfaces.
pub struct ProductionImageGcBackend<S> {
    local: LocalImageGcBackend,
    cloud: CloudImageGcBackend<S>,
}

impl<S> ProductionImageGcBackend<S> {
    pub fn new(local: LocalImageGcBackend, cloud: CloudImageGcBackend<S>) -> Self {
        Self { local, cloud }
    }

    pub fn configured_cloud_provider_count(&self) -> usize {
        self.cloud.configured_provider_count()
    }
}

impl ProductionImageGcBackend<SqliteCloudImageIntentStore> {
    pub fn with_default_backends(db: &Database, tenant: &TenantContext) -> Result<Self> {
        Ok(Self::new(
            LocalImageGcBackend::with_default_local_adapters()?,
            CloudImageGcBackend::new(
                SqliteCloudImageIntentStore::new(db, tenant),
                default_provider_cloud_image_operations(),
            ),
        ))
    }

    pub async fn with_default_backends_async(
        db: &Database,
        tenant: &TenantContext,
    ) -> Result<Self> {
        let db = db.clone();
        let tenant = tenant.clone();
        tokio::task::spawn_blocking(move || Self::with_default_backends(&db, &tenant))
            .await
            .context("constructing production image GC backend on blocking worker")?
    }
}

#[async_trait::async_trait]
impl<S> ImageGcBackend for ProductionImageGcBackend<S>
where
    S: CloudImageIntentStore,
{
    async fn reconcile(
        &self,
        active_refs: &[ProviderNativeArtifactRef],
        dry_run: bool,
    ) -> Result<ImageGcReconcileOutcome> {
        let mut outcome = self.local.reconcile(active_refs, dry_run).await?;
        merge_reconcile_outcome(
            &mut outcome,
            self.cloud.reconcile(active_refs, dry_run).await?,
        );
        Ok(outcome)
    }

    async fn delete_artifact(
        &self,
        artifact: &StartingPointArtifact,
        reason: &str,
        dry_run: bool,
    ) -> Result<ImageGcDeleteOutcome> {
        match artifact.kind {
            StartingPointArtifactKind::FilesystemSnapshot => Ok(ImageGcDeleteOutcome::default()),
            StartingPointArtifactKind::CloudVmImage => {
                self.cloud.delete_artifact(artifact, reason, dry_run).await
            }
            StartingPointArtifactKind::OciImage | StartingPointArtifactKind::LocalVmImage => {
                self.local.delete_artifact(artifact, reason, dry_run).await
            }
        }
    }
}

fn merge_reconcile_outcome(into: &mut ImageGcReconcileOutcome, other: ImageGcReconcileOutcome) {
    into.adopted_in_flight_builds += other.adopted_in_flight_builds;
    into.deleted_orphaned_cloud_images += other.deleted_orphaned_cloud_images;
    into.stale_locks_removed += other.stale_locks_removed;
    into.partial_finalizations_removed += other.partial_finalizations_removed;
    into.stale_create_intents_removed += other.stale_create_intents_removed;
    if let Some(cost) = other.reclaimed_cloud_storage_cost_micros {
        into.reclaimed_cloud_storage_cost_micros =
            Some(into.reclaimed_cloud_storage_cost_micros.unwrap_or(0) + cost);
    }
}

async fn reconcile_cloud_image_intent<S>(
    store: &S,
    operations: &dyn ProviderCloudImageOperations,
    active_refs: &[ProviderNativeArtifactRef],
    orphan_policy: CloudImageOrphanPolicy,
    intent: &mut CloudImageIntent,
    outcome: &mut ImageGcReconcileOutcome,
) -> Result<()>
where
    S: CloudImageIntentStore,
{
    if let Some(handle) = intent.operation_handle.clone() {
        match operations.wait_operation(&handle).await? {
            CloudImageOperationStatus::InProgress => return Ok(()),
            CloudImageOperationStatus::Failed(message) => {
                intent.status = CloudImageIntentStatus::Failed;
                intent.last_error = Some(message);
                intent.updated_at = chrono::Utc::now();
                store.put_intent(intent.clone()).await?;
                return Ok(());
            }
            CloudImageOperationStatus::Ready(artifact) => {
                return reconcile_resolved_cloud_image(
                    store,
                    operations,
                    active_refs,
                    orphan_policy,
                    intent,
                    *artifact,
                    outcome,
                )
                .await;
            }
        }
    }

    let request = CloudImageResolveRequest {
        provider: intent.request.provider.clone(),
        target_name: intent.request.target_name.clone(),
        primary_region: intent.request.primary_region.clone(),
        reference: intent.artifact.as_ref().map(|artifact| artifact.provider_native_ref.clone()),
    };
    if let Some(artifact) = operations.resolve_image(&request).await? {
        reconcile_resolved_cloud_image(
            store,
            operations,
            active_refs,
            orphan_policy,
            intent,
            artifact,
            outcome,
        )
        .await?;
    }
    Ok(())
}

async fn reconcile_resolved_cloud_image<S>(
    store: &S,
    operations: &dyn ProviderCloudImageOperations,
    active_refs: &[ProviderNativeArtifactRef],
    orphan_policy: CloudImageOrphanPolicy,
    intent: &mut CloudImageIntent,
    artifact: CloudImageArtifact,
    outcome: &mut ImageGcReconcileOutcome,
) -> Result<()>
where
    S: CloudImageIntentStore,
{
    if active_refs.iter().any(|reference| {
        reference.provider == artifact.provider_native_ref.provider
            && reference.reference == artifact.provider_native_ref.reference
    }) || orphan_policy == CloudImageOrphanPolicy::Adopt
    {
        intent.status = CloudImageIntentStatus::Ready;
        intent.operation_handle = None;
        intent.artifact = Some(artifact);
        intent.last_error = None;
        intent.updated_at = chrono::Utc::now();
        store.put_intent(intent.clone()).await?;
        outcome.adopted_in_flight_builds += 1;
        return Ok(());
    }

    let deleted = delete_cloud_artifact_refs_from_cloud_artifact(operations, &artifact).await?;
    intent.status = CloudImageIntentStatus::Deleted;
    intent.artifact = Some(artifact);
    intent.updated_at = chrono::Utc::now();
    store.put_intent(intent.clone()).await?;
    if deleted {
        outcome.deleted_orphaned_cloud_images += 1;
    }
    Ok(())
}

async fn delete_cloud_artifact_refs(
    operations: &dyn ProviderCloudImageOperations,
    artifact: &StartingPointArtifact,
) -> Result<bool> {
    let mut deleted = false;
    for replica_ref in replica_refs_from_starting_point_artifact(artifact)? {
        deleted |= operations.delete_image(&replica_ref).await?.deleted;
    }
    deleted |= operations.delete_image(&artifact.provider_native_artifact_ref).await?.deleted;
    Ok(deleted)
}

async fn delete_cloud_artifact_refs_from_cloud_artifact(
    operations: &dyn ProviderCloudImageOperations,
    artifact: &CloudImageArtifact,
) -> Result<bool> {
    let mut deleted = false;
    for replica_ref in replica_refs_from_cloud_image_artifact(artifact)? {
        deleted |= operations.delete_image(&replica_ref).await?.deleted;
    }
    deleted |= operations.delete_image(&artifact.provider_native_ref).await?.deleted;
    Ok(deleted)
}

fn replica_refs_from_starting_point_artifact(
    artifact: &StartingPointArtifact,
) -> Result<Vec<ProviderNativeArtifactRef>> {
    let replicas =
        decode_cloud_image_replicas_metadata(&artifact.provider_native_artifact_ref.metadata)?;
    replica_refs(
        &artifact.provider_native_artifact_ref.provider,
        &artifact.provider_native_artifact_ref.reference,
        &artifact.provider_native_artifact_ref.metadata,
        replicas,
    )
}

fn replica_refs_from_cloud_image_artifact(
    artifact: &CloudImageArtifact,
) -> Result<Vec<ProviderNativeArtifactRef>> {
    replica_refs(
        &artifact.provider_native_ref.provider,
        &artifact.provider_native_ref.reference,
        &artifact.provider_native_ref.metadata,
        artifact.replicas.clone(),
    )
}

fn replica_refs(
    provider: &str,
    primary_reference: &str,
    primary_metadata: &std::collections::BTreeMap<String, String>,
    replicas: Vec<ah_starting_point::CloudImageReplicaStatus>,
) -> Result<Vec<ProviderNativeArtifactRef>> {
    let mut refs = Vec::new();
    for replica in replicas {
        let Some(native_id) = replica.provider_native_id else {
            if matches!(
                replica.state,
                ah_starting_point::CloudImageReplicaState::Available
                    | ah_starting_point::CloudImageReplicaState::Replicating
            ) {
                bail!(
                    "cloud image replica in region '{}' is {:?} but has no provider-native id",
                    replica.region,
                    replica.state
                );
            }
            continue;
        };
        if native_id == primary_reference {
            continue;
        }
        let mut metadata = primary_metadata.clone();
        metadata.insert("region".to_string(), replica.region);
        refs.push(ProviderNativeArtifactRef {
            provider: provider.to_string(),
            reference: native_id,
            metadata,
        });
    }
    Ok(refs)
}

/// Provider-native image reconciliation result.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ImageGcReconcileOutcome {
    pub adopted_in_flight_builds: u64,
    pub deleted_orphaned_cloud_images: u64,
    pub stale_locks_removed: u64,
    pub partial_finalizations_removed: u64,
    pub stale_create_intents_removed: u64,
    pub reclaimed_cloud_storage_cost_micros: Option<u64>,
}

/// Provider-native image delete result.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ImageGcDeleteOutcome {
    pub deleted: bool,
    pub reclaimed_actual_size_bytes: Option<u64>,
    pub reclaimed_logical_size_bytes: Option<u64>,
    pub reclaimed_cloud_storage_cost_micros: Option<u64>,
}

// ---------------------------------------------------------------------------
// GC configuration
// ---------------------------------------------------------------------------

/// Configuration for the garbage collection process.
///
/// All thresholds have reasonable defaults that can be overridden via CLI flags.
#[derive(Debug, Clone)]
pub struct GcConfig {
    /// How long to keep tombstoned records before purging (days).
    pub tombstone_retention_days: u32,
    /// Remove starting points older than this many days.
    pub max_age_days: u32,
    /// Total cache size threshold (bytes) to trigger LRU eviction.
    pub eviction_threshold_bytes: u64,
    /// Per-repository size quota (bytes).
    pub per_repo_quota_bytes: u64,
    /// List of known repository URLs for orphan detection.
    /// If empty, orphan detection is skipped.
    pub known_repos: Vec<String>,
    /// If true, report what would be done without making changes.
    pub dry_run: bool,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            tombstone_retention_days: DEFAULT_TOMBSTONE_RETENTION_DAYS,
            max_age_days: DEFAULT_MAX_AGE_DAYS,
            eviction_threshold_bytes: DEFAULT_EVICTION_THRESHOLD_BYTES,
            per_repo_quota_bytes: DEFAULT_PER_REPO_QUOTA_BYTES,
            known_repos: Vec::new(),
            dry_run: false,
        }
    }
}

// ---------------------------------------------------------------------------
// GC result types
// ---------------------------------------------------------------------------

/// A single entry in the GC report describing one affected starting point.
#[derive(Debug, Clone, Serialize)]
pub struct GcEntry {
    /// Starting point ID.
    pub id: String,
    /// Repository URL associated with this starting point.
    pub repo_url: String,
    /// Disk usage in bytes of this starting point.
    pub disk_usage_bytes: i64,
    /// Human-readable reason why this entry was affected.
    pub reason: String,
}

/// The complete result of a GC run, broken down by category.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GcResult {
    /// Records tombstoned during reconciliation sweep (missing snapshots).
    pub tombstoned_missing_snapshots: Vec<GcEntry>,
    /// Tombstoned records purged (past retention period).
    pub purged_tombstones: u64,
    /// Orphaned starting points removed (repo no longer exists).
    pub removed_orphaned: Vec<GcEntry>,
    /// Stale starting points removed (older than max-age).
    pub removed_stale: Vec<GcEntry>,
    /// Corrupted/incomplete starting points removed.
    pub removed_corrupted: Vec<GcEntry>,
    /// LRU-evicted starting points (cache exceeded eviction-threshold).
    pub evicted_lru: Vec<GcEntry>,
    /// Per-repo quota evictions.
    pub evicted_per_repo_quota: Vec<GcEntry>,
    /// Total space reclaimed in bytes.
    pub total_space_reclaimed_bytes: i64,
    /// Starting points that were skipped because they are in use.
    pub skipped_in_use: Vec<String>,
    /// Starting points skipped because their artifact retention class is protected.
    pub skipped_protected: Vec<String>,
    /// Provider-native image artifacts deleted alongside stale DB records.
    pub deleted_image_artifacts: Vec<GcEntry>,
    /// Reconciliation and stale-local-artifact cleanup performed by image backends.
    pub image_reconcile: ImageGcReconcileOutcome,
    /// Total actual provider storage bytes reclaimed from image backends.
    pub total_actual_image_bytes_reclaimed: u64,
    /// Total logical provider image bytes reclaimed from image backends.
    pub total_logical_image_bytes_reclaimed: u64,
    /// Estimated monthly cloud storage cost reclaimed in micros, where known.
    pub total_cloud_storage_cost_reclaimed_micros: Option<u64>,
}

/// Records made unavailable by earlier phases in the current GC run.
///
/// Normal runs persist each phase's removals before the next phase lists the
/// store. Dry runs cannot mutate the store, so this state preserves the same
/// phase-to-phase view and prevents one record from being reported multiple
/// times as if each removal independently reclaimed its storage.
#[derive(Debug, Default)]
struct GcRunState {
    unavailable_record_ids: HashSet<String>,
}

impl GcRunState {
    fn retain_available(&self, records: &mut Vec<StartingPointRecord>) {
        records.retain(|record| !self.unavailable_record_ids.contains(&record.id));
    }

    fn mark_unavailable(&mut self, record: &StartingPointRecord) {
        self.unavailable_record_ids.insert(record.id.clone());
    }
}

// ---------------------------------------------------------------------------
// CLI argument types
// ---------------------------------------------------------------------------

/// Garbage collection commands.
#[derive(Debug, Clone, Args)]
pub struct GcArgs {
    #[command(subcommand)]
    pub command: GcCommands,
}

/// Available GC subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum GcCommands {
    /// Garbage-collect the starting-points cache
    #[command(name = "starting-points")]
    StartingPoints(GcStartingPointsArgs),
    /// Inspect or remove AH-created ZFS temporary snapshots and clones
    #[command(name = "zfs-snapshots")]
    ZfsSnapshots(GcZfsSnapshotsArgs),
    /// Unified provider-aware GC over non-ZFS local resource providers.
    ///
    /// Inventories AH-owned resources (FSKit attachments, FUSE mounts, and
    /// devcontainers), **previews by default**, destroys children before
    /// parents, and applies a creation-time age guard. ZFS requires additional
    /// lease and exact clone/origin authority, so use `ah gc zfs-snapshots` for
    /// that substrate.
    #[command(name = "resources")]
    Resources(GcResourcesArgs),
    /// Terminate cloud-vm sandbox-job instances past their `ah-expires-at`.
    ///
    /// The independent expiry reaper of the `cloud-vm` substrate
    /// (Direct-Sandbox-Launch.md § Independent expiry reaper). Stateless: it
    /// needs only cloud credentials, never the ledger, the lease DB or a
    /// running server, so a timer running it bounds every instance's life even
    /// when all Agent Harbor state is gone. **Previews by default.** Exits 0
    /// when no expired instance remains, 3 otherwise.
    #[command(name = "cloud-vms")]
    CloudVms(GcCloudVmsArgs),
    /// Report toolchain caches held inside AH-managed agent homes.
    ///
    /// Measures `.cache` and the other tool-cache directories under
    /// `$AH_HOME/agents/<agent>/` and prints what a user would run to reclaim
    /// them. Report only: it deletes nothing.
    #[command(name = "agent-home-caches")]
    AgentHomeCaches(agent_home_caches::GcAgentHomeCachesArgs),
}

/// Arguments for `ah gc cloud-vms`.
#[derive(Debug, Clone, Args)]
pub struct GcCloudVmsArgs {
    /// Cloud orchestrator id; defaults to `$AH_SANDBOX_CLOUD_VM_ORCHESTRATOR`.
    #[arg(long)]
    pub orchestrator: Option<String>,

    /// Deployment id (`ah-owner` tag); defaults to `$AH_DEPLOYMENT_ID`.
    #[arg(long)]
    pub deployment_id: Option<String>,

    /// Only instances more than this many seconds past `ah-expires-at`.
    #[arg(long, default_value_t = 300)]
    pub grace_seconds: u64,

    /// Actually terminate. Without it the command only reports.
    #[arg(long)]
    pub apply: bool,

    /// Output a machine-readable report.
    #[arg(long)]
    pub json: bool,
}

impl GcCloudVmsArgs {
    /// Run the expiry reaper.
    pub async fn run(&self) -> Result<()> {
        use crate::sandbox_jobs_cloud_vm as cloud_vm;
        let orchestrator = self
            .orchestrator
            .clone()
            .or_else(|| std::env::var(cloud_vm::ENV_ORCHESTRATOR).ok())
            .filter(|s| !s.is_empty())
            .context(
                "no orchestrator: pass --orchestrator or set AH_SANDBOX_CLOUD_VM_ORCHESTRATOR",
            )?;
        let deployment_id =
            self.deployment_id.clone().unwrap_or_else(cloud_vm::deployment_id_from_env);
        let orch = tokio::task::spawn_blocking(move || {
            crate::agent::cloud_vm_session_launcher::resolve_cloud_orchestrator(&orchestrator)
        })
        .await??;
        let report = cloud_vm::reap_expired(
            orch,
            &deployment_id,
            std::time::Duration::from_secs(self.grace_seconds),
            self.apply,
        )
        .await?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!(
                "inspected {} instance(s) of deployment {deployment_id}; {} past expiry{}",
                report.inspected,
                report.expired.len(),
                if self.apply {
                    ""
                } else {
                    " (preview; --apply terminates)"
                }
            );
            for e in &report.expired {
                println!(
                    "  {} job={} overdue={}s {}",
                    e.vm_id,
                    e.job_id.as_deref().unwrap_or("-"),
                    e.overdue_seconds,
                    match (&e.error, e.terminated) {
                        (Some(err), _) => format!("terminate FAILED: {err}"),
                        (None, true) => "terminated".to_string(),
                        (None, false) => "would terminate".to_string(),
                    }
                );
            }
        }
        if !report.clean() {
            std::process::exit(3);
        }
        Ok(())
    }
}

/// Arguments for `ah gc resources` (the non-ZFS provider-aware sweep).
#[derive(Debug, Clone, Args)]
pub struct GcResourcesArgs {
    /// Actually destroy matching resources. Without this flag the command is a
    /// preview (dry run) — nothing is destroyed.
    #[arg(long)]
    pub apply: bool,

    /// Only destroy resources at least this many hours old. Resources newer than
    /// this (or with an unknown creation time) are protected even under --apply.
    #[arg(long, default_value_t = DEFAULT_ZFS_GC_MIN_AGE_HOURS)]
    pub min_age_hours: u32,

    /// Output a machine-readable report.
    #[arg(long)]
    pub json: bool,
}

impl GcResourcesArgs {
    /// Execute the provider sweep against this host's non-ZFS local providers.
    pub async fn run(&self) -> Result<()> {
        let deployment_id =
            std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| DEFAULT_AH_DEPLOYMENT_ID.into());
        let providers = local_resource_providers();
        let min_age = std::time::Duration::from_secs(u64::from(self.min_age_hours) * 3600);
        let report = gc_providers(
            &providers,
            &deployment_id,
            min_age,
            std::time::SystemTime::now(),
            self.apply,
        )
        .await
        .context("unified provider GC failed")?;

        if self.json {
            let entries: Vec<_> = report
                .entries
                .iter()
                .map(|e| {
                    serde_json::json!({
                        "provider": e.provider.as_tag(),
                        "identity": e.identity,
                        "resource_kind": e.resource_kind,
                        "disposition": match &e.disposition {
                            GcDisposition::Delete => "delete",
                            GcDisposition::ProtectedTooNew { .. } => "protected_too_new",
                            GcDisposition::ProtectedUnknownAge => "protected_unknown_age",
                        },
                        "destroyed": e.destroyed,
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "applied": report.applied,
                    "to_delete": report.to_delete(),
                    "protected": report.protected(),
                    "entries": entries,
                }))?
            );
        } else if report.entries.is_empty() {
            println!("No AH-owned resources found.");
        } else {
            let mode = if report.applied {
                "Reclaimed"
            } else {
                "Preview (dry run)"
            };
            println!("{mode}: {} resource(s) inventoried", report.entries.len());
            for e in &report.entries {
                let verb = match &e.disposition {
                    GcDisposition::Delete if report.applied && e.destroyed => "destroyed",
                    GcDisposition::Delete => "would delete",
                    GcDisposition::ProtectedTooNew { .. } => "protected (too new)",
                    GcDisposition::ProtectedUnknownAge => "protected (age unknown)",
                };
                println!(
                    "  [{}] {} ({}) — {verb}",
                    e.provider.as_tag(),
                    e.identity,
                    e.resource_kind
                );
            }
            if !report.applied {
                println!("\nRe-run with --apply to destroy the deletable resources.");
            }
        }
        Ok(())
    }
}

/// Arguments for `ah gc starting-points`.
#[derive(Debug, Clone, Args)]
pub struct GcStartingPointsArgs {
    /// How long to keep tombstoned records before purging (days)
    #[arg(long, default_value_t = DEFAULT_TOMBSTONE_RETENTION_DAYS)]
    pub tombstone_retention: u32,

    /// Remove starting points older than this many days
    #[arg(long, default_value_t = DEFAULT_MAX_AGE_DAYS)]
    pub max_age: u32,

    /// Total cache size threshold (bytes) to trigger LRU eviction
    #[arg(long, default_value_t = DEFAULT_EVICTION_THRESHOLD_BYTES)]
    pub eviction_threshold: u64,

    /// Per-repository size quota (bytes)
    #[arg(long, default_value_t = DEFAULT_PER_REPO_QUOTA_BYTES)]
    pub per_repo_quota: u64,

    /// Show what would be removed without actually removing
    #[arg(long)]
    pub dry_run: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Known repository URLs; starting points for repos not in this list are
    /// considered orphaned. Comma-separated. If not provided, orphan detection
    /// is skipped.
    #[arg(long, value_delimiter = ',')]
    pub known_repos: Option<Vec<String>>,
}

/// Arguments for `ah gc zfs-snapshots`.
#[derive(Debug, Clone, Args)]
pub struct GcZfsSnapshotsArgs {
    /// Actually destroy matching resources. Without this flag the command is a dry run.
    ///
    /// Destructive mode still honors `--min-age-hours`; resources that are too
    /// recent or have missing/unparseable creation times are reported as
    /// protected instead of being destroyed.
    #[arg(long)]
    pub apply: bool,

    /// Also include retained ZFS SnapshotRef snapshots.
    ///
    /// These may be legitimate time-travel snapshots when recorded in the AH
    /// database, so retained snapshots require explicit operator intent. This
    /// flag is not name-based: `ah:lifecycle=retained-snapshot` is authority.
    #[arg(long)]
    pub include_session_snapshots: bool,

    /// Also select branch workspaces: `ah:lifecycle=ephemeral-workspace`
    /// clones and their origin snapshots. Without it they are never selected,
    /// whatever their lease or age: nothing on them tells a finished
    /// session's workspace from a persistent branch with unsaved work
    /// (`specs/Task-Resource-Management.md`, "Leases alone never destroy a
    /// branch"). With it, a branch this host's branch catalog still records is
    /// kept, and if the catalog cannot be read every branch workspace is kept.
    #[arg(long)]
    pub include_branch_clones: bool,

    /// Only destroy resources at least this many hours old. Use 0 for immediate cleanup.
    #[arg(long, default_value_t = DEFAULT_ZFS_GC_MIN_AGE_HOURS)]
    pub min_age_hours: u32,

    /// Restrict matching resources to this ZFS dataset prefix. Repeatable.
    #[arg(long = "dataset-prefix")]
    pub dataset_prefixes: Vec<String>,

    /// Output a machine-readable report.
    #[arg(long)]
    pub json: bool,
}

impl GcArgs {
    /// Dispatch to the appropriate GC subcommand using the default database.
    pub async fn run(self) -> Result<()> {
        match self.command {
            GcCommands::StartingPoints(args) => args.run().await,
            GcCommands::ZfsSnapshots(args) => args.run().await,
            GcCommands::Resources(args) => args.run().await,
            GcCommands::CloudVms(args) => args.run().await,
            GcCommands::AgentHomeCaches(args) => args.run().await,
        }
    }
}

impl GcStartingPointsArgs {
    /// Execute GC against the default (on-disk) database.
    pub async fn run(&self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        self.run_with_db(&db).await
    }

    /// Execute GC against the given database.
    ///
    /// This is the main entry point for testing: callers can pass an in-memory
    /// database populated with fixture data and custom verifier/checker
    /// implementations.
    pub async fn run_with_db(&self, db: &Database) -> Result<()> {
        let verifier = ProviderSnapshotVerifier;
        let tenant = TenantContext::default();
        let checker = SandboxJobsInUseChecker::new(
            SessionStoreInUseChecker::for_host(
                db,
                &tenant,
                ah_local_db::Database::default_daemon_path().ok().as_deref(),
            ),
            &crate::sandbox_jobs::daemon_sandbox_ledger_dir(),
        );
        let image_backend =
            ProductionImageGcBackend::with_default_backends_async(db, &tenant).await?;
        self.run_with_db_and_deps(db, &verifier, &checker, &image_backend).await
    }

    /// Execute GC with full dependency injection for testability.
    ///
    /// Accepts the database, a snapshot verifier, and an in-use checker so
    /// that tests can control exactly which snapshots are "missing" and which
    /// starting points are "in use".
    pub async fn run_with_db_and_deps(
        &self,
        db: &Database,
        verifier: &dyn SnapshotVerifier,
        checker: &dyn InUseChecker,
        image_backend: &dyn ImageGcBackend,
    ) -> Result<()> {
        let config = GcConfig {
            tombstone_retention_days: self.tombstone_retention,
            max_age_days: self.max_age,
            eviction_threshold_bytes: self.eviction_threshold,
            per_repo_quota_bytes: self.per_repo_quota,
            known_repos: self.known_repos.clone().unwrap_or_default(),
            dry_run: self.dry_run,
        };

        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);

        let result =
            run_gc_with_image_backend(&store, &config, verifier, checker, image_backend).await?;

        if self.json {
            let output = format_gc_json(&result)?;
            println!("{output}");
        } else {
            let output = format_gc_text(&result, self.dry_run);
            print!("{output}");
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ZFS temporary snapshot/clone GC
// ---------------------------------------------------------------------------

const AH_ZFS_TEMP_MOUNT_ROOT: &str = "/tmp/ah-zfs-clones";

/// The daemon's temporary mount root. Tests get a per-process directory so an
/// apply run against a fake dataset list never sweeps the host's real root.
fn zfs_temp_mount_root() -> PathBuf {
    #[cfg(test)]
    {
        std::env::temp_dir().join(format!("ah-zfs-clones-gc-tests-{}", std::process::id()))
    }
    #[cfg(not(test))]
    PathBuf::from(AH_ZFS_TEMP_MOUNT_ROOT)
}
const DEFAULT_ZFS_GC_MIN_AGE_HOURS: u32 = 24;
const DEFAULT_AH_DEPLOYMENT_ID: &str = "ah-local";

/// The lease id AH stamps on both members of a workspace closure for
/// `ah:branch=<branch>`: `zfs-workspace:<branch>` (`ZfsProvider`'s workspace
/// token, `crates/ah-fs-snapshots/src/zfs.rs`).
const ZFS_WORKSPACE_LEASE_PREFIX: &str = "zfs-workspace:";

trait ZfsGcCommandRunner {
    fn zfs_list(&self, resource_type: &str) -> Result<String>;
    fn zfs_get_authority(&self, name: &str) -> std::result::Result<String, String>;
    /// The snapshot's dependent clones, from its native `clones` property:
    /// ZFS's own record, whatever the inventory's dataset prefixes listed.
    fn zfs_snapshot_clones(&self, name: &str) -> std::result::Result<Vec<String>, String>;
    fn zfs_run(&self, args: &[&str]) -> std::result::Result<(), String>;
}

/// Parse `zfs get -H -o value clones <snapshot>`: a comma-separated list of
/// clone datasets, or `-`/empty when the snapshot has none.
fn parse_zfs_clones_value(output: &str) -> Vec<String> {
    let value = output.trim();
    if value.is_empty() || value == "-" {
        return Vec::new();
    }
    value
        .split(',')
        .map(str::trim)
        .filter(|clone| !clone.is_empty())
        .map(str::to_string)
        .collect()
}

#[derive(Default)]
struct SystemZfsGcCommandRunner {
    #[cfg(test)]
    force_non_root_for_tests: bool,
}

#[derive(Clone, Copy)]
enum ZfsCommandStdout {
    Piped,
    Null,
}

impl SystemZfsGcCommandRunner {
    // Only called from the `#[cfg(unix)] #[test]` sudo-fallback tests below
    // (the Windows tests do not fake ZFS via a shebang wrapper).
    #[cfg(all(test, unix))]
    fn non_root_for_tests() -> Self {
        Self {
            force_non_root_for_tests: true,
        }
    }

    fn should_try_sudo_fallback(&self) -> bool {
        #[cfg(test)]
        if self.force_non_root_for_tests {
            return true;
        }

        #[cfg(unix)]
        {
            // SAFETY: `geteuid` is a thread-safe libc query.
            unsafe { libc::geteuid() != 0 }
        }

        #[cfg(not(unix))]
        {
            false
        }
    }

    fn run_zfs_command(
        &self,
        args: &[&str],
        stdout: ZfsCommandStdout,
    ) -> std::result::Result<Output, String> {
        if !self.should_try_sudo_fallback() {
            return run_zfs_gc_process("zfs", args, stdout);
        }

        let direct_error = match run_zfs_gc_process("zfs", args, stdout) {
            Ok(output) => return Ok(output),
            Err(error) => error,
        };

        let mut sudo_args: Vec<String> = Vec::with_capacity(args.len() + 2);
        sudo_args.push("-n".to_string());
        sudo_args.push("zfs".to_string());
        sudo_args.extend(args.iter().map(|arg| (*arg).to_string()));
        let sudo_arg_refs: Vec<&str> = sudo_args.iter().map(String::as_str).collect();

        run_zfs_gc_process("sudo", &sudo_arg_refs, stdout)
            .map_err(|sudo_error| format!("{direct_error}; sudo fallback failed: {sudo_error}"))
    }
}

fn run_zfs_gc_process(
    program: &str,
    args: &[&str],
    stdout: ZfsCommandStdout,
) -> std::result::Result<Output, String> {
    let stdout = match stdout {
        ZfsCommandStdout::Piped => Stdio::piped(),
        ZfsCommandStdout::Null => Stdio::null(),
    };
    let output = std::process::Command::new(program)
        .args(args)
        .stdout(stdout)
        .stderr(Stdio::piped())
        .reliable_output()
        .map_err(|err| format!("failed to invoke {program} {}: {err}", args.join(" ")))?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(format!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

impl ZfsGcCommandRunner for SystemZfsGcCommandRunner {
    fn zfs_list(&self, resource_type: &str) -> Result<String> {
        let output = self
            .run_zfs_command(
                &[
                    "list",
                    "-H",
                    "-p",
                    "-t",
                    resource_type,
                    "-o",
                    "name,used,creation",
                ],
                ZfsCommandStdout::Piped,
            )
            .map_err(|err| {
                anyhow::anyhow!("zfs list failed for {resource_type} resources: {err}")
            })?;
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    fn zfs_get_authority(&self, name: &str) -> std::result::Result<String, String> {
        let output = self.run_zfs_command(
            &[
                "get",
                "-H",
                "-p",
                "-o",
                "property,value,source",
                "ah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle,origin,creation",
                name,
            ],
            ZfsCommandStdout::Piped,
        )?;
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    fn zfs_snapshot_clones(&self, name: &str) -> std::result::Result<Vec<String>, String> {
        let output = self.run_zfs_command(
            &["get", "-H", "-p", "-o", "value", "clones", name],
            ZfsCommandStdout::Piped,
        )?;
        Ok(parse_zfs_clones_value(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }

    fn zfs_run(&self, args: &[&str]) -> std::result::Result<(), String> {
        // Every mutation this runner performs (`destroy`, `unmount`) names its
        // target last. Under the test harness, refuse one outside the ZFS test
        // pool before running `zfs` or `sudo`.
        if let (Some(operation), Some(target)) = (args.first(), args.last()) {
            ah_domain_types::test_harness::check_zfs_mutation_under_test(
                operation,
                &[target],
                None,
            )?;
        }
        self.run_zfs_command(args, ZfsCommandStdout::Null).map(|_| ())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ZfsGcResourceKind {
    Clone,
    Snapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZfsGcResource {
    pub kind: ZfsGcResourceKind,
    pub name: String,
    pub used: Option<String>,
    pub creation: Option<String>,
    pub creation_epoch: Option<i64>,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_expires_epoch: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authority_error: Option<String>,
    /// An `ephemeral-workspace` origin snapshot whose clone is gone, selected
    /// as a standalone candidate (see [`orphaned_origin_refusal`]). Before it
    /// is reported or destroyed, its own `clones` property must be empty.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub orphaned_origin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZfsGcProtectedResource {
    pub resource: ZfsGcResource,
    pub protection: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZfsGcError {
    pub operation: String,
    pub resource: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ZfsGcReport {
    pub dry_run: bool,
    pub include_session_snapshots: bool,
    pub include_branch_clones: bool,
    pub min_age_hours: u32,
    pub dataset_prefixes: Vec<String>,
    pub candidates: Vec<ZfsGcResource>,
    pub protected: Vec<ZfsGcProtectedResource>,
    pub destroyed: Vec<ZfsGcResource>,
    /// Empty mount-point directories reclaimed because their clone dataset no
    /// longer exists (leftovers of destroys that bypassed directory cleanup).
    pub reclaimed_mountpoints: Vec<PathBuf>,
    /// How resources were destroyed (`--apply` only): through the snapshots
    /// daemon, or directly when none was reachable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destroy_path: Option<String>,
    pub errors: Vec<ZfsGcError>,
}

impl GcZfsSnapshotsArgs {
    /// Run the GC. A run in which any selected resource could not be revalidated
    /// or destroyed **fails** (non-zero exit) after printing its full report:
    /// a cleanup that destroyed nothing must not look like one that succeeded
    /// (`specs/CLI/gc.md` § "ah gc zfs-snapshots").
    pub async fn run(&self) -> Result<()> {
        let runner = SystemZfsGcCommandRunner::default();
        // A dry run destroys nothing, so it needs no daemon.
        let destroyer: Box<dyn ZfsGcDestroyer + '_> = if self.apply {
            default_zfs_gc_destroyer(&runner)
        } else {
            Box::new(DirectZfsGcDestroyer { runner: &runner })
        };
        let recorded = if self.include_branch_clones {
            recorded_branches().await
        } else {
            RecordedBranches::Unread
        };
        let report = run_zfs_snapshot_gc_with(self, &runner, destroyer.as_ref(), &recorded)?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", format_zfs_gc_text(&report));
        }
        zfs_gc_outcome(&report)
    }
}

/// `Err` when the report holds any error, naming how many of the selected
/// resources were destroyed and how many failed.
fn zfs_gc_outcome(report: &ZfsGcReport) -> Result<()> {
    if report.errors.is_empty() {
        return Ok(());
    }
    bail!(
        "ah gc zfs-snapshots failed: {} destroyed, {} failed (see the errors above)",
        report.destroyed.len(),
        report.errors.len()
    )
}

/// Destroys one selected resource. Clones are destroyed before snapshots by
/// the caller; the destroyer only performs the mutation.
trait ZfsGcDestroyer {
    /// How resources are destroyed, for the report.
    fn describe(&self) -> String;
    fn destroy_clone(&self, clone: &ZfsGcResource) -> std::result::Result<(), String>;
    fn destroy_snapshot(&self, snapshot: &ZfsGcResource) -> std::result::Result<(), String>;
}

/// Destruction through the snapshots daemon's exact operations: the daemon
/// that created a resource (as root) destroys it, after re-checking its
/// locally-set `ah:` identity under its mutation fence. This is what lets an
/// unprivileged user collect what Agent Harbor created, without `sudo`.
#[cfg(unix)]
struct DaemonZfsGcDestroyer {
    client: ah_fs_snapshots_daemon::client::DaemonClient,
}

#[cfg(unix)]
impl DaemonZfsGcDestroyer {
    fn policy(
        resource: &ZfsGcResource,
    ) -> std::result::Result<ah_fs_snapshots_daemon::types::ZfsExactResourcePolicy, String> {
        let field = |value: &Option<String>, what: &str| {
            value
                .clone()
                .ok_or_else(|| format!("selected resource lost its {what}; refusing mutation"))
        };
        Ok(ah_fs_snapshots_daemon::types::ZfsExactResourcePolicy {
            owner: field(&resource.owner, "ah:owner")?.into_bytes(),
            branch: field(&resource.branch, "ah:branch")?.into_bytes(),
            lease_id: field(&resource.lease_id, "ah:lease-id")?.into_bytes(),
            lifecycle: field(&resource.lifecycle, "ah:lifecycle")?.into_bytes(),
        })
    }
}

#[cfg(unix)]
impl ZfsGcDestroyer for DaemonZfsGcDestroyer {
    fn describe(&self) -> String {
        format!("snapshots daemon at {}", self.client.socket_path())
    }

    fn destroy_clone(&self, clone: &ZfsGcResource) -> std::result::Result<(), String> {
        let policy = Self::policy(clone)?;
        // Best effort, as the direct path: the exact delete refuses a busy
        // clone either way, and says why.
        let _ = self.client.unmount_zfs_exact(&clone.name, policy.clone());
        self.client
            .delete_zfs_exact(&clone.name, policy)
            .map_err(|error| format!("snapshots daemon refused to destroy it: {error}"))
    }

    fn destroy_snapshot(&self, snapshot: &ZfsGcResource) -> std::result::Result<(), String> {
        self.client
            .delete_zfs_exact(&snapshot.name, Self::policy(snapshot)?)
            .map_err(|error| format!("snapshots daemon refused to destroy it: {error}"))
    }
}

/// The fallback when no snapshots daemon is reachable: `zfs` directly, then
/// `sudo -n zfs` for an unprivileged user. Under the test harness it refuses a
/// dataset outside the ZFS test pool before running anything.
struct DirectZfsGcDestroyer<'a> {
    runner: &'a dyn ZfsGcCommandRunner,
}

impl ZfsGcDestroyer for DirectZfsGcDestroyer<'_> {
    fn describe(&self) -> String {
        "direct `zfs destroy` (no snapshots daemon reachable)".to_string()
    }

    fn destroy_clone(&self, clone: &ZfsGcResource) -> std::result::Result<(), String> {
        let _ = self.runner.zfs_run(&["unmount", &clone.name]);
        self.runner.zfs_run(&["destroy", &clone.name])
    }

    fn destroy_snapshot(&self, snapshot: &ZfsGcResource) -> std::result::Result<(), String> {
        self.runner.zfs_run(&["destroy", &snapshot.name])
    }
}

/// The snapshots daemon when one answers at the resolved socket (the same
/// resolution every other ZFS operation uses), the direct path otherwise.
fn default_zfs_gc_destroyer<'a>(
    runner: &'a dyn ZfsGcCommandRunner,
) -> Box<dyn ZfsGcDestroyer + 'a> {
    #[cfg(unix)]
    {
        let client = ah_fs_snapshots_daemon::client::DaemonClient::new();
        if client.socket_exists() && client.ping().is_ok() {
            return Box::new(DaemonZfsGcDestroyer { client });
        }
        warn!(
            socket = client.socket_path(),
            "no snapshots daemon answers; ah gc zfs-snapshots falls back to direct zfs destroy"
        );
    }
    Box::new(DirectZfsGcDestroyer { runner })
}

/// What the invoking user's branch catalog (the one `ah branch list` reads)
/// says of its branches, for `--include-branch-clones`: a branch workspace is
/// selected only when the catalog records its branch as deleted (`ah branch
/// rm` ran) and not live, the owner's affirmative decision. A branch the
/// catalog does not know (another user's, a session's) is kept, and so is
/// every one when the catalog is [`RecordedBranches::Unread`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedBranches {
    Unread,
    Read {
        live: std::collections::HashSet<String>,
        deleted: std::collections::HashSet<String>,
    },
    /// A catalog whose owner deleted every branch (tests): the tests of the
    /// lease, ownership and closure rules run beneath the catalog's decision.
    #[cfg(test)]
    EveryBranchDeleted,
}

/// The invoking user's catalog, read with [`recorded_branches_at`]. A run as
/// root reads none: root's own catalog is not the one that records the
/// branches the snapshots daemon created for users.
async fn recorded_branches() -> RecordedBranches {
    if nix::unistd::geteuid().is_root() {
        tracing::warn!(
            "ah gc zfs-snapshots: running as root, which owns no user's branch catalog; \
             keeping every branch workspace"
        );
        return RecordedBranches::Unread;
    }
    match ah_local_db::Database::default_daemon_path() {
        Ok(path) => recorded_branches_at(&path).await,
        Err(error) => {
            tracing::warn!(%error, "ah gc zfs-snapshots: no branch catalog path; keeping every branch workspace");
            RecordedBranches::Unread
        }
    }
}

/// The branch catalog in the daemon database at `path`, opened read-only and
/// never created or migrated: a missing file, a missing table or a schema this
/// build cannot read is [`RecordedBranches::Unread`]. Opening it the way the
/// daemon does would create and migrate an empty database for a user (or
/// root) that has none, whose empty catalog would then look like a catalog
/// that records no branch.
async fn recorded_branches_at(path: &std::path::Path) -> RecordedBranches {
    let read = async {
        let pool = ah_local_db::connection::open_sqlite_read_only(path).await?;
        let catalog = ah_local_db::BranchWorkspaceStore::new(&pool);
        let ids = |rows: Vec<ah_local_db::BranchWorkspace>| {
            rows.into_iter().map(|workspace| workspace.branch_id).collect()
        };
        let live = ids(catalog.list_live().await?);
        let deleted = ids(catalog.list_deleted().await?);
        pool.close().await;
        anyhow::Ok(RecordedBranches::Read { live, deleted })
    };
    match read.await {
        Ok(recorded) => recorded,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "ah gc zfs-snapshots: could not read the branch catalog; keeping every branch workspace"
            );
            RecordedBranches::Unread
        }
    }
}

/// [`run_zfs_snapshot_gc_with`] destroying through `runner` directly, with a
/// branch catalog whose owner deleted every branch.
#[cfg(test)]
fn run_zfs_snapshot_gc(
    args: &GcZfsSnapshotsArgs,
    runner: &dyn ZfsGcCommandRunner,
) -> Result<ZfsGcReport> {
    run_zfs_snapshot_gc_with(
        args,
        runner,
        &DirectZfsGcDestroyer { runner },
        &RecordedBranches::EveryBranchDeleted,
    )
}

fn run_zfs_snapshot_gc_with(
    args: &GcZfsSnapshotsArgs,
    runner: &dyn ZfsGcCommandRunner,
    destroyer: &dyn ZfsGcDestroyer,
    recorded_branches: &RecordedBranches,
) -> Result<ZfsGcReport> {
    let resources = collect_zfs_gc_candidates(args, runner)?;
    let deployment_id =
        std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| DEFAULT_AH_DEPLOYMENT_ID.into());
    let (candidates, mut protected) = partition_zfs_gc_resources(
        resources,
        args.min_age_hours,
        chrono::Utc::now(),
        &deployment_id,
        args.include_session_snapshots,
        args.include_branch_clones.then_some(recorded_branches),
    )?;
    let candidates = confirm_orphaned_origins_have_no_clones(candidates, &mut protected, runner);

    let mut report = ZfsGcReport {
        dry_run: !args.apply,
        include_session_snapshots: args.include_session_snapshots,
        include_branch_clones: args.include_branch_clones,
        min_age_hours: args.min_age_hours,
        dataset_prefixes: args.dataset_prefixes.clone(),
        candidates,
        protected,
        destroyed: Vec::new(),
        reclaimed_mountpoints: Vec::new(),
        destroy_path: None,
        errors: Vec::new(),
    };

    if report.dry_run {
        return Ok(report);
    }
    report.destroy_path = Some(destroyer.describe());

    let clones: Vec<ZfsGcResource> = report
        .candidates
        .iter()
        .filter(|candidate| candidate.kind == ZfsGcResourceKind::Clone)
        .cloned()
        .collect();
    let snapshots: Vec<ZfsGcResource> = report
        .candidates
        .iter()
        .filter(|candidate| candidate.kind == ZfsGcResourceKind::Snapshot)
        .cloned()
        .collect();
    let mut failed_closures = std::collections::HashSet::new();

    for clone in clones {
        if let Err(message) = revalidate_zfs_gc_candidate(&clone, runner) {
            if let Some(lease_id) = &clone.lease_id {
                failed_closures.insert(lease_id.clone());
            }
            report.errors.push(ZfsGcError {
                operation: "revalidate-clone".to_string(),
                resource: clone.name,
                message,
            });
            continue;
        }
        match destroyer.destroy_clone(&clone) {
            Ok(()) => {
                remove_zfs_temp_mountpoint(&clone.name);
                report.destroyed.push(clone);
            }
            Err(message) => {
                if let Some(lease_id) = &clone.lease_id {
                    failed_closures.insert(lease_id.clone());
                }
                report.errors.push(ZfsGcError {
                    operation: "destroy-clone".to_string(),
                    resource: clone.name,
                    message,
                });
            }
        }
    }

    for snapshot in snapshots {
        if snapshot.lifecycle.as_deref() == Some("ephemeral-workspace")
            && snapshot
                .lease_id
                .as_ref()
                .is_some_and(|lease_id| failed_closures.contains(lease_id))
        {
            report.errors.push(ZfsGcError {
                operation: "destroy-snapshot".to_string(),
                resource: snapshot.name,
                message: "origin retained because exact clone deletion failed".to_string(),
            });
            continue;
        }
        if let Err(message) = revalidate_zfs_gc_candidate(&snapshot, runner) {
            report.errors.push(ZfsGcError {
                operation: "revalidate-snapshot".to_string(),
                resource: snapshot.name,
                message,
            });
            continue;
        }
        // An orphaned origin is checked again right before its destroy: a
        // clone made from it since the report would make it a live origin.
        // (`zfs destroy` without `-R` refuses one with dependent clones too;
        // this keeps the refusal ours and explicit.)
        if snapshot.orphaned_origin {
            if let Some(message) = orphaned_origin_clone_refusal(&snapshot.name, runner) {
                report.errors.push(ZfsGcError {
                    operation: "revalidate-snapshot".to_string(),
                    resource: snapshot.name,
                    message,
                });
                continue;
            }
        }
        match destroyer.destroy_snapshot(&snapshot) {
            Ok(()) => report.destroyed.push(snapshot),
            Err(message) => report.errors.push(ZfsGcError {
                operation: "destroy-snapshot".to_string(),
                resource: snapshot.name,
                message,
            }),
        }
    }

    report.reclaimed_mountpoints = sweep_orphaned_temporary_zfs_mountpoints(runner);

    Ok(report)
}

fn revalidate_zfs_gc_candidate(
    candidate: &ZfsGcResource,
    runner: &dyn ZfsGcCommandRunner,
) -> std::result::Result<(), String> {
    let current = runner
        .zfs_get_authority(&candidate.name)
        .map_err(|error| format!("failed final ZFS authority check: {error}"))
        .and_then(|output| parse_zfs_gc_authority(&output, &candidate.name))?;
    let expected = ZfsGcAuthority {
        owner: candidate
            .owner
            .clone()
            .ok_or_else(|| "selected candidate lost expected owner metadata".to_string())?,
        branch: candidate
            .branch
            .clone()
            .ok_or_else(|| "selected candidate lost expected branch metadata".to_string())?,
        lease_id: candidate
            .lease_id
            .clone()
            .ok_or_else(|| "selected candidate lost expected lease metadata".to_string())?,
        lease_expires_epoch: candidate
            .lease_expires_epoch
            .ok_or_else(|| "selected candidate lost expected lease expiry".to_string())?,
        lifecycle: candidate
            .lifecycle
            .clone()
            .ok_or_else(|| "selected candidate lost expected lifecycle".to_string())?,
        origin: candidate.origin.clone(),
        creation_epoch: candidate
            .creation_epoch
            .ok_or_else(|| "selected candidate lost expected creation evidence".to_string())?,
    };
    if current != expected {
        return Err(format!(
            "ZFS authority changed after candidate selection for {}; refusing mutation",
            candidate.name
        ));
    }
    Ok(())
}

fn partition_zfs_gc_resources(
    resources: Vec<ZfsGcResource>,
    min_age_hours: u32,
    now: chrono::DateTime<chrono::Utc>,
    deployment_id: &str,
    include_retained_snapshots: bool,
    branch_workspaces: Option<&RecordedBranches>,
) -> Result<(Vec<ZfsGcResource>, Vec<ZfsGcProtectedResource>)> {
    let cutoff = if min_age_hours == 0 {
        None
    } else {
        Some(
            now.checked_sub_signed(chrono::Duration::hours(i64::from(min_age_hours)))
                .with_context(|| format!("--min-age-hours {min_age_hours} is too large"))?,
        )
    };

    let mut eligible = std::collections::HashSet::new();
    let mut protected = Vec::new();

    for (index, resource) in resources.iter().enumerate() {
        if let Some(protection) = resource.authority_error.clone() {
            protected.push(ZfsGcProtectedResource {
                resource: resource.clone(),
                protection,
            });
            continue;
        }
        if resource.owner.as_deref() != Some(deployment_id) {
            protected.push(ZfsGcProtectedResource {
                protection: match resource.owner.as_deref() {
                    Some(owner) => format!("owned by deployment {owner:?}, not {deployment_id:?}"),
                    None => {
                        "missing ah:owner; ZFS names alone are never ownership proof".to_string()
                    }
                },
                resource: resource.clone(),
            });
            continue;
        }
        match resource.lifecycle.clone() {
            // A branch workspace (`specs/Task-Resource-Management.md`, "Leases
            // alone never destroy a branch"): a finished session's and a
            // persistent branch's look the same here, and the latter may hold
            // unsaved work, so an expired lease never selects one on its own.
            // On 2026-12-09/10 the hourly reaper destroyed live branches'
            // clones this way after a power event left their lanes without
            // their branch (no one renewed the leases).
            Some(lifecycle) if lifecycle == "ephemeral-workspace" => {
                let kept = match branch_workspaces {
                    None => Some(
                        "branch workspace; a lease alone never selects one (pass \
                         --include-branch-clones to consider it)"
                            .to_string(),
                    ),
                    Some(RecordedBranches::Unread) => Some(
                        "branch workspace; the invoking user's branch catalog could not be read"
                            .to_string(),
                    ),
                    #[cfg(test)]
                    Some(RecordedBranches::EveryBranchDeleted) => None,
                    Some(RecordedBranches::Read { live, deleted }) => {
                        match resource.branch.as_deref() {
                            Some(branch) if live.contains(branch) => Some(
                                "branch workspace of a branch the invoking user's catalog \
                                 records live; `ah branch rm` removes it"
                                    .to_string(),
                            ),
                            Some(branch) if deleted.contains(branch) => None,
                            _ => Some(
                                "branch workspace the invoking user's catalog does not record \
                                 as deleted (another user's branch, or a session's)"
                                    .to_string(),
                            ),
                        }
                    }
                };
                if let Some(protection) = kept {
                    protected.push(ZfsGcProtectedResource {
                        resource: resource.clone(),
                        protection,
                    });
                    continue;
                }
            }
            Some(lifecycle)
                if lifecycle == "retained-snapshot"
                    && resource.kind == ZfsGcResourceKind::Snapshot
                    && include_retained_snapshots =>
            {
                // Explicitly requested retained SnapshotRef cleanup. It still
                // must satisfy all ownership, lease, and age checks below.
            }
            Some(lifecycle) if lifecycle == "retained-snapshot" => {
                protected.push(ZfsGcProtectedResource {
                    resource: resource.clone(),
                    protection:
                        "retained SnapshotRef; pass --include-session-snapshots to include it"
                            .to_string(),
                });
                continue;
            }
            Some(value) => {
                protected.push(ZfsGcProtectedResource {
                    resource: resource.clone(),
                    protection: format!("unknown ah:lifecycle value {value:?}; refusing deletion"),
                });
                continue;
            }
            None => {
                protected.push(ZfsGcProtectedResource {
                    resource: resource.clone(),
                    protection: "missing ah:lifecycle; refusing name-only recovery".to_string(),
                });
                continue;
            }
        }
        if resource.branch.as_deref().is_none_or(str::is_empty)
            || resource.lease_id.as_deref().is_none_or(str::is_empty)
            || resource.lease_expires_epoch.is_none_or(|expiry| expiry <= 0)
        {
            protected.push(ZfsGcProtectedResource {
                resource: resource.clone(),
                protection: "incomplete AH lease metadata; refusing name-only recovery".to_string(),
            });
            continue;
        }
        if resource.lease_expires_epoch.is_some_and(|expiry| expiry > now.timestamp()) {
            protected.push(ZfsGcProtectedResource {
                resource: resource.clone(),
                protection: "active AH lease has not expired".to_string(),
            });
            continue;
        }
        match zfs_resource_creation_time(resource) {
            Some(creation) if cutoff.is_none_or(|cutoff| creation <= cutoff) => {
                eligible.insert(index);
            }
            Some(creation) => protected.push(ZfsGcProtectedResource {
                resource: resource.clone(),
                protection: format!(
                    "creation time {} is newer than --min-age-hours {}",
                    creation.to_rfc3339(),
                    min_age_hours
                ),
            }),
            None => {
                let protection = match resource.creation.as_deref() {
                    Some(raw) => format!("creation time {raw:?} is non-positive or unparseable"),
                    None => "creation time is missing".to_string(),
                };
                protected.push(ZfsGcProtectedResource {
                    resource: resource.clone(),
                    protection,
                });
            }
        }
    }

    // Ephemeral resources are deletable only as an exact one-clone/one-origin
    // closure. A protected or absent counterpart protects the other member as
    // well; no name or lease-id grouping can fill a missing relation.
    let all_clones: Vec<(usize, &ZfsGcResource)> = resources
        .iter()
        .enumerate()
        .filter(|(_, resource)| resource.kind == ZfsGcResourceKind::Clone)
        .collect();
    let mut candidates = Vec::new();
    for (index, resource) in resources.iter().enumerate() {
        if !eligible.contains(&index) {
            continue;
        }
        if resource.lifecycle.as_deref() == Some("retained-snapshot") {
            candidates.push(resource.clone());
            continue;
        }
        // Pair against every observed clone, including protected/foreign/active
        // members. Otherwise one eligible clone could be deleted from a mixed
        // or ambiguous closure before the protected sibling prevents origin
        // deletion.
        let clones_for_snapshot: Vec<(usize, &ZfsGcResource)> = all_clones
            .iter()
            .filter(|(_, clone)| clone.origin.as_deref() == Some(resource.name.as_str()))
            .copied()
            .collect();
        let counterpart = match resource.kind {
            ZfsGcResourceKind::Clone => resource.origin.as_deref().and_then(|origin| {
                resources.iter().enumerate().find(|(_, candidate)| {
                    candidate.kind == ZfsGcResourceKind::Snapshot && candidate.name == origin
                })
            }),
            ZfsGcResourceKind::Snapshot if clones_for_snapshot.len() == 1 => {
                clones_for_snapshot.first().copied()
            }
            ZfsGcResourceKind::Snapshot => None,
        };
        let exact_pair = counterpart.is_some_and(|(other_index, other)| {
            let unique_relation = match resource.kind {
                ZfsGcResourceKind::Clone => {
                    all_clones.iter().filter(|(_, clone)| clone.origin == resource.origin).count()
                        == 1
                }
                ZfsGcResourceKind::Snapshot => clones_for_snapshot.len() == 1,
            };
            eligible.contains(&other_index)
                && resource.owner == other.owner
                && resource.branch == other.branch
                && resource.lease_id == other.lease_id
                && resource.lease_expires_epoch == other.lease_expires_epoch
                && resource.lifecycle.as_deref() == Some("ephemeral-workspace")
                && other.lifecycle.as_deref() == Some("ephemeral-workspace")
                && unique_relation
        });
        if exact_pair {
            candidates.push(resource.clone());
        } else if resource.kind == ZfsGcResourceKind::Snapshot && clones_for_snapshot.is_empty() {
            // An eligible ephemeral origin whose clone is gone: the closure
            // lost its clone (a teardown that destroyed the clone and then
            // failed, a crash between the two destroys), so nothing can ever
            // use the snapshot again and only it is left to reap.
            match orphaned_origin_refusal(resource) {
                None => candidates.push(ZfsGcResource {
                    reason: "orphaned ephemeral origin snapshot; its clone no longer exists"
                        .to_string(),
                    orphaned_origin: true,
                    ..resource.clone()
                }),
                Some(protection) => protected.push(ZfsGcProtectedResource {
                    resource: resource.clone(),
                    protection,
                }),
            }
        } else {
            protected.push(ZfsGcProtectedResource {
                resource: resource.clone(),
                protection: "incomplete or mixed ephemeral closure; exact clone origin and identity are required"
                    .to_string(),
            });
        }
    }
    let mut names = std::collections::HashSet::new();
    if candidates.iter().any(|candidate| !names.insert(candidate.name.clone())) {
        bail!("duplicate ZFS resource appeared across inventory types");
    }
    candidates.sort_by(|a, b| {
        zfs_kind_sort_key(a.kind)
            .cmp(&zfs_kind_sort_key(b.kind))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok((candidates, protected))
}

/// Why an eligible `ephemeral-workspace` snapshot that no observed clone
/// names may NOT be reaped alone, or `None` when it may.
///
/// The caller has already established everything an exact pair needs of each
/// member: the local deployment owner, all locally-set AH properties, the
/// `ephemeral-workspace` lifecycle, an expired lease, valid creation evidence
/// and the age gate. Without a clone to pair with, the snapshot must in
/// addition be AH's own private origin for its branch, by both of the names AH
/// planned for it before creating it: the snapshot name
/// `<dataset>@ah_snapshot_<ah:branch>` and the lease id
/// `zfs-workspace:<ah:branch>`. A snapshot with AH properties under any other
/// name — a starting point, a hand-made or copied-property snapshot — stays
/// protected. Its dependent clones are then checked against ZFS's own
/// `clones` property ([`confirm_orphaned_origins_have_no_clones`]).
fn orphaned_origin_refusal(resource: &ZfsGcResource) -> Option<String> {
    let branch = resource.branch.as_deref().unwrap_or_default();
    if zfs_snapshot_owning_branch(&resource.name).as_deref() != Some(branch) {
        return Some(format!(
            "ephemeral snapshot with no clone is not named as the origin AH plans for branch \
             {branch:?} (<dataset>@ah_snapshot_{branch}); refusing"
        ));
    }
    let expected_lease = format!("{ZFS_WORKSPACE_LEASE_PREFIX}{branch}");
    if resource.lease_id.as_deref() != Some(expected_lease.as_str()) {
        return Some(format!(
            "ephemeral snapshot with no clone does not carry its branch's workspace lease \
             {expected_lease:?}; refusing"
        ));
    }
    None
}

/// Why `snapshot` must not be destroyed as an orphaned origin right now: it
/// has dependent clones (wherever they live — the inventory may have been
/// narrowed by `--dataset-prefix`), or they could not be read.
fn orphaned_origin_clone_refusal(
    snapshot: &str,
    runner: &dyn ZfsGcCommandRunner,
) -> Option<String> {
    match runner.zfs_snapshot_clones(snapshot) {
        Ok(clones) if clones.is_empty() => None,
        Ok(clones) => Some(format!(
            "origin snapshot still has dependent clones {clones:?}; refusing"
        )),
        Err(error) => Some(format!(
            "dependent clones of the origin snapshot could not be read: {error}"
        )),
    }
}

/// Move every orphaned-origin candidate that ZFS reports clones for (or whose
/// clones cannot be read) from `candidates` to `protected`, so a dry run
/// reports exactly what `--apply` would destroy.
fn confirm_orphaned_origins_have_no_clones(
    candidates: Vec<ZfsGcResource>,
    protected: &mut Vec<ZfsGcProtectedResource>,
    runner: &dyn ZfsGcCommandRunner,
) -> Vec<ZfsGcResource> {
    candidates
        .into_iter()
        .filter_map(|candidate| {
            if !candidate.orphaned_origin {
                return Some(candidate);
            }
            match orphaned_origin_clone_refusal(&candidate.name, runner) {
                None => Some(candidate),
                Some(protection) => {
                    protected.push(ZfsGcProtectedResource {
                        resource: candidate,
                        protection,
                    });
                    None
                }
            }
        })
        .collect()
}

fn zfs_resource_creation_time(resource: &ZfsGcResource) -> Option<chrono::DateTime<chrono::Utc>> {
    let timestamp = resource.creation_epoch?;
    if timestamp <= 0 {
        return None;
    }
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0)
}

fn collect_zfs_gc_candidates(
    args: &GcZfsSnapshotsArgs,
    runner: &dyn ZfsGcCommandRunner,
) -> Result<Vec<ZfsGcResource>> {
    let mut candidates = Vec::new();

    for entry in parse_zfs_list_output(&runner.zfs_list("filesystem")?)? {
        if !matches_dataset_prefix(&entry.name, &args.dataset_prefixes) {
            continue;
        }
        let authority = runner
            .zfs_get_authority(&entry.name)
            .map_err(|error| format!("failed to inspect local ZFS authority: {error}"))
            .and_then(|output| parse_zfs_gc_authority(&output, &entry.name))
            .and_then(|authority| {
                if entry.creation_epoch == Some(authority.creation_epoch) {
                    Ok(authority)
                } else {
                    Err(format!(
                        "creation evidence from list and exact property query differs on {}",
                        entry.name
                    ))
                }
            });
        let (owner, branch, lease_id, lease_expires_epoch, lifecycle, origin, authority_error) =
            match authority {
                Ok(authority) => (
                    Some(authority.owner),
                    Some(authority.branch),
                    Some(authority.lease_id),
                    Some(authority.lease_expires_epoch),
                    Some(authority.lifecycle),
                    authority.origin,
                    None,
                ),
                Err(error) => (None, None, None, None, None, None, Some(error)),
            };
        candidates.push(ZfsGcResource {
            kind: ZfsGcResourceKind::Clone,
            name: entry.name,
            used: entry.used,
            creation: entry.creation,
            creation_epoch: entry.creation_epoch,
            reason: "ZFS clone dataset; lifecycle metadata decides eligibility".to_string(),
            owner,
            branch,
            lease_id,
            lease_expires_epoch,
            lifecycle,
            origin,
            authority_error,
            orphaned_origin: false,
        });
    }

    for entry in parse_zfs_list_output(&runner.zfs_list("snapshot")?)? {
        let Some((dataset, _)) = entry.name.split_once('@') else {
            continue;
        };
        if !matches_dataset_prefix(dataset, &args.dataset_prefixes) {
            continue;
        }

        let authority = runner
            .zfs_get_authority(&entry.name)
            .map_err(|error| format!("failed to inspect local ZFS authority: {error}"))
            .and_then(|output| parse_zfs_gc_authority(&output, &entry.name))
            .and_then(|authority| {
                if entry.creation_epoch == Some(authority.creation_epoch) {
                    Ok(authority)
                } else {
                    Err(format!(
                        "creation evidence from list and exact property query differs on {}",
                        entry.name
                    ))
                }
            });
        let (owner, branch, lease_id, lease_expires_epoch, lifecycle, origin, authority_error) =
            match authority {
                Ok(authority) => (
                    Some(authority.owner),
                    Some(authority.branch),
                    Some(authority.lease_id),
                    Some(authority.lease_expires_epoch),
                    Some(authority.lifecycle),
                    authority.origin,
                    None,
                ),
                Err(error) => (None, None, None, None, None, None, Some(error)),
            };
        candidates.push(ZfsGcResource {
            kind: ZfsGcResourceKind::Snapshot,
            name: entry.name,
            used: entry.used,
            creation: entry.creation,
            creation_epoch: entry.creation_epoch,
            reason: "ZFS snapshot; lifecycle metadata decides eligibility".to_string(),
            owner,
            branch,
            lease_id,
            lease_expires_epoch,
            lifecycle,
            origin,
            authority_error,
            orphaned_origin: false,
        });
    }

    candidates.sort_by(|a, b| {
        (zfs_kind_sort_key(a.kind), &a.name).cmp(&(zfs_kind_sort_key(b.kind), &b.name))
    });
    Ok(candidates)
}

fn zfs_kind_sort_key(kind: ZfsGcResourceKind) -> u8 {
    match kind {
        ZfsGcResourceKind::Clone => 0,
        ZfsGcResourceKind::Snapshot => 1,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ZfsListEntry {
    name: String,
    used: Option<String>,
    creation: Option<String>,
    creation_epoch: Option<i64>,
}

fn parse_zfs_list_output(output: &str) -> Result<Vec<ZfsListEntry>> {
    let mut entries = Vec::new();
    let mut names = std::collections::HashSet::new();
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        if !(2..=3).contains(&fields.len()) {
            bail!("malformed ZFS list row: expected name, used, and optional creation fields");
        }
        let name = fields[0].trim();
        if name.is_empty() || !names.insert(name.to_string()) {
            bail!("malformed or duplicate ZFS list row for {name:?}");
        }
        let creation = fields.get(2).map(|value| value.trim().to_string());
        entries.push(ZfsListEntry {
            name: name.to_string(),
            used: Some(fields[1].trim().to_string()),
            creation_epoch: creation.as_deref().and_then(|value| value.parse().ok()),
            creation,
        });
    }
    Ok(entries)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ZfsGcAuthority {
    owner: String,
    branch: String,
    lease_id: String,
    lease_expires_epoch: i64,
    lifecycle: String,
    origin: Option<String>,
    creation_epoch: i64,
}

fn parse_zfs_gc_authority(output: &str, name: &str) -> std::result::Result<ZfsGcAuthority, String> {
    let mut values = HashMap::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 3 || values.insert(fields[0], (fields[1], fields[2])).is_some() {
            return Err(format!("malformed ZFS authority for {name}"));
        }
    }
    let expected_properties = [
        "ah:owner",
        "ah:branch",
        "ah:lease-id",
        "ah:lease-expires",
        "ah:lifecycle",
        "origin",
        "creation",
    ];
    if values.len() != expected_properties.len()
        || expected_properties.iter().any(|property| !values.contains_key(property))
    {
        return Err(format!("incomplete or unexpected ZFS authority for {name}"));
    }
    // Only a locally-set property authorizes anything: an inherited value would
    // let a marker on an ancestor dataset speak for a descendant AH never
    // created. `zfs get` reports an unset property with source `-`, which is a
    // different situation from an inherited one and has to say so — an operator
    // told "inherited" goes looking up the dataset tree for a value that is not
    // there at all.
    let local = |property: &str| -> std::result::Result<&str, String> {
        match values.get(property) {
            Some(&(value, "local")) if !value.is_empty() && value != "-" => Ok(value),
            Some(&(value, "-")) if value.is_empty() || value == "-" => {
                Err(format!("{property} is not set on {name}"))
            }
            Some(&(_, source)) if source != "local" => Err(format!(
                "{property} is set with source {source:?} rather than locally on {name}"
            )),
            _ => Err(format!("{property} is missing on {name}")),
        }
    };
    let lease_expires_epoch = local("ah:lease-expires")?
        .parse::<i64>()
        .ok()
        .filter(|expiry| *expiry > 0)
        .ok_or_else(|| format!("ah:lease-expires is malformed or non-positive on {name}"))?;
    let lifecycle = local("ah:lifecycle")?;
    if !matches!(lifecycle, "ephemeral-workspace" | "retained-snapshot") {
        return Err(format!(
            "unknown ah:lifecycle value {lifecycle:?} on {name}"
        ));
    }
    let origin = values
        .get("origin")
        .map(|(value, _)| *value)
        .filter(|value| !value.is_empty() && *value != "-")
        .map(str::to_string);
    let creation_epoch = match values.get("creation") {
        Some(&(value, "-")) if value.is_empty() || value == "-" => {
            return Err(format!("creation is missing on {name}"));
        }
        Some(&(value, "-")) => value
            .parse::<i64>()
            .ok()
            .filter(|creation| *creation > 0)
            .ok_or_else(|| format!("creation is malformed or non-positive on {name}"))?,
        Some(&(_, source)) => {
            return Err(format!(
                "creation has unexpected source {source:?} on {name}"
            ));
        }
        None => return Err(format!("creation is missing on {name}")),
    };
    Ok(ZfsGcAuthority {
        owner: local("ah:owner")?.to_string(),
        branch: local("ah:branch")?.to_string(),
        lease_id: local("ah:lease-id")?.to_string(),
        lease_expires_epoch,
        lifecycle: lifecycle.to_string(),
        origin,
        creation_epoch,
    })
}

fn matches_dataset_prefix(dataset: &str, prefixes: &[String]) -> bool {
    if prefixes.is_empty() {
        return true;
    }
    prefixes.iter().any(|prefix| {
        let prefix = prefix.trim_end_matches('/');
        dataset == prefix
            || dataset.starts_with(&format!("{prefix}/"))
            || dataset.starts_with(&format!("{prefix}{ZFS_CLONE_MARKER}"))
            || dataset.starts_with(&format!("{prefix}{ZFS_BRANCH_MARKER}"))
    })
}

/// The mount-point directory the daemon created for `clone_dataset`. The
/// component must come from the same shared helper the daemon uses, so the
/// `-{sha256}` suffix matches and the directory is actually found.
fn zfs_temp_mountpoint_in(root: &Path, clone_dataset: &str) -> PathBuf {
    root.join(zfs_clone_mount_component(clone_dataset))
}

fn remove_zfs_temp_mountpoint(clone_dataset: &str) {
    remove_zfs_temp_mountpoint_in(&zfs_temp_mount_root(), clone_dataset);
}

fn remove_zfs_temp_mountpoint_in(root: &Path, clone_dataset: &str) {
    let mountpoint = zfs_temp_mountpoint_in(root, clone_dataset);
    match std::fs::remove_dir_all(&mountpoint) {
        // Already gone (or never created): cleanup stays idempotent.
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => debug!(
            "failed to remove ZFS clone mountpoint {} for {clone_dataset}: {err}",
            mountpoint.display()
        ),
    }
}

/// Mount-point directories younger than this are never swept, so the sweep
/// cannot race a clone that was created after the dataset list was taken.
const ZFS_ORPHAN_MOUNTPOINT_MIN_AGE: Duration = Duration::from_secs(5 * 60);

/// Reclaims empty mount-point directories under the temporary mount root whose
/// clone dataset no longer exists: leftovers of destroy paths that never
/// removed the directory the daemon created. Best-effort; failures only log.
fn sweep_orphaned_temporary_zfs_mountpoints(runner: &dyn ZfsGcCommandRunner) -> Vec<PathBuf> {
    let datasets =
        match runner.zfs_list("filesystem").and_then(|output| parse_zfs_list_output(&output)) {
            Ok(entries) => entries.into_iter().map(|entry| entry.name).collect::<Vec<_>>(),
            Err(err) => {
                debug!("skipping orphaned ZFS mountpoint sweep: {err}");
                return Vec::new();
            }
        };
    sweep_orphaned_temporary_zfs_mountpoints_in(
        &zfs_temp_mount_root(),
        &datasets,
        ZFS_ORPHAN_MOUNTPOINT_MIN_AGE,
    )
}

/// The directory name is a one-way hash of the dataset name, so the sweep
/// computes the expected directory of every dataset that still exists and
/// reclaims only directories under `root` that are empty, older than
/// `min_age`, and match none of them. Non-empty directories, symlinks, plain
/// files, and anything a live dataset maps to are left alone.
fn sweep_orphaned_temporary_zfs_mountpoints_in(
    root: &Path,
    live_datasets: &[String],
    min_age: Duration,
) -> Vec<PathBuf> {
    let expected: HashSet<String> =
        live_datasets.iter().map(|dataset| zfs_clone_mount_component(dataset)).collect();
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            debug!("cannot read ZFS mount root {}: {err}", root.display());
            return Vec::new();
        }
    };
    let now = SystemTime::now();
    let mut reclaimed = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if expected.contains(name) {
            continue;
        }
        // `symlink_metadata` keeps a symlink from ever being treated as a dir.
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let old_enough = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= min_age);
        if !old_enough {
            continue;
        }
        let is_empty = std::fs::read_dir(&path).is_ok_and(|mut entries| entries.next().is_none());
        if !is_empty {
            continue;
        }
        // `remove_dir` refuses non-empty directories and mount points, so the
        // check above is a courtesy and not the only guard.
        match std::fs::remove_dir(&path) {
            Ok(()) => reclaimed.push(path),
            Err(err) => debug!(
                "failed to reclaim orphaned ZFS mountpoint {}: {err}",
                path.display()
            ),
        }
    }
    reclaimed
}

pub fn format_zfs_gc_text(report: &ZfsGcReport) -> String {
    let mut out = String::new();
    if report.dry_run {
        out.push_str("ZFS Snapshot GC Dry Run\n");
        out.push_str("=======================\n");
        out.push_str(
            "(no changes were made; eligible candidates would be destroyed by --apply; \
             protected resources would be skipped)\n\n",
        );
    } else {
        out.push_str("ZFS Snapshot GC Report\n");
        out.push_str("======================\n\n");
    }

    out.push_str(&format!(
        "Minimum age for destruction: {} hour(s)\n\n",
        report.min_age_hours
    ));

    if !report.dataset_prefixes.is_empty() {
        out.push_str("Dataset prefixes:\n");
        for prefix in &report.dataset_prefixes {
            out.push_str(&format!("  - {prefix}\n"));
        }
        out.push('\n');
    }

    if report.candidates.is_empty() && report.protected.is_empty() {
        out.push_str("No AH-created ZFS temporary snapshots or clones matched.\n");
    } else {
        out.push_str(&format!(
            "Eligible candidates: {}\n",
            report.candidates.len()
        ));
        for candidate in &report.candidates {
            out.push_str(&format_zfs_gc_resource_line(candidate, None));
        }
        out.push('\n');

        if !report.protected.is_empty() {
            out.push_str(&format!("Protected/skipped: {}\n", report.protected.len()));
            for protected in &report.protected {
                out.push_str(&format_zfs_gc_resource_line(
                    &protected.resource,
                    Some(&protected.protection),
                ));
            }
            out.push('\n');
        }
    }

    if !report.destroyed.is_empty() {
        out.push_str(&format!("Destroyed: {}\n", report.destroyed.len()));
        for resource in &report.destroyed {
            out.push_str(&format!("  - {}\n", resource.name));
        }
        out.push('\n');
    }

    if !report.reclaimed_mountpoints.is_empty() {
        out.push_str(&format!(
            "Reclaimed orphaned mount-point directories: {}\n",
            report.reclaimed_mountpoints.len()
        ));
        for path in &report.reclaimed_mountpoints {
            out.push_str(&format!("  - {}\n", path.display()));
        }
        out.push('\n');
    }

    if !report.include_session_snapshots {
        out.push_str(
            "Note: ah_session_* snapshots are excluded by default; pass \
             --include-session-snapshots only after confirming they are not \
             needed for time-travel.\n",
        );
    }
    if !report.include_branch_clones {
        out.push_str(
            "Note: branch workspaces (ah:lifecycle=ephemeral-workspace clones and their \
             origin snapshots) are kept whatever their lease; pass \
             --include-branch-clones only after confirming they are disposable (a \
             branch this host still records is kept even then).\n",
        );
    }
    if report.min_age_hours > 0 {
        out.push_str(
            "Note: resources newer than the configured minimum age, or with \
             missing/unparseable creation times, are protected. Use \
             --min-age-hours 0 only for explicit immediate cleanup.\n",
        );
    }

    if !report.errors.is_empty() {
        out.push('\n');
        out.push_str(&format!("Errors: {}\n", report.errors.len()));
        for error in &report.errors {
            out.push_str(&format!(
                "  - {} {}: {}\n",
                error.operation, error.resource, error.message
            ));
        }
    }

    // The last lines say plainly what happened: a run that destroyed nothing
    // because every destroy failed must not read like a clean run.
    if !report.dry_run {
        out.push('\n');
        if let Some(path) = &report.destroy_path {
            out.push_str(&format!("Destroyed through: {path}\n"));
        }
        out.push_str(&format!(
            "Result: {} destroyed, {} failed\n",
            report.destroyed.len(),
            report.errors.len()
        ));
        if !report.errors.is_empty() {
            out.push_str(&format!(
                "FAILED: {} resource(s) could not be destroyed; see Errors above.\n",
                report.errors.len()
            ));
        }
    }

    out
}

fn format_zfs_gc_resource_line(resource: &ZfsGcResource, protection: Option<&str>) -> String {
    let kind = match resource.kind {
        ZfsGcResourceKind::Clone => "clone",
        ZfsGcResourceKind::Snapshot => "snapshot",
    };
    let used = resource.used.as_deref().map(|value| format!(" ({value})")).unwrap_or_default();
    let creation = resource
        .creation
        .as_deref()
        .map(|value| format!(" created={value}"))
        .unwrap_or_default();
    let protection = protection.map(|value| format!("; protected: {value}")).unwrap_or_default();

    format!(
        "  - {kind}: {}{}{} - {}{}\n",
        resource.name, used, creation, resource.reason, protection
    )
}

// ---------------------------------------------------------------------------
// Core GC logic
// ---------------------------------------------------------------------------

/// Run the full garbage collection process against the given store.
///
/// The GC phases execute in order:
///
/// 1. Reconciliation sweep (tombstone missing snapshots)
/// 2. Purge expired tombstones
/// 3. Remove orphaned starting points
/// 4. Remove stale starting points (max-age exceeded)
/// 5. Detect and remove corrupted starting points
/// 6. LRU eviction (total cache budget)
/// 7. Per-repo quota eviction
///
/// Each phase respects the `dry_run` flag and the in-use checker. Starting
/// points that are in use are never removed.
pub async fn run_gc(
    store: &StartingPointStore,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
) -> Result<GcResult> {
    let image_backend = DefaultImageGcBackend;
    run_gc_with_image_backend(store, config, verifier, checker, &image_backend).await
}

/// Run garbage collection with an explicit provider-native image backend.
pub async fn run_gc_with_image_backend(
    store: &StartingPointStore,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
) -> Result<GcResult> {
    let mut result = GcResult::default();
    let mut state = GcRunState::default();

    info!("Phase 0: Reconciling in-flight image builds and stale image artifacts");
    result.image_reconcile =
        reconcile_image_artifacts(store, image_backend, config.dry_run).await?;

    // Phase 1: Reconciliation sweep — verify all active records against
    // their backing snapshots. Tombstone any whose snapshot is missing.
    info!("Phase 1: Reconciliation sweep (verifying backing snapshots)");
    reconciliation_sweep(store, config, verifier, checker, &mut state, &mut result).await?;

    // Phase 2: Purge tombstoned records past retention period.
    info!(
        "Phase 2: Purging tombstoned records older than {} days",
        config.tombstone_retention_days
    );
    purge_expired_tombstones(store, config, checker, image_backend, &mut result).await?;

    // Phase 3: Remove orphaned starting points (no associated repository).
    if !config.known_repos.is_empty() {
        info!("Phase 3: Removing orphaned starting points");
        remove_orphaned(
            store,
            config,
            checker,
            image_backend,
            &mut state,
            &mut result,
        )
        .await?;
    } else {
        debug!("Phase 3: Skipping orphan detection (no --known-repos provided)");
    }

    // Phase 4: Remove stale starting points (older than max-age).
    info!(
        "Phase 4: Removing starting points older than {} days",
        config.max_age_days
    );
    remove_stale(
        store,
        config,
        checker,
        image_backend,
        &mut state,
        &mut result,
    )
    .await?;

    // Phase 5: Detect and remove corrupted/incomplete starting points.
    info!("Phase 5: Detecting corrupted/incomplete starting points");
    remove_corrupted(
        store,
        config,
        checker,
        image_backend,
        &mut state,
        &mut result,
    )
    .await?;

    // Phase 6: LRU eviction if total cache exceeds threshold.
    info!("Phase 6: LRU eviction check");
    lru_eviction(
        store,
        config,
        checker,
        image_backend,
        &mut state,
        &mut result,
    )
    .await?;

    // Phase 7: Per-repo quota eviction.
    info!("Phase 7: Per-repo quota eviction check");
    per_repo_quota_eviction(
        store,
        config,
        checker,
        image_backend,
        &mut state,
        &mut result,
    )
    .await?;

    Ok(result)
}

// ---------------------------------------------------------------------------
// Phase 1: Reconciliation sweep
// ---------------------------------------------------------------------------

/// Verify all active filesystem records against their backing snapshots via
/// the `SnapshotVerifier`. Image-backed records are outside this phase.
async fn reconciliation_sweep(
    store: &StartingPointStore,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
    state: &mut GcRunState,
    result: &mut GcResult,
) -> Result<()> {
    let mut active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for reconciliation")?;
    state.retain_available(&mut active_records);

    for record in &active_records {
        let backing = match record.parse_persisted_backing() {
            Ok(backing) => backing,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "Failed to classify persisted backing for starting point {}",
                        record.id
                    )
                });
            }
        };
        let (snapshot_id, provider_kind, snapshot_meta) = match backing {
            PersistedStartingPointBacking::Filesystem(StorageBackend::FsSnapshot {
                snapshot_id,
                provider_kind,
                snapshot_meta,
            }) => (snapshot_id, provider_kind, snapshot_meta),
            PersistedStartingPointBacking::ImageArtifact { .. } => continue,
        };
        let snapshot = SnapshotRef {
            id: snapshot_id,
            label: None,
            provider: provider_kind,
            meta: snapshot_meta,
        };
        let presence = verifier.snapshot_presence(&snapshot).await.with_context(|| {
            format!(
                "Failed to verify filesystem backing for starting point {} with provider {:?}",
                record.id, snapshot.provider
            )
        })?;

        if should_skip_for_in_use(record, checker).await {
            debug!(
                "Skipping in-use starting point {} during reconciliation",
                record.id
            );
            // Only add to skipped_in_use if it would have been affected
            if presence == SnapshotPresence::Missing {
                result.skipped_in_use.push(record.id.clone());
            }
            continue;
        }

        if presence == SnapshotPresence::Missing {
            info!(
                "Snapshot missing for starting point {}, tombstoning",
                record.id
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: "backing snapshot missing".to_string(),
            };

            if !config.dry_run {
                let Some(claim) =
                    claim_starting_point_for_gc(store, record, checker, result).await?
                else {
                    continue;
                };

                // A provider-native Missing observation can race with a
                // restore/recreate. Confirm the exact identity after the
                // atomic DB claim and restore that claim before returning an
                // operational error or observing the snapshot as Present.
                match verifier.snapshot_presence(&snapshot).await {
                    Ok(SnapshotPresence::Missing) => {}
                    Ok(SnapshotPresence::Present) => {
                        let restored = store
                            .restore_gc_claim(&record.id, &claim)
                            .await
                            .with_context(|| {
                                format!(
                                    "Failed to restore GC claim for recreated starting point {}",
                                    record.id
                                )
                            })?;
                        if !restored {
                            bail!(
                                "GC claim for starting point {} changed before recreated snapshot could be restored",
                                record.id
                            );
                        }
                        continue;
                    }
                    Err(error) => {
                        match store.restore_gc_claim(&record.id, &claim).await {
                            Ok(true) => {}
                            Ok(false) => {
                                return Err(error.context(format!(
                                    "Failed to restore GC claim for starting point {} after presence verification failed: exact claim could not be restored",
                                    record.id
                                )));
                            }
                            Err(restore_error) => {
                                return Err(error.context(format!(
                                    "Failed to restore GC claim for starting point {} after presence verification failed: {restore_error:#}",
                                    record.id
                                )));
                            }
                        }
                        return Err(error.context(format!(
                            "Failed to confirm missing filesystem backing for starting point {}",
                            record.id
                        )));
                    }
                }
            }

            state.mark_unavailable(record);
            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.tombstoned_missing_snapshots.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 2: Purge expired tombstones
// ---------------------------------------------------------------------------

/// Purge tombstoned records that have exceeded the configured retention period.
async fn purge_expired_tombstones(
    store: &StartingPointStore,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<()> {
    let all_records = store
        .list_all_including_tombstoned()
        .await
        .context("Failed to list all records for tombstone purge")?;

    let cutoff =
        chrono::Utc::now() - chrono::Duration::days(i64::from(config.tombstone_retention_days));
    let cutoff_str = cutoff.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let mut purged = 0u64;
    for record in &all_records {
        if record.status != "tombstone" {
            continue;
        }
        if record
            .tombstoned_at
            .as_ref()
            .is_none_or(|tombstoned_at| tombstoned_at > &cutoff_str)
        {
            continue;
        }
        if should_skip_for_in_use(record, checker).await {
            result.skipped_in_use.push(record.id.clone());
            continue;
        }
        if should_skip_for_retention(record, result) {
            continue;
        }

        delete_image_artifact_for_record(
            record,
            "expired-tombstone",
            config,
            image_backend,
            result,
        )
        .await?;
        if !config.dry_run {
            store.delete(&record.id).await.with_context(|| {
                format!("Failed to purge tombstoned starting point '{}'", record.id)
            })?;
        }
        purged += 1;
    }
    result.purged_tombstones = purged;
    info!("Purged {} expired tombstoned records", purged);

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 3: Remove orphaned starting points
// ---------------------------------------------------------------------------

/// Remove starting points whose repository URL is not in the known-repos list.
async fn remove_orphaned(
    store: &StartingPointStore,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    state: &mut GcRunState,
    result: &mut GcResult,
) -> Result<()> {
    let mut active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for orphan detection")?;
    state.retain_available(&mut active_records);

    for record in &active_records {
        if !config.known_repos.contains(&record.repo_url) {
            if should_skip_for_in_use(record, checker).await {
                debug!("Skipping in-use orphaned starting point {}", record.id);
                result.skipped_in_use.push(record.id.clone());
                continue;
            }
            if should_skip_for_retention(record, result) {
                continue;
            }

            info!(
                "Orphaned starting point {} (repo {} not in known repos)",
                record.id, record.repo_url
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!(
                    "orphaned: repository '{}' not in known repos",
                    record.repo_url
                ),
            };

            if !delete_starting_point_for_gc(
                store,
                record,
                "orphaned",
                config,
                checker,
                image_backend,
                result,
            )
            .await?
            {
                continue;
            }

            state.mark_unavailable(record);
            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.removed_orphaned.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 4: Remove stale starting points
// ---------------------------------------------------------------------------

/// Remove starting points that are older than the configured max-age.
async fn remove_stale(
    store: &StartingPointStore,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    state: &mut GcRunState,
    result: &mut GcResult,
) -> Result<()> {
    let mut active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for staleness check")?;
    state.retain_available(&mut active_records);

    let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(config.max_age_days));
    let cutoff_str = cutoff.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    for record in &active_records {
        if record.created_at <= cutoff_str {
            if should_skip_for_in_use(record, checker).await {
                debug!("Skipping in-use stale starting point {}", record.id);
                result.skipped_in_use.push(record.id.clone());
                continue;
            }
            if should_skip_for_retention(record, result) {
                continue;
            }

            info!(
                "Stale starting point {} (created {})",
                record.id, record.created_at
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!("stale: older than {} days", config.max_age_days),
            };

            if !delete_starting_point_for_gc(
                store,
                record,
                "stale",
                config,
                checker,
                image_backend,
                result,
            )
            .await?
            {
                continue;
            }

            state.mark_unavailable(record);
            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.removed_stale.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 5: Detect and remove corrupted starting points
// ---------------------------------------------------------------------------

/// Detect and remove starting points with parseable non-identity corruption.
///
/// Backing-identity corruption is rejected during reconciliation and the
/// ownership row is retained. This phase may remove a record only after the
/// typed backing contract has established which backing kind it represents.
/// A parseable starting point is considered corrupted here if:
/// - Its `disk_usage_bytes` is negative
/// - Its `kind` is not one of the recognized values
async fn remove_corrupted(
    store: &StartingPointStore,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    state: &mut GcRunState,
    result: &mut GcResult,
) -> Result<()> {
    let mut active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for corruption check")?;
    state.retain_available(&mut active_records);

    for record in &active_records {
        if let Some(reason) = detect_corruption(record) {
            if should_skip_for_in_use(record, checker).await {
                debug!("Skipping in-use corrupted starting point {}", record.id);
                result.skipped_in_use.push(record.id.clone());
                continue;
            }

            warn!(
                "Corrupted starting point {} ({}): {}",
                record.id, record.repo_url, reason
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!("corrupted: {reason}"),
            };

            if !delete_starting_point_for_gc(
                store,
                record,
                "corrupted",
                config,
                checker,
                image_backend,
                result,
            )
            .await?
            {
                continue;
            }

            state.mark_unavailable(record);
            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.removed_corrupted.push(entry);
        }
    }

    Ok(())
}

/// Check a starting point record for signs of corruption.
///
/// Returns `Some(reason)` if the record is corrupted, `None` if it is valid.
///
/// Reconciliation applies the typed backing parser before invoking this
/// helper, so GC reaches this function only for parseable records. The
/// storage-identity checks remain here for health diagnostics and direct
/// callers; GC retains rows that fail those checks instead of deleting an
/// ownership record whose backing cannot be identified safely.
///
/// This function is used by:
/// - The GC corruption-removal phase (`ah gc starting-points`).
/// - The health check starting-point diagnostics (`ah health --starting-points`).
pub fn detect_corruption(record: &StartingPointRecord) -> Option<String> {
    // Health diagnostics still report malformed storage explicitly. GC never
    // reaches this branch because reconciliation fails closed first.
    // Check 1: storage_json must be non-empty valid JSON.
    if record.storage_json.is_empty() {
        return Some("empty storage_json".to_string());
    }

    let storage: serde_json::Value = match serde_json::from_str(&record.storage_json) {
        Ok(v) => v,
        Err(_) => return Some("storage_json is not valid JSON".to_string()),
    };

    // Check 2: common record fields must remain valid for either backing kind.
    // Keep these checks before the valid-image fast path below so parseable
    // image records cannot hide negative accounting or an unknown kind.
    if record.disk_usage_bytes < 0 {
        return Some(format!(
            "negative disk_usage_bytes ({})",
            record.disk_usage_bytes
        ));
    }

    let valid_kinds = ["clean-clone", "clean-build", "dirty"];
    if !valid_kinds.contains(&record.kind.as_str()) {
        return Some(format!("unrecognized kind '{}'", record.kind));
    }

    // Check 3: storage_json must contain either filesystem snapshot metadata
    // or the image-artifact ownership fields used by image-backed records.
    if !json_contains_key(&storage, "snapshot_id") {
        if is_valid_image_artifact_storage(&storage) {
            return None;
        }
        return Some("storage_json missing snapshot_id".to_string());
    }

    None
}

/// Recursively check whether a JSON value contains a key with the given name.
fn json_contains_key(value: &serde_json::Value, key: &str) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            if map.contains_key(key) {
                return true;
            }
            map.values().any(|v| json_contains_key(v, key))
        }
        serde_json::Value::Array(arr) => arr.iter().any(|v| json_contains_key(v, key)),
        _ => false,
    }
}

fn is_valid_image_artifact_storage(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.get("type").and_then(serde_json::Value::as_str) == Some("image-artifact")
        && object.get("artifact_identity").and_then(serde_json::Value::as_str).is_some()
        && object.get("provider").and_then(serde_json::Value::as_str).is_some()
        && object.get("reference").and_then(serde_json::Value::as_str).is_some()
}

async fn active_image_refs(store: &StartingPointStore) -> Result<Vec<ProviderNativeArtifactRef>> {
    let records = store
        .list_all()
        .await
        .context("Failed to list active starting points for image reconciliation")?;
    let mut refs = Vec::new();
    for record in &records {
        let backing = record.parse_persisted_backing().with_context(|| {
            format!(
                "Failed to classify persisted backing for starting point {} before image reconciliation",
                record.id
            )
        })?;
        if let PersistedStartingPointBacking::ImageArtifact { artifact } = backing {
            refs.push(artifact.provider_native_artifact_ref);
        }
    }
    Ok(refs)
}

/// Run only provider-native image artifact reconciliation for a starting-point
/// store. Daemon startup uses this narrower hook before admitting new work.
pub async fn reconcile_image_artifacts(
    store: &StartingPointStore,
    image_backend: &dyn ImageGcBackend,
    dry_run: bool,
) -> Result<ImageGcReconcileOutcome> {
    let active_refs = active_image_refs(store).await?;
    image_backend
        .reconcile(&active_refs, dry_run)
        .await
        .context("Failed to reconcile image artifacts")
}

async fn should_skip_for_in_use(record: &StartingPointRecord, checker: &dyn InUseChecker) -> bool {
    if checker.is_in_use(&record.id).await {
        return true;
    }
    match record.artifact_identity.as_deref() {
        Some(artifact_identity) => checker.is_artifact_in_use(artifact_identity).await,
        None => false,
    }
}

async fn claim_starting_point_for_gc(
    store: &StartingPointStore,
    record: &StartingPointRecord,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<Option<String>> {
    let claim = match checker.hub() {
        // A hub: the claim is in the file and the sessions are not, so it is
        // checked, made and checked again.
        Some(hub) => {
            claim_on_hub(store, &record.id, record.artifact_identity.as_deref(), hub).await?
        }
        None => store
            .claim_for_gc_if_not_in_use(&record.id, record.artifact_identity.as_deref())
            .await
            .with_context(|| {
                format!(
                    "Failed to atomically claim starting point '{}' for garbage collection",
                    record.id
                )
            })?,
    };
    if claim.is_none() {
        debug!(
            "Starting point {} became in use or unavailable before garbage-collection claim",
            record.id
        );
        result.skipped_in_use.push(record.id.clone());
    }
    Ok(claim)
}

async fn delete_starting_point_for_gc(
    store: &StartingPointStore,
    record: &StartingPointRecord,
    reason: &str,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<bool> {
    if config.dry_run {
        delete_image_artifact_for_record(record, reason, config, image_backend, result).await?;
        return Ok(true);
    }

    let Some(claim) = claim_starting_point_for_gc(store, record, checker, result).await? else {
        return Ok(false);
    };
    if let Err(delete_error) =
        delete_image_artifact_for_record(record, reason, config, image_backend, result).await
    {
        return match store.restore_gc_claim(&record.id, &claim).await {
            Ok(true) => Err(delete_error),
            Ok(false) => Err(delete_error.context(format!(
                "provider deletion failed and exact GC claim for '{}' could not be restored",
                record.id
            ))),
            Err(restore_error) => Err(delete_error.context(format!(
                "provider deletion failed and restoring GC claim for '{}' also failed: {restore_error:#}",
                record.id
            ))),
        };
    }

    let finalized = store.delete_gc_claim(&record.id, &claim).await.with_context(|| {
        format!(
            "Provider artifact was deleted but the exact GC claim for starting point '{}' could not be finalized",
            record.id
        )
    })?;
    if !finalized {
        bail!(
            "Provider artifact was deleted but the exact GC claim for starting point '{}' changed before finalization",
            record.id
        );
    }
    Ok(true)
}

fn should_skip_for_retention(record: &StartingPointRecord, result: &mut GcResult) -> bool {
    if record_retention_class(record) == Some(StartingPointRetentionClass::Protected) {
        debug!(
            "Skipping protected starting point {} during retention cleanup",
            record.id
        );
        result.skipped_protected.push(record.id.clone());
        return true;
    }
    false
}

async fn delete_image_artifact_for_record(
    record: &StartingPointRecord,
    reason: &str,
    config: &GcConfig,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<()> {
    let artifact = match parse_record_artifact(record)? {
        Some(artifact) => artifact,
        None if record_declares_image_artifact(record) => {
            bail!(
                "starting point '{}' is image-backed but has no parseable artifact metadata; refusing to delete DB ownership row",
                record.id
            );
        }
        None => return Ok(()),
    };
    if artifact.kind == StartingPointArtifactKind::FilesystemSnapshot {
        return Ok(());
    }

    if config.dry_run {
        result.deleted_image_artifacts.push(GcEntry {
            id: record.id.clone(),
            repo_url: record.repo_url.clone(),
            disk_usage_bytes: record.disk_usage_bytes,
            reason: format!("image artifact would be deleted: {reason}"),
        });
        return Ok(());
    }

    let outcome = image_backend
        .delete_artifact(&artifact, reason, config.dry_run)
        .await
        .with_context(|| {
            format!(
                "Failed to delete image artifact '{}' for starting point '{}'",
                artifact.id, record.id
            )
        })?;

    if outcome.deleted {
        result.deleted_image_artifacts.push(GcEntry {
            id: record.id.clone(),
            repo_url: record.repo_url.clone(),
            disk_usage_bytes: record.disk_usage_bytes,
            reason: format!("image artifact deleted: {reason}"),
        });
    }
    if let Some(bytes) = outcome.reclaimed_actual_size_bytes {
        result.total_actual_image_bytes_reclaimed += bytes;
    }
    if let Some(bytes) = outcome.reclaimed_logical_size_bytes {
        result.total_logical_image_bytes_reclaimed += bytes;
    }
    if let Some(cost) = outcome.reclaimed_cloud_storage_cost_micros {
        result.total_cloud_storage_cost_reclaimed_micros =
            Some(result.total_cloud_storage_cost_reclaimed_micros.unwrap_or(0) + cost);
    }

    Ok(())
}

fn starting_point_record_artifact(record: &StartingPointRecord) -> Option<StartingPointArtifact> {
    record.artifact_json.as_deref().and_then(|json| serde_json::from_str(json).ok())
}

fn parse_record_artifact(record: &StartingPointRecord) -> Result<Option<StartingPointArtifact>> {
    match record.artifact_json.as_deref() {
        Some(json) => serde_json::from_str(json)
            .with_context(|| {
                format!(
                    "Failed to parse artifact metadata for starting point '{}'",
                    record.id
                )
            })
            .map(Some),
        None => Ok(None),
    }
}

fn record_declares_image_artifact(record: &StartingPointRecord) -> bool {
    if record
        .artifact_kind
        .as_deref()
        .is_some_and(|kind| kind != StartingPointArtifactKind::FilesystemSnapshot.as_str())
    {
        return true;
    }

    record
        .storage_json
        .parse::<serde_json::Value>()
        .ok()
        .and_then(|value| value.get("type").and_then(serde_json::Value::as_str).map(str::to_owned))
        .is_some_and(|storage_type| storage_type == "image-artifact")
}

fn record_retention_class(record: &StartingPointRecord) -> Option<StartingPointRetentionClass> {
    if let Some(artifact) = starting_point_record_artifact(record) {
        return Some(artifact.retention_class);
    }
    match record.retention_class.as_deref() {
        Some("ephemeral") => Some(StartingPointRetentionClass::Ephemeral),
        Some("cache") => Some(StartingPointRetentionClass::Cache),
        Some("protected") => Some(StartingPointRetentionClass::Protected),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Phase 6: LRU eviction
// ---------------------------------------------------------------------------

/// If total cache size exceeds the eviction threshold, evict least-recently-used
/// entries until the total is within budget.
///
/// "Last used" is determined by `last_used_at` (falling back to `created_at`
/// if the starting point has never been used). Entries that are in use by
/// active sessions are never evicted.
async fn lru_eviction(
    store: &StartingPointStore,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    state: &mut GcRunState,
    result: &mut GcResult,
) -> Result<()> {
    let mut active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for LRU eviction")?;
    state.retain_available(&mut active_records);

    let total_bytes: i64 = active_records.iter().map(|r| r.disk_usage_bytes).sum();

    // Guard against overflow: if the threshold exceeds i64::MAX (e.g. u64::MAX),
    // the cache is trivially within budget.
    if config.eviction_threshold_bytes > i64::MAX as u64
        || total_bytes <= config.eviction_threshold_bytes as i64
    {
        debug!(
            "Total cache size ({}) within eviction threshold ({}), no LRU eviction needed",
            format_bytes(total_bytes as u64),
            format_bytes(config.eviction_threshold_bytes)
        );
        return Ok(());
    }

    info!(
        "Total cache size ({}) exceeds eviction threshold ({}), starting LRU eviction",
        format_bytes(total_bytes as u64),
        format_bytes(config.eviction_threshold_bytes)
    );

    // Sort by last_used_at (or created_at as fallback), oldest first — these
    // are the candidates for eviction.
    let mut candidates: Vec<&StartingPointRecord> = active_records.iter().collect();
    candidates.sort_by(|a, b| {
        let a_time = a.last_used_at.as_deref().unwrap_or(&a.created_at);
        let b_time = b.last_used_at.as_deref().unwrap_or(&b.created_at);
        a_time.cmp(b_time)
    });

    let threshold_i64 = config.eviction_threshold_bytes.min(i64::MAX as u64) as i64;
    let mut current_total = total_bytes;
    for record in candidates {
        if current_total <= threshold_i64 {
            break;
        }

        if should_skip_for_in_use(record, checker).await {
            debug!(
                "Skipping in-use starting point {} during LRU eviction",
                record.id
            );
            result.skipped_in_use.push(record.id.clone());
            continue;
        }
        if should_skip_for_retention(record, result) {
            continue;
        }

        info!(
            "LRU evicting starting point {} ({})",
            record.id,
            format_size(record.disk_usage_bytes)
        );
        let entry = GcEntry {
            id: record.id.clone(),
            repo_url: record.repo_url.clone(),
            disk_usage_bytes: record.disk_usage_bytes,
            reason: format!(
                "LRU eviction: total cache ({}) exceeds threshold ({})",
                format_bytes(total_bytes as u64),
                format_bytes(config.eviction_threshold_bytes)
            ),
        };

        if !delete_starting_point_for_gc(
            store,
            record,
            "lru-eviction",
            config,
            checker,
            image_backend,
            result,
        )
        .await?
        {
            continue;
        }

        state.mark_unavailable(record);
        current_total -= record.disk_usage_bytes;
        result.total_space_reclaimed_bytes += record.disk_usage_bytes;
        result.evicted_lru.push(entry);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 7: Per-repo quota eviction
// ---------------------------------------------------------------------------

/// If any single repository's starting points exceed the per-repo quota,
/// evict the oldest entries for that repo until within budget.
async fn per_repo_quota_eviction(
    store: &StartingPointStore,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    state: &mut GcRunState,
    result: &mut GcResult,
) -> Result<()> {
    let mut active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for per-repo quota check")?;
    state.retain_available(&mut active_records);

    // Group by repo_url.
    let mut by_repo: HashMap<String, Vec<&StartingPointRecord>> = HashMap::new();
    for record in &active_records {
        by_repo.entry(record.repo_url.clone()).or_default().push(record);
    }

    // Guard against overflow: if the per-repo quota exceeds i64::MAX (e.g. u64::MAX),
    // no repository can possibly exceed it.
    if config.per_repo_quota_bytes > i64::MAX as u64 {
        return Ok(());
    }
    let quota_i64 = config.per_repo_quota_bytes as i64;

    for (repo_url, mut records) in by_repo {
        let repo_total: i64 = records.iter().map(|r| r.disk_usage_bytes).sum();
        if repo_total <= quota_i64 {
            continue;
        }

        info!(
            "Repo '{}' cache size ({}) exceeds per-repo quota ({}), evicting oldest",
            repo_url,
            format_bytes(repo_total as u64),
            format_bytes(config.per_repo_quota_bytes)
        );

        // Sort by created_at ascending (oldest first) for eviction.
        records.sort_by(|a, b| a.created_at.cmp(&b.created_at));

        let mut current_repo_total = repo_total;
        for record in records {
            if current_repo_total <= quota_i64 {
                break;
            }

            if should_skip_for_in_use(record, checker).await {
                debug!(
                    "Skipping in-use starting point {} during per-repo eviction",
                    record.id
                );
                result.skipped_in_use.push(record.id.clone());
                continue;
            }
            if should_skip_for_retention(record, result) {
                continue;
            }

            info!(
                "Per-repo quota evicting starting point {} from repo '{}'",
                record.id, repo_url
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!(
                    "per-repo quota: repo '{}' ({}) exceeds quota ({})",
                    repo_url,
                    format_bytes(repo_total as u64),
                    format_bytes(config.per_repo_quota_bytes)
                ),
            };

            if !delete_starting_point_for_gc(
                store,
                record,
                "per-repo-quota",
                config,
                checker,
                image_backend,
                result,
            )
            .await?
            {
                continue;
            }

            state.mark_unavailable(record);
            current_repo_total -= record.disk_usage_bytes;
            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.evicted_per_repo_quota.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Output formatting
// ---------------------------------------------------------------------------

/// Format the GC result as a pretty-printed JSON string.
pub fn format_gc_json(result: &GcResult) -> Result<String> {
    serde_json::to_string_pretty(result).context("Failed to serialize GC result as JSON")
}

/// Format the GC result as human-readable text.
pub fn format_gc_text(result: &GcResult, dry_run: bool) -> String {
    let mut out = String::new();

    if dry_run {
        out.push_str("GC Dry Run — Starting Points\n");
        out.push_str("============================\n");
        out.push_str("(no changes were made)\n\n");
    } else {
        out.push_str("GC Report — Starting Points\n");
        out.push_str("===========================\n\n");
    }

    // Phase 1: Reconciliation
    let image_reconcile_total = result.image_reconcile.adopted_in_flight_builds
        + result.image_reconcile.deleted_orphaned_cloud_images
        + result.image_reconcile.stale_locks_removed
        + result.image_reconcile.partial_finalizations_removed
        + result.image_reconcile.stale_create_intents_removed;
    if image_reconcile_total > 0 {
        out.push_str("Image reconciliation:\n");
        out.push_str(&format!(
            "  - adopted in-flight builds: {}\n",
            result.image_reconcile.adopted_in_flight_builds
        ));
        out.push_str(&format!(
            "  - deleted orphaned cloud images: {}\n",
            result.image_reconcile.deleted_orphaned_cloud_images
        ));
        out.push_str(&format!(
            "  - stale locks removed: {}\n",
            result.image_reconcile.stale_locks_removed
        ));
        out.push_str(&format!(
            "  - partial finalizations removed: {}\n",
            result.image_reconcile.partial_finalizations_removed
        ));
        out.push_str(&format!(
            "  - stale create intents removed: {}\n",
            result.image_reconcile.stale_create_intents_removed
        ));
        out.push('\n');
    }

    if !result.tombstoned_missing_snapshots.is_empty() {
        out.push_str(&format!(
            "Tombstoned (missing snapshots): {}\n",
            result.tombstoned_missing_snapshots.len()
        ));
        for entry in &result.tombstoned_missing_snapshots {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 2: Purged tombstones
    if result.purged_tombstones > 0 {
        out.push_str(&format!(
            "Purged expired tombstones: {}\n\n",
            result.purged_tombstones
        ));
    }

    // Phase 3: Orphaned
    if !result.removed_orphaned.is_empty() {
        out.push_str(&format!(
            "Removed orphaned: {}\n",
            result.removed_orphaned.len()
        ));
        for entry in &result.removed_orphaned {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 4: Stale
    if !result.removed_stale.is_empty() {
        out.push_str(&format!(
            "Removed stale (max-age exceeded): {}\n",
            result.removed_stale.len()
        ));
        for entry in &result.removed_stale {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 5: Corrupted
    if !result.removed_corrupted.is_empty() {
        out.push_str(&format!(
            "Removed corrupted/incomplete: {}\n",
            result.removed_corrupted.len()
        ));
        for entry in &result.removed_corrupted {
            out.push_str(&format!(
                "  - {} ({}): {}\n",
                entry.id,
                format_size(entry.disk_usage_bytes),
                entry.reason
            ));
        }
        out.push('\n');
    }

    // Phase 6: LRU evictions
    if !result.evicted_lru.is_empty() {
        out.push_str(&format!("LRU evictions: {}\n", result.evicted_lru.len()));
        for entry in &result.evicted_lru {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 7: Per-repo quota evictions
    if !result.evicted_per_repo_quota.is_empty() {
        out.push_str(&format!(
            "Per-repo quota evictions: {}\n",
            result.evicted_per_repo_quota.len()
        ));
        for entry in &result.evicted_per_repo_quota {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Image-backed artifacts deleted alongside records.
    if !result.deleted_image_artifacts.is_empty() {
        out.push_str(&format!(
            "Deleted image artifacts: {}\n",
            result.deleted_image_artifacts.len()
        ));
        for entry in &result.deleted_image_artifacts {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Skipped in-use
    if !result.skipped_in_use.is_empty() {
        out.push_str(&format!(
            "Skipped (in use by active sessions): {}\n",
            result.skipped_in_use.len()
        ));
        for id in &result.skipped_in_use {
            out.push_str(&format!("  - {id}\n"));
        }
        out.push('\n');
    }

    if !result.skipped_protected.is_empty() {
        out.push_str(&format!(
            "Skipped (protected retention): {}\n",
            result.skipped_protected.len()
        ));
        for id in &result.skipped_protected {
            out.push_str(&format!("  - {id}\n"));
        }
        out.push('\n');
    }

    // Summary
    let any_action = !result.tombstoned_missing_snapshots.is_empty()
        || result.purged_tombstones > 0
        || !result.removed_orphaned.is_empty()
        || !result.removed_stale.is_empty()
        || !result.removed_corrupted.is_empty()
        || !result.evicted_lru.is_empty()
        || !result.evicted_per_repo_quota.is_empty()
        || !result.deleted_image_artifacts.is_empty()
        || image_reconcile_total > 0;

    if any_action {
        out.push_str(&format!(
            "Total space reclaimed: {} ({} bytes)\n",
            format_size(result.total_space_reclaimed_bytes),
            result.total_space_reclaimed_bytes
        ));
        if result.total_actual_image_bytes_reclaimed > 0 {
            out.push_str(&format!(
                "Actual image storage reclaimed: {} ({} bytes)\n",
                format_bytes(result.total_actual_image_bytes_reclaimed),
                result.total_actual_image_bytes_reclaimed
            ));
        }
        if result.total_logical_image_bytes_reclaimed > 0 {
            out.push_str(&format!(
                "Logical image storage reclaimed: {} ({} bytes)\n",
                format_bytes(result.total_logical_image_bytes_reclaimed),
                result.total_logical_image_bytes_reclaimed
            ));
        }
        if let Some(cost) = result.total_cloud_storage_cost_reclaimed_micros {
            out.push_str(&format!(
                "Cloud storage cost reclaimed: {cost} micros/month\n"
            ));
        }
    } else {
        out.push_str("No starting points needed cleanup.\n");
    }

    out
}

#[cfg(test)]
mod zfs_gc_tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};

    #[cfg(unix)]
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// One scripted answer to a `clones` query.
    type ClonesAnswer = std::result::Result<Vec<String>, String>;

    #[derive(Default)]
    struct FakeZfsRunner {
        lists: HashMap<String, String>,
        authorities: HashMap<String, String>,
        authority_sequences: RefCell<HashMap<String, VecDeque<String>>>,
        origins: HashMap<String, String>,
        creations: HashMap<String, String>,
        failures: HashMap<Vec<String>, String>,
        /// Scripted `clones` answers per snapshot, consumed in order; the
        /// last one repeats. No entry: no dependent clones.
        snapshot_clones: RefCell<HashMap<String, VecDeque<ClonesAnswer>>>,
        commands: RefCell<Vec<Vec<String>>>,
    }

    impl FakeZfsRunner {
        fn with_list(mut self, resource_type: &str, output: &str) -> Self {
            for line in output.lines() {
                let fields: Vec<&str> = line.split('\t').collect();
                if let Some(name) = fields.first() {
                    self.authorities.insert(
                        (*name).to_string(),
                        local_gc_authority(
                            "branch-test",
                            "ah-local",
                            "lease-test",
                            "1",
                            "ephemeral-workspace",
                            None,
                        ),
                    );
                    self.creations.insert(
                        (*name).to_string(),
                        fields.get(2).copied().unwrap_or("-").to_string(),
                    );
                }
            }
            self.lists.insert(resource_type.to_string(), format!("{output}\n"));
            self
        }

        fn with_raw_list(mut self, resource_type: &str, output: &str) -> Self {
            let mut list = Vec::new();
            for line in output.lines() {
                let fields: Vec<&str> = line.split('\t').collect();
                if fields.len() >= 8 {
                    let name = fields[0];
                    list.push(format!("{}\t{}\t{}", name, fields[1], fields[7]));
                    self.authorities.insert(
                        name.to_string(),
                        local_gc_authority(
                            fields[2], fields[3], fields[4], fields[5], fields[6], None,
                        ),
                    );
                    self.creations.insert(name.to_string(), fields[7].to_string());
                } else {
                    list.push(line.to_string());
                }
            }
            self.lists.insert(resource_type.to_string(), list.join("\n"));
            self
        }

        fn with_origin(mut self, clone: &str, origin: &str) -> Self {
            self.origins.insert(clone.to_string(), origin.to_string());
            self
        }

        fn with_authority(mut self, name: &str, authority: &str) -> Self {
            self.authorities.insert(name.to_string(), authority.to_string());
            self
        }

        fn with_authority_sequence(mut self, name: &str, authorities: Vec<String>) -> Self {
            self.authority_sequences.get_mut().insert(name.to_string(), authorities.into());
            self
        }

        fn with_snapshot_clones(self, snapshot: &str, answers: Vec<ClonesAnswer>) -> Self {
            self.snapshot_clones.borrow_mut().insert(snapshot.to_string(), answers.into());
            self
        }

        fn with_failure(mut self, args: &[&str], message: &str) -> Self {
            self.failures.insert(
                args.iter().map(|value| (*value).to_string()).collect(),
                message.to_string(),
            );
            self
        }

        fn commands(&self) -> Vec<Vec<String>> {
            self.commands.borrow().clone()
        }
    }

    impl ZfsGcCommandRunner for FakeZfsRunner {
        fn zfs_list(&self, resource_type: &str) -> Result<String> {
            Ok(self.lists.get(resource_type).cloned().unwrap_or_default())
        }

        fn zfs_get_authority(&self, name: &str) -> std::result::Result<String, String> {
            let scripted = self
                .authority_sequences
                .borrow_mut()
                .get_mut(name)
                .and_then(VecDeque::pop_front);
            let mut authority = scripted
                .or_else(|| self.authorities.get(name).cloned())
                .ok_or_else(|| format!("no scripted authority for {name}"))?;
            let origin = self.origins.get(name).map(String::as_str).unwrap_or("-");
            authority.push_str(&format!("origin\t{origin}\t-\n"));
            let creation = self.creations.get(name).map(String::as_str).unwrap_or("-");
            authority.push_str(&format!("creation\t{creation}\t-\n"));
            Ok(authority)
        }

        fn zfs_snapshot_clones(&self, name: &str) -> std::result::Result<Vec<String>, String> {
            let mut scripted = self.snapshot_clones.borrow_mut();
            let Some(answers) = scripted.get_mut(name) else {
                return Ok(Vec::new());
            };
            if answers.len() > 1 {
                answers.pop_front().expect("non-empty")
            } else {
                answers.front().cloned().unwrap_or(Ok(Vec::new()))
            }
        }

        fn zfs_run(&self, args: &[&str]) -> std::result::Result<(), String> {
            let command: Vec<String> = args.iter().map(|value| (*value).to_string()).collect();
            self.commands.borrow_mut().push(command.clone());
            self.failures.get(&command).cloned().map_or(Ok(()), Err)
        }
    }

    fn local_gc_authority(
        branch: &str,
        owner: &str,
        lease_id: &str,
        expiry: &str,
        lifecycle: &str,
        source: Option<&str>,
    ) -> String {
        let source = source.unwrap_or("local");
        format!(
            "ah:owner\t{owner}\t{source}\n\
             ah:branch\t{branch}\t{source}\n\
             ah:lease-id\t{lease_id}\t{source}\n\
             ah:lease-expires\t{expiry}\t{source}\n\
             ah:lifecycle\t{lifecycle}\t{source}\n"
        )
    }

    /// A dataset with no AH properties at all must be refused, and must be told
    /// apart from one whose properties are merely inherited.
    ///
    /// `zfs get` reports an unset property with source `-`. Reporting that as
    /// "inherited rather than locally set" sends an operator up the dataset tree
    /// looking for a value that was never set anywhere — and this is the message
    /// printed for every one of the developer's own datasets when
    /// `ah gc zfs-snapshots` runs without `--dataset-prefix`, because the
    /// inventory enumerates the whole pool and lets this check reject them.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unset_authority_property_is_reported_as_unset_not_inherited() {
        let unset = "ah:owner\t-\t-\n\
                     ah:branch\t-\t-\n\
                     ah:lease-id\t-\t-\n\
                     ah:lease-expires\t-\t-\n\
                     ah:lifecycle\t-\t-\n\
                     origin\t-\t-\n\
                     creation\t1669390716\t-\n";
        let error = parse_zfs_gc_authority(unset, "rpool/userdata/home/developer")
            .expect_err("a dataset with no AH properties must be refused");
        assert!(
            error.contains("is not set on"),
            "expected an \"is not set\" reason, got {error:?}"
        );
        assert!(
            !error.contains("inherited"),
            "an unset property must not be described as inherited: {error:?}"
        );
    }

    /// A genuinely inherited property is still refused — a marker on an ancestor
    /// must not authorize destroying a descendant AH never created — and says so.
    #[test]
    #[serial_test::parallel(env)]
    fn an_inherited_authority_property_is_refused_and_named_as_inherited() {
        let inherited = "ah:owner\tah-local\tinherited from rpool\n\
                         ah:branch\tbranch-x\tinherited from rpool\n\
                         ah:lease-id\tlease-x\tinherited from rpool\n\
                         ah:lease-expires\t1790349326\tinherited from rpool\n\
                         ah:lifecycle\tephemeral-workspace\tinherited from rpool\n\
                         origin\t-\t-\n\
                         creation\t1669390716\t-\n";
        let error = parse_zfs_gc_authority(inherited, "rpool/child")
            .expect_err("an inherited marker must not authorize destruction");
        assert!(
            error.contains("rather than locally"),
            "expected the reason to name the non-local source, got {error:?}"
        );
        assert!(
            !error.contains("is not set on"),
            "an inherited property is set, just not locally: {error:?}"
        );
    }

    fn test_log(name: &str) -> std::fs::File {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        std::fs::File::create(format!(
            "/tmp/ah-test-gc-zfs-{name}-{}-{nanos}.log",
            std::process::id(),
        ))
        .expect("create test log")
    }

    fn write_test_log(name: &str, body: &str) -> PathBuf {
        let dir = PathBuf::from("target/test-logs/ah-cli-gc-zfs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time before epoch")
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        std::fs::write(&path, body).expect("write test log");
        path
    }

    #[cfg(unix)]
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    #[cfg(unix)]
    impl EnvVarGuard {
        fn set_os(key: &'static str, value: std::ffi::OsString) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    #[cfg(unix)]
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[cfg(unix)]
    fn fake_zfs_sudo_path_guard(fake_bin: &std::path::Path) -> EnvVarGuard {
        let mut path = std::ffi::OsString::from(fake_bin.as_os_str());
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        EnvVarGuard::set_os("PATH", path)
    }

    #[cfg(unix)]
    fn write_fake_zfs_and_sudo(fake_bin: &std::path::Path, argv_log: &std::path::Path) {
        std::fs::create_dir_all(fake_bin).expect("create fake bin");
        let zfs_script = r#"#!/bin/sh
printf 'zfs' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
printf 'direct zfs denied\n' >&2
exit 1
"#;
        let sudo_script = r#"#!/bin/sh
printf 'sudo' >> "$AH_FAKE_ZFS_ARGV_LOG"
for arg in "$@"; do
  printf '\t%s' "$arg" >> "$AH_FAKE_ZFS_ARGV_LOG"
done
printf '\n' >> "$AH_FAKE_ZFS_ARGV_LOG"
if [ "$1" = "-n" ] && [ "$2" = "zfs" ] && [ "$3" = "list" ]; then
  printf 'pool/work@ah_snapshot_sudo\t4K\t1\n'
  exit 0
fi
if [ "$1" = "-n" ] && [ "$2" = "zfs" ] && [ "$3" = "get" ]; then
  printf 'ah:owner\tah-local\tlocal\n'
  printf 'ah:branch\tbranch\tlocal\n'
  printf 'ah:lease-id\tlease\tlocal\n'
  printf 'ah:lease-expires\t1\tlocal\n'
	  printf 'ah:lifecycle\tretained-snapshot\tlocal\n'
	  printf 'origin\t-\t-\n'
	  printf 'creation\t1\t-\n'
  exit 0
fi
if [ "$1" = "-n" ] && [ "$2" = "zfs" ] && [ "$3" = "destroy" ]; then
  exit 0
fi
printf 'unexpected sudo args:' >&2
for arg in "$@"; do
  printf ' %s' "$arg" >&2
done
printf '\n' >&2
exit 1
"#;
        let zfs_path = fake_bin.join("zfs");
        let sudo_path = fake_bin.join("sudo");
        ah_test_process_tree::write_executable(&zfs_path, zfs_script).expect("write fake zfs");
        ah_test_process_tree::write_executable(&sudo_path, sudo_script).expect("write fake sudo");
        std::fs::write(argv_log, "").expect("initialize argv log");
    }

    fn old_zfs_creation_epoch() -> i64 {
        (chrono::Utc::now() - chrono::Duration::hours(i64::from(DEFAULT_ZFS_GC_MIN_AGE_HOURS) + 1))
            .timestamp()
    }

    fn recent_zfs_creation_epoch() -> i64 {
        (chrono::Utc::now() - chrono::Duration::hours(1)).timestamp()
    }

    /// The arguments most tests below run with. They exercise the lease,
    /// ownership and closure rules of workspace resources, which an operator
    /// opts into with `--include-branch-clones`; the tests of the default
    /// (branch workspaces kept) set it to `false` themselves.
    fn default_zfs_gc_args(apply: bool) -> GcZfsSnapshotsArgs {
        GcZfsSnapshotsArgs {
            apply,
            include_session_snapshots: false,
            include_branch_clones: true,
            min_age_hours: DEFAULT_ZFS_GC_MIN_AGE_HOURS,
            dataset_prefixes: Vec::new(),
            json: false,
        }
    }

    /// The resources of a branch whose lease expired, as the 2026-12-10
    /// reaper found them on nixos-ci-bare-003: its clone and its origin
    /// snapshot, past any age.
    fn expired_branch_workspace() -> FakeZfsRunner {
        let old = old_zfs_creation_epoch();
        let clone = "zfs_root/root/home-ah_branch_branch-c63067ea";
        let snapshot = "zfs_root/root/home@ah_snapshot_branch-c63067ea";
        FakeZfsRunner::default()
            .with_list("filesystem", &format!("{clone}\t2G\t{old}\n"))
            .with_list("snapshot", &format!("{snapshot}\t89M\t{old}\n"))
            .with_origin(clone, snapshot)
    }

    /// The reaper's data loss (2026-12-10): `ah-reap-expired-zfs-resources`
    /// runs `ah gc zfs-snapshots --apply --include-session-snapshots
    /// --min-age-hours 0` below its disk floor, and destroyed the clones and
    /// snapshots of live branches whose leases had expired. Since
    /// a7de34b2f2 (2026-07-24) the lease alone selected them, and
    /// `--include-branch-clones` was ignored. A branch workspace is kept
    /// without that flag, whatever its lease and age.
    #[test]
    #[serial_test::parallel(env)]
    fn a_branch_workspace_whose_lease_expired_is_kept_under_min_age_zero() {
        let _log = test_log("reaper-keeps-branch-workspace");
        let runner = expired_branch_workspace();
        let mut args = default_zfs_gc_args(true);
        args.include_session_snapshots = true;
        args.include_branch_clones = false;
        args.min_age_hours = 0;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert!(
            report.candidates.is_empty(),
            "selected: {:?}",
            report.candidates
        );
        assert_eq!(report.protected.len(), 2, "{:?}", report.protected);
        assert!(
            report.protected.iter().all(|kept| kept.protection.contains("branch workspace")),
            "{:?}",
            report.protected
        );
        assert!(
            runner.commands().is_empty(),
            "destroyed: {:?}",
            runner.commands()
        );
    }

    /// With `--include-branch-clones`, a branch workspace is destroyed only
    /// when the invoking user's catalog records its branch as deleted: a live
    /// branch, a branch the catalog does not know (another user's) and an
    /// unread catalog all keep it. The recorded-deleted case is the control.
    #[test]
    #[serial_test::parallel(env)]
    fn include_branch_clones_destroys_only_branches_their_owner_deleted() {
        let _log = test_log("reaper-branch-catalog");
        let mut args = default_zfs_gc_args(true);
        args.min_age_hours = 0;
        let set = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
        for (recorded, kept) in [
            (
                RecordedBranches::Read {
                    live: set(&["branch-test"]),
                    deleted: set(&[]),
                },
                "records live",
            ),
            (
                RecordedBranches::Read {
                    live: set(&["branch-other"]),
                    deleted: set(&["branch-gone"]),
                },
                "does not record",
            ),
            // An id both deleted and live (reused by a re-create) is live.
            (
                RecordedBranches::Read {
                    live: set(&["branch-test"]),
                    deleted: set(&["branch-test"]),
                },
                "records live",
            ),
            (RecordedBranches::Unread, "could not be read"),
        ] {
            let runner = expired_branch_workspace();
            let report = run_zfs_snapshot_gc_with(
                &args,
                &runner,
                &DirectZfsGcDestroyer { runner: &runner },
                &recorded,
            )
            .expect("gc report");
            assert!(
                report.candidates.is_empty(),
                "{recorded:?}: {:?}",
                report.candidates
            );
            assert!(
                report.protected.iter().all(|resource| resource.protection.contains(kept)),
                "{recorded:?}: {:?}",
                report.protected
            );
            assert!(
                runner.commands().is_empty(),
                "{recorded:?}: {:?}",
                runner.commands()
            );
        }

        let runner = expired_branch_workspace();
        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert_eq!(
            runner.commands(),
            vec![
                vec!["unmount", "zfs_root/root/home-ah_branch_branch-c63067ea"],
                vec!["destroy", "zfs_root/root/home-ah_branch_branch-c63067ea"],
                vec!["destroy", "zfs_root/root/home@ah_snapshot_branch-c63067ea"],
            ],
            "{:?}",
            report.protected
        );
    }

    /// Without the flag the clone-before-snapshot closure the other tests
    /// destroy is kept whole, whatever the catalog says.
    #[test]
    #[serial_test::parallel(env)]
    fn without_the_flag_a_deleted_branchs_closure_is_kept_too() {
        let _log = test_log("reaper-flag-off-closure");
        let runner = expired_branch_workspace();
        let mut args = default_zfs_gc_args(true);
        args.include_branch_clones = false;
        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert!(report.candidates.is_empty(), "{:?}", report.candidates);
        assert!(runner.commands().is_empty(), "{:?}", runner.commands());
    }

    /// The catalog is read at the real SQLite file boundary, read-only. A
    /// path with no database yields `Unread` and leaves no file behind (the
    /// daemon's own open would create and migrate an empty database there,
    /// whose empty catalog would let every branch workspace be selected); a
    /// file without the catalog's table is `Unread` too; a real catalog gives
    /// its live and deleted branches.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_branch_catalog_is_read_from_the_file_read_only_and_never_created() {
        let dir = tempfile::tempdir().unwrap();

        let missing = dir.path().join("daemon.sqlite");
        assert_eq!(
            recorded_branches_at(&missing).await,
            RecordedBranches::Unread
        );
        assert!(
            !missing.exists(),
            "reading the catalog created {}",
            missing.display()
        );
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(
            left.is_empty(),
            "reading a missing catalog left files behind: {left:?}"
        );

        let foreign = dir.path().join("foreign.sqlite");
        {
            let db = ah_local_db::Database::open_sqlite_path(
                &foreign,
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .unwrap();
            sqlx::query("DROP TABLE branch_workspaces").execute(db.pool()).await.unwrap();
            db.pool().close().await;
        }
        assert_eq!(
            recorded_branches_at(&foreign).await,
            RecordedBranches::Unread
        );

        let real = dir.path().join("real.sqlite");
        {
            let db =
                ah_local_db::Database::open_sqlite_path(&real, &ah_local_db::PoolConfig::default())
                    .await
                    .unwrap();
            let store = ah_local_db::BranchWorkspaceStore::new(db.pool());
            for id in ["branch-live", "branch-gone"] {
                store
                    .record(&ah_local_db::NewBranchWorkspace {
                        branch_id: id,
                        name: None,
                        exec_path: "/tmp/ah-zfs-clones/clone/repo",
                        source_path: "/srv/repo",
                        workspace_root: None,
                        provider: "zfs",
                        working_copy: "cow-overlay",
                        cleanup_token: None,
                        task_branch: None,
                        parent_branch_id: None,
                        created_by_session: None,
                        interpose: None,
                    })
                    .await
                    .unwrap();
            }
            assert!(store.mark_deleted("branch-gone").await.unwrap());
            db.pool().close().await;
        }
        assert_eq!(
            recorded_branches_at(&real).await,
            RecordedBranches::Read {
                live: ["branch-live".to_string()].into_iter().collect(),
                deleted: ["branch-gone".to_string()].into_iter().collect(),
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_uses_canonical_default_deployment_id() {
        let _log = test_log("canonical-default-deployment");
        assert_eq!(DEFAULT_AH_DEPLOYMENT_ID, "ah-local");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn system_zfs_gc_runner_falls_back_to_sudo_for_list() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        let argv_log = temp.path().join("argv.log");
        write_fake_zfs_and_sudo(&fake_bin, &argv_log);
        let _path_guard = fake_zfs_sudo_path_guard(&fake_bin);
        let _log_guard = EnvVarGuard::set_os("AH_FAKE_ZFS_ARGV_LOG", argv_log.as_os_str().into());

        let output = SystemZfsGcCommandRunner::non_root_for_tests()
            .zfs_list("snapshot")
            .expect("sudo fallback should list snapshots");
        let argv = std::fs::read_to_string(&argv_log).expect("read argv log");
        let test_log_path = write_test_log(
            "sudo-list-fallback",
            &format!("output={output:?}\nargv=\n{argv}"),
        );

        assert_eq!(output, "pool/work@ah_snapshot_sudo\t4K\t1\n");
        assert!(
            argv.lines()
                .any(|line| line == "zfs\tlist\t-H\t-p\t-t\tsnapshot\t-o\tname,used,creation"),
            "direct zfs list should be attempted first; log={}",
            test_log_path.display()
        );
        assert!(
            argv.lines().any(|line| {
                line == "sudo\t-n\tzfs\tlist\t-H\t-p\t-t\tsnapshot\t-o\tname,used,creation"
            }),
            "sudo -n fallback should retry zfs list; log={}",
            test_log_path.display()
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn system_zfs_gc_runner_falls_back_to_sudo_for_destroy() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        let argv_log = temp.path().join("argv.log");
        write_fake_zfs_and_sudo(&fake_bin, &argv_log);
        let _path_guard = fake_zfs_sudo_path_guard(&fake_bin);
        let _log_guard = EnvVarGuard::set_os("AH_FAKE_ZFS_ARGV_LOG", argv_log.as_os_str().into());

        SystemZfsGcCommandRunner::non_root_for_tests()
            // A test-pool name: under the test harness this runner refuses any
            // other before running `zfs` (see the next test).
            .zfs_run(&["destroy", "pool/AH_test_zfs/work@ah_snapshot_sudo"])
            .expect("sudo fallback should destroy snapshot");
        let argv = std::fs::read_to_string(&argv_log).expect("read argv log");
        let test_log_path = write_test_log("sudo-destroy-fallback", &format!("argv=\n{argv}"));

        assert!(
            argv.lines()
                .any(|line| line == "zfs\tdestroy\tpool/AH_test_zfs/work@ah_snapshot_sudo"),
            "direct zfs destroy should be attempted first; log={}",
            test_log_path.display()
        );
        assert!(
            argv.lines().any(
                |line| line == "sudo\t-n\tzfs\tdestroy\tpool/AH_test_zfs/work@ah_snapshot_sudo"
            ),
            "sudo -n fallback should retry zfs destroy; log={}",
            test_log_path.display()
        );
    }

    /// T: under the test harness the direct destroy path refuses a dataset
    /// outside the ZFS test pool before running `zfs` or `sudo` at all.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn system_zfs_gc_runner_refuses_a_real_dataset_under_the_test_harness() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        let argv_log = temp.path().join("argv.log");
        write_fake_zfs_and_sudo(&fake_bin, &argv_log);
        let _path_guard = fake_zfs_sudo_path_guard(&fake_bin);
        let _log_guard = EnvVarGuard::set_os("AH_FAKE_ZFS_ARGV_LOG", argv_log.as_os_str().into());
        let _harness = EnvVarGuard::set_os("AH_TEST_HARNESS", "1".into());

        let error = SystemZfsGcCommandRunner::non_root_for_tests()
            .zfs_run(&["destroy", "zfs_root/root/home@ah_snapshot_x"])
            .expect_err("a home snapshot must not be destroyed from a test");
        assert!(
            error.contains("not a dataset of the ZFS test pool"),
            "{error}"
        );
        let argv = std::fs::read_to_string(&argv_log).unwrap_or_default();
        assert!(argv.is_empty(), "nothing may run: {argv}");
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn system_zfs_gc_runner_requests_exact_authority_values_and_sources() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_lock = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        let argv_log = temp.path().join("argv.log");
        write_fake_zfs_and_sudo(&fake_bin, &argv_log);
        let _path_guard = fake_zfs_sudo_path_guard(&fake_bin);
        let _log_guard = EnvVarGuard::set_os("AH_FAKE_ZFS_ARGV_LOG", argv_log.as_os_str().into());
        let name = "pool/work@manual";

        SystemZfsGcCommandRunner::non_root_for_tests()
            .zfs_get_authority(name)
            .expect("sudo fallback should inspect local property sources");
        let argv = std::fs::read_to_string(&argv_log).expect("read argv log");
        let log = write_test_log("sudo-authority-argv", &argv);
        assert!(
            argv.lines().any(|line| {
                line == "zfs\tget\t-H\t-p\t-o\tproperty,value,source\tah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle,origin,creation\tpool/work@manual"
            }),
            "exact direct authority argv missing; log={}",
            log.display()
        );
        assert!(
            argv.lines().any(|line| {
                line == "sudo\t-n\tzfs\tget\t-H\t-p\t-o\tproperty,value,source\tah:owner,ah:branch,ah:lease-id,ah:lease-expires,ah:lifecycle,origin,creation\tpool/work@manual"
            }),
            "exact sudo authority argv missing; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_uses_lifecycle_not_session_or_branch_names() {
        let _log = test_log("lifecycle-not-session-or-branch-name");
        let old = old_zfs_creation_epoch();
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!(
                    "rpool/ds-ah_clone_ah_1\t128K\t{old}\n\
                     rpool/ds-ah_branch_ah_2\t256K\t{old}\n\
                     rpool/ds-normal\t512K\t{old}\n"
                ),
            )
            .with_list(
                "snapshot",
                &format!(
                    "rpool/ds@ah_snapshot_ah_1\t4K\t{old}\n\
                     rpool/ds@ah_session_ah_2\t8K\t{old}\n\
                     rpool/ds@manual\t16K\t{old}\n"
                ),
            );
        let args = default_zfs_gc_args(false);

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        let names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();

        assert!(
            names.is_empty(),
            "names without exact origin closure are not authority"
        );
        assert_eq!(report.protected.len(), 6);
        assert!(report.dry_run);
        assert!(runner.commands().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_branch_clone_flag_does_not_authorize_name_only_cleanup() {
        let _log = test_log("branch-clone-flag-not-authority");
        let old = old_zfs_creation_epoch();
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!(
                    "rpool/ds-ah_clone_ah_1\t128K\t{old}\n\
                     rpool/ds-ah_branch_ah_2\t256K\t{old}\n"
                ),
            )
            .with_list("snapshot", "");
        let mut args = default_zfs_gc_args(false);
        args.include_branch_clones = true;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        let names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();

        assert!(names.is_empty());
        assert_eq!(report.protected.len(), 2);
        assert!(runner.commands().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_dataset_prefix_filters_candidates() {
        let _log = test_log("dataset-prefix");
        let old = old_zfs_creation_epoch();
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!(
                    "rpool/keep-ah_clone_ah_1\t128K\t{old}\n\
                     rpool/drop-ah_clone_ah_2\t256K\t{old}\n\
                     rpool/keep-production-ah_clone_ah_3\t512K\t{old}\n"
                ),
            )
            .with_list(
                "snapshot",
                &format!(
                    "rpool/keep@ah_snapshot_ah_1\t4K\t{old}\n\
                     rpool/drop@ah_snapshot_ah_2\t8K\t{old}\n\
                     rpool/keep-production@ah_snapshot_ah_3\t16K\t{old}\n"
                ),
            )
            .with_origin("rpool/keep-ah_clone_ah_1", "rpool/keep@ah_snapshot_ah_1")
            .with_origin(
                "rpool/keep-production-ah_clone_ah_3",
                "rpool/keep-production@ah_snapshot_ah_3",
            );
        let mut args = default_zfs_gc_args(false);
        args.dataset_prefixes = vec!["rpool/keep".to_string()];

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        let names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();

        assert_eq!(
            names,
            vec!["rpool/keep-ah_clone_ah_1", "rpool/keep@ah_snapshot_ah_1"],
            "a hyphen-adjacent dataset must not escape the exact configured scope"
        );
    }

    /// The two fixtures sanitize to the same prefix (mirrors
    /// `zfs_clone_mount_component_separates_a_legacy_hash_collision`), so only
    /// the `-{sha256}` suffix tells the daemon-created directories apart.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_mountpoint_matches_daemon_naming_including_hash_suffix() {
        let prefix = format!("pool/{}", "x".repeat(140));
        let first = format!("{prefix}-50007");
        let second = format!("{prefix}-55626");
        let root = PathBuf::from(AH_ZFS_TEMP_MOUNT_ROOT);

        for dataset in [&first, &second] {
            assert_eq!(
                zfs_temp_mountpoint_in(&root, dataset),
                root.join(zfs_clone_mount_component(dataset))
            );
        }
        assert_ne!(
            zfs_temp_mountpoint_in(&root, &first),
            zfs_temp_mountpoint_in(&root, &second)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_removes_the_daemon_created_mountpoint_and_tolerates_a_missing_one() {
        let prefix = format!("pool/{}", "x".repeat(140));
        let first = format!("{prefix}-50007");
        let second = format!("{prefix}-55626");
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let first_dir = root.join(zfs_clone_mount_component(&first));
        let second_dir = root.join(zfs_clone_mount_component(&second));
        std::fs::create_dir_all(&first_dir).unwrap();
        std::fs::create_dir_all(&second_dir).unwrap();

        remove_zfs_temp_mountpoint_in(root, &first);
        assert!(
            !first_dir.exists(),
            "the destroyed clone's directory must go"
        );
        assert!(
            second_dir.exists(),
            "a same-prefix sibling must be untouched"
        );

        remove_zfs_temp_mountpoint_in(root, &first);
        remove_zfs_temp_mountpoint_in(root, "pool/never-created");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_sweep_reclaims_only_empty_orphaned_mountpoints() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let live = "pool/live-ah_clone_ah_1".to_string();
        let live_dir = root.join(zfs_clone_mount_component(&live));
        let orphan_dir = root.join(zfs_clone_mount_component("pool/gone-ah_clone_ah_2"));
        let occupied_dir = root.join(zfs_clone_mount_component("pool/gone-ah_clone_ah_3"));
        let stray_file = root.join("not-a-directory");
        std::fs::create_dir_all(&live_dir).unwrap();
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::create_dir_all(occupied_dir.join("work")).unwrap();
        std::fs::write(&stray_file, b"").unwrap();

        let reclaimed = sweep_orphaned_temporary_zfs_mountpoints_in(
            root,
            std::slice::from_ref(&live),
            Duration::ZERO,
        );

        assert_eq!(reclaimed, vec![orphan_dir.clone()]);
        assert!(
            !orphan_dir.exists(),
            "an empty dir with no dataset is swept"
        );
        assert!(
            live_dir.exists(),
            "a dir whose dataset still exists is kept"
        );
        assert!(occupied_dir.exists(), "a non-empty dir is kept");
        assert!(stray_file.exists(), "non-directories are ignored");

        let again = sweep_orphaned_temporary_zfs_mountpoints_in(
            root,
            std::slice::from_ref(&live),
            Duration::ZERO,
        );
        assert!(again.is_empty(), "the sweep is idempotent");
        assert!(
            sweep_orphaned_temporary_zfs_mountpoints_in(&root.join("missing"), &[], Duration::ZERO)
                .is_empty(),
            "a missing mount root is not an error"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_sweep_leaves_recent_orphaned_mountpoints_alone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let fresh_dir = root.join(zfs_clone_mount_component("pool/fresh-ah_clone_ah_1"));
        let stale_dir = root.join(zfs_clone_mount_component("pool/stale-ah_clone_ah_2"));
        std::fs::create_dir_all(&fresh_dir).unwrap();
        std::fs::create_dir_all(&stale_dir).unwrap();
        std::fs::File::open(&stale_dir)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();

        let reclaimed =
            sweep_orphaned_temporary_zfs_mountpoints_in(root, &[], ZFS_ORPHAN_MOUNTPOINT_MIN_AGE);

        assert_eq!(reclaimed, vec![stale_dir.clone()]);
        assert!(!stale_dir.exists(), "an old orphan is swept");
        assert!(
            fresh_dir.exists(),
            "a just-created dir may be mid-mount and is kept"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_apply_sweeps_orphaned_mountpoints_from_the_mount_root() {
        let _log = test_log("orphan-sweep");
        // Too new to destroy, so the dataset survives the run and its directory
        // must survive the sweep.
        let recent = recent_zfs_creation_epoch();
        let live = "rpool/ds-ah_clone_ah_1";
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", &format!("{live}\t128K\t{recent}\n"))
            .with_list("snapshot", "");
        let root = zfs_temp_mount_root();
        let live_dir = root.join(zfs_clone_mount_component(live));
        let orphan_dir = root.join(zfs_clone_mount_component("rpool/ds-ah_clone_ah_gone"));
        std::fs::create_dir_all(&live_dir).unwrap();
        std::fs::create_dir_all(&orphan_dir).unwrap();
        let stale = SystemTime::now() - Duration::from_secs(3600);
        for dir in [&live_dir, &orphan_dir] {
            std::fs::File::open(dir).unwrap().set_modified(stale).unwrap();
        }

        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).unwrap();

        assert!(!report.dry_run);
        assert!(!orphan_dir.exists(), "the apply run reclaims the orphan");
        assert!(live_dir.exists(), "the live clone's directory is kept");
        let _ = std::fs::remove_dir(&live_dir);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_apply_destroys_clones_before_snapshots() {
        let _log = test_log("destroy-order");
        let old = old_zfs_creation_epoch();
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!("rpool/ds-ah_clone_ah_1\t128K\t{old}\n"),
            )
            .with_list(
                "snapshot",
                &format!("rpool/ds@ah_snapshot_ah_1\t4K\t{old}\n"),
            )
            .with_origin("rpool/ds-ah_clone_ah_1", "rpool/ds@ah_snapshot_ah_1");
        let args = default_zfs_gc_args(true);

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        assert!(
            report.protected.is_empty(),
            "old resources should not be protected: {:?}",
            report.protected
        );
        assert_eq!(
            runner.commands(),
            vec![
                vec!["unmount", "rpool/ds-ah_clone_ah_1"],
                vec!["destroy", "rpool/ds-ah_clone_ah_1"],
                vec!["destroy", "rpool/ds@ah_snapshot_ah_1"],
            ]
        );
        assert_eq!(
            report
                .destroyed
                .iter()
                .map(|resource| resource.name.as_str())
                .collect::<Vec<_>>(),
            vec!["rpool/ds-ah_clone_ah_1", "rpool/ds@ah_snapshot_ah_1"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_apply_revalidates_authority_before_mutation() {
        let log = write_test_log(
            "apply-revalidates-authority",
            "a lease change after selection must prevent every destructive command\n",
        );
        let old = old_zfs_creation_epoch();
        let future = (chrono::Utc::now() + chrono::Duration::hours(2)).timestamp();
        let clone = "rpool/ds-ah_clone_ah_1";
        let snapshot = "rpool/ds@ah_snapshot_ah_1";
        let initial = local_gc_authority(
            "branch-test",
            "ah-local",
            "lease-test",
            "1",
            "ephemeral-workspace",
            None,
        );
        let renewed = local_gc_authority(
            "branch-test",
            "ah-local",
            "lease-test",
            &future.to_string(),
            "ephemeral-workspace",
            None,
        );
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", &format!("{clone}\t128K\t{old}\n"))
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_origin(clone, snapshot)
            .with_authority_sequence(clone, vec![initial, renewed]);

        let report =
            run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("fail-closed report");

        assert!(
            runner.commands().is_empty(),
            "authority changed after selection, but mutation was attempted; log={}",
            log.display()
        );
        assert!(report.destroyed.is_empty(), "log={}", log.display());
        assert_eq!(
            report.errors.iter().map(|error| error.operation.as_str()).collect::<Vec<_>>(),
            vec!["revalidate-clone", "destroy-snapshot"],
            "the changed clone and its origin must both remain protected; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_protects_active_leases_partial_metadata_and_non_ah_names() {
        let _log = test_log("lease-and-ownership-protection");
        let old = old_zfs_creation_epoch();
        let future = (chrono::Utc::now() + chrono::Duration::hours(2)).timestamp();
        let runner = FakeZfsRunner::default()
            .with_raw_list(
                "filesystem",
                &format!(
                    "rpool/ds-ah_clone_live\t128K\tbranch-live\tah-local\tlease-live\t{future}\tephemeral-workspace\t{old}\n\
                     rpool/ds-ah_clone_partial\t128K\tbranch-partial\tah-local\t-\t-\tephemeral-workspace\t{old}\n\
                     rpool/ds-ah_clone_user\t128K\t-\t-\t-\t-\tephemeral-workspace\t{old}\n"
                ),
            )
            .with_raw_list("snapshot", "");
        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("gc report");

        assert!(
            report.candidates.is_empty(),
            "nothing unsafe may be selected"
        );
        assert!(
            report.destroyed.is_empty(),
            "nothing unsafe may be destroyed"
        );
        assert!(
            runner.commands().is_empty(),
            "no destructive command may run"
        );
        assert_eq!(report.protected.len(), 3);
        assert!(report.protected.iter().any(|p| p.protection.contains("active AH lease")));
        assert!(report.protected.iter().any(|p| p.protection.contains("missing")));
        assert!(report.protected.iter().any(|p| p.protection.contains("active AH lease")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_lifecycle_protects_retained_snapshots_until_explicitly_included() {
        let log = write_test_log(
            "retained-lifecycle-protection",
            "retained snapshots are protected by lifecycle, not snapshot spelling\n",
        );
        let old = old_zfs_creation_epoch();
        let snapshot = "rpool/ds@manual-label";
        let row = format!(
            "{snapshot}\t4K\tbranch\tah-local\tretained-lease\t1\tretained-snapshot\t{old}\n"
        );
        let runner = FakeZfsRunner::default()
            .with_raw_list("filesystem", "")
            .with_raw_list("snapshot", &row);
        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("gc report");
        assert!(report.candidates.is_empty(), "log={}", log.display());
        assert_eq!(report.protected.len(), 1, "log={}", log.display());
        assert!(report.protected[0].protection.contains("retained SnapshotRef"));
        assert!(runner.commands().is_empty(), "log={}", log.display());

        let mut args = default_zfs_gc_args(true);
        args.include_session_snapshots = true;
        let runner = FakeZfsRunner::default()
            .with_raw_list("filesystem", "")
            .with_raw_list("snapshot", &row);
        let report = run_zfs_snapshot_gc(&args, &runner).expect("explicit retained gc report");
        assert_eq!(
            report
                .destroyed
                .iter()
                .map(|resource| resource.name.as_str())
                .collect::<Vec<_>>(),
            vec![snapshot],
            "explicit include must act on retained lifecycle regardless of name; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_ephemeral_branch_named_clone_uses_lifecycle_and_precedes_origin() {
        let log = write_test_log(
            "ephemeral-branch-clone-lifecycle",
            "branch-looking ephemeral clone is eligible without name flag and destroyed before origin\n",
        );
        let old = old_zfs_creation_epoch();
        let clone = "rpool/ds-ah_branch_from_retained";
        let snapshot = "rpool/ds@not-an-ah-name";
        let runner = FakeZfsRunner::default()
            .with_raw_list(
                "filesystem",
                &format!("{clone}\t4K\tbranch\tah-local\tclosure\t1\tephemeral-workspace\t{old}\n"),
            )
            .with_raw_list(
                "snapshot",
                &format!(
                    "{snapshot}\t4K\tbranch\tah-local\tclosure\t1\tephemeral-workspace\t{old}\n"
                ),
            )
            .with_origin(clone, snapshot);
        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("gc report");
        assert_eq!(
            runner.commands(),
            vec![
                vec!["unmount", clone],
                vec!["destroy", clone],
                vec!["destroy", snapshot],
            ],
            "lifecycle, not the branch-looking name, authorizes closure cleanup; log={}",
            log.display()
        );
        assert_eq!(report.protected.len(), 0, "log={}", log.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_unknown_lifecycle_is_never_authorized_by_ah_name() {
        let _log = test_log("unknown-lifecycle-name-not-authority");
        let old = old_zfs_creation_epoch();
        let runner = FakeZfsRunner::default()
            .with_raw_list("filesystem", &format!(
                "rpool/ds-ah_clone_looks_owned\t4K\tbranch\tah-local\tlease\t1\tunknown\t{old}\n"
            ))
            .with_raw_list("snapshot", "");
        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("gc report");
        assert!(report.candidates.is_empty());
        assert_eq!(report.protected.len(), 1);
        assert!(report.protected[0].protection.contains("unknown ah:lifecycle"));
        assert!(runner.commands().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_apply_skips_too_recent_resources() {
        let _log = test_log("apply-skips-too-recent");
        let old = old_zfs_creation_epoch();
        let recent = recent_zfs_creation_epoch();
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!(
                    "rpool/ds-ah_clone_old\t128K\t{old}\n\
                     rpool/ds-ah_clone_recent\t256K\t{recent}\n"
                ),
            )
            .with_list(
                "snapshot",
                &format!(
                    "rpool/ds@ah_snapshot_old\t4K\t{old}\n\
                     rpool/ds@ah_snapshot_recent\t4K\t{recent}\n"
                ),
            )
            .with_origin("rpool/ds-ah_clone_old", "rpool/ds@ah_snapshot_old")
            .with_origin("rpool/ds-ah_clone_recent", "rpool/ds@ah_snapshot_recent");
        let args = default_zfs_gc_args(true);

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        assert_eq!(
            runner.commands(),
            vec![
                vec!["unmount", "rpool/ds-ah_clone_old"],
                vec!["destroy", "rpool/ds-ah_clone_old"],
                vec!["destroy", "rpool/ds@ah_snapshot_old"],
            ]
        );
        assert_eq!(
            report
                .destroyed
                .iter()
                .map(|resource| resource.name.as_str())
                .collect::<Vec<_>>(),
            vec!["rpool/ds-ah_clone_old", "rpool/ds@ah_snapshot_old"]
        );
        assert_eq!(
            report
                .protected
                .iter()
                .map(|protected| protected.resource.name.as_str())
                .collect::<Vec<_>>(),
            vec!["rpool/ds-ah_clone_recent", "rpool/ds@ah_snapshot_recent"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_apply_protects_missing_or_unparseable_creation_times() {
        let _log = test_log("apply-protects-missing-unparseable");
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", "rpool/ds-ah_clone_missing\t128K\n")
            .with_list(
                "snapshot",
                "rpool/ds@ah_snapshot_bad\t4K\tnot-a-timestamp\n\
                 rpool/ds@ah_snapshot_negative\t4K\t-1\n\
                 rpool/ds@ah_snapshot_zero\t4K\t0\n",
            );
        let args = default_zfs_gc_args(true);

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert_eq!(report.candidates, vec![]);
        assert_eq!(report.destroyed, vec![]);
        assert_eq!(report.errors, vec![]);
        assert_eq!(runner.commands(), Vec::<Vec<String>>::new());
        assert_eq!(
            report
                .protected
                .iter()
                .map(|protected| protected.resource.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "rpool/ds-ah_clone_missing",
                "rpool/ds@ah_snapshot_bad",
                "rpool/ds@ah_snapshot_negative",
                "rpool/ds@ah_snapshot_zero",
            ]
        );
        assert_eq!(
            report
                .protected
                .iter()
                .map(|protected| {
                    (
                        protected.resource.name.as_str(),
                        protected.protection.as_str(),
                    )
                })
                .collect::<Vec<_>>(),
            vec![
                (
                    "rpool/ds-ah_clone_missing",
                    "creation is missing on rpool/ds-ah_clone_missing",
                ),
                (
                    "rpool/ds@ah_snapshot_bad",
                    "creation is malformed or non-positive on rpool/ds@ah_snapshot_bad",
                ),
                (
                    "rpool/ds@ah_snapshot_negative",
                    "creation is malformed or non-positive on rpool/ds@ah_snapshot_negative",
                ),
                (
                    "rpool/ds@ah_snapshot_zero",
                    "creation is malformed or non-positive on rpool/ds@ah_snapshot_zero",
                ),
            ],
            "invalid timestamps must remain protected: {:?}",
            report.protected,
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_min_age_zero_still_requires_valid_creation_timestamps() {
        let _log = test_log("min-age-zero");
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", "rpool/ds-ah_clone_now\t128K\tbad-creation\n")
            .with_list("snapshot", "rpool/ds@ah_snapshot_now\t4K\n");
        let mut args = default_zfs_gc_args(true);
        args.min_age_hours = 0;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert!(report.errors.is_empty());
        assert_eq!(report.protected.len(), 2);
        assert!(report.destroyed.is_empty());
        assert!(runner.commands().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_rejects_inherited_authority_without_destructive_commands() {
        let log = write_test_log(
            "inherited-authority-no-command",
            "all deletion-authority properties must be locally set\n",
        );
        let old = old_zfs_creation_epoch();
        let snapshot = "rpool/ds@manual";
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", "")
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_authority(
                snapshot,
                &local_gc_authority(
                    "branch",
                    "ah-local",
                    "lease",
                    "1",
                    "retained-snapshot",
                    Some("inherited from rpool"),
                ),
            );
        let mut args = default_zfs_gc_args(true);
        args.include_session_snapshots = true;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("fail-closed report");
        assert!(report.candidates.is_empty(), "log={}", log.display());
        assert_eq!(report.protected.len(), 1, "log={}", log.display());
        assert!(report.protected[0].protection.contains("inherited"));
        assert!(runner.commands().is_empty(), "log={}", log.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_rejects_default_received_and_duplicate_authority_without_commands() {
        let log = write_test_log(
            "nonlocal-duplicate-authority-no-command",
            "default, received, and duplicate property rows fail closed\n",
        );
        let old = old_zfs_creation_epoch();
        let snapshot = "rpool/ds@manual";
        for authority in [
            local_gc_authority(
                "branch",
                "ah-local",
                "lease",
                "1",
                "retained-snapshot",
                Some("default"),
            ),
            local_gc_authority(
                "branch",
                "ah-local",
                "lease",
                "1",
                "retained-snapshot",
                Some("received"),
            ),
            format!(
                "{}ah:owner\tah-local\tlocal\n",
                local_gc_authority(
                    "branch",
                    "ah-local",
                    "lease",
                    "1",
                    "retained-snapshot",
                    None,
                )
            ),
        ] {
            let runner = FakeZfsRunner::default()
                .with_list("filesystem", "")
                .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
                .with_authority(snapshot, &authority);
            let mut args = default_zfs_gc_args(true);
            args.include_session_snapshots = true;

            let report = run_zfs_snapshot_gc(&args, &runner).expect("fail-closed report");
            assert!(report.candidates.is_empty(), "log={}", log.display());
            assert_eq!(report.protected.len(), 1, "log={}", log.display());
            assert!(
                runner.commands().is_empty(),
                "invalid authority must issue no mutating command; log={}",
                log.display()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_rejects_zero_negative_and_malformed_expiries_without_commands() {
        let log = write_test_log(
            "invalid-expiries-no-command",
            "zero, negative, and malformed lease expiries fail closed\n",
        );
        let old = old_zfs_creation_epoch();
        let names = ["rpool/ds@zero", "rpool/ds@negative", "rpool/ds@malformed"];
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", "")
            .with_list(
                "snapshot",
                &format!(
                    "{}\t4K\t{old}\n{}\t4K\t{old}\n{}\t4K\t{old}\n",
                    names[0], names[1], names[2]
                ),
            )
            .with_authority(
                names[0],
                &local_gc_authority("branch", "ah-local", "zero", "0", "retained-snapshot", None),
            )
            .with_authority(
                names[1],
                &local_gc_authority(
                    "branch",
                    "ah-local",
                    "negative",
                    "-1",
                    "retained-snapshot",
                    None,
                ),
            )
            .with_authority(
                names[2],
                &local_gc_authority(
                    "branch",
                    "ah-local",
                    "malformed",
                    "bad",
                    "retained-snapshot",
                    None,
                ),
            );
        let mut args = default_zfs_gc_args(true);
        args.include_session_snapshots = true;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("fail-closed report");
        assert!(report.candidates.is_empty(), "log={}", log.display());
        assert_eq!(report.protected.len(), 3, "log={}", log.display());
        assert!(
            report
                .protected
                .iter()
                .all(|protected| { protected.protection.contains("malformed or non-positive") })
        );
        assert!(runner.commands().is_empty(), "log={}", log.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_rejects_clone_origin_identity_mismatch_without_commands() {
        let log = write_test_log(
            "origin-identity-mismatch-no-command",
            "origin relation cannot pair resources with different exact identity\n",
        );
        let old = old_zfs_creation_epoch();
        let clone = "rpool/ds-any-name";
        let snapshot = "rpool/ds@any-name";
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", &format!("{clone}\t4K\t{old}\n"))
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_origin(clone, snapshot)
            .with_authority(
                snapshot,
                &local_gc_authority(
                    "different-branch",
                    "ah-local",
                    "lease-test",
                    "1",
                    "ephemeral-workspace",
                    None,
                ),
            );

        let report =
            run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("fail-closed report");
        assert!(report.candidates.is_empty(), "log={}", log.display());
        assert_eq!(report.protected.len(), 2, "log={}", log.display());
        assert!(runner.commands().is_empty(), "log={}", log.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_rejects_multiple_clones_for_one_origin_without_commands() {
        let log = write_test_log(
            "multiple-clones-one-origin-no-command",
            "pair cleanup requires one exact clone and one exact origin\n",
        );
        let old = old_zfs_creation_epoch();
        let clone_a = "rpool/ds-clone-a";
        let clone_b = "rpool/ds-clone-b";
        let snapshot = "rpool/ds@origin";
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!("{clone_a}\t4K\t{old}\n{clone_b}\t4K\t{old}\n"),
            )
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_origin(clone_a, snapshot)
            .with_origin(clone_b, snapshot);

        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner)
            .expect("ambiguous closure report");
        assert!(report.candidates.is_empty(), "log={}", log.display());
        assert_eq!(report.protected.len(), 3, "log={}", log.display());
        assert!(runner.commands().is_empty(), "log={}", log.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_rejects_duplicate_and_ambiguous_list_rows_without_commands() {
        let log = write_test_log(
            "duplicate-ambiguous-list-no-command",
            "duplicate names and extra tab fields must abort before mutation\n",
        );
        let old = old_zfs_creation_epoch();
        for output in [
            format!("rpool/ds@same\t4K\t{old}\nrpool/ds@same\t4K\t{old}\n"),
            format!("rpool/ds@same\t4K\t{old}\textra\n"),
        ] {
            let runner = FakeZfsRunner::default()
                .with_list("filesystem", "")
                .with_raw_list("snapshot", &output);
            let error = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner)
                .expect_err("ambiguous list output must fail closed");
            assert!(
                error.to_string().contains("ZFS list row"),
                "unexpected parse error: {error}; log={}",
                log.display()
            );
            assert!(
                runner.commands().is_empty(),
                "list ambiguity must issue no mutating command; log={}",
                log.display()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_protected_clone_makes_shared_origin_closure_non_deletable() {
        let log = write_test_log(
            "protected-clone-shared-origin-no-command",
            "a foreign clone sharing an origin protects every member before mutation\n",
        );
        let old = old_zfs_creation_epoch();
        let clone = "rpool/ds-clone";
        let foreign_clone = "rpool/ds-foreign-clone";
        let snapshot = "rpool/ds@origin";
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!("{clone}\t4K\t{old}\n{foreign_clone}\t4K\t{old}\n"),
            )
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_origin(clone, snapshot)
            .with_origin(foreign_clone, snapshot)
            .with_authority(
                foreign_clone,
                &local_gc_authority(
                    "branch-test",
                    "foreign-deployment",
                    "lease-test",
                    "1",
                    "ephemeral-workspace",
                    None,
                ),
            );

        let report =
            run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("mixed closure report");
        assert!(report.candidates.is_empty(), "log={}", log.display());
        assert_eq!(report.protected.len(), 3, "log={}", log.display());
        assert!(
            runner.commands().is_empty(),
            "mixed closure must issue no mutating command; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_clone_failure_never_attempts_origin_destroy() {
        let log = write_test_log(
            "clone-failure-preserves-origin",
            "partial clone failure must stop before the origin destroy command\n",
        );
        let old = old_zfs_creation_epoch();
        let clone = "rpool/ds-clone";
        let snapshot = "rpool/ds@origin";
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", &format!("{clone}\t4K\t{old}\n"))
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_origin(clone, snapshot)
            .with_failure(&["destroy", clone], "simulated clone destroy failure");

        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner)
            .expect("partial failure report");
        assert_eq!(
            runner.commands(),
            vec![vec!["unmount", clone], vec!["destroy", clone]],
            "origin destroy must not be attempted; log={}",
            log.display()
        );
        assert_eq!(report.errors.len(), 2, "log={}", log.display());
        assert!(report.destroyed.is_empty(), "log={}", log.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_min_age_zero_with_valid_timestamp_deletes_exact_pair() {
        let log = write_test_log(
            "min-age-zero-valid-pair",
            "zero removes only the duration threshold\n",
        );
        let now = chrono::Utc::now().timestamp();
        let clone = "rpool/ds-clone";
        let snapshot = "rpool/ds@origin";
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", &format!("{clone}\t4K\t{now}\n"))
            .with_list("snapshot", &format!("{snapshot}\t4K\t{now}\n"))
            .with_origin(clone, snapshot);
        let mut args = default_zfs_gc_args(true);
        args.min_age_hours = 0;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("valid immediate cleanup");
        assert!(report.protected.is_empty(), "log={}", log.display());
        assert_eq!(
            runner.commands(),
            vec![
                vec!["unmount", clone],
                vec!["destroy", clone],
                vec!["destroy", snapshot],
            ],
            "log={}",
            log.display()
        );
    }

    /// An orphaned origin fixture: the ephemeral snapshot AH plans for
    /// `branch` on `rpool/ds`, its clone gone, its lease expired, old enough.
    fn orphaned_origin_runner(snapshot: &str, branch: &str, lease_id: &str) -> FakeZfsRunner {
        let old = old_zfs_creation_epoch();
        FakeZfsRunner::default()
            .with_list("filesystem", "")
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_authority(
                snapshot,
                &local_gc_authority(
                    branch,
                    "ah-local",
                    lease_id,
                    "1",
                    "ephemeral-workspace",
                    None,
                ),
            )
    }

    /// issues/2026-10-29: an expired, AH-owned, ephemeral origin snapshot
    /// whose clone is gone was reported "incomplete or mixed ephemeral
    /// closure" on every pass and never reaped. It is now a standalone
    /// candidate, destroyed alone and exactly.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_reaps_an_orphaned_ephemeral_origin_whose_clone_is_gone() {
        let log = write_test_log(
            "orphaned-origin-reaped",
            "an AH origin snapshot with no clone is destroyed alone\n",
        );
        let snapshot = "rpool/ds@ah_snapshot_branch-orphan";
        let runner =
            orphaned_origin_runner(snapshot, "branch-orphan", "zfs-workspace:branch-orphan");

        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("gc");
        assert!(
            report.protected.is_empty(),
            "{report:?}; log={}",
            log.display()
        );
        assert_eq!(report.candidates.len(), 1, "log={}", log.display());
        assert!(
            report.candidates[0].orphaned_origin,
            "log={}",
            log.display()
        );
        assert_eq!(
            runner.commands(),
            vec![vec!["destroy", snapshot]],
            "log={}",
            log.display()
        );
        assert!(
            report.errors.is_empty(),
            "{:?}; log={}",
            report.errors,
            log.display()
        );
    }

    /// Without a clone to pair with, AH properties alone are not enough: the
    /// snapshot must also carry the name and lease id AH plans for the origin
    /// of its own branch.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_protects_a_lone_snapshot_not_named_as_its_branchs_origin() {
        let log = write_test_log(
            "orphaned-origin-identity",
            "a lone snapshot without AH's origin naming is protected\n",
        );
        let cases = [
            // Not an `ah_snapshot_` name at all.
            ("rpool/ds@manual-copy", "branch-a", "zfs-workspace:branch-a"),
            // An origin name for another branch.
            (
                "rpool/ds@ah_snapshot_branch-b",
                "branch-a",
                "zfs-workspace:branch-a",
            ),
            // The right name, another kind of lease (a starting point's).
            (
                "rpool/ds@ah_snapshot_branch-a",
                "branch-a",
                "zfs-starting-point-a",
            ),
        ];
        for (snapshot, branch, lease) in cases {
            let runner = orphaned_origin_runner(snapshot, branch, lease);
            let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("gc");
            assert!(
                report.candidates.is_empty(),
                "{snapshot}: {report:?}; log={}",
                log.display()
            );
            assert_eq!(
                report.protected.len(),
                1,
                "{snapshot}; log={}",
                log.display()
            );
            assert!(
                report.protected[0].protection.contains("refusing"),
                "{snapshot}: {:?}; log={}",
                report.protected[0].protection,
                log.display()
            );
            assert!(
                runner.commands().is_empty(),
                "{snapshot}; log={}",
                log.display()
            );
        }
    }

    /// The owner, lease and age gates hold for an orphaned origin exactly as
    /// for a pair.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_orphaned_origin_keeps_owner_lease_and_age_gates() {
        let log = write_test_log(
            "orphaned-origin-gates",
            "foreign, active and recent orphaned origins are protected\n",
        );
        let snapshot = "rpool/ds@ah_snapshot_branch-gated";
        let lease = "zfs-workspace:branch-gated";
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp().to_string();
        let recent = recent_zfs_creation_epoch();
        let foreign = orphaned_origin_runner(snapshot, "branch-gated", lease).with_authority(
            snapshot,
            &local_gc_authority(
                "branch-gated",
                "foreign",
                lease,
                "1",
                "ephemeral-workspace",
                None,
            ),
        );
        let active = orphaned_origin_runner(snapshot, "branch-gated", lease).with_authority(
            snapshot,
            &local_gc_authority(
                "branch-gated",
                "ah-local",
                lease,
                &future,
                "ephemeral-workspace",
                None,
            ),
        );
        let young = orphaned_origin_runner(snapshot, "branch-gated", lease)
            .with_list("snapshot", &format!("{snapshot}\t4K\t{recent}\n"))
            .with_authority(
                snapshot,
                &local_gc_authority(
                    "branch-gated",
                    "ah-local",
                    lease,
                    "1",
                    "ephemeral-workspace",
                    None,
                ),
            );
        for (case, runner) in [("foreign", foreign), ("active", active), ("young", young)] {
            let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &runner).expect("gc");
            assert!(
                report.candidates.is_empty(),
                "{case}: {report:?}; log={}",
                log.display()
            );
            assert!(
                runner.commands().is_empty(),
                "{case}; log={}",
                log.display()
            );
        }
    }

    /// ZFS's own `clones` property decides "the clone is gone", not the
    /// (possibly prefix-narrowed) inventory: a clone listed there protects the
    /// origin in the report, and one that appears between the report and the
    /// destroy stops the destroy.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_orphaned_origin_with_dependent_clones_is_never_destroyed() {
        let log = write_test_log(
            "orphaned-origin-clones",
            "an origin whose clones property is not empty is never destroyed\n",
        );
        let snapshot = "rpool/ds@ah_snapshot_branch-cloned";
        let lease = "zfs-workspace:branch-cloned";
        let elsewhere = orphaned_origin_runner(snapshot, "branch-cloned", lease)
            .with_snapshot_clones(snapshot, vec![Ok(vec!["other/pool-clone".to_string()])]);
        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &elsewhere).expect("gc");
        assert!(
            report.candidates.is_empty(),
            "{report:?}; log={}",
            log.display()
        );
        assert!(
            report.protected[0].protection.contains("dependent clones"),
            "{:?}; log={}",
            report.protected,
            log.display()
        );
        assert!(elsewhere.commands().is_empty(), "log={}", log.display());

        let unreadable = orphaned_origin_runner(snapshot, "branch-cloned", lease)
            .with_snapshot_clones(snapshot, vec![Err("permission denied".to_string())]);
        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &unreadable).expect("gc");
        assert!(
            report.candidates.is_empty(),
            "{report:?}; log={}",
            log.display()
        );
        assert!(unreadable.commands().is_empty(), "log={}", log.display());

        let raced = orphaned_origin_runner(snapshot, "branch-cloned", lease).with_snapshot_clones(
            snapshot,
            vec![
                Ok(Vec::new()),
                Ok(vec!["rpool/ds-ah_branch_new".to_string()]),
            ],
        );
        let report = run_zfs_snapshot_gc(&default_zfs_gc_args(true), &raced).expect("gc");
        assert!(
            raced.commands().is_empty(),
            "{report:?}; log={}",
            log.display()
        );
        assert!(report.destroyed.is_empty(), "log={}", log.display());
        assert_eq!(
            report.errors.len(),
            1,
            "{:?}; log={}",
            report.errors,
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn zfs_clones_value_parses_lists_and_absence() {
        assert!(parse_zfs_clones_value("-\n").is_empty());
        assert!(parse_zfs_clones_value("").is_empty());
        assert_eq!(
            parse_zfs_clones_value("pool/a-ah_branch_x,pool/b\n"),
            vec!["pool/a-ah_branch_x".to_string(), "pool/b".to_string()]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn retained_include_does_not_bypass_owner_lease_or_age_checks() {
        let log = write_test_log(
            "retained-include-normal-gates",
            "explicit retained inclusion preserves normal safety gates\n",
        );
        let recent = chrono::Utc::now().timestamp();
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp();
        let names = ["rpool/ds@foreign", "rpool/ds@active", "rpool/ds@recent"];
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", "")
            .with_list(
                "snapshot",
                &format!(
                    "{}\t4K\t{recent}\n{}\t4K\t{recent}\n{}\t4K\t{recent}\n",
                    names[0], names[1], names[2]
                ),
            )
            .with_authority(
                names[0],
                &local_gc_authority(
                    "branch",
                    "foreign",
                    "lease-foreign",
                    "1",
                    "retained-snapshot",
                    None,
                ),
            )
            .with_authority(
                names[1],
                &local_gc_authority(
                    "branch",
                    "ah-local",
                    "lease-active",
                    &future.to_string(),
                    "retained-snapshot",
                    None,
                ),
            )
            .with_authority(
                names[2],
                &local_gc_authority(
                    "branch",
                    "ah-local",
                    "lease-recent",
                    "1",
                    "retained-snapshot",
                    None,
                ),
            );
        let mut args = default_zfs_gc_args(true);
        args.include_session_snapshots = true;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("protected retained report");
        assert!(report.candidates.is_empty(), "log={}", log.display());
        assert_eq!(report.protected.len(), 3, "log={}", log.display());
        assert!(runner.commands().is_empty(), "log={}", log.display());
    }

    /// Records the destroys asked of it, failing the names in `failing`.
    #[derive(Default)]
    struct RecordingDestroyer {
        destroyed: RefCell<Vec<String>>,
        failing: Vec<String>,
    }

    impl ZfsGcDestroyer for RecordingDestroyer {
        fn describe(&self) -> String {
            "recording destroyer".to_string()
        }

        fn destroy_clone(&self, clone: &ZfsGcResource) -> std::result::Result<(), String> {
            self.destroy_snapshot(clone)
        }

        fn destroy_snapshot(&self, snapshot: &ZfsGcResource) -> std::result::Result<(), String> {
            if self.failing.contains(&snapshot.name) {
                return Err("cannot destroy snapshots: permission denied".to_string());
            }
            self.destroyed.borrow_mut().push(snapshot.name.clone());
            Ok(())
        }
    }

    fn expired_closure_runner() -> (FakeZfsRunner, &'static str, &'static str) {
        let old = old_zfs_creation_epoch();
        let clone = "rpool/ds-ah_clone_ah_1";
        let snapshot = "rpool/ds@ah_snapshot_ah_1";
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", &format!("{clone}\t128K\t{old}\n"))
            .with_list("snapshot", &format!("{snapshot}\t4K\t{old}\n"))
            .with_origin(clone, snapshot);
        (runner, clone, snapshot)
    }

    /// E1: `--apply` destroys through the selected destroyer (the snapshots
    /// daemon in production), clone before snapshot, and never falls through
    /// to a direct `zfs destroy`.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_apply_destroys_through_the_selected_destroyer() {
        let log = write_test_log("apply-through-destroyer", "E1\n");
        let (runner, clone, snapshot) = expired_closure_runner();
        let destroyer = RecordingDestroyer::default();
        let report = run_zfs_snapshot_gc_with(
            &default_zfs_gc_args(true),
            &runner,
            &destroyer,
            &RecordedBranches::EveryBranchDeleted,
        )
        .expect("gc report");
        assert_eq!(
            *destroyer.destroyed.borrow(),
            vec![clone.to_string(), snapshot.to_string()],
            "log={}",
            log.display()
        );
        assert!(
            runner.commands().is_empty(),
            "no direct zfs: log={}",
            log.display()
        );
        assert_eq!(report.destroy_path.as_deref(), Some("recording destroyer"));
        assert!(report.errors.is_empty(), "log={}", log.display());
        zfs_gc_outcome(&report).expect("a clean run succeeds");
    }

    /// E2: a run in which any destroy failed is a failure — the error names
    /// the counts — and its human report ends by saying so.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_run_with_failed_destroys_fails_and_says_so() {
        let log = write_test_log("failed-destroys-fail", "E2\n");
        let (runner, clone, _snapshot) = expired_closure_runner();
        let destroyer = RecordingDestroyer {
            failing: vec![clone.to_string()],
            ..Default::default()
        };
        let report = run_zfs_snapshot_gc_with(
            &default_zfs_gc_args(true),
            &runner,
            &destroyer,
            &RecordedBranches::EveryBranchDeleted,
        )
        .expect("gc report");
        assert_eq!(report.destroyed.len(), 0, "log={}", log.display());
        assert_eq!(
            report.errors.len(),
            2,
            "the clone failed and its origin was kept: log={}",
            log.display()
        );
        let error = zfs_gc_outcome(&report).expect_err("a failed run must fail");
        assert!(
            error.to_string().contains("0 destroyed, 2 failed"),
            "{error}; log={}",
            log.display()
        );
        let text = format_zfs_gc_text(&report);
        assert!(
            text.contains("Result: 0 destroyed, 2 failed") && text.contains("FAILED: 2"),
            "{text}"
        );
        let json = serde_json::to_value(&report).expect("json");
        assert_eq!(json["errors"].as_array().map(Vec::len), Some(2), "{json}");
    }

    /// A dry run reports and succeeds whatever it would select.
    #[test]
    #[serial_test::parallel(env)]
    fn zfs_gc_dry_run_succeeds_and_names_no_destroy_path() {
        let (runner, _clone, _snapshot) = expired_closure_runner();
        let destroyer = RecordingDestroyer::default();
        let report = run_zfs_snapshot_gc_with(
            &default_zfs_gc_args(false),
            &runner,
            &destroyer,
            &RecordedBranches::EveryBranchDeleted,
        )
        .expect("gc report");
        assert!(destroyer.destroyed.borrow().is_empty());
        assert_eq!(report.destroy_path, None);
        zfs_gc_outcome(&report).expect("a dry run succeeds");
    }

    /// The daemon's exact delete needs the complete selected identity; a
    /// resource that lost part of it is refused, not destroyed loosely.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn daemon_destroyer_requires_the_complete_identity() {
        let mut resource = ZfsGcResource {
            kind: ZfsGcResourceKind::Snapshot,
            name: "rpool/ds@ah_snapshot_ah_1".to_string(),
            used: None,
            creation: None,
            creation_epoch: Some(1),
            reason: String::new(),
            owner: Some("ah-local".to_string()),
            branch: Some("branch-test".to_string()),
            lease_id: Some("lease-test".to_string()),
            lease_expires_epoch: Some(1),
            lifecycle: Some("retained-snapshot".to_string()),
            origin: None,
            authority_error: None,
            orphaned_origin: false,
        };
        let policy = DaemonZfsGcDestroyer::policy(&resource).expect("complete identity");
        assert_eq!(policy.owner, b"ah-local");
        assert_eq!(policy.lifecycle, b"retained-snapshot");
        resource.lease_id = None;
        let error = DaemonZfsGcDestroyer::policy(&resource).expect_err("incomplete identity");
        assert!(error.contains("ah:lease-id"), "{error}");
    }
}

#[cfg(test)]
mod sandbox_job_in_use_tests {
    //! The sandbox-job half of the in-use check reads a real ledger directory
    //! written in the server's on-disk record format; no doubles.
    use super::*;

    fn record(id: &str, state: &str, starting_point: &str, branch: bool) -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "tenant": "t",
            "idempotencyKey": null,
            "ownsWorkingDirectory": false,
            "workingDirectory": "/w",
            "cleanupPayload": {},
            "workspaceBranch": branch.then(|| serde_json::json!({
                "execPath": "/w", "workingCopy": "isolated", "provider": "zfs",
                "cleanupToken": "tok"
            })),
            "job": {
                "id": id, "name": id, "substrate": "local-sandbox", "state": state,
                "terminationReason": null, "exitCode": null, "error": null, "labels": {},
                "command": ["true"], "createdAt": "2026-09-24T12:00:00Z", "startedAt": null,
                "endedAt": null, "expiresAt": "2026-09-24T18:00:00Z",
                "tombstoneExpiresAt": null, "ttlSeconds": 21600, "idleTimeoutSeconds": null,
                "cleanupToken": "t",
                "host": { "serverId": "s", "os": "linux", "arch": "x86_64" },
                "links": { "self": "/a", "logs": "/b" },
                "startingPoint": {
                    "snapshotId": starting_point, "repo": "r", "ref": null,
                    "kind": "clean-build", "sourceCommit": "c",
                    "createdAt": "2026-09-24T11:00:00Z"
                }
            }
        })
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn starting_points_held_by_sandbox_jobs_are_in_use() {
        let dir = tempfile::tempdir().unwrap();
        for (id, state, sp, branch) in [
            ("sbj_live", "running", "sp-live", true),
            ("sbj_pending_drop", "destroyed", "sp-pending-drop", true),
            ("sbj_done", "exited", "sp-done", false),
        ] {
            std::fs::write(
                dir.path().join(format!("{id}.json")),
                serde_json::to_vec(&record(id, state, sp, branch)).unwrap(),
            )
            .unwrap();
        }
        let checker = SandboxJobsInUseChecker::new(DefaultInUseChecker, dir.path());
        assert!(checker.is_in_use("sp-live").await);
        assert!(
            checker.is_in_use("sp-pending-drop").await,
            "its branch still exists"
        );
        assert!(!checker.is_in_use("sp-done").await);
        assert!(!checker.is_in_use("sp-other").await);

        // No ledger: nothing held.
        let none = SandboxJobsInUseChecker::new(DefaultInUseChecker, &dir.path().join("missing"));
        assert!(!none.is_in_use("sp-live").await);
        // An unreadable ledger fails closed.
        let file = dir.path().join("sbj_live.json");
        let closed = SandboxJobsInUseChecker::new(DefaultInUseChecker, &file);
        assert!(closed.is_in_use("anything").await);
    }

    /// R6 on a real PostgreSQL hub: a local starting-point store, the hub's
    /// sessions, and the hub's daemon (its writer in this process) answering
    /// the collector's in-use questions.
    mod on_a_postgres_hub {
        use super::*;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const SP: &str = "sp-hub";

        /// The hub with `session` (not yet using the starting point), the
        /// marker beside a `daemon.sqlite` path nothing creates, the route to
        /// the hub's daemon (with its absence switch), and a local store
        /// holding the starting point.
        async fn fixture(
            session: &str,
        ) -> (
            tempfile::TempDir,
            Database,
            crate::session_write::SessionWriteRoute,
            Arc<AtomicBool>,
            Database,
        ) {
            let url = crate::daemon::queue_writer::test_support::postgres_hub_with_session(
                session, "running",
            )
            .await;
            let hub =
                Database::open_single_owner_postgres(&url, &ah_local_db::PoolConfig::default())
                    .await
                    .expect("the hub's database");
            let dir = tempfile::tempdir().expect("state directory");
            let daemon_db = dir.path().join("daemon.sqlite");
            ah_notification_routing::queue_location::write_postgres(&daemon_db, "hub-test")
                .expect("the hub's marker");
            let writer = crate::daemon::session_writer::DaemonSessionWriter::for_hub(
                &daemon_db,
                hub.clone(),
            );
            let absent = Arc::new(AtomicBool::new(false));
            let route = crate::session_write::SessionWriteRoute::in_process(&daemon_db, writer)
                .with_absence(Arc::clone(&absent));
            let local = Database::open_in_memory().await.expect("the local database");
            StartingPointStore::new(local.pool(), &TenantContext::default())
                .insert(&ah_local_db::CreateStartingPointParams {
                    id: Some(SP.to_string()),
                    kind: "clean-clone".to_string(),
                    repo_url: "https://example.invalid/repo.git".to_string(),
                    base_commit: "abc".to_string(),
                    working_copy_patch: None,
                    storage_json: serde_json::json!({
                        "type": "fs-snapshot",
                        "snapshot_id": "snap-hub",
                        "provider_kind": "btrfs",
                        "snapshot_meta": {}
                    })
                    .to_string(),
                    disk_usage_bytes: 1024,
                    creation_duration_ms: 1,
                    artifact: None,
                })
                .await
                .expect("the starting point");
            (dir, hub, route, absent, local)
        }

        /// The hub's session `session` starts using the starting point.
        async fn use_it(hub: &Database, session: &str) {
            sqlx::query("UPDATE sessions SET base_snapshot_id = $1 WHERE id = $2")
                .bind(SP)
                .bind(session)
                .execute(hub.pool())
                .await
                .expect("the hub's session uses the starting point");
        }

        /// The collector's claim, through a checker asking `hub_use`.
        async fn claim(local: &Database, hub_use: HubStartingPointUse) -> Option<String> {
            let tenant = TenantContext::default();
            let store = StartingPointStore::new(local.pool(), &tenant);
            let record = store.get(SP).await.expect("read").expect("the starting point");
            let checker = SessionStoreInUseChecker::with_hub(local, &tenant, hub_use);
            let mut result = GcResult::default();
            claim_starting_point_for_gc(&store, &record, &checker, &mut result)
                .await
                .expect("the claim runs")
        }

        /// Whether the starting point is claimable afterwards, so it holds
        /// no claim: a claim given back leaves it so.
        async fn unclaimed(local: &Database) -> bool {
            StartingPointStore::new(local.pool(), &TenantContext::default())
                .claim_for_gc_if_not_in_use(SP, None)
                .await
                .expect("claim")
                .is_some()
        }

        fn hub_use(
            route: &crate::session_write::SessionWriteRoute,
            dir: &tempfile::TempDir,
        ) -> HubStartingPointUse {
            HubStartingPointUse::through(&dir.path().join("daemon.sqlite"), route.clone())
        }

        /// A starting point no hub session uses is claimed (the positive
        /// control for (i)-(iv)).
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn an_unused_starting_point_is_claimed() {
            let (dir, _hub, route, _absent, local) = fixture("ses-r6-free").await;
            assert!(claim(&local, hub_use(&route, &dir)).await.is_some());
            assert!(!dir.path().join("daemon.sqlite").exists());
        }

        /// (i) A hub session uses the starting point: it is not claimed.
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn i_a_starting_point_a_hub_session_uses_is_not_claimed() {
            let (dir, hub, route, _absent, local) = fixture("ses-r6-i").await;
            use_it(&hub, "ses-r6-i").await;
            assert_eq!(claim(&local, hub_use(&route, &dir)).await, None);
            assert!(unclaimed(&local).await, "no claim is left behind");
        }

        /// (ii) A hub session starts using it between the first check and
        /// the re-check: the claim is given back and nothing is deleted.
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn ii_a_use_that_appears_before_the_recheck_gives_the_claim_back() {
            let (dir, hub, route, _absent, local) = fixture("ses-r6-ii").await;
            let between = {
                let hub = hub.clone();
                Arc::new(move || {
                    let hub = hub.clone();
                    Box::pin(async move { use_it(&hub, "ses-r6-ii").await })
                        as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
                }) as BetweenChecks
            };
            let hub_use = hub_use(&route, &dir).with_between_checks(between);
            assert_eq!(claim(&local, hub_use).await, None);
            assert!(unclaimed(&local).await, "the claim was given back");
        }

        /// (iii) No daemon answers on the hub: nothing is claimed.
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn iii_with_no_daemon_on_the_hub_nothing_is_claimed() {
            let (dir, _hub, route, absent, local) = fixture("ses-r6-iii").await;
            absent.store(true, Ordering::SeqCst);
            assert_eq!(claim(&local, hub_use(&route, &dir)).await, None);
            assert!(unclaimed(&local).await, "no claim is left behind");
        }

        /// (iv) The first check says unused and the claim is made, then the
        /// re-check cannot be made (the daemon stops answering): the claim is
        /// given back and nothing is deleted.
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn iv_a_recheck_that_cannot_be_made_gives_the_claim_back() {
            let (dir, _hub, route, absent, local) = fixture("ses-r6-iv").await;
            let between = {
                let absent = Arc::clone(&absent);
                Arc::new(move || {
                    absent.store(true, Ordering::SeqCst);
                    Box::pin(async {})
                        as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
                }) as BetweenChecks
            };
            let hub_use = hub_use(&route, &dir).with_between_checks(between);
            assert_eq!(claim(&local, hub_use).await, None);
            assert!(unclaimed(&local).await, "the claim was given back");
        }
    }
}
