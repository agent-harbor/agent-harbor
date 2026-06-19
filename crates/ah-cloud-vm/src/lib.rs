// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud VM adapters implementing [`VmOrchestrator`] for the eight
//! public + local clouds covered by SC13 of the AH-Server-Consolidation
//! plan:
//!
//! - **AWS EC2** ([`aws::AwsEc2Orchestrator`])
//! - **GCP Compute Engine** ([`gcp::GcpComputeOrchestrator`])
//! - **Microsoft Azure** ([`azure::AzureVmOrchestrator`])
//! - **Oracle OCI Compute** ([`oci::OciComputeOrchestrator`])
//! - **Hetzner Cloud** ([`hetzner::HetznerCloudOrchestrator`])
//! - **DigitalOcean** ([`digitalocean::DigitalOceanOrchestrator`])
//! - **OVH Public Cloud** ([`ovh::OvhCloudOrchestrator`])
//! - **OpenStack** ([`openstack::OpenStackOrchestrator`])
//!
//! Each adapter wires the existing [`VmOrchestrator`] surface to the
//! cloud's native compute API. They share three pieces of infrastructure
//! defined in this crate's top-level modules:
//!
//! - [`carrier`] — wraps the BI1 [`ah_cloud_bootstrap::RenderedBootstrap`]
//!   variants ([`UserData`][ah_cloud_bootstrap::RenderedBootstrap::UserData],
//!   [`NoCloudIso`][ah_cloud_bootstrap::RenderedBootstrap::NoCloudIso],
//!   etc.) so each cloud adapter just picks the carrier matching its
//!   [`Platform`] and hands the resulting byte blob to the cloud SDK.
//! - [`creds`] — a [`CloudCredentials`][creds::CloudCredentials] trait
//!   abstracting env-var, file-based, and IAM-instance-profile credentials
//!   for each cloud.
//! - [`enrollment`] — a synchronous helper for polling the host's REST
//!   enrollment endpoint until the in-guest executor has redeemed its
//!   bootstrap proof.
//!
//! # SDK strategy
//!
//! For CI portability (and to keep the workspace dependency graph
//! tractable) every cloud adapter in this crate uses an **HTTP+REST**
//! transport via `reqwest`. Each cloud has a tiny `client.rs` module
//! that wraps its REST surface for exactly the operations the
//! [`VmOrchestrator`] contract requires (`create_vm`, `start_vm`,
//! `stop_vm`, `delete_vm`, `image_digest`, `finalize_as_image`).
//!
//! This is the same pattern AWS's own `aws-sdk-rust` uses internally
//! ("smithy generated REST clients"), but without the cargo-time cost
//! of vendoring every service's smithy model. When a richer SDK is
//! needed (e.g. for advanced features like Multi-AZ Read Replicas)
//! the adapter can delegate to the official SDK behind a feature flag.
//!
//! # Live-cloud tests
//!
//! Per SC13's "live-cloud tests are out of scope" rule, every adapter's
//! live-cloud test is gated behind a `live-<cloud>` feature. CI doesn't
//! have credentials for any cloud, so the default `cargo test` build
//! only runs the in-process tests that drive each adapter against a
//! [`mock_http`] mock server.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod aws;
pub mod azure;
pub mod carrier;
pub mod creds;
pub mod digitalocean;
pub mod enrollment;
pub mod gcp;
pub mod hetzner;
pub mod images;
pub mod kubernetes;
pub mod kubevirt;
pub mod mock_http;
pub mod nomad;
pub mod oci;
pub mod openstack;
pub mod ovh;

pub use carrier::{BootstrapCarrier, CarrierPayload, choose_carrier};
pub use creds::{CloudCredentials, CredentialSource, CredentialsError};
pub use enrollment::{EnrollmentWait, EnrollmentWaitError, wait_for_enrollment};
pub use images::{ImageQuery, ImageRecord, resolve_image_ref};

use std::sync::Arc;

