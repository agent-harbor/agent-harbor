// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M2: the cloud VM session launcher.
//!
//! [`CloudVmSessionLauncher`] is the **first writer of the lease layer**
//! (`specs/Durable-Execution-State-and-HA.md` §5). It is the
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
//! # M4: the production path is the operations outbox, NOT an inline create
//!
//! As of M4 the production `launch()` does **not** call the provider
//! inline. Instead it commits, **in one transaction**, the `creating`
//! lease intent (I1) **and** an `operations` row (`op_type=create`,
//! carrying the canonical tuple `{cell_id, shard_id, shard_epoch,
//! operation_id}` and a `provider_idempotency_key` derived from
//! `operation_id`) — see [`CloudVmSessionLauncher::launch_via_outbox`].
//! The **operations worker** ([`crate::agent::operations_worker`]) is
//! what later claims that op — only while the shard epoch is still
//! current — calls [`ah_cloud_vm::CloudOrchestrator::create_vm_with_idempotency`]
//! with the stable token (so a stale-owner retry is a provider no-op),
//! records the substrate id, and drives the lease toward `running`. The
//! REST handler continues to await enrollment via the presence registry
//! (the VM enrolls after the worker creates it).
//!
//! Teardown is symmetric: [`CloudVmSessionLauncher::teardown_via_outbox`]
//! flips the lease goal to `terminated` and enqueues a `delete` op; the
//! worker performs the delete, confirms the resource is gone via inventory,
//! and only then marks the lease terminal (**I3**). The inline
//! [`CloudVmSessionLauncher::teardown`] makes the same delete itself; on an
//! AWS adapter that mints contract sessions both remove the run's resources
//! from its ledger and verify the run's teardown
//! ([`crate::agent::operations_worker::aws_run_teardown`]).
//!
//! The legacy inline [`CloudVmSessionLauncher::intend_and_create`] path
//! is retained **only** for callers/tests that deliberately do not run an
//! operations worker; production never reaches it.
//!
//! # Relationship to the `VmSessionLauncher` trait
//!
//! The pluggable
//! [`ah_rest_server::vm_session_launcher::VmSessionLauncher`] hook has a
//! single `launch()` method whose contract is "stage + boot, then
//! return — the handler polls the presence registry for enrollment".
//! Accordingly `launch()` here performs the *enqueue* half of the §5 flow
//! (the outbox commit); the worker performs the create. The
//! enrollment-driven `running` transition (step 3) and the teardown
//! tail (steps 4–5) are exposed as the [`CloudVmSessionLauncher::mark_enrolled`]
//! and [`CloudVmSessionLauncher::teardown`] methods the session driver
//! calls once the handler observes enrollment and once the agent run
//! completes.

use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::{
    BuildImageOutcome, BuildImageRequest, CloudOrchestrator, IdempotencyCapability, ListFilter,
    OpKind, TaggedResource,
};
use ah_local_db::{
    AnyPool, DEFAULT_CELL_ID, DEFAULT_PARTITION_ID, DEFAULT_SHARD_KIND, DesiredState, EnqueueOp,
    IdentityTuple, IntendParams, LeaseKind, LeaseState, LeaseStore, OperationsStore, ShardStore,
    lease_tags, shard_id_for,
};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmImageSize, VmInfo,
    VmOrchestrator,
};
use async_trait::async_trait;
use tracing::{debug, info};

use crate::agent::placement::{
    PlacementDecision, PlacementPolicy, SessionProfile, SubstrateCandidate, TenantBudget,
};
use crate::agent::session_isolation::{
    self, IsolationDecision, SessionIsolationConfig, TenantTrust,
};

/// The lease attribute naming a per-session VM's substrate resource (its
/// launch's `vm_name`). The lease's own `session_id` names the session the VM
/// runs (Durable-Execution-State-and-HA §2, Batch K2b).
pub const VM_NAME_ATTRIBUTE: &str = "vm_name";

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
    pub org_id: String,
    /// Team / org id (the `team_id` lease column).
    pub team_id: String,
    /// Region hint persisted on the lease, when known.
    pub region: Option<String>,
    /// Durable-Execution-State-and-HA **M10**: the trust relationship between
    /// this tenant and the others that may share executor capacity. Defaults
    /// to [`TenantTrust::MutuallyUntrusted`] — the safe assumption. Only an
    /// operator who has asserted same-org trust (and explicitly enabled
    /// bare-executor sharing) lands a session on a shared bare executor
    /// without the documented co-tenancy warning.
    pub tenant_trust: TenantTrust,
}

/// Errors surfaced by the cloud launcher's write-through steps.
#[derive(Debug, thiserror::Error)]
pub enum CloudLaunchError {
    /// A lease-store invariant operation failed.
    #[error("lease store: {0}")]
    Lease(#[from] ah_local_db::LeaseError),
    /// A shard-coordinator operation failed (ensure / epoch read).
    #[error("shard store: {0}")]
    Shard(#[from] ah_local_db::ShardError),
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
    /// The launch's instance lease was reserved before its token was minted
    /// ([`CloudVmSessionLauncher::reserve_lease`]) and is no longer waiting
    /// for its create: it was torn down, or has moved past `creating`. No
    /// substrate resource may be created under it.
    #[error(
        "instance lease {lease_id:?} is {state} with goal {desired}, not creating with goal \
         running; refusing to create a resource under it"
    )]
    LeaseNotCreatable {
        /// The reserved lease.
        lease_id: String,
        /// Its observed state.
        state: String,
        /// Its observed goal.
        desired: String,
    },
}

/// Durable-Execution-State-and-HA **M7**: the placement inputs the launcher
/// runs the [`PlacementPolicy`] against before committing a session's lease.
///
/// The deployment builds one of these from its configured fleet — the
/// substrate candidates (each cloud/instance-type/region it could place a
/// session on, with that substrate's starting-point-cache state + cost) and
/// the session's resource profile + the tenant's remaining budget. The
/// launcher then chooses the substrate that best satisfies the policy
/// (preferring starting-point locality within budget) and records the
/// [`PlacementDecision`] on the lease so production placement is durable.
#[derive(Debug, Clone)]
pub struct PlacementInputs {
    /// The session's resource needs + locality/eligibility constraints.
    pub profile: SessionProfile,
    /// The substrates the deployment could place this session on.
    pub candidates: Vec<SubstrateCandidate>,
    /// The tenant's remaining hourly budget.
    pub budget: TenantBudget,
}

/// Durable-Execution-State-and-HA **M7**: the deployment's multi-cloud
/// placement fleet — the static description of every substrate the daemon may
/// place a session on, plus the per-tenant budget signal. This is the
/// production source the daemon builds [`PlacementInputs`] from for each launch,
/// closing the gap where placement was wired in the library + tests but never
/// reached the real launch path (`with_placement` had zero production callers).
///
/// One of these is resolved once at daemon startup
/// ([`PlacementFleetConfig::from_env`]) and held on the
/// [`DaemonCloudVmSessionLauncher`]. For every cloud launch it is combined with
/// the per-launch [`VmLaunchSpec`] to produce the [`PlacementInputs`] handed to
/// [`CloudVmSessionLauncher::with_placement`], so [`PlacementPolicy::choose`]
/// runs in production and the [`PlacementDecision`] is merged into the durable
/// lease attributes by [`CloudVmSessionLauncher::intend_via_outbox`] exactly as
/// before.
#[derive(Debug, Clone)]
pub struct PlacementFleetConfig {
    /// The candidate substrates the deployment may place a session on. Empty
    /// ⇒ placement is disabled (the launcher stays on the single-substrate
    /// path, `placement: None`), so an unconfigured deployment behaves exactly
    /// as before M7.
    pub candidates: Vec<SubstrateCandidate>,
    /// The tenant's remaining hourly budget signal. Defaults to
    /// [`TenantBudget::unlimited`] until per-tenant budget accounting is wired
    /// (see the residual-gap note on [`PlacementFleetConfig::from_env`]).
    pub budget: TenantBudget,
}

impl Default for PlacementFleetConfig {
    /// An empty, unbudgeted fleet — placement disabled (pre-M7 single-substrate
    /// behaviour). `TenantBudget` has no `Default`, so the default budget is the
    /// explicit "unlimited" rather than a derived one.
    fn default() -> Self {
        Self {
            candidates: Vec::new(),
            budget: TenantBudget::unlimited(),
        }
    }
}

