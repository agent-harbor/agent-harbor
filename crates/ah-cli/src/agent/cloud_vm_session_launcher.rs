// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M2: the cloud VM session launcher.
//!
//! [`CloudVmSessionLauncher`] is the **first writer of the lease layer**
//! (`specs/Public/Durable-Execution-State-and-HA.md` §5). It is the
//! server-side sibling of
//! [`crate::agent::vm_session_launcher::TartVmSessionLauncher`] for the
//! cloud orchestrators (AWS EC2, GCP CE, Azure, OCI, Hetzner,
//! DigitalOcean, OVH, OpenStack, kube-pod, KubeVirt, Nomad). It closes
//! the gap where, on Linux, a non-container VM request fell through to
//! `UnconfiguredVmSessionLauncher`.
//!
//! # Write-through sequence (§5)
//!
//! Every step records intent in the durable [`LeaseStore`] *before* the
//! substrate is touched, so a crash always leaves a trace the
//! reconciler can resolve by tag:
//!
//! 1. **I1 — intend.** [`LeaseStore::intend`] commits a
//!    `creating, desired=running` row *before* the substrate create.
//! 2. **create.** [`CloudOrchestrator::create_vm_with_bootstrap`] is
//!    called with the BI1 payload **and** the `ah-lease-id` + `ah-owner`
//!    tags from the M1 [`lease_tags`] helper (**I2**); the returned
//!    `vm_id` is persisted via [`LeaseStore::record_substrate_id`].
//! 3. **wait_for_enrollment.** Once the in-guest executor enrolls, the
//!    lease advances to `running` via [`LeaseStore::mark_running`],
//!    linking the `executor_id`.
//! 4. **run agent.** The caller runs the agent over the enrolled
//!    channel; on completion the lease's goal is flipped with
//!    [`LeaseStore::mark_desired_terminated`].
//! 5. **delete + confirm + terminal.** [`VmOrchestrator::delete_vm`] is
//!    issued and a follow-up `list_vms` must confirm the resource is
//!    gone before [`LeaseStore::mark_terminated`] moves `state` terminal
//!    (**I3**).
//!
//! M2 implements the lease **write-through only**. The `operations`
//! outbox + provider idempotency tokens + shard epochs referenced by §5
//! are a LATER milestone (M4); this launcher uses the M1 [`LeaseStore`]
//! directly.
//!
//! # Relationship to the `VmSessionLauncher` trait
//!
//! The pluggable
//! [`ah_rest_server::vm_session_launcher::VmSessionLauncher`] hook has a
//! single `launch()` method whose contract is "stage + boot, then
//! return — the handler polls the presence registry for enrollment".
//! Accordingly `launch()` here performs the *boot* half of the §5 flow
//! (steps 1–2: intend → create-with-tags → record `vm_id`). The
//! enrollment-driven `running` transition (step 3) and the teardown
//! tail (steps 4–5) are exposed as the [`CloudVmSessionLauncher::mark_enrolled`]
//! and [`CloudVmSessionLauncher::teardown`] methods the session driver
//! calls once the handler observes enrollment and once the agent run
//! completes. Splitting it this way keeps the boot path compatible with
//! the existing handler-driven enrollment-await while still threading
//! every lease transition through the durable store.

use std::sync::Arc;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::CloudOrchestrator;
use ah_local_db::{AnyPool, IntendParams, LeaseKind, LeaseStore, lease_tags};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use ah_vm::VmCreateOptions;
use async_trait::async_trait;
use tracing::{debug, info};

/// The set of cloud orchestrator ids this launcher serves. These are the
/// substrates with a tagged `list` + remote `delete` lifecycle, i.e.
/// everything that is NOT a local hypervisor (`tart`/`lima`/`qemu`) and
/// NOT a container (`devcontainer`/`docker`/`podman`).
pub const CLOUD_ORCHESTRATOR_IDS: &[&str] = &[
    "aws-ec2",
    "gcp-compute",
    "azure-vm",
    "oci-compute",
    "hetzner-cloud",
    "digitalocean",
    "ovh-cloud",
    "openstack",
    "kube-pod",
    "kubevirt",
    "nomad-job",
];

