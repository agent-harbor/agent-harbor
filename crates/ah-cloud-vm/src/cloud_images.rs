// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-native cloud image operation mapping.
//!
//! The VM adapters currently expose compute lifecycle calls and a small
//! `build_image` helper, but they do not yet share a live network client for
//! starting-point image capture. This module defines the explicit boundary
//! between higher-level starting-point intent handling and provider-specific
//! image APIs: callers hand in a provider-neutral create/resolve/delete
//! request, and the mapper returns the cloud-native request shape that a live
//! adapter must execute.

use std::collections::BTreeMap;

use ah_vm::VmError;

/// Provider-neutral source for a reusable cloud image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudImageSourceSpec {
    /// Capture an image from an existing VM or instance.
    Vm {
        /// Provider-native VM or instance id.
        vm_id: String,
    },
    /// Import an image from an object-store or HTTPS URL.
    Url {
        /// Source URL accepted by the provider import API.
        url: String,
        /// Optional expected lowercase-hex SHA-256 digest.
        sha256: Option<String>,
    },
    /// Promote an existing volume snapshot to an image.
    VolumeSnapshot {
        /// Provider-native volume snapshot id.
        snapshot_id: String,
    },
    /// Register a container disk or scheduler image reference.
    ContainerDisk {
        /// Pull spec or scheduler image reference.
        pull_spec: String,
    },
    /// Resolve or register an already existing provider-native reference.
    ExistingReference {
        /// Provider-native reference to reuse.
        reference: CloudImageReference,
    },
}

impl CloudImageSourceSpec {
    fn source_kind(&self) -> &'static str {
        match self {
            Self::Vm { .. } => "vm",
            Self::Url { .. } => "url",
            Self::VolumeSnapshot { .. } => "volume-snapshot",
            Self::ContainerDisk { .. } => "container-disk",
            Self::ExistingReference { .. } => "existing-reference",
        }
    }
}

/// Provider-native image reference used for launch, resolve, and delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudImageReference {
    /// Cloud adapter id, such as `aws-ec2`, `gcp-compute`, or `openstack`.
    pub provider_id: String,
    /// Native image id, self-link, pull spec, or scheduler reference.
    pub native_id: String,
    /// Region, cluster, or scheduler scope where the reference is valid.
    pub scope: Option<String>,
    /// Immutable selector metadata, such as image family or gallery name.
    pub metadata: BTreeMap<String, String>,
}

/// Provider-neutral image create request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudImageCreateMappingRequest {
    /// Cloud adapter id.
    pub provider_id: String,
    /// Image source to capture, import, promote, or register.
    pub source: CloudImageSourceSpec,
    /// Provider-visible image name.
    pub name: String,
    /// Primary region, cluster, or scheduler scope.
    pub region: String,
    /// Optional replica regions.
    pub replica_regions: Vec<String>,
    /// Target architecture.
    pub architecture: String,
    /// Stable token used by idempotent provider APIs.
    pub idempotency_token: String,
    /// Provider tags or labels to attach to created images.
    pub tags: BTreeMap<String, String>,
}

/// Provider-neutral image resolve request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudImageResolveMappingRequest {
    /// Cloud adapter id.
    pub provider_id: String,
    /// Provider-visible image name.
    pub name: String,
    /// Primary region, cluster, or scheduler scope.
    pub region: String,
    /// Optional native reference to resolve directly.
    pub reference: Option<CloudImageReference>,
}

/// Provider-neutral image delete request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudImageDeleteMappingRequest {
    /// Native reference to delete.
    pub reference: CloudImageReference,
}