impl PlacementFleetConfig {
    /// Resolve the placement fleet from the deployment environment.
    ///
    /// `AH_PLACEMENT_FLEET` carries a comma-separated list of candidate
    /// substrates, each
    /// `cloud_id:instance_type:region:cpus:memory_mb:hourly_cost_usd[:cached]`
    /// (the trailing `cached` flag — `true`/`1` — marks a substrate that
    /// already holds the repo's starting-point snapshot; default `false`).
    /// Malformed entries are skipped with a warning so a typo never takes down
    /// daemon startup. With the var unset/empty the fleet is empty and
    /// placement stays disabled (pre-M7 single-substrate behaviour).
    ///
    /// `AH_TENANT_HOURLY_BUDGET_USD`, when set to a parseable float, caps the
    /// per-tenant hourly spend the policy may commit; unset ⇒ unbudgeted.
    ///
    /// ## Residual gap (documented, not silently dropped)
    ///
    /// Two [`PlacementInputs`]/[`SessionProfile`] signals are NOT yet available
    /// at the daemon launch site and are therefore approximated here:
    ///
    /// * **Starting-point locality oracle.** [`VmLaunchSpec`] carries no
    ///   `repo_url` / `starting_point_id`, and the daemon has no per-substrate
    ///   snapshot-cache index, so `caches_starting_point` comes from the static
    ///   `AH_PLACEMENT_FLEET` flag rather than a live cache probe. The policy's
    ///   locality preference still fires for substrates the operator marks
    ///   cached; a dynamic cache oracle is the single follow-up.
    /// * **Per-tenant budget accounting.** There is no live "hourly cost already
    ///   committed by this tenant's live sessions" tally in the daemon yet, so
    ///   the budget is the static ceiling from `AH_TENANT_HOURLY_BUDGET_USD`
    ///   (or unlimited), not ceiling-minus-committed. The over-budget guard
    ///   (`PlacementError::OverBudget`) still fires against the static ceiling.
    pub fn from_env() -> Self {
        let candidates = std::env::var("AH_PLACEMENT_FLEET")
            .ok()
            .map(|raw| Self::parse_fleet(&raw))
            .unwrap_or_default();
        let budget = match std::env::var("AH_TENANT_HOURLY_BUDGET_USD")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
        {
            Some(usd) if usd.is_finite() && usd >= 0.0 => TenantBudget::with_remaining(usd),
            _ => TenantBudget::unlimited(),
        };
        Self { candidates, budget }
    }

    /// Parse the `AH_PLACEMENT_FLEET` value into candidate substrates, skipping
    /// (with a warning) any entry that is malformed so one typo never disables
    /// the whole fleet or aborts daemon startup.
    fn parse_fleet(raw: &str) -> Vec<SubstrateCandidate> {
        let mut out = Vec::new();
        for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let parts: Vec<&str> = entry.split(':').collect();
            if parts.len() < 6 {
                tracing::warn!(
                    entry,
                    "M7: skipping malformed AH_PLACEMENT_FLEET entry (expected \
                     cloud_id:instance_type:region:cpus:memory_mb:hourly_cost_usd[:cached])"
                );
                continue;
            }
            let (Ok(cpus), Ok(memory_mb), Ok(hourly_cost_usd)) = (
                parts[3].parse::<u32>(),
                parts[4].parse::<u32>(),
                parts[5].parse::<f64>(),
            ) else {
                tracing::warn!(
                    entry,
                    "M7: skipping AH_PLACEMENT_FLEET entry with unparseable numeric field"
                );
                continue;
            };
            let caches_starting_point =
                parts.get(6).map(|s| matches!(s.trim(), "true" | "1" | "yes")).unwrap_or(false);
            out.push(SubstrateCandidate {
                cloud_id: parts[0].to_string(),
                instance_type: parts[1].to_string(),
                region: parts[2].to_string(),
                cpus,
                memory_mb,
                hourly_cost_usd,
                caches_starting_point,
            });
        }
        out
    }

    /// `true` when the fleet describes at least one candidate substrate, i.e.
    /// placement is enabled for this deployment.
    pub fn is_enabled(&self) -> bool {
        !self.candidates.is_empty()
    }

    /// Build the [`PlacementInputs`] for a launch by combining this static fleet
    /// with the per-launch [`VmLaunchSpec`]. The session's resource floor comes
    /// from the spec (`cpus`/`memory_mb`, defaulting to a conservative
    /// 2 vCPU / 4 GiB floor when the spec leaves them open), and every
    /// configured cloud id is eligible. Returns `None` when the fleet is empty
    /// (placement disabled) so the caller stays on the single-substrate path.
    ///
    /// The `region` constraint is taken from the launcher's [`LeaseIdentity`]
    /// (the deployment's `AH_CLOUD_REGION`) as the *preferred* — not hard —
    /// region, so a session still places on another region's cheaper/cached
    /// substrate when its own region has none eligible.
    pub fn inputs_for(
        &self,
        spec: &VmLaunchSpec,
        preferred_region: Option<&str>,
    ) -> Option<PlacementInputs> {
        if self.candidates.is_empty() {
            return None;
        }
        let eligible_substrates: Vec<String> =
            self.candidates.iter().map(|c| c.cloud_id.clone()).collect();
        // The starting-point id is not carried on the spec yet (see the
        // residual-gap note on `from_env`); derive a stable per-session token
        // from the bootstrap JTI so the decision is recorded against a concrete
        // value rather than an empty string.
        let starting_point_id = format!("sp-{}", spec.bootstrap_jti);
        let profile = SessionProfile {
            repo_url: spec.project_id.clone().unwrap_or_default(),
            starting_point_id,
            min_cpus: spec.cpus.unwrap_or(2),
            min_memory_mb: spec.memory_mb.unwrap_or(4096),
            eligible_substrates,
            required_region: None,
            preferred_region: preferred_region.map(str::to_string),
        };
        Some(PlacementInputs {
            profile,
            candidates: self.candidates.clone(),
            budget: self.budget,
        })
    }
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
    /// Durable-Execution-State-and-HA **M10**: the operator's session
    /// isolation posture. The DEFAULT ([`SessionIsolationConfig::default`]) is
    /// the conservative per-session boundary for untrusted tenants; the
    /// relaxation knob is opt-in only.
    isolation: SessionIsolationConfig,
    /// Durable-Execution-State-and-HA **M7**: the placement inputs for the
    /// session this launcher serves. `None` for callers that have not wired a
    /// multi-cloud fleet (the single-substrate path: the launcher's own
    /// orchestrator is used directly, exactly as before M7); `Some(_)` for the
    /// production multi-cloud path, where [`PlacementPolicy`] picks the
    /// substrate + instance type and the decision is recorded on the lease.
    placement: Option<PlacementInputs>,
}

impl CloudVmSessionLauncher {
    /// Construct a launcher around a cloud orchestrator, a connection
    /// pool, and the deployment-wide lease identity. The session-isolation
    /// posture is resolved from the deployment environment
    /// ([`SessionIsolationConfig::from_env`]); with no env vars set this is
    /// the conservative per-session boundary for untrusted tenants (M10).
    pub fn new(
        orchestrator: Arc<dyn CloudOrchestrator>,
        pool: AnyPool,
        identity: LeaseIdentity,
    ) -> Arc<Self> {
        Self::with_isolation(
            orchestrator,
            pool,
            identity,
            SessionIsolationConfig::from_env(),
        )
    }

