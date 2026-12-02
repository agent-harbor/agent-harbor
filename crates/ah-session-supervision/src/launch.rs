// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launch coordination across the durable obligation ledger and activation
//! store. This is the canonical path that makes complete payload pinning a
//! precondition of allocation rather than a caller convention.

use std::future::Future;

use ah_activation_store::{ActivationStore, PinnedPayloadReceipt};
use ah_local_db::{
    ActivationPayloadIdentity, AllocatedStart, ExecutionIdentity, LaunchFence,
    NewSessionObligation, SessionObligation, SessionObligationStore, StartEffects, StartPhase,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Process-local bearer handoff from an admitted parent launcher to the exact
/// child entrypoint that performs its final spawn or exec.
pub const MANAGED_LAUNCH_DELEGATION_ENV: &str = "AH_MANAGED_LAUNCH_DELEGATION";

/// Opaque proof that immutable launch intent was committed and every runtime
/// payload named by that intent has a matching durable live reference.
///
/// The fields are deliberately private and the type has no serde traits or
/// unchecked constructor. Production adapters can only obtain it from
/// [`ManagedLaunchCoordinator::admit_launch`].
pub struct ManagedLaunchCapability {
    admission: NewSessionObligation,
    payload_receipt: Option<PinnedPayloadReceipt>,
}

impl ManagedLaunchCapability {
    pub fn session_id(&self) -> &str {
        &self.admission.session_id
    }

    pub fn capsule_revision(&self) -> &str {
        &self.admission.launch_capsule.revision
    }

    pub fn admission(&self) -> &NewSessionObligation {
        &self.admission
    }
}

/// Secret-free final launch values produced after workspace/substrate
/// preparation but before spawning the third-party process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedLaunchAttestation {
    pub executable_identity: String,
    pub working_directory: String,
    pub arguments: Vec<String>,
    pub activation_payloads: Vec<ActivationPayloadIdentity>,
}

/// Opaque capability whose prepared launch was checked against the immutable
/// capsule. Only this type may enter the coordinator's spawn state machine.
pub struct AttestedManagedLaunch {
    capability: ManagedLaunchCapability,
    launch_fence: Option<LaunchFence>,
}

/// Opaque durable spawn authorization supplied only after the one-shot launch
/// fence has been consumed. Adapters may inspect the deterministic effect and
/// allocation identities, but cannot manufacture another authorization.
pub struct AuthorizedManagedSpawn {
    spawn_effect_id: String,
    allocation: AllocatedStart,
    execution_epoch: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DelegatedLaunchWire {
    version: u32,
    session_id: String,
    launch_fence_nonce: String,
    execution_epoch: u64,
    spawn_effect_id: String,
}

/// Validated delegated child authority. It can only be produced by matching a
/// bearer token to an outstanding consumed fence in the obligation ledger.
pub struct DelegatedManagedLaunch {
    session_id: String,
    spawn_effect_id: String,
}

impl DelegatedManagedLaunch {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn spawn_effect_id(&self) -> &str {
        &self.spawn_effect_id
    }

    /// Run the final child spawn/exec under the already-consumed parent fence.
    /// No second obligation, allocation, or fence may be introduced by the
    /// delegated entrypoint.
    pub async fn run<T, F, Fut>(self, spawn: F) -> Result<T>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        spawn(self.spawn_effect_id).await
    }
}

impl AuthorizedManagedSpawn {
    pub fn spawn_effect_id(&self) -> &str {
        &self.spawn_effect_id
    }

    pub fn allocation(&self) -> &AllocatedStart {
        &self.allocation
    }

    /// The execution epoch of the consumed launch fence: the epoch the spawned
    /// runner reports its heartbeats and end record under (Agent Session
    /// Supervision §3.3), handed to it as `--execution-epoch`.
    pub fn execution_epoch(&self) -> u64 {
        self.execution_epoch
    }
}

/// Coordinates persisted launch admission, immutable payload resolution, and
/// the write-ahead managed-start state machine.
pub struct ManagedLaunchCoordinator<'a> {
    obligations: &'a SessionObligationStore,
    activations: Option<&'a ActivationStore>,
}

