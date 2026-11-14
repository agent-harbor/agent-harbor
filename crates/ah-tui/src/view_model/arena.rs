// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Arena mode helpers.
//!
//! Arena mode launches the selected "primary" agent alongside an automatically
//! chosen "opponent" agent from a different connected provider/subscription.

use ah_domain_types::{AgentChoice, AgentSoftware};

use super::task_entry::TaskEntryViewModel;

const OPPONENT_ORDER_FOR_CODEX: &[AgentSoftware] = &[
    AgentSoftware::Claude,
    AgentSoftware::Copilot,
    AgentSoftware::Gemini,
    AgentSoftware::CursorCli,
    AgentSoftware::Opencode,
    AgentSoftware::Goose,
    AgentSoftware::Qwen,
    AgentSoftware::Acp,
];

const OPPONENT_ORDER_FOR_CLAUDE: &[AgentSoftware] = &[
    AgentSoftware::Codex,
    AgentSoftware::Copilot,
    AgentSoftware::Gemini,
    AgentSoftware::CursorCli,
    AgentSoftware::Opencode,
    AgentSoftware::Goose,
    AgentSoftware::Qwen,
    AgentSoftware::Acp,
];

const OPPONENT_ORDER_GENERIC: &[AgentSoftware] = &[
    AgentSoftware::Codex,
    AgentSoftware::Claude,
    AgentSoftware::Copilot,
    AgentSoftware::Gemini,
    AgentSoftware::CursorCli,
    AgentSoftware::Opencode,
    AgentSoftware::Goose,
    AgentSoftware::Qwen,
    AgentSoftware::Acp,
];

/// An automatic opponent runs the agent's own default model, even when
/// discovery returned a stale catalog entry: Agent Harbor does not choose a
/// model for the user (specs/Model-Selection.md).
fn pick_best_candidate_for_software(
    available_models: &[AgentChoice],
    software: AgentSoftware,
) -> Option<AgentChoice> {
    let mut opponent = available_models
        .iter()
        .find(|candidate| candidate.agent.software == software)?
        .clone();
    if opponent.model != "default" {
        opponent.model = "default".to_string();
        opponent.display_name = None;
    }
    opponent.count = 1;
    Some(opponent)
}

pub(crate) fn pick_arena_opponent(
    available_models: &[AgentChoice],
    primary: &AgentChoice,
) -> Option<AgentChoice> {
    let primary_software = &primary.agent.software;
    let preferred_order = match primary_software {
        AgentSoftware::Codex => OPPONENT_ORDER_FOR_CODEX,
        AgentSoftware::Claude => OPPONENT_ORDER_FOR_CLAUDE,
        _ => OPPONENT_ORDER_GENERIC,
    };

    for software in preferred_order {
        if software == primary_software {
            continue;
        }

        if let Some(candidate) = pick_best_candidate_for_software(available_models, *software) {
            return Some(candidate);
        }
    }

    available_models
        .iter()
        .find(|candidate| candidate.agent.software != primary.agent.software)
        .map(|candidate| {
            let mut opponent = candidate.clone();
            opponent.count = 1;
            opponent
        })
}

pub(crate) fn refresh_arena_state(card: &mut TaskEntryViewModel, available_models: &[AgentChoice]) {
    let primary = match card.selected_agents.first() {
        Some(primary) => primary,
        None => {
            card.arena_mode_available = false;
            card.arena_opponent = None;
            card.arena_mode_enabled = false;
            return;
        }
    };

    // If the user explicitly selected two agents, treat the second one as the opponent.
    if let Some(explicit_opponent) = card.selected_agents.get(1).cloned() {
        if explicit_opponent.agent.software != primary.agent.software {
            card.arena_mode_available = true;
            card.arena_opponent = Some(explicit_opponent);
        } else {
            card.arena_mode_available = false;
            card.arena_opponent = None;
        }

        if card.arena_mode_enabled && !card.arena_mode_available {
            card.arena_mode_enabled = false;
        }
        return;
    }

    let opponent = pick_arena_opponent(available_models, primary);
    card.arena_mode_available = opponent.is_some();
    card.arena_opponent = opponent;

    if card.arena_mode_enabled && !card.arena_mode_available {
        card.arena_mode_enabled = false;
    }
}

#[cfg(test)]
mod model_policy_tests {
    use super::*;

    #[test]
    fn arena_automatic_opponent_does_not_inherit_a_stale_catalog_model() {
        let log =
            std::env::temp_dir().join(format!("arena-model-policy-{}.log", uuid::Uuid::new_v4()));
        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        let mut choice = catalog
            .agents
            .iter()
            .find(|entry| entry.agent.software == AgentSoftware::Claude)
            .unwrap()
            .to_agent_choice();
        choice.model = "stale-provider-model".into();
        choice.display_name = Some("Stale model".into());
        let selected = pick_best_candidate_for_software(&[choice], AgentSoftware::Claude).unwrap();
        std::fs::write(log, format!("{selected:?}")).unwrap();
        assert_eq!(selected.model, "default");
        assert_eq!(selected.display_name, None);
    }
}