/// Concrete provider API family selected by the mapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudImageApiFamily {
    /// AWS EC2 AMI APIs.
    AwsEc2Ami,
    /// Google Compute Engine image APIs.
    GcpComputeImage,
    /// Azure Compute Gallery image version APIs.
    AzureComputeGallery,
    /// Azure managed image APIs.
    AzureManagedImage,
    /// Oracle Cloud Infrastructure custom image APIs.
    OciCustomImage,
    /// Hetzner snapshot APIs.
    HetznerSnapshot,
    /// DigitalOcean custom image APIs.
    DigitalOceanCustomImage,
    /// OVH Public Cloud image APIs backed by OpenStack Glance.
    OvhOpenStackImage,
    /// OpenStack Glance image APIs.
    OpenStackGlanceImage,
    /// KubeVirt container disk references.
    KubeVirtContainerDisk,
    /// Nomad task image references.
    NomadImageReference,
}

/// Provider-native source selector after mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderImageSource {
    /// Native VM or instance id.
    VmId(String),
    /// Import URL and optional digest.
    Url {
        /// Provider-readable source URL.
        url: String,
        /// Optional expected lowercase-hex SHA-256 digest.
        sha256: Option<String>,
    },
    /// Native volume snapshot id.
    VolumeSnapshotId(String),
    /// Container disk pull spec.
    ContainerDiskPullSpec(String),
    /// Already registered native image id or reference.
    NativeReference(String),
}

/// Provider-native create/import/register request selected by the mapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderImageCreateRequest {
    /// Provider API family that must execute the request.
    pub api_family: CloudImageApiFamily,
    /// Provider operation name, such as `CreateImage` or `images.insert`.
    pub operation: &'static str,
    /// Provider-visible image name.
    pub image_name: String,
    /// Primary region, cluster, or scheduler scope.
    pub region: String,
    /// Source selector in provider-native terms.
    pub source: ProviderImageSource,
    /// Optional replica regions.
    pub replica_regions: Vec<String>,
    /// Target architecture.
    pub architecture: String,
    /// Stable idempotency token or deterministic request key.
    pub idempotency_token: String,
    /// Provider tags or labels.
    pub tags: BTreeMap<String, String>,
}

/// Provider-native lookup selector after mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderImageLookup {
    /// Resolve by provider-visible name.
    ByName(String),
    /// Resolve by native id, self-link, or pull spec.
    ByNativeId(String),
    /// Resolve a GCP image family.
    ByFamily(String),
}

/// Provider-native resolve request selected by the mapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderImageResolveRequest {
    /// Provider API family that must execute the request.
    pub api_family: CloudImageApiFamily,
    /// Provider operation name, such as `DescribeImages` or `images.get`.
    pub operation: &'static str,
    /// Primary region, cluster, or scheduler scope.
    pub region: String,
    /// Lookup selector in provider-native terms.
    pub lookup: ProviderImageLookup,
}

/// Provider-native delete request selected by the mapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderImageDeleteRequest {
    /// Provider API family that must execute the request.
    pub api_family: CloudImageApiFamily,
    /// Provider operation name, such as `DeregisterImage` or `images.delete`.
    pub operation: &'static str,
    /// Primary region, cluster, or scheduler scope.
    pub region: Option<String>,
    /// Native image id, self-link, pull spec, or scheduler reference.
    pub native_id: String,
}

/// Provider-specific create operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudImageCreateOperation {
    /// AWS AMI create/import request.
    Aws(ProviderImageCreateRequest),
    /// GCP custom image create/import request.
    Gcp(ProviderImageCreateRequest),
    /// Azure image create/import request.
    Azure(ProviderImageCreateRequest),
    /// OCI custom image create/import request.
    Oci(ProviderImageCreateRequest),
    /// Hetzner snapshot request.
    Hetzner(ProviderImageCreateRequest),
    /// DigitalOcean custom image import request.
    DigitalOcean(ProviderImageCreateRequest),
    /// OVH Glance image import/promote request.
    Ovh(ProviderImageCreateRequest),
    /// OpenStack Glance image import/promote request.
    OpenStack(ProviderImageCreateRequest),
    /// KubeVirt container disk registration request.
    KubeVirt(ProviderImageCreateRequest),
    /// Nomad image reference registration request.
    Nomad(ProviderImageCreateRequest),
}

