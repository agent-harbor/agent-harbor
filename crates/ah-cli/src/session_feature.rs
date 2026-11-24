// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability-model-derived resolution for the `ah session <feature>` commands
//! (Agent-Capability-Model **CM2**): `ah session plan`, `ah session goal`,
//! `ah session loop`, and the general `ah session mode <modeId>`.
//!
//! Each command resolves the running session's agent + version and looks the
//! feature up in the mode-aware capability model
//! ([`ah_scenario_format::agent_question::modes`]). When the feature is available
//! it drives the running agent's mode/tool over the active transport; when it is
//! not, it reports a CLEAR capability-derived message naming the agent, version,
//! and feature (and, where relevant, the mode/transport) and exits non-zero —
//! never failing opaquely or hanging.
//!
//! This module is the pure, unit-testable core (resolution + message + exit
//! semantics); the dispatch in `session_cmd.rs` fetches the session and drives
//! the resolved action.

use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::modes::{FeatureResolution, resolve_feature};
use ah_scenario_format::agent_question::{ModeEntryMechanism, QuestionAgent};

/// The AH loop-driver features (Long-Horizon-Task-Execution) exposed as session
/// commands. These are AH-orchestrated, not native agent modes.
pub const GOAL_FEATURE: &str = "goal";
pub const LOOP_FEATURE: &str = "loop";

/// Map a supported [`AgentSoftware`] to its [`QuestionAgent`] capability axis.
/// Cloud / ACP-bridge agents have no native mode-driving surface → `None`.
pub fn question_agent_of(software: AgentSoftware) -> Option<QuestionAgent> {
    Some(match software {
        AgentSoftware::Codex => QuestionAgent::Codex,
        AgentSoftware::Claude => QuestionAgent::Claude,
        AgentSoftware::Copilot => QuestionAgent::Copilot,
        AgentSoftware::Gemini => QuestionAgent::Gemini,
        AgentSoftware::Opencode => QuestionAgent::OpenCode,
        AgentSoftware::Qwen => QuestionAgent::Qwen,
        AgentSoftware::CursorCli => QuestionAgent::Cursor,
        AgentSoftware::Goose => QuestionAgent::Goose,
        AgentSoftware::Grok => QuestionAgent::Grok,
        AgentSoftware::Amp => QuestionAgent::Amp,
        AgentSoftware::AntiGravity => QuestionAgent::AntiGravity,
        AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules
        | AgentSoftware::Antigravity
        | AgentSoftware::Cursor => return None,
        // Muse's question capability axis (MSP `request_user_input`) joins
        // `QuestionAgent` with its campaign's M8.
        AgentSoftware::Muse => return None,
        // ZCode's (its `AskUserQuestion` tool and `--mode plan`) joins
        // `QuestionAgent` with its campaign's M12.
        AgentSoftware::Zcode => return None,
        // MiniMax Code's (its `ask_user` tool and Plan Mode) joins
        // `QuestionAgent` with its campaign's M12.
        AgentSoftware::MinimaxCode => return None,
    })
}

/// The concrete action a Drive outcome will perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureAction {
    /// Enter a native agent mode via a transport-driveable entry mechanism
    /// (slash command / key chord / ACP set_mode).
    EnterMode {
        /// The resolved mode id.
        mode_id: String,
        /// The native entry mechanism to drive over the active transport.
        mechanism: ModeEntryMechanism,
    },
    /// Drive an AH loop-driver feature (persistent objective / loop) on the
    /// session — sent over the active transport (the session prompt seam).
    LoopDriver {
        /// The feature id (`goal` / `loop`).
        feature: String,
        /// The objective text for `goal` (empty for `loop`).
        objective: String,
    },
}

