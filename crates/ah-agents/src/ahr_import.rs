// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AHR import capability of each agent: how an Agent Harbor recording
//! (AHR) is turned into something the agent can continue
//! (`specs/Agent-Session-Supervision.md` §7.3, "Target execution profile and
//! capability"; `specs/Fleet-Session-Archive.md` §5, "Resume").
//!
//! The capability does not convert anything itself. The conversion is the
//! production [`ah_core::AgentSessionWriter`] of the agent, the same one the
//! session forker registers ([`crate::session_writer_registry`]). What the
//! conversion provides is read from the agent's native-CLI entry in the
//! versioned recovery capability registry ([`ah_recovery_capability`]),
//! whose `ahr_import` declaration is the single source of the import mode,
//! the target's context limit and its compaction behaviour. An agent is a
//! continuation target only when that entry declares an import **and** the
//! production registration has a writer for it; a writer alone (AntiGravity)
//! never makes one:
//!
//! | Agent | Mode | Result |
//! |---|---|---|
//! | Claude Code | `native` | installed in `$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl`; `claude --resume <id>` |
//! | Codex | `native` | installed in `$CODEX_HOME/sessions/…/rollout-…-<thread>.jsonl`; `codex resume <thread>` |
//! | Grok Build | `native` | installed in `$GROK_HOME/sessions/<encoded cwd>/<id>/`, with its row in the shared search index ([`crate::grok_session::GrokSessionStore`]); `grok --resume <id>` |
//! | goose, opencode, Gemini CLI, Qwen Code | `structured_context` | the agent's own session file (its prior turns and tool results, structured), written to a file the caller names; nothing is installed |
//!
//! `native` means Agent Harbor constructs the target-native session in the
//! agent's own store, under a fresh native ID, so the agent resumes it by ID.
//! Grok Build's import is installed by the operator's provisional decision of
//! 2026-11-15 (`specs/Agent-Session-Supervision.md` §7.3). `structured_context`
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
//!
//! The preflight is fail-closed where §7.3 asks for an approval.
//! [`continuation_target`] refuses an agent without a capability before
//! anything is read, and
//! [`AhrImportCapability::admit_under_default_context_policy`] applies the
//! §7.3 default context policy to what reading the AHR showed. §7.3
//! requires an explicit approval only for a `structured_context` or
//! `replay` result that omits, summarizes or changes recorded context, so:
//! a `native` import is admitted, and its losses are reported in the
//! coverage, not refused; a `replay` result, and a lossy `structured_context`
//! result, are refused (no approval input exists yet); a `structured_context`
//! history that cannot be shown to fit the target's context limit is
//! refused. Both run before anything is written or allocated.

use std::collections::BTreeMap;

use ah_core::{AgentType, ObservedEventTimeline};
use ah_domain_types::AhrImportMode;
use ah_recovery_capability::{AhrImportDeclaration, Backend, Declared, VersionRange, registry};
use serde::Serialize;

use crate::session_writer_registry::{
    ToolNameMapping, WriterFidelity, WriterLoss, has_production_session_writer,
    production_writer_fidelity,
};

/// What an agent can do with an AHR, versioned by the recovery capability
/// registry entry it is read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AhrImportCapability {
    /// The import mode ([`AhrImportMode::Native`] or
    /// [`AhrImportMode::StructuredContext`]; no agent offers `replay`).
    pub mode: AhrImportMode,
    /// Whether the result is installed in the agent's own session store, so
    /// the agent resumes it by ID. True exactly for `native`.
    pub installs_in_native_store: bool,
    /// Whether the conversion keeps the source agent's tool names: true
    /// exactly when [`Self::tool_names`] is [`ToolNameMapping::Identity`].
    pub keeps_source_tool_names: bool,
    /// How the production writer names tool calls.
    pub tool_names: ToolNameMapping,
    /// The revision of the registry entry this capability was read from
    /// (`<key>#r<n>+sha256:<hex>`, `RecoveryCapability::revision_id`).
    pub registry_revision: String,
    /// The agent versions that entry was tested on.
    pub tested_versions: VersionRange,
    /// The most history tokens the target holds before it compacts or
    /// truncates it, when a source states it.
    pub context_limit_tokens: Declared<u64>,
    /// Whether the target compacts its history by itself.
    pub target_compaction: Declared<String>,
    /// Whether the conversion itself compacts or summarizes history. Always
    /// false: no writer summarizes what it emits.
    pub writer_compacts: bool,
    /// What the production writer loses of the history the target model
    /// receives (thinking, observed side effects, reordered text). An import
    /// whose history holds any of it is lossy.
    pub writer_losses: Vec<WriterLoss>,
}

