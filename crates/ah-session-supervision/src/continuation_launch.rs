// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a target launch of an existing obligation must run: the
//! [`ContinuationLaunchSpec`] read from the durable ledger, and the check
//! that a prepared target launch is that launch and not whatever the
//! launching process's ambient configuration resolves today.
//!
//! A *target launch* is any start of a new execution for an obligation that is
//! already open: a recovery relaunch (crash, host reboot, maintenance, a
//! dormant session whose execution is gone) and the launch of an in-place
//! profile transition (`specs/Agent-Session-Supervision.md` §7.5, step 5).
//! The first launch of a session is not one; it records the capsule
//! (§3.1). The rules this module holds every target launch to:
//!
//! - **Automatic relaunch keeps the recorded launch.** It reads the
//!   obligation's current launch capsule: the record of the obligation's
//!   current profile generation that the obligation names (§3 "Launch
//!   capsules", approved by the operator on 2026-12-18: one immutable capsule
//!   per profile generation and execution epoch, in its own record;
//!   [`ah_local_db::LaunchCapsuleRecord`]). The agent software,
//!   integration, exact agent version, the recorded agent executable (its
//!   `sha256:` digest and canonical path, [`crate::capability_selection`]),
//!   the model selection, the provider account and credential references, the
//!   seven policy digests, the AHR import mode and context policy, the
//!   workspace provider, the bound workspace (its branch and binding) and the
//!   working directory are the capsule's (§3: the
//!   capsule is "sufficient to reconstruct the exact execution"; Live-Upgrades
//!   § Which Binaries a Restart Uses: under `new-sessions` a crash, reboot or
//!   maintenance restart runs the **recorded** agent, "so a session never
//!   changes agent version without a decision").
//! - **Only an admitted profile transition changes them** (§7, §7.5: no
//!   caller implements "an ad hoc stop followed by an unrelated launch", and
//!   AH "never silently turns one kind into the other"). The transition must
//!   be the obligation's own in-place `profile_transition`, admitted
//!   (SS-13: an admitted request enters `preflight`) and still open, bound to
//!   the obligation's current execution epoch and naming the next profile
//!   generation. Its target is the operation's `TargetExecutionProfile`
//!   (§7.3); a request that is `requested`, `approval_required`, settled or
//!   cancelled changes nothing and is refused. A move to a newer executable
//!   of the same agent (an `eager` recovery, or a recorded executable that is
//!   no longer installed, Live-Upgrades OD-12) is a `version_transition`, a
//!   light form of the same operation (§7.5, last paragraphs), so it too must
//!   be admitted before the target launch runs the new executable.
//! - **Ambient drift is refused, not followed.** [`ContinuationLaunchSpec::check`]
//!   compares the target launch's own capsule projection (built by the same
//!   [`crate::CanonicalLaunchIntent`] as a first launch, from its final values,
//!   with the capability its probe selected) with the spec and names every
//!   field that differs. A launch whose agent identity drifted is told what
//!   would allow it: an admitted (version) transition.
//!
//! What is deliberately not pinned here, and why:
//!
//! - the Agent Harbor runner payload (`activation_payloads`,
//!   `executable_identity`) of an automatic relaunch: Live-Upgrades OD-10
//!   (decided 2026-11-03) runs the **current** runner, falling back to the
//!   recorded one only when the current recovery-capability revision does not
//!   admit the recorded agent version. The recorded payload stays pinned by
//!   the open obligation (§3) whichever runner relaunches;
//! - the capability revision: SS-8 re-resolves the recorded revision against
//!   the current registry and its explicit migrations
//!   ([`crate::recovery_capability`]), so a listed migration legitimately
//!   changes it. The relaunch calls that first (milestone M5);
//! - argv and the environment key names: a relaunch renders its recipe from
//!   the selected registry entry (SS-8) and adds resume arguments a first
//!   launch never has, so neither equals the first launch's.
//!
//! The production callers (dormant resume, crash recovery and the
//! continuation coordinator) are milestone M5's; until they call
//! [`continuation_launch_spec`] and [`ContinuationLaunchSpec::check`], no
//! production relaunch is held to this contract.

use ah_domain_types::{
    AgentSoftware, AhrImportMode, ContinuationOperationKind, ContinuationOperationState,
    DesiredProgress,
};
use ah_local_db::{
    LaunchCapsuleRecord, LaunchModelSelection, NewSessionObligation, ObligationManagementMode,
    RedactedLaunchCapsule, SessionObligation, SessionObligationStore, StoredContinuationOperation,
};

use crate::canonical_launch::{
    WORKSPACE_BINDING_SETTING, WORKSPACE_BRANCH_SETTING, capsule_is_provisional,
};
use crate::capability_selection::{
    AGENT_EXECUTABLE_PATH_SETTING, AGENT_EXECUTABLE_SETTING, CAPABILITY_SELECTION_SETTING, SELECTED,
};

