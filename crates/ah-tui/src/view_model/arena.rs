// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Arena mode helpers.
//!
//! Arena mode launches the selected "primary" agent alongside an automatically
//! chosen "opponent" agent from a different connected provider/subscription.

use ah_domain_types::{AgentChoice, AgentSoftware};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::task_entry::TaskEntryViewModel;

static ARENA_PAIR_ROTATION: AtomicUsize = AtomicUsize::new(0);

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

/// Preferred model IDs for each agent software, in decreasing priority.
///
/// claude-code-acp returns `"default"` as the model ID for the most capable
/// model (currently Opus 4.6), while the static fallback catalog uses `"opus"`.
/// We try both so that arena opponent selection works regardless of which
/// catalog source was used.
fn preferred_model_ids_for_software(software: AgentSoftware) -> &'static [&'static str] {
    match software {
        AgentSoftware::Codex => &["gpt-5.2-codex"],
        AgentSoftware::Claude => &["opus", "default"],
        _ => &[],
    }
}

fn pick_best_candidate_for_software(
    available_models: &[AgentChoice],
    software: AgentSoftware,
) -> Option<AgentChoice> {
    let candidates: Vec<&AgentChoice> = available_models
        .iter()
        .filter(|candidate| candidate.agent.software == software)
        .collect();

    if candidates.is_empty() {
        return None;
    }

    let preferred_models = preferred_model_ids_for_software(software);
    for preferred_model in preferred_models {
        if let Some(candidate) =
            candidates.iter().find(|candidate| candidate.model == *preferred_model)
        {
            let mut opponent = (*candidate).clone();
            opponent.count = 1;
            return Some(opponent);
        }
    }

    // When multiple Codex variants exist (ACP reasoning effort suffixes, etc.), prefer the
    // plain base id when possible. This avoids selecting models that are known to be rejected
    // by ChatGPT-account Codex sessions (e.g. `gpt-5.2-codex/high`).
    if software == AgentSoftware::Codex {
        if let Some(candidate) = candidates.iter().find(|candidate| !candidate.model.contains('/'))
        {
            let mut opponent = (*candidate).clone();
            opponent.count = 1;
            return Some(opponent);
        }
    }

    let mut opponent = (*candidates[0]).clone();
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

fn distinct_provider_candidates(available_models: &[AgentChoice]) -> Vec<AgentChoice> {
    let mut providers = Vec::new();
    for choice in available_models {
        if providers.contains(&choice.agent.software) {
            continue;
        }
        providers.push(choice.agent.software);
    }

    providers
        .into_iter()
        .filter_map(|software| pick_best_candidate_for_software(available_models, software))
        .collect()
}

pub(crate) fn pick_arena_pair(
    available_models: &[AgentChoice],
) -> Option<(AgentChoice, AgentChoice)> {
    let candidates = distinct_provider_candidates(available_models);
    if candidates.len() < 2 {
        return None;
    }

    let rotation = ARENA_PAIR_ROTATION.fetch_add(1, Ordering::Relaxed);
    let primary_index = rotation % candidates.len();
    let opponent_index = (primary_index + 1) % candidates.len();

    Some((
        candidates[primary_index].clone(),
        candidates[opponent_index].clone(),
    ))
}

pub(crate) fn apply_arena_pair(
    card: &mut TaskEntryViewModel,
    available_models: &[AgentChoice],
) -> bool {
    let Some((mut primary, mut opponent)) = pick_arena_pair(available_models) else {
        card.arena_mode_available = false;
        card.arena_opponent = None;
        card.arena_mode_enabled = false;
        return false;
    };

    primary.count = 1;
    opponent.count = 1;
    card.selected_agents = vec![primary, opponent];
    refresh_arena_state(card, available_models);
    true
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