/// Returns `true` when `orchestrator` is one of the cloud orchestrator
/// ids routed to the [`CloudVmSessionLauncher`].
pub fn is_cloud_orchestrator(orchestrator: &str) -> bool {
    CLOUD_ORCHESTRATOR_IDS.contains(&orchestrator)
}

/// Identity + scoping fields the launcher stamps onto every lease it
/// intends (§2 of the design). These are deployment-wide, so the daemon
/// builds one [`CloudVmSessionLauncher`] per cloud orchestrator and
/// reuses it across launches.
#[derive(Debug, Clone)]
pub struct LeaseIdentity {
    /// `ah-owner` tag value (**I2**): the AH deployment id every created
    /// resource is stamped with, so the reconciler can enumerate
    /// everything this deployment owns.
    pub deployment_id: String,
    /// Tenant the session belongs to.
    pub tenant_id: String,
    /// Team / org id (the `team_id` lease column).
    pub team_id: String,
    /// Region hint persisted on the lease, when known.
    pub region: Option<String>,
}

/// Errors surfaced by the cloud launcher's write-through steps.
#[derive(Debug, thiserror::Error)]
pub enum CloudLaunchError {
    /// A lease-store invariant operation failed.
    #[error("lease store: {0}")]
    Lease(#[from] ah_local_db::LeaseError),
    /// The substrate (cloud orchestrator) rejected an operation.
    #[error("substrate: {0}")]
    Substrate(#[from] ah_vm::VmError),
    /// The post-delete inventory still showed the resource, so the lease
    /// must NOT be marked terminal (I3). The reconciler retries later.
    #[error("resource {vm_id:?} still present after delete; refusing to mark lease terminal (I3)")]
    StillPresent {
        /// The vm id that was expected to be gone.
        vm_id: String,
    },
}

/// Durable cloud VM session launcher (M2). Holds the cloud orchestrator
/// it drives, the connection pool it writes leases through, and the
/// deployment-wide [`LeaseIdentity`].
pub struct CloudVmSessionLauncher {
    /// The cloud substrate adapter (AWS/GCP/… or a mock in tests).
    orchestrator: Arc<dyn CloudOrchestrator>,
    /// Pool the [`LeaseStore`] writes through. Shared (SQLite locally,
    /// PostgreSQL in HA) so the same code path runs in both.
    pool: AnyPool,
    /// Deployment-wide lease identity / tag values.
    identity: LeaseIdentity,
}

impl CloudVmSessionLauncher {
    /// Construct a launcher around a cloud orchestrator, a connection
    /// pool, and the deployment-wide lease identity.
    pub fn new(
        orchestrator: Arc<dyn CloudOrchestrator>,
        pool: AnyPool,
        identity: LeaseIdentity,
    ) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            pool,
            identity,
        })
    }

    /// The cloud id of the wrapped orchestrator (e.g. `"aws-ec2"`).
    pub fn cloud_id(&self) -> &'static str {
        self.orchestrator.cloud_id()
    }

    /// Build the `lease_id` for a session. The bootstrap JTI is a stable,
    /// per-launch identifier the handler already minted, so we derive the
    /// lease id (and thus the `ah-lease-id` tag) from it.
    fn lease_id_for(spec: &VmLaunchSpec) -> String {
        format!("lease-{}", spec.bootstrap_jti)
    }

    /// Build the BI1 [`BootstrapPayload`] from the launch spec — the same
    /// shape the Tart / devcontainer launchers build.
    fn build_bootstrap_payload(spec: &VmLaunchSpec) -> BootstrapPayload {
        let creator = CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "M2 cloud VM session launcher".to_string(),
        };
        let enrollment = EnrollmentDetails {
            server_url: spec.server_url.clone(),
            fleet_url: spec.fleet_url.clone(),
            server_spiffe_id: format!("spiffe://ah.local/ah/serve/{}", spec.vm_name),
            server_tls_pin_sha256: spec.server_ca_pin_sha256.clone(),
            method: EnrollmentMethod::JwtToken,
            token: Some(spec.bootstrap_jwt.clone()),
            token_jti: Some(spec.bootstrap_jti.clone()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        };
        let project_id = spec.project_id.clone().unwrap_or_else(|| "ah-local-default".to_string());
        BootstrapPayload::new(
            &spec.vm_name,
            &spec.tenant_id,
            &project_id,
            creator,
            enrollment,
        )
    }

    /// §5 steps 1–2 (the boot half of the flow):
    ///
    /// 1. **I1** — [`LeaseStore::intend`] commits a `creating` lease
    ///    BEFORE the substrate create call.
    /// 2. **create** — [`CloudOrchestrator::create_vm_with_bootstrap`]
    ///    with the `ah-lease-id` + `ah-owner` tags (**I2**); persist the
    ///    returned `vm_id` via [`LeaseStore::record_substrate_id`].
    ///
    /// Returns the `lease_id` and the substrate `vm_id` so the caller can
    /// thread them through the enrollment-await + teardown tail.
    pub async fn intend_and_create(
        &self,
        spec: &VmLaunchSpec,
    ) -> Result<CloudLaunchHandle, CloudLaunchError> {
        let lease_id = Self::lease_id_for(spec);

        // ---- (1) I1: intent before action. Commit the `creating` row
        //          BEFORE any substrate call so a crash leaves a trace. ----
        let store = LeaseStore::new(&self.pool);
        store
            .intend(&IntendParams {
                lease_id: lease_id.clone(),
                tenant_id: self.identity.tenant_id.clone(),
                team_id: self.identity.team_id.clone(),
                orchestrator: self.cloud_id().to_string(),
                lease_kind: LeaseKind::SessionInstance,
                session_id: Some(spec.vm_name.clone()),
                session_group_id: None,
                shard_id: None,
                region: self.identity.region.clone(),
                attributes: None,
            })
            .await?;
        info!(
            lease_id = %lease_id,
            orchestrator = %self.cloud_id(),
            "M2: committed `creating` lease before substrate create (I1)"
        );

        // ---- (2) I2: stamp the lease + owner tags into the create
        //          request, then create. The substrate create runs
        //          STRICTLY AFTER intend() returned above. ----
        let payload = Self::build_bootstrap_payload(spec);
        // I2: the M1 helper builds the `ah-lease-id=<lease>` +
        // `ah-owner=<deployment>` tag map; it is threaded into
        // `create_vm_with_bootstrap` so the adapter stamps it onto the
        // created substrate resource (AWS RunInstances TagSpecifications,
        // DigitalOcean droplet tags, …). The reconciler then matches a
        // discovered resource back to its lease by tag even if the
        // returned id is never persisted.
        let tags = lease_tags(&self.identity.deployment_id, &lease_id, []);
        //
        // The cloud adapters' `create_vm_with_bootstrap` is a synchronous
        // blocking HTTP call, so it runs on a blocking thread (the same
        // `spawn_blocking` discipline `agent::start` uses for the create
        // path) to avoid stalling the async runtime.
        let orchestrator = self.orchestrator.clone();
        let vm_name = spec.vm_name.clone();
        let vm_id = tokio::task::spawn_blocking(move || {
            let opts = VmCreateOptions {
                name: Some(vm_name.as_str()),
                image: vm_name.as_str(),
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                cloud_init: None,
            };
            orchestrator.create_vm_with_bootstrap(&opts, &payload, &tags)
        })
        .await
        .map_err(|e| CloudLaunchError::Substrate(ah_vm::VmError::Other(format!("join: {e}"))))?
        .map_err(CloudLaunchError::Substrate)?;
        debug!(
            lease_id = %lease_id,
            vm_id = %vm_id,
            "M2: substrate create returned; recording vm_id on the lease"
        );

        store.record_substrate_id(&lease_id, Some(&vm_id), None).await?;

        Ok(CloudLaunchHandle { lease_id, vm_id })
    }

    /// §5 step 3: enrollment observed — advance the lease to `running`
    /// and link the enrolled `executor_id`.
    pub async fn mark_enrolled(
        &self,
        handle: &CloudLaunchHandle,
        executor_id: Option<&str>,
    ) -> Result<(), CloudLaunchError> {
        let store = LeaseStore::new(&self.pool);
        store.mark_running(&handle.lease_id, executor_id).await?;
        info!(
            lease_id = %handle.lease_id,
            "M2: lease advanced to `running` after enrollment (step 3)"
        );
        Ok(())
    }

    /// Reconstruct the [`CloudLaunchHandle`] for a spec from the durable
    /// store. The `lease_id` is deterministic from the bootstrap JTI, and
    /// the `vm_id` was persisted by [`Self::intend_and_create`]
    /// (`record_substrate_id`). This lets the handler-driven trait hooks
    /// ([`VmSessionLauncher::on_enrolled`] / [`VmSessionLauncher::teardown`])
    /// drive the lease lifecycle without threading an in-memory handle
    /// across requests — the durable store IS the state.
    ///
    /// Returns `Ok(None)` when no lease row exists (e.g. the launch never
    /// reached `intend()`), so the hooks can no-op safely.
    pub async fn handle_for_spec(
        &self,
        spec: &VmLaunchSpec,
    ) -> Result<Option<CloudLaunchHandle>, CloudLaunchError> {
        let lease_id = Self::lease_id_for(spec);
        let store = LeaseStore::new(&self.pool);
        let Some(lease) = store.get(&lease_id).await? else {
            return Ok(None);
        };
        Ok(Some(CloudLaunchHandle {
            lease_id,
            vm_id: lease.vm_id.unwrap_or_default(),
        }))
    }

    /// §5 steps 4–5: the teardown tail.
    ///
    /// 4. [`LeaseStore::mark_desired_terminated`] flips the goal.
    /// 5. [`VmOrchestrator::delete_vm`] is issued; a follow-up
    ///    `list_vms` must confirm the resource is gone before
    ///    [`LeaseStore::mark_terminated`] moves `state` terminal
    ///    (**I3**). If the resource is still listed, the lease is left
    ///    untouched and [`CloudLaunchError::StillPresent`] is returned so
    ///    the reconciler retries.
    pub async fn teardown(&self, handle: &CloudLaunchHandle) -> Result<(), CloudLaunchError> {
        let store = LeaseStore::new(&self.pool);

        // ---- (4) flip the goal to terminated. ----
        store.mark_desired_terminated(&handle.lease_id).await?;

        // ---- (5) issue the delete, then CONFIRM gone via inventory. ----
        // `force=true`: the session VM may still be running when the
        // agent run completes. The blocking substrate calls run on a
        // blocking thread, matching the create path above.
        let orchestrator = self.orchestrator.clone();
        let vm_id = handle.vm_id.clone();
        let confirmed_gone =
            tokio::task::spawn_blocking(move || -> Result<bool, ah_vm::VmError> {
                orchestrator.delete_vm(&vm_id, true)?;
                // I3: only a fresh inventory that no longer shows the resource
                // is proof it is gone. We never optimistically trust delete's
                // return value.
                let listed = orchestrator.list_vms()?;
                Ok(!listed.iter().any(|v| v.id == vm_id))
            })
            .await
            .map_err(|e| CloudLaunchError::Substrate(ah_vm::VmError::Other(format!("join: {e}"))))?
            .map_err(CloudLaunchError::Substrate)?;
        if !confirmed_gone {
            return Err(CloudLaunchError::StillPresent {
                vm_id: handle.vm_id.clone(),
            });
        }

        store.mark_terminated(&handle.lease_id, true).await?;
        info!(
            lease_id = %handle.lease_id,
            vm_id = %handle.vm_id,
            "M2: lease terminal after delete + list confirmed absence (I3)"
        );
        Ok(())
    }
}