impl AhrImportCapability {
    /// The capability an entry of `revision` tested on `versions` declares.
    fn from_declaration(
        declaration: &AhrImportDeclaration,
        registry_revision: String,
        tested_versions: VersionRange,
        writer: &WriterFidelity,
    ) -> Self {
        let tool_names = writer.tool_names;
        Self {
            mode: declaration.mode,
            installs_in_native_store: declaration.mode == AhrImportMode::Native,
            keeps_source_tool_names: tool_names == ToolNameMapping::Identity,
            tool_names,
            registry_revision,
            tested_versions,
            context_limit_tokens: declaration.context_limit_tokens.clone(),
            target_compaction: declaration.target_compaction.clone(),
            writer_compacts: false,
            writer_losses: writer.losses.to_vec(),
        }
    }

    /// The events of `timeline` the production writer would lose, by loss.
    pub fn losses_in(&self, timeline: &ObservedEventTimeline) -> BTreeMap<WriterLoss, usize> {
        WriterLoss::count_in(&self.writer_losses, timeline)
    }

    /// Judge one import of this capability under the §7.3 default context
    /// policy. §7.3 requires an explicit approval only for a
    /// `structured_context` or `replay` result that omits, summarizes or
    /// changes recorded context; no approval input exists yet, so those are
    /// refused. A `native` import is admitted whatever it loses: §7.3 says
    /// only that `native` is not assumed lossless, so its losses and its
    /// undeclared context limit are reported in the coverage
    /// ([`AhrImportCapability::writer_losses`], `AhrReadCoverage`), and the
    /// archived resume of a Claude Code or Codex session keeps working.
    ///
    /// # Errors
    ///
    /// The first [`AhrImportRefusal`] that applies, in this order: `replay`;
    /// then, for `structured_context` only: lossy, context limit undeclared,
    /// history not shown to fit.
    pub fn admit_under_default_context_policy(
        &self,
        agent: &AgentType,
        fidelity: &AhrImportFidelity,
    ) -> Result<(), AhrImportRefusal> {
        let agent = agent.display_name().to_string();
        match self.mode {
            AhrImportMode::Replay => {
                return Err(AhrImportRefusal::ReplayWithoutApproval { agent });
            }
            AhrImportMode::Native => return Ok(()),
            AhrImportMode::StructuredContext => {}
        }
        if !fidelity.lossless || self.writer_compacts {
            return Err(AhrImportRefusal::LossyWithoutApproval { agent });
        }
        let limit = match &self.context_limit_tokens {
            Declared::Declared { value } => *value,
            Declared::Undeclared { reason } => {
                return Err(AhrImportRefusal::ContextLimitUndeclared {
                    agent,
                    reason: reason.clone(),
                });
            }
        };
        match fidelity.history_tokens {
            Some(tokens) if tokens <= limit => Ok(()),
            history_tokens => Err(AhrImportRefusal::ContextFitUnproven {
                agent,
                limit,
                history_tokens,
            }),
        }
    }
}

/// What reading one AHR prefix for a target showed, for
/// [`AhrImportCapability::admit_under_default_context_policy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AhrImportFidelity {
    /// Every agent event of the prefix reaches the history the target model
    /// receives: the read left nothing out and the writer omits none of it
    /// (`AhrReadCoverage::lossless` in `ah-cli`).
    pub lossless: bool,
    /// The size of the covered history in the target model's tokens, when
    /// measured. Nothing measures it yet.
    pub history_tokens: Option<u64>,
}