/// The result of resolving an `ah session <feature>` command against the
/// capability model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionFeatureOutcome {
    /// The feature is available — drive `action` over the active transport.
    Drive(FeatureAction),
    /// The mode exists but its native entry is launch-time only, so it cannot be
    /// switched on a running session (capability + transport-derived message).
    LaunchTimeOnly {
        /// The human-readable capability message.
        message: String,
    },
    /// The agent has the mode but Agent Harbor has no recorded native entry
    /// mechanism for this version (hard, non-opaque failure).
    EntryUnknown {
        /// The human-readable capability message.
        message: String,
    },
    /// The agent genuinely does not support the feature (capability-derived
    /// message naming agent, version, feature).
    Unsupported {
        /// The human-readable capability message.
        message: String,
    },
}

impl SessionFeatureOutcome {
    /// Whether the feature resolved to a driveable action.
    pub fn is_drive(&self) -> bool {
        matches!(self, SessionFeatureOutcome::Drive(_))
    }

    /// The capability-derived message for a non-drive outcome.
    pub fn message(&self) -> Option<&str> {
        match self {
            SessionFeatureOutcome::Drive(_) => None,
            SessionFeatureOutcome::LaunchTimeOnly { message }
            | SessionFeatureOutcome::EntryUnknown { message }
            | SessionFeatureOutcome::Unsupported { message } => Some(message),
        }
    }

    /// The process exit code: 0 for a driveable feature, non-zero otherwise.
    pub fn exit_code(&self) -> i32 {
        if self.is_drive() { 0 } else { 1 }
    }
}