/// Where a [`ContinuationLaunchSpec`]'s pinned values come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContinuationLaunchBasis {
    /// An automatic relaunch: the obligation's current capsule, unchanged.
    RecordedCapsule {
        /// The revision of the capsule the values were read from.
        capsule_revision: String,
        /// The profile generation of that capsule record: the obligation's.
        profile_generation: u64,
        /// The execution epoch of that capsule record; `None` for an
        /// obligation that names no record (admitted before per-epoch
        /// records existed), whose capsule is its own capsule column.
        execution_epoch: Option<u64>,
    },
    /// The target of an admitted, open, in-place profile transition.
    AdmittedProfileTransition {
        operation_id: String,
        state: ContinuationOperationState,
        /// The source capsule the transition replaces.
        source_capsule_revision: String,
    },
}

/// The agent executable a relaunch must run: the one the obligation's launch
/// recorded (`specs/Live-Upgrades.md` § Terms, "Recorded agent executable").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedAgentExecutable {
    /// `sha256:<hex>` of the executable the admission probe read.
    pub digest: String,
    /// Its canonical path, when the launch recorded one. A capsule committed
    /// before paths were recorded has none, and such a relaunch cannot point
    /// the agent's resolution at the recorded file; it can only check the
    /// digest of what it resolves.
    pub path: Option<String>,
}

/// The seven policy digests a capsule and a target profile carry (§3, §7.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPolicyDigests {
    pub sandbox: String,
    pub approval: String,
    pub tool: String,
    pub network: String,
    pub filesystem: String,
    pub secret: String,
    pub resource: String,
}

impl PinnedPolicyDigests {
    fn of_capsule(capsule: &RedactedLaunchCapsule) -> Self {
        Self {
            sandbox: capsule.sandbox_policy_digest.clone(),
            approval: capsule.approval_policy_digest.clone(),
            tool: capsule.tool_policy_digest.clone(),
            network: capsule.network_policy_digest.clone(),
            filesystem: capsule.filesystem_policy_digest.clone(),
            secret: capsule.secret_policy_digest.clone(),
            resource: capsule.resource_policy_digest.clone(),
        }
    }

    fn fields(&self) -> [(&'static str, &str); 7] {
        [
            ("sandboxPolicyDigest", &self.sandbox),
            ("approvalPolicyDigest", &self.approval),
            ("toolPolicyDigest", &self.tool),
            ("networkPolicyDigest", &self.network),
            ("filesystemPolicyDigest", &self.filesystem),
            ("secretPolicyDigest", &self.secret),
            ("resourcePolicyDigest", &self.resource),
        ]
    }
}

/// The workspace an automatic relaunch runs in: the one the capsule bound
/// (§3 "`ContinuationLaunchSpec`": "workspace provider, bound workspace and
/// working directory").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedWorkspace {
    pub working_directory: String,
    pub workspace_provider: String,
    /// The capsule's [`WORKSPACE_BRANCH_SETTING`]: the branch (ownership
    /// root) of the workspace the launch allocated and bound (§3.1 rule 7).
    /// `None` for a launch that allocated none (it runs in place).
    pub branch_id: Option<String>,
    /// The capsule's [`WORKSPACE_BINDING_SETTING`] (`bound` once the
    /// workspace exists; a provisional capsule is never a spec's, see
    /// [`TargetLaunchRefusal::ProvisionalCapsule`]). `None` with
    /// [`Self::branch_id`].
    pub binding: Option<String>,
}

/// The launch inputs every target launch of one obligation consumes, read from
/// the durable ledger (never from the launching process's configuration).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuationLaunchSpec {
    pub session_id: String,
    pub obligation_id: String,
    /// The execution epoch of the source the target launch follows.
    pub source_execution_epoch: u64,
    /// The profile generation the target launch runs under: the obligation's
    /// own for a relaunch, the next one for a profile transition.
    pub profile_generation: u64,
    pub basis: ContinuationLaunchBasis,
    pub agent_software: AgentSoftware,
    pub integration_kind: String,
    /// The recorded exact version (`=<version>`) for a relaunch; the target
    /// profile's exact version or admissible constraint for a transition.
    pub agent_version_constraint: String,
    /// The recorded agent executable; `None` for a transition, whose target
    /// executable is the one its own probe selects within the constraint.
    pub agent_executable: Option<PinnedAgentExecutable>,
    pub model: LaunchModelSelection,
    pub provider_account_reference: Option<String>,
    /// The capsule's credential references for a relaunch. `None` for a
    /// transition: the target profile names a provider account, not the
    /// references its launch resolves.
    pub credential_references: Option<Vec<String>>,
    pub policy_digests: PinnedPolicyDigests,
    pub import_mode: AhrImportMode,
    pub context_policy: String,
    /// The bound workspace for a relaunch. `None` for a transition, whose
    /// target workspace is materialized from the fenced checkpoint (§7.5
    /// step 5) and recorded by the target launch.
    pub workspace: Option<PinnedWorkspace>,
    /// The runtime payloads a transition's target profile names. `None` for a
    /// relaunch (Live-Upgrades OD-10: the current runner; see the module
    /// comment).
    pub activation_payloads: Option<Vec<ah_local_db::ActivationPayloadIdentity>>,
}

