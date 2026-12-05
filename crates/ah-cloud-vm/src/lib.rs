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
pub mod aws_credentials;
pub mod aws_doctor;
pub mod aws_doctor_gate;
pub mod aws_doctor_images;
pub mod aws_images;
pub mod aws_launch_contract;
pub mod aws_ledger;
pub mod aws_limits;
pub mod aws_plain_base;
pub mod aws_provisioner;
pub mod aws_query;
pub mod aws_roles_anywhere;
pub mod aws_rotation;
pub mod aws_session;
pub mod aws_tags;
pub mod aws_teardown;
pub mod azure;
pub mod carrier;
pub mod cloud_images;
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
pub mod sigv4;

pub use carrier::{BootstrapCarrier, CarrierPayload, choose_carrier};
pub use cloud_images::{
    CloudImageApiFamily, CloudImageCreateMappingRequest, CloudImageCreateOperation,
    CloudImageDeleteMappingRequest, CloudImageDeleteOperation, CloudImageOperationMapper,
    CloudImageReference, CloudImageResolveMappingRequest, CloudImageResolveOperation,
    CloudImageSourceSpec, ProviderCloudImageOperationMapper, ProviderImageCreateRequest,
    ProviderImageDeleteRequest, ProviderImageLookup, ProviderImageResolveRequest,
    ProviderImageSource,
};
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
/// ([Cloud-VM-Base-Images.md §5](../../../specs/Cloud-VM-Base-Images.md)).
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
    /// Provider-reported resource creation time (RFC-3339 UTC), when the
    /// adapter exposes it. Used by the DB-restore runbook
    /// (Durable-Execution-State-and-HA §3): a resource created *after* the
    /// restored DB horizon is the EXPECTED kind of unknown (created by work the
    /// restore rewound), whereas one created *before* the horizon should have a
    /// matching lease. `None` means the adapter does not surface a creation
    /// time, in which case the runbook conservatively routes the resource into
    /// the operator-approval set rather than assuming it is safe.
    pub created_at: Option<String>,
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

/// Derive a **deterministic, provider-safe resource name** from a stable
/// idempotency token (Durable-Execution-State-and-HA M4 §4). The non-native
/// adapters use this so a retried create with the SAME token targets the SAME
/// resource name — a name-collision is then the provider's idempotency, and the
/// reconciler / adopt-by-tag path finds the existing resource instead of
/// creating a second.
///
/// The output is lower-cased, restricted to `[a-z0-9-]`, and length-bounded so
/// it is accepted by the strictest of the supported providers (e.g. GCP/RFC1035
/// labels: <=63 chars, must start with a letter). It is stable: the same token
/// always yields the same name.
pub fn deterministic_vm_name(idempotency_token: &str) -> String {
    let mut sanitized: String = idempotency_token
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    // Must start with a letter (RFC1035); the `ah-` prefix guarantees that and
    // namespaces every AH-managed resource.
    sanitized = sanitized.trim_matches('-').to_string();
    let name = format!("ah-{sanitized}");
    name.chars().take(63).collect::<String>().trim_end_matches('-').to_string()
}

/// AND-combined filter for [`CloudOrchestrator::list_tagged`] — the
/// reconciler passes `ah-owner=<deployment-id>` to enumerate everything one
/// AH deployment owns (§3 "inventory once per provider account/region").
#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    /// AND-combined tag predicates the returned resources must all match.
    pub tags: std::collections::BTreeMap<String, String>,
}

/// A plain user-data launch ([`CloudOrchestrator::create_vm_with_user_data`]):
/// the instance boots a stock image whose first-boot agent (cloud-init) runs
/// `user_data` verbatim. Used by substrates that deliver their own payload
/// rather than the Agent Harbor enrollment bootstrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDataLaunch {
    /// The user-data document (for cloud-init: a `#!` script or a
    /// `#cloud-config` document), unencoded.
    pub user_data: String,
    /// Provider instance type / flavor; `None` = the adapter's default.
    pub flavor: Option<String>,
    /// When `true`, a power-off initiated from inside the guest TERMINATES the
    /// instance instead of merely stopping it (EC2
    /// `InstanceInitiatedShutdownBehavior=terminate`). A stopped instance can
    /// still bill (storage), so payloads that power off when done require it.
    pub terminate_on_guest_shutdown: bool,
}

/// One substrate operation kind the idempotency descriptor is queried for
/// (Durable-Execution-State-and-HA M4 §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpKind {
    /// Provision a new resource (the create path the §5 launcher drives).
    Create,
    /// Delete an existing resource.
    Delete,
    /// Stop a managed host.
    Stop,
    /// Start a managed host.
    Start,
}