    /// Construct a launcher with an explicit session-isolation posture (M10).
    /// Used by callers/tests that supply the config directly rather than via
    /// the environment.
    pub fn with_isolation(
        orchestrator: Arc<dyn CloudOrchestrator>,
        pool: AnyPool,
        identity: LeaseIdentity,
        isolation: SessionIsolationConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            pool,
            identity,
            isolation,
            placement: None,
        })
    }

    /// **M7**: construct a launcher with explicit placement inputs. The
    /// production multi-cloud daemon uses this so [`PlacementPolicy`] picks the
    /// substrate + instance type for the session (preferring starting-point
    /// locality within the tenant's budget) and the [`PlacementDecision`] is
    /// recorded on the lease attributes. The session-isolation posture is
    /// resolved from the environment.
    pub fn with_placement(
        orchestrator: Arc<dyn CloudOrchestrator>,
        pool: AnyPool,
        identity: LeaseIdentity,
        placement: PlacementInputs,
    ) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            pool,
            identity,
            isolation: SessionIsolationConfig::from_env(),
            placement: Some(placement),
        })
    }

    /// The resolved session-isolation posture this launcher enforces (M10).
    pub fn isolation(&self) -> &SessionIsolationConfig {
        &self.isolation
    }

    /// **M7**: run the [`PlacementPolicy`] for this launcher's session, if
    /// placement inputs were wired. Returns `Ok(None)` for the single-substrate
    /// path (no inputs), `Ok(Some(decision))` when a substrate was chosen, and
    /// `Err` when no eligible/affordable substrate exists (so the launch fails
    /// loudly rather than silently mis-placing the session).
    pub fn compute_placement(&self) -> Result<Option<PlacementDecision>, CloudLaunchError> {
        let Some(inputs) = self.placement.as_ref() else {
            return Ok(None);
        };
        let decision = PlacementPolicy::new()
            .choose(&inputs.profile, &inputs.candidates, inputs.budget)
            .map_err(|e| {
                CloudLaunchError::Substrate(ah_vm::VmError::Other(format!("placement: {e}")))
            })?;
        info!(
            cloud_id = %decision.cloud_id,
            instance_type = %decision.instance_type,
            region = %decision.region,
            starting_point_cached = decision.starting_point_cached,
            "M7: placement policy chose substrate (starting-point locality preferred within budget)"
        );
        Ok(Some(decision))
    }

    /// Durable-Execution-State-and-HA **M10**: decide the isolation boundary
    /// for a session placement and, when the operator has opted into
    /// cross-tenant bare-executor sharing of mutually-untrusted tenants, emit
    /// the documented co-tenancy warning to the log + durable audit facility
    /// BEFORE the lease intent is committed. The returned [`IsolationDecision`]
    /// carries the always-on labeling (tenant label, disk encryption, egress
    /// policy) that is stamped onto the lease attributes + substrate tags.
    async fn decide_and_warn(&self, spec: &VmLaunchSpec) -> IsolationDecision {
        // The disks/snapshots/instances are labelled with the tenant id so a
        // co-tenant cannot mistake another tenant's resources for its own.
        let tenant_label = &self.identity.org_id;
        let decision = session_isolation::decide_isolation(
            &self.isolation,
            self.identity.tenant_trust,
            tenant_label,
        );
        if decision.co_tenancy_warned {
            // Persist + log the documented warning. The session id is the VM
            // name (the executor key the in-guest daemon enrolls under).
            session_isolation::emit_co_tenancy_warning(&self.pool, &spec.vm_name, tenant_label)
                .await;
        }
        decision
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

    /// Build the **stable** `operation_id` for a launch's create op. Derived
    /// from the bootstrap JTI so a re-submitted launch (same JTI) maps to the
    /// SAME operation_id → the SAME `provider_idempotency_key` → a provider
    /// no-op rather than a second VM (§4/§5). The outbox row is idempotent on
    /// `operation_id`, so a duplicate launch never enqueues two create ops.
    fn create_operation_id_for(spec: &VmLaunchSpec) -> String {
        format!("op-create-{}", spec.bootstrap_jti)
    }

    /// Resolve the canonical fencing identity for a launch (§4). In the
    /// first-release single-node model every org starts at one partition
    /// (`shard_id = org_id:session:0`) in the default cell. The shard row is
    /// ensured to exist and its **current** epoch is read so the op is stamped
    /// with the live epoch — the operations worker fences the op only if that
    /// epoch later changes (a split/cutover or failover), exactly as §4
    /// requires. `operation_id` is the caller-chosen stable value.
    async fn fencing_identity(
        &self,
        operation_id: String,
    ) -> Result<IdentityTuple, CloudLaunchError> {
        let shard_id = shard_id_for(
            &self.identity.team_id,
            DEFAULT_SHARD_KIND,
            DEFAULT_PARTITION_ID,
        );
        let shards = ShardStore::new(&self.pool);
        shards
            .ensure(
                DEFAULT_CELL_ID,
                &shard_id,
                &self.identity.team_id,
                DEFAULT_PARTITION_ID,
            )
            .await?;
        let epoch = shards.current_epoch(DEFAULT_CELL_ID, &shard_id).await?.unwrap_or(0);
        Ok(IdentityTuple::new(
            DEFAULT_CELL_ID,
            self.identity.team_id.clone(),
            shard_id,
            epoch,
            operation_id,
        ))
    }

    /// Record the VM's resource name on the lease attributes
    /// ([`VM_NAME_ATTRIBUTE`]). The lease's `session_id` names the session the
    /// VM runs (Durable-Execution-State-and-HA §2); the substrate resource is
    /// named after the launch's `vm_name`, which the operations worker reads
    /// back from here when it runs the create.
    fn record_vm_name(attributes_json: &mut serde_json::Value, spec: &VmLaunchSpec) {
        if let Some(obj) = attributes_json.as_object_mut() {
            obj.insert(
                VM_NAME_ATTRIBUTE.to_string(),
                serde_json::Value::String(spec.vm_name.clone()),
            );
        }
    }

    /// Record the launch's optional `base_image` on the lease `attributes`
    /// object so the operations worker (and the inline create) boots the right
    /// image. When the spec carries no `base_image` we record nothing — the
    /// worker then falls back to the `"default"` sentinel so the adapter
    /// resolves its own base image, never the VM name (`vm_name`).
    fn record_base_image(attributes_json: &mut serde_json::Value, spec: &VmLaunchSpec) {
        let Some(image) = spec.base_image.as_deref().filter(|s| !s.is_empty()) else {
            return;
        };
        if let Some(obj) = attributes_json.as_object_mut() {
            obj.insert(
                "base_image".to_string(),
                serde_json::Value::String(image.to_string()),
            );
        }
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
            &spec.org_id,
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
        //          BEFORE any substrate call so a crash leaves a trace —
        //          unless the handler already reserved it before minting the
        //          token (`reserve_lease`), in which case it is reused. ----
        let store = LeaseStore::new(&self.pool);
        let decision = if self.reserved_lease(&lease_id).await? {
            // The reservation recorded the isolation posture and warned about
            // co-tenancy; only the labeling tags are needed again.
            session_isolation::decide_isolation(
                &self.isolation,
                self.identity.tenant_trust,
                &self.identity.org_id,
            )
        } else {
            let (params, decision) = self.intent_params(spec, None).await?;
            store.intend(&params).await?;
            decision
        };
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
        // M10: merge the always-on tenant labeling (tenant label, disk
        // encryption, egress policy, isolation boundary) into the I2 tag map so
        // the created disk/snapshot/instance is tenant-labelled + encrypted and
        // its egress policy + boundary are attributable on the substrate.
        let tags = lease_tags(
            &self.identity.deployment_id,
            &lease_id,
            decision.labeling_tags(),
        );
        //
        // The cloud adapters' `create_vm_with_bootstrap` is a synchronous
        // blocking HTTP call, so it runs on a blocking thread (the same
        // `spawn_blocking` discipline `agent::start` uses for the create
        // path) to avoid stalling the async runtime.
        let orchestrator = self.orchestrator.clone();
        let vm_name = spec.vm_name.clone();
        // The base image to boot. Use the spec's `base_image` when supplied,
        // else the `"default"` sentinel so the adapter resolves its own base
        // image — NEVER `vm_name` (a resource name), which makes GCP/OCI/
        // Hetzner/Azure/DO/OpenStack fail with image-not-found.
        let base_image = spec.base_image.clone().unwrap_or_else(|| "default".to_string());
        let launch_lease = lease_id.clone();
        let session_id = spec.session_id.clone();
        // The session's lifetime deadline (not a requested one): an AWS
        // launch tags what it creates with it, clamped to
        // `limits.max_deadline` (`aws_adapter_for_launch`).
        let deadline = spec
            .session_deadline_unix
            .map(|unix| {
                chrono::DateTime::<chrono::Utc>::from_timestamp(unix, 0).ok_or_else(|| {
                    CloudLaunchError::Substrate(ah_vm::VmError::OperationFailed(format!(
                        "the session's deadline {unix} is not a valid time"
                    )))
                })
            })
            .transpose()?;
        let vm_id = tokio::task::spawn_blocking(move || {
            // A shared AWS adapter mints this launch its own session, named
            // after its session and narrowed to its run (AWC-AREQ2).
            let aws_launch = match orchestrator.as_aws_ec2() {
                Some(aws) => crate::agent::operations_worker::aws_adapter_for_launch(
                    aws,
                    &launch_lease,
                    session_id.as_deref(),
                    deadline,
                )?,
                None => None,
            };
            let orchestrator: &dyn CloudOrchestrator = match &aws_launch {
                Some(aws) => aws,
                None => orchestrator.as_ref(),
            };
            let opts = VmCreateOptions {
                name: Some(vm_name.as_str()),
                image: base_image.as_str(),
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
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

    /// **§5 / M4 outbox create path.** Record the `creating` lease intent
    /// (I1) **and** an `operations` row (`op_type=create`, carrying the
    /// canonical identity tuple + the provider idempotency token derived from
    /// the `operation_id`) **in ONE transaction**, then commit. The
    /// [`crate::agent::operations_worker`] later claims that op — only while
    /// the shard epoch is still current — and runs the substrate create with
    /// the stable token, so a stale-owner retry is a provider no-op.
    ///
    /// This is the fenced-external-effects path of §5: intent + outbox commit
    /// atomically, the external effect is fenced through the operations ledger.
    /// (The M2 [`Self::intend_and_create`] inline path remains for callers that
    /// do not run an operations worker.)
    ///
    /// Returns the `operation_id` enqueued so the caller can await/inspect it.
    pub async fn intend_via_outbox(
        &self,
        spec: &VmLaunchSpec,
        identity: &IdentityTuple,
    ) -> Result<String, CloudLaunchError> {
        let lease_id = Self::lease_id_for(spec);
        // A lease the handler reserved before minting the token
        // (`reserve_lease`) already carries the committed intent, its
        // isolation posture and its placement; only the create op is missing.
        let reserved = self.reserved_lease(&lease_id).await?;
        // Serialize the REAL BI1 bootstrap payload into the op so the worker
        // creates the VM with the same enrollment carrier (server_url, fleet
        // url, JWT + JTI, CA pin) the handler minted — without this the
        // worker-created VM could not enroll. The payload commits atomically
        // with the lease intent in the same row.
        let payload = Self::build_bootstrap_payload(spec);
        let payload_json = serde_json::to_string(&payload).map_err(|e| {
            CloudLaunchError::Substrate(ah_vm::VmError::Other(format!(
                "serialize bootstrap payload: {e}"
            )))
        })?;
        // The operations outbox row carries the canonical identity tuple and a
        // provider idempotency token derived from `operation_id`. It commits in
        // the SAME transaction as the `creating` lease intent (§5 I1).
        let op = EnqueueOp {
            identity: identity.clone(),
            lease_id: Some(lease_id.clone()),
            op_type: "create".to_string(),
            payload: Some(payload_json),
        };
        let ops = OperationsStore::new(&self.pool);
        let enqueued = if reserved {
            ops.enqueue(&op).await
        } else {
            let (params, _) = self.intent_params(spec, Some(identity.shard_id.clone())).await?;
            ops.intend_lease_and_enqueue(&params, &op).await
        };
        enqueued.map_err(|e| match e {
            ah_local_db::OpError::Db(e) => CloudLaunchError::Lease(ah_local_db::LeaseError::Db(e)),
            other => CloudLaunchError::Substrate(ah_vm::VmError::Other(other.to_string())),
        })?;
        info!(
            lease_id = %lease_id,
            operation_id = %identity.operation_id,
            reserved,
            "M4: committed `creating` lease + create op (§5 fenced-effect path)"
        );
        Ok(identity.operation_id.clone())
    }

    /// The `creating` intent ([`IntendParams`]) for `spec`'s instance lease,
    /// and the isolation decision it records (Durable-Execution-State-and-HA
    /// §2 I1, M7, M10).
    ///
    /// Resolves the isolation boundary and emits the documented co-tenancy
    /// warning when the operator opted into sharing untrusted tenants (M10),
    /// runs the placement policy when a multi-cloud fleet is wired (M7), and
    /// records both, with the launch's base image, on the lease attributes, so
    /// every session durably carries its posture and the substrate it was
    /// placed on. `shard_id` is the shard the outbox path fences the create
    /// op with; the inline path records none.
    async fn intent_params(
        &self,
        spec: &VmLaunchSpec,
        shard_id: Option<String>,
    ) -> Result<(IntendParams, IsolationDecision), CloudLaunchError> {
        let decision = self.decide_and_warn(spec).await;
        let mut attributes_json = decision.to_attributes_json();
        if let Some(placement) = self.compute_placement()? {
            if let (Some(obj), Some(p)) = (
                attributes_json.as_object_mut(),
                placement.to_attributes_json().as_object(),
            ) {
                for (k, v) in p {
                    obj.insert(k.clone(), v.clone());
                }
            }
        }
        Self::record_base_image(&mut attributes_json, spec);
        Self::record_vm_name(&mut attributes_json, spec);
        let attributes = serde_json::to_string(&attributes_json).map_err(|e| {
            CloudLaunchError::Substrate(ah_vm::VmError::Other(format!(
                "serialize isolation attributes: {e}"
            )))
        })?;
        let params = IntendParams {
            lease_id: Self::lease_id_for(spec),
            org_id: self.identity.org_id.clone(),
            // Org-level lease (NULL team_id): the launcher's `identity.team_id`
            // is the shard/org scoping key, not an acting team. NULL ⇒
            // org-level; we no longer overload team_id with it (OT5 follow-up).
            team_id: None,
            orchestrator: self.cloud_id().to_string(),
            lease_kind: LeaseKind::SessionInstance,
            // The session the VM runs, as `/vm-sessions/launch` names it in
            // the VM's token and the issuance records it; never the VM's
            // resource name (that is `attributes.vm_name`). Crash recovery
            // fences this session's epoch when it reaps the lease.
            session_id: spec.session_id.clone(),
            session_group_id: None,
            shard_id,
            region: self.identity.region.clone(),
            attributes: Some(attributes),
            // Executor-Enrollment §3.1.1, K2, decision D5: the session's hard
            // deadline, the same instant its token carries. A launch that
            // names none is reaped at `created_at` plus the maximum session
            // lifetime (`ah_local_db::session_instance_deadline`).
            expires_at: spec.session_deadline_unix.map(ah_local_db::unix_to_lease_timestamp),
        };
        Ok((params, decision))
    }

    /// Durable-Execution-State-and-HA §2 **I1, ahead of the token**: commit
    /// the `creating` intent of `spec`'s instance lease and return its id,
    /// before the handler mints the bootstrap token that names it
    /// ([`VmSessionLauncher::reserve_instance_lease`]). `spec.bootstrap_jwt`
    /// is empty here; the lease id derives from the `jti` alone.
    ///
    /// The intent records the shard the later create op is fenced with, so
    /// [`Self::launch_via_outbox`] only adds the op. A reservation that is
    /// never launched stays `creating` with no substrate resource, which is
    /// the crash-after-intent case the reconciler resolves by tag; the handler
    /// releases it through [`VmSessionLauncher::teardown`] when it gives up.
    pub async fn reserve_lease(&self, spec: &VmLaunchSpec) -> Result<String, CloudLaunchError> {
        let identity = self.fencing_identity(Self::create_operation_id_for(spec)).await?;
        let (params, _) = self.intent_params(spec, Some(identity.shard_id.clone())).await?;
        LeaseStore::new(&self.pool).intend(&params).await?;
        info!(
            lease_id = %params.lease_id,
            orchestrator = %self.cloud_id(),
            "committed the `creating` instance lease before its bootstrap token (I1)"
        );
        Ok(params.lease_id)
    }

    /// Whether `lease_id` was reserved ahead of its launch
    /// ([`Self::reserve_lease`]): `false` when no lease row exists, `true`
    /// when it is `creating` with goal `running`. Any other row refuses the
    /// create ([`CloudLaunchError::LeaseNotCreatable`]): a reservation the
    /// handler (or a concurrent stop) already tore down must never get a
    /// substrate resource.
    async fn reserved_lease(&self, lease_id: &str) -> Result<bool, CloudLaunchError> {
        let Some(lease) = LeaseStore::new(&self.pool).get(lease_id).await? else {
            return Ok(false);
        };
        if lease.state == LeaseState::Creating && lease.desired == DesiredState::Running {
            return Ok(true);
        }
        Err(CloudLaunchError::LeaseNotCreatable {
            lease_id: lease_id.to_string(),
            state: lease.state.as_str().to_string(),
            desired: lease.desired.as_str().to_string(),
        })
    }

    /// **Production launch path (§5 / M4).** Resolve the launch's canonical
    /// fencing identity (ensures the shard row, reads its current epoch, mints a
    /// stable `operation_id` from the bootstrap JTI), then commit the `creating`
    /// lease intent + the create `operations` row in ONE transaction via
    /// [`Self::intend_via_outbox`] and **return**. The provider create is NOT
    /// done here — the [`crate::agent::operations_worker`] performs it when it
    /// claims the op (only while the shard epoch is still current), with the
    /// stable provider idempotency token. The REST handler awaits enrollment via
    /// the presence registry; the VM enrolls after the worker creates it.
    pub async fn launch_via_outbox(&self, spec: &VmLaunchSpec) -> Result<String, CloudLaunchError> {
        let op_id = Self::create_operation_id_for(spec);
        let identity = self.fencing_identity(op_id).await?;
        self.intend_via_outbox(spec, &identity).await
    }

    /// **Production teardown path (§5 step 5 / M4).** Flip the lease goal to
    /// `terminated` (step 4) and enqueue a `delete` `operations` row carrying
    /// the canonical identity tuple. The operations worker performs the provider
    /// delete, confirms the resource is gone via a fresh inventory `list`, and
    /// only then marks the lease terminal (**I3**) — so a stale-owner delete is
    /// fenced and the terminal transition never happens before the resource is
    /// confirmed gone.
    pub async fn teardown_via_outbox(
        &self,
        handle: &CloudLaunchHandle,
    ) -> Result<String, CloudLaunchError> {
        // (4) flip the goal to terminated FIRST, so the durable record reflects
        //     the teardown intent before the external delete is attempted.
        let store = LeaseStore::new(&self.pool);
        store.mark_desired_terminated(&handle.lease_id).await?;

        // (5) enqueue the delete op; the worker performs delete → confirm-gone
        //     → mark_terminated (I3).
        let op_id = format!("op-delete-{}", handle.lease_id);
        let identity = self.fencing_identity(op_id.clone()).await?;
        let op = EnqueueOp {
            identity,
            lease_id: Some(handle.lease_id.clone()),
            op_type: "delete".to_string(),
            payload: None,
        };
        let ops = OperationsStore::new(&self.pool);
        ops.enqueue(&op).await.map_err(|e| match e {
            ah_local_db::OpError::Db(e) => CloudLaunchError::Lease(ah_local_db::LeaseError::Db(e)),
            other => CloudLaunchError::Substrate(ah_vm::VmError::Other(other.to_string())),
        })?;
        // M10: the per-session credential (the bootstrap JWT delivered to the
        // placed VM + any in-guest credential files) is destroyed when the VM
        // is reaped by the delete op above. Record that destruction durably so
        // the teardown half of the per-session-credential lifecycle is
        // observable in the audit log.
        session_isolation::record_credential_teardown(
            &self.pool,
            &handle.lease_id,
            &self.identity.org_id,
        )
        .await;
        info!(
            lease_id = %handle.lease_id,
            operation_id = %op_id,
            "M4: enqueued delete op; worker will delete → confirm-gone → mark terminal (I3)"
        );
        Ok(op_id)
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
    /// 5. The instance is deleted; a follow-up `list_vms` must confirm the
    ///    resource is gone before [`LeaseStore::mark_terminated`] moves
    ///    `state` terminal (**I3**). If the resource is still listed, the
    ///    lease is left untouched and [`CloudLaunchError::StillPresent`] is
    ///    returned so the reconciler retries.
    ///
    /// On an AWS adapter that mints contract sessions the delete is the
    /// run's ledger teardown, as the operations worker's delete makes it
    /// (`specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ5 L1, "The
    /// ledger"; [`crate::agent::operations_worker::aws_run_teardown`]): every
    /// instance and image the run's ledger holds open is removed and closed
    /// there, under the launch's own session, not only the lease's instance.
    /// Once the lease is terminal the run's teardown is verified
    /// ([`ah_cloud_vm::aws::AwsEc2Orchestrator::verify_run_teardown`]: the
    /// run's security group deleted, then every kind described by the run
    /// tag) and the report is returned, so the session's end status carries
    /// it; an unverified report (logged as an error by the verification)
    /// never turns the instance's teardown into a failure. Every other substrate, and the
    /// legacy AWS chain, deletes the lease's instance with
    /// [`VmOrchestrator::delete_vm`] as before and returns no report.
    pub async fn teardown(
        &self,
        handle: &CloudLaunchHandle,
    ) -> Result<Option<ah_cloud_vm::aws_teardown::TeardownReport>, CloudLaunchError> {
        self.teardown_with_policy(handle, ah_cloud_vm::aws_teardown::TeardownPolicy::default())
            .await
    }

    /// [`Self::teardown`] with the teardown verification's retry `policy`
    /// (tests shorten its backoff).
    pub async fn teardown_with_policy(
        &self,
        handle: &CloudLaunchHandle,
        policy: ah_cloud_vm::aws_teardown::TeardownPolicy,
    ) -> Result<Option<ah_cloud_vm::aws_teardown::TeardownReport>, CloudLaunchError> {
        let store = LeaseStore::new(&self.pool);

        // ---- (4) flip the goal to terminated. ----
        store.mark_desired_terminated(&handle.lease_id).await?;
        // The session the launch's STS session was named after: the
        // teardown runs under the launch's own session (AWC-AREQ2).
        let session_id = store.get(&handle.lease_id).await?.and_then(|lease| lease.session_id);

        // ---- (5) issue the delete, then CONFIRM gone via inventory. ----
        // `force=true`: the session VM may still be running when the
        // agent run completes. The blocking substrate calls run on a
        // blocking thread, matching the create path above.
        let orchestrator = self.orchestrator.clone();
        let vm_id = handle.vm_id.clone();
        let lease_id = handle.lease_id.clone();
        let teardown_session = session_id.clone();
        let confirmed_gone =
            tokio::task::spawn_blocking(move || -> Result<bool, ah_vm::VmError> {
                let aws_launch = crate::agent::operations_worker::aws_run_teardown(
                    orchestrator.as_ref(),
                    &lease_id,
                    session_id.as_deref(),
                    &vm_id,
                )?;
                let confirming: &dyn CloudOrchestrator = match &aws_launch {
                    Some(aws) => aws,
                    None => {
                        orchestrator.delete_vm(&vm_id, true)?;
                        orchestrator.as_ref()
                    }
                };
                // I3: only a fresh inventory that no longer shows the resource
                // is proof it is gone. We never optimistically trust delete's
                // return value.
                let listed = confirming.list_vms()?;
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
        // M10: per-session credentials destroyed with the reaped VM — record it.
        session_isolation::record_credential_teardown(
            &self.pool,
            &handle.lease_id,
            &self.identity.org_id,
        )
        .await;
        info!(
            lease_id = %handle.lease_id,
            vm_id = %handle.vm_id,
            "M2: lease terminal after delete + list confirmed absence (I3)"
        );

        // AWC-AREQ5 L1: the run's teardown is finished and proven after the
        // instance's termination, which is recorded above as it is; what
        // remains is reported apart from it.
        let orchestrator = self.orchestrator.clone();
        let lease_id = handle.lease_id.clone();
        let report = tokio::task::spawn_blocking(move || {
            crate::agent::operations_worker::aws_teardown_report(
                orchestrator.as_ref(),
                &lease_id,
                teardown_session.as_deref(),
                &policy,
            )
        })
        .await
        .unwrap_or_else(|e| {
            tracing::error!(
                lease_id = %handle.lease_id,
                error = %e,
                "the run's teardown verification did not finish"
            );
            None
        });
        // `verify_run_teardown` logs the report itself (an unverified one as
        // an error).
        Ok(report)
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

struct AsyncSafeCloudOrchestratorDrop {
    inner: Option<Box<dyn CloudOrchestrator + Send + Sync>>,
}

impl AsyncSafeCloudOrchestratorDrop {
    fn new(inner: Box<dyn CloudOrchestrator + Send + Sync>) -> Self {
        Self { inner: Some(inner) }
    }

    fn inner(&self) -> &(dyn CloudOrchestrator + Send + Sync) {
        self.inner.as_deref().expect("cloud orchestrator accessed after drop")
    }
}

impl Drop for AsyncSafeCloudOrchestratorDrop {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let mut inner = ManuallyDrop::new(inner);
        let thread = std::thread::Builder::new().name("ah-cloud-orchestrator-drop".to_string());
        match thread.spawn(move || {
            // SAFETY: `inner` is moved into this helper thread exactly once so
            // provider clients with blocking runtime internals are not dropped
            // from a Tokio worker. If spawning fails, the `ManuallyDrop`
            // wrapper prevents a synchronous drop on the caller thread.
            unsafe {
                ManuallyDrop::drop(&mut inner);
            }
        }) {
            Ok(handle) => {
                if handle.join().is_err() {
                    tracing::warn!(
                        "cloud orchestrator panicked while dropping on async-safe helper thread"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to spawn async-safe cloud orchestrator drop helper; leaking orchestrator"
                );
            }
        }
    }
}

impl VmOrchestrator for AsyncSafeCloudOrchestratorDrop {
    fn id(&self) -> &'static str {
        self.inner().id()
    }

    fn name(&self) -> &'static str {
        self.inner().name()
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        self.inner().supported_platforms()
    }

    fn is_available(&self) -> bool {
        self.inner().is_available()
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        self.inner().list_images()
    }

    fn import_image(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        self.inner().import_image(source, alias)
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        self.inner().delete_image(image)
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        self.inner().create_vm(opts)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.inner().start_vm(vm)
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.inner().stop_vm(vm, force)
    }

    fn stop_vm_with_timeout(
        &self,
        vm: &VmId,
        force: bool,
        graceful_timeout: Option<Duration>,
    ) -> Result<(), VmError> {
        self.inner().stop_vm_with_timeout(vm, force, graceful_timeout)
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.inner().delete_vm(vm, force)
    }

    fn collect_diagnostics(&self, vm: &VmId, dest_dir: &Path) -> Result<Option<PathBuf>, VmError> {
        self.inner().collect_diagnostics(vm, dest_dir)
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        self.inner().get_vm(vm)
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.inner().list_vms()
    }

    fn vm_image(&self, vm: &VmId) -> Result<Option<String>, VmError> {
        self.inner().vm_image(vm)
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        self.inner().exec(vm, cmd, opts)
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        self.inner().copy_to_vm(vm, host_path, guest_path)
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        self.inner().copy_from_vm(vm, guest_path, host_path)
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        self.inner().ssh_endpoint(vm)
    }

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        self.inner().snapshot(vm, name)
    }

    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        self.inner().restore_snapshot(vm, snapshot)
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        self.inner().list_snapshots(vm)
    }

    fn provision_baseline(&self, source_image: Option<&str>) -> Result<(), VmError> {
        self.inner().provision_baseline(source_image)
    }

    fn revert_to_baseline(
        &self,
        baseline_name: &str,
        create_opts: &VmCreateOptions,
    ) -> Result<VmId, VmError> {
        self.inner().revert_to_baseline(baseline_name, create_opts)
    }

    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        self.inner().finalize_as_image(vm, image_name)
    }

    fn suspend_to_image(&self, base_image: &str, suspended_image: &str) -> Result<String, VmError> {
        self.inner().suspend_to_image(base_image, suspended_image)
    }

    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        self.inner().image_digest(image)
    }

    fn tag_image(&self, image: &str, tag: &str) -> Result<(), VmError> {
        self.inner().tag_image(image, tag)
    }

    fn image_created_at(&self, image: &str) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
        self.inner().image_created_at(image)
    }

    fn image_size(&self, image: &str) -> Result<VmImageSize, VmError> {
        self.inner().image_size(image)
    }
}

impl CloudOrchestrator for AsyncSafeCloudOrchestratorDrop {
    fn cloud_id(&self) -> &'static str {
        self.inner().cloud_id()
    }

    fn as_aws_ec2(&self) -> Option<&ah_cloud_vm::aws::AwsEc2Orchestrator> {
        self.inner().as_aws_ec2()
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        self.inner().create_vm_with_bootstrap(opts, bootstrap, tags)
    }

    fn create_vm_with_idempotency(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        self.inner()
            .create_vm_with_idempotency(opts, bootstrap, tags, idempotency_token)
    }

    fn create_vm_with_user_data(
        &self,
        opts: &VmCreateOptions,
        launch: &ah_cloud_vm::UserDataLaunch,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
        self.inner().create_vm_with_user_data(opts, launch, tags, idempotency_token)
    }

    fn idempotency_capability(&self, op: OpKind) -> IdempotencyCapability {
        self.inner().idempotency_capability(op)
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        self.inner().list_tagged(filter)
    }

    fn list_regions(&self) -> Result<Vec<String>, VmError> {
        self.inner().list_regions()
    }

    fn describe_quota(&self) -> Result<serde_json::Value, VmError> {
        self.inner().describe_quota()
    }

    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        self.inner().delete_image_in_region(image, region)
    }

    fn upload_image(&self, local_path: &Path, name: &str) -> Result<String, VmError> {
        self.inner().upload_image(local_path, name)
    }

    fn build_image(&self, req: &BuildImageRequest) -> Result<BuildImageOutcome, VmError> {
        self.inner().build_image(req)
    }
}