/// Handle threaded from [`CloudVmSessionLauncher::intend_and_create`]
/// through the enrollment + teardown tail: the durable `lease_id` and the
/// substrate `vm_id`.
#[derive(Debug, Clone)]
pub struct CloudLaunchHandle {
    /// The durable lease id (= the `ah-lease-id` tag value).
    pub lease_id: String,
    /// The substrate-assigned VM id.
    pub vm_id: String,
}

/// Construct the [`CloudOrchestrator`] for a cloud orchestrator id from
/// the deployment's environment, mirroring
/// `agent::start::Args::create_vm_orchestrator`'s cloud arm. The `*_ENDPOINT`
/// overrides point each adapter at the SC15 mock-cloud lane.
///
/// This is the same env-var contract `ah agent start --vm-orchestrator
/// <cloud-id>` uses, lifted here so the daemon can resolve the right
/// adapter per launch without dragging the full `Args` struct in.
pub fn resolve_cloud_orchestrator(id: &str) -> anyhow::Result<Arc<dyn CloudOrchestrator>> {
    use std::env::var;
    let orch: Arc<dyn CloudOrchestrator> = match id {
        "aws-ec2" => {
            use ah_cloud_vm::aws::AwsEc2Orchestrator;
            let o = match var("AWS_EC2_ENDPOINT") {
                Ok(ep) if !ep.is_empty() => {
                    AwsEc2Orchestrator::from_default_chain_with_endpoint(ep)
                }
                _ => AwsEc2Orchestrator::from_default_chain(),
            }
            .map_err(|e| anyhow::anyhow!("AWS EC2 orchestrator failed to initialize: {e}"))?;
            Arc::new(o)
        }
        "gcp-compute" => {
            use ah_cloud_vm::gcp::{GcpComputeConfig, GcpComputeOrchestrator};
            let project =
                var("GOOGLE_CLOUD_PROJECT").or_else(|_| var("GCP_PROJECT")).map_err(|_| {
                    anyhow::anyhow!(
                        "GCP Compute orchestrator requires GOOGLE_CLOUD_PROJECT or GCP_PROJECT"
                    )
                })?;
            let zone = var("GCP_ZONE").unwrap_or_else(|_| "us-central1-a".to_string());
            let mut cfg = GcpComputeConfig::new(project, zone);
            cfg.endpoint_override = var("GCP_COMPUTE_ENDPOINT").ok().filter(|s| !s.is_empty());
            Arc::new(
                GcpComputeOrchestrator::new(cfg)
                    .map_err(|e| anyhow::anyhow!("GCP Compute orchestrator: {e}"))?,
            )
        }
        "azure-vm" => {
            use ah_cloud_vm::azure::{AzureVmConfig, AzureVmOrchestrator};
            let sub = var("AZURE_SUBSCRIPTION_ID").map_err(|_| {
                anyhow::anyhow!("Azure VM orchestrator requires AZURE_SUBSCRIPTION_ID")
            })?;
            let rg = var("AZURE_RESOURCE_GROUP").unwrap_or_else(|_| "ah-rg".to_string());
            let loc = var("AZURE_LOCATION").unwrap_or_else(|_| "eastus".to_string());
            let mut cfg = AzureVmConfig::new(sub, rg, loc);
            cfg.bearer_token = var("AZURE_ACCESS_TOKEN").ok();
            cfg.endpoint_override = var("AZURE_ENDPOINT").ok().filter(|s| !s.is_empty());
            Arc::new(AzureVmOrchestrator::new(cfg).map_err(|e| anyhow::anyhow!(e))?)
        }
        "oci-compute" => {
            use ah_cloud_vm::oci::OciComputeOrchestrator;
            let tenancy = var("OCI_TENANCY_OCID")
                .map_err(|_| anyhow::anyhow!("OCI orchestrator requires OCI_TENANCY_OCID"))?;
            let compartment = var("OCI_COMPARTMENT_OCID")
                .map_err(|_| anyhow::anyhow!("OCI orchestrator requires OCI_COMPARTMENT_OCID"))?;
            let region = var("OCI_REGION").unwrap_or_else(|_| "us-ashburn-1".to_string());
            let o = match var("OCI_ENDPOINT") {
                Ok(ep) if !ep.is_empty() => {
                    OciComputeOrchestrator::with_endpoint(tenancy, compartment, region, ep)
                }
                _ => OciComputeOrchestrator::new(tenancy, compartment, region),
            };
            Arc::new(o)
        }
        "hetzner-cloud" => {
            use ah_cloud_vm::hetzner::HetznerCloudOrchestrator;
            let tok = var("HCLOUD_TOKEN")
                .map_err(|_| anyhow::anyhow!("Hetzner Cloud orchestrator requires HCLOUD_TOKEN"))?;
            let loc = var("HCLOUD_LOCATION").unwrap_or_else(|_| "fsn1".to_string());
            let o = match var("HCLOUD_ENDPOINT") {
                Ok(ep) if !ep.is_empty() => HetznerCloudOrchestrator::with_endpoint(tok, loc, ep),
                _ => HetznerCloudOrchestrator::new(tok, loc),
            };
            Arc::new(o)
        }
        "digitalocean" => {
            use ah_cloud_vm::digitalocean::DigitalOceanOrchestrator;
            let tok = var("DIGITALOCEAN_TOKEN").or_else(|_| var("DO_TOKEN")).map_err(|_| {
                anyhow::anyhow!("DigitalOcean orchestrator requires DIGITALOCEAN_TOKEN or DO_TOKEN")
            })?;
            let region = var("DO_REGION").unwrap_or_else(|_| "nyc3".to_string());
            let o = match var("DO_ENDPOINT") {
                Ok(ep) if !ep.is_empty() => {
                    DigitalOceanOrchestrator::with_endpoint(tok, region, ep)
                }
                _ => DigitalOceanOrchestrator::new(tok, region),
            };
            Arc::new(o)
        }
        "ovh-cloud" => {
            use ah_cloud_vm::ovh::OvhCloudOrchestrator;
            let appkey = var("OVH_APPLICATION_KEY")
                .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_APPLICATION_KEY"))?;
            let appsecret = var("OVH_APPLICATION_SECRET")
                .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_APPLICATION_SECRET"))?;
            let consumer = var("OVH_CONSUMER_KEY")
                .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_CONSUMER_KEY"))?;
            let project = var("OVH_PROJECT_ID")
                .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_PROJECT_ID"))?;
            let region = var("OVH_REGION").unwrap_or_else(|_| "GRA".to_string());
            let o = match var("OVH_ENDPOINT") {
                Ok(ep) if !ep.is_empty() => OvhCloudOrchestrator::with_endpoint(
                    appkey, appsecret, consumer, project, region, ep,
                ),
                _ => OvhCloudOrchestrator::new(appkey, appsecret, consumer, project, region),
            };
            Arc::new(o)
        }
        "openstack" => {
            use ah_cloud_vm::openstack::{OpenStackConfig, OpenStackOrchestrator};
            let auth_url = var("OS_AUTH_URL")
                .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_AUTH_URL"))?;
            let project = var("OS_PROJECT_NAME")
                .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_PROJECT_NAME"))?;
            let username = var("OS_USERNAME")
                .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_USERNAME"))?;
            let password = var("OS_PASSWORD")
                .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_PASSWORD"))?;
            let region = var("OS_REGION_NAME").unwrap_or_else(|_| "RegionOne".to_string());
            let mut cfg = OpenStackConfig::new(auth_url, project, username, password, region);
            cfg.nova_endpoint_override = var("OS_NOVA_ENDPOINT").ok().filter(|s| !s.is_empty());
            Arc::new(OpenStackOrchestrator::new(cfg))
        }
        "kube-pod" => {
            use ah_cloud_vm::kubernetes::{KubernetesConfig, KubernetesOrchestrator};
            let api = var("KUBE_API_SERVER")
                .or_else(|_| var("KUBERNETES_SERVICE_HOST").map(|h| format!("https://{h}:6443")))
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Kubernetes orchestrator requires KUBE_API_SERVER (or in-cluster KUBERNETES_SERVICE_HOST)"
                    )
                })?;
            let ns = var("KUBE_NAMESPACE").unwrap_or_else(|_| "default".to_string());
            let mut cfg = KubernetesConfig::new(api, ns);
            cfg.bearer_token = var("KUBE_TOKEN").ok();
            Arc::new(KubernetesOrchestrator::new(cfg))
        }
        "kubevirt" => {
            use ah_cloud_vm::kubevirt::{KubeVirtConfig, KubeVirtOrchestrator};
            let api = var("KUBE_API_SERVER")
                .or_else(|_| var("KUBERNETES_SERVICE_HOST").map(|h| format!("https://{h}:6443")))
                .map_err(|_| {
                    anyhow::anyhow!(
                        "KubeVirt orchestrator requires KUBE_API_SERVER (or in-cluster KUBERNETES_SERVICE_HOST)"
                    )
                })?;
            let ns = var("KUBE_NAMESPACE").unwrap_or_else(|_| "default".to_string());
            let mut cfg = KubeVirtConfig::new(api, ns);
            cfg.bearer_token = var("KUBE_TOKEN").ok();
            Arc::new(KubeVirtOrchestrator::new(cfg))
        }
        "nomad-job" => {
            use ah_cloud_vm::nomad::{NomadConfig, NomadOrchestrator};
            let addr = var("NOMAD_ADDR").unwrap_or_else(|_| "http://127.0.0.1:4646".to_string());
            let mut cfg = NomadConfig::new(addr);
            cfg.token = var("NOMAD_TOKEN").ok();
            cfg.datacenter = var("NOMAD_DC").unwrap_or_else(|_| "dc1".to_string());
            cfg.driver = var("NOMAD_DRIVER").unwrap_or_else(|_| "docker".to_string());
            Arc::new(NomadOrchestrator::new(cfg))
        }
        other => anyhow::bail!("'{other}' is not a cloud orchestrator id"),
    };
    Ok(orch)
}

