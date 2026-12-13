// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-neutral adapters for cloud image-backed starting-point artifacts.
//!
//! Cloud images are slower and more failure-prone than local image copies:
//! providers enforce account/region quotas, creation often completes
//! asynchronously, and a successful remote create can outlive the AH process
//! that requested it. This module keeps those concerns behind an injectable
//! operations boundary. The adapter persists create intent before the first
//! remote mutation, then resolves, adopts, or deletes cloud-native images by
//! provider-native ids during retry and reconciliation.

use std::collections::BTreeMap;
use std::time::Duration;

use ah_cloud_vm::{
    CloudImageCreateMappingRequest, CloudImageDeleteMappingRequest, CloudImageReference,
    CloudImageResolveMappingRequest, CloudImageSourceSpec,
};
use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArtifactKind, StartingPointRetentionClass,
};
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Provider-native image family/kind used by a cloud adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloudImageNativeKind {
    AwsAmi,
    GcpCustomImage,
    GcpImageFamily,
    AzureComputeGalleryVersion,
    AzureManagedImage,
    OciCustomImage,
    HetznerSnapshot,
    DigitalOceanCustomImage,
    OvhOpenStackImage,
    OpenStackGlanceImage,
    KubeVirtContainerDisk,
    NomadImageReference,
}

/// How a provider scopes a reusable image reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloudImageRegionScope {
    Global,
    Regional,
    Zonal,
    Cluster,
    Scheduler,
}

/// Provider-native creation strategy for starting-point images.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloudImageCreationFlow {
    CreateFromVm,
    ImportFromUrl,
    PromoteVolumeSnapshot,
    RegisterReference,
    ResolveExistingReference,
}

/// Static provider capabilities used by higher layers and validation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudImageProviderCapabilities {
    pub provider: String,
    pub native_kind: CloudImageNativeKind,
    pub region_scope: CloudImageRegionScope,
    pub creation_flows: Vec<CloudImageCreationFlow>,
    pub supports_delete: bool,
    pub supports_family_resolution: bool,
    pub supports_async_operations: bool,
    pub supports_replication: bool,
    pub quota_scope: String,
}

impl CloudImageProviderCapabilities {
    pub fn for_provider(provider: &str) -> Option<Self> {
        supported_cloud_image_provider_capabilities()
            .into_iter()
            .find(|capability| capability.provider == provider)
    }

    fn allows_flow(&self, flow: CloudImageCreationFlow) -> bool {
        self.creation_flows.contains(&flow)
    }
}

/// Capability profiles for the cloud image providers covered by M63.
pub fn supported_cloud_image_provider_capabilities() -> Vec<CloudImageProviderCapabilities> {
    use CloudImageCreationFlow::{
        CreateFromVm, ImportFromUrl, PromoteVolumeSnapshot, RegisterReference,
        ResolveExistingReference,
    };
    use CloudImageNativeKind::{
        AwsAmi, AzureComputeGalleryVersion, AzureManagedImage, DigitalOceanCustomImage,
        GcpCustomImage, GcpImageFamily, HetznerSnapshot, KubeVirtContainerDisk,
        NomadImageReference, OciCustomImage, OpenStackGlanceImage, OvhOpenStackImage,
    };
    use CloudImageRegionScope::{Cluster, Global, Regional, Scheduler};

    vec![
        capability(CapabilitySpec {
            provider: "aws-ec2",
            native_kind: AwsAmi,
            region_scope: Regional,
            creation_flows: vec![CreateFromVm, ImportFromUrl],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: true,
            quota_scope: "account-region",
        }),
        capability(CapabilitySpec {
            provider: "gcp-compute",
            native_kind: GcpCustomImage,
            region_scope: Global,
            creation_flows: vec![CreateFromVm, ImportFromUrl],
            supports_delete: true,
            supports_family_resolution: true,
            supports_async_operations: true,
            supports_replication: false,
            quota_scope: "project",
        }),
        capability(CapabilitySpec {
            provider: "gcp-compute-family",
            native_kind: GcpImageFamily,
            region_scope: Global,
            creation_flows: vec![ResolveExistingReference],
            supports_delete: false,
            supports_family_resolution: true,
            supports_async_operations: true,
            supports_replication: false,
            quota_scope: "project",
        }),
        capability(CapabilitySpec {
            provider: "azure-vm",
            native_kind: AzureManagedImage,
            region_scope: Regional,
            creation_flows: vec![CreateFromVm, ImportFromUrl],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: false,
            quota_scope: "subscription-region",
        }),
        capability(CapabilitySpec {
            provider: "azure-compute-gallery",
            native_kind: AzureComputeGalleryVersion,
            region_scope: Regional,
            creation_flows: vec![CreateFromVm, ImportFromUrl],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: true,
            quota_scope: "subscription-region",
        }),
        capability(CapabilitySpec {
            provider: "azure-managed-image",
            native_kind: AzureManagedImage,
            region_scope: Regional,
            creation_flows: vec![CreateFromVm],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: false,
            quota_scope: "subscription-region",
        }),
        capability(CapabilitySpec {
            provider: "oci-compute",
            native_kind: OciCustomImage,
            region_scope: Regional,
            creation_flows: vec![CreateFromVm, ImportFromUrl],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: true,
            quota_scope: "tenancy-region",
        }),
        capability(CapabilitySpec {
            provider: "hetzner-cloud",
            native_kind: HetznerSnapshot,
            region_scope: Regional,
            creation_flows: vec![CreateFromVm, ResolveExistingReference],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: false,
            supports_replication: false,
            quota_scope: "project-region",
        }),
        capability(CapabilitySpec {
            provider: "digitalocean",
            native_kind: DigitalOceanCustomImage,
            region_scope: Regional,
            creation_flows: vec![ImportFromUrl, ResolveExistingReference],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: true,
            quota_scope: "account-region",
        }),
        capability(CapabilitySpec {
            provider: "ovh-cloud",
            native_kind: OvhOpenStackImage,
            region_scope: Regional,
            creation_flows: vec![
                ImportFromUrl,
                PromoteVolumeSnapshot,
                ResolveExistingReference,
            ],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: false,
            quota_scope: "project-region",
        }),
        capability(CapabilitySpec {
            provider: "ovh-openstack",
            native_kind: OvhOpenStackImage,
            region_scope: Regional,
            creation_flows: vec![
                ImportFromUrl,
                PromoteVolumeSnapshot,
                ResolveExistingReference,
            ],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: false,
            quota_scope: "project-region",
        }),
        capability(CapabilitySpec {
            provider: "openstack",
            native_kind: OpenStackGlanceImage,
            region_scope: Regional,
            creation_flows: vec![
                ImportFromUrl,
                PromoteVolumeSnapshot,
                ResolveExistingReference,
            ],
            supports_delete: true,
            supports_family_resolution: false,
            supports_async_operations: true,
            supports_replication: false,
            quota_scope: "project-region",
        }),
        capability(CapabilitySpec {
            provider: "kubevirt",
            native_kind: KubeVirtContainerDisk,
            region_scope: Cluster,
            creation_flows: vec![RegisterReference, ResolveExistingReference],
            supports_delete: false,
            supports_family_resolution: false,
            supports_async_operations: false,
            supports_replication: false,
            quota_scope: "cluster",
        }),
        capability(CapabilitySpec {
            provider: "nomad-job",
            native_kind: NomadImageReference,
            region_scope: Scheduler,
            creation_flows: vec![RegisterReference, ResolveExistingReference],
            supports_delete: false,
            supports_family_resolution: false,
            supports_async_operations: false,
            supports_replication: false,
            quota_scope: "scheduler",
        }),
        capability(CapabilitySpec {
            provider: "nomad",
            native_kind: NomadImageReference,
            region_scope: Scheduler,
            creation_flows: vec![RegisterReference, ResolveExistingReference],
            supports_delete: false,
            supports_family_resolution: false,
            supports_async_operations: false,
            supports_replication: false,
            quota_scope: "scheduler",
        }),
    ]
}

