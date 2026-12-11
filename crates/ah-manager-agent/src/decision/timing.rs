// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **When** the Manager evaluates a waiting item: `--auto-answer-timing`
//! (`specs/Inbox-Prioritization.md` § "Deadline-anchored timing";
//! `specs/Agent-Question-Automation.md` § "The answering timeline").
//!
//! `--auto-answer` decides *whether* the Manager may answer a category; the
//! timing mode decides *when* the decision is evaluated:
//!
//! | Mode             | Evaluated                                                    |
//! | ---------------- | ------------------------------------------------------------ |
//! | `elapsed`        | the elapsed-time schedule (time-to-answer, or the curve)     |
//! | `cache-deadline` | at the cache deadline minus the fire margin, when it applies |
//! | `earliest`       | at whichever of the two comes first                          |
//!
//! The cache deadline applies only to a session whose cache is warm, whose
//! estimate's confidence is `exact` or `estimated` (a `learned` lifetime is a
//! fit, not a timer), and whose stake is at or above the inbox's boost
//! threshold; on every other surface (neutral, capacity, learned, unknown)
//! the deadline modes evaluate on the elapsed schedule.
//!
//! The **fire margin** covers the Manager's own decision time and the
//! request's latency: the larger of 60 seconds and 10% of the cache lifetime,
//! plus the observed 90th percentile of the Manager's decision time
//! ([`DecisionTimes`]).
//!
//! Like [`AutonomyCurve::bias_at`](crate::decision::AutonomyCurve::bias_at),
//! everything here is a pure function of the times it is given: nothing reads
//! a clock.

use std::collections::VecDeque;
use std::time::Duration;

/// The mode, shared with the CLI, the config and the REST contract.
pub use ah_domain_types::{AutoAnswerTiming, UnknownAutoAnswerTiming};

use crate::decision::{ConsentDecision, ManagerAction, ManagerActionKind};

/// The floor of the fire margin.
pub const MIN_FIRE_MARGIN: Duration = Duration::from_secs(60);

/// How many recent decision times [`DecisionTimes`] keeps.
pub const DECISION_TIME_WINDOW: usize = 100;

/// How far a cache estimate's deadline can be trusted (the estimate's
/// confidence, `specs/Inbox-Prioritization.md` § "What is estimated").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeadlineConfidence {
    /// The provider or the agent reported the expiry, or the capture saw
    /// the lifetime the request asked for.
    Exact,
    /// Computed from a documented lifetime or from activity alone.
    Estimated,
    /// A lifetime fitted from observed hits and misses: not a timer.
    Learned,
}

/// What the Manager knows of a waiting session's prompt cache, from the
/// server's warmth estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheDeadline {
    /// When the cached prefix is expected to expire (Unix milliseconds).
    pub deadline_ms: u64,
    /// The cache lifetime the deadline was computed with.
    pub lifetime: Duration,
    /// How far the deadline can be trusted.
    pub confidence: DeadlineConfidence,
    /// Whether the estimate reads the cache as warm (not expiring, cold,
    /// neutral or unknown).
    pub warm: bool,
    /// Whether the stake is at or above the inbox's boost threshold.
    pub stake_qualifies: bool,
}

impl CacheDeadline {
    /// Whether a deadline mode may evaluate at this deadline (module docs).
    pub fn applies(&self) -> bool {
        self.warm
            && self.stake_qualifies
            && matches!(
                self.confidence,
                DeadlineConfidence::Exact | DeadlineConfidence::Estimated
            )
    }
}

/// Why an evaluation is scheduled when it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EvaluationReason {
    /// The elapsed-time schedule.
    Elapsed,
    /// The cache deadline minus the fire margin.
    CacheDeadline,
}

/// A scheduled evaluation of a waiting item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evaluation {
    /// When to evaluate (Unix milliseconds).
    pub at_ms: u64,
    /// Which schedule set the time.
    pub reason: EvaluationReason,
}

/// What an evaluation the cache deadline scheduled tells the Manager
/// (`{{CACHE_DEADLINE}}`): how long the cached prefix has left. Set only on
/// an evaluation whose [`Evaluation::reason`] is
/// [`EvaluationReason::CacheDeadline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadlineEvaluation {
    /// How long before the cached prefix expires, measured at the evaluation.
    pub remaining: Duration,
    /// The cache lifetime the deadline was computed with.
    pub lifetime: Duration,
    /// How far the deadline can be trusted.
    pub confidence: DeadlineConfidence,
}

impl DeadlineEvaluation {
    /// The `{{CACHE_DEADLINE}}` value for this evaluation, or for an
    /// evaluation on the elapsed schedule when `None`.
    pub fn render(deadline: Option<&DeadlineEvaluation>) -> String {
        let Some(deadline) = deadline else {
            return "(none: this evaluation is on the elapsed-time schedule)".to_string();
        };
        let confidence = match deadline.confidence {
            DeadlineConfidence::Exact => "exact",
            DeadlineConfidence::Estimated => "estimated",
            DeadlineConfidence::Learned => "learned",
        };
        format!(
            "scheduled by the session's prompt-cache deadline: the cached prefix \
             ({} s lifetime, {confidence}) expires in {} s",
            deadline.lifetime.as_secs(),
            deadline.remaining.as_secs()
        )
    }
}