pub fn async_safe_cloud_orchestrator<T>(orchestrator: T) -> Arc<dyn CloudOrchestrator>
where
    T: CloudOrchestrator + Send + Sync + 'static,
{
    Arc::new(AsyncSafeCloudOrchestratorDrop::new(Box::new(orchestrator)))
}

/// The Nomad HTTP API address `nomad-job` targets when `NOMAD_ADDR` is not
/// set: the local agent's default
/// (<https://developer.hashicorp.com/nomad/docs/commands#nomad_addr>).
pub(crate) const NOMAD_DEFAULT_ADDR: &str = "http://127.0.0.1:4646";

/// Whether the cloud orchestrator `id` resolves (in
/// [`resolve_cloud_orchestrator`]) to a built-in default endpoint rather than
/// one the deployment configured.
///
/// Every other cloud orchestrator needs explicit configuration to resolve at
/// all (credentials, a project, or `KUBE_API_SERVER` / the in-cluster
/// `KUBERNETES_SERVICE_HOST` for `kube-pod` and `kubevirt`), so resolving one
/// means somebody set it up. `nomad-job` alone resolves with no configuration:
/// with `NOMAD_ADDR` unset (or blank) it targets the local agent's default
/// address, so a launch on a host that runs a local agent needs no setup. That
/// resolution says nothing about whether this host runs Nomad, so the
/// periodic reconciler inventories such an orchestrator only once a lease has
/// named it (`specs/Durable-Execution-State-and-HA.md` §3).
pub fn cloud_orchestrator_endpoint_is_default(id: &str) -> bool {
    match id {
        "nomad-job" => configured_nomad_addr().is_none(),
        _ => false,
    }
}

