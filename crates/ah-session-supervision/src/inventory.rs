// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exhaustive launch/control and agent-recovery inventories.

use std::collections::{HashMap, HashSet};

use ah_domain_types::{AgentSoftware, AgentSoftwareAliasMatch};
use serde::{Deserialize, Serialize};

/// The one library-owned coordinator every launch/control surface must adopt.
/// M0 records this path; persistence and side effects are implemented later.
pub const COMMON_COORDINATOR_PATH: &str = "ah_session_supervision::SupervisionCoordinator";

/// User-visible or internal surface that can create or mutate an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSurface {
    RestTaskCreate,
    RestSessionCreate,
    TuiTaskLaunch,
    CliTask,
    CliAsk,
    DirectAgentLauncher,
    AcpLaunch,
    GuiAutomationLaunch,
    CloudJobLaunch,
    RunningAgentSetModel,
    RestSetModel,
    SessionForker,
    AgentSessionWriterRegistry,
    SessionFileConvert,
    RestBranch,
    RestSessionBranch,
    CliSessionBranch,
    CliBranchFromSession,
    AgentCommandSwitchOs,
    SwitchOsOrchestrator,
}

impl SessionSurface {
    pub const ALL: [Self; 20] = [
        Self::RestTaskCreate,
        Self::RestSessionCreate,
        Self::TuiTaskLaunch,
        Self::CliTask,
        Self::CliAsk,
        Self::DirectAgentLauncher,
        Self::AcpLaunch,
        Self::GuiAutomationLaunch,
        Self::CloudJobLaunch,
        Self::RunningAgentSetModel,
        Self::RestSetModel,
        Self::SessionForker,
        Self::AgentSessionWriterRegistry,
        Self::SessionFileConvert,
        Self::RestBranch,
        Self::RestSessionBranch,
        Self::CliSessionBranch,
        Self::CliBranchFromSession,
        Self::AgentCommandSwitchOs,
        Self::SwitchOsOrchestrator,
    ];
}

/// Honest implementation state at the M0 characterization boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImplementationStatus {
    /// The existing surface performs its pre-supervision behavior.
    ImplementedExisting,
    /// Some required continuation mechanics exist, but durable coordination is incomplete.
    PartiallyImplemented,
    /// The surface/coordinator integration is specified but not yet implemented.
    Planned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionSurfaceInventoryEntry {
    pub surface: SessionSurface,
    pub public_surface: &'static str,
    pub source_path: &'static str,
    pub evidence: SurfaceEvidence,
    pub coordinator_path: &'static str,
    pub status: ImplementationStatus,
    pub current_gap: &'static str,
}

/// Rust construct whose exact AST shape proves a session surface exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RustItemKind {
    Function,
    Struct,
    TraitMethod,
    ImplMethod,
    EnumVariant,
}

/// Semantic source evidence for a launch or continuation surface. Tests parse
/// Rust syntax and match these constructs; prose comments and unrelated string
/// literals cannot satisfy the inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceEvidence {
    RustItem {
        kind: RustItemKind,
        parent: Option<&'static str>,
        name: &'static str,
    },
    RestRoute {
        route: &'static str,
        method: &'static str,
        handler: &'static str,
    },
    MatchArmCall {
        variant: &'static str,
        function: &'static str,
    },
    IfBranchCall {
        condition_variable: &'static str,
        condition_variant: &'static str,
        branch: IfBranch,
        function: &'static str,
        argument_function: &'static str,
    },
}

/// Branch containing a production call whose ownership behavior is
/// characterized. Keeping this typed prevents a comment or an unrelated call
/// elsewhere in the file from satisfying the inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfBranch {
    Then,
    Else,
}

macro_rules! surface {
    ($surface:ident, $public:literal, $path:literal, $evidence:expr, $status:ident, $gap:literal) => {
        SessionSurfaceInventoryEntry {
            surface: SessionSurface::$surface,
            public_surface: $public,
            source_path: $path,
            evidence: $evidence,
            coordinator_path: COMMON_COORDINATOR_PATH,
            status: ImplementationStatus::$status,
            current_gap: $gap,
        }
    };
}