/// Why no target launch may be started from the ledger as it stands.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TargetLaunchRefusal {
    #[error("no supervision obligation names session {session_id}")]
    NoObligation { session_id: String },
    #[error("the obligation of session {session_id} is {mode:?}, not managed")]
    NotManaged {
        session_id: String,
        mode: ObligationManagementMode,
    },
    #[error("the obligation of session {session_id} is terminal")]
    Terminal { session_id: String },
    #[error(
        "the current launch capsule of session {session_id} is of profile generation \
         {capsule_generation}, but the obligation is at generation {obligation_generation}"
    )]
    CapsuleOfAnotherGeneration {
        session_id: String,
        capsule_generation: u64,
        obligation_generation: u64,
    },
    #[error(
        "the current launch capsule of session {session_id} was recorded for execution epoch \
         {capsule_epoch}, after the obligation's epoch {obligation_epoch}"
    )]
    CapsuleAheadOfEpoch {
        session_id: String,
        capsule_epoch: u64,
        obligation_epoch: u64,
    },
    #[error("the obligation of session {session_id} records no {field}")]
    RecordIncomplete { session_id: String, field: String },
    #[error(
        "the capsule of session {session_id} is provisional: its workspace was never bound, \
         so nothing may be launched from it"
    )]
    ProvisionalCapsule { session_id: String },
    #[error(
        "the launch of session {session_id} recorded the capability selection '{selection}': \
         it was never promised supervision and is not relaunched (SS-7, SS-8)"
    )]
    SelectionRefusedAtAdmission {
        session_id: String,
        selection: String,
    },
    #[error("no continuation operation {operation_id} exists")]
    UnknownOperation { operation_id: String },
    #[error(
        "continuation operation {operation_id} belongs to session {operation_session}, \
         not {session_id}"
    )]
    OperationForAnotherSession {
        operation_id: String,
        operation_session: String,
        session_id: String,
    },
    #[error(
        "continuation operation {operation_id} is a {kind:?}, not an in-place profile \
         transition, and does not change this obligation's launch"
    )]
    NotAProfileTransition {
        operation_id: String,
        kind: ContinuationOperationKind,
    },
    #[error(
        "continuation operation {operation_id} is {state:?}: only an admitted, open profile \
         transition changes the launch"
    )]
    OperationNotAdmitted {
        operation_id: String,
        state: ContinuationOperationState,
    },
    #[error(
        "continuation operation {operation_id} was admitted for execution epoch \
         {operation_epoch}, but the obligation is at epoch {obligation_epoch}"
    )]
    StaleOperationEpoch {
        operation_id: String,
        operation_epoch: u64,
        obligation_epoch: u64,
    },
    #[error(
        "continuation operation {operation_id} targets profile generation {target}, but the \
         obligation's next generation is {expected}"
    )]
    WrongTargetGeneration {
        operation_id: String,
        target: u64,
        expected: u64,
    },
}