/// `NOMAD_ADDR`, unless it is unset, blank, or not valid Unicode — each of
/// which leaves `nomad-job` on [`NOMAD_DEFAULT_ADDR`]. The Nomad CLI and API
/// client likewise treat an empty `NOMAD_ADDR` as unset. Every place that
/// builds a `nomad-job` orchestrator reads the address through this, so a
/// launch and the reconciler always target the same agent.
pub(crate) fn configured_nomad_addr() -> Option<String> {
    std::env::var("NOMAD_ADDR").ok().filter(|addr| !addr.trim().is_empty())
}

/// The AWS adapter's configuration: the `[cloud.aws]` launch parameters from
/// the host's own configuration layers (system, user, environment; never a
/// workspace's, since they decide what a launch costs and where it runs), and
/// `AWS_EC2_ENDPOINT`, which points the adapter at a mock EC2 (Moto in the
/// SC15 mock-cloud lane; unset in production, where the regional endpoint is
/// computed from the region). A `[cloud.aws]` that does not parse is an
/// error naming the key, never a launch with a parameter silently dropped.
pub fn aws_ec2_config_from_host() -> anyhow::Result<ah_cloud_vm::aws::AwsEc2Config> {
    let host = crate::config::load_host_config()
        .map(|c| c.resolved_json)
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "host configuration did not load; [cloud.aws] reads as unset");
            serde_json::Value::Null
        });
    aws_ec2_config_from(
        host.pointer("/cloud/aws").unwrap_or(&serde_json::Value::Null),
        std::env::var("AWS_EC2_ENDPOINT").ok(),
    )
}