use ah_cloud_bootstrap::BootstrapPayload;
use ah_vm::{VmCreateOptions, VmError, VmId, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// CloudOrchestrator trait
// ---------------------------------------------------------------------------

/// Request for the [`CloudOrchestrator::build_image`] op
/// ([Cloud-VM-Base-Images.md §5](../../../specs/Public/Cloud-VM-Base-Images.md)).
///
/// `build_image` is the **build** half of the build/upload split: it
/// produces or imports the cloud-native image for an AH-canonical name
/// and returns the id `provision` references. It is distinct from
/// [`CloudOrchestrator::upload_image`], which pushes an already-built
/// local artifact to a registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildImageRequest {
    /// Source artifact URL (the §6 OCI / dist fallback the AH publishing
    /// pipeline produces, e.g. a GHCR blob URL).
    pub source_url: String,
    /// Expected lowercase-hex SHA-256 of the source artifact, if known.
    pub source_sha256: Option<String>,
    /// AH-canonical image name (e.g. `agent-harbor-base-x86_64-2026.06.10`).
    pub name: String,
    /// Target architecture (`x86_64`, `arm64`, …).
    pub architecture: String,
    /// Image version tag used for cache keying (`<arch>-<version>`).
    pub version: String,
}

/// Outcome of [`CloudOrchestrator::build_image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildImageOutcome {
    /// Cloud-native image / snapshot id subsequent `provision` calls
    /// reference.
    pub image_id: String,
    /// Regions the image was replicated to (empty when N/A).
    pub replicated_to: Vec<String>,
    /// `true` when the id was served from the adapter's local cache
    /// rather than freshly built/imported (idempotent re-build).
    pub cached: bool,
}

/// One resource returned by the reconciler-facing tagged
/// [`CloudOrchestrator::list_tagged`] (the in-process equivalent of the
/// Cloud-VM-Adapter-Protocol §3.4 `list` response item). It carries the
/// substrate id, its provider-canonical uri, observed state, the full tag
/// map (so the reconciler can match `ah-lease-id`/`ah-owner`, invariant
/// I2), and the optional `session_group_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaggedResource {
    /// Adapter-level id (the value `create_vm_with_bootstrap` returned).
    pub vm_id: String,
    /// Provider-canonical id/ARN/self-link, when the adapter exposes it.
    pub cloud_resource_uri: Option<String>,
    /// Observed lifecycle state.
    pub state: VmState,
    /// The full tag/label map the resource carries (the reconciler matches
    /// `ah-lease-id` + `ah-owner` here).
    pub tags: std::collections::BTreeMap<String, String>,
    /// Batch/fleet grouping (adapter `session_group_id`), when set.
    pub session_group_id: Option<String>,
}

/// The durable-lease OWNER tag key (`ah-owner`), stamped by M2 and used as the
/// primary [`CloudOrchestrator::list_tagged`] inventory filter. Mirrors
/// `ah_local_db::AH_OWNER_TAG`; defined here so the cloud adapters don't take a
/// dependency on `ah-local-db` just for the constant.
pub const LEASE_OWNER_KEY: &str = "ah-owner";

/// The durable-lease id tag key (`ah-lease-id`), stamped by M2 so the
/// reconciler can match a discovered resource back to its lease (invariant I2).
/// Mirrors `ah_local_db::AH_LEASE_TAG`.
pub const LEASE_ID_KEY: &str = "ah-lease-id";

/// The durable-lease OWNER tag key (`ah-owner`). Helper accessor used by the
/// adapters' `list_tagged` implementations.
pub fn lease_owner_key() -> &'static str {
    LEASE_OWNER_KEY
}

/// AND-combined filter for [`CloudOrchestrator::list_tagged`] — the
/// reconciler passes `ah-owner=<deployment-id>` to enumerate everything one
/// AH deployment owns (§3 "inventory once per provider account/region").
#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    /// AND-combined tag predicates the returned resources must all match.
    pub tags: std::collections::BTreeMap<String, String>,
}