/// A failure to resolve a spec: the ledger could not be read, or it refuses.
#[derive(Debug, thiserror::Error)]
pub enum ContinuationLaunchError {
    #[error("read the supervision ledger: {0}")]
    Ledger(#[from] ah_local_db::Error),
    #[error(transparent)]
    Refused(#[from] TargetLaunchRefusal),
}

/// The open states of an admitted operation (§7.8; SS-13: an admitted
/// request enters `preflight`). `blocked` is excluded: a blocked transition
/// is resumed into one of these before its target is launched (§7.5).
fn is_admitted_and_open(state: ContinuationOperationState) -> bool {
    matches!(
        state,
        ContinuationOperationState::Preflight
            | ContinuationOperationState::Checkpointing
            | ContinuationOperationState::SourceFencing
            | ContinuationOperationState::TargetPreparing
            | ContinuationOperationState::TargetLaunching
            | ContinuationOperationState::Verifying
    )
}

impl ContinuationLaunchSpec {
    /// The spec of a target launch of `obligation`: its current launch
    /// capsule `current` (as [`SessionObligationStore::current_launch_capsule`]
    /// reads it), or, with `transition`, that admitted profile transition's
    /// target.
    pub fn resolve(
        obligation: &SessionObligation,
        current: Option<&LaunchCapsuleRecord>,
        transition: Option<&StoredContinuationOperation>,
    ) -> Result<Self, TargetLaunchRefusal> {
        let session_id = obligation.session_id.clone();
        let incomplete = |field: &str| TargetLaunchRefusal::RecordIncomplete {
            session_id: session_id.clone(),
            field: field.to_string(),
        };
        if obligation.management_mode != ObligationManagementMode::Managed {
            return Err(TargetLaunchRefusal::NotManaged {
                session_id,
                mode: obligation.management_mode,
            });
        }
        if obligation.desired_progress() == DesiredProgress::Terminal {
            return Err(TargetLaunchRefusal::Terminal { session_id });
        }
        let record = current.ok_or_else(|| incomplete("capsule"))?;
        // The current capsule is the record of the obligation's own
        // generation, launched under its epoch or an earlier one (§3 "Launch
        // capsules"); a record of another generation or a later epoch is not
        // what this obligation runs.
        if record.profile_generation != obligation.profile_generation {
            return Err(TargetLaunchRefusal::CapsuleOfAnotherGeneration {
                session_id,
                capsule_generation: record.profile_generation,
                obligation_generation: obligation.profile_generation,
            });
        }
        if let Some(capsule_epoch) =
            record.execution_epoch.filter(|epoch| *epoch > obligation.execution_epoch)
        {
            return Err(TargetLaunchRefusal::CapsuleAheadOfEpoch {
                session_id,
                capsule_epoch,
                obligation_epoch: obligation.execution_epoch,
            });
        }
        let capsule = &record.capsule;
        if capsule_is_provisional(capsule) {
            return Err(TargetLaunchRefusal::ProvisionalCapsule { session_id });
        }
        let Some(operation) = transition else {
            return Self::from_recorded(obligation, record);
        };
        let op = &operation.operation;
        let operation_id = op.operation_id().to_string();
        if op.source_session_id() != obligation.session_id {
            return Err(TargetLaunchRefusal::OperationForAnotherSession {
                operation_id,
                operation_session: op.source_session_id().to_string(),
                session_id,
            });
        }
        if op.kind() != ContinuationOperationKind::ProfileTransition {
            return Err(TargetLaunchRefusal::NotAProfileTransition {
                operation_id,
                kind: op.kind(),
            });
        }
        if !is_admitted_and_open(op.state()) {
            return Err(TargetLaunchRefusal::OperationNotAdmitted {
                operation_id,
                state: op.state(),
            });
        }
        if op.source_execution_epoch() != obligation.execution_epoch {
            return Err(TargetLaunchRefusal::StaleOperationEpoch {
                operation_id,
                operation_epoch: op.source_execution_epoch(),
                obligation_epoch: obligation.execution_epoch,
            });
        }
        let expected = obligation.profile_generation.saturating_add(1);
        if operation.target_profile_generation != expected {
            return Err(TargetLaunchRefusal::WrongTargetGeneration {
                operation_id,
                target: operation.target_profile_generation,
                expected,
            });
        }
        let target = op.target_profile();
        Ok(Self {
            session_id: obligation.session_id.clone(),
            obligation_id: obligation.obligation_id.clone(),
            source_execution_epoch: obligation.execution_epoch,
            profile_generation: operation.target_profile_generation,
            basis: ContinuationLaunchBasis::AdmittedProfileTransition {
                operation_id,
                state: op.state(),
                source_capsule_revision: capsule.revision.clone(),
            },
            agent_software: target.agent_software,
            integration_kind: target.integration.clone(),
            agent_version_constraint: target.version_constraint.clone(),
            agent_executable: None,
            // §7.3: "exact model ... with no silent model fallback".
            model: LaunchModelSelection::Explicit {
                model: target.model.clone(),
            },
            provider_account_reference: target.provider_account_reference.clone(),
            credential_references: None,
            policy_digests: PinnedPolicyDigests {
                sandbox: target.sandbox_policy_digest.clone(),
                approval: target.approval_policy_digest.clone(),
                tool: target.tool_policy_digest.clone(),
                network: target.network_policy_digest.clone(),
                filesystem: target.filesystem_policy_digest.clone(),
                secret: target.secret_policy_digest.clone(),
                resource: target.resource_policy_digest.clone(),
            },
            import_mode: target.import_mode,
            context_policy: target.context_policy.clone(),
            workspace: None,
            activation_payloads: Some(target.activation_payloads.clone()),
        })
    }

    fn from_recorded(
        obligation: &SessionObligation,
        record: &LaunchCapsuleRecord,
    ) -> Result<Self, TargetLaunchRefusal> {
        let capsule = &record.capsule;
        let session_id = obligation.session_id.clone();
        let incomplete = |field: &str| TargetLaunchRefusal::RecordIncomplete {
            session_id: session_id.clone(),
            field: field.to_string(),
        };
        // A selection refused at admission promised nothing (SS-7); SS-8
        // refuses to relaunch it, and so does every target launch.
        let selection = capsule
            .policy_settings
            .get(CAPABILITY_SELECTION_SETTING)
            .ok_or_else(|| incomplete(CAPABILITY_SELECTION_SETTING))?;
        if selection != SELECTED {
            return Err(TargetLaunchRefusal::SelectionRefusedAtAdmission {
                session_id,
                selection: selection.clone(),
            });
        }
        let digest = capsule
            .policy_settings
            .get(AGENT_EXECUTABLE_SETTING)
            .ok_or_else(|| incomplete(AGENT_EXECUTABLE_SETTING))?
            .clone();
        Ok(Self {
            session_id: obligation.session_id.clone(),
            obligation_id: obligation.obligation_id.clone(),
            source_execution_epoch: obligation.execution_epoch,
            profile_generation: obligation.profile_generation,
            basis: ContinuationLaunchBasis::RecordedCapsule {
                capsule_revision: capsule.revision.clone(),
                profile_generation: record.profile_generation,
                execution_epoch: record.execution_epoch,
            },
            agent_software: obligation
                .agent_software
                .ok_or_else(|| incomplete("agent_software"))?,
            integration_kind: obligation
                .integration_kind
                .clone()
                .ok_or_else(|| incomplete("integration_kind"))?,
            agent_version_constraint: obligation
                .agent_version_constraint
                .clone()
                .ok_or_else(|| incomplete("agent_version_constraint"))?,
            agent_executable: Some(PinnedAgentExecutable {
                digest,
                path: capsule.policy_settings.get(AGENT_EXECUTABLE_PATH_SETTING).cloned(),
            }),
            model: capsule.model.clone(),
            provider_account_reference: capsule.provider_account_reference.clone(),
            credential_references: Some(capsule.credential_references.clone()),
            policy_digests: PinnedPolicyDigests::of_capsule(capsule),
            import_mode: capsule.import_mode,
            context_policy: capsule.context_policy.clone(),
            workspace: Some(PinnedWorkspace {
                working_directory: capsule.working_directory.clone(),
                workspace_provider: capsule.workspace_provider.clone(),
                branch_id: capsule.policy_settings.get(WORKSPACE_BRANCH_SETTING).cloned(),
                binding: capsule.policy_settings.get(WORKSPACE_BINDING_SETTING).cloned(),
            }),
            activation_payloads: None,
        })
    }

    /// Compare a prepared target launch with this spec. Every field that
    /// differs is named; the launch may start only when none does.
    pub fn check(&self, prepared: &PreparedTargetLaunch<'_>) -> Result<(), TargetLaunchDrift> {
        let mut drift = Vec::new();
        let capsule = prepared.capsule;
        let setting = |name: &str| {
            capsule.policy_settings.get(name).map(String::as_str).unwrap_or("").to_string()
        };

        compare(
            &mut drift,
            "agentSoftware",
            &format!("{:?}", self.agent_software),
            &format!("{:?}", prepared.agent_software),
        );
        compare(
            &mut drift,
            "integrationKind",
            &self.integration_kind,
            prepared.integration_kind,
        );
        // The target's own probe must have selected a registry entry: a
        // launch whose capability was refused is not a supervised launch.
        compare(
            &mut drift,
            CAPABILITY_SELECTION_SETTING,
            SELECTED,
            &setting(CAPABILITY_SELECTION_SETTING),
        );
        match &self.agent_executable {
            // A relaunch: the exact recorded executable and version.
            Some(pinned) => {
                compare(
                    &mut drift,
                    "agentVersionConstraint",
                    &self.agent_version_constraint,
                    prepared.agent_version_constraint,
                );
                compare(
                    &mut drift,
                    AGENT_EXECUTABLE_SETTING,
                    &pinned.digest,
                    &setting(AGENT_EXECUTABLE_SETTING),
                );
                if let Some(path) = &pinned.path {
                    compare(
                        &mut drift,
                        AGENT_EXECUTABLE_PATH_SETTING,
                        path,
                        &setting(AGENT_EXECUTABLE_PATH_SETTING),
                    );
                }
            }
            // A transition: the version its probe selected must be admitted
            // by the target profile's exact version or constraint (§7.3).
            None => {
                if !version_admitted(
                    &self.agent_version_constraint,
                    prepared.agent_version_constraint,
                ) {
                    drift.push(DriftedField {
                        field: "agentVersionConstraint",
                        pinned: self.agent_version_constraint.clone(),
                        prepared: prepared.agent_version_constraint.to_string(),
                    });
                }
            }
        }
        compare(
            &mut drift,
            "model",
            &model_name(&self.model),
            &model_name(&capsule.model),
        );
        compare(
            &mut drift,
            "providerAccountReference",
            self.provider_account_reference.as_deref().unwrap_or(""),
            capsule.provider_account_reference.as_deref().unwrap_or(""),
        );
        if let Some(references) = &self.credential_references {
            compare(
                &mut drift,
                "credentialReferences",
                &references.join(","),
                &capsule.credential_references.join(","),
            );
        }
        for ((field, pinned), (_, found)) in self
            .policy_digests
            .fields()
            .into_iter()
            .zip(PinnedPolicyDigests::of_capsule(capsule).fields())
        {
            compare(&mut drift, field, pinned, found);
        }
        compare(
            &mut drift,
            "importMode",
            &format!("{:?}", self.import_mode),
            &format!("{:?}", capsule.import_mode),
        );
        compare(
            &mut drift,
            "contextPolicy",
            &self.context_policy,
            &capsule.context_policy,
        );
        if let Some(workspace) = &self.workspace {
            compare(
                &mut drift,
                "workingDirectory",
                &workspace.working_directory,
                &capsule.working_directory,
            );
            compare(
                &mut drift,
                "workspaceProvider",
                &workspace.workspace_provider,
                &capsule.workspace_provider,
            );
            // The bound workspace itself: the same branch, still bound. A
            // launch in place pins the absence of both, so a relaunch that
            // allocates a workspace of its own drifts too.
            compare(
                &mut drift,
                WORKSPACE_BRANCH_SETTING,
                workspace.branch_id.as_deref().unwrap_or(""),
                &setting(WORKSPACE_BRANCH_SETTING),
            );
            compare(
                &mut drift,
                WORKSPACE_BINDING_SETTING,
                workspace.binding.as_deref().unwrap_or(""),
                &setting(WORKSPACE_BINDING_SETTING),
            );
        }
        if let Some(payloads) = self
            .activation_payloads
            .as_ref()
            .filter(|payloads| **payloads != capsule.activation_payloads)
        {
            let render = |payloads: &[ah_local_db::ActivationPayloadIdentity]| {
                payloads
                    .iter()
                    .map(|payload| {
                        format!("{}@{}:{}", payload.component, payload.version, payload.root)
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            };
            drift.push(DriftedField {
                field: "activationPayloads",
                pinned: render(payloads),
                prepared: render(&capsule.activation_payloads),
            });
        }
        if drift.is_empty() {
            Ok(())
        } else {
            Err(TargetLaunchDrift {
                session_id: self.session_id.clone(),
                basis: self.basis.clone(),
                fields: drift,
            })
        }
    }
}

/// Record `field` as drifted when `found` is not `pinned`.
fn compare(drift: &mut Vec<DriftedField>, field: &'static str, pinned: &str, found: &str) {
    if pinned != found {
        drift.push(DriftedField {
            field,
            pinned: pinned.to_string(),
            prepared: found.to_string(),
        });
    }
}

/// A model selection as the drift report prints it.
fn model_name(selection: &LaunchModelSelection) -> String {
    match selection {
        LaunchModelSelection::AgentDefault => "<agent default>".to_string(),
        LaunchModelSelection::Explicit { model } => model.clone(),
    }
}

/// Whether the exact version a probe selected (`=<version>`, as
/// [`crate::admission_capability`] records it) is admitted by `constraint`
/// (an exact version `=<version>` or a semver requirement). A prepared value
/// that is not an exact version (its selection was refused) is never
/// admitted.
fn version_admitted(constraint: &str, prepared: &str) -> bool {
    let Some(version) = prepared
        .strip_prefix('=')
        .and_then(|version| semver::Version::parse(version).ok())
    else {
        return false;
    };
    semver::VersionReq::parse(constraint)
        .map(|requirement| requirement.matches(&version))
        .unwrap_or(false)
}

/// What a target launch prepared, as it would record it: its agent, the
/// capability its probe selected and the capsule projected from its final
/// values by the same builder a first launch uses
/// ([`crate::CanonicalLaunchIntent::build`]).
#[derive(Debug, Clone, Copy)]
pub struct PreparedTargetLaunch<'a> {
    pub agent_software: AgentSoftware,
    pub integration_kind: &'a str,
    pub agent_version_constraint: &'a str,
    pub capsule: &'a RedactedLaunchCapsule,
}

impl<'a> From<&'a NewSessionObligation> for PreparedTargetLaunch<'a> {
    fn from(projection: &'a NewSessionObligation) -> Self {
        Self {
            agent_software: projection.agent_software,
            integration_kind: &projection.integration_kind,
            agent_version_constraint: &projection.agent_version_constraint,
            capsule: &projection.launch_capsule,
        }
    }
}

/// One input of a prepared target launch that differs from the spec. The
/// values are secret-free by construction: versions, digests, references,
/// paths, model names and policy digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftedField {
    pub field: &'static str,
    pub pinned: String,
    pub prepared: String,
}

/// A prepared target launch that is not the launch the ledger pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetLaunchDrift {
    pub session_id: String,
    pub basis: ContinuationLaunchBasis,
    pub fields: Vec<DriftedField>,
}