/// Executable source-of-truth for every M0-named launch/control surface.
pub const SESSION_SURFACE_INVENTORY: &[SessionSurfaceInventoryEntry] = &[
    surface!(
        RestTaskCreate,
        "POST /api/v1/tasks",
        "crates/ah-rest-server/src/server.rs",
        SurfaceEvidence::RestRoute {
            route: "/tasks",
            method: "post",
            handler: "create_task"
        },
        PartiallyImplemented,
        "does not persist a SessionObligation before all launch effects"
    ),
    surface!(
        RestSessionCreate,
        "POST /api/v1/sessions",
        "crates/ah-rest-server/src/server.rs",
        SurfaceEvidence::RestRoute {
            route: "/sessions",
            method: "post",
            handler: "create_session"
        },
        PartiallyImplemented,
        "does not use durable supervision admission"
    ),
    surface!(
        TuiTaskLaunch,
        "ah tui task launch",
        "crates/ah-tui/src/view_model/agents_selector_model.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::ImplMethod,
            parent: Some("ViewModel"),
            name: "launch_task"
        },
        PartiallyImplemented,
        "delegates to existing task APIs without supervision admission evidence"
    ),
    surface!(
        CliTask,
        "ah task",
        "crates/ah-cli/src/task.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::ImplMethod,
            parent: Some("TaskCreateArgs"),
            name: "run"
        },
        ImplementedExisting,
        "owns launch flow outside the planned coordinator"
    ),
    surface!(
        CliAsk,
        "ah ask",
        "crates/ah-cli/src/ask.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::ImplMethod,
            parent: Some("AskArgs"),
            name: "run"
        },
        ImplementedExisting,
        "long-running query launch is not a durable supervised obligation"
    ),
    surface!(
        DirectAgentLauncher,
        "ah claude/codex/goose/grok/opencode/...",
        "crates/ah-cli/src/agent_launchers.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::Function,
            parent: None,
            name: "await_direct_launcher_owned_recorded_child"
        },
        ImplementedExisting,
        "invoking CLI/recorder still owns important lifetime decisions"
    ),
    surface!(
        AcpLaunch,
        "ah agent start / ACP",
        "crates/ah-cli/src/agent/start.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::ImplMethod,
            parent: Some("AgentStartArgs"),
            name: "run"
        },
        ImplementedExisting,
        "ACP launch is not admitted through durable supervision"
    ),
    surface!(
        GuiAutomationLaunch,
        "GUI automation agent launch",
        "crates/ah-cli/src/agent/start.rs",
        SurfaceEvidence::MatchArmCall {
            variant: "Antigravity",
            function: "antigravity_gui"
        },
        PartiallyImplemented,
        "automation launch has no common obligation transaction"
    ),
    surface!(
        CloudJobLaunch,
        "cloud agent job launch",
        "crates/ah-cli/src/agent/cloud_vm_session_launcher.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::ImplMethod,
            parent: Some("CloudVmSessionLauncher"),
            name: "launch"
        },
        PartiallyImplemented,
        "remote ambiguity and job identity are not coordinated by supervision"
    ),
    surface!(
        RunningAgentSetModel,
        "RunningAgent::set_model",
        "crates/ah-running-agent/src/lib.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::TraitMethod,
            parent: Some("RunningAgent"),
            name: "set_model"
        },
        ImplementedExisting,
        "backend trait exists but durable acknowledgement/profile mutation is not coordinated"
    ),
    surface!(
        RestSetModel,
        "POST /api/v1/sessions/{id}/model",
        "crates/ah-rest-server/src/server.rs",
        SurfaceEvidence::RestRoute {
            route: "/sessions/:id/model",
            method: "post",
            handler: "post_set_model"
        },
        PartiallyImplemented,
        "records an event envelope without live-registry dispatch"
    ),
    surface!(
        SessionForker,
        "SessionForker",
        "crates/ah-core/src/session_forker.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::Struct,
            parent: None,
            name: "SessionForker"
        },
        ImplementedExisting,
        "conversion/materialization is not a durable parent-child operation"
    ),
    surface!(
        AgentSessionWriterRegistry,
        "AgentSessionWriter production registry",
        "crates/ah-agents/src/session_writer_registry.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::Function,
            parent: None,
            name: "register_production_session_writers"
        },
        ImplementedExisting,
        "coverage metadata and supervision capability proof are absent"
    ),
    surface!(
        SessionFileConvert,
        "ah session-file convert",
        "crates/ah-cli/src/session_file_cmd.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::ImplMethod,
            parent: Some("SessionFileConvertArgs"),
            name: "run"
        },
        ImplementedExisting,
        "standalone conversion is not a continuation operation"
    ),
    surface!(
        RestBranch,
        "POST /api/v1/sessions/{id}/branch",
        "crates/ah-rest-server/src/server.rs",
        SurfaceEvidence::RestRoute {
            route: "/sessions/:id/branch",
            method: "post",
            handler: "branch_session"
        },
        ImplementedExisting,
        "inherits parent agent/executor and allocates before child obligation ledger exists"
    ),
    surface!(
        RestSessionBranch,
        "POST /api/v1/sessions/{id}/session-branch",
        "crates/ah-rest-server/src/server.rs",
        SurfaceEvidence::RestRoute {
            route: "/sessions/:id/session-branch",
            method: "post",
            handler: "branch_session_from_moment"
        },
        ImplementedExisting,
        "timeline fork lacks target profile/executor coordinator"
    ),
    surface!(
        CliSessionBranch,
        "ah session branch",
        "crates/ah-cli/src/session_cmd.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::EnumVariant,
            parent: Some("SessionCommands"),
            name: "Branch"
        },
        ImplementedExisting,
        "thin client predates target-selectable durable operation"
    ),
    surface!(
        CliBranchFromSession,
        "ah session branch-from-session",
        "crates/ah-cli/src/session_cmd.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::EnumVariant,
            parent: Some("SessionCommands"),
            name: "BranchFromSession"
        },
        ImplementedExisting,
        "thin client predates target-selectable durable operation"
    ),
    surface!(
        AgentCommandSwitchOs,
        "ah agent command switch-os",
        "crates/ah-cli/src/agent/command.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::EnumVariant,
            parent: Some("CommandCommands"),
            name: "SwitchOs"
        },
        PartiallyImplemented,
        "flushes AHR but stops before submitting durable handoff"
    ),
    surface!(
        SwitchOsOrchestrator,
        "SwitchOsOrchestrator",
        "crates/ah-rest-server/src/switch_os.rs",
        SurfaceEvidence::RustItem {
            kind: RustItemKind::Struct,
            parent: None,
            name: "SwitchOsOrchestrator"
        },
        PartiallyImplemented,
        "existing handoff is not crash-resumable through the common continuation operation"
    ),
];