/// [`aws_ec2_config_from_host`] over an explicit `[cloud.aws]` table and
/// endpoint override.
pub fn aws_ec2_config_from(
    table: &serde_json::Value,
    endpoint: Option<String>,
) -> anyhow::Result<ah_cloud_vm::aws::AwsEc2Config> {
    let launch = ah_cloud_vm::aws::AwsLaunchOptions::from_config_table(table)
        .map_err(|e| anyhow::anyhow!("invalid AWS launch configuration: {e}"))?;
    // `[cloud.aws.credential]`: which credential source mints the launch's
    // session (AWC-AREQ2). Absent, the vault decides
    // (`CredentialSelection::ContractDefault`, see `aws_ec2_orchestrator`).
    let credential = ah_cloud_vm::aws_session::AwsCredentialConfig::from_config_table(
        table.get("credential").unwrap_or(&serde_json::Value::Null),
    )
    .map_err(|e| anyhow::anyhow!("invalid AWS credential configuration: {e}"))?;
    // `[cloud.aws.limits]`: the limits `ah` enforces itself (AWC-AREQ5 L5),
    // `limits.max_deadline` among them.
    let limits = ah_cloud_vm::aws_tags::AwsLimits::from_config_table(
        table.get("limits").unwrap_or(&serde_json::Value::Null),
    )
    .map_err(|e| anyhow::anyhow!("invalid AWS limits configuration: {e}"))?;
    // `[cloud.aws.network]`: what a contract launch's per-run security group
    // admits (`ingress`).
    let network = ah_cloud_vm::aws_launch_contract::AwsNetwork::from_config_table(
        table.get("network").unwrap_or(&serde_json::Value::Null),
    )
    .map_err(|e| anyhow::anyhow!("invalid AWS network configuration: {e}"))?;
    // `[cloud.aws.reaper]`, `.budget`, `.boundary`, `.doctor`: what the
    // doctor checks the account against (read here so a malformed table
    // fails like the others), and `doctor.max_age` for the launch gate.
    let doctor = ah_cloud_vm::aws_doctor::DoctorParameters::from_config_table(table)
        .map_err(|e| anyhow::anyhow!("invalid AWS doctor configuration: {e}"))?;
    let endpoint_override = endpoint.filter(|ep| !ep.trim().is_empty());
    // The doctor's launch gate (AWC-AREQ6) applies to every real launch: one
    // to AWS's own EC2 endpoint. An endpoint override is a mock-cloud lane or
    // a test, never an account, and is not gated.
    let launch_gate =
        endpoint_override.is_none().then(|| ah_cloud_vm::aws_doctor_gate::LaunchGate {
            dir: ah_cloud_vm::aws_doctor_gate::default_doctor_dir(),
            max_age: doctor.max_age,
            config_fingerprint: aws_config_fingerprint(table),
            require_live: true,
        });
    Ok(ah_cloud_vm::aws::AwsEc2Config {
        endpoint_override,
        launch,
        credential,
        limits,
        network,
        launch_gate,
        ..ah_cloud_vm::aws::AwsEc2Config::default()
    })
}

/// The fingerprint of a host's `[cloud.aws]` table: the SHA-256 of its JSON
/// text. The doctor stores it with its result, and the launch gate refuses a
/// result taken for another configuration (`config-changed`).
pub fn aws_config_fingerprint(table: &serde_json::Value) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(table.to_string().as_bytes()))
}

