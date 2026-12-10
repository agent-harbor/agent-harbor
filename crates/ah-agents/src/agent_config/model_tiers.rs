// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Model tiers: what a command's or a subagent's `model` means in one agent
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
//! reasoning effort; `Subagents.md` § Never wider; `Commands.md` § Template
//! language, "Model and subagent").
//!
//! One resolver for both emitters: `inherit` (or absent) names no model; a
//! tier (`fast`, `balanced`, `strongest`) resolves through
//! `agent-config.model-tiers.<tier>.<agent>` (any configuration spelling of the
//! agent; the defaults that ship in ah-lib are the lowest layer of it); a
//! tier with no model for the agent is a `partial` loss and the item runs on
//! the session's model; anything else is an exact model, passed through.
//!
//! The emitters record which delivered item used which tier
//! ([`LaunchReport::use_model_tier`]); [`report_model_tiers`] then gives every
//! configured `model-tiers` value one report line, after every emitter ran.
//! A shipped default (the built-in layer) that no item of the launch uses is
//! not reported: it is not configuration anyone wrote, and listing every
//! default in every launch would bury the lines that are.

use ah_config_types::agent_config::AgentConfigResolution;
use ah_domain_types::AgentSoftware;

use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{TargetAgent, applies_to};

/// The model tiers (`Session-Settings.md` § Model and reasoning effort).
pub const MODEL_TIERS: &[&str] = &["fast", "balanced", "strongest"];

/// The scope tag of the built-in defaults layer
/// (`config_core::Scope::BuiltIn`'s policy tag).
const BUILTIN_LAYER_TAG: &str = "built-in";

/// What a `model` means in one agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelChoice {
    /// No model field: the session's model.
    Inherit,
    /// This model, named exactly or through `tier`.
    Model {
        /// The model the agent is given.
        model: String,
        /// The tier it was resolved from, if any.
        tier: Option<String>,
    },
    /// A tier with no model for the agent: the session's model, with a loss.
    UnmappedTier(String),
}

/// Resolve `model` for `agent`: `inherit` or absent, a tier through
/// `agent-config.model-tiers.<tier>.<agent>` (any configuration spelling of the
/// agent), or an exact model.
pub fn resolve_model(
    model: Option<&str>,
    agent: AgentSoftware,
    resolution: &AgentConfigResolution,
) -> ModelChoice {
    match model {
        None | Some("inherit") => ModelChoice::Inherit,
        Some(tier) if MODEL_TIERS.contains(&tier) => resolution
            .model_tiers
            .get(tier)
            .and_then(|per_agent| {
                per_agent
                    .iter()
                    .find(|(spelling, _)| applies_to(Some(std::slice::from_ref(*spelling)), agent))
            })
            .map_or_else(
                || ModelChoice::UnmappedTier(tier.to_string()),
                |(_, model)| ModelChoice::Model {
                    model: model.value.clone(),
                    tier: Some(tier.to_string()),
                },
            ),
        Some(model) => ModelChoice::Model {
            model: model.to_string(),
            tier: None,
        },
    }
}

/// The `partial` loss of a tier with no model for `agent`; `runs` names what
/// runs on the session's model instead ("the subagent", "the command").
pub fn unmapped_tier_loss(tier: &str, agent: AgentSoftware, runs: &str) -> String {
    let agent = ah_config_types::agent_config::agents::config_agent_name(agent);
    format!(
        "model: the `{tier}` tier has no model for {agent} \
         (agent-config.model-tiers.{tier}.{agent}); {runs} runs on the session's model"
    )
}

/// One line per `agent-config.model-tiers.<tier>.<agent>` value: `delivered`
/// naming the items that used it, `ignored` when it is for another agent or no
/// item of the launch uses its tier. A built-in default no item uses is left
/// out (module documentation).
pub fn report_model_tiers(
    resolution: &AgentConfigResolution,
    target: &TargetAgent,
    report: &mut LaunchReport,
) {
    let mut lines = Vec::new();
    for (tier, per_agent) in &resolution.model_tiers {
        for (agent, value) in per_agent {
            let key = format!("model-tiers.{tier}.{agent}");
            let for_target = applies_to(Some(std::slice::from_ref(agent)), target.agent);
            let used = report.model_tier_uses(tier).filter(|_| for_target);
            if used.is_none() && value.layer.scope.tag == BUILTIN_LAYER_TAG {
                continue;
            }
            let (result, detail) = match used {
                Some(items) => (
                    ReportResult::Delivered,
                    format!("`{}` for {}", value.value, items.join(", ")),
                ),
                None if !for_target => (ReportResult::Ignored, format!("for {agent} only")),
                None => (
                    ReportResult::Ignored,
                    format!("no command or subagent of this launch uses the `{tier}` tier"),
                ),
            };
            lines.push(ReportLine {
                key: format!("agent-config.{key}"),
                kind: "setting".to_string(),
                name: key,
                result,
                detail,
                native_name: None,
                layer: value.layer.to_string(),
                required: false,
            });
        }
    }
    for line in lines {
        report.push(line);
    }
}