impl<'a> ManagedLaunchCoordinator<'a> {
    pub fn new(obligations: &'a SessionObligationStore, activations: &'a ActivationStore) -> Self {
        Self {
            obligations,
            activations: Some(activations),
        }
    }

    /// Construct the coordinator for an explicit development/source runtime.
    /// Installed capsules presented here still fail closed during admission.
    pub fn for_development(obligations: &'a SessionObligationStore) -> Self {
        Self {
            obligations,
            activations: None,
        }
    }

    /// Validate a delegated child token before that child creates any external
    /// resource. Tokens are accepted only for the named session's exact,
    /// consumed, unresolved launch fence.
    pub async fn adopt_delegated_launch(
        &self,
        expected_session_id: &str,
        encoded: &str,
    ) -> Result<DelegatedManagedLaunch> {
        let wire: DelegatedLaunchWire =
            serde_json::from_str(encoded).context("decode delegated managed launch token")?;
        if wire.version != 1 || wire.session_id != expected_session_id {
            anyhow::bail!("delegated managed launch token targets a different session or version");
        }
        self.obligations
            .claim_delegated_launch(
                expected_session_id,
                &wire.launch_fence_nonce,
                wire.execution_epoch,
                &wire.spawn_effect_id,
            )
            .await
            .context("validate delegated managed launch against durable fence")?;
        Ok(DelegatedManagedLaunch {
            session_id: wire.session_id,
            spawn_effect_id: wire.spawn_effect_id,
        })
    }

    /// Pin exactly the payload identities admitted in the persisted capsule.
    /// The caller's resolved list is compared as a set before any filesystem
    /// mutation, closing omission and substitution races.
    pub async fn pin_persisted_payloads(
        &self,
        session_id: &str,
        resolved_payloads: &[ActivationPayloadIdentity],
    ) -> Result<PinnedPayloadReceipt> {
        let activations =
            self.activations.context("installed managed launch has no activation store")?;
        self.obligations
            .pin_persisted_payloads(activations, session_id, resolved_payloads)
            .await
            .context("validate and pin persisted activation payload plan")
    }

    /// Commit immutable intent and payload pins, returning the sole capability
    /// accepted by the production allocation/spawn adapter.
    pub async fn admit_launch(
        &self,
        admission: NewSessionObligation,
        resolved_payloads: &[ActivationPayloadIdentity],
    ) -> Result<ManagedLaunchCapability> {
        self.obligations
            .admit_start(&admission)
            .await
            .context("persist managed launch admission")?;
        self.pin_admitted_payloads(admission, resolved_payloads).await
    }

    /// Commit the obligation of a launch that allocates its own workspace
    /// *before* that allocation (SS-1; section 3.1, rule 7).
    ///
    /// `provisional` carries the branch the workspace will be created as, the
    /// launch's identity and runtime payload, and a provisional capsule
    /// ([`crate::capsule_is_provisional`]) whose working directory is the
    /// directory the workspace is derived from. Nothing is pinned and nothing
    /// is allocated here; the call is idempotent for the same admission.
    /// [`Self::admit_bound_launch`] later replaces the capsule.
    pub async fn admit_workspace_intent(
        &self,
        provisional: &NewSessionObligation,
    ) -> Result<SessionObligation> {
        if !crate::capsule_is_provisional(&provisional.launch_capsule)
            || provisional.branch_id.is_none()
            || provisional.owner_id != provisional.branch_id
        {
            anyhow::bail!(
                "a workspace intent is a provisional capsule that names the branch it will own"
            );
        }
        self.obligations
            .admit_start(provisional)
            .await
            .context("persist workspace intent before allocation")
    }

