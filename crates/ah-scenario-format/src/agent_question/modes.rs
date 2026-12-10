// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **mode-aware capability model** (Agent-Capability-Model **CM1**).
//!
//! CM0 bootstrapped a single mode axis (Plan) as an entry-mechanism resolver
//! ([`super::capabilities::resolve_mode_entry`]). CM1 generalizes that into a
//! model keyed on `(agent, version, mode)`: each agent offers a set of modes,
//! each mode has a native name and a native entry mechanism, and each mode
//! carries a set of **facets** — the genuine question capability (mode-keyed),
//! the tools/commands available in the mode (e.g. `request_user_input`,
//! `exitPlanMode`, `/goal`, `/loop`), the tool-use approval behavior, and the
//! transports the mode is reachable over.
//!
//! This is the substrate the `ah session <feature>` commands (CM2) query, and it
//! is what the CM3 upkeep workflow keeps consistent with captured fixtures. The
//! question validity gate ([`super::capabilities::classify`]) is re-expressed as
//! a query against the resolved mode via [`question_available_in_mode`], so its
//! existing behavior is preserved exactly (verified by
//! `test_question_classify_preserved_over_mode_axis`).
//!
//! Honest TBD: where a mode's facet is genuinely unknown (not yet captured), the
//! `tools` list is left empty and a mode with a facet but no known entry resolves
//! to a HARD FAILURE (never a silent skip), so the CM3 workflow has a clear
//! signal to resolve.

use super::capabilities::{
    AgentMode, CODEX_REQUEST_USER_INPUT_LAUNCH_FLAG, ModeEntryMechanism, QuestionAgent,
    QuestionTransport, VersionScope, capability_for, resolve_version_scoped,
};

/// A stable, lower-case mode identifier (`"default"`, `"plan"`, …). Matches the
/// scenario `enterMode` event's `mode_id` and the `ah session mode <modeId>` arg.
pub type ModeId = &'static str;

/// The canonical id of an agent's default (no-entry-needed) collaboration mode.
pub const DEFAULT_MODE: ModeId = "default";
/// The canonical id of a read-only planning mode.
pub const PLAN_MODE: ModeId = "plan";
/// The canonical id of a persistent-objective (goal) mode, entered through the
/// agent's own goal mechanism (Agent-Capability-Model § Shape: `goal`).
pub const GOAL_MODE: ModeId = "goal";

/// How an agent handles tool-use consent while in a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalBehavior {
    /// The agent prompts the user to approve each tool use (an approval gate).
    PromptsForApproval,
    /// Tools run without an approval prompt (auto-approved / full-access).
    AutoApproved,
    /// Read-only planning: no mutating tools, so there is no approval gate.
    PlanningReadOnly,
}

/// The facets a single `(agent, version, mode)` exposes.
#[derive(Debug, Clone)]
pub struct ModeFacets {
    /// Whether the agent's genuine question tool is available in THIS mode. For
    /// a plan-mode-only tool (Codex `request_user_input`) this is true only in
    /// the plan mode; for agents whose question tool is always available it is
    /// true in every mode.
    pub question_available: bool,
    /// The tools / slash-commands available in this mode (e.g.
    /// `request_user_input`, `exitPlanMode`, `/goal`, `/loop`). An empty list is
    /// an honest "not yet modeled" (TBD for the CM3 upkeep workflow), NOT a claim
    /// that the mode has no tools.
    pub tools: &'static [&'static str],
    /// The tool-use consent behavior in this mode.
    pub approval: ApprovalBehavior,
    /// The transports this mode is reachable over.
    pub transports: &'static [QuestionTransport],
}

/// One `(agent, version-scope, mode)` descriptor — the unit of [`MODES`].
#[derive(Debug, Clone)]
pub struct AgentModeDescriptor {
    /// The agent this mode belongs to.
    pub agent: QuestionAgent,
    /// The version scope this descriptor applies to.
    pub versions: VersionScope,
    /// The lower-case mode id.
    pub mode_id: ModeId,
    /// The agent's own name for this mode (as shown in its UI / docs).
    pub native_name: &'static str,
    /// The native mechanism to ENTER this mode. `None` for the default mode
    /// (which needs no entry). A non-default mode with a facet but `None` entry
    /// resolves to a HARD FAILURE when something tries to drive it.
    pub entry: Option<ModeEntryMechanism>,
    /// The mode's facets.
    pub facets: ModeFacets,
}

