// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the Anti-Halting Monitor's **behavioural** detectors — the agent loop
//! detector (`ah-loop-detector`) and the thinking-stall detector
//! (`ah-stall-detector`) — report to the agent notification channel.
//!
//! The hang ladder ([`super::ladder`]) watches one **command**: a process that
//! stopped making progress. These two watch the **agent**: it keeps running
//! the same command, re-reading the same file, re-running the same failing
//! test (`specs/Agent-Anti-Halting.md` § "Agent Loop Detector"), or it
//! deliberates for a long time without editing anything or running anything
//! (§ "Agent Thinking Stall Detector"). Nothing about the process tree shows
//! either: every command exits cleanly, every signal stays green.
//!
//! The contract is the ladder's, for the same reason: only the **conclusion**
//! is news.
//!
//!   * [`BehaviourEvent::LoopConcluded`] / [`BehaviourEvent::StallConcluded`]
//!     — the detector concluded that the pattern holds. Published **once**:
//!     the detector keeps seeing the pattern on every check while it lasts,
//!     and a consumer must not turn that into a line per check.
//!   * [`BehaviourEvent::LoopResolved`] / [`BehaviourEvent::StallResolved`] —
//!     the pattern stopped (the agent ran something else, or made a
//!     meaningful change), so a standing conclusion no longer applies and the
//!     consumer retracts it.
//!
//! # What a conclusion carries, and what it must not
//!
//! Only **substrate-computed** facts: the closed-vocabulary
//! [`BehaviourPattern`], how many repetitions or how long, and how the
//! conclusion is delivered. Deliberately **not** the repeated command, the
//! path read or the test name. Those are text the agent assembled, often from
//! a file it read or a page it fetched, so putting them in a summary the
//! channel labels `trust: substrate` is exactly the mislabelling the
//! `stall.concluded` summary already refuses (`super::ladder`, and
//! `specs/Agent-Notification-Channel.md` § "1. Halting and stall detection").
//! The agent knows which command it has been repeating; what it cannot see is
//! that it has been repeating it.
//!
//! The vocabulary lives here, next to [`super::ladder`], for the same reason:
//! the monitor that produces the events (`ah-command-trace-server`) and the
//! notification channel that consumes them (`ah-notification-routing`) both
//! already depend on this crate, and neither depends on the other.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::ladder::StallDelivery;

/// The behavioural pattern a conclusion names: the closed vocabulary of the
/// two detectors, in the spelling `specs/Agent-Anti-Halting.md` uses.
///
/// The first four are the loop detector's
/// (`ah_loop_detector::LoopPattern`), the last four the thinking-stall
/// detector's (`ah_stall_detector::StallType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BehaviourPattern {
    /// The same command run over and over (`>3` times with `<5%` difference).
    CommandLoop,
    /// The same file read over and over without an edit between the reads.
    ReadLoop,
    /// The same test command run over and over with the same failure.
    TestLoop,
    /// Two or more commands alternating, `A→B→A→B`.
    Oscillation,
    /// No activity of any kind for the stall timeout.
    CompleteStall,
    /// Model turns without any workspace change.
    AnalysisParalysis,
    /// Files read without any file written.
    ResearchLoop,
    /// The same files written and deleted in cycles.
    Thrashing,
}

impl BehaviourPattern {
    /// Every pattern, in declaration order: the loop detector's four, then
    /// the thinking-stall detector's four.
    ///
    /// The halt mechanism catalogue ([`crate::halt_mechanisms`]) keys one
    /// `behaviour.*` entry per variant and proves the two agree. A variant
    /// added here must be added to this list: `code` is an exhaustive
    /// `match`, so it does not compile without one, and the catalogue test
    /// then requires its entry.
    pub const ALL: &'static [BehaviourPattern] = &[
        BehaviourPattern::CommandLoop,
        BehaviourPattern::ReadLoop,
        BehaviourPattern::TestLoop,
        BehaviourPattern::Oscillation,
        BehaviourPattern::CompleteStall,
        BehaviourPattern::AnalysisParalysis,
        BehaviourPattern::ResearchLoop,
        BehaviourPattern::Thrashing,
    ];

    /// The closed-vocabulary code, as the spec's tables spell it.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::CommandLoop => "command_loop",
            Self::ReadLoop => "read_loop",
            Self::TestLoop => "test_loop",
            Self::Oscillation => "oscillation",
            Self::CompleteStall => "complete_stall",
            Self::AnalysisParalysis => "analysis_paralysis",
            Self::ResearchLoop => "research_loop",
            Self::Thrashing => "thrashing",
        }
    }

    /// One clause naming the pattern, for an event summary. Fixed text:
    /// nothing here is derived from what the agent ran or read.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::CommandLoop => "the same command is being run over and over",
            Self::ReadLoop => "the same file is being read over and over without an edit",
            Self::TestLoop => "the same test command keeps failing the same way",
            Self::Oscillation => "the same commands are alternating in a cycle",
            Self::CompleteStall => "no activity of any kind",
            Self::AnalysisParalysis => "model turns without any workspace change",
            Self::ResearchLoop => "files are being read without anything being written",
            Self::Thrashing => "the same files are written and deleted in cycles",
        }
    }

    /// Whether this is the loop detector's pattern (rather than the
    /// thinking-stall detector's). The two publish different event kinds, and
    /// this is what tells them apart without a second field that could
    /// disagree with the pattern.
    #[must_use]
    pub fn is_loop(self) -> bool {
        matches!(
            self,
            Self::CommandLoop | Self::ReadLoop | Self::TestLoop | Self::Oscillation
        )
    }
}

