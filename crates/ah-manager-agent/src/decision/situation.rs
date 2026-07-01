// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager invocation situations and their `ah-lib` prompt templates.
//!
//! Each situation maps 1:1 to an overridable template file under
//! `ah-lib/agents/manager/<Situation>.md`, per
//! `specs/Public/Manager-Agent-Invocations.md` §Invocation Situations.

/// A situation the Manager is woken in.
///
/// The set matches the invocation table in
/// `specs/Public/Manager-Agent-Invocations.md`. The voice-call turn is
/// intentionally absent: it is handled by the voice live-responder prompt (see
/// `Voice-Channel.md`), not a text template under `ah-lib/agents/manager/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagerSituation {
    /// A user created a new task → `New-Task-Triage.md`.
    NewTaskTriage,
    /// A scheduled/triggered heartbeat over a running campaign →
    /// `Heartbeat-Decision.md`. This is the general decision situation.
    HeartbeatDecision,
    /// A session parked on a feedback request (`SessionAwaitingInput`) →
    /// `Answer-Implementer-Question.md`.
    AnswerImplementerQuestion,
    /// A workspace-pinned channel message → `Channel-Message.md`.
    ChannelMessage,
    /// A private 1:1 DM not pinned to a workspace →
    /// `Personal-Assistant-Message.md`.
    PersonalAssistantMessage,
    /// A recommendation is due for an outstanding question →
    /// `Feedback-Recommendation.md`.
    FeedbackRecommendation,
}

impl ManagerSituation {
    /// The `ah-lib/agents/manager/` template filename stem for this situation
    /// (without the `.md` extension), as consumed by
    /// [`AhLib`](ah_lib_loader::AhLib).
    pub fn template_stem(self) -> &'static str {
        match self {
            ManagerSituation::NewTaskTriage => "New-Task-Triage",
            ManagerSituation::HeartbeatDecision => "Heartbeat-Decision",
            ManagerSituation::AnswerImplementerQuestion => "Answer-Implementer-Question",
            ManagerSituation::ChannelMessage => "Channel-Message",
            ManagerSituation::PersonalAssistantMessage => "Personal-Assistant-Message",
            ManagerSituation::FeedbackRecommendation => "Feedback-Recommendation",
        }
    }

    /// Every situation, in a stable order (used by tests that iterate the set).
    pub const ALL: [ManagerSituation; 6] = [
        ManagerSituation::NewTaskTriage,
        ManagerSituation::HeartbeatDecision,
        ManagerSituation::AnswerImplementerQuestion,
        ManagerSituation::ChannelMessage,
        ManagerSituation::PersonalAssistantMessage,
        ManagerSituation::FeedbackRecommendation,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_stems_are_unique_and_nonempty() {
        let mut seen = std::collections::BTreeSet::new();
        for s in ManagerSituation::ALL {
            let stem = s.template_stem();
            assert!(!stem.is_empty());
            assert!(seen.insert(stem), "duplicate stem {stem}");
        }
    }
}