/// Build the AWS adapter for `config`: the configured credential source
/// mints the launch's session. The two vault sources (`vault-static-key`,
/// `roles-anywhere`) read the `aws-provisioner` credential from this
/// device's vault, which must unlock without a prompt (the passphrase
/// environment variable, the systemd credential or the OS keystore): a launch
/// has no terminal to ask.
///
/// With no `[cloud.aws.credential]` table the compatibility rule of
/// `credential.source` applies (the manager's decision of 2026-11-27,
/// `specs/Cloud-VM-AWS-Account-Contract.md` "Configuration"): when the vault
/// may hold a credential of kind `aws-provisioner` (it holds a service
/// credential under the `aws` service, whatever its name), the vault must
/// unlock as above and the adapter finds the credential by its kind
/// (`ah_cloud_vm::aws_provisioner::find_provisioner_credential`): the
/// contract's default `vault-static-key` with the only one, an error naming
/// them with several, the legacy chain with none. Only when the vault holds
/// no such credential (or this device has no vault) does the legacy chain run
/// without unlocking, logged as `legacy-ambient (not contract-conformant)`.
pub fn aws_ec2_orchestrator(
    config: ah_cloud_vm::aws::AwsEc2Config,
) -> anyhow::Result<ah_cloud_vm::aws::AwsEc2Orchestrator> {
    use ah_cloud_vm::aws::{AwsEc2Orchestrator, AwsEnvironment};
    use ah_cloud_vm::aws_session::{AwsCredentialSource, CredentialSelection};

    let selection = config.credential.selection;
    let needs_vault = matches!(
        selection,
        CredentialSelection::Session(
            AwsCredentialSource::VaultStaticKey | AwsCredentialSource::RolesAnywhere
        )
    );
    let contract_default = selection == CredentialSelection::ContractDefault;
    let without_vault = |config| {
        AwsEc2Orchestrator::from_credential_config(AwsEnvironment::from_process(), config, None)
            .map_err(|e| anyhow::anyhow!("{e}"))
    };
    if !needs_vault && !contract_default {
        return without_vault(config);
    }
    let dir = match crate::config::load_host_config().and_then(|host| {
        let credentials = crate::credentials::commands::credentials_config_for(&host)?;
        credentials
            .storage_dir()
            .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))
    }) {
        Ok(dir) => dir,
        Err(err) if contract_default => {
            // No table and no vault this process can locate: nothing can
            // hold the credential, so the labelled legacy chain runs.
            tracing::warn!(error = %err, "no vault located for the AWS credential source");
            return without_vault(config);
        }
        Err(err) => return Err(err),
    };
    let mut vault = ah_vault::Vault::open(&dir);
    if contract_default {
        // Read from the object ids, so a locked vault answers too: a vault
        // that may hold the credential must then unlock, never be bypassed.
        // The kind is sealed, so the adapter decides by kind once unlocked.
        let holds = vault.is_initialized()
            && ah_cloud_vm::aws_provisioner::vault_may_hold_provisioner_credential(&vault)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        if !holds {
            return without_vault(config);
        }
    } else if !vault.is_initialized() {
        anyhow::bail!(
            "credential.source `{}` reads the aws-provisioner credential from the vault, and \
             this device has none (run `ah login`, then `ah credentials aws add`)",
            match selection {
                CredentialSelection::Session(s) => s.as_str(),
                CredentialSelection::Legacy(_) | CredentialSelection::ContractDefault => "legacy",
            }
        );
    }
    let unlocked = crate::credentials::vault_unlock::try_unlock_vault(
        &mut vault,
        None,
        crate::credentials::vault_unlock::PromptPolicy::Never,
    )?;
    if unlocked.is_none() {
        anyhow::bail!(
            "the vault holds the aws-provisioner credential and is locked, and a launch cannot \
             prompt: provide AH_VAULT_PASSPHRASE, the systemd credential or an OS keystore unlock \
             method"
        );
    }
    let store = std::sync::Arc::new(ah_cloud_vm::aws_provisioner::VaultProvisionerStore::new(
        vault,
    ));
    AwsEc2Orchestrator::from_credential_config(AwsEnvironment::from_process(), config, Some(store))
        .map_err(|e| anyhow::anyhow!("{e}"))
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
            let o = aws_ec2_orchestrator(aws_ec2_config_from_host()?)
                .map_err(|e| anyhow::anyhow!("AWS EC2 orchestrator failed to initialize: {e}"))?;
            async_safe_cloud_orchestrator(o)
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
            async_safe_cloud_orchestrator(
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
            async_safe_cloud_orchestrator(
                AzureVmOrchestrator::new(cfg).map_err(|e| anyhow::anyhow!(e))?,
            )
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
            async_safe_cloud_orchestrator(o)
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
            async_safe_cloud_orchestrator(o)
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
            async_safe_cloud_orchestrator(o)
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
            async_safe_cloud_orchestrator(o)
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
            async_safe_cloud_orchestrator(OpenStackOrchestrator::new(cfg))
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
            async_safe_cloud_orchestrator(KubernetesOrchestrator::new(cfg))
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
            async_safe_cloud_orchestrator(KubeVirtOrchestrator::new(cfg))
        }
        "nomad-job" => {
            use ah_cloud_vm::nomad::{NomadConfig, NomadOrchestrator};
            let addr = configured_nomad_addr().unwrap_or_else(|| NOMAD_DEFAULT_ADDR.to_string());
            let mut cfg = NomadConfig::new(addr);
            cfg.token = var("NOMAD_TOKEN").ok();
            cfg.datacenter = var("NOMAD_DC").unwrap_or_else(|_| "dc1".to_string());
            cfg.driver = var("NOMAD_DRIVER").unwrap_or_else(|_| "docker".to_string());
            async_safe_cloud_orchestrator(NomadOrchestrator::new(cfg))
        }
        other => anyhow::bail!("'{other}' is not a cloud orchestrator id"),
    };
    Ok(orch)
}

/// Resolves a cloud orchestrator id to its adapter.
pub type CloudOrchestratorResolver =
    Arc<dyn Fn(&str) -> anyhow::Result<Arc<dyn CloudOrchestrator>> + Send + Sync>;

/// The orchestrator ids whose guests call back over the public internet, so
/// their launches derive the guest's server and fleet URLs from
/// `cloud.public-address` and carry the derived server TLS pin
/// ([`crate::agent::cloud_callbacks`]). NSP9 brings the AWS adapter there; the
/// other public-cloud adapters join when their own adapter work does
/// (`specs/Cloud-VM-Adapters.md` § "The in-tree AWS EC2 adapter").
pub const PUBLIC_CALLBACK_ORCHESTRATOR_IDS: &[&str] = &["aws-ec2"];

/// Where a daemon cloud launcher's callback settings come from.
#[derive(Clone)]
enum CallbackSettingsSource {
    /// The host configuration, read per launch, with the fleet listener's
    /// certificate.
    Host(crate::agent::cloud_callbacks::ServerLeafCertificate),
    /// Fixed settings (tests and embedders that hold their own).
    Fixed(crate::agent::cloud_callbacks::CloudCallbackSettings),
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
    callbacks: CallbackSettingsSource,
    resolver: CloudOrchestratorResolver,
    /// **M7**: the deployment's multi-cloud placement fleet + budget signal.
    /// When non-empty, every per-launch [`CloudVmSessionLauncher`] is built via
    /// [`CloudVmSessionLauncher::with_placement`] so [`PlacementPolicy`] runs in
    /// production and the [`PlacementDecision`] reaches the durable lease attrs.
    /// Empty ⇒ the pre-M7 single-substrate path (placement disabled).
    fleet: PlacementFleetConfig,
}

impl DaemonCloudVmSessionLauncher {
    /// Build the daemon cloud launcher over a connection pool + identity,
    /// resolving the M7 placement fleet from the environment
    /// ([`PlacementFleetConfig::from_env`]). With no `AH_PLACEMENT_FLEET` set
    /// the fleet is empty and placement stays on the pre-M7 single-substrate
    /// path, so existing deployments are unaffected.
    pub fn new(pool: AnyPool, identity: LeaseIdentity) -> Arc<Self> {
        Self::with_fleet(pool, identity, PlacementFleetConfig::from_env())
    }

    /// **M7**: build the daemon cloud launcher with an explicit placement fleet.
    /// Used by callers/tests that supply the fleet directly rather than via the
    /// environment, so placement-through-the-launcher can be exercised
    /// deterministically.
    pub fn with_fleet(
        pool: AnyPool,
        identity: LeaseIdentity,
        fleet: PlacementFleetConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool,
            identity,
            fleet,
            callbacks: CallbackSettingsSource::Host(Default::default()),
            resolver: Arc::new(resolve_cloud_orchestrator),
        })
    }

    /// The daemon's launcher: placement fleet from the environment, callback
    /// settings from the host configuration, and the guests' server TLS pin
    /// derived from `server_leaf`, the certificate this process's fleet
    /// listener serves.
    pub fn with_server_leaf(
        pool: AnyPool,
        identity: LeaseIdentity,
        server_leaf: crate::agent::cloud_callbacks::ServerLeafCertificate,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool,
            identity,
            fleet: PlacementFleetConfig::from_env(),
            callbacks: CallbackSettingsSource::Host(server_leaf),
            resolver: Arc::new(resolve_cloud_orchestrator),
        })
    }

    /// A launcher with fixed callback settings and its own orchestrator
    /// resolver (no placement fleet), for callers that hold both.
    pub fn with_settings(
        pool: AnyPool,
        identity: LeaseIdentity,
        callbacks: crate::agent::cloud_callbacks::CloudCallbackSettings,
        resolver: CloudOrchestratorResolver,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool,
            identity,
            fleet: PlacementFleetConfig::default(),
            callbacks: CallbackSettingsSource::Fixed(callbacks),
            resolver,
        })
    }

    /// The callback settings for the next launch.
    fn callback_settings(&self) -> crate::agent::cloud_callbacks::CloudCallbackSettings {
        match &self.callbacks {
            CallbackSettingsSource::Host(leaf) => {
                crate::agent::cloud_callbacks::CloudCallbackSettings::from_host(leaf.clone())
            }
            CallbackSettingsSource::Fixed(settings) => settings.clone(),
        }
    }
}

