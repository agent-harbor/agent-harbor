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

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::Arc;

use ah_cloud_vm::azure::AzureVmConfig;
use ah_cloud_vm::gcp::GcpComputeConfig;
use ah_cloud_vm::{
    AwsEc2Orchestrator, AzureVmOrchestrator, CloudImageOperationMapper, CloudOrchestrator,
    DigitalOceanOrchestrator, GcpComputeOrchestrator, HetznerCloudOrchestrator,
    ProviderCloudImageOperationMapper, ProviderImageLookup, ProviderImageSource,
};
use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArtifact, StartingPointArtifactKind,
    StartingPointRetentionClass,
};
use ah_fs_snapshots::cleanup::{GcDisposition, gc_providers};
use ah_fs_snapshots::resource_provider::local_resource_providers;
use ah_local_db::{Database, SessionStore, StartingPointRecord, StartingPointStore, TenantContext};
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
use sqlx::Row;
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

/// Trait for verifying whether a starting point's backing snapshot exists.
///
/// The production implementation calls `StartingPointProvider::get()` which
/// performs self-healing (tombstones on missing snapshot). For testing, a stub
/// can return `false` for specific snapshot IDs.
#[async_trait::async_trait]
pub trait SnapshotVerifier: Send + Sync {
    /// Returns `true` if the backing snapshot for the given starting point
    /// record still exists and is intact.
    async fn snapshot_exists(&self, record: &StartingPointRecord) -> bool;
}

/// Default snapshot verifier that assumes all snapshots exist.
///
/// In production, the reconciliation sweep is driven by
/// `StartingPointProvider::get()` which tombstones missing snapshots
/// automatically. This default is used when no verifier is provided.
pub struct DefaultSnapshotVerifier;

#[async_trait::async_trait]
impl SnapshotVerifier for DefaultSnapshotVerifier {
    async fn snapshot_exists(&self, _record: &StartingPointRecord) -> bool {
        true
    }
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

/// Production in-use checker backed by the local session store.
pub struct SessionStoreInUseChecker<'a> {
    sessions: SessionStore<'a>,
}

impl<'a> SessionStoreInUseChecker<'a> {
    pub fn new(db: &'a Database, tenant: &'a TenantContext) -> Self {
        Self {
            sessions: SessionStore::new(db.pool(), tenant),
        }
    }
}