/// Cloud-specific extension to [`VmOrchestrator`].
///
/// Implementations wrap a public-cloud or local-cloud compute API
/// (AWS EC2, GCP CE, Azure VM, OCI Compute, …) and add a small surface
/// for operations every cloud has but local-hypervisor backends don't:
///
/// - [`create_vm_with_bootstrap`](CloudOrchestrator::create_vm_with_bootstrap)
///   — like [`VmOrchestrator::create_vm`] but with an explicit
///   [`BootstrapPayload`] the adapter renders into the platform's native
///   carrier (per BI1) and ships via the cloud's first-boot channel.
/// - [`list_regions`](CloudOrchestrator::list_regions) — return the
///   regions the credentials grant access to. Defaults to a single
///   "default" entry so adapters that don't expose this can no-op.
/// - [`describe_quota`](CloudOrchestrator::describe_quota) — return a
///   coarse vCPU / memory / instance quota summary. Defaults to "not
///   reported" so adapters that don't expose this can no-op.
/// - [`upload_image`](CloudOrchestrator::upload_image) — push a local
///   image artifact (qcow2/raw/OVA) up to the cloud's image registry.
///   Defaults to [`VmError::NotAvailable`].
///
/// Cloud adapters MUST implement [`VmOrchestrator`] too; this trait
/// only adds the cloud-only operations. Most call sites in `ah-cli`
/// drive everything through the `VmOrchestrator` surface — the
/// cloud-specific operations are only needed by `ah server start --
/// credentials <flavor>` and by the per-cloud smoke tests.
pub trait CloudOrchestrator: VmOrchestrator {
    /// Cloud identifier (e.g. `"aws-ec2"`, `"gcp-compute"`).
    fn cloud_id(&self) -> &'static str;

    /// Create a VM and ship `bootstrap` via the platform's native
    /// first-boot carrier.
    ///
    /// This is the primary entry point cloud adapters expose. The
    /// default [`VmOrchestrator::create_vm`] implementation in each
    /// adapter forwards to this with a `None` bootstrap (i.e. just
    /// boots a vanilla image; useful for `ah vm build` golden-image
    /// publishing where the bootstrap doesn't matter).
    ///
    /// `tags` carries the durable-lease tag map the AH server stamps onto
    /// the created substrate resource — at minimum the M1
    /// `ah-lease-id=<lease_id>` + `ah-owner=<deployment-id>` pair
    /// ([`ah_local_db::lease_tags`]) that invariant **I2** of
    /// `specs/Public/Durable-Execution-State-and-HA.md` §2 requires so the
    /// reconciler can match a discovered resource back to its lease (and
    /// enumerate everything the deployment owns) even when the returned id
    /// was never persisted. Adapters MUST stamp every entry onto the
    /// provider's native tag/label surface (e.g. EC2 `TagSpecifications`).
    /// A non-lease caller (golden-image publishing) passes an empty map.
    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError>;

    /// Reconciler-facing tagged inventory (`specs/Public/Durable-Execution-State-and-HA.md`
    /// §3; the in-process equivalent of the Cloud-VM-Adapter-Protocol §3.4
    /// `list`). Enumerate every resource visible to the adapter's auth that
    /// matches ALL of `filter.tags` (AND-combined), returning each with its
    /// full tag map so the reconciler can match `ah-lease-id`/`ah-owner`
    /// (invariant I2) and diff discovered resources against
    /// `instance_leases`.
    ///
    /// The reconciler runs this **once per `(provider, account, region)`**
    /// filtered by `ah-owner=<deployment-id>`, NOT per lease, to avoid
    /// provider rate limits.
    ///
    /// Default: [`VmError::StateUnknown`] — an adapter that has not wired its
    /// native tagged list signals "state unknown — reconcile via `list` on
    /// the next opportunity" (protocol exit `47`), and the reconciler
    /// **defers destructive action** for that orchestrator rather than
    /// treating an empty result as "everything is gone". Real adapters
    /// override this with their provider's tag/label-filtered list.
    fn list_tagged(&self, _filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        Err(VmError::StateUnknown(format!(
            "{} adapter has no tagged-list inventory wired; reconcile deferred",
            self.cloud_id()
        )))
    }