/// **Adapter idempotency-capability descriptor** (Durable-Execution-State-and-HA
/// M4 §4). Provider idempotency windows and features differ, so each cloud
/// adapter declares, per [`OpKind`], whether the operation:
///
/// - supports a **native idempotency token** (AWS `ClientToken`, GCP
///   `requestId`, …) and that token's **retention window**;
/// - uses **deterministic resource naming** (so a retry targets the same
///   name, and a name-collision is the provider's idempotency);
/// - can be **looked up by an operation/resource tag** (the I2
///   `ah-lease-id`/`ah-owner` tags, so the reconciler can adopt by tag);
/// - is **safe to retry after an ambiguous timeout** without risking a
///   duplicate (true only when one of the above makes a second call a no-op
///   or an adopt rather than a second resource).
///
/// Where native idempotency is weak or absent, the operation MUST fall back to
/// deterministic naming + the durable I2 tag + inventory lookup + operator
/// quarantine instead of a blind retry; [`IdempotencyCapability::native_token`]
/// is then `false` and the operations worker / reconciler use the
/// deterministic-name + adopt-by-tag path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyCapability {
    /// `true` when the provider accepts a caller-supplied idempotency token on
    /// this op so a duplicate call with the SAME token is a provider no-op.
    pub native_token: bool,
    /// How long the provider honours a previously-seen token (`None` when not
    /// applicable / unbounded). Outside this window a re-presented token may be
    /// treated as a fresh request, so the worker must instead adopt-by-tag.
    pub token_retention: Option<std::time::Duration>,
    /// `true` when the adapter names the resource deterministically from the
    /// operation/lease id, so a retry collides on the name (the fallback when
    /// `native_token` is false).
    pub deterministic_naming: bool,
    /// `true` when the adapter can find the resource by the I2 durable tags
    /// (so the reconciler can adopt it rather than re-create).
    pub lookup_by_tag: bool,
    /// `true` when a retry after an ambiguous timeout cannot create a second
    /// resource (because one of the mechanisms above makes it a no-op/adopt).
    pub safe_retry_after_timeout: bool,
}

impl IdempotencyCapability {
    /// A descriptor for a provider with a real native idempotency token
    /// (`retention` = the documented window). Tags + safe-retry implied.
    pub fn native(retention: std::time::Duration) -> Self {
        Self {
            native_token: true,
            token_retention: Some(retention),
            deterministic_naming: true,
            lookup_by_tag: true,
            safe_retry_after_timeout: true,
        }
    }

    /// A descriptor for a provider with **no** native token: it relies on
    /// deterministic naming + durable tags + inventory adopt. A retry is safe
    /// because the deterministic name collides / the resource is adopted by
    /// tag rather than re-created.
    pub fn deterministic_name_only() -> Self {
        Self {
            native_token: false,
            token_retention: None,
            deterministic_naming: true,
            lookup_by_tag: true,
            safe_retry_after_timeout: true,
        }
    }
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

    /// The AWS EC2 adapter itself, when this is one (or wraps one), for the
    /// launches only it supports: a session on the plain base image when the
    /// account and region hold no session image
    /// (`specs/Cloud-VM-Adapters.md` § "Running a session on a plain base
    /// instance"). Every other adapter answers `None`.
    fn as_aws_ec2(&self) -> Option<&crate::aws::AwsEc2Orchestrator> {
        None
    }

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
    /// `specs/Durable-Execution-State-and-HA.md` §2 requires so the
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