/// Why an AHR import was refused before anything was written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AhrImportRefusal {
    /// The agent is not a continuation target.
    #[error("{agent} is not an AHR continuation target: {reason}")]
    Unsupported { agent: String, reason: String },
    /// A `replay` result is best-effort by definition and needs an explicit
    /// developer approval, which no request carries yet.
    #[error(
        "a replay import into {agent} is best-effort and needs an explicit approval, which no \
         request can carry yet"
    )]
    ReplayWithoutApproval { agent: String },
    /// The result would omit recorded context, and no approval allows it.
    #[error(
        "the import into {agent} is lossy (part of the recording does not reach the session) and \
         the default context policy requires an explicit approval, which no request can carry yet"
    )]
    LossyWithoutApproval { agent: String },
    /// No source states the target's context limit, so the target may
    /// compact the history it is given.
    #[error(
        "{agent} may compact the imported history: its context limit is not declared ({reason})"
    )]
    ContextLimitUndeclared { agent: String, reason: String },
    /// The history is not shown to fit the declared limit.
    #[error(
        "the imported history is not shown to fit {agent}'s context limit of {limit} tokens \
         (history: {history_tokens:?} tokens)"
    )]
    ContextFitUnproven {
        agent: String,
        limit: u64,
        history_tokens: Option<u64>,
    },
}

/// The AHR import capability of `agent`, or `None` when nothing Agent Harbor
/// writes can be continued by it (see the module documentation): its
/// native-CLI registry entry declares no import, or the production
/// registration has no writer for it in this build.
pub fn ahr_import_capability(agent: &AgentType) -> Option<AhrImportCapability> {
    ahr_import_capability_for_version(agent, None)
}

/// [`ahr_import_capability`] for the target version the session is written
/// for (`--target-version`, or the installed binary's): the registry entry
/// whose tested range holds that version, so the import runs under the
/// revision a probe of that binary selects. Without a version, or for one no
/// range holds, it is the classification's, as [`ahr_import_capability`].
pub fn ahr_import_capability_for_version(
    agent: &AgentType,
    target_version: Option<&str>,
) -> Option<AhrImportCapability> {
    let software = agent.software()?;
    let registry = registry();
    let classification = registry.classification(software, Backend::NativeCli).ok()?;
    let entry = target_version
        .and_then(ah_domain_types::agent_version::parse_agent_version)
        .and_then(|version| registry.entry_for_version(software, Backend::NativeCli, &version).ok())
        .unwrap_or(classification);
    let declaration = entry.ahr_import.as_ref()?;
    if !has_production_session_writer(agent) {
        return None;
    }
    let writer = production_writer_fidelity(agent)?;
    Some(AhrImportCapability::from_declaration(
        declaration,
        entry.revision_id(),
        entry.key.versions.clone(),
        &writer,
    ))
}

/// Every agent advertised as an AHR continuation target: those with an
/// [`ahr_import_capability`], in `AgentSoftware::all()` order.
pub fn advertised_continuation_targets() -> Vec<AgentType> {
    let mut targets: Vec<AgentType> = ah_domain_types::AgentSoftware::all()
        .iter()
        .filter_map(|software| AgentType::from_software(*software))
        .filter(|agent| ahr_import_capability(agent).is_some())
        .collect();
    targets.dedup();
    targets
}

