// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Speculative exploration of a pending feedback request's answers.
//!
//! While a user thinks about a question, research continues on every branch the
//! answer might open, and the answer prunes the tree rather than starting it
//! (`specs/Design-First-Product-Development.md` § "Speculative research, pruned
//! by answers"). This module is the wire vocabulary that makes the speculation
//! a *recorded fact* rather than something implicit in which sessions happen to
//! be running:
//!
//! - [`FeedbackExploration`] is stored on the feedback request it explores. It
//!   names every candidate answer under exploration, the session exploring
//!   each, and the bound on concurrent speculative sessions in force.
//! - [`ExplorationState`] says what became of one candidate: still waiting for
//!   a slot under the bound, being explored, kept by the answer, or pruned.
//!
//! The record outlives the sessions it names. Pruning cancels a session and the
//! daemon deletes its row, so the request is the only place a reader can still
//! learn which direction was explored, by whom, and what the answer did to it.
//!
//! The rules here are checked by the server on every write
//! (`PUT /api/v1/tasks/{id}/feedback/{fid}/exploration`, see
//! `specs/Agent-Feedback.md` § "Speculative exploration"), so an agent cannot
//! record an exploration the request and its answer contradict.

use crate::types::{FeedbackOption, FeedbackStatus, FeedbackType};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Upper bound on [`FeedbackExploration::max_concurrent`].
///
/// Branches are cheap, not free; a bound above this is a typo rather than a
/// decision, and refusing it keeps one request from authorising an unbounded
/// fan-out.
pub const MAX_SPECULATIVE_SESSIONS: u32 = 64;

/// Upper bound on the number of candidate answers one exploration may name.
pub const MAX_EXPLORED_ANSWERS: usize = 64;

/// What became of one candidate answer's exploration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ExplorationState {
    /// Waiting for a slot under the concurrency bound. No session yet.
    Queued,
    /// A session is exploring this answer while the request is pending.
    Exploring,
    /// The answer kept this direction; its research continues, re-aimed by
    /// the answer (see [`ExploredAnswer::continuation_id`]).
    Kept,
    /// Ruled out — by the answer, or abandoned with the request. Its session,
    /// if it had one, was cancelled and its workspace released. Final.
    Pruned,
}

impl ExplorationState {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Exploring => "exploring",
            Self::Kept => "kept",
            Self::Pruned => "pruned",
        }
    }

    /// Whether a branch in this state must name the session exploring it.
    fn requires_session(self) -> bool {
        matches!(self, Self::Exploring | Self::Kept)
    }
}

/// One candidate answer under exploration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ExploredAnswer {
    /// The candidate answer: the id of one of the request's options.
    pub answer: String,
    /// The session exploring it. Absent while queued, and for a queued answer
    /// pruned before it ever got a session.
    #[serde(rename = "sessionId", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// What became of the exploration.
    pub state: ExplorationState,
    /// On a `kept` answer: the session that continues this direction's
    /// research under the narrowed brief the answer produced, in the workspace
    /// the exploring session held. Absent when the kept direction was still
    /// queued and its first session started on the narrowed brief directly.
    #[serde(
        rename = "continuationId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub continuation_id: Option<String>,
}

impl ExploredAnswer {
    /// Every session this answer names: the exploring one, then its
    /// continuation.
    pub fn sessions(&self) -> impl Iterator<Item = &str> {
        self.session_id.as_deref().into_iter().chain(self.continuation_id.as_deref())
    }
}

/// The speculation a feedback request carries: every candidate answer under
/// exploration and the session exploring each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct FeedbackExploration {
    /// The bound on concurrent speculative sessions in force: at most this many
    /// answers are `exploring` at once, and the excess is `queued`.
    #[serde(rename = "maxConcurrent")]
    pub max_concurrent: u32,
    /// The candidate answers, in the order the explorer took them up.
    pub answers: Vec<ExploredAnswer>,
}