impl CloudImageCreateOperation {
    /// Return the shared provider request payload.
    pub fn request(&self) -> &ProviderImageCreateRequest {
        match self {
            Self::Aws(request)
            | Self::Gcp(request)
            | Self::Azure(request)
            | Self::Oci(request)
            | Self::Hetzner(request)
            | Self::DigitalOcean(request)
            | Self::Ovh(request)
            | Self::OpenStack(request)
            | Self::KubeVirt(request)
            | Self::Nomad(request) => request,
        }
    }
}

/// Provider-specific resolve operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudImageResolveOperation {
    /// AWS AMI lookup request.
    Aws(ProviderImageResolveRequest),
    /// GCP image lookup request.
    Gcp(ProviderImageResolveRequest),
    /// Azure image lookup request.
    Azure(ProviderImageResolveRequest),
    /// OCI custom image lookup request.
    Oci(ProviderImageResolveRequest),
    /// Hetzner snapshot lookup request.
    Hetzner(ProviderImageResolveRequest),
    /// DigitalOcean custom image lookup request.
    DigitalOcean(ProviderImageResolveRequest),
    /// OVH image lookup request.
    Ovh(ProviderImageResolveRequest),
    /// OpenStack Glance image lookup request.
    OpenStack(ProviderImageResolveRequest),
    /// KubeVirt container disk lookup request.
    KubeVirt(ProviderImageResolveRequest),
    /// Nomad image reference lookup request.
    Nomad(ProviderImageResolveRequest),
}

impl CloudImageResolveOperation {
    /// Return the shared provider request payload.
    pub fn request(&self) -> &ProviderImageResolveRequest {
        match self {
            Self::Aws(request)
            | Self::Gcp(request)
            | Self::Azure(request)
            | Self::Oci(request)
            | Self::Hetzner(request)
            | Self::DigitalOcean(request)
            | Self::Ovh(request)
            | Self::OpenStack(request)
            | Self::KubeVirt(request)
            | Self::Nomad(request) => request,
        }
    }
}

/// Provider-specific delete operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudImageDeleteOperation {
    /// AWS AMI delete request.
    Aws(ProviderImageDeleteRequest),
    /// GCP image delete request.
    Gcp(ProviderImageDeleteRequest),
    /// Azure image delete request.
    Azure(ProviderImageDeleteRequest),
    /// OCI custom image delete request.
    Oci(ProviderImageDeleteRequest),
    /// Hetzner snapshot delete request.
    Hetzner(ProviderImageDeleteRequest),
    /// DigitalOcean custom image delete request.
    DigitalOcean(ProviderImageDeleteRequest),
    /// OVH image delete request.
    Ovh(ProviderImageDeleteRequest),
    /// OpenStack Glance image delete request.
    OpenStack(ProviderImageDeleteRequest),
    /// KubeVirt reference delete request.
    KubeVirt(ProviderImageDeleteRequest),
    /// Nomad reference delete request.
    Nomad(ProviderImageDeleteRequest),
}

impl CloudImageDeleteOperation {
    /// Return the shared provider request payload.
    pub fn request(&self) -> &ProviderImageDeleteRequest {
        match self {
            Self::Aws(request)
            | Self::Gcp(request)
            | Self::Azure(request)
            | Self::Oci(request)
            | Self::Hetzner(request)
            | Self::DigitalOcean(request)
            | Self::Ovh(request)
            | Self::OpenStack(request)
            | Self::KubeVirt(request)
            | Self::Nomad(request) => request,
        }
    }
}

/// Boundary for mapping starting-point image intent to provider operations.
pub trait CloudImageOperationMapper {
    /// Map a provider-neutral create request to a provider-native request.
    fn map_create_image(
        &self,
        request: &CloudImageCreateMappingRequest,
    ) -> Result<CloudImageCreateOperation, VmError>;

    /// Map a provider-neutral resolve request to a provider-native request.
    fn map_resolve_image(
        &self,
        request: &CloudImageResolveMappingRequest,
    ) -> Result<CloudImageResolveOperation, VmError>;