/// Verify there is exactly one classified entry for every surface and no
/// competing coordinator owner.
pub fn validate_surface_inventory(entries: &[SessionSurfaceInventoryEntry]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for entry in entries {
        if !seen.insert(entry.surface) {
            return Err(format!(
                "duplicate surface inventory entry: {:?}",
                entry.surface
            ));
        }
        if entry.coordinator_path != COMMON_COORDINATOR_PATH {
            return Err(format!(
                "surface {:?} names competing coordinator {}",
                entry.surface, entry.coordinator_path
            ));
        }
        if entry.source_path.is_empty() || entry.current_gap.is_empty() {
            return Err(format!(
                "surface {:?} has incomplete evidence",
                entry.surface
            ));
        }
    }
    let expected: HashSet<_> = SessionSurface::ALL.into_iter().collect();
    if seen != expected {
        return Err(format!(
            "surface inventory mismatch: expected {expected:?}, found {seen:?}"
        ));
    }
    Ok(())
}

/// Runtime-admission evidence. There is intentionally no implicit supported
/// default: M0 begins with every agent unproven until M2/M9 attach versioned
/// real-agent interruption evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityEvidence {
    Supported {
        capability_key: &'static str,
        evidence_test: &'static str,
    },
    Unproven,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentRecoveryInventoryEntry {
    pub software: AgentSoftware,
    pub evidence: CapabilityEvidence,
}

macro_rules! unproven {
    ($software:ident) => {
        AgentRecoveryInventoryEntry {
            software: AgentSoftware::$software,
            evidence: CapabilityEvidence::Unproven,
        }
    };
}