impl FeedbackExploration {
    /// The session exploring `answer`, if the record names one.
    #[must_use]
    pub fn session_for(&self, answer: &str) -> Option<&str> {
        self.answers
            .iter()
            .find(|branch| branch.answer == answer)
            .and_then(|branch| branch.session_id.as_deref())
    }

    /// The branches in `state`, in record order.
    pub fn in_state(&self, state: ExplorationState) -> impl Iterator<Item = &ExploredAnswer> {
        self.answers.iter().filter(move |branch| branch.state == state)
    }

    /// Check the record on its own, without the request it explores.
    ///
    /// - the bound is between 1 and [`MAX_SPECULATIVE_SESSIONS`];
    /// - there is at least one answer and at most [`MAX_EXPLORED_ANSWERS`];
    /// - answer ids are non-empty and distinct, and so are session ids;
    /// - an `exploring` or `kept` answer names its session, a `queued` one has
    ///   none (a `pruned` one may have either);
    /// - no more answers are `exploring` than the bound allows.
    pub fn validate_shape(&self) -> Result<(), String> {
        if self.max_concurrent == 0 || self.max_concurrent > MAX_SPECULATIVE_SESSIONS {
            return Err(format!(
                "exploration maxConcurrent must be between 1 and {MAX_SPECULATIVE_SESSIONS}, got {}",
                self.max_concurrent
            ));
        }
        if self.answers.is_empty() {
            return Err("an exploration must name at least one candidate answer".to_string());
        }
        if self.answers.len() > MAX_EXPLORED_ANSWERS {
            return Err(format!(
                "an exploration may name at most {MAX_EXPLORED_ANSWERS} candidate answers, got {}",
                self.answers.len()
            ));
        }
        let mut answers = HashSet::new();
        let mut sessions = HashSet::new();
        for branch in &self.answers {
            if branch.answer.trim().is_empty() {
                return Err("an explored answer id cannot be empty".to_string());
            }
            if !answers.insert(branch.answer.as_str()) {
                return Err(format!(
                    "answer '{}' is listed twice in the exploration",
                    branch.answer
                ));
            }
            match branch.session_id.as_deref() {
                Some(session) if session.trim().is_empty() => {
                    return Err(format!(
                        "answer '{}' names an empty session id",
                        branch.answer
                    ));
                }
                Some(session) => {
                    if branch.state == ExplorationState::Queued {
                        return Err(format!(
                            "answer '{}' is queued but names session '{session}'; a queued answer \
                             has not been given a session yet",
                            branch.answer
                        ));
                    }
                    if !sessions.insert(session) {
                        return Err(format!(
                            "session '{session}' is recorded as exploring two answers"
                        ));
                    }
                }
                None if branch.state.requires_session() => {
                    return Err(format!(
                        "answer '{}' is {} but names no session; the exploration must say which \
                         session explores each answer",
                        branch.answer,
                        branch.state.as_str()
                    ));
                }
                None => {}
            }
            if let Some(continuation) = branch.continuation_id.as_deref() {
                if branch.state != ExplorationState::Kept {
                    return Err(format!(
                        "answer '{}' is {} but names a continuation; only a kept answer's \
                         research is continued",
                        branch.answer,
                        branch.state.as_str()
                    ));
                }
                if continuation.trim().is_empty() {
                    return Err(format!(
                        "answer '{}' names an empty continuation id",
                        branch.answer
                    ));
                }
                if !sessions.insert(continuation) {
                    return Err(format!(
                        "session '{continuation}' is recorded twice in the exploration"
                    ));
                }
            }
        }
        let exploring = self.in_state(ExplorationState::Exploring).count();
        if exploring > self.max_concurrent as usize {
            return Err(format!(
                "{exploring} answers are exploring at once, above the bound of {}; the excess must \
                 be queued",
                self.max_concurrent
            ));
        }
        Ok(())
    }