    /// [`Self::admit_launch`] for a launch whose obligation was committed
    /// earlier by [`Self::admit_workspace_intent`]: the final admission (the
    /// same obligation, the capsule naming the realized workspace) replaces
    /// the provisional capsule `provisional_revision` by compare-and-swap, and
    /// the payloads are then pinned exactly as for any other launch.
    pub async fn admit_bound_launch(
        &self,
        provisional_revision: &str,
        admission: NewSessionObligation,
        resolved_payloads: &[ActivationPayloadIdentity],
    ) -> Result<ManagedLaunchCapability> {
        if crate::capsule_is_provisional(&admission.launch_capsule) {
            anyhow::bail!("the final launch capsule of a bound workspace cannot be provisional");
        }
        self.obligations
            .bind_launch_capsule(provisional_revision, &admission)
            .await
            .context("bind the workspace to its launch capsule")?;
        self.pin_admitted_payloads(admission, resolved_payloads).await
    }

    async fn pin_admitted_payloads(
        &self,
        admission: NewSessionObligation,
        resolved_payloads: &[ActivationPayloadIdentity],
    ) -> Result<ManagedLaunchCapability> {
        let payload_receipt = match &admission.launch_capsule.runtime_payload {
            ah_local_db::RuntimePayloadClassification::InstalledManaged => {
                Some(self.pin_persisted_payloads(&admission.session_id, resolved_payloads).await?)
            }
            ah_local_db::RuntimePayloadClassification::DevelopmentSource { .. } => {
                if !resolved_payloads.is_empty() {
                    anyhow::bail!(
                        "development/source launch cannot resolve activation payload pins"
                    );
                }
                None
            }
        };
        Ok(ManagedLaunchCapability {
            admission,
            payload_receipt,
        })
    }

    /// Commit the ledger's open-and-pinned one-shot allocation fence before
    /// executing the external callback outside any database transaction. Then
    /// acknowledge the returned stable identity. Callback failure leaves the
    /// consumed fence ambiguous and blocks retries until independently
    /// reconciled; a previously acknowledged allocation returns `None` without
    /// repeating the callback. Adapters pass the capability just admitted.
    pub async fn authorize_first_allocation<T, F, Fut>(
        &self,
        capability: &ManagedLaunchCapability,
        allocate: F,
    ) -> Result<Option<T>>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<(AllocatedStart, T)>>,
    {
        let (_, output) = self
            .obligations
            .authorize_first_allocation(
                &capability.admission,
                capability.payload_receipt.as_ref(),
                |effect_id| async move {
                    allocate(effect_id)
                        .await
                        .map_err(|error| ah_local_db::Error::generic(error.to_string()))
                },
            )
            .await
            .context("authorize and persist first managed allocation")?;
        Ok(output)
    }

    /// The production admission sequence of a launch whose only substrate is a
    /// local process: commit the immutable capsule and pin its payloads
    /// ([`Self::admit_launch`]), commit the one-shot allocation fence and the
    /// `allocated` phase ([`Self::authorize_first_allocation`]; a local process
    /// has no external allocation, so the effect only names the execution and
    /// the executor), then attest the independently prepared command against
    /// the committed capsule ([`Self::attest_prepared_launch`]). Every failure
    /// precedes the spawn, so nothing was started.
    pub async fn admit_local_launch(
        &self,
        admission: NewSessionObligation,
        resolved_payloads: &[ActivationPayloadIdentity],
        prepared: &PreparedLaunchAttestation,
        executor_id: &str,
    ) -> Result<AttestedManagedLaunch> {
        let capability = self.admit_launch(admission, resolved_payloads).await?;
        self.allocate_and_attest_local(capability, prepared, executor_id).await
    }

    /// [`Self::admit_local_launch`] for a launch whose obligation was
    /// committed before its workspace existed
    /// ([`Self::admit_workspace_intent`]): the provisional capsule
    /// `provisional_revision` is replaced by the final one
    /// ([`Self::admit_bound_launch`]), and the sequence continues unchanged.
    pub async fn admit_local_launch_bound(
        &self,
        provisional_revision: &str,
        admission: NewSessionObligation,
        resolved_payloads: &[ActivationPayloadIdentity],
        prepared: &PreparedLaunchAttestation,
        executor_id: &str,
    ) -> Result<AttestedManagedLaunch> {
        let capability = self
            .admit_bound_launch(provisional_revision, admission, resolved_payloads)
            .await?;
        self.allocate_and_attest_local(capability, prepared, executor_id).await
    }