impl TargetLaunchDrift {
    /// Whether the agent's identity (software, version or executable)
    /// drifted: the case only an admitted (version) transition resolves.
    pub fn agent_identity_drifted(&self) -> bool {
        self.fields.iter().any(|field| {
            matches!(
                field.field,
                "agentSoftware"
                    | "agentVersionConstraint"
                    | AGENT_EXECUTABLE_SETTING
                    | AGENT_EXECUTABLE_PATH_SETTING
            )
        })
    }
}

impl std::fmt::Display for TargetLaunchDrift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "refusing the target launch of session {}: it differs from the launch the ledger \
             pins ({:?}):",
            self.session_id, self.basis
        )?;
        for field in &self.fields {
            write!(
                f,
                " {} (pinned '{}', prepared '{}');",
                field.field, field.pinned, field.prepared
            )?;
        }
        if self.agent_identity_drifted()
            && matches!(self.basis, ContinuationLaunchBasis::RecordedCapsule { .. })
        {
            write!(
                f,
                " only an admitted profile or version transition changes the agent a session \
                 runs (Agent-Session-Supervision.md §7.5; Live-Upgrades.md § Which Binaries a \
                 Restart Uses)"
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for TargetLaunchDrift {}

/// Read the [`ContinuationLaunchSpec`] of a target launch of `session_id`
/// from the ledger: the obligation's current launch capsule record, or, with
/// `operation_id`, that admitted profile transition's target. Every target
/// launch calls this before it prepares anything, and
/// [`ContinuationLaunchSpec::check`] before it spawns.
pub async fn continuation_launch_spec(
    store: &SessionObligationStore,
    session_id: &str,
    operation_id: Option<&str>,
) -> Result<ContinuationLaunchSpec, ContinuationLaunchError> {
    let obligation =
        store.get(session_id).await?.ok_or_else(|| TargetLaunchRefusal::NoObligation {
            session_id: session_id.to_string(),
        })?;
    let operation = match operation_id {
        Some(operation_id) => {
            Some(store.get_continuation(operation_id).await?.ok_or_else(|| {
                TargetLaunchRefusal::UnknownOperation {
                    operation_id: operation_id.to_string(),
                }
            })?)
        }
        None => None,
    };
    let current = store.current_launch_capsule(&obligation).await?;
    Ok(ContinuationLaunchSpec::resolve(
        &obligation,
        current.as_ref(),
        operation.as_ref(),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canonical_launch::{
        CanonicalLaunchIntent, CanonicalLaunchPolicyInputs, WORKSPACE_BOUND, WORKSPACE_PROVISIONAL,
    };
    use ah_local_db::{Database, NativeSessionIdentities, RuntimePayloadClassification};
    use std::collections::BTreeMap;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn intent(session_id: &str, settings: &[(&str, &str)]) -> CanonicalLaunchIntent {
        CanonicalLaunchIntent {
            session_id: session_id.to_string(),
            task_id: None,
            branch_id: None,
            owner_id: None,
            launch_surface_id: "test:continuation-launch".to_string(),
            agent_software: AgentSoftware::Claude,
            integration_kind: "native-cli".to_string(),
            agent_version_constraint: "=2.1.312".to_string(),
            capability_revision: "claude/native_cli#r4".to_string(),
            executable_identity: DIGEST.to_string(),
            working_directory: "/workspace/project".to_string(),
            arguments: vec!["claude".to_string()],
            policy_settings: settings
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect::<BTreeMap<_, _>>(),
            environment_key_allowlist: vec!["PATH".to_string()],
            credential_references: vec!["vault://session/key".to_string()],
            policies: CanonicalLaunchPolicyInputs {
                sandbox: serde_json::json!({"mode": "sandbox"}),
                approval: serde_json::json!({"mode": "ask"}),
                tools: serde_json::json!([]),
                network: serde_json::json!({"mode": "configured"}),
                filesystem: serde_json::json!({"workspace": "in-place"}),
                secrets: serde_json::json!({"referencesOnly": true}),
                resources: serde_json::json!({"executor": "local"}),
            },
            model: "recorded-model".to_string().into(),
            provider_account_reference: Some("credential-ref:provider-account".to_string()),
            import_mode: AhrImportMode::Native,
            context_policy: "fresh-start".to_string(),
            workspace_provider: "in-place".to_string(),
            runtime_payload: RuntimePayloadClassification::DevelopmentSource {
                executable_path: "/opt/ah/bin/ah".to_string(),
                artifact_identity: DIGEST.to_string(),
            },
            activation_payloads: Vec::new(),
            native_identities: NativeSessionIdentities::default(),
        }
    }

    /// The obligation `intent` admits to a real (in-memory) SQLite ledger,
    /// with the current launch capsule record the ledger names for it.
    async fn admitted(intent: CanonicalLaunchIntent) -> (SessionObligation, LaunchCapsuleRecord) {
        let database = Database::open_in_memory().await.expect("open SQLite");
        let store =
            SessionObligationStore::new(database.pool(), &ah_local_db::TenantContext::default());
        let obligation = store
            .admit_start(&intent.build().expect("build the admission"))
            .await
            .expect("admit the obligation");
        let current = store
            .current_launch_capsule(&obligation)
            .await
            .expect("read the current capsule")
            .expect("the first launch records its capsule");
        (obligation, current)
    }

    const SELECTED_SETTINGS: [(&str, &str); 3] = [
        (CAPABILITY_SELECTION_SETTING, SELECTED),
        (AGENT_EXECUTABLE_SETTING, DIGEST),
        (
            AGENT_EXECUTABLE_PATH_SETTING,
            "/nix/store/claude/bin/claude",
        ),
    ];

    /// One change to a prepared capsule.
    type Mutation = fn(&mut RedactedLaunchCapsule);

    /// Every pinned field of a relaunch is compared: each one changed alone
    /// is named alone, and the unchanged projection passes.
    #[tokio::test]
    async fn test_session_supervision_every_pinned_field_of_a_relaunch_is_checked() {
        // A launch that allocated and bound its workspace (§3.1 rule 7), so
        // the bound workspace's branch and binding are pinned as well.
        let (obligation, current) = admitted(
            intent("pinned-fields", &SELECTED_SETTINGS)
                .with_workspace_branch("branch-pinned-fields", WORKSPACE_BOUND),
        )
        .await;
        let spec = ContinuationLaunchSpec::resolve(&obligation, Some(&current), None)
            .expect("a relaunch spec");
        let recorded = current.capsule.clone();
        let prepared = |capsule: &RedactedLaunchCapsule, constraint: &str| {
            spec.check(&PreparedTargetLaunch {
                agent_software: AgentSoftware::Claude,
                integration_kind: "native-cli",
                agent_version_constraint: constraint,
                capsule,
            })
        };
        prepared(&recorded, "=2.1.312").expect("the recorded launch is the pinned launch");

        let only = |result: Result<(), TargetLaunchDrift>| -> Vec<&'static str> {
            result
                .expect_err("a changed field drifts")
                .fields
                .into_iter()
                .map(|field| field.field)
                .collect()
        };
        assert_eq!(
            only(prepared(&recorded, "=2.1.320")),
            vec!["agentVersionConstraint"]
        );
        let mutations: Vec<(&str, Mutation)> = vec![
            (CAPABILITY_SELECTION_SETTING, |c| {
                c.policy_settings
                    .insert(CAPABILITY_SELECTION_SETTING.into(), "refused:x".into());
            }),
            (AGENT_EXECUTABLE_SETTING, |c| {
                c.policy_settings.insert(AGENT_EXECUTABLE_SETTING.into(), "sha256:ff".into());
            }),
            (AGENT_EXECUTABLE_PATH_SETTING, |c| {
                c.policy_settings.insert(
                    AGENT_EXECUTABLE_PATH_SETTING.into(),
                    "/usr/bin/claude".into(),
                );
            }),
            ("model", |c| c.model = "ambient-model".to_string().into()),
            ("providerAccountReference", |c| {
                c.provider_account_reference = None
            }),
            ("credentialReferences", |c| c.credential_references.clear()),
            ("sandboxPolicyDigest", |c| {
                c.sandbox_policy_digest = "sha256:1".into()
            }),
            ("approvalPolicyDigest", |c| {
                c.approval_policy_digest = "sha256:1".into()
            }),
            ("toolPolicyDigest", |c| {
                c.tool_policy_digest = "sha256:1".into()
            }),
            ("networkPolicyDigest", |c| {
                c.network_policy_digest = "sha256:1".into()
            }),
            ("filesystemPolicyDigest", |c| {
                c.filesystem_policy_digest = "sha256:1".into()
            }),
            ("secretPolicyDigest", |c| {
                c.secret_policy_digest = "sha256:1".into()
            }),
            ("resourcePolicyDigest", |c| {
                c.resource_policy_digest = "sha256:1".into()
            }),
            ("importMode", |c| c.import_mode = AhrImportMode::Replay),
            ("contextPolicy", |c| c.context_policy = "ambient".into()),
            ("workingDirectory", |c| {
                c.working_directory = "/elsewhere".into()
            }),
            ("workspaceProvider", |c| c.workspace_provider = "git".into()),
            (WORKSPACE_BRANCH_SETTING, |c| {
                c.policy_settings
                    .insert(WORKSPACE_BRANCH_SETTING.into(), "branch-elsewhere".into());
            }),
            (WORKSPACE_BINDING_SETTING, |c| {
                c.policy_settings.remove(WORKSPACE_BINDING_SETTING);
            }),
        ];
        for (field, mutate) in mutations {
            let mut changed = recorded.clone();
            mutate(&mut changed);
            assert_eq!(only(prepared(&changed, "=2.1.312")), vec![field], "{field}");
        }
        // Not pinned for a relaunch (module comment): the runner payload
        // (Live-Upgrades OD-10), argv and environment names.
        let mut unpinned = recorded.clone();
        unpinned.executable_identity = "sha256:runner".into();
        unpinned.arguments.push("--resume".into());
        unpinned.environment_key_allowlist.push("AH_CLAUDE_BINARY".into());
        prepared(&unpinned, "=2.1.312").expect("a current runner and resume argv are allowed");
    }

    #[tokio::test]
    async fn a_relaunch_is_refused_for_records_that_promise_none() {
        let (refused, refused_capsule) = admitted(intent(
            "refused-selection",
            &[(
                CAPABILITY_SELECTION_SETTING,
                "refused:version_outside_range",
            )],
        ))
        .await;
        assert!(matches!(
            ContinuationLaunchSpec::resolve(&refused, Some(&refused_capsule), None),
            Err(TargetLaunchRefusal::SelectionRefusedAtAdmission { .. })
        ));
        let (unprobed, unprobed_capsule) = admitted(intent(
            "no-digest",
            &[(CAPABILITY_SELECTION_SETTING, SELECTED)],
        ))
        .await;
        assert!(matches!(
            ContinuationLaunchSpec::resolve(&unprobed, Some(&unprobed_capsule), None),
            Err(TargetLaunchRefusal::RecordIncomplete { field, .. }) if field == AGENT_EXECUTABLE_SETTING
        ));
        let (provisional, provisional_capsule) = admitted(
            intent("provisional", &SELECTED_SETTINGS)
                .with_workspace_branch("branch-provisional", WORKSPACE_PROVISIONAL),
        )
        .await;
        assert!(matches!(
            ContinuationLaunchSpec::resolve(&provisional, Some(&provisional_capsule), None),
            Err(TargetLaunchRefusal::ProvisionalCapsule { .. })
        ));
    }

    #[test]
    fn a_transition_admits_only_a_selected_version_inside_its_constraint() {
        assert!(version_admitted("=2.1.320", "=2.1.320"));
        assert!(!version_admitted("=2.1.320", "=2.1.312"));
        assert!(version_admitted(">=2.1.300, <2.2.0", "=2.1.312"));
        assert!(
            !version_admitted("=2.1.320", "latest"),
            "a refused selection records the requested version, never an admitted one"
        );
        assert!(!version_admitted("not a constraint", "=2.1.320"));
    }
}