    /// Check the record against the request it explores.
    ///
    /// Only an `options` request can be explored: its options ARE the candidate
    /// answers, which is what makes "the answer excludes this branch" a
    /// decidable fact. Every explored answer must be one of those options.
    ///
    /// The record must also agree with where the request is in its lifecycle:
    ///
    /// - **pending** — nothing is settled, so no answer is `kept`;
    /// - **answered** — speculation is over: every answer is `kept` or
    ///   `pruned`, and an answer is `kept` exactly when the response selected
    ///   it. An exploration that kept an excluded direction, or pruned the
    ///   chosen one, is refused;
    /// - **withdrawn / expired** — there will be no answer, so every answer is
    ///   `pruned`.
    pub fn validate_for_request(
        &self,
        feedback_type: FeedbackType,
        options: Option<&[FeedbackOption]>,
        status: FeedbackStatus,
        response: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        self.validate_shape()?;
        if feedback_type != FeedbackType::Options {
            return Err(format!(
                "only an options request can carry an exploration (its options are the candidate \
                 answers); this request is '{feedback_type}'"
            ));
        }
        let option_ids: HashSet<&str> =
            options.unwrap_or_default().iter().map(|option| option.id.as_str()).collect();
        for branch in &self.answers {
            if !option_ids.contains(branch.answer.as_str()) {
                return Err(format!(
                    "explored answer '{}' is not one of the request's options",
                    branch.answer
                ));
            }
        }
        match status {
            FeedbackStatus::Pending => {
                if let Some(kept) = self.in_state(ExplorationState::Kept).next() {
                    return Err(format!(
                        "answer '{}' is recorded as kept, but the request has not been answered",
                        kept.answer
                    ));
                }
            }
            FeedbackStatus::Answered => {
                let selected = response.map(selected_answers).transpose()?.unwrap_or_default();
                for branch in &self.answers {
                    let chosen = selected.contains(branch.answer.as_str());
                    match (branch.state, chosen) {
                        (ExplorationState::Kept, true) | (ExplorationState::Pruned, false) => {}
                        (ExplorationState::Kept, false) => {
                            return Err(format!(
                                "answer '{}' is recorded as kept, but the response excluded it",
                                branch.answer
                            ));
                        }
                        (ExplorationState::Pruned, true) => {
                            return Err(format!(
                                "answer '{}' is recorded as pruned, but the response chose it",
                                branch.answer
                            ));
                        }
                        (state, _) => {
                            return Err(format!(
                                "answer '{}' is still {} after the request was answered; an \
                                 answered request's exploration records every answer as kept or \
                                 pruned",
                                branch.answer,
                                state.as_str()
                            ));
                        }
                    }
                }
            }
            FeedbackStatus::Withdrawn | FeedbackStatus::Expired => {
                if let Some(open) =
                    self.answers.iter().find(|b| b.state != ExplorationState::Pruned)
                {
                    return Err(format!(
                        "answer '{}' is {} on a request that is {status}; with no answer coming, \
                         every explored answer is pruned",
                        open.answer,
                        open.state.as_str()
                    ));
                }
            }
        }
        Ok(())
    }