    /// Map a provider-neutral delete request to a provider-native request.
    fn map_delete_image(
        &self,
        request: &CloudImageDeleteMappingRequest,
    ) -> Result<CloudImageDeleteOperation, VmError>;
}

/// Default provider-specific cloud image operation mapper.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProviderCloudImageOperationMapper;

impl CloudImageOperationMapper for ProviderCloudImageOperationMapper {
    fn map_create_image(
        &self,
        request: &CloudImageCreateMappingRequest,
    ) -> Result<CloudImageCreateOperation, VmError> {
        map_create_image(request)
    }

    fn map_resolve_image(
        &self,
        request: &CloudImageResolveMappingRequest,
    ) -> Result<CloudImageResolveOperation, VmError> {
        map_resolve_image(request)
    }

    fn map_delete_image(
        &self,
        request: &CloudImageDeleteMappingRequest,
    ) -> Result<CloudImageDeleteOperation, VmError> {
        map_delete_image(request)
    }
}

fn map_create_image(
    request: &CloudImageCreateMappingRequest,
) -> Result<CloudImageCreateOperation, VmError> {
    let provider = normalize_provider_id(&request.provider_id);
    let source = map_source(provider, &request.source)?;
    let base = |api_family, operation| ProviderImageCreateRequest {
        api_family,
        operation,
        image_name: request.name.clone(),
        region: request.region.clone(),
        source,
        replica_regions: request.replica_regions.clone(),
        architecture: request.architecture.clone(),
        idempotency_token: request.idempotency_token.clone(),
        tags: request.tags.clone(),
    };

    match provider {
        "aws-ec2" => Ok(CloudImageCreateOperation::Aws(base(
            CloudImageApiFamily::AwsEc2Ami,
            match request.source {
                CloudImageSourceSpec::Vm { .. } => "CreateImage",
                CloudImageSourceSpec::Url { .. } => "ImportImage",
                _ => unreachable!("source validated by map_source"),
            },
        ))),
        "gcp-compute" => Ok(CloudImageCreateOperation::Gcp(base(
            CloudImageApiFamily::GcpComputeImage,
            "images.insert",
        ))),
        "azure-vm" | "azure-managed-image" => Ok(CloudImageCreateOperation::Azure(base(
            CloudImageApiFamily::AzureManagedImage,
            "Images_CreateOrUpdate",
        ))),
        "azure-compute-gallery" => Ok(CloudImageCreateOperation::Azure(base(
            CloudImageApiFamily::AzureComputeGallery,
            "GalleryImageVersions_CreateOrUpdate",
        ))),
        "oci-compute" => Ok(CloudImageCreateOperation::Oci(base(
            CloudImageApiFamily::OciCustomImage,
            "CreateImage",
        ))),
        "hetzner-cloud" => Ok(CloudImageCreateOperation::Hetzner(base(
            CloudImageApiFamily::HetznerSnapshot,
            "create_image",
        ))),
        "digitalocean" => Ok(CloudImageCreateOperation::DigitalOcean(base(
            CloudImageApiFamily::DigitalOceanCustomImage,
            "custom_images.create",
        ))),
        "ovh-cloud" | "ovh-openstack" => Ok(CloudImageCreateOperation::Ovh(base(
            CloudImageApiFamily::OvhOpenStackImage,
            "glance.images.create",
        ))),
        "openstack" => Ok(CloudImageCreateOperation::OpenStack(base(
            CloudImageApiFamily::OpenStackGlanceImage,
            "glance.images.create",
        ))),
        "kubevirt" => Ok(CloudImageCreateOperation::KubeVirt(base(
            CloudImageApiFamily::KubeVirtContainerDisk,
            "VirtualMachineInstance.containerDisk",
        ))),
        "nomad-job" | "nomad" => Ok(CloudImageCreateOperation::Nomad(base(
            CloudImageApiFamily::NomadImageReference,
            "jobspec.task.image",
        ))),
        _ => Err(unsupported_provider(&request.provider_id)),
    }
}