/// Daemon-installed cloud launcher: resolves the right
/// [`CloudOrchestrator`] for `spec.vm_orchestrator` from the environment
/// at launch time and delegates to a [`CloudVmSessionLauncher`]. The
/// daemon installs ONE of these so any of the eleven cloud orchestrator
/// ids reaches the lease write-through path; the per-cloud credentials
/// are only consulted when a launch for that cloud actually arrives.
pub struct DaemonCloudVmSessionLauncher {
    pool: AnyPool,
    identity: LeaseIdentity,
}

impl DaemonCloudVmSessionLauncher {
    /// Build the daemon cloud launcher over a connection pool + identity.
    pub fn new(pool: AnyPool, identity: LeaseIdentity) -> Arc<Self> {
        Arc::new(Self { pool, identity })
    }
}

impl DaemonCloudVmSessionLauncher {
    /// Build the per-launch [`CloudVmSessionLauncher`] for a spec by
    /// resolving the right cloud adapter from the environment. Shared by
    /// `launch` / `on_enrolled` / `teardown` so all three drive the SAME
    /// durable lease (the lease id is deterministic from the spec, and the
    /// pool is shared, so a fresh per-call launcher resolves the same row).
    fn launcher_for(&self, spec: &VmLaunchSpec) -> Result<Arc<CloudVmSessionLauncher>, String> {
        if !is_cloud_orchestrator(&spec.vm_orchestrator) {
            return Err(format!(
                "DaemonCloudVmSessionLauncher: expected a cloud orchestrator id; got '{}'",
                spec.vm_orchestrator
            ));
        }
        let orchestrator = resolve_cloud_orchestrator(&spec.vm_orchestrator).map_err(|e| {
            format!(
                "resolving cloud orchestrator '{}': {e}",
                spec.vm_orchestrator
            )
        })?;
        Ok(CloudVmSessionLauncher::new(
            orchestrator,
            self.pool.clone(),
            self.identity.clone(),
        ))
    }
}