/// A behavioural detector's conclusion: substrate-computed facts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BehaviourConclusion {
    /// What was detected.
    pub pattern: BehaviourPattern,
    /// How many repetitions the loop detector counted; `0` for a thinking
    /// stall, which is measured in time rather than repetitions.
    pub repetitions: u32,
    /// How long the thinking stall has lasted; zero for a loop, which is
    /// counted rather than timed.
    pub lasted: Duration,
    /// How the conclusion reaches the agent.
    ///
    /// Always [`StallDelivery::Monitor`] today, and the type is here so that
    /// the decision is recorded rather than assumed: `auto_background`
    /// delivery detaches a hung **command** from the tool call waiting on it,
    /// and a behavioural conclusion is about the agent between tool calls —
    /// there is no command to detach and no blocked call to release. See
    /// `specs/Agent-Anti-Halting.md` § "Agent Loop Detector".
    pub delivery: StallDelivery,
}

impl BehaviourConclusion {
    /// A loop conclusion: `repetitions` occurrences of `pattern`.
    #[must_use]
    pub fn loop_pattern(pattern: BehaviourPattern, repetitions: u32) -> Self {
        Self {
            pattern,
            repetitions,
            lasted: Duration::ZERO,
            delivery: StallDelivery::Monitor,
        }
    }

    /// A thinking-stall conclusion: `pattern`, standing for `lasted`.
    #[must_use]
    pub fn thinking_stall(pattern: BehaviourPattern, lasted: Duration) -> Self {
        Self {
            pattern,
            repetitions: 0,
            lasted,
            delivery: StallDelivery::Monitor,
        }
    }
}

/// What the behavioural detectors report to their observers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum BehaviourEvent {
    /// The loop detector concluded that a loop pattern holds.
    LoopConcluded(BehaviourConclusion),
    /// The standing loop stopped: the agent did something else.
    LoopResolved,
    /// The thinking-stall detector concluded that the agent is not making
    /// meaningful progress.
    StallConcluded(BehaviourConclusion),
    /// The standing thinking stall stopped: the agent made a meaningful
    /// change.
    StallResolved,
}

impl BehaviourEvent {
    /// The conclusion this event carries, if it is one.
    #[must_use]
    pub fn conclusion(&self) -> Option<&BehaviourConclusion> {
        match self {
            Self::LoopConcluded(conclusion) | Self::StallConcluded(conclusion) => Some(conclusion),
            Self::LoopResolved | Self::StallResolved => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each pattern belongs to exactly one detector, and the two sets are the
    /// spec's tables. A pattern added on one side without a decision about
    /// which event kind publishes it would otherwise silently join the loop
    /// kind.
    #[test]
    fn every_pattern_belongs_to_exactly_one_detector() {
        let loops = [
            BehaviourPattern::CommandLoop,
            BehaviourPattern::ReadLoop,
            BehaviourPattern::TestLoop,
            BehaviourPattern::Oscillation,
        ];
        let stalls = [
            BehaviourPattern::CompleteStall,
            BehaviourPattern::AnalysisParalysis,
            BehaviourPattern::ResearchLoop,
            BehaviourPattern::Thrashing,
        ];
        for pattern in loops {
            assert!(
                pattern.is_loop(),
                "{} is the loop detector's",
                pattern.code()
            );
        }
        for pattern in stalls {
            assert!(
                !pattern.is_loop(),
                "{} is the thinking-stall detector's",
                pattern.code()
            );
        }
        let mut codes: Vec<&str> =
            loops.iter().chain(stalls.iter()).map(|pattern| pattern.code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 8, "every pattern has its own code");
    }

    /// A conclusion carries no text an agent assembled: serializing one must
    /// never be able to leak a command line, a path or a test name, because
    /// the channel labels its summary `trust: substrate`.
    #[test]
    fn a_conclusion_carries_no_agent_text() {
        let conclusion = BehaviourConclusion::loop_pattern(BehaviourPattern::CommandLoop, 7);
        let serialized = serde_json::to_string(&conclusion).expect("serialize");
        assert!(
            !serialized.contains('/'),
            "no path-shaped text can reach a conclusion: {serialized}"
        );
        assert_eq!(conclusion.delivery, StallDelivery::Monitor);
        assert_eq!(conclusion.repetitions, 7);
        assert_eq!(conclusion.lasted, Duration::ZERO);
    }
}