/// Resolve an `ah session <feature>` command against the capability model.
///
/// `feature` is a mode id (`plan`, `default`, an arbitrary `mode <id>`) or an AH
/// loop-driver feature (`goal`, `loop`). `objective` is the goal text for
/// `ah session goal "<objective>"` (ignored otherwise).
pub fn resolve_session_feature(
    software: AgentSoftware,
    version: &str,
    feature: &str,
    objective: &str,
) -> SessionFeatureOutcome {
    let feature_norm = feature.trim().to_ascii_lowercase();

    let Some(agent) = question_agent_of(software) else {
        return SessionFeatureOutcome::Unsupported {
            message: format!(
                "{software} ({version}) is a cloud / ACP-bridge agent with no native \
                 mode-driving surface; `ah session {feature_norm}` is unavailable for it"
            ),
        };
    };

    match resolve_feature(agent, Some(version), &feature_norm) {
        FeatureResolution::Available { mode_id, entry } => match entry {
            // Launch-time-only entry (e.g. Codex Plan via a launch flag): cannot
            // switch a running session — say so, with the flag, and exit non-zero.
            Some(ModeEntryMechanism::LaunchFlag(flag)) => SessionFeatureOutcome::LaunchTimeOnly {
                message: format!(
                    "{} ({version}) enters `{feature_norm}` ({mode_id} mode) only at launch, via \
                     `{flag}`; it cannot be switched on an already-running session — relaunch the \
                     session with this flag to use it",
                    agent.label()
                ),
            },
            // A transport-driveable native mode-switch.
            Some(mechanism) => {
                SessionFeatureOutcome::Drive(FeatureAction::EnterMode { mode_id, mechanism })
            }
            // No entry needed. An AH loop-driver feature drives via the session
            // prompt seam; the plain default mode is a no-op "already there".
            None => {
                if feature_norm == GOAL_FEATURE || feature_norm == LOOP_FEATURE {
                    SessionFeatureOutcome::Drive(FeatureAction::LoopDriver {
                        feature: feature_norm.clone(),
                        objective: objective.to_string(),
                    })
                } else {
                    SessionFeatureOutcome::Drive(FeatureAction::EnterMode {
                        mode_id,
                        // The default mode needs no entry; represented as an empty
                        // slash command the drive path treats as a no-op.
                        mechanism: ModeEntryMechanism::SlashCommand(""),
                    })
                }
            }
        },
        FeatureResolution::EntryUnknown { agent, feature } => SessionFeatureOutcome::EntryUnknown {
            message: format!(
                "{agent} has a `{feature}` mode but Agent Harbor has no recorded native entry \
                 mechanism for version {version} — it cannot be driven (tracked for the \
                 capability-model upkeep workflow)"
            ),
        },
        FeatureResolution::Unsupported { agent, feature } => SessionFeatureOutcome::Unsupported {
            message: format!(
                "{agent} ({version}) does not support `{feature}` — no such mode or tool in its \
                 capability model"
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CM2 verification: `ah session goal` drives a goal-capable agent (Codex)
    /// into its persistent-objective loop via the (AH loop-driver) mechanism.
    #[test]
    #[serial_test::parallel(env)]
    fn test_ah_session_goal_drives_supported_agent() {
        let outcome = resolve_session_feature(
            AgentSoftware::Codex,
            "0.128.0",
            GOAL_FEATURE,
            "Ship the billing API",
        );
        match outcome {
            SessionFeatureOutcome::Drive(FeatureAction::LoopDriver {
                ref feature,
                ref objective,
            }) => {
                assert_eq!(feature, "goal");
                assert_eq!(objective, "Ship the billing API");
            }
            other => panic!("expected goal Drive(LoopDriver), got {other:?}"),
        }
        assert_eq!(outcome.exit_code(), 0);

        // `ah session loop` likewise drives for a resume-capable agent.
        assert!(
            resolve_session_feature(AgentSoftware::Claude, "2.1.77", LOOP_FEATURE, "").is_drive()
        );
    }

    /// CM2 verification: an `ah session <feature>` command against an agent that
    /// lacks the feature reports a clear capability-derived message (agent,
    /// version, feature) and exits non-zero.
    #[test]
    #[serial_test::parallel(env)]
    fn test_ah_session_feature_unsupported_reports_capability_message() {
        // Copilot has no Plan mode.
        let outcome = resolve_session_feature(AgentSoftware::Copilot, "0.0.339", "plan", "");
        assert!(!outcome.is_drive());
        assert_ne!(outcome.exit_code(), 0);
        let msg = outcome.message().expect("capability message");
        assert!(msg.contains("Copilot"), "message names the agent: {msg}");
        assert!(msg.contains("0.0.339"), "message names the version: {msg}");
        assert!(msg.contains("plan"), "message names the feature: {msg}");

        // Gemini is not resume-capable → no AH loop-driver `goal` feature.
        let g = resolve_session_feature(AgentSoftware::Gemini, "0.3.0", GOAL_FEATURE, "obj");
        assert!(matches!(g, SessionFeatureOutcome::Unsupported { .. }));
        assert_ne!(g.exit_code(), 0);
        assert!(g.message().unwrap().contains("goal"));

        // A cloud agent has no native mode-driving surface.
        let c = resolve_session_feature(AgentSoftware::CloudJules, "latest", "plan", "");
        assert!(matches!(c, SessionFeatureOutcome::Unsupported { .. }));
        assert_ne!(c.exit_code(), 0);
    }

    /// Codex Plan mode is launch-time only → a running session cannot switch it.
    #[test]
    #[serial_test::parallel(env)]
    fn codex_plan_on_running_session_is_launch_time_only() {
        let outcome = resolve_session_feature(AgentSoftware::Codex, "0.128.0", "plan", "");
        match &outcome {
            SessionFeatureOutcome::LaunchTimeOnly { message } => {
                assert!(message.contains("Plan") || message.contains("plan"));
                assert!(message.contains("launch"));
            }
            other => panic!("expected LaunchTimeOnly, got {other:?}"),
        }
        assert_ne!(outcome.exit_code(), 0);
    }

    /// Claude Plan mode has no recorded native entry → EntryUnknown (hard, clear).
    #[test]
    #[serial_test::parallel(env)]
    fn claude_plan_entry_unknown_is_reported() {
        let outcome = resolve_session_feature(AgentSoftware::Claude, "2.1.77", "plan", "");
        assert!(matches!(
            outcome,
            SessionFeatureOutcome::EntryUnknown { .. }
        ));
        assert_ne!(outcome.exit_code(), 0);
    }
}