#[cfg(test)]
mod tests {
    //! The resolver on resolutions built by the real resolver from literal
    //! layer documents; nothing is mocked.
    use super::*;
    use ah_config_types::agent_config::{NoConsent, resolve_agent_config};
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
    use ah_config_types::sandbox_profiles::ConfigLayerView;

    fn resolution(layers: &[(&str, &str)]) -> AgentConfigResolution {
        let views: Vec<ConfigLayerView> = layers
            .iter()
            .map(|(tag, text)| ConfigLayerView {
                scope: ScopeRef::new(*tag, ConfigScopeTier::Configured),
                origin: None,
                document: serde_json::to_value(toml::from_str::<toml::Value>(text).unwrap())
                    .unwrap(),
            })
            .collect();
        resolve_agent_config(&views, SessionPolicy::UNRESTRICTED, &NoConsent)
    }

    /// `inherit`, a mapped tier (any configuration spelling), an unmapped tier
    /// and an exact model; a higher layer's tier value wins.
    #[test]
    fn a_model_resolves_through_the_tiers() {
        let resolved = resolution(&[
            (
                "built-in",
                "[agent-config.model-tiers.fast]\nclaude = \"haiku\"\n\
                 [agent-config.model-tiers.strongest]\nclaude-code = \"opus\"\n",
            ),
            (
                "user",
                "[agent-config.model-tiers.fast]\nclaude = \"sonnet\"\n",
            ),
        ]);
        let claude = AgentSoftware::Claude;
        assert_eq!(resolve_model(None, claude, &resolved), ModelChoice::Inherit);
        assert_eq!(
            resolve_model(Some("inherit"), claude, &resolved),
            ModelChoice::Inherit
        );
        assert_eq!(
            resolve_model(Some("fast"), claude, &resolved),
            ModelChoice::Model {
                model: "sonnet".into(),
                tier: Some("fast".into())
            }
        );
        assert_eq!(
            resolve_model(Some("strongest"), claude, &resolved),
            ModelChoice::Model {
                model: "opus".into(),
                tier: Some("strongest".into())
            }
        );
        assert_eq!(
            resolve_model(Some("balanced"), claude, &resolved),
            ModelChoice::UnmappedTier("balanced".into())
        );
        assert_eq!(
            resolve_model(Some("fast"), AgentSoftware::Gemini, &resolved),
            ModelChoice::UnmappedTier("fast".into())
        );
        assert_eq!(
            resolve_model(Some("claude-opus-4-1"), claude, &resolved),
            ModelChoice::Model {
                model: "claude-opus-4-1".into(),
                tier: None
            }
        );
    }

    /// A configured value is always reported; a shipped default only when an
    /// item used it.
    #[test]
    fn unused_built_in_tiers_are_not_reported() {
        let resolved = resolution(&[
            (
                "built-in",
                "[agent-config.model-tiers.fast]\nclaude = \"haiku\"\n\
                 [agent-config.model-tiers.strongest]\nclaude = \"opus\"\n",
            ),
            (
                "user",
                "[agent-config.model-tiers.balanced]\nclaude = \"sonnet\"\n",
            ),
        ]);
        let target = TargetAgent::new(AgentSoftware::Claude, None);
        let mut report = LaunchReport::new("claude", None);
        report.use_model_tier("fast", "subagent scout");
        report_model_tiers(&resolved, &target, &mut report);
        let names: Vec<(&str, ReportResult)> =
            report.lines.iter().map(|line| (line.name.as_str(), line.result)).collect();
        assert_eq!(
            names,
            [
                ("model-tiers.balanced.claude", ReportResult::Ignored),
                ("model-tiers.fast.claude", ReportResult::Delivered),
            ]
        );
        assert!(report.lines[1].detail.contains("`haiku` for subagent scout"));
    }
}