impl DaemonCloudVmSessionLauncher {
    /// Build the per-launch [`CloudVmSessionLauncher`] for a spec by
    /// resolving the right cloud adapter from the environment. Shared by
    /// `launch` / `on_enrolled` / `teardown` so all three drive the SAME
    /// durable lease (the lease id is deterministic from the spec, and the
    /// pool is shared, so a fresh per-call launcher resolves the same row).
    async fn launcher_for(
        &self,
        spec: &VmLaunchSpec,
    ) -> Result<Arc<CloudVmSessionLauncher>, String> {
        if !is_cloud_orchestrator(&spec.vm_orchestrator) {
            return Err(format!(
                "DaemonCloudVmSessionLauncher: expected a cloud orchestrator id; got '{}'",
                spec.vm_orchestrator
            ));
        }
        let orchestrator_id = spec.vm_orchestrator.clone();
        let resolver = self.resolver.clone();
        let orchestrator = tokio::task::spawn_blocking(move || resolver(&orchestrator_id))
            .await
            .map_err(|e| format!("cloud orchestrator resolver task failed: {e}"))?
            .map_err(|e| {
                format!(
                    "resolving cloud orchestrator '{}': {e}",
                    spec.vm_orchestrator
                )
            })?;
        // M7: when the deployment configured a multi-cloud placement fleet,
        // build the per-launch launcher via `with_placement` so the
        // `PlacementPolicy` actually runs in production (the `compute_placement`
        // call inside `intend_via_outbox` returns `Some` and merges the
        // `PlacementDecision` into the durable lease attrs). This is the wiring
        // that closes the library-only gap: before M7's fleet config,
        // `with_placement` had ZERO production callers and `compute_placement`
        // always returned `Ok(None)`. With no fleet configured the launcher
        // stays on the pre-M7 single-substrate path.
        match self.fleet.inputs_for(spec, self.identity.region.as_deref()) {
            Some(inputs) => Ok(CloudVmSessionLauncher::with_placement(
                orchestrator,
                self.pool.clone(),
                self.identity.clone(),
                inputs,
            )),
            None => Ok(CloudVmSessionLauncher::new(
                orchestrator,
                self.pool.clone(),
                self.identity.clone(),
            )),
        }
    }
}

#[async_trait]
impl VmSessionLauncher for DaemonCloudVmSessionLauncher {
    /// A public-cloud launch first derives its guest's callback URLs and
    /// server TLS pin ([`crate::agent::cloud_callbacks::derive_cloud_callbacks`]);
    /// a launch it refuses never reaches the outbox, so nothing is created.
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        if PUBLIC_CALLBACK_ORCHESTRATOR_IDS.contains(&spec.vm_orchestrator.as_str()) {
            let derived = crate::agent::cloud_callbacks::derive_cloud_callbacks(
                spec,
                &self.callback_settings(),
            )?;
            info!(
                vm_id = %derived.vm_name,
                server_url = %derived.server_url,
                fleet_url = ?derived.fleet_url,
                "cloud launch: guest callbacks derived from the configured public address"
            );
            return self.launcher_for(&derived).await?.launch(&derived).await;
        }
        self.launcher_for(spec).await?.launch(spec).await
    }

    /// An orchestrator that cannot be resolved (no credentials, an unknown id)
    /// reserves nothing: the launch that follows fails on it exactly as it
    /// did before leases were reserved. Only a lease-store failure fails the
    /// reservation.
    async fn reserve_instance_lease(&self, spec: &VmLaunchSpec) -> Result<Option<String>, String> {
        let launcher = match self.launcher_for(spec).await {
            Ok(launcher) => launcher,
            Err(error) => {
                debug!(
                    vm_id = %spec.vm_name,
                    %error,
                    "no cloud launcher resolves for this launch; reserving no lease"
                );
                return Ok(None);
            }
        };
        VmSessionLauncher::reserve_instance_lease(launcher.as_ref(), spec).await
    }

    /// An orchestrator that cannot be resolved admits any deadline here: the
    /// launch that follows fails on it.
    async fn max_instance_deadline(&self, spec: &VmLaunchSpec) -> Option<std::time::Duration> {
        let launcher = self.launcher_for(spec).await.ok()?;
        VmSessionLauncher::max_instance_deadline(launcher.as_ref(), spec).await
    }

    async fn on_enrolled(
        &self,
        spec: &VmLaunchSpec,
        executor_id: Option<&str>,
    ) -> Result<(), String> {
        let launcher = self.launcher_for(spec).await?;
        VmSessionLauncher::on_enrolled(launcher.as_ref(), spec, executor_id).await
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let launcher = self.launcher_for(spec).await?;
        VmSessionLauncher::teardown(launcher.as_ref(), spec).await
    }
}

#[async_trait]
impl VmSessionLauncher for CloudVmSessionLauncher {
    /// The `VmSessionLauncher` hook performs the **enqueue** half of §5
    /// (M4): it commits the `creating` lease intent + the create
    /// `operations` row in one transaction and returns. The operations
    /// worker — not this method — performs the provider create (with the
    /// stable idempotency token, only while the shard epoch is current).
    /// The handler polls the presence registry for enrollment, exactly as
    /// for the Tart launcher; the VM enrolls after the worker creates it.
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        if !is_cloud_orchestrator(&spec.vm_orchestrator) {
            return Err(format!(
                "CloudVmSessionLauncher: expected a cloud orchestrator id in {CLOUD_ORCHESTRATOR_IDS:?}; \
                 got '{}'",
                spec.vm_orchestrator
            ));
        }
        self.launch_via_outbox(spec).await.map(|_| ()).map_err(|e| {
            format!(
                "cloud launch for orchestrator '{}' (vm '{}'): {e}",
                spec.vm_orchestrator, spec.vm_name
            )
        })
    }

    /// §2 I1 ahead of the token: commit the session's `creating` lease and
    /// name it, so the bootstrap token carries it
    /// ([`CloudVmSessionLauncher::reserve_lease`]).
    async fn reserve_instance_lease(&self, spec: &VmLaunchSpec) -> Result<Option<String>, String> {
        if !is_cloud_orchestrator(&spec.vm_orchestrator) {
            return Err(format!(
                "CloudVmSessionLauncher: expected a cloud orchestrator id in {CLOUD_ORCHESTRATOR_IDS:?}; \
                 got '{}'",
                spec.vm_orchestrator
            ));
        }
        self.reserve_lease(spec).await.map(Some).map_err(|e| {
            format!(
                "cloud lease intent for orchestrator '{}' (vm '{}'): {e}",
                spec.vm_orchestrator, spec.vm_name
            )
        })
    }

    /// An AWS adapter that mints contract sessions admits no deadline later
    /// than the request plus its `limits.max_deadline` (AWC-AREQ5 L5), so the
    /// handler clamps the session's deadline to that before the lease and the
    /// token are recorded. Every other orchestrator, and an AWS adapter on the
    /// legacy chain, has no such limit.
    async fn max_instance_deadline(&self, spec: &VmLaunchSpec) -> Option<std::time::Duration> {
        let _ = spec;
        self.orchestrator
            .as_aws_ec2()
            .filter(|aws| aws.mints_sessions())
            .map(ah_cloud_vm::aws::AwsEc2Orchestrator::max_deadline)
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

    /// §5 steps 4–5 (M4 outbox): flip the lease goal to `terminated` and
    /// enqueue a `delete` operations row. The operations worker performs
    /// the provider delete, confirms the resource is gone via inventory,
    /// and only then marks the lease terminal (**I3**). Reconstructs the
    /// handle from the durable store; a launch that never intended a lease
    /// is a no-op.
    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let handle = match self.handle_for_spec(spec).await {
            Ok(Some(h)) => h,
            // No lease row at all (the launch never reached `intend()`):
            // nothing to record or delete.
            Ok(None) => return Ok(()),
            Err(e) => return Err(format!("cloud teardown (vm '{}'): {e}", spec.vm_name)),
        };
        self.teardown_via_outbox(&handle)
            .await
            .map(|_| ())
            .map_err(|e| format!("cloud teardown (vm '{}'): {e}", spec.vm_name))
    }
}