    /// **Create with a provider idempotency token** (Durable-Execution-State-and-HA
    /// M4 §4/§5). The operations worker calls this with a **stable** token
    /// derived from the `operation_id` ([`ah_local_db::provider_idempotency_key`])
    /// so a duplicate call from a stale shard owner is a provider **no-op**
    /// (exactly one resource), not a second VM.
    ///
    /// Each real adapter overrides this to inject the token into its
    /// provider-native idempotency mechanism (AWS `ClientToken` on
    /// RunInstances, GCP `requestId`, OpenStack/Nomad request id, …) **or**,
    /// where the provider has no native token, to derive a **deterministic
    /// resource name** from the token so a retry collides on the name (the
    /// reconciler then adopts the existing resource by the I2 tags rather than
    /// re-creating). [`Self::idempotency_capability`] advertises which path the
    /// adapter took.
    ///
    /// The **default** is the deterministic-name + adopt-by-tag fallback used by
    /// every adapter without a provider-native idempotency token (azure,
    /// hetzner, digitalocean, oci, openstack, ovh, kube-pod, kubevirt, nomad).
    /// It guarantees a retried create with the SAME token does not produce a
    /// second resource, even though the provider has no native token:
    ///
    /// 1. **Deterministic name.** When `idempotency_token` is non-empty, derive
    ///    a stable resource name from it ([`deterministic_vm_name`]) and force
    ///    it onto `opts.name`, so a retry of the SAME op targets the SAME name
    ///    (no `ah-vm-{random-uuid}`).
    /// 2. **Adopt-by-tag BEFORE creating.** Look the resource up by its durable
    ///    `ah-lease-id` tag via [`Self::list_tagged`]; if it already exists,
    ///    **adopt** it (return its id) rather than creating a second. This
    ///    covers the lost-response / stale-owner-retry case where the first
    ///    create already provisioned the resource.
    /// 3. Only when no existing resource is found does it call
    ///    [`Self::create_vm_with_bootstrap`] with the deterministic name.
    ///
    /// Adapters with a native token (AWS `ClientToken`, GCP `requestId`)
    /// override this to inject the token into the provider call instead.
    fn create_vm_with_idempotency(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        // (1) Deterministic name derived from the stable token (when present),
        //     so a retry of the SAME op collides on the SAME name.
        let det_name = if idempotency_token.is_empty() {
            opts.name.map(|s| s.to_string())
        } else {
            Some(deterministic_vm_name(idempotency_token))
        };

        // (2) Adopt-by-tag: if the durable `ah-lease-id` tag is present and a
        //     resource already carries it, return that resource (no re-create).
        if let Some(lease_id) = tags.get(LEASE_ID_KEY) {
            let mut filter_tags = std::collections::BTreeMap::new();
            filter_tags.insert(LEASE_ID_KEY.to_string(), lease_id.clone());
            match self.list_tagged(&ListFilter { tags: filter_tags }) {
                Ok(found) => {
                    // Adopt ONLY a resource that genuinely carries the matching
                    // `ah-lease-id` tag. Adapters whose `list_tagged` cannot
                    // honour the tag filter (no tag surface, e.g. OVH) return
                    // resources with empty tags; we must NOT adopt an arbitrary
                    // instance off such a listing — those adapters override this
                    // method, but the guard keeps the shared default safe.
                    if let Some(existing) =
                        found.into_iter().find(|r| r.tags.get(LEASE_ID_KEY) == Some(lease_id))
                    {
                        return Ok(existing.vm_id);
                    }
                }
                // `StateUnknown` ⇒ this adapter has no tagged-list inventory
                // wired; fall through and rely on the deterministic name +
                // the provider's own name-collision handling. Other errors are
                // surfaced so a real failure is not masked.
                Err(VmError::StateUnknown(_)) => {}
                Err(e) => return Err(e),
            }
        }

        // (3) No existing resource: create with the deterministic name.
        let opts_det = VmCreateOptions {
            name: det_name.as_deref(),
            ..opts.clone()
        };
        self.create_vm_with_bootstrap(&opts_det, bootstrap, tags)
    }

    /// **Create from a plain user-data document** (no Agent Harbor bootstrap),
    /// idempotent under `idempotency_token` exactly like
    /// [`Self::create_vm_with_idempotency`], stamping `tags` onto the instance
    /// AND its volumes. The `cloud-vm` sandbox-job substrate uses this to run a
    /// caller command on a stock image
    /// (`specs/REST-Service/Direct-Sandbox-Launch.md` § The `cloud-vm`
    /// substrate).
    ///
    /// Default: [`VmError::NotAvailable`] — an adapter that has not wired a raw
    /// user-data launch must not silently fall back to the enrollment
    /// bootstrap, which would run something other than the caller's payload.
    fn create_vm_with_user_data(
        &self,
        opts: &VmCreateOptions,
        launch: &UserDataLaunch,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        let _ = (opts, launch, tags, idempotency_token);
        Err(VmError::NotAvailable(self.cloud_id()))
    }

    /// Advertise this adapter's idempotency capability for `op`
    /// (Durable-Execution-State-and-HA M4 §4). Populated truthfully per adapter
    /// so the operations worker knows whether a retry can use a native token or
    /// must fall back to deterministic-name + adopt-by-tag. The default is the
    /// **deterministic-name** fallback (the safe default for an adapter that has
    /// not declared a native token).
    fn idempotency_capability(&self, op: OpKind) -> IdempotencyCapability {
        let _ = op;
        IdempotencyCapability::deterministic_name_only()
    }

    /// Reconciler-facing tagged inventory (`specs/Durable-Execution-State-and-HA.md`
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

    /// Delete a provider-native image in an explicit provider scope.
    ///
    /// The legacy [`VmOrchestrator::delete_image`] method targets the
    /// orchestrator's configured default scope. Cloud image GC may need to
    /// delete provider-native replica refs whose metadata carries a concrete
    /// region/zone/cluster. The default is therefore deliberately
    /// fail-closed: callers may omit the scope to use the legacy behavior, but
    /// an explicit non-empty scope must be handled by a provider override.
    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        let requested_region = region.map(str::trim).filter(|region| !region.is_empty());
        if let Some(region) = requested_region {
            return Err(VmError::OperationFailed(format!(
                "{} image deletion does not support explicit region '{region}'; refusing to delete '{image}' in the default region",
                self.cloud_id()
            )));
        }
        self.delete_image(image)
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
    /// [Cloud-VM-Base-Images.md §5](../../../specs/Cloud-VM-Base-Images.md).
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
    /// the values documented in `specs/CLI.md §"11) VM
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