/// An agent whose registry entry `$key` the native resume history matrix
/// proves (`ah_recovery_capability::NATIVE_RESUME_HISTORY_MATRIX`, M2).
macro_rules! supported {
    ($software:ident, $key:literal) => {
        AgentRecoveryInventoryEntry {
            software: AgentSoftware::$software,
            evidence: CapabilityEvidence::Supported {
                capability_key: $key,
                evidence_test: "test_session_supervision_native_resume_history_matrix",
            },
        }
    };
}

pub const AGENT_RECOVERY_INVENTORY: &[AgentRecoveryInventoryEntry] = &[
    supported!(Codex, "codex/native_cli@0.154.0..=0.154.0"),
    supported!(Claude, "claude/native_cli@2.1.312..=2.1.312"),
    supported!(Copilot, "copilot/native_cli@1.0.40..=1.0.40"),
    supported!(Gemini, "gemini/native_cli@0.40.1..=0.40.1"),
    supported!(Opencode, "opencode/native_cli@1.14.31..=1.14.31"),
    supported!(Qwen, "qwen/native_cli@0.23.4..=0.23.4"),
    supported!(CursorCli, "cursor-cli/native_cli@2026.9.28..=2026.9.28"),
    unproven!(Cursor),
    supported!(Goose, "goose/native_cli@1.50.1..=1.50.1"),
    supported!(Grok, "grok/native_cli@0.2.82..=0.2.82"),
    unproven!(Amp),
    supported!(Muse, "muse/native_cli@1.4.14..=1.4.14"),
    // No ZCode or MiniMax Code version is matrix-proven yet (registry
    // `zcode_native`, `minimax_code_native`), and §6 promises supervision only
    // for a `Supported` entry that names its evidence test.
    unproven!(Zcode),
    unproven!(MinimaxCode),
    supported!(AntiGravity, "agy/native_cli@1.2.3..=1.2.3"),
    unproven!(Antigravity),
    unproven!(Acp),
    unproven!(CloudCodex),
    unproven!(CloudCopilot),
    unproven!(CloudCursor),
    unproven!(CloudJules),
];

/// Validate AgentSoftware variants, parser aliases, and explicit recovery
/// evidence as one closed inventory.
pub fn validate_agent_inventory(entries: &[AgentRecoveryInventoryEntry]) -> Result<(), String> {
    let mut by_software = HashMap::new();
    for entry in entries {
        if by_software.insert(entry.software, entry.evidence).is_some() {
            return Err(format!(
                "duplicate AgentSoftware classification: {:?}",
                entry.software
            ));
        }
        if let CapabilityEvidence::Supported {
            capability_key,
            evidence_test,
        } = entry.evidence
        {
            if capability_key.trim().is_empty() || evidence_test.trim().is_empty() {
                return Err(format!(
                    "implicit support classification for {:?}",
                    entry.software
                ));
            }
        }
    }
    let expected: HashSet<_> = AgentSoftware::all().iter().copied().collect();
    let actual: HashSet<_> = by_software.keys().copied().collect();
    if actual != expected {
        return Err(format!(
            "AgentSoftware inventory mismatch: expected {expected:?}, found {actual:?}"
        ));
    }

    let mut aliases = HashSet::new();
    for alias in AgentSoftware::canonical_aliases() {
        let key = (alias.match_rule, alias.alias.to_ascii_lowercase());
        if !aliases.insert(key) {
            return Err(format!("duplicate canonical alias: {}", alias.alias));
        }
        if !actual.contains(&alias.software) {
            return Err(format!(
                "alias {} maps outside AgentSoftware inventory",
                alias.alias
            ));
        }
        let parsed = match alias.match_rule {
            AgentSoftwareAliasMatch::Exact => AgentSoftware::from_str_flexible(alias.alias),
            AgentSoftwareAliasMatch::Normalized => AgentSoftware::from_str_flexible(alias.alias),
        };
        if parsed != Some(alias.software) {
            return Err(format!("alias {} parser drift: {parsed:?}", alias.alias));
        }
    }
    for software in AgentSoftware::all() {
        if AgentSoftware::from_str_flexible(software.cli_arg()) != Some(*software) {
            return Err(format!(
                "canonical CLI alias does not round-trip: {software:?}"
            ));
        }
        if !AgentSoftware::canonical_aliases()
            .iter()
            .any(|alias| alias.software == *software)
        {
            return Err(format!(
                "AgentSoftware variant has no canonical alias: {software:?}"
            ));
        }
    }
    Ok(())
}