    async fn allocate_and_attest_local(
        &self,
        capability: ManagedLaunchCapability,
        prepared: &PreparedLaunchAttestation,
        executor_id: &str,
    ) -> Result<AttestedManagedLaunch> {
        let executor_id = executor_id.to_string();
        self.authorize_first_allocation(&capability, |effect_id| async move {
            Ok((
                AllocatedStart {
                    execution_id: effect_id,
                    executor_id,
                    vm_id: None,
                    container_id: None,
                },
                (),
            ))
        })
        .await?;
        self.attest_prepared_launch(capability, prepared).await
    }

    /// Match the final secret-free prepared command to the already committed
    /// capsule. This check is intentionally immediately reusable by adapters
    /// after allocation and immediately before their process-spawn call.
    pub async fn attest_prepared_launch(
        &self,
        capability: ManagedLaunchCapability,
        prepared: &PreparedLaunchAttestation,
    ) -> Result<AttestedManagedLaunch> {
        let capsule = &capability.admission.launch_capsule;
        if prepared.executable_identity != capsule.executable_identity
            || prepared.working_directory != capsule.working_directory
            || prepared.arguments != capsule.arguments
            || canonical_payloads(&prepared.activation_payloads)
                != canonical_payloads(&capsule.activation_payloads)
        {
            anyhow::bail!(
                "prepared launch does not match immutable capsule {} for session {}",
                capsule.revision,
                capability.admission.session_id
            );
        }
        let launch_fence = match self
            .obligations
            .get(&capability.admission.session_id)
            .await
            .context("load managed launch before attestation")?
            .context("managed launch obligation disappeared before attestation")?
            .start_phase
        {
            StartPhase::Planned => None,
            StartPhase::Allocating => {
                anyhow::bail!("managed obligation has an unresolved first-allocation reservation")
            }
            StartPhase::Allocated | StartPhase::Launching => Some(
                self.obligations
                    .issue_launch_fence(&capability.admission)
                    .await
                    .context("bind prepared launch to durable launch fence")?
                    .1,
            ),
            StartPhase::Live => {
                anyhow::bail!("live managed obligation cannot authorize another launch")
            }
        };
        Ok(AttestedManagedLaunch {
            capability,
            launch_fence,
        })
    }