/// The capability of `agent` as a continuation target, or the refusal a
/// preflight reports before it reads or writes anything (§7.3: "Unsupported
/// targets fail preflight"). The caller then reads the AHR and judges the
/// import with [`AhrImportCapability::admit_under_default_context_policy`].
///
/// # Errors
///
/// [`AhrImportRefusal::Unsupported`], naming why, for an agent without a
/// capability.
pub fn continuation_target(agent: &AgentType) -> Result<AhrImportCapability, AhrImportRefusal> {
    ahr_import_capability(agent).ok_or_else(|| AhrImportRefusal::Unsupported {
        agent: agent.display_name().to_string(),
        reason: ahr_import_unsupported_reason(agent).to_string(),
    })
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
    /// `specs/Agent-Session-Supervision.md` §7.3 states: Claude Code, Codex
    /// and Grok Build are `native` and installed; the other writer agents are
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
        {
            let grok = ahr_import_capability(&AgentType::Grok).expect("grok");
            assert_eq!(grok.mode, AhrImportMode::Native);
            assert!(grok.installs_in_native_store);
        }
        #[cfg(not(feature = "grok-build"))]
        assert_eq!(ahr_import_capability(&AgentType::Grok), None);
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

    fn capability_with_limit(agent: &AgentType, limit: Declared<u64>) -> AhrImportCapability {
        let mut capability = ahr_import_capability(agent).expect("a continuation target");
        capability.context_limit_tokens = limit;
        capability
    }

    /// The decision table of the default context policy for a
    /// `structured_context` target (goose), every row: the one admitted
    /// import needs a lossless read, a declared limit and a measured history
    /// within it. The registry declares no limit, so the admitted row is
    /// reachable only with a limit set here; the production data's refusal
    /// is `test_session_supervision_ahr_import_capability_registry`'s.
    #[test]
    #[serial_test::parallel(env)]
    fn the_default_context_policy_admits_only_a_lossless_structured_history_that_fits() {
        let agent = AgentType::Goose;
        assert_eq!(
            ahr_import_capability(&agent).map(|c| c.mode),
            Some(AhrImportMode::StructuredContext)
        );
        let fits = AhrImportFidelity {
            lossless: true,
            history_tokens: Some(1_000),
        };
        let declared = capability_with_limit(&agent, Declared::of(1_000));
        assert_eq!(
            declared.admit_under_default_context_policy(&agent, &fits),
            Ok(())
        );
        let too_big = AhrImportFidelity {
            history_tokens: Some(1_001),
            ..fits
        };
        assert!(matches!(
            declared.admit_under_default_context_policy(&agent, &too_big),
            Err(AhrImportRefusal::ContextFitUnproven {
                limit: 1_000,
                history_tokens: Some(1_001),
                ..
            })
        ));
        let unmeasured = AhrImportFidelity {
            history_tokens: None,
            ..fits
        };
        assert!(matches!(
            declared.admit_under_default_context_policy(&agent, &unmeasured),
            Err(AhrImportRefusal::ContextFitUnproven {
                history_tokens: None,
                ..
            })
        ));
        // A lossy read is refused before the limit is looked at.
        let lossy = AhrImportFidelity {
            lossless: false,
            ..fits
        };
        assert!(matches!(
            declared.admit_under_default_context_policy(&agent, &lossy),
            Err(AhrImportRefusal::LossyWithoutApproval { .. })
        ));
        let mut compacting = declared.clone();
        compacting.writer_compacts = true;
        assert!(matches!(
            compacting.admit_under_default_context_policy(&agent, &fits),
            Err(AhrImportRefusal::LossyWithoutApproval { .. })
        ));
        let mut replay = declared.clone();
        replay.mode = AhrImportMode::Replay;
        assert!(matches!(
            replay.admit_under_default_context_policy(&agent, &fits),
            Err(AhrImportRefusal::ReplayWithoutApproval { .. })
        ));
        let undeclared = capability_with_limit(&agent, Declared::undeclared("no source"));
        assert!(matches!(
            undeclared.admit_under_default_context_policy(&agent, &fits),
            Err(AhrImportRefusal::ContextLimitUndeclared { .. })
        ));
    }

    /// §7.3 asks for an approval only for `structured_context` and `replay`
    /// results, so a `native` import (Claude Code, Codex) is admitted even
    /// when it is lossy, its limit is undeclared and its size unmeasured; the
    /// losses are reported, not refused. Archived resume of those agents
    /// depends on it.
    #[test]
    #[serial_test::parallel(env)]
    fn the_default_context_policy_admits_a_native_import_and_reports_its_losses() {
        let lossy_unmeasured = AhrImportFidelity {
            lossless: false,
            history_tokens: None,
        };
        for agent in [AgentType::ClaudeCode, AgentType::Codex] {
            let capability = ahr_import_capability(&agent).expect("native target");
            assert_eq!(capability.mode, AhrImportMode::Native, "{agent:?}");
            assert!(
                matches!(capability.context_limit_tokens, Declared::Undeclared { .. }),
                "{agent:?}: the registry declares no limit"
            );
            assert!(
                !capability.writer_losses.is_empty(),
                "{agent:?}: the writer's losses stay reported"
            );
            assert_eq!(
                capability.admit_under_default_context_policy(&agent, &lossy_unmeasured),
                Ok(()),
                "{agent:?}"
            );
            let mut compacting = capability.clone();
            compacting.writer_compacts = true;
            assert_eq!(
                compacting.admit_under_default_context_policy(&agent, &lossy_unmeasured),
                Ok(()),
                "{agent:?}"
            );
        }
    }

    /// The omissions of an import are the timeline events whose content the
    /// writer declares it leaves out: Claude Code's writer drops thinking,
    /// Grok Build's keeps it; both drop an observed file modification.
    #[test]
    #[serial_test::parallel(env)]
    fn omissions_count_the_content_the_writer_leaves_out() {
        use ah_core::{ObservedEvent, ObservedEventKind, SessionMetadata};
        let mut timeline = ObservedEventTimeline::new(
            AgentType::ClaudeCode,
            SessionMetadata::new("s".to_string(), std::path::PathBuf::from("/w")),
        );
        for (index, kind) in [
            ObservedEventKind::UserMessage {
                content: "go".to_string(),
            },
            ObservedEventKind::AgentMessage {
                content: "hmm".to_string(),
                is_thinking: true,
            },
            ObservedEventKind::AgentMessage {
                content: "done".to_string(),
                is_thinking: false,
            },
        ]
        .into_iter()
        .enumerate()
        {
            timeline.push_event(ObservedEvent::new(format!("e{index}"), kind, index as u64));
        }
        let claude = ahr_import_capability(&AgentType::ClaudeCode).expect("claude");
        assert_eq!(
            claude.losses_in(&timeline),
            BTreeMap::from([(WriterLoss::Thinking, 1)])
        );
        #[cfg(feature = "grok-build")]
        assert!(
            ahr_import_capability(&AgentType::Grok)
                .expect("grok")
                .losses_in(&timeline)
                .is_empty()
        );
    }

    /// An agent without a capability is refused as a continuation target,
    /// naming why; a writer alone (agy) does not make one.
    #[test]
    #[serial_test::parallel(env)]
    fn agents_without_a_capability_are_not_continuation_targets() {
        for agent in [
            AgentType::AntiGravity,
            AgentType::Cursor,
            AgentType::Muse,
            AgentType::Zcode,
            AgentType::MinimaxCode,
        ] {
            match continuation_target(&agent) {
                Err(AhrImportRefusal::Unsupported { reason, .. }) => {
                    assert_eq!(reason, ahr_import_unsupported_reason(&agent));
                }
                other => panic!("{agent:?}: {other:?}"),
            }
        }
        assert!(has_production_session_writer(&AgentType::AntiGravity));
    }

    /// Every agent's capability is derived from the recovery capability
    /// registry and agrees with the production writer registration: an entry
    /// that declares an import has a production writer, the capability
    /// carries the entry's mode and revision, and an agent with a writer but
    /// no declared import (agy) is no target.
    #[test]
    #[serial_test::parallel(env)]
    fn registry_imports_and_production_writers_agree() {
        let mut disagreements = Vec::new();
        for software in ah_domain_types::AgentSoftware::all() {
            let Some(agent) = AgentType::from_software(*software) else {
                continue;
            };
            let entry = registry().classification(*software, Backend::NativeCli).ok();
            let declared = entry.and_then(|entry| entry.ahr_import.as_ref());
            let writer = has_production_session_writer(&agent);
            let capability = ahr_import_capability(&agent);
            match (declared, writer) {
                (Some(_), false) => {
                    // Grok's writer is compiled only with `grok-build`.
                    #[cfg(not(feature = "grok-build"))]
                    if agent == AgentType::Grok {
                        assert_eq!(capability, None);
                        continue;
                    }
                    disagreements.push(format!(
                        "{software}: the registry declares an import, no production writer exists"
                    ));
                }
                (Some(declaration), true) => {
                    let entry = entry.expect("declared on an entry");
                    let capability = capability.expect("declared and written");
                    if capability.mode != declaration.mode
                        || capability.registry_revision != entry.revision_id()
                        || capability.tested_versions != entry.key.versions
                        || capability.context_limit_tokens != declaration.context_limit_tokens
                        || capability.target_compaction != declaration.target_compaction
                        || Some(capability.writer_losses.as_slice())
                            != production_writer_fidelity(&agent).map(|writer| writer.losses)
                    {
                        disagreements.push(format!(
                            "{software}: capability {capability:?} differs from entry {}",
                            entry.revision_id()
                        ));
                    }
                }
                (None, _) => {
                    if capability.is_some() {
                        disagreements.push(format!(
                            "{software}: a capability without a declared import"
                        ));
                    }
                }
            }
        }
        assert!(disagreements.is_empty(), "{disagreements:#?}");
        assert!(!advertised_continuation_targets().is_empty());
        for agent in advertised_continuation_targets() {
            assert!(has_production_session_writer(&agent), "{agent:?}");
        }
    }
}