/// What the Manager carries out at an evaluation the cache deadline
/// scheduled ([`deadline_step`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeadlineStep {
    /// Carry out this action: deliver it to the session, or, for a reframe
    /// or a pass-on, record it on the item. Boxed: an action is large beside
    /// [`DeadlineStep::Nothing`].
    Deliver(Box<ManagerAction>),
    /// Deliver nothing: the question stays open for the user and the cache
    /// may expire.
    Nothing,
}

/// What to carry out of `consent` (the decision's outcome after the consent
/// boundary) at a deadline evaluation. `held` is whether the session is held
/// on the blocking question.
///
/// An action the boundary deferred is never carried out: the Manager may only
/// take the `continue` action instead, and only when it chose one. A session
/// held on its question (a blocking RPC the agent is waiting on) cannot take
/// a steer at all, because whatever is delivered to it is taken as the
/// question's reply: it receives only an `answer_blocking_question` the
/// boundary allowed (`specs/Inbox-Prioritization.md` § "Deadline-anchored
/// timing").
///
/// A reframe and a pass-on are carried out held or not: they send nothing
/// into the session, so nothing is taken as the question's reply
/// (`specs/Manager-Agent.md` FM-AREQ55).
///
/// "Allowed" is the boundary's verdict, which `DecisionFramework::decide`
/// already took for the wait the session is held on: `questions` allows
/// answering a question and `permissions` a permission gate
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
pub fn deadline_step(consent: &ConsentDecision, held: bool) -> DeadlineStep {
    match consent {
        ConsentDecision::Act(action)
            if !held
                || matches!(
                    action.kind(),
                    ManagerActionKind::AnswerBlockingQuestion
                        | ManagerActionKind::Reframe
                        | ManagerActionKind::PassOn
                ) =>
        {
            DeadlineStep::Deliver(Box::new(action.clone()))
        }
        ConsentDecision::Act(_) | ConsentDecision::DeferToHuman(_) => DeadlineStep::Nothing,
    }
}

/// The fire margin for a cache of `lifetime` when the Manager's decisions
/// take `decision_p90` at the 90th percentile (module docs).
pub fn fire_margin(lifetime: Duration, decision_p90: Duration) -> Duration {
    MIN_FIRE_MARGIN.max(lifetime / 10).saturating_add(decision_p90)
}

/// When the Manager evaluates an item that entered the inbox at
/// `entered_at_ms`, under `mode`.
///
/// `elapsed_after` is the elapsed-time schedule's delay (the configured
/// time-to-answer, or the time the autonomy curve takes to reach the bias
/// the Manager acts at); `deadline` is the session's cache, when the server
/// has an estimate; `decision_p90` the observed 90th percentile of the
/// Manager's decision time. A deadline evaluation already past (the item
/// arrived late) is scheduled at once, at `entered_at_ms`.
pub fn evaluation_at(
    mode: AutoAnswerTiming,
    entered_at_ms: u64,
    elapsed_after: Duration,
    deadline: Option<&CacheDeadline>,
    decision_p90: Duration,
) -> Evaluation {
    let elapsed = Evaluation {
        at_ms: entered_at_ms.saturating_add(millis(elapsed_after)),
        reason: EvaluationReason::Elapsed,
    };
    let Some(deadline) = deadline.filter(|deadline| deadline.applies()) else {
        return elapsed;
    };
    let margin = millis(fire_margin(deadline.lifetime, decision_p90));
    let fire = Evaluation {
        at_ms: deadline.deadline_ms.saturating_sub(margin).max(entered_at_ms),
        reason: EvaluationReason::CacheDeadline,
    };
    match mode {
        AutoAnswerTiming::Elapsed => elapsed,
        AutoAnswerTiming::CacheDeadline => fire,
        AutoAnswerTiming::Earliest if fire.at_ms <= elapsed.at_ms => fire,
        AutoAnswerTiming::Earliest => elapsed,
    }
}

/// The Manager's recent decision times, for the fire margin's 90th
/// percentile. Keeps the latest [`DECISION_TIME_WINDOW`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecisionTimes {
    times: VecDeque<Duration>,
}

impl DecisionTimes {
    /// Record one decision's duration.
    pub fn record(&mut self, took: Duration) {
        if self.times.len() == DECISION_TIME_WINDOW {
            self.times.pop_front();
        }
        self.times.push_back(took);
    }

    /// The 90th percentile (nearest rank) of the recorded times; zero before
    /// any was recorded.
    pub fn p90(&self) -> Duration {
        if self.times.is_empty() {
            return Duration::ZERO;
        }
        let mut sorted: Vec<Duration> = self.times.iter().copied().collect();
        sorted.sort_unstable();
        // Nearest rank: the ceil(0.9 n)-th smallest.
        let rank = (sorted.len() * 9).div_ceil(10);
        sorted[rank.saturating_sub(1)]
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "timing_tests.rs"]
mod tests;