fn map_resolve_image(
    request: &CloudImageResolveMappingRequest,
) -> Result<CloudImageResolveOperation, VmError> {
    let provider = normalize_provider_id(&request.provider_id);
    let lookup = resolve_lookup(request);
    let base = |api_family, operation| ProviderImageResolveRequest {
        api_family,
        operation,
        region: request.region.clone(),
        lookup: lookup.clone(),
    };

    match provider {
        "aws-ec2" => Ok(CloudImageResolveOperation::Aws(base(
            CloudImageApiFamily::AwsEc2Ami,
            "DescribeImages",
        ))),
        "gcp-compute" | "gcp-compute-family" => Ok(CloudImageResolveOperation::Gcp(base(
            CloudImageApiFamily::GcpComputeImage,
            if provider == "gcp-compute-family" {
                "images.getFromFamily"
            } else {
                "images.get"
            },
        ))),
        "azure-vm" | "azure-managed-image" => Ok(CloudImageResolveOperation::Azure(base(
            CloudImageApiFamily::AzureManagedImage,
            "Images_Get",
        ))),
        "azure-compute-gallery" => Ok(CloudImageResolveOperation::Azure(base(
            CloudImageApiFamily::AzureComputeGallery,
            "GalleryImageVersions_Get",
        ))),
        "oci-compute" => Ok(CloudImageResolveOperation::Oci(base(
            CloudImageApiFamily::OciCustomImage,
            "GetImage",
        ))),
        "hetzner-cloud" => Ok(CloudImageResolveOperation::Hetzner(base(
            CloudImageApiFamily::HetznerSnapshot,
            "images.get_by_name_or_id",
        ))),
        "digitalocean" => Ok(CloudImageResolveOperation::DigitalOcean(base(
            CloudImageApiFamily::DigitalOceanCustomImage,
            "custom_images.get",
        ))),
        "ovh-cloud" | "ovh-openstack" => Ok(CloudImageResolveOperation::Ovh(base(
            CloudImageApiFamily::OvhOpenStackImage,
            "glance.images.get",
        ))),
        "openstack" => Ok(CloudImageResolveOperation::OpenStack(base(
            CloudImageApiFamily::OpenStackGlanceImage,
            "glance.images.get",
        ))),
        "kubevirt" => Ok(CloudImageResolveOperation::KubeVirt(base(
            CloudImageApiFamily::KubeVirtContainerDisk,
            "resolve.containerDisk",
        ))),
        "nomad-job" | "nomad" => Ok(CloudImageResolveOperation::Nomad(base(
            CloudImageApiFamily::NomadImageReference,
            "resolve.jobspec.image",
        ))),
        _ => Err(unsupported_provider(&request.provider_id)),
    }
}