#[async_trait]
impl VmSessionLauncher for DaemonCloudVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.launcher_for(spec)?.launch(spec).await
    }

    async fn on_enrolled(
        &self,
        spec: &VmLaunchSpec,
        executor_id: Option<&str>,
    ) -> Result<(), String> {
        let launcher = self.launcher_for(spec)?;
        VmSessionLauncher::on_enrolled(launcher.as_ref(), spec, executor_id).await
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let launcher = self.launcher_for(spec)?;
        VmSessionLauncher::teardown(launcher.as_ref(), spec).await
    }
}

#[async_trait]
impl VmSessionLauncher for CloudVmSessionLauncher {
    /// The `VmSessionLauncher` hook performs the boot half of §5 (steps
    /// 1–2): intend the lease (I1), create with the lease/owner tags
    /// (I2), and persist the `vm_id`. The handler polls the presence
    /// registry for enrollment, exactly as for the Tart launcher.
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        if !is_cloud_orchestrator(&spec.vm_orchestrator) {
            return Err(format!(
                "CloudVmSessionLauncher: expected a cloud orchestrator id in {CLOUD_ORCHESTRATOR_IDS:?}; \
                 got '{}'",
                spec.vm_orchestrator
            ));
        }
        self.intend_and_create(spec).await.map(|_| ()).map_err(|e| {
            format!(
                "cloud launch for orchestrator '{}' (vm '{}'): {e}",
                spec.vm_orchestrator, spec.vm_name
            )
        })
    }

    /// §5 step 3: drive the durable lease to `running` once the handler
    /// observes enrollment. Reconstructs the handle from the durable store.
    async fn on_enrolled(
        &self,
        spec: &VmLaunchSpec,
        executor_id: Option<&str>,
    ) -> Result<(), String> {
        let handle = match self.handle_for_spec(spec).await {
            Ok(Some(h)) => h,
            Ok(None) => return Ok(()), // no lease (launch didn't intend) — nothing to advance
            Err(e) => return Err(format!("cloud on_enrolled (vm '{}'): {e}", spec.vm_name)),
        };
        self.mark_enrolled(&handle, executor_id)
            .await
            .map_err(|e| format!("cloud on_enrolled (vm '{}'): {e}", spec.vm_name))
    }

    /// §5 steps 4–5: drive the teardown tail (mark_desired_terminated →
    /// delete_vm → confirm gone → mark_terminated, I3). Reconstructs the
    /// handle from the durable store.
    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let handle = match self.handle_for_spec(spec).await {
            Ok(Some(h)) if !h.vm_id.is_empty() => h,
            // A lease exists but has no recorded vm_id (create was intended
            // but never returned/persisted an id): there is nothing to delete
            // on the substrate, but we MUST still flip the goal to terminated
            // so the durable record reflects the teardown intent and the
            // reconciler can resolve (and clean up any orphaned resource by
            // its `ah-lease-id`/`ah-owner` tags) rather than leaving the lease
            // stuck with a `running` goal.
            Ok(Some(h)) => {
                let store = LeaseStore::new(&self.pool);
                store
                    .mark_desired_terminated(&h.lease_id)
                    .await
                    .map_err(|e| format!("cloud teardown (vm '{}'): {e}", spec.vm_name))?;
                return Ok(());
            }
            // No lease row at all (the launch never reached `intend()`):
            // nothing to record or delete.
            Ok(None) => return Ok(()),
            Err(e) => return Err(format!("cloud teardown (vm '{}'): {e}", spec.vm_name)),
        };
        self.teardown(&handle)
            .await
            .map_err(|e| format!("cloud teardown (vm '{}'): {e}", spec.vm_name))
    }
}