/// The authored mode-aware capability table — the SOURCE OF TRUTH for
/// `(agent, version, mode)` facets. Ordered so the FIRST matching descriptor for
/// an `(agent, version, mode_id)` wins.
///
/// Bootstrapped for the supported set. Where a facet is genuinely unknown it is
/// left as an honest TBD (empty `tools`), to be resolved by the CM3 workflow.
pub const MODES: &[AgentModeDescriptor] = &[
    // ---- Codex: default (Execute/collaboration) + Plan. request_user_input is
    // gated on the collaboration mode ("unavailable in <mode> mode"); the launch
    // flag unlocks it. Plan is read-only.
    AgentModeDescriptor {
        agent: QuestionAgent::Codex,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "Execute",
        entry: None,
        facets: ModeFacets {
            question_available: false,
            // `goal`/`loop` are the Agent-Harbor loop-driver persistent-objective /
            // loop features (Long-Horizon-Task-Execution), available for agents the
            // AH engine can sustain in a loop (the resume-capable set — see
            // the recovery capability registry's `native_resume`). They are
            // AH-orchestrated, not native agent slash-commands, and drive over
            // the active session transport.
            tools: &["exec_command", "apply_patch", "goal", "loop"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::Codex,
        versions: VersionScope::Any,
        mode_id: PLAN_MODE,
        native_name: "Plan",
        // Verified native entry (M12): the launch-time config override that makes
        // request_user_input available; NOT a `/plan` slash command (which does
        // not exist in codex 0.128).
        entry: Some(ModeEntryMechanism::LaunchFlag(
            CODEX_REQUEST_USER_INPUT_LAUNCH_FLAG,
        )),
        facets: ModeFacets {
            question_available: true,
            tools: &["request_user_input"],
            approval: ApprovalBehavior::PlanningReadOnly,
            // request_user_input is surfaced only natively (codex-acp drops it).
            transports: &[QuestionTransport::Native],
        },
    },
    // ---- Claude Code: default mode has AskUserQuestion; Plan mode exists
    // (exitPlanMode leaves it). The native plan-mode ENTRY (a Shift+Tab cycle in
    // the composer) is not yet captured as a stable mechanism → honest TBD:
    // entry None, so resolving plan entry for Claude is a HARD FAILURE, never a
    // silent skip or a substituted mechanism.
    AgentModeDescriptor {
        agent: QuestionAgent::Claude,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            // + AH loop-driver features (resume-capable agent).
            tools: &["AskUserQuestion", "goal", "loop"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::Claude,
        versions: VersionScope::Any,
        mode_id: PLAN_MODE,
        native_name: "plan mode",
        entry: None, // TBD: native entry not yet captured (CM3 upkeep).
        facets: ModeFacets {
            question_available: true,
            tools: &["AskUserQuestion", "exitPlanMode"],
            approval: ApprovalBehavior::PlanningReadOnly,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    // ---- Gemini + Qwen: single default mode, question tool always available.
    // Qwen is a Gemini CLI fork, but its captured qwen-code 0.14.5 tool is named
    // `ask_user_question` and uses a Claude-shaped schema.
    AgentModeDescriptor {
        agent: QuestionAgent::Gemini,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            tools: &["ask_user"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::Qwen,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            tools: &["ask_user_question"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    // ---- Grok / OpenCode: single default mode; question tool present only in
    // specific versions (the registry's version scope decides), always modeled
    // as available in the default mode where the tool exists.
    AgentModeDescriptor {
        agent: QuestionAgent::Grok,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            tools: &["ask_user_question", "goal", "loop"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::OpenCode,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            tools: &["question", "goal", "loop"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    // ---- MiniMax Code: default mode with `ask_user`; Plan Mode entered with
    // `/plan on` (measured, 0.7.6; see `resolve_plan_mode`).
    AgentModeDescriptor {
        agent: QuestionAgent::MinimaxCode,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            tools: &["ask_user", "update_goal", "get_goal"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::MinimaxCode,
        versions: VersionScope::Any,
        mode_id: PLAN_MODE,
        native_name: "Plan Mode",
        entry: Some(ModeEntryMechanism::SlashCommand("/plan on")),
        facets: ModeFacets {
            question_available: true,
            tools: &["ask_user"],
            approval: ApprovalBehavior::PlanningReadOnly,
            transports: &[QuestionTransport::Native],
        },
    },
    // ---- Goose: single default mode; elicitation surface (no named tool).
    AgentModeDescriptor {
        agent: QuestionAgent::Goose,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            tools: &["goal", "loop"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native, QuestionTransport::Acp],
        },
    },
    // ---- Copilot / Cursor / Amp / AntiGravity: single default mode,
    // approval-gate consent surface, NO structured question tool.
    AgentModeDescriptor {
        agent: QuestionAgent::Copilot,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: false,
            tools: &[],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::Cursor,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: false,
            tools: &[],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::Amp,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: false,
            tools: &[],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::AntiGravity,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "default",
        entry: None,
        facets: ModeFacets {
            question_available: false,
            tools: &[],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native],
        },
    }, // ---- ZCode: `--mode build|edit|plan|yolo|guarded` (`zcode --help`,
    // 0.18.0). The TUI starts in `build`, which asks before tools run; Agent
    // Harbor's unrestricted launch passes `--mode yolo`. AskUserQuestion is
    // declared in every mode. Plan mode is entered at launch with `--mode plan`
    // (in session: `/mode plan`, or the model's `EnterPlanMode` tool) and left
    // through `ExitPlanMode`. `/goal` sets a session goal (the `goal` mode below).
    AgentModeDescriptor {
        agent: QuestionAgent::Zcode,
        versions: VersionScope::Any,
        mode_id: DEFAULT_MODE,
        native_name: "build",
        entry: None,
        facets: ModeFacets {
            question_available: true,
            tools: &["AskUserQuestion", "EnterPlanMode", "goal"],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native],
        },
    },
    AgentModeDescriptor {
        agent: QuestionAgent::Zcode,
        versions: VersionScope::Any,
        mode_id: PLAN_MODE,
        native_name: "plan",
        entry: Some(ModeEntryMechanism::LaunchFlag("--mode plan")),
        facets: ModeFacets {
            question_available: true,
            tools: &["AskUserQuestion", "ExitPlanMode"],
            approval: ApprovalBehavior::PlanningReadOnly,
            transports: &[QuestionTransport::Native],
        },
    },
    // Goal mode (Zai-ZCode.md § Agent-Question Automation, obligation 6), with
    // the one entry the spec's evidence shows: `zcode --help` 0.18.0 lists the
    // in-session `/goal` command. 0.18.0 is the first version read, not where
    // `/goal` appeared, so nothing earlier is claimed. The handbook's
    // `--target <objective>` launch flag has no measurement and is neither
    // recorded nor substituted; a row holds one entry, so recording it beside
    // `/goal` needs a second. Goal mode's other facets are not captured:
    // `tools` is an honest TBD, the question tool is declared in every mode
    // (tools.json 0.18.0), and the approval is the session's own `--mode`'s,
    // here the TUI default `build` (AH's unrestricted launch passes `yolo`).
    AgentModeDescriptor {
        agent: QuestionAgent::Zcode,
        versions: VersionScope::From("0.18.0"),
        mode_id: GOAL_MODE,
        native_name: "goal",
        entry: Some(ModeEntryMechanism::SlashCommand("/goal")),
        facets: ModeFacets {
            question_available: true,
            tools: &[],
            approval: ApprovalBehavior::PromptsForApproval,
            transports: &[QuestionTransport::Native],
        },
    },
];

/// Look up the mode descriptor for an `(agent, version, mode_id)`.
///
/// Version resolution is [`resolve_version_scoped`] — the SAME change-point
/// rule [`capability_for`] uses, so the mode table and the capability table can
/// never disagree about which version an entry governs.
pub fn mode_descriptor(
    agent: QuestionAgent,
    version: Option<&str>,
    mode_id: &str,
) -> Option<&'static AgentModeDescriptor> {
    let mode = normalize_mode(mode_id);
    resolve_version_scoped(
        MODES.iter().filter(|d| d.agent == agent && d.mode_id == mode),
        version,
        |d| &d.versions,
    )
}

/// Every mode an agent offers at a version, in table order — each mode id once,
/// resolved by the same change-point rule as [`mode_descriptor`].
///
/// Keyed on the table INDEX of a mode id's first entry rather than on pointer
/// identity: [`MODES`] is a `const`, so nothing guarantees two uses of it share
/// an address.
pub fn modes_for<'a>(
    agent: QuestionAgent,
    version: Option<&'a str>,
) -> impl Iterator<Item = &'static AgentModeDescriptor> + 'a {
    MODES.iter().enumerate().filter_map(move |(index, descriptor)| {
        if descriptor.agent != agent {
            return None;
        }
        let first_entry_for_mode = MODES
            .iter()
            .position(|other| other.agent == agent && other.mode_id == descriptor.mode_id);
        if first_entry_for_mode != Some(index) {
            return None;
        }
        mode_descriptor(agent, version, descriptor.mode_id)
    })
}

/// Whether `(agent, version, mode_id)` offers `tool` (a tool name or
/// slash-command). Case- and mode-normalized.
pub fn mode_offers_tool(
    agent: QuestionAgent,
    version: Option<&str>,
    mode_id: &str,
    tool: &str,
) -> bool {
    mode_descriptor(agent, version, mode_id)
        .map(|d| d.facets.tools.contains(&tool))
        .unwrap_or(false)
}

/// The [`AgentMode`] enum mapped to its canonical [`ModeId`].
pub fn mode_id_of(mode: AgentMode) -> ModeId {
    match mode {
        AgentMode::Default => DEFAULT_MODE,
        AgentMode::Plan => PLAN_MODE,
    }
}

/// Whether the agent's genuine question tool is available in the given
/// [`AgentMode`] — the mode-aware re-expression of the old `plan_mode_only`
/// gate. Behavior-preserving: an agent with a plan-mode-only tool (Codex) yields
/// `false` in Default and `true` in Plan; an agent whose question tool is always
/// available yields `true` in every mode (falling back to its default mode when
/// it has no descriptor for the queried mode).
pub fn question_available_in_mode(
    agent: QuestionAgent,
    version: Option<&str>,
    mode: AgentMode,
) -> bool {
    let mode_id = mode_id_of(mode);
    if let Some(d) = mode_descriptor(agent, version, mode_id) {
        return d.facets.question_available;
    }
    // No descriptor for the queried mode → fall back to the default mode's
    // facet, so a non-plan-gated agent driven "in plan mode" still exposes its
    // always-available question tool (it simply has no distinct plan mode).
    if let Some(def) = mode_descriptor(agent, version, DEFAULT_MODE) {
        return def.facets.question_available;
    }
    // No mode model at all → fall back to the flat capability facet so behavior
    // is never LESS permissive than before CM1.
    capability_for(agent, version).map(|c| !c.plan_mode_only).unwrap_or(false)
}

/// The result of resolving a session feature/command (CM2) against the
/// mode-aware model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureResolution {
    /// The agent supports the feature via a mode with a known native entry
    /// mechanism — drive it.
    Available {
        /// The resolved mode id backing the feature.
        mode_id: String,
        /// The native entry mechanism (`None` for the default mode).
        entry: Option<ModeEntryMechanism>,
    },
    /// The agent has the mode/tool but no known native entry mechanism → a HARD
    /// failure carrying the capability reason (never silently skipped).
    EntryUnknown {
        /// The agent label for diagnostics.
        agent: &'static str,
        /// The requested feature/mode id.
        feature: String,
    },
    /// The agent genuinely does not offer the feature/mode → capability-derived
    /// feedback (agent, version, feature), never an opaque failure or a hang.
    Unsupported {
        /// The agent label for diagnostics.
        agent: &'static str,
        /// The requested feature/mode id.
        feature: String,
    },
}

/// Resolve a session feature (a mode id such as `plan`, or a tool/command such as
/// `/goal`, `/loop`) against `(agent, version)` using the mode-aware model — the
/// core of CM2's capability-derived feedback.
///
/// Resolution order:
/// - The feature names a MODE the agent offers with a known entry → `Available`.
/// - The feature names a mode the agent offers but with no known entry →
///   `EntryUnknown` (hard fail).
/// - The feature names a TOOL/command available in some mode the agent offers →
///   `Available` for that mode (its entry).
/// - Otherwise → `Unsupported`.
pub fn resolve_feature(
    agent: QuestionAgent,
    version: Option<&str>,
    feature: &str,
) -> FeatureResolution {
    let want = normalize_mode(feature);

    // 1. Direct mode match.
    if let Some(d) = mode_descriptor(agent, version, &want) {
        return match (&d.entry, d.mode_id == DEFAULT_MODE) {
            (Some(entry), _) => FeatureResolution::Available {
                mode_id: d.mode_id.to_string(),
                entry: Some(entry.clone()),
            },
            (None, true) => FeatureResolution::Available {
                mode_id: d.mode_id.to_string(),
                entry: None,
            },
            (None, false) => FeatureResolution::EntryUnknown {
                agent: agent.label(),
                feature: d.mode_id.to_string(),
            },
        };
    }

    // 2. Tool/command available in one of the agent's modes (match on the bare
    // name and the slash-prefixed form).
    let slashless = feature.trim_start_matches('/');
    for d in modes_for(agent, version) {
        let has = d
            .facets
            .tools
            .iter()
            .any(|t| *t == feature || t.trim_start_matches('/') == slashless);
        if has {
            return match &d.entry {
                Some(entry) => FeatureResolution::Available {
                    mode_id: d.mode_id.to_string(),
                    entry: Some(entry.clone()),
                },
                None => FeatureResolution::Available {
                    mode_id: d.mode_id.to_string(),
                    entry: None,
                },
            };
        }
    }

    FeatureResolution::Unsupported {
        agent: agent.label(),
        feature: feature.to_string(),
    }
}

/// Lower-case + trim a mode/feature id for matching.
fn normalize_mode(mode_id: &str) -> String {
    mode_id.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_on_agent_version_mode() {
        // A mode-gated tool (Codex request_user_input) is available ONLY in plan.
        assert!(mode_offers_tool(
            QuestionAgent::Codex,
            None,
            "plan",
            "request_user_input"
        ));
        assert!(!mode_offers_tool(
            QuestionAgent::Codex,
            None,
            "default",
            "request_user_input"
        ));
        // Mode ids are normalized (case/space-insensitive).
        assert!(mode_offers_tool(
            QuestionAgent::Codex,
            None,
            "  Plan ",
            "request_user_input"
        ));
        // A non-Codex agent's always-available tool lives in its default mode.
        assert!(mode_offers_tool(
            QuestionAgent::Claude,
            None,
            "default",
            "AskUserQuestion"
        ));
        // Qwen's captured default-mode question tool is not Gemini's `ask_user`.
        assert!(mode_offers_tool(
            QuestionAgent::Qwen,
            Some("0.14.5"),
            "default",
            "ask_user_question"
        ));
        assert!(!mode_offers_tool(
            QuestionAgent::Qwen,
            Some("0.14.5"),
            "default",
            "ask_user"
        ));
    }

    #[test]
    fn question_available_reproduces_plan_gate() {
        // Codex: false in default, true in plan.
        assert!(!question_available_in_mode(
            QuestionAgent::Codex,
            None,
            AgentMode::Default
        ));
        assert!(question_available_in_mode(
            QuestionAgent::Codex,
            None,
            AgentMode::Plan
        ));
        // Non-plan-gated agent: available in every mode (plan falls back).
        for mode in [AgentMode::Default, AgentMode::Plan] {
            assert!(question_available_in_mode(
                QuestionAgent::Gemini,
                None,
                mode
            ));
        }
    }

    #[test]
    fn resolve_feature_covers_available_hardfail_unsupported() {
        // Codex plan → Available with the launch-flag entry.
        match resolve_feature(QuestionAgent::Codex, None, "plan") {
            FeatureResolution::Available {
                mode_id,
                entry: Some(_),
            } => assert_eq!(mode_id, "plan"),
            other => panic!("expected Available with entry, got {other:?}"),
        }
        // Claude plan → EntryUnknown (mode exists, native entry not captured).
        assert!(matches!(
            resolve_feature(QuestionAgent::Claude, None, "plan"),
            FeatureResolution::EntryUnknown { .. }
        ));
        // Copilot plan → Unsupported (no such mode).
        assert!(matches!(
            resolve_feature(QuestionAgent::Copilot, None, "plan"),
            FeatureResolution::Unsupported { .. }
        ));
        // A tool/command routed to its mode (Codex request_user_input → plan).
        assert!(matches!(
            resolve_feature(QuestionAgent::Codex, None, "request_user_input"),
            FeatureResolution::Available { .. }
        ));
    }

    #[test]
    fn every_supported_agent_has_a_default_mode() {
        for &agent in QuestionAgent::ALL {
            assert!(
                mode_descriptor(agent, None, DEFAULT_MODE).is_some(),
                "{} must have a default mode descriptor",
                agent.label()
            );
        }
    }
}
