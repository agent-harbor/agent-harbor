// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executable inventories and formal-model tooling for Agent Session
//! Supervision. Runtime persistence and reconciliation deliberately land in
//! later milestones; this crate makes M0 coverage omissions fail closed.

pub mod canonical_launch;
pub mod capability_selection;
pub mod continuation_launch;
pub mod inventory;
pub mod launch;
pub mod launch_authority;
pub mod model_check;
pub mod oom_evidence;
pub mod production_inventory;
pub mod production_launch;
#[cfg(target_os = "linux")]
pub mod recorded_execution;
pub mod recovery_decision;
pub mod recovery_instruction_text;
pub mod recovery_registry_report;
#[cfg(target_os = "linux")]
pub mod replacement_stop;
pub mod requirements;
#[cfg(target_os = "linux")]
pub mod runner_adoption;
pub mod runner_beats;
pub mod runner_reports;
pub mod runner_settings;
#[cfg(target_os = "linux")]
pub mod runner_stop;
pub mod runtime;
#[cfg(target_os = "linux")]
pub mod session_oom;
#[cfg(target_os = "linux")]
pub mod session_pause;

pub use canonical_launch::{
    CanonicalLaunchIntent, CanonicalLaunchPolicyInputs, WORKSPACE_BINDING_SETTING, WORKSPACE_BOUND,
    WORKSPACE_BRANCH_SETTING, WORKSPACE_PROVISIONAL, capsule_is_provisional, workspace_branch_id,
};
pub use capability_selection::{
    ACP_CLIENT_INTEGRATION, AGENT_EXECUTABLE_PATH_SETTING, AGENT_EXECUTABLE_SETTING,
    AdmissionCapability, CAPABILITY_SELECTION_SETTING, FixedNativeSessionId,
    NATIVE_CLI_INTEGRATION, admission_capability, integration_backend, integration_kind,
    recovery_capability, recovery_capability_in,
};
pub use continuation_launch::{
    ContinuationLaunchBasis, ContinuationLaunchError, ContinuationLaunchSpec, DriftedField,
    PinnedAgentExecutable, PinnedPolicyDigests, PinnedWorkspace, PreparedTargetLaunch,
    TargetLaunchDrift, TargetLaunchRefusal, continuation_launch_spec,
};
pub use inventory::{
    AGENT_RECOVERY_INVENTORY, AgentRecoveryInventoryEntry, COMMON_COORDINATOR_PATH,
    CURRENT_BEHAVIOR_CHARACTERIZATIONS, CapabilityEvidence, CurrentBehaviorCharacterization,
    CurrentBehaviorKind, CurrentBehaviorVerdict, IfBranch, ImplementationStatus, RustItemKind,
    SESSION_SURFACE_INVENTORY, SessionSurface, SessionSurfaceInventoryEntry, SurfaceEvidence,
    render_capability_report_markdown, validate_agent_inventory, validate_surface_inventory,
};
pub use launch::{
    AttestedManagedLaunch, AuthorizedManagedSpawn, DelegatedManagedLaunch,
    MANAGED_LAUNCH_DELEGATION_ENV, ManagedLaunchCapability, ManagedLaunchCoordinator,
    PreparedLaunchAttestation,
};
pub use model_check::{
    ExpectedModelOutcome, ModelCase, ModelCaseReport, ModelCheckReport, ModelSuite,
    TLA2TOOLS_SHA256, TLA2TOOLS_VERSION, run_model_suite,
};
pub use oom_evidence::{
    CgroupMemoryEvents, CgroupOomWatch, MEMORY_EVENTS_FILE, MemoryEventsError, parse_memory_events,
    read_memory_events,
};
pub use production_inventory::{
    COORDINATOR_ROUTES, PRODUCTION_LAUNCH_INVENTORY, ProductionLaunchClassification,
    ProductionLaunchInventoryEntry, ProductionLaunchSurface, production_launch_entry, route_hops,
    route_reaches_coordinator, validate_production_launch_inventory,
};
#[cfg(target_os = "linux")]
pub use production_launch::local_process_identity;
pub use production_launch::{
    capability_revision, daemon_boot_id, environment_key_allowlist, local_executor_id,
    prompt_placeholder, redact_launch_arguments,
};
pub use recovery_decision::{
    BlockReason, BootObservation, ContinuationInput, ExecutionLiveness, NoInstructionReason,
    ObligationSnapshot, OpenRecoveryClaim, OpenSpecDecision, ReconcileReason, RecoveryAction,
    RecoveryDecision, RecoveryDecisionInput, SupervisionObservations, TerminalBasis,
    classify_with_observations, decide_recovery,
};
pub use recovery_instruction_text::render_recovery_instruction;
pub use recovery_registry_report::{
    RegistryCapabilityRow, registry_capability_rows, render_registry_capability_report_markdown,
    validate_inventory_against_registry,
};
pub use requirements::{
    REQUIREMENT_TEST_MANIFEST, RequirementOwner, RequirementOwnerStatus, RequirementTestMapping,
    RequirementValidationError, VerificationRegistryEntry, parse_milestone_verification_registry,
    validate_requirement_manifest,
};
pub use runtime::{
    ResolvedManagedRuntime, resolve_current_managed_runtime, resolve_managed_runtime_for_executable,
};
