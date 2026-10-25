// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AHR import capability of each agent: how an Agent Harbor recording
//! (AHR) is turned into something the agent can continue
//! (`specs/Agent-Session-Supervision.md` §7.3, "Target execution profile and
//! capability"; `specs/Fleet-Session-Archive.md` §5, "Resume").
//!
//! The capability does not convert anything itself. The conversion is the
//! production [`ah_core::AgentSessionWriter`] of the agent, the same one the
//! session forker registers ([`crate::session_writer_registry`]); this module
//! only says, per agent, which of the import modes of
//! [`AhrImportMode`] that conversion provides and where its result goes:
//!
//! | Agent | Mode | Result |
//! |---|---|---|
//! | Claude Code | `native` | installed in `$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl`; `claude --resume <id>` |
//! | Codex | `native` | installed in `$CODEX_HOME/sessions/…/rollout-…-<thread>.jsonl`; `codex resume <thread>` |
//! | goose, opencode, Gemini CLI, Qwen Code, Grok Build | `structured_context` | the agent's own session file (its prior turns and tool results, structured), written to a file the caller names; nothing is installed |
//!
//! `native` means Agent Harbor constructs the target-native session in the
//! agent's own store, so the agent resumes it by ID. `structured_context`
//! means the history is handed over as the agent's own structured prior turns
//! and tool results, in its session format, without placing it in the
//! agent's store: goose and opencode keep one database for every session,
//! and Agent Harbor imports into it only through the launcher that runs the
//! agent (`ah <agent> --resume-session-file`, [`crate::resumed_session`]).
//!
//! Agents that cannot continue anything a writer produces have no
//! capability: AntiGravity (`agy` resumes only its own `conversations/<id>.db`
//! store), and the read-only formats (Copilot, Cursor, VS Code Copilot Chat,
//! Windsurf, Zed), which have no writer at all.

use ah_core::AgentType;
use ah_domain_types::AhrImportMode;
use serde::Serialize;

/// What an agent can do with an AHR: the import mode its session writer
/// provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AhrImportCapability {
    /// The import mode ([`AhrImportMode::Native`] or
    /// [`AhrImportMode::StructuredContext`]; no agent offers `replay`).
    pub mode: AhrImportMode,
    /// Whether the result is installed in the agent's own session store, so
    /// the agent resumes it by ID. True exactly for `native`.
    pub installs_in_native_store: bool,
    /// Whether the conversion keeps the source agent's tool names. Always
    /// true today: no writer maps a tool name to the target agent's tools.
    pub keeps_source_tool_names: bool,
}

impl AhrImportCapability {
    const NATIVE: Self = Self {
        mode: AhrImportMode::Native,
        installs_in_native_store: true,
        keeps_source_tool_names: true,
    };

    const STRUCTURED_CONTEXT: Self = Self {
        mode: AhrImportMode::StructuredContext,
        installs_in_native_store: false,
        keeps_source_tool_names: true,
    };
}

/// The AHR import capability of `agent`, or `None` when nothing Agent Harbor
/// writes can be continued by it (see the module documentation).
pub fn ahr_import_capability(agent: &AgentType) -> Option<AhrImportCapability> {
    match agent {
        AgentType::ClaudeCode | AgentType::Codex => Some(AhrImportCapability::NATIVE),
        AgentType::Goose | AgentType::OpenCode | AgentType::Gemini | AgentType::Qwen => {
            Some(AhrImportCapability::STRUCTURED_CONTEXT)
        }
        #[cfg(feature = "grok-build")]
        AgentType::Grok => Some(AhrImportCapability::STRUCTURED_CONTEXT),
        _ => None,
    }
}

/// Why `agent` has no AHR import capability, for an error that names the
/// alternative.
pub fn ahr_import_unsupported_reason(agent: &AgentType) -> &'static str {
    match agent {
        AgentType::AntiGravity => {
            "agy resumes a conversation only from its own conversations/<id>.db store, which \
             Agent Harbor does not write"
        }
        AgentType::Copilot
        | AgentType::Cursor
        | AgentType::CopilotChat
        | AgentType::Windsurf
        | AgentType::Zed => "Agent Harbor reads this agent's sessions but has no writer for them",
        _ => "Agent Harbor has no session writer for this agent",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table of the module documentation, which
    /// `specs/Agent-Session-Supervision.md` §7.3 states: Claude Code and Codex
    /// are `native` and installed; the other writer agents are
    /// `structured_context` and not installed; agy and the read-only formats
    /// have none.
    #[test]
    #[serial_test::parallel(env)]
    fn capabilities_follow_the_spec_table() {
        for agent in [AgentType::ClaudeCode, AgentType::Codex] {
            let capability = ahr_import_capability(&agent).expect("native agent");
            assert_eq!(capability.mode, AhrImportMode::Native, "{agent:?}");
            assert!(capability.installs_in_native_store, "{agent:?}");
        }
        for agent in [
            AgentType::Goose,
            AgentType::OpenCode,
            AgentType::Gemini,
            AgentType::Qwen,
        ] {
            let capability = ahr_import_capability(&agent).expect("structured-context agent");
            assert_eq!(
                capability.mode,
                AhrImportMode::StructuredContext,
                "{agent:?}"
            );
            assert!(!capability.installs_in_native_store, "{agent:?}");
        }
        #[cfg(feature = "grok-build")]
        assert_eq!(
            ahr_import_capability(&AgentType::Grok).map(|c| c.mode),
            Some(AhrImportMode::StructuredContext)
        );
        for agent in [
            AgentType::AntiGravity,
            AgentType::Copilot,
            AgentType::Cursor,
            AgentType::CopilotChat,
            AgentType::Windsurf,
            AgentType::Zed,
        ] {
            assert_eq!(ahr_import_capability(&agent), None, "{agent:?}");
            assert!(!ahr_import_unsupported_reason(&agent).is_empty());
        }
    }
}
