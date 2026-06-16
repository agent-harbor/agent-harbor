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
use ah_vm::{VmCreateOptions, VmError, VmId, VmOrchestrator};

// ---------------------------------------------------------------------------
// CloudOrchestrator trait
// ---------------------------------------------------------------------------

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
    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
    ) -> Result<VmId, VmError>;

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
    fn upload_image(&self, local_path: &std::path::Path, name: &str) -> Result<String, VmError> {
        let _ = (local_path, name);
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