#[async_trait::async_trait]
impl InUseChecker for SessionStoreInUseChecker<'_> {
    async fn is_in_use(&self, id: &str) -> bool {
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

/// SQLite-backed durable store for cloud image create/delete intents.
///
/// This implements the provider-neutral starting-point adapter's intent store
/// against the daemon DB. The table is tenant-scoped so multi-tenant daemon
/// deployments do not reconcile another tenant's unfinished image mutations.
#[derive(Clone)]
pub struct SqliteCloudImageIntentStore {
    pool: sqlx::AnyPool,
    tenant: TenantContext,
}

impl SqliteCloudImageIntentStore {
    pub fn new(pool: &sqlx::AnyPool, tenant: &TenantContext) -> Self {
        Self {
            pool: pool.clone(),
            tenant: tenant.clone(),
        }
    }
}

#[async_trait::async_trait]
impl CloudImageIntentStore for SqliteCloudImageIntentStore {
    async fn put_intent(&self, intent: CloudImageIntent) -> Result<()> {
        let intent_json = serde_json::to_string(&intent)?;
        sqlx::query(
            r#"
            INSERT INTO cloud_image_intents
                (tenant_id, logical_artifact_id, intent_json, updated_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(tenant_id, logical_artifact_id)
            DO UPDATE SET
                intent_json = excluded.intent_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(self.tenant.tenant_id().as_str())
        .bind(&intent.logical_artifact_id)
        .bind(intent_json)
        .bind(intent.updated_at.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_intent(&self, logical_artifact_id: &str) -> Result<Option<CloudImageIntent>> {
        let row = sqlx::query(
            r#"
            SELECT intent_json
            FROM cloud_image_intents
            WHERE tenant_id = ? AND logical_artifact_id = ?
            "#,
        )
        .bind(self.tenant.tenant_id().as_str())
        .bind(logical_artifact_id)
        .fetch_optional(&self.pool)
        .await?;

        row.map(|row| {
            let json: String = row.try_get(0)?;
            Ok(serde_json::from_str(&json)?)
        })
        .transpose()
    }

    async fn list_unfinished_intents(&self) -> Result<Vec<CloudImageIntent>> {
        let rows = sqlx::query(
            r#"
            SELECT intent_json
            FROM cloud_image_intents
            WHERE tenant_id = ?
            ORDER BY updated_at ASC, logical_artifact_id ASC
            "#,
        )
        .bind(self.tenant.tenant_id().as_str())
        .fetch_all(&self.pool)
        .await?;
        let mut intents = Vec::new();
        for row in rows {
            let json: String = row.try_get(0)?;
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
        Self::with_default_backends_from_pool(db.pool().clone(), tenant.clone())
    }

    pub fn with_default_backends_from_pool(
        pool: sqlx::AnyPool,
        tenant: TenantContext,
    ) -> Result<Self> {
        Ok(Self::new(
            LocalImageGcBackend::with_default_local_adapters()?,
            CloudImageGcBackend::new(
                SqliteCloudImageIntentStore::new(&pool, &tenant),
                default_provider_cloud_image_operations(),
            ),
        ))
    }

    pub async fn with_default_backends_async(
        db: &Database,
        tenant: &TenantContext,
    ) -> Result<Self> {
        let pool = db.pool().clone();
        let tenant = tenant.clone();
        tokio::task::spawn_blocking(move || Self::with_default_backends_from_pool(pool, tenant))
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
    /// Unified provider-aware GC over every local resource provider.
    ///
    /// Inventories AH-owned resources (FSKit attachments, ZFS clones/snapshots,
    /// FUSE mounts, devcontainers), **previews by default**, destroys children
    /// before parents, and applies a creation-time age guard — sharing the same
    /// provider `destroy` paths the inbox cleanup action and `ah branch rm`
    /// invoke. Subsumes `ah gc zfs-snapshots` + the FSKit cleanup/reset flow.
    #[command(name = "resources")]
    Resources(GcResourcesArgs),
}

/// Arguments for `ah gc resources` (the unified provider-aware sweep).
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
    /// Execute the unified provider sweep against this host's local providers.
    pub async fn run(&self) -> Result<()> {
        let deployment_id =
            std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "local".to_string());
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

    /// Also include `ah_session_*` ZFS snapshots.
    ///
    /// These may be legitimate time-travel snapshots when recorded in the AH
    /// database, so the default sweep only includes temporary workspace
    /// snapshots (`ah_snapshot_*`) plus temporary AH clone datasets.
    #[arg(long)]
    pub include_session_snapshots: bool,

    /// Also include persistent `-ah_branch_` ZFS clone datasets.
    ///
    /// Branch clone datasets may be reused by later AH branch operations, so
    /// they are excluded from the default temporary-resource sweep.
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
        let verifier = DefaultSnapshotVerifier;
        let tenant = TenantContext::default();
        let checker = SessionStoreInUseChecker::new(db, &tenant);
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
const DEFAULT_ZFS_GC_MIN_AGE_HOURS: u32 = 24;

trait ZfsGcCommandRunner {
    fn zfs_list(&self, resource_type: &str) -> Result<String>;
    fn zfs_run(&self, args: &[&str]) -> std::result::Result<(), String>;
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
        .output()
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

    fn zfs_run(&self, args: &[&str]) -> std::result::Result<(), String> {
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
    pub errors: Vec<ZfsGcError>,
}

impl GcZfsSnapshotsArgs {
    pub async fn run(&self) -> Result<()> {
        let runner = SystemZfsGcCommandRunner::default();
        let report = run_zfs_snapshot_gc(self, &runner)?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", format_zfs_gc_text(&report));
        }
        Ok(())
    }
}

fn run_zfs_snapshot_gc(
    args: &GcZfsSnapshotsArgs,
    runner: &dyn ZfsGcCommandRunner,
) -> Result<ZfsGcReport> {
    let resources = collect_zfs_gc_candidates(args, runner)?;
    let (candidates, protected) =
        partition_zfs_gc_resources_by_age(resources, args.min_age_hours, chrono::Utc::now())?;

    let mut report = ZfsGcReport {
        dry_run: !args.apply,
        include_session_snapshots: args.include_session_snapshots,
        include_branch_clones: args.include_branch_clones,
        min_age_hours: args.min_age_hours,
        dataset_prefixes: args.dataset_prefixes.clone(),
        candidates,
        protected,
        destroyed: Vec::new(),
        errors: Vec::new(),
    };

    if report.dry_run {
        return Ok(report);
    }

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

    for clone in clones {
        let _ = runner.zfs_run(&["unmount", &clone.name]);
        match runner.zfs_run(&["destroy", "-r", &clone.name]) {
            Ok(()) => {
                remove_zfs_temp_mountpoint(&clone.name);
                report.destroyed.push(clone);
            }
            Err(message) => report.errors.push(ZfsGcError {
                operation: "destroy-clone".to_string(),
                resource: clone.name,
                message,
            }),
        }
    }

    for snapshot in snapshots {
        match runner.zfs_run(&["destroy", &snapshot.name]) {
            Ok(()) => report.destroyed.push(snapshot),
            Err(message) => report.errors.push(ZfsGcError {
                operation: "destroy-snapshot".to_string(),
                resource: snapshot.name,
                message,
            }),
        }
    }

    Ok(report)
}

fn partition_zfs_gc_resources_by_age(
    resources: Vec<ZfsGcResource>,
    min_age_hours: u32,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<ZfsGcResource>, Vec<ZfsGcProtectedResource>)> {
    if min_age_hours == 0 {
        return Ok((resources, Vec::new()));
    }

    let cutoff = now
        .checked_sub_signed(chrono::Duration::hours(i64::from(min_age_hours)))
        .with_context(|| format!("--min-age-hours {min_age_hours} is too large"))?;

    let mut candidates = Vec::new();
    let mut protected = Vec::new();

    for resource in resources {
        match zfs_resource_creation_time(&resource) {
            Some(creation) if creation <= cutoff => candidates.push(resource),
            Some(creation) => protected.push(ZfsGcProtectedResource {
                resource,
                protection: format!(
                    "creation time {} is newer than --min-age-hours {}",
                    creation.to_rfc3339(),
                    min_age_hours
                ),
            }),
            None => {
                let protection = match resource.creation.as_deref() {
                    Some(raw) => format!(
                        "creation time {raw:?} is unparseable; use --min-age-hours 0 for explicit immediate cleanup"
                    ),
                    None => {
                        "creation time is missing; use --min-age-hours 0 for explicit immediate cleanup"
                            .to_string()
                    }
                };
                protected.push(ZfsGcProtectedResource {
                    resource,
                    protection,
                });
            }
        }
    }

    Ok((candidates, protected))
}

fn zfs_resource_creation_time(resource: &ZfsGcResource) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::<chrono::Utc>::from_timestamp(resource.creation_epoch?, 0)
}

fn collect_zfs_gc_candidates(
    args: &GcZfsSnapshotsArgs,
    runner: &dyn ZfsGcCommandRunner,
) -> Result<Vec<ZfsGcResource>> {
    let mut candidates = Vec::new();

    for entry in parse_zfs_list_output(&runner.zfs_list("filesystem")?) {
        let Some((base_dataset, clone_kind)) = zfs_clone_base_dataset(&entry.name) else {
            continue;
        };
        if !matches_dataset_prefix(base_dataset, &args.dataset_prefixes) {
            continue;
        }
        if clone_kind == ZfsCloneDatasetKind::Branch && !args.include_branch_clones {
            continue;
        }
        let reason = match clone_kind {
            ZfsCloneDatasetKind::TemporaryWorkspace => {
                "AH temporary workspace clone dataset".to_string()
            }
            ZfsCloneDatasetKind::Branch => "AH branch clone dataset".to_string(),
        };
        candidates.push(ZfsGcResource {
            kind: ZfsGcResourceKind::Clone,
            name: entry.name,
            used: entry.used,
            creation: entry.creation,
            creation_epoch: entry.creation_epoch,
            reason,
        });
    }

    for entry in parse_zfs_list_output(&runner.zfs_list("snapshot")?) {
        let Some((dataset, snapshot_name)) = entry.name.split_once('@') else {
            continue;
        };
        if !matches_dataset_prefix(dataset, &args.dataset_prefixes) {
            continue;
        }

        let reason = if snapshot_name.starts_with("ah_snapshot_") {
            Some("AH temporary workspace snapshot".to_string())
        } else if args.include_session_snapshots && snapshot_name.starts_with("ah_session_") {
            Some("AH session time-travel snapshot".to_string())
        } else {
            None
        };

        if let Some(reason) = reason {
            candidates.push(ZfsGcResource {
                kind: ZfsGcResourceKind::Snapshot,
                name: entry.name,
                used: entry.used,
                creation: entry.creation,
                creation_epoch: entry.creation_epoch,
                reason,
            });
        }
    }

    candidates.sort_by(|a, b| {
        (zfs_kind_sort_key(a.kind), &a.name).cmp(&(zfs_kind_sort_key(b.kind), &b.name))
    });
    Ok(candidates)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZfsCloneDatasetKind {
    TemporaryWorkspace,
    Branch,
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

fn parse_zfs_list_output(output: &str) -> Vec<ZfsListEntry> {
    // Delegate to the canonical parser in `ah-fs-snapshots` so the reaper
    // (Task-Resource-Management M2) and this GC command share one source of
    // truth for the ZFS naming convention rather than each keeping a copy.
    ah_fs_snapshots::resource_provider::zfs_identity::parse_zfs_list_output(output)
        .into_iter()
        .map(|entry| ZfsListEntry {
            name: entry.name,
            used: entry.used,
            creation: entry.creation,
            creation_epoch: entry.creation_epoch,
        })
        .collect()
}

fn zfs_clone_base_dataset(name: &str) -> Option<(&str, ZfsCloneDatasetKind)> {
    // Canonical marker detection lives in `ah-fs-snapshots`; map its kind onto
    // this command's local enum.
    use ah_fs_snapshots::resource_provider::zfs_identity::ZfsCloneKind;
    let (base, kind) =
        ah_fs_snapshots::resource_provider::zfs_identity::zfs_clone_base_dataset(name)?;
    let kind = match kind {
        ZfsCloneKind::TemporaryWorkspace => ZfsCloneDatasetKind::TemporaryWorkspace,
        ZfsCloneKind::Branch => ZfsCloneDatasetKind::Branch,
    };
    Some((base, kind))
}

fn matches_dataset_prefix(dataset: &str, prefixes: &[String]) -> bool {
    if prefixes.is_empty() {
        return true;
    }
    prefixes.iter().any(|prefix| {
        let prefix = prefix.trim_end_matches('/');
        dataset == prefix || dataset.starts_with(&format!("{prefix}/"))
    })
}

fn sanitize_zfs_mount_dir_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    out.truncate(128);
    out
}

fn remove_zfs_temp_mountpoint(clone_dataset: &str) {
    let mountpoint =
        PathBuf::from(AH_ZFS_TEMP_MOUNT_ROOT).join(sanitize_zfs_mount_dir_component(clone_dataset));
    let _ = std::fs::remove_dir_all(mountpoint);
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

    if !report.include_session_snapshots {
        out.push_str(
            "Note: ah_session_* snapshots are excluded by default; pass \
             --include-session-snapshots only after confirming they are not \
             needed for time-travel.\n",
        );
    }
    if !report.include_branch_clones {
        out.push_str(
            "Note: -ah_branch_ clone datasets are excluded by default; pass \
             --include-branch-clones only after confirming persistent branch \
             workspaces are disposable.\n",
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
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
) -> Result<GcResult> {
    let image_backend = DefaultImageGcBackend;
    run_gc_with_image_backend(store, config, verifier, checker, &image_backend).await
}

/// Run garbage collection with an explicit provider-native image backend.
pub async fn run_gc_with_image_backend(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
) -> Result<GcResult> {
    let mut result = GcResult::default();

    info!("Phase 0: Reconciling in-flight image builds and stale image artifacts");
    result.image_reconcile =
        reconcile_image_artifacts(store, image_backend, config.dry_run).await?;

    // Phase 1: Reconciliation sweep — verify all active records against
    // their backing snapshots. Tombstone any whose snapshot is missing.
    info!("Phase 1: Reconciliation sweep (verifying backing snapshots)");
    reconciliation_sweep(store, config, verifier, checker, &mut result).await?;

    // Phase 2: Purge tombstoned records past retention period.
    info!(
        "Phase 2: Purging tombstoned records older than {} days",
        config.tombstone_retention_days
    );
    purge_expired_tombstones(store, config, checker, image_backend, &mut result).await?;

    // Phase 3: Remove orphaned starting points (no associated repository).
    if !config.known_repos.is_empty() {
        info!("Phase 3: Removing orphaned starting points");
        remove_orphaned(store, config, checker, image_backend, &mut result).await?;
    } else {
        debug!("Phase 3: Skipping orphan detection (no --known-repos provided)");
    }

    // Phase 4: Remove stale starting points (older than max-age).
    info!(
        "Phase 4: Removing starting points older than {} days",
        config.max_age_days
    );
    remove_stale(store, config, checker, image_backend, &mut result).await?;

    // Phase 5: Detect and remove corrupted/incomplete starting points.
    info!("Phase 5: Detecting corrupted/incomplete starting points");
    remove_corrupted(store, config, checker, image_backend, &mut result).await?;

    // Phase 6: LRU eviction if total cache exceeds threshold.
    info!("Phase 6: LRU eviction check");
    lru_eviction(store, config, checker, image_backend, &mut result).await?;

    // Phase 7: Per-repo quota eviction.
    info!("Phase 7: Per-repo quota eviction check");
    per_repo_quota_eviction(store, config, checker, image_backend, &mut result).await?;

    Ok(result)
}

// ---------------------------------------------------------------------------
// Phase 1: Reconciliation sweep
// ---------------------------------------------------------------------------

/// Verify all active records against their backing snapshots via the
/// `SnapshotVerifier`. Tombstone any whose backing snapshot is missing.
async fn reconciliation_sweep(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for reconciliation")?;

    for record in &active_records {
        if should_skip_for_in_use(record, checker).await {
            debug!(
                "Skipping in-use starting point {} during reconciliation",
                record.id
            );
            // Only add to skipped_in_use if it would have been affected
            if !verifier.snapshot_exists(record).await {
                result.skipped_in_use.push(record.id.clone());
            }
            continue;
        }

        if !verifier.snapshot_exists(record).await {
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
                store.set_tombstone(&record.id).await.with_context(|| {
                    format!(
                        "Failed to tombstone starting point '{}' with missing snapshot",
                        record.id
                    )
                })?;
            }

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
    store: &StartingPointStore<'_>,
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
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for orphan detection")?;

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

            if !config.dry_run {
                delete_image_artifact_for_record(record, "orphaned", config, image_backend, result)
                    .await?;
                store.delete(&record.id).await.with_context(|| {
                    format!("Failed to delete orphaned starting point '{}'", record.id)
                })?;
            } else {
                delete_image_artifact_for_record(record, "orphaned", config, image_backend, result)
                    .await?;
            }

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
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for staleness check")?;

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

            if !config.dry_run {
                delete_image_artifact_for_record(record, "stale", config, image_backend, result)
                    .await?;
                store.delete(&record.id).await.with_context(|| {
                    format!("Failed to delete stale starting point '{}'", record.id)
                })?;
            } else {
                delete_image_artifact_for_record(record, "stale", config, image_backend, result)
                    .await?;
            }

            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.removed_stale.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 5: Detect and remove corrupted starting points
// ---------------------------------------------------------------------------

/// Detect and remove starting points with corrupted or incomplete metadata.
///
/// A starting point is considered corrupted if:
/// - Its `storage_json` is empty or not valid JSON
/// - Its `storage_json` does not contain a `snapshot_id` field
/// - Its `disk_usage_bytes` is negative
/// - Its `kind` is not one of the recognized values
async fn remove_corrupted(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for corruption check")?;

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

            if !config.dry_run {
                delete_image_artifact_for_record(
                    record,
                    "corrupted",
                    config,
                    image_backend,
                    result,
                )
                .await?;
                store.delete(&record.id).await.with_context(|| {
                    format!("Failed to delete corrupted starting point '{}'", record.id)
                })?;
            } else {
                delete_image_artifact_for_record(
                    record,
                    "corrupted",
                    config,
                    image_backend,
                    result,
                )
                .await?;
            }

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
/// This function is used by:
/// - The GC corruption-removal phase (`ah gc starting-points`).
/// - The health check starting-point diagnostics (`ah health --starting-points`).
pub fn detect_corruption(record: &StartingPointRecord) -> Option<String> {
    // Check 1: storage_json must be non-empty valid JSON.
    if record.storage_json.is_empty() {
        return Some("empty storage_json".to_string());
    }

    let storage: serde_json::Value = match serde_json::from_str(&record.storage_json) {
        Ok(v) => v,
        Err(_) => return Some("storage_json is not valid JSON".to_string()),
    };

    // Check 2: storage_json must contain either filesystem snapshot metadata
    // or the image-artifact ownership fields used by image-backed records.
    if !json_contains_key(&storage, "snapshot_id") {
        if is_valid_image_artifact_storage(&storage) {
            return None;
        }
        return Some("storage_json missing snapshot_id".to_string());
    }

    // Check 3: disk_usage_bytes should not be negative.
    if record.disk_usage_bytes < 0 {
        return Some(format!(
            "negative disk_usage_bytes ({})",
            record.disk_usage_bytes
        ));
    }

    // Check 4: kind must be a recognized value.
    let valid_kinds = ["clean-clone", "clean-build", "dirty"];
    if !valid_kinds.contains(&record.kind.as_str()) {
        return Some(format!("unrecognized kind '{}'", record.kind));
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

async fn active_image_refs(
    store: &StartingPointStore<'_>,
) -> Result<Vec<ProviderNativeArtifactRef>> {
    let records = store
        .list_all()
        .await
        .context("Failed to list active starting points for image reconciliation")?;
    let mut refs = Vec::new();
    for record in &records {
        if let Some(artifact) = starting_point_record_artifact(record) {
            if artifact.kind != StartingPointArtifactKind::FilesystemSnapshot {
                refs.push(artifact.provider_native_artifact_ref);
            }
        }
    }
    Ok(refs)
}

/// Run only provider-native image artifact reconciliation for a starting-point
/// store. Daemon startup uses this narrower hook before admitting new work.
pub async fn reconcile_image_artifacts(
    store: &StartingPointStore<'_>,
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
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for LRU eviction")?;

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

        if !config.dry_run {
            delete_image_artifact_for_record(record, "lru-eviction", config, image_backend, result)
                .await?;
            store.delete(&record.id).await.with_context(|| {
                format!(
                    "Failed to delete starting point '{}' during LRU eviction",
                    record.id
                )
            })?;
        } else {
            delete_image_artifact_for_record(record, "lru-eviction", config, image_backend, result)
                .await?;
        }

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
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    image_backend: &dyn ImageGcBackend,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for per-repo quota check")?;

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

            if !config.dry_run {
                delete_image_artifact_for_record(
                    record,
                    "per-repo-quota",
                    config,
                    image_backend,
                    result,
                )
                .await?;
                store.delete(&record.id).await.with_context(|| {
                    format!(
                        "Failed to delete starting point '{}' during per-repo quota eviction",
                        record.id
                    )
                })?;
            } else {
                delete_image_artifact_for_record(
                    record,
                    "per-repo-quota",
                    config,
                    image_backend,
                    result,
                )
                .await?;
            }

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
    use std::collections::HashMap;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[derive(Default)]
    struct FakeZfsRunner {
        lists: HashMap<String, String>,
        commands: RefCell<Vec<Vec<String>>>,
    }

    impl FakeZfsRunner {
        fn with_list(mut self, resource_type: &str, output: &str) -> Self {
            self.lists.insert(resource_type.to_string(), output.to_string());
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

        fn zfs_run(&self, args: &[&str]) -> std::result::Result<(), String> {
            self.commands
                .borrow_mut()
                .push(args.iter().map(|value| value.to_string()).collect());
            Ok(())
        }
    }

    fn test_log(name: &str) -> std::fs::File {
        std::fs::File::create(format!(
            "/tmp/ah-test-gc-zfs-{name}-{}.log",
            std::process::id()
        ))
        .expect("create test log")
    }

    // Only used by the `#[cfg(unix)]` sudo-fallback tests below.
    #[cfg(unix)]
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
    fn make_executable(path: &std::path::Path) {
        let mut permissions = std::fs::metadata(path).expect("script metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).expect("chmod script");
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
        std::fs::write(&zfs_path, zfs_script).expect("write fake zfs");
        std::fs::write(&sudo_path, sudo_script).expect("write fake sudo");
        make_executable(&zfs_path);
        make_executable(&sudo_path);
        std::fs::write(argv_log, "").expect("initialize argv log");
    }

    fn old_zfs_creation_epoch() -> i64 {
        (chrono::Utc::now() - chrono::Duration::hours(i64::from(DEFAULT_ZFS_GC_MIN_AGE_HOURS) + 1))
            .timestamp()
    }

    fn recent_zfs_creation_epoch() -> i64 {
        (chrono::Utc::now() - chrono::Duration::hours(1)).timestamp()
    }

    fn default_zfs_gc_args(apply: bool) -> GcZfsSnapshotsArgs {
        GcZfsSnapshotsArgs {
            apply,
            include_session_snapshots: false,
            include_branch_clones: false,
            min_age_hours: DEFAULT_ZFS_GC_MIN_AGE_HOURS,
            dataset_prefixes: Vec::new(),
            json: false,
        }
    }

    #[cfg(unix)]
    #[test]
    fn system_zfs_gc_runner_falls_back_to_sudo_for_list() {
        let _env_lock = ENV_LOCK.lock().expect("environment lock");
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
    fn system_zfs_gc_runner_falls_back_to_sudo_for_destroy() {
        let _env_lock = ENV_LOCK.lock().expect("environment lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let fake_bin = temp.path().join("bin");
        let argv_log = temp.path().join("argv.log");
        write_fake_zfs_and_sudo(&fake_bin, &argv_log);
        let _path_guard = fake_zfs_sudo_path_guard(&fake_bin);
        let _log_guard = EnvVarGuard::set_os("AH_FAKE_ZFS_ARGV_LOG", argv_log.as_os_str().into());

        SystemZfsGcCommandRunner::non_root_for_tests()
            .zfs_run(&["destroy", "pool/work@ah_snapshot_sudo"])
            .expect("sudo fallback should destroy snapshot");
        let argv = std::fs::read_to_string(&argv_log).expect("read argv log");
        let test_log_path = write_test_log("sudo-destroy-fallback", &format!("argv=\n{argv}"));

        assert!(
            argv.lines().any(|line| line == "zfs\tdestroy\tpool/work@ah_snapshot_sudo"),
            "direct zfs destroy should be attempted first; log={}",
            test_log_path.display()
        );
        assert!(
            argv.lines()
                .any(|line| line == "sudo\t-n\tzfs\tdestroy\tpool/work@ah_snapshot_sudo"),
            "sudo -n fallback should retry zfs destroy; log={}",
            test_log_path.display()
        );
    }

    #[test]
    fn zfs_gc_default_excludes_session_snapshots_and_branch_clones() {
        let _log = test_log("default-excludes-session-and-branch");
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

        assert_eq!(
            names,
            vec!["rpool/ds-ah_clone_ah_1", "rpool/ds@ah_snapshot_ah_1"]
        );
        assert!(
            !names.iter().any(|name| name.contains("@ah_session_")),
            "session snapshots must require --include-session-snapshots"
        );
        assert!(
            !names.iter().any(|name| name.contains("-ah_branch_")),
            "branch clone datasets must require --include-branch-clones"
        );
        assert!(
            report.protected.is_empty(),
            "old default candidates should not be age-protected: {:?}",
            report.protected
        );
        assert!(report.dry_run);
        assert!(runner.commands().is_empty());
    }

    #[test]
    fn zfs_gc_include_branch_clones_includes_branch_clone_datasets() {
        let _log = test_log("include-branch-clones");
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

        assert_eq!(
            names,
            vec!["rpool/ds-ah_branch_ah_2", "rpool/ds-ah_clone_ah_1"]
        );
        assert!(report.protected.is_empty());
        assert!(runner.commands().is_empty());
    }

    #[test]
    fn zfs_gc_dataset_prefix_filters_candidates() {
        let _log = test_log("dataset-prefix");
        let old = old_zfs_creation_epoch();
        let runner = FakeZfsRunner::default()
            .with_list(
                "filesystem",
                &format!(
                    "rpool/keep-ah_clone_ah_1\t128K\t{old}\n\
                     rpool/drop-ah_clone_ah_2\t256K\t{old}\n"
                ),
            )
            .with_list(
                "snapshot",
                &format!(
                    "rpool/keep@ah_snapshot_ah_1\t4K\t{old}\n\
                     rpool/drop@ah_snapshot_ah_2\t8K\t{old}\n"
                ),
            );
        let mut args = default_zfs_gc_args(false);
        args.dataset_prefixes = vec!["rpool/keep".to_string()];

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        let names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();

        assert_eq!(
            names,
            vec!["rpool/keep-ah_clone_ah_1", "rpool/keep@ah_snapshot_ah_1"]
        );
    }

    #[test]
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
            );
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
                vec!["destroy", "-r", "rpool/ds-ah_clone_ah_1"],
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
                &format!("rpool/ds@ah_snapshot_recent\t4K\t{recent}\n"),
            );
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
                vec!["destroy", "-r", "rpool/ds-ah_clone_old"],
            ]
        );
        assert_eq!(
            report
                .destroyed
                .iter()
                .map(|resource| resource.name.as_str())
                .collect::<Vec<_>>(),
            vec!["rpool/ds-ah_clone_old"]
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
    fn zfs_gc_apply_protects_missing_or_unparseable_creation_times() {
        let _log = test_log("apply-protects-missing-unparseable");
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", "rpool/ds-ah_clone_missing\t128K\n")
            .with_list(
                "snapshot",
                "rpool/ds@ah_snapshot_bad\t4K\tnot-a-timestamp\n",
            );
        let args = default_zfs_gc_args(true);

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert!(report.candidates.is_empty());
        assert!(report.destroyed.is_empty());
        assert!(runner.commands().is_empty());
        assert_eq!(
            report
                .protected
                .iter()
                .map(|protected| protected.resource.name.as_str())
                .collect::<Vec<_>>(),
            vec!["rpool/ds-ah_clone_missing", "rpool/ds@ah_snapshot_bad"]
        );
        assert!(
            report
                .protected
                .iter()
                .all(|protected| protected.protection.contains("--min-age-hours 0")),
            "protected resources should explain the explicit cleanup override: {:?}",
            report.protected
        );
    }

    #[test]
    fn zfs_gc_min_age_zero_allows_immediate_destruction() {
        let _log = test_log("min-age-zero");
        let runner = FakeZfsRunner::default()
            .with_list("filesystem", "rpool/ds-ah_clone_now\t128K\tbad-creation\n")
            .with_list("snapshot", "rpool/ds@ah_snapshot_now\t4K\n");
        let mut args = default_zfs_gc_args(true);
        args.min_age_hours = 0;

        let report = run_zfs_snapshot_gc(&args, &runner).expect("gc report");
        assert!(
            report.errors.is_empty(),
            "unexpected errors: {:?}",
            report.errors
        );
        assert!(report.protected.is_empty());
        assert_eq!(
            runner.commands(),
            vec![
                vec!["unmount", "rpool/ds-ah_clone_now"],
                vec!["destroy", "-r", "rpool/ds-ah_clone_now"],
                vec!["destroy", "rpool/ds@ah_snapshot_now"],
            ]
        );
        assert_eq!(
            report
                .destroyed
                .iter()
                .map(|resource| resource.name.as_str())
                .collect::<Vec<_>>(),
            vec!["rpool/ds-ah_clone_now", "rpool/ds@ah_snapshot_now"]
        );
    }
}