    /// Check that this record is a legal successor of `previous`.
    ///
    /// The record is a history of decisions, not a scratch pad:
    ///
    /// - an answer once listed stays listed, so the set of directions explored
    ///   can only grow;
    /// - pruning is final: a pruned answer stays pruned, with the session it
    ///   was pruned with;
    /// - an answer keeps the session it was first given. A different session
    ///   for the same direction would make the record name work it never
    ///   tracked.
    pub fn validate_successor_of(&self, previous: &FeedbackExploration) -> Result<(), String> {
        let current: HashMap<&str, &ExploredAnswer> =
            self.answers.iter().map(|branch| (branch.answer.as_str(), branch)).collect();
        for before in &previous.answers {
            let Some(after) = current.get(before.answer.as_str()) else {
                return Err(format!(
                    "answer '{}' was being explored and is missing from the new record; an \
                     exploration can only add answers",
                    before.answer
                ));
            };
            if before.state == ExplorationState::Pruned {
                if after.state != ExplorationState::Pruned || after.session_id != before.session_id
                {
                    return Err(format!(
                        "answer '{}' was pruned; pruning is final",
                        before.answer
                    ));
                }
                continue;
            }
            if let (Some(was), Some(now)) =
                (before.session_id.as_deref(), after.session_id.as_deref())
            {
                if was != now {
                    return Err(format!(
                        "answer '{}' was explored by session '{was}' and the new record names \
                         '{now}'; an answer keeps the session it was given",
                        before.answer
                    ));
                }
            }
            if before.session_id.is_some() && after.session_id.is_none() {
                return Err(format!(
                    "answer '{}' lost the session exploring it",
                    before.answer
                ));
            }
            if before.continuation_id.is_some() && after.continuation_id != before.continuation_id {
                return Err(format!(
                    "answer '{}' already names its continuation; an answer keeps the session it \
                     was given",
                    before.answer
                ));
            }
        }
        Ok(())
    }

    /// The sessions a writer must prove belong to the request's task.
    ///
    /// Every session in a live state, and every session newly recorded as
    /// pruned. A session already recorded on `previous` is not re-checked once
    /// it is pruned: cancelling it deleted its row, which is exactly why the
    /// record exists.
    #[must_use]
    pub fn sessions_to_verify(&self, previous: Option<&FeedbackExploration>) -> Vec<&str> {
        let already: HashSet<(&str, &str)> = previous
            .map(|previous| {
                previous
                    .answers
                    .iter()
                    .flat_map(|branch| {
                        branch.sessions().map(move |session| (branch.answer.as_str(), session))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let already = &already;
        self.answers
            .iter()
            .flat_map(|branch| {
                branch.sessions().filter(move |session| {
                    let known = already.contains(&(branch.answer.as_str(), *session));
                    branch.state != ExplorationState::Pruned || !known
                })
            })
            .collect()
    }
}

/// The candidate answers an `options` response selected.
///
/// The response shape is the one `RespondToFeedbackRequest::validate_for_feedback`
/// admits (`{ "selectedOptions": [...] }`); anything else is refused rather
/// than read as "nothing selected", which would prune every direction.
pub fn selected_answers(response: &serde_json::Value) -> Result<BTreeSet<&str>, String> {
    let selected = response
        .get("selectedOptions")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "an options response carries response.selectedOptions".to_string())?;
    selected
        .iter()
        .map(|value| {
            value.as_str().ok_or_else(|| "selectedOptions must contain strings".to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch(answer: &str, session: Option<&str>, state: ExplorationState) -> ExploredAnswer {
        ExploredAnswer {
            answer: answer.to_string(),
            session_id: session.map(str::to_string),
            state,
            continuation_id: None,
        }
    }

    #[test]
    fn sessions_to_verify_skips_only_previously_recorded_prunes() {
        let previous = FeedbackExploration {
            max_concurrent: 2,
            answers: vec![
                branch("a", Some("s-a"), ExplorationState::Exploring),
                branch("b", Some("s-b"), ExplorationState::Exploring),
            ],
        };
        let next = FeedbackExploration {
            max_concurrent: 2,
            answers: vec![
                branch("a", Some("s-a"), ExplorationState::Pruned),
                branch("b", Some("s-b"), ExplorationState::Exploring),
                branch("c", Some("s-c"), ExplorationState::Pruned),
            ],
        };
        // `s-a` was recorded before it was pruned; `s-c` appears for the first
        // time already pruned and so must still be proven.
        assert_eq!(next.sessions_to_verify(Some(&previous)), vec!["s-b", "s-c"]);
        // With no previous record nothing is vouched for.
        assert_eq!(next.sessions_to_verify(None), vec!["s-a", "s-b", "s-c"]);
    }
}