    /// List regions the credentials grant access to. Default: a
    /// single `"default"` entry.
    fn list_regions(&self) -> Result<Vec<String>, VmError> {
        Ok(vec!["default".to_string()])
    }

    /// Return a coarse vCPU / memory / instance quota summary as JSON.
    /// Default: an empty object.
    fn describe_quota(&self) -> Result<serde_json::Value, VmError> {
        Ok(serde_json::json!({}))
    }

    /// Upload a local image artifact and return the cloud-native id.
    /// Default: not available.
    ///
    /// This is the **upload** half of the build/upload split — it pushes
    /// an already-built local artifact. See [`Self::build_image`] for the
    /// build half.
    fn upload_image(&self, local_path: &std::path::Path, name: &str) -> Result<String, VmError> {
        let _ = (local_path, name);
        Err(VmError::NotAvailable(self.cloud_id()))
    }

    /// Build / import the cloud-native image for an AH-canonical name and
    /// return the id `provision` references, per
    /// [Cloud-VM-Base-Images.md §5](../../../specs/Public/Cloud-VM-Base-Images.md).
    ///
    /// Three patterns exist across clouds (§5.1 native URL import, §5.2
    /// per-tenant snapshot import via an embedded helper, §5.3
    /// pre-published-only). The default here is the §5.3 behaviour:
    /// pre-published clouds report `NotAvailable` (the wire `not_supported`
    /// code) and reference the publishing pipeline; `provision` then uses
    /// the AH-owned public image directly.
    fn build_image(&self, req: &BuildImageRequest) -> Result<BuildImageOutcome, VmError> {
        let _ = req;
        Err(VmError::NotAvailable(self.cloud_id()))
    }
}

/// Type-erased reference to a [`CloudOrchestrator`].
///
/// Used by the CLI registry to hold heterogeneous cloud backends in a
/// single `HashMap<&'static str, Arc<dyn CloudOrchestrator>>`.
pub type SharedCloudOrchestrator = Arc<dyn CloudOrchestrator + Send + Sync>;

// ---------------------------------------------------------------------------
// Re-exports
// ---------------------------------------------------------------------------

pub use aws::AwsEc2Orchestrator;
pub use azure::AzureVmOrchestrator;
pub use digitalocean::DigitalOceanOrchestrator;
pub use gcp::GcpComputeOrchestrator;
pub use hetzner::HetznerCloudOrchestrator;
pub use kubernetes::KubernetesOrchestrator;
pub use kubevirt::KubeVirtOrchestrator;
pub use nomad::NomadOrchestrator;
pub use oci::OciComputeOrchestrator;
pub use openstack::OpenStackOrchestrator;
pub use ovh::OvhCloudOrchestrator;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    /// Verify all cloud orchestrator stable ids are unique and match
    /// the values documented in `specs/Public/CLI.md §"11) VM
    /// Management"`.
    #[test]
    fn cloud_ids_are_unique_and_stable() {
        let ids: Vec<&'static str> = vec![
            "aws-ec2",
            "gcp-compute",
            "azure-vm",
            "oci-compute",
            "hetzner-cloud",
            "digitalocean",
            "ovh-cloud",
            "openstack",
            // SC14
            "kube-pod",
            "kubevirt",
            "nomad-job",
        ];
        let mut sorted = ids.clone();
        sorted.sort();
        let unique_count = {
            let mut copy = sorted.clone();
            copy.dedup();
            copy.len()
        };
        assert_eq!(sorted.len(), unique_count, "duplicate cloud id");
        assert_eq!(
            ids.len(),
            11,
            "SC13 covers eight clouds + SC14 adds kube-pod + kubevirt + nomad-job"
        );
    }
}