/// Generate the developer-facing report from the versioned recovery
/// capability registry (`crate::recovery_registry_report`); no
/// hand-maintained support table participates.
pub fn render_capability_report_markdown() -> String {
    crate::recovery_registry_report::render_registry_capability_report_markdown()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CurrentBehaviorKind {
    RecorderDisconnect,
    ExpiredShardTakeover,
    DirectLauncherOwnership,
    NativeResumeMaterialization,
    ServiceEnrollment,
}

impl CurrentBehaviorKind {
    pub const ALL: [Self; 5] = [
        Self::RecorderDisconnect,
        Self::ExpiredShardTakeover,
        Self::DirectLauncherOwnership,
        Self::NativeResumeMaterialization,
        Self::ServiceEnrollment,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentBehaviorVerdict {
    Gap,
    ReusableSeam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentBehaviorCharacterization {
    pub kind: CurrentBehaviorKind,
    pub fixture_file: &'static str,
    pub fixture_test: &'static str,
    pub production_evidence: &'static [SurfaceEvidence],
    pub verdict: CurrentBehaviorVerdict,
}

/// Current behavior is evidence for migration planning, never desired-state
/// approval. Every known unsafe/incomplete behavior is labelled `Gap`.
pub const CURRENT_BEHAVIOR_CHARACTERIZATIONS: &[CurrentBehaviorCharacterization] = &[
    CurrentBehaviorCharacterization {
        kind: CurrentBehaviorKind::RecorderDisconnect,
        fixture_file: "crates/ah-server/src/recorder.rs",
        fixture_test: "closed_running_recorder_is_marked_interrupted_after_grace",
        production_evidence: &[],
        verdict: CurrentBehaviorVerdict::Gap,
    },
    CurrentBehaviorCharacterization {
        kind: CurrentBehaviorKind::ExpiredShardTakeover,
        fixture_file: "crates/ah-local-db/tests/task_resource_management_m9.rs",
        fixture_test: "e2e_noncoop_crash_shard_takeover_fences_revived_owner",
        production_evidence: &[],
        verdict: CurrentBehaviorVerdict::Gap,
    },
    CurrentBehaviorCharacterization {
        kind: CurrentBehaviorKind::DirectLauncherOwnership,
        fixture_file: "crates/ah-cli/src/agent_launchers.rs",
        fixture_test: "test_session_supervision_current_direct_launcher_owns_recorded_child_lifetime",
        production_evidence: &[
            SurfaceEvidence::IfBranchCall {
                condition_variable: "recording_backend",
                condition_variant: "PassthroughApi",
                branch: IfBranch::Then,
                function: "await_direct_launcher_owned_recorded_child",
                argument_function: "execute_with_passthrough_api",
            },
            SurfaceEvidence::IfBranchCall {
                condition_variable: "recording_backend",
                condition_variant: "PassthroughApi",
                branch: IfBranch::Else,
                function: "await_direct_launcher_owned_recorded_child",
                argument_function: "execute",
            },
        ],
        verdict: CurrentBehaviorVerdict::Gap,
    },
    CurrentBehaviorCharacterization {
        kind: CurrentBehaviorKind::NativeResumeMaterialization,
        fixture_file: "crates/ah-rest-server/tests/resume_dormant_continuation.rs",
        fixture_test: "test_resume_adopts_handle_same_session_id",
        production_evidence: &[],
        verdict: CurrentBehaviorVerdict::ReusableSeam,
    },
    CurrentBehaviorCharacterization {
        kind: CurrentBehaviorKind::ServiceEnrollment,
        fixture_file: "crates/ah-cli/src/service/mod.rs",
        fixture_test: "test_session_supervision_current_service_enrollment_targets_enrollment_agent",
        production_evidence: &[],
        verdict: CurrentBehaviorVerdict::Gap,
    },
];