struct CapabilitySpec {
    provider: &'static str,
    native_kind: CloudImageNativeKind,
    region_scope: CloudImageRegionScope,
    creation_flows: Vec<CloudImageCreationFlow>,
    supports_delete: bool,
    supports_family_resolution: bool,
    supports_async_operations: bool,
    supports_replication: bool,
    quota_scope: &'static str,
}

fn capability(spec: CapabilitySpec) -> CloudImageProviderCapabilities {
    CloudImageProviderCapabilities {
        provider: spec.provider.to_string(),
        native_kind: spec.native_kind,
        region_scope: spec.region_scope,
        creation_flows: spec.creation_flows,
        supports_delete: spec.supports_delete,
        supports_family_resolution: spec.supports_family_resolution,
        supports_async_operations: spec.supports_async_operations,
        supports_replication: spec.supports_replication,
        quota_scope: spec.quota_scope.to_string(),
    }
}

/// Source from which a cloud image can be created or resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CloudImageSource {
    Vm {
        vm_id: String,
    },
    Url {
        url: String,
        sha256: Option<String>,
    },
    VolumeSnapshot {
        snapshot_id: String,
    },
    ContainerDisk {
        pull_spec: String,
    },
    ExistingReference {
        reference: ProviderNativeArtifactRef,
    },
}

impl CloudImageSource {
    fn flow(&self) -> CloudImageCreationFlow {
        match self {
            Self::Vm { .. } => CloudImageCreationFlow::CreateFromVm,
            Self::Url { .. } => CloudImageCreationFlow::ImportFromUrl,
            Self::VolumeSnapshot { .. } => CloudImageCreationFlow::PromoteVolumeSnapshot,
            Self::ContainerDisk { .. } => CloudImageCreationFlow::RegisterReference,
            Self::ExistingReference { .. } => CloudImageCreationFlow::ResolveExistingReference,
        }
    }
}

/// Provider-reported replica state for the primary region and any copies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudImageReplicaStatus {
    pub region: String,
    pub state: CloudImageReplicaState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_native_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloudImageReplicaState {
    Pending,
    Replicating,
    Available,
    Failed,
}

/// Provider-native replica metadata key embedded in
/// [`ProviderNativeArtifactRef::metadata`].
///
/// The value is a JSON array of [`CloudImageReplicaStatus`] entries. GC uses
/// this provider-neutral metadata to delete explicit regional replicas before
/// dropping the primary artifact ownership row.
pub const CLOUD_IMAGE_REPLICAS_METADATA_KEY: &str = "cloud_image_replicas_json";

pub fn encode_cloud_image_replicas_metadata(
    replicas: &[CloudImageReplicaStatus],
) -> Result<String> {
    serde_json::to_string(replicas).context("serialize cloud image replica metadata")
}

pub fn decode_cloud_image_replicas_metadata(
    metadata: &BTreeMap<String, String>,
) -> Result<Vec<CloudImageReplicaStatus>> {
    let Some(value) = metadata.get(CLOUD_IMAGE_REPLICAS_METADATA_KEY) else {
        return Ok(Vec::new());
    };
    serde_json::from_str(value).context("decode cloud image replica metadata")
}

/// Provider-reported or AH-estimated image storage cost metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudImageCostMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_monthly_storage_cost_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_gib_month: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// A resolved cloud image artifact that can be used by launch code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudImageArtifact {
    pub kind: StartingPointArtifactKind,
    pub provider_native_ref: ProviderNativeArtifactRef,
    pub native_kind: CloudImageNativeKind,
    pub primary_region: String,
    #[serde(default)]
    pub replicas: Vec<CloudImageReplicaStatus>,
    #[serde(default)]
    pub provider_native_ids: BTreeMap<String, String>,
    #[serde(default)]
    pub cost: CloudImageCostMetadata,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

impl CloudImageArtifact {
    pub fn available_in_primary_region(&self) -> bool {
        self.replicas.iter().any(|replica| {
            replica.region == self.primary_region
                && replica.state == CloudImageReplicaState::Available
        })
    }
}

/// Cloud image create request accepted by [`CloudImageAdapter`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudImageCreateRequest {
    pub logical_artifact_id: String,
    pub provider: String,
    pub source: CloudImageSource,
    pub target_name: String,
    pub primary_region: String,
    #[serde(default)]
    pub replica_regions: Vec<String>,
    pub architecture: String,
    pub idempotency_token: String,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    pub retention_class: StartingPointRetentionClass,
}

/// Stored status for a cloud image create/delete intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloudImageIntentStatus {
    CreateIntentRecorded,
    RemoteCreateInFlight,
    AwaitingRemoteOperation,
    Ready,
    /// An orphan [`CloudImageOrphanPolicy::Delete`] found, recorded with its
    /// provider-native reference before the remote delete. It stays here,
    /// unfinished, so every reconcile retries the delete, until the
    /// provider confirms it or the image no longer resolves.
    Deleting,
    Deleted,
    Failed,
}

/// Durable intent persisted before a remote cloud image mutation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudImageIntent {
    pub logical_artifact_id: String,
    pub request: CloudImageCreateRequest,
    pub status: CloudImageIntentStatus,
    pub recorded_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<CloudImageArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl CloudImageIntent {
    pub fn new(request: CloudImageCreateRequest, now: DateTime<Utc>) -> Self {
        Self {
            logical_artifact_id: request.logical_artifact_id.clone(),
            request,
            status: CloudImageIntentStatus::CreateIntentRecorded,
            recorded_at: now,
            updated_at: now,
            operation_handle: None,
            artifact: None,
            last_error: None,
        }
    }
}

/// Durable intent persistence used by the adapter.
#[async_trait]
pub trait CloudImageIntentStore: Send + Sync {
    async fn put_intent(&self, intent: CloudImageIntent) -> Result<()>;
    async fn get_intent(&self, logical_artifact_id: &str) -> Result<Option<CloudImageIntent>>;
    async fn list_unfinished_intents(&self) -> Result<Vec<CloudImageIntent>>;
}

/// Coarse provider quota state relevant to image creation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudImageQuota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_images: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_images: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_operations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_concurrent_operations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_gib_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_gib_used: Option<u64>,
}