    /// Consume an attested capability and run the third-party spawn while the
    /// ledger excludes terminal publication. The stable effect ID is supplied
    /// to the adapter for idempotent retry/adoption.
    pub async fn run_attested_spawn<T, F, Fut>(
        &self,
        launch: AttestedManagedLaunch,
        spawn: F,
    ) -> Result<T>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let AttestedManagedLaunch {
            capability,
            launch_fence,
        } = launch;
        let admission = capability.admission;
        let launch_fence = launch_fence
            .context("attested production spawn has no durable launch-fence binding")?;
        self.obligations
            .consume_launch_fence(&admission, &launch_fence)
            .await
            .context("consume attested managed launch fence")?;
        spawn(launch_fence.spawn_effect_id().to_string()).await
    }

    /// Consume the parent's launch fence and pass a nonce-bound bearer token
    /// only to the child entrypoint that will perform the final spawn/exec.
    /// The child must call [`Self::adopt_delegated_launch`] before allocating
    /// anything, and must scrub the token before entering third-party code.
    pub async fn run_attested_delegated_spawn<T, F, Fut>(
        &self,
        launch: AttestedManagedLaunch,
        spawn_child: F,
    ) -> Result<T>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let AttestedManagedLaunch {
            capability,
            launch_fence,
        } = launch;
        let admission = capability.admission;
        let launch_fence =
            launch_fence.context("attested delegated spawn has no durable launch-fence binding")?;
        self.obligations
            .consume_launch_fence(&admission, &launch_fence)
            .await
            .context("consume delegated managed launch fence")?;
        let token = serde_json::to_string(&DelegatedLaunchWire {
            version: 1,
            session_id: admission.session_id,
            launch_fence_nonce: launch_fence.nonce().to_string(),
            execution_epoch: launch_fence.execution_epoch(),
            spawn_effect_id: launch_fence.spawn_effect_id().to_string(),
        })
        .context("encode delegated managed launch token")?;
        spawn_child(token).await
    }

    /// Consume an attested launch fence, spawn one actor, then publish the
    /// stable PID/job/substrate identity returned by that exact spawn seam.
    /// Callback failure or a crash before acknowledgement deliberately leaves
    /// a consumed outstanding `launching` fence for recovery/adoption.
    pub async fn run_attested_spawn_with_identity<T, F, Fut>(
        &self,
        launch: AttestedManagedLaunch,
        spawn: F,
    ) -> Result<T>
    where
        F: FnOnce(AuthorizedManagedSpawn) -> Fut,
        Fut: Future<Output = Result<(T, ExecutionIdentity)>>,
    {
        let AttestedManagedLaunch {
            capability,
            launch_fence,
        } = launch;
        let admission = capability.admission;
        let launch_fence = launch_fence
            .context("attested production spawn has no durable launch-fence binding")?;
        let launching = self
            .obligations
            .consume_launch_fence(&admission, &launch_fence)
            .await
            .context("consume attested managed launch fence")?;
        let authorization = AuthorizedManagedSpawn {
            spawn_effect_id: launch_fence.spawn_effect_id().to_string(),
            allocation: AllocatedStart {
                execution_id: launching
                    .allocated_execution_id
                    .clone()
                    .context("allocated obligation has no execution id")?,
                executor_id: launching
                    .executor_id
                    .clone()
                    .context("allocated obligation has no executor id")?,
                vm_id: launching.allocated_vm_id.clone(),
                container_id: launching.allocated_container_id.clone(),
            },
            execution_epoch: launch_fence.execution_epoch(),
        };
        let (output, identity) = spawn(authorization).await?;
        self.obligations
            .acknowledge_launch_live(&admission, &launch_fence, &identity)
            .await
            .context("publish stable managed execution identity")?;
        Ok(output)
    }

    /// Persist the immutable admission, prove every resolved payload matches
    /// and is pinned, and only then permit allocation/spawn effects.
    pub async fn start_attested<E: StartEffects>(
        &self,
        launch: AttestedManagedLaunch,
        effects: &mut E,
    ) -> Result<SessionObligation> {
        let AttestedManagedLaunch {
            capability:
                ManagedLaunchCapability {
                    admission,
                    payload_receipt,
                },
            launch_fence: _,
        } = launch;
        self.obligations
            .start_managed(&admission, payload_receipt.as_ref(), effects)
            .await
            .context("run payload-pinned managed start")
    }

    /// Release pins after the ledger itself loads and validates persisted
    /// terminal evidence. This remains safe across coordinator restarts.
    pub async fn release_terminal_payloads(&self, session_id: &str) -> Result<usize> {
        let Some(activations) = self.activations else {
            let obligation = self
                .obligations
                .get(session_id)
                .await
                .context("load development obligation for terminal release")?
                .context("development obligation does not exist")?;
            if matches!(
                obligation.launch_capsule.as_ref().map(|capsule| &capsule.runtime_payload),
                Some(ah_local_db::RuntimePayloadClassification::DevelopmentSource { .. })
            ) && obligation.desired_progress() == ah_domain_types::DesiredProgress::Terminal
            {
                return Ok(0);
            }
            anyhow::bail!("installed terminal payload release has no activation store");
        };
        self.obligations
            .release_terminal_payloads(activations, session_id)
            .await
            .context("release terminal obligation payload pins")
    }
}

fn canonical_payloads(
    payloads: &[ActivationPayloadIdentity],
) -> std::collections::BTreeSet<ActivationPayloadIdentityKey<'_>> {
    payloads.iter().map(ActivationPayloadIdentityKey::from).collect()
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ActivationPayloadIdentityKey<'a> {
    component: &'a str,
    version: &'a str,
    root: &'a str,
    source: &'a ah_local_db::ActivationPayloadSource,
}

impl<'a> From<&'a ActivationPayloadIdentity> for ActivationPayloadIdentityKey<'a> {
    fn from(payload: &'a ActivationPayloadIdentity) -> Self {
        Self {
            component: &payload.component,
            version: &payload.version,
            root: &payload.root,
            source: &payload.source,
        }
    }
}