fn map_delete_image(
    request: &CloudImageDeleteMappingRequest,
) -> Result<CloudImageDeleteOperation, VmError> {
    let provider = normalize_provider_id(&request.reference.provider_id);
    let base = |api_family, operation| ProviderImageDeleteRequest {
        api_family,
        operation,
        region: request.reference.scope.clone(),
        native_id: request.reference.native_id.clone(),
    };

    match provider {
        "aws-ec2" => Ok(CloudImageDeleteOperation::Aws(base(
            CloudImageApiFamily::AwsEc2Ami,
            "DeregisterImage",
        ))),
        "gcp-compute" | "gcp-compute-family" => Ok(CloudImageDeleteOperation::Gcp(base(
            CloudImageApiFamily::GcpComputeImage,
            "images.delete",
        ))),
        "azure-vm" | "azure-managed-image" => Ok(CloudImageDeleteOperation::Azure(base(
            CloudImageApiFamily::AzureManagedImage,
            "Images_Delete",
        ))),
        "azure-compute-gallery" => Ok(CloudImageDeleteOperation::Azure(base(
            CloudImageApiFamily::AzureComputeGallery,
            "GalleryImageVersions_Delete",
        ))),
        "oci-compute" => Ok(CloudImageDeleteOperation::Oci(base(
            CloudImageApiFamily::OciCustomImage,
            "DeleteImage",
        ))),
        "hetzner-cloud" => Ok(CloudImageDeleteOperation::Hetzner(base(
            CloudImageApiFamily::HetznerSnapshot,
            "images.delete",
        ))),
        "digitalocean" => Ok(CloudImageDeleteOperation::DigitalOcean(base(
            CloudImageApiFamily::DigitalOceanCustomImage,
            "custom_images.delete",
        ))),
        "ovh-cloud" | "ovh-openstack" => Ok(CloudImageDeleteOperation::Ovh(base(
            CloudImageApiFamily::OvhOpenStackImage,
            "glance.images.delete",
        ))),
        "openstack" => Ok(CloudImageDeleteOperation::OpenStack(base(
            CloudImageApiFamily::OpenStackGlanceImage,
            "glance.images.delete",
        ))),
        "kubevirt" => Ok(CloudImageDeleteOperation::KubeVirt(base(
            CloudImageApiFamily::KubeVirtContainerDisk,
            "delete.containerDisk.reference",
        ))),
        "nomad-job" | "nomad" => Ok(CloudImageDeleteOperation::Nomad(base(
            CloudImageApiFamily::NomadImageReference,
            "delete.jobspec.image.reference",
        ))),
        _ => Err(unsupported_provider(&request.reference.provider_id)),
    }
}

fn map_source(
    provider: &str,
    source: &CloudImageSourceSpec,
) -> Result<ProviderImageSource, VmError> {
    match (provider, source) {
        (_, CloudImageSourceSpec::Vm { vm_id })
            if matches!(
                provider,
                "aws-ec2"
                    | "gcp-compute"
                    | "azure-vm"
                    | "azure-managed-image"
                    | "azure-compute-gallery"
                    | "oci-compute"
                    | "hetzner-cloud"
            ) =>
        {
            Ok(ProviderImageSource::VmId(vm_id.clone()))
        }
        (_, CloudImageSourceSpec::Url { url, sha256 })
            if matches!(
                provider,
                "aws-ec2"
                    | "gcp-compute"
                    | "azure-vm"
                    | "azure-compute-gallery"
                    | "oci-compute"
                    | "digitalocean"
                    | "ovh-cloud"
                    | "ovh-openstack"
                    | "openstack"
            ) =>
        {
            Ok(ProviderImageSource::Url {
                url: url.clone(),
                sha256: sha256.clone(),
            })
        }
        (_, CloudImageSourceSpec::VolumeSnapshot { snapshot_id })
            if matches!(provider, "ovh-cloud" | "ovh-openstack" | "openstack") =>
        {
            Ok(ProviderImageSource::VolumeSnapshotId(snapshot_id.clone()))
        }
        ("kubevirt", CloudImageSourceSpec::ContainerDisk { pull_spec }) => Ok(
            ProviderImageSource::ContainerDiskPullSpec(pull_spec.clone()),
        ),
        ("nomad-job" | "nomad", CloudImageSourceSpec::ContainerDisk { pull_spec }) => {
            Ok(ProviderImageSource::NativeReference(pull_spec.clone()))
        }
        (_, CloudImageSourceSpec::ExistingReference { reference }) => Ok(
            ProviderImageSource::NativeReference(reference.native_id.clone()),
        ),
        _ => Err(VmError::OperationFailed(format!(
            "provider {provider} does not support cloud image source {}",
            source.source_kind()
        ))),
    }
}

fn resolve_lookup(request: &CloudImageResolveMappingRequest) -> ProviderImageLookup {
    if let Some(reference) = &request.reference {
        if let Some(family) = reference.metadata.get("family") {
            return ProviderImageLookup::ByFamily(family.clone());
        }
        return ProviderImageLookup::ByNativeId(reference.native_id.clone());
    }
    ProviderImageLookup::ByName(request.name.clone())
}