impl CloudImageQuota {
    fn ensure_create_allowed(&self) -> Result<()> {
        if let (Some(current), Some(max)) = (self.current_images, self.max_images) {
            if current >= max {
                bail!("cloud image quota exceeded: image count {current}/{max}");
            }
        }
        if let (Some(current), Some(max)) = (
            self.current_concurrent_operations,
            self.max_concurrent_operations,
        ) {
            if current >= max {
                bail!("cloud image quota exceeded: concurrent operations {current}/{max}");
            }
        }
        if let (Some(used), Some(limit)) = (self.storage_gib_used, self.storage_gib_limit) {
            if used >= limit {
                bail!("cloud image quota exceeded: storage {used}/{limit} GiB");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudImageCreateResult {
    Ready(Box<CloudImageArtifact>),
    Operation { handle: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudImageOperationStatus {
    InProgress,
    Ready(Box<CloudImageArtifact>),
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloudImageDeleteOutcome {
    pub deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudImageResolveRequest {
    pub provider: String,
    pub target_name: String,
    pub primary_region: String,
    pub reference: Option<ProviderNativeArtifactRef>,
}

/// Testable cloud image operations boundary. Production implementations wrap
/// provider-native image APIs or the existing `ah-cloud-vm` build-image surface.
#[async_trait]
pub trait CloudImageOperations: Send + Sync {
    async fn check_quota(&self, request: &CloudImageCreateRequest) -> Result<CloudImageQuota>;
    async fn create_image(&self, intent: &CloudImageIntent) -> Result<CloudImageCreateResult>;
    async fn resolve_image(
        &self,
        request: &CloudImageResolveRequest,
    ) -> Result<Option<CloudImageArtifact>>;
    async fn wait_operation(&self, operation_handle: &str) -> Result<CloudImageOperationStatus>;
    async fn delete_image(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<CloudImageDeleteOutcome>;
}

/// Eventual-consistency retry settings for read-after-create resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudImageConsistencyPolicy {
    pub max_resolve_attempts: usize,
    pub retry_delay: Duration,
}

impl Default for CloudImageConsistencyPolicy {
    fn default() -> Self {
        Self {
            max_resolve_attempts: 3,
            retry_delay: Duration::from_millis(250),
        }
    }
}

/// What [`CloudImageAdapter::reconcile`] does with an image whose create
/// was never recorded as finished (an orphan).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudImageOrphanPolicy {
    /// Record the image as the intent's artifact.
    Adopt,
    /// Delete the image. The orphan is recorded (status
    /// [`CloudImageIntentStatus::Deleting`]) before the delete, and a delete
    /// that fails or that the provider returns from with the image still
    /// there is retried by the next reconcile.
    Delete,
}

#[derive(Clone, Debug)]
pub struct CloudImageAdapterOptions {
    pub orphan_policy: CloudImageOrphanPolicy,
    pub consistency: CloudImageConsistencyPolicy,
}

impl Default for CloudImageAdapterOptions {
    fn default() -> Self {
        Self {
            orphan_policy: CloudImageOrphanPolicy::Adopt,
            consistency: CloudImageConsistencyPolicy::default(),
        }
    }
}

/// Logical artifact ids by what one [`CloudImageAdapter::reconcile`] pass
/// did with them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudImageReconcileReport {
    pub adopted: Vec<String>,
    /// Orphans that no longer exist, deleted by this pass or found gone.
    pub deleted: Vec<String>,
    /// Intents left for a later pass: an operation in flight, an image not
    /// resolved yet, or an orphan the provider has not deleted yet.
    pub still_pending: Vec<String>,
    /// Intents this pass failed on. An orphan whose delete failed is among
    /// them but stays [`CloudImageIntentStatus::Deleting`], so the next
    /// pass retries it; any other failure is recorded as
    /// [`CloudImageIntentStatus::Failed`].
    pub failed: Vec<String>,
}

/// Launch request surface produced after resolving a logical starting-point
/// artifact to a provider-native image id/ref.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudImageLaunchRequest {
    pub provider: String,
    pub region: String,
    pub image_ref: ProviderNativeArtifactRef,
    pub size_class: String,
    pub tags: BTreeMap<String, String>,
}

/// Provider-neutral cloud image adapter.
pub struct CloudImageAdapter<S, O> {
    store: S,
    operations: O,
    options: CloudImageAdapterOptions,
}

impl<S, O> CloudImageAdapter<S, O> {
    pub fn new(store: S, operations: O) -> Self {
        Self {
            store,
            operations,
            options: CloudImageAdapterOptions::default(),
        }
    }

    pub fn with_options(mut self, options: CloudImageAdapterOptions) -> Self {
        self.options = options;
        self
    }
}

impl<S, O> CloudImageAdapter<S, O>
where
    S: CloudImageIntentStore,
    O: CloudImageOperations,
{
    pub async fn create(&self, request: CloudImageCreateRequest) -> Result<CloudImageIntent> {
        validate_create_request(&request)?;
        let quota = self.operations.check_quota(&request).await?;
        quota.ensure_create_allowed()?;

        let now = Utc::now();
        let mut intent = CloudImageIntent::new(request, now);
        self.store.put_intent(intent.clone()).await?;

        intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
        intent.updated_at = Utc::now();
        self.store.put_intent(intent.clone()).await?;

        match self.operations.create_image(&intent).await? {
            CloudImageCreateResult::Ready(artifact) => {
                intent.status = CloudImageIntentStatus::Ready;
                intent.updated_at = Utc::now();
                intent.artifact = Some(*artifact);
                intent.operation_handle = None;
                self.store.put_intent(intent.clone()).await?;
            }
            CloudImageCreateResult::Operation { handle } => {
                intent.status = CloudImageIntentStatus::AwaitingRemoteOperation;
                intent.updated_at = Utc::now();
                intent.operation_handle = Some(handle);
                self.store.put_intent(intent.clone()).await?;
            }
        }
        Ok(intent)
    }

    pub async fn resolve(
        &self,
        request: CloudImageResolveRequest,
    ) -> Result<Option<CloudImageArtifact>> {
        let attempts = self.options.consistency.max_resolve_attempts.max(1);
        for attempt in 0..attempts {
            if let Some(artifact) = self.operations.resolve_image(&request).await? {
                return Ok(Some(artifact));
            }
            if attempt + 1 < attempts && !self.options.consistency.retry_delay.is_zero() {
                tokio::time::sleep(self.options.consistency.retry_delay).await;
            }
        }
        Ok(None)
    }

    pub async fn delete(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<CloudImageDeleteOutcome> {
        self.operations.delete_image(reference).await
    }

    pub async fn reconcile(&self) -> Result<CloudImageReconcileReport> {
        let mut report = CloudImageReconcileReport::default();
        for mut intent in self.store.list_unfinished_intents().await? {
            match self.reconcile_one(&mut intent).await {
                Ok(ReconcileOneOutcome::Adopted) => report.adopted.push(intent.logical_artifact_id),
                Ok(ReconcileOneOutcome::Deleted) => report.deleted.push(intent.logical_artifact_id),
                Ok(ReconcileOneOutcome::Pending) => {
                    report.still_pending.push(intent.logical_artifact_id);
                }
                Ok(ReconcileOneOutcome::Failed) => report.failed.push(intent.logical_artifact_id),
                Err(err) => {
                    intent.status = CloudImageIntentStatus::Failed;
                    intent.last_error = Some(err.to_string());
                    intent.updated_at = Utc::now();
                    self.store.put_intent(intent.clone()).await?;
                    report.failed.push(intent.logical_artifact_id);
                }
            }
        }
        Ok(report)
    }

    pub async fn build_launch_request(
        &self,
        logical_artifact_id: &str,
        region: impl Into<String>,
        size_class: impl Into<String>,
        tags: BTreeMap<String, String>,
    ) -> Result<CloudImageLaunchRequest> {
        let region = region.into();
        let mut intent = self
            .store
            .get_intent(logical_artifact_id)
            .await?
            .ok_or_else(|| anyhow!("cloud image intent {logical_artifact_id} not found"))?;

        let artifact = match intent.artifact.clone() {
            Some(artifact) if intent.status == CloudImageIntentStatus::Ready => artifact,
            _ => {
                let request = resolve_request_for_intent(&intent);
                self.resolve(request)
                    .await?
                    .ok_or_else(|| anyhow!("cloud image {logical_artifact_id} is not resolved"))?
            }
        };

        intent.status = CloudImageIntentStatus::Ready;
        intent.artifact = Some(artifact.clone());
        intent.updated_at = Utc::now();
        self.store.put_intent(intent).await?;

        Ok(CloudImageLaunchRequest {
            provider: artifact.provider_native_ref.provider.clone(),
            region,
            image_ref: artifact.provider_native_ref,
            size_class: size_class.into(),
            tags,
        })
    }

    async fn reconcile_one(&self, intent: &mut CloudImageIntent) -> Result<ReconcileOneOutcome> {
        // An orphan whose delete is not confirmed yet is retried from the
        // reference recorded for it, whatever the policy is now: the image
        // was already judged an orphan.
        if intent.status == CloudImageIntentStatus::Deleting {
            if let Some(artifact) = intent.artifact.clone() {
                return self.delete_orphan(intent, artifact).await;
            }
        }

        if let Some(handle) = intent.operation_handle.clone() {
            match self.operations.wait_operation(&handle).await? {
                CloudImageOperationStatus::Ready(artifact) => {
                    self.adopt_intent(intent, *artifact).await?;
                    return Ok(ReconcileOneOutcome::Adopted);
                }
                CloudImageOperationStatus::Failed(message) => {
                    intent.status = CloudImageIntentStatus::Failed;
                    intent.last_error = Some(message);
                    intent.updated_at = Utc::now();
                    self.store.put_intent(intent.clone()).await?;
                    return Ok(ReconcileOneOutcome::Failed);
                }
                CloudImageOperationStatus::InProgress => return Ok(ReconcileOneOutcome::Pending),
            }
        }

        let request = resolve_request_for_intent(intent);
        let Some(artifact) = self.resolve(request).await? else {
            return Ok(ReconcileOneOutcome::Pending);
        };

        match self.options.orphan_policy {
            CloudImageOrphanPolicy::Adopt => {
                self.adopt_intent(intent, artifact).await?;
                Ok(ReconcileOneOutcome::Adopted)
            }
            CloudImageOrphanPolicy::Delete => self.delete_orphan(intent, artifact).await,
        }
    }

    /// Delete the orphan `artifact` of `intent`, keeping it recorded until
    /// the delete is confirmed.
    ///
    /// The orphan is persisted as [`CloudImageIntentStatus::Deleting`], with
    /// its provider-native reference, before the remote delete, so neither a
    /// crash nor a failed call loses track of an image nothing else
    /// references. A provider call that fails is recorded as the intent's
    /// last error and reported as failed, and the intent stays `Deleting`
    /// for the next reconcile; it does not end as `Failed`, which no
    /// reconcile lists again. A delete that deleted nothing is confirmed
    /// only when the image no longer resolves.
    async fn delete_orphan(
        &self,
        intent: &mut CloudImageIntent,
        artifact: CloudImageArtifact,
    ) -> Result<ReconcileOneOutcome> {
        let reference = artifact.provider_native_ref.reference.clone();
        if intent.status != CloudImageIntentStatus::Deleting
            || intent.artifact.as_ref() != Some(&artifact)
        {
            intent.status = CloudImageIntentStatus::Deleting;
            intent.operation_handle = None;
            intent.artifact = Some(artifact);
            intent.updated_at = Utc::now();
            self.store.put_intent(intent.clone()).await?;
        }

        let deleted = match self.delete_recorded_orphan(intent).await {
            Ok(deleted) => deleted,
            Err(error) => {
                intent.last_error =
                    Some(format!("delete orphan cloud image {reference}: {error:#}"));
                intent.updated_at = Utc::now();
                self.store.put_intent(intent.clone()).await?;
                return Ok(ReconcileOneOutcome::Failed);
            }
        };
        if !deleted {
            intent.last_error = Some(format!(
                "orphan cloud image {reference} still exists after its delete; retrying on the \
                 next reconcile"
            ));
            intent.updated_at = Utc::now();
            self.store.put_intent(intent.clone()).await?;
            return Ok(ReconcileOneOutcome::Pending);
        }

        intent.status = CloudImageIntentStatus::Deleted;
        intent.last_error = None;
        intent.updated_at = Utc::now();
        self.store.put_intent(intent.clone()).await?;
        Ok(ReconcileOneOutcome::Deleted)
    }

    /// Delete the orphan recorded on `intent` and say whether it is gone:
    /// deleted by this call, or no longer resolving because an earlier
    /// delete finished or someone else removed it.
    async fn delete_recorded_orphan(&self, intent: &CloudImageIntent) -> Result<bool> {
        let artifact = intent.artifact.as_ref().ok_or_else(|| {
            anyhow!(
                "orphan intent {} records no image",
                intent.logical_artifact_id
            )
        })?;
        if self.operations.delete_image(&artifact.provider_native_ref).await?.deleted {
            return Ok(true);
        }
        let still_resolves = self
            .operations
            .resolve_image(&resolve_request_for_intent(intent))
            .await?
            .is_some();
        Ok(!still_resolves)
    }

    async fn adopt_intent(
        &self,
        intent: &mut CloudImageIntent,
        artifact: CloudImageArtifact,
    ) -> Result<()> {
        intent.status = CloudImageIntentStatus::Ready;
        intent.operation_handle = None;
        intent.artifact = Some(artifact);
        intent.last_error = None;
        intent.updated_at = Utc::now();
        self.store.put_intent(intent.clone()).await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReconcileOneOutcome {
    Adopted,
    Deleted,
    Pending,
    Failed,
}

fn validate_create_request(request: &CloudImageCreateRequest) -> Result<()> {
    if request.logical_artifact_id.trim().is_empty() {
        bail!("cloud image logical artifact id is required");
    }
    if request.target_name.trim().is_empty() {
        bail!("cloud image target name is required");
    }
    if request.primary_region.trim().is_empty() {
        bail!("cloud image primary region is required");
    }
    if request.idempotency_token.trim().is_empty() {
        bail!("cloud image idempotency token is required");
    }
    let capability = CloudImageProviderCapabilities::for_provider(&request.provider)
        .ok_or_else(|| anyhow!("unsupported cloud image provider {}", request.provider))?;
    if !capability.allows_flow(request.source.flow()) {
        bail!(
            "provider {} does not support {:?} cloud image flow",
            request.provider,
            request.source.flow()
        );
    }
    if !capability.supports_replication && !request.replica_regions.is_empty() {
        bail!(
            "provider {} does not support cloud image replication",
            request.provider
        );
    }
    Ok(())
}

fn resolve_request_for_intent(intent: &CloudImageIntent) -> CloudImageResolveRequest {
    CloudImageResolveRequest {
        provider: intent.request.provider.clone(),
        target_name: intent.request.target_name.clone(),
        primary_region: intent.request.primary_region.clone(),
        reference: intent.artifact.as_ref().map(|artifact| artifact.provider_native_ref.clone()),
    }
}

/// Convert an M63 starting-point create request into the `ah-cloud-vm`
/// provider image operation boundary.
pub fn cloud_vm_create_mapping_request(
    request: &CloudImageCreateRequest,
) -> CloudImageCreateMappingRequest {
    CloudImageCreateMappingRequest {
        provider_id: request.provider.clone(),
        source: cloud_vm_source_spec(&request.source),
        name: request.target_name.clone(),
        region: request.primary_region.clone(),
        replica_regions: request.replica_regions.clone(),
        architecture: request.architecture.clone(),
        idempotency_token: request.idempotency_token.clone(),
        tags: request.tags.clone(),
    }
}

/// Convert an M63 resolve request into the `ah-cloud-vm` provider image
/// operation boundary.
pub fn cloud_vm_resolve_mapping_request(
    request: &CloudImageResolveRequest,
) -> CloudImageResolveMappingRequest {
    CloudImageResolveMappingRequest {
        provider_id: request.provider.clone(),
        name: request.target_name.clone(),
        region: request.primary_region.clone(),
        reference: request.reference.as_ref().map(cloud_vm_reference),
    }
}

/// Convert a provider-native starting-point reference into the `ah-cloud-vm`
/// delete operation boundary.
pub fn cloud_vm_delete_mapping_request(
    reference: &ProviderNativeArtifactRef,
) -> CloudImageDeleteMappingRequest {
    CloudImageDeleteMappingRequest {
        reference: cloud_vm_reference(reference),
    }
}

fn cloud_vm_source_spec(source: &CloudImageSource) -> CloudImageSourceSpec {
    match source {
        CloudImageSource::Vm { vm_id } => CloudImageSourceSpec::Vm {
            vm_id: vm_id.clone(),
        },
        CloudImageSource::Url { url, sha256 } => CloudImageSourceSpec::Url {
            url: url.clone(),
            sha256: sha256.clone(),
        },
        CloudImageSource::VolumeSnapshot { snapshot_id } => CloudImageSourceSpec::VolumeSnapshot {
            snapshot_id: snapshot_id.clone(),
        },
        CloudImageSource::ContainerDisk { pull_spec } => CloudImageSourceSpec::ContainerDisk {
            pull_spec: pull_spec.clone(),
        },
        CloudImageSource::ExistingReference { reference } => {
            CloudImageSourceSpec::ExistingReference {
                reference: cloud_vm_reference(reference),
            }
        }
    }
}

fn cloud_vm_reference(reference: &ProviderNativeArtifactRef) -> CloudImageReference {
    CloudImageReference {
        provider_id: reference.provider.clone(),
        native_id: reference.reference.clone(),
        scope: reference.metadata.get("region").cloned(),
        metadata: reference.metadata.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use ah_local_db::Database;
    use sqlx::Row;

    use super::*;

    struct SqliteCloudImageIntentStore {
        pool: sqlx::AnyPool,
    }

    impl SqliteCloudImageIntentStore {
        async fn new() -> Result<Self> {
            let db = Database::open_in_memory().await?;
            sqlx::query(
                r#"
                CREATE TABLE test_cloud_image_intents (
                    logical_artifact_id TEXT PRIMARY KEY,
                    intent_json TEXT NOT NULL
                )
                "#,
            )
            .execute(db.pool())
            .await?;
            Ok(Self {
                pool: db.pool().clone(),
            })
        }
    }

    #[async_trait]
    impl CloudImageIntentStore for Arc<SqliteCloudImageIntentStore> {
        async fn put_intent(&self, intent: CloudImageIntent) -> Result<()> {
            let intent_json = serde_json::to_string(&intent)?;
            sqlx::query(
                r#"
                INSERT INTO test_cloud_image_intents (logical_artifact_id, intent_json)
                VALUES (?, ?)
                ON CONFLICT(logical_artifact_id)
                DO UPDATE SET intent_json = excluded.intent_json
                "#,
            )
            .bind(&intent.logical_artifact_id)
            .bind(intent_json)
            .execute(&self.pool)
            .await?;
            Ok(())
        }

        async fn get_intent(&self, logical_artifact_id: &str) -> Result<Option<CloudImageIntent>> {
            let row = sqlx::query(
                "SELECT intent_json FROM test_cloud_image_intents WHERE logical_artifact_id = ?",
            )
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
            let rows = sqlx::query("SELECT intent_json FROM test_cloud_image_intents")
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

    #[derive(Default)]
    struct MockCloudImageOperations {
        store: Mutex<Option<Arc<SqliteCloudImageIntentStore>>>,
        images: Mutex<HashMap<String, CloudImageArtifact>>,
        create_calls: Mutex<Vec<String>>,
        resolve_calls: Mutex<Vec<CloudImageResolveRequest>>,
        delete_calls: Mutex<Vec<String>>,
        /// Upcoming `delete_image` calls that fail, deleting nothing.
        failing_deletes: Mutex<usize>,
        /// Upcoming `delete_image` calls that return without deleting the
        /// image, which stays (a provider that accepted nothing yet).
        declined_deletes: Mutex<usize>,
        assert_intent_before_create: bool,
    }

    impl MockCloudImageOperations {
        fn with_record_before_create_assertion(store: Arc<SqliteCloudImageIntentStore>) -> Self {
            Self {
                store: Mutex::new(Some(store)),
                assert_intent_before_create: true,
                ..Self::default()
            }
        }

        fn seed_image(&self, target_name: &str, artifact: CloudImageArtifact) {
            self.images
                .lock()
                .expect("images mutex poisoned")
                .insert(target_name.to_string(), artifact);
        }

        fn create_call_count(&self) -> usize {
            self.create_calls.lock().expect("create mutex poisoned").len()
        }

        fn resolve_calls(&self) -> Vec<CloudImageResolveRequest> {
            self.resolve_calls.lock().expect("resolve mutex poisoned").clone()
        }

        fn delete_calls(&self) -> Vec<String> {
            self.delete_calls.lock().expect("delete mutex poisoned").clone()
        }

        fn fail_next_deletes(&self, count: usize) {
            *self.failing_deletes.lock().expect("delete mutex poisoned") = count;
        }

        fn decline_next_deletes(&self, count: usize) {
            *self.declined_deletes.lock().expect("delete mutex poisoned") = count;
        }

        fn holds_image(&self, image_id: &str) -> bool {
            self.images
                .lock()
                .expect("images mutex poisoned")
                .values()
                .any(|artifact| artifact.provider_native_ref.reference == image_id)
        }
    }

    /// Take one unit of a pending-failure counter, if any is left.
    fn take_one(counter: &Mutex<usize>) -> bool {
        let mut remaining = counter.lock().expect("counter mutex poisoned");
        if *remaining == 0 {
            return false;
        }
        *remaining -= 1;
        true
    }

    #[async_trait]
    impl CloudImageOperations for Arc<MockCloudImageOperations> {
        async fn check_quota(&self, _request: &CloudImageCreateRequest) -> Result<CloudImageQuota> {
            Ok(CloudImageQuota {
                max_images: Some(10),
                current_images: Some(0),
                max_concurrent_operations: Some(2),
                current_concurrent_operations: Some(0),
                storage_gib_limit: Some(1024),
                storage_gib_used: Some(12),
            })
        }

        async fn create_image(&self, intent: &CloudImageIntent) -> Result<CloudImageCreateResult> {
            if self.assert_intent_before_create {
                let store = self
                    .store
                    .lock()
                    .expect("store mutex poisoned")
                    .clone()
                    .expect("store should be installed");
                let persisted = store
                    .get_intent(&intent.logical_artifact_id)
                    .await?
                    .expect("intent must be durable before remote create");
                assert_eq!(
                    persisted.status,
                    CloudImageIntentStatus::RemoteCreateInFlight
                );
            }
            self.create_calls
                .lock()
                .expect("create mutex poisoned")
                .push(intent.logical_artifact_id.clone());
            let artifact = artifact(
                &intent.request.provider,
                "ami-m63-created",
                &intent.request.target_name,
                &intent.request.primary_region,
            );
            self.seed_image(&intent.request.target_name, artifact.clone());
            Ok(CloudImageCreateResult::Ready(Box::new(artifact)))
        }

        async fn resolve_image(
            &self,
            request: &CloudImageResolveRequest,
        ) -> Result<Option<CloudImageArtifact>> {
            self.resolve_calls.lock().expect("resolve mutex poisoned").push(request.clone());
            Ok(self
                .images
                .lock()
                .expect("images mutex poisoned")
                .get(&request.target_name)
                .cloned())
        }

        async fn wait_operation(
            &self,
            _operation_handle: &str,
        ) -> Result<CloudImageOperationStatus> {
            Ok(CloudImageOperationStatus::InProgress)
        }

        async fn delete_image(
            &self,
            reference: &ProviderNativeArtifactRef,
        ) -> Result<CloudImageDeleteOutcome> {
            self.delete_calls
                .lock()
                .expect("delete mutex poisoned")
                .push(reference.reference.clone());
            if take_one(&self.failing_deletes) {
                bail!(
                    "mock provider throttled the delete of {}",
                    reference.reference
                );
            }
            if take_one(&self.declined_deletes) {
                return Ok(CloudImageDeleteOutcome { deleted: false });
            }
            let removed = self.images.lock().expect("images mutex poisoned").iter().find_map(
                |(key, artifact)| {
                    (artifact.provider_native_ref.reference == reference.reference)
                        .then(|| key.clone())
                },
            );
            if let Some(key) = removed {
                self.images.lock().expect("images mutex poisoned").remove(&key);
                Ok(CloudImageDeleteOutcome { deleted: true })
            } else {
                Ok(CloudImageDeleteOutcome { deleted: false })
            }
        }
    }

    fn request(logical_artifact_id: &str, target_name: &str) -> CloudImageCreateRequest {
        CloudImageCreateRequest {
            logical_artifact_id: logical_artifact_id.to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: "i-build".to_string(),
            },
            target_name: target_name.to_string(),
            primary_region: "us-east-1".to_string(),
            replica_regions: vec!["us-west-2".to_string()],
            architecture: "x86_64".to_string(),
            idempotency_token: format!("idem-{logical_artifact_id}"),
            tags: BTreeMap::from([("ah-owner".to_string(), "m63-test".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        }
    }

    fn pending_intent(logical_artifact_id: &str, target_name: &str) -> CloudImageIntent {
        CloudImageIntent::new(request(logical_artifact_id, target_name), Utc::now())
    }

    fn artifact(
        provider: &str,
        image_id: &str,
        target_name: &str,
        primary_region: &str,
    ) -> CloudImageArtifact {
        let mut ids = BTreeMap::new();
        ids.insert("image_id".to_string(), image_id.to_string());
        CloudImageArtifact {
            kind: StartingPointArtifactKind::CloudVmImage,
            provider_native_ref: ProviderNativeArtifactRef {
                provider: provider.to_string(),
                reference: image_id.to_string(),
                metadata: BTreeMap::from([
                    ("native_kind".to_string(), "aws-ami".to_string()),
                    ("name".to_string(), target_name.to_string()),
                ]),
            },
            native_kind: CloudImageNativeKind::AwsAmi,
            primary_region: primary_region.to_string(),
            replicas: vec![
                CloudImageReplicaStatus {
                    region: primary_region.to_string(),
                    state: CloudImageReplicaState::Available,
                    provider_native_id: Some(image_id.to_string()),
                    message: None,
                },
                CloudImageReplicaStatus {
                    region: "us-west-2".to_string(),
                    state: CloudImageReplicaState::Available,
                    provider_native_id: Some(format!("{image_id}-replica")),
                    message: None,
                },
            ],
            provider_native_ids: ids,
            cost: CloudImageCostMetadata {
                currency: Some("USD".to_string()),
                estimated_monthly_storage_cost_micros: Some(1_250_000),
                storage_gib_month: Some(25),
                source: Some("mock-price-sheet".to_string()),
            },
            size_bytes: Some(25 * 1024 * 1024 * 1024),
            created_at: Some(Utc::now()),
        }
    }

    #[test]
    fn cloud_image_replica_metadata_round_trips() {
        let replicas = vec![
            CloudImageReplicaStatus {
                region: "us-east-1".to_string(),
                state: CloudImageReplicaState::Available,
                provider_native_id: Some("ami-primary".to_string()),
                message: None,
            },
            CloudImageReplicaStatus {
                region: "us-west-2".to_string(),
                state: CloudImageReplicaState::Available,
                provider_native_id: Some("ami-replica".to_string()),
                message: Some("copy complete".to_string()),
            },
        ];
        let encoded = encode_cloud_image_replicas_metadata(&replicas).unwrap();
        let metadata = BTreeMap::from([(CLOUD_IMAGE_REPLICAS_METADATA_KEY.to_string(), encoded)]);

        let decoded = decode_cloud_image_replicas_metadata(&metadata).unwrap();

        assert_eq!(decoded, replicas);
    }

    fn write_log(path: &Path, body: impl AsRef<str>) {
        fs::write(path, body.as_ref()).expect("write test log");
    }

    #[tokio::test]
    async fn test_cloud_image_adapter_records_before_remote_create() {
        let temp = tempfile::tempdir().unwrap();
        let log_path =
            temp.path().join("test_cloud_image_adapter_records_before_remote_create.log");
        let store = Arc::new(SqliteCloudImageIntentStore::new().await.unwrap());
        let operations =
            Arc::new(MockCloudImageOperations::with_record_before_create_assertion(store.clone()));
        let adapter = CloudImageAdapter::new(store.clone(), operations.clone());

        let intent = adapter
            .create(request("sp-artifact-m63-records", "ah-m63-records"))
            .await
            .unwrap();
        write_log(
            &log_path,
            format!(
                "intent={}\nstatus={:?}\ncreate_calls={}\n",
                intent.logical_artifact_id,
                intent.status,
                operations.create_call_count()
            ),
        );

        assert_eq!(
            operations.create_call_count(),
            1,
            "mock cloud create must be called exactly once; log={}",
            log_path.display()
        );
        let persisted = store
            .get_intent("sp-artifact-m63-records")
            .await
            .unwrap()
            .expect("intent persisted");
        assert_eq!(persisted.status, CloudImageIntentStatus::Ready);
        assert_eq!(
            persisted.artifact.as_ref().unwrap().provider_native_ref.reference,
            "ami-m63-created"
        );
    }

    #[tokio::test]
    async fn test_cloud_image_adapter_reconciles_orphan_after_crash() {
        let temp = tempfile::tempdir().unwrap();
        let log_path =
            temp.path().join("test_cloud_image_adapter_reconciles_orphan_after_crash.log");
        let store = Arc::new(SqliteCloudImageIntentStore::new().await.unwrap());
        let operations = Arc::new(MockCloudImageOperations::default());
        let mut intent = pending_intent("sp-artifact-m63-orphan", "ah-m63-orphan");
        intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
        store.put_intent(intent).await.unwrap();
        operations.seed_image(
            "ah-m63-orphan",
            artifact(
                "aws-ec2",
                "ami-orphan-after-crash",
                "ah-m63-orphan",
                "us-east-1",
            ),
        );
        let adapter = CloudImageAdapter::new(store.clone(), operations.clone());

        let report = adapter.reconcile().await.unwrap();
        write_log(
            &log_path,
            format!(
                "adopted={:?}\ndeleted={:?}\npending={:?}\n",
                report.adopted, report.deleted, report.still_pending
            ),
        );

        assert_eq!(
            report.adopted,
            vec!["sp-artifact-m63-orphan".to_string()],
            "orphaned completed create should be adopted; log={}",
            log_path.display()
        );
        let persisted = store
            .get_intent("sp-artifact-m63-orphan")
            .await
            .unwrap()
            .expect("intent persisted");
        assert_eq!(persisted.status, CloudImageIntentStatus::Ready);
        assert_eq!(
            persisted.artifact.as_ref().unwrap().provider_native_ref.reference,
            "ami-orphan-after-crash"
        );
    }

    /// An orphan found under `CloudImageOrphanPolicy::Delete`, with an
    /// interrupted create intent persisted and its image already created.
    async fn orphan_under_delete_policy(
        logical_artifact_id: &str,
        image_id: &str,
    ) -> (
        Arc<SqliteCloudImageIntentStore>,
        Arc<MockCloudImageOperations>,
        CloudImageAdapter<Arc<SqliteCloudImageIntentStore>, Arc<MockCloudImageOperations>>,
    ) {
        let store = Arc::new(SqliteCloudImageIntentStore::new().await.unwrap());
        let operations = Arc::new(MockCloudImageOperations::default());
        let target_name = format!("ah-{logical_artifact_id}");
        let mut intent = pending_intent(logical_artifact_id, &target_name);
        intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
        store.put_intent(intent).await.unwrap();
        operations.seed_image(
            &target_name,
            artifact("aws-ec2", image_id, &target_name, "us-east-1"),
        );
        let adapter = CloudImageAdapter::new(store.clone(), operations.clone()).with_options(
            CloudImageAdapterOptions {
                orphan_policy: CloudImageOrphanPolicy::Delete,
                consistency: CloudImageConsistencyPolicy {
                    max_resolve_attempts: 1,
                    retry_delay: Duration::ZERO,
                },
            },
        );
        (store, operations, adapter)
    }

    /// A delete of an orphan that fails (a throttled provider call) leaves
    /// the orphan recorded, by its provider-native id, and the next
    /// reconcile retries it. Before, the failure marked the intent `Failed`
    /// (which no reconcile lists again) without recording the image, so the
    /// orphan stayed in the cloud for good.
    #[tokio::test]
    async fn test_cloud_image_adapter_retries_a_failed_orphan_delete() {
        let temp = tempfile::tempdir().unwrap();
        let log_path =
            temp.path().join("test_cloud_image_adapter_retries_a_failed_orphan_delete.log");
        let (store, operations, adapter) =
            orphan_under_delete_policy("sp-artifact-m63-retry", "ami-orphan-retry").await;
        operations.fail_next_deletes(1);

        let first = adapter.reconcile().await.unwrap();
        let after_first = store.get_intent("sp-artifact-m63-retry").await.unwrap().unwrap();
        let held_after_first = operations.holds_image("ami-orphan-retry");
        let second = adapter.reconcile().await.unwrap();
        let after_second = store.get_intent("sp-artifact-m63-retry").await.unwrap().unwrap();
        write_log(
            &log_path,
            format!(
                "first={first:?}\nafter_first={after_first:?}\nsecond={second:?}\n\
                 after_second={after_second:?}\ndelete_calls={:?}\n",
                operations.delete_calls()
            ),
        );

        assert_eq!(
            first.failed,
            vec!["sp-artifact-m63-retry".to_string()],
            "the failed delete is reported; log={}",
            log_path.display()
        );
        assert_eq!(
            after_first.status,
            CloudImageIntentStatus::Deleting,
            "a failed orphan delete stays unfinished, so it is retried; log={}",
            log_path.display()
        );
        assert_eq!(
            after_first.artifact.as_ref().map(|a| a.provider_native_ref.reference.as_str()),
            Some("ami-orphan-retry"),
            "the orphan is recorded by its provider-native id; log={}",
            log_path.display()
        );
        assert!(
            after_first.last_error.as_deref().is_some_and(|e| e.contains("throttled")),
            "the delete failure is recorded; log={}",
            log_path.display()
        );
        assert!(
            held_after_first,
            "the failed delete left the image; log={}",
            log_path.display()
        );
        assert_eq!(
            second.deleted,
            vec!["sp-artifact-m63-retry".to_string()],
            "the next reconcile retries the delete; log={}",
            log_path.display()
        );
        assert_eq!(after_second.status, CloudImageIntentStatus::Deleted);
        assert_eq!(after_second.last_error, None);
        assert!(
            !operations.holds_image("ami-orphan-retry"),
            "log={}",
            log_path.display()
        );
        assert_eq!(
            operations.delete_calls(),
            vec![
                "ami-orphan-retry".to_string(),
                "ami-orphan-retry".to_string()
            ]
        );
    }

    /// A delete the provider returns from without deleting the orphan (it
    /// still resolves) is not a deleted orphan: the intent stays
    /// unfinished and the next reconcile deletes it. Before, the intent was
    /// marked `Deleted` whatever the provider answered.
    #[tokio::test]
    async fn test_cloud_image_adapter_keeps_an_orphan_the_provider_did_not_delete() {
        let temp = tempfile::tempdir().unwrap();
        let log_path = temp
            .path()
            .join("test_cloud_image_adapter_keeps_an_orphan_the_provider_did_not_delete.log");
        let (store, operations, adapter) =
            orphan_under_delete_policy("sp-artifact-m63-declined", "ami-orphan-declined").await;
        operations.decline_next_deletes(1);

        let first = adapter.reconcile().await.unwrap();
        let after_first = store.get_intent("sp-artifact-m63-declined").await.unwrap().unwrap();
        let held_after_first = operations.holds_image("ami-orphan-declined");
        let second = adapter.reconcile().await.unwrap();
        let after_second = store.get_intent("sp-artifact-m63-declined").await.unwrap().unwrap();
        write_log(
            &log_path,
            format!(
                "first={first:?}\nafter_first={after_first:?}\nsecond={second:?}\n\
                 after_second={after_second:?}\ndelete_calls={:?}\n",
                operations.delete_calls()
            ),
        );

        assert_eq!(
            first.still_pending,
            vec!["sp-artifact-m63-declined".to_string()],
            "log={}",
            log_path.display()
        );
        assert_eq!(
            after_first.status,
            CloudImageIntentStatus::Deleting,
            "an orphan that still resolves is not recorded as deleted; log={}",
            log_path.display()
        );
        assert!(
            held_after_first,
            "the provider kept the image; log={}",
            log_path.display()
        );
        assert_eq!(
            second.deleted,
            vec!["sp-artifact-m63-declined".to_string()],
            "the next reconcile deletes it; log={}",
            log_path.display()
        );
        assert_eq!(after_second.status, CloudImageIntentStatus::Deleted);
        assert!(!operations.holds_image("ami-orphan-declined"));
    }

    /// An orphan recorded as `Deleting` whose image is gone by the next
    /// reconcile (an earlier delete completed after its call failed, or
    /// someone removed it) is finished, not left pending for ever.
    #[tokio::test]
    async fn test_cloud_image_adapter_finishes_an_orphan_that_is_already_gone() {
        let temp = tempfile::tempdir().unwrap();
        let log_path = temp
            .path()
            .join("test_cloud_image_adapter_finishes_an_orphan_that_is_already_gone.log");
        let store = Arc::new(SqliteCloudImageIntentStore::new().await.unwrap());
        let operations = Arc::new(MockCloudImageOperations::default());
        let mut intent = pending_intent("sp-artifact-m63-gone", "ah-m63-gone");
        intent.status = CloudImageIntentStatus::Deleting;
        intent.artifact = Some(artifact(
            "aws-ec2",
            "ami-orphan-gone",
            "ah-m63-gone",
            "us-east-1",
        ));
        store.put_intent(intent).await.unwrap();
        let adapter = CloudImageAdapter::new(store.clone(), operations.clone()).with_options(
            CloudImageAdapterOptions {
                orphan_policy: CloudImageOrphanPolicy::Delete,
                consistency: CloudImageConsistencyPolicy {
                    max_resolve_attempts: 1,
                    retry_delay: Duration::ZERO,
                },
            },
        );

        let report = adapter.reconcile().await.unwrap();
        let persisted = store.get_intent("sp-artifact-m63-gone").await.unwrap().unwrap();
        write_log(
            &log_path,
            format!(
                "report={report:?}\npersisted={persisted:?}\ndelete_calls={:?}\n",
                operations.delete_calls()
            ),
        );

        assert_eq!(
            report.deleted,
            vec!["sp-artifact-m63-gone".to_string()],
            "log={}",
            log_path.display()
        );
        assert_eq!(persisted.status, CloudImageIntentStatus::Deleted);
        assert!(
            adapter.reconcile().await.unwrap() == CloudImageReconcileReport::default(),
            "a finished orphan is not reconciled again; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    async fn test_cloud_image_adapter_launch_uses_resolved_image() {
        let temp = tempfile::tempdir().unwrap();
        let log_path = temp.path().join("test_cloud_image_adapter_launch_uses_resolved_image.log");
        let store = Arc::new(SqliteCloudImageIntentStore::new().await.unwrap());
        let operations = Arc::new(MockCloudImageOperations::default());
        let mut intent = pending_intent("sp-artifact-logical-only", "ah-m63-launch");
        intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
        store.put_intent(intent).await.unwrap();
        operations.seed_image(
            "ah-m63-launch",
            artifact(
                "aws-ec2",
                "ami-provider-native-launch",
                "ah-m63-launch",
                "us-east-1",
            ),
        );
        let adapter = CloudImageAdapter::new(store.clone(), operations.clone());

        let launch = adapter
            .build_launch_request(
                "sp-artifact-logical-only",
                "us-east-1",
                "c7g.large",
                BTreeMap::from([("ah-session".to_string(), "launch-test".to_string())]),
            )
            .await
            .unwrap();
        let resolve_calls = operations.resolve_calls();
        let persisted = store
            .get_intent("sp-artifact-logical-only")
            .await
            .unwrap()
            .expect("intent persisted");
        write_log(
            &log_path,
            format!(
                "logical=sp-artifact-logical-only\nresolved_target={}\nlaunch_image={}\n",
                resolve_calls
                    .first()
                    .map(|request| request.target_name.as_str())
                    .unwrap_or("<none>"),
                launch.image_ref.reference
            ),
        );

        assert_eq!(
            resolve_calls.len(),
            1,
            "launch construction must resolve the stored intent before using an image; log={}",
            log_path.display()
        );
        assert_eq!(resolve_calls[0].provider, "aws-ec2");
        assert_eq!(
            resolve_calls[0].target_name,
            "ah-m63-launch",
            "resolve must use the provider image target name, not the AH logical artifact id; log={}",
            log_path.display()
        );
        assert_ne!(
            resolve_calls[0].target_name,
            "sp-artifact-logical-only",
            "resolve target must not be the AH logical artifact id; log={}",
            log_path.display()
        );
        assert_eq!(launch.provider, "aws-ec2");
        assert_eq!(launch.image_ref.reference, "ami-provider-native-launch");
        assert_ne!(
            launch.image_ref.reference,
            "sp-artifact-logical-only",
            "launch must use provider-native image id, not AH logical artifact id; log={}",
            log_path.display()
        );
        assert_eq!(persisted.status, CloudImageIntentStatus::Ready);
        assert_eq!(
            persisted.artifact.as_ref().unwrap().provider_native_ref.reference,
            "ami-provider-native-launch",
            "resolved provider-native artifact should be persisted; log={}",
            log_path.display()
        );
    }
}