fn normalize_provider_id(provider_id: &str) -> &str {
    match provider_id {
        "ovh-openstack" => "ovh-cloud",
        "nomad" => "nomad-job",
        other => other,
    }
}

fn unsupported_provider(provider_id: &str) -> VmError {
    VmError::NotAvailable(match provider_id {
        "aws-ec2" => "aws-ec2",
        "gcp-compute" => "gcp-compute",
        "gcp-compute-family" => "gcp-compute-family",
        "azure-vm" => "azure-vm",
        "azure-managed-image" => "azure-managed-image",
        "azure-compute-gallery" => "azure-compute-gallery",
        "oci-compute" => "oci-compute",
        "hetzner-cloud" => "hetzner-cloud",
        "digitalocean" => "digitalocean",
        "ovh-cloud" => "ovh-cloud",
        "ovh-openstack" => "ovh-openstack",
        "openstack" => "openstack",
        "kubevirt" => "kubevirt",
        "nomad-job" => "nomad-job",
        "nomad" => "nomad",
        _ => "cloud-image-provider",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_request(
        provider_id: &str,
        source: CloudImageSourceSpec,
    ) -> CloudImageCreateMappingRequest {
        CloudImageCreateMappingRequest {
            provider_id: provider_id.to_string(),
            source,
            name: format!("ah-m63-{provider_id}").replace('_', "-"),
            region: "region-a".to_string(),
            replica_regions: vec!["region-b".to_string()],
            architecture: "x86_64".to_string(),
            idempotency_token: format!("idem-{provider_id}"),
            tags: BTreeMap::from([("ah-owner".to_string(), "m63".to_string())]),
        }
    }

    fn reference(provider_id: &str, native_id: &str) -> CloudImageReference {
        CloudImageReference {
            provider_id: provider_id.to_string(),
            native_id: native_id.to_string(),
            scope: Some("region-a".to_string()),
            metadata: BTreeMap::new(),
        }
    }

    fn assert_mapping(
        provider_id: &str,
        source: CloudImageSourceSpec,
        api_family: CloudImageApiFamily,
        create_operation: &'static str,
        resolve_operation: &'static str,
        delete_operation: &'static str,
    ) {
        let mapper = ProviderCloudImageOperationMapper;
        let create = mapper.map_create_image(&create_request(provider_id, source)).unwrap();
        assert_eq!(create.request().api_family, api_family);
        assert_eq!(create.request().operation, create_operation);
        assert_eq!(
            create.request().idempotency_token,
            format!("idem-{provider_id}")
        );

        let resolve = mapper
            .map_resolve_image(&CloudImageResolveMappingRequest {
                provider_id: provider_id.to_string(),
                name: format!("ah-m63-{provider_id}"),
                region: "region-a".to_string(),
                reference: Some(reference(provider_id, &format!("native-{provider_id}"))),
            })
            .unwrap();
        assert_eq!(resolve.request().api_family, api_family);
        assert_eq!(resolve.request().operation, resolve_operation);
        assert_eq!(
            resolve.request().lookup,
            ProviderImageLookup::ByNativeId(format!("native-{provider_id}"))
        );

        let delete = mapper
            .map_delete_image(&CloudImageDeleteMappingRequest {
                reference: reference(provider_id, &format!("native-{provider_id}")),
            })
            .unwrap();
        assert_eq!(delete.request().api_family, api_family);
        assert_eq!(delete.request().operation, delete_operation);
        assert_eq!(delete.request().native_id, format!("native-{provider_id}"));
    }

    #[test]
    fn maps_provider_specific_cloud_image_operations_without_network() {
        assert_mapping(
            "aws-ec2",
            CloudImageSourceSpec::Vm {
                vm_id: "i-123".to_string(),
            },
            CloudImageApiFamily::AwsEc2Ami,
            "CreateImage",
            "DescribeImages",
            "DeregisterImage",
        );
        assert_mapping(
            "gcp-compute",
            CloudImageSourceSpec::Url {
                url: "gs://bucket/image.tar.gz".to_string(),
                sha256: Some("abc123".to_string()),
            },
            CloudImageApiFamily::GcpComputeImage,
            "images.insert",
            "images.get",
            "images.delete",
        );
        assert_mapping(
            "azure-vm",
            CloudImageSourceSpec::Vm {
                vm_id: "/subscriptions/s/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/vm".to_string(),
            },
            CloudImageApiFamily::AzureManagedImage,
            "Images_CreateOrUpdate",
            "Images_Get",
            "Images_Delete",
        );
        assert_mapping(
            "oci-compute",
            CloudImageSourceSpec::Vm {
                vm_id: "ocid1.instance.oc1..vm".to_string(),
            },
            CloudImageApiFamily::OciCustomImage,
            "CreateImage",
            "GetImage",
            "DeleteImage",
        );
        assert_mapping(
            "hetzner-cloud",
            CloudImageSourceSpec::Vm {
                vm_id: "server-123".to_string(),
            },
            CloudImageApiFamily::HetznerSnapshot,
            "create_image",
            "images.get_by_name_or_id",
            "images.delete",
        );
        assert_mapping(
            "digitalocean",
            CloudImageSourceSpec::Url {
                url: "https://example.invalid/do.raw.gz".to_string(),
                sha256: None,
            },
            CloudImageApiFamily::DigitalOceanCustomImage,
            "custom_images.create",
            "custom_images.get",
            "custom_images.delete",
        );
        assert_mapping(
            "ovh-cloud",
            CloudImageSourceSpec::VolumeSnapshot {
                snapshot_id: "snap-ovh".to_string(),
            },
            CloudImageApiFamily::OvhOpenStackImage,
            "glance.images.create",
            "glance.images.get",
            "glance.images.delete",
        );
        assert_mapping(
            "openstack",
            CloudImageSourceSpec::VolumeSnapshot {
                snapshot_id: "snap-os".to_string(),
            },
            CloudImageApiFamily::OpenStackGlanceImage,
            "glance.images.create",
            "glance.images.get",
            "glance.images.delete",
        );
        assert_mapping(
            "kubevirt",
            CloudImageSourceSpec::ContainerDisk {
                pull_spec: "registry.example.invalid/ah/disk:latest".to_string(),
            },
            CloudImageApiFamily::KubeVirtContainerDisk,
            "VirtualMachineInstance.containerDisk",
            "resolve.containerDisk",
            "delete.containerDisk.reference",
        );
        assert_mapping(
            "nomad-job",
            CloudImageSourceSpec::ContainerDisk {
                pull_spec: "ghcr.io/agent-harbor/vm:latest".to_string(),
            },
            CloudImageApiFamily::NomadImageReference,
            "jobspec.task.image",
            "resolve.jobspec.image",
            "delete.jobspec.image.reference",
        );
    }

    #[test]
    fn maps_gcp_family_resolution_to_family_lookup() {
        let mapper = ProviderCloudImageOperationMapper;
        let mut metadata = BTreeMap::new();
        metadata.insert("family".to_string(), "agent-harbor-base-x86-64".to_string());
        let resolve = mapper
            .map_resolve_image(&CloudImageResolveMappingRequest {
                provider_id: "gcp-compute-family".to_string(),
                name: "ignored-name".to_string(),
                region: "global".to_string(),
                reference: Some(CloudImageReference {
                    provider_id: "gcp-compute-family".to_string(),
                    native_id: "ignored-native-id".to_string(),
                    scope: Some("global".to_string()),
                    metadata,
                }),
            })
            .unwrap();
        assert_eq!(resolve.request().operation, "images.getFromFamily");
        assert_eq!(
            resolve.request().lookup,
            ProviderImageLookup::ByFamily("agent-harbor-base-x86-64".to_string())
        );
    }
}
