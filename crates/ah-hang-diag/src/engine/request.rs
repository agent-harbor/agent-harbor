// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The engine's inputs and outputs: what to diagnose
//! ([`DiagnosisRequest`]), what the ladder reports while it works
//! ([`DiagnosisProgress`]), and what it concludes ([`DiagnosisOutcome`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::classification::Classification;
use crate::evidence::{DiagnosticLevel, EscalationStep, HangEvidenceBundle, LadderEvent};

/// What to diagnose.
#[derive(Debug, Clone)]
pub struct DiagnosisRequest {
    /// The command's process (the root of its tree).
    pub pid: u32,
    /// The command line, for the bundle (redacted when the bundle is
    /// persisted).
    pub command: Option<String>,
    /// How long the command has been running.
    pub running_for: Duration,
    /// The tail of what the command printed, for the bundle's output sample
    /// and for prompt detection.
    pub recent_output: Option<String>,
    /// A live counter of the bytes the command has printed, maintained by
    /// the caller; read (never written) by the engine as a progress signal.
    pub output_bytes: Option<Arc<AtomicU64>>,
    /// A live flag, maintained by the caller: set while the command's output
    /// is **unknown**, because a process of its tree stopped reporting while
    /// it goes on (`ReportsEnd`). Read at every use: the output signal then
    /// leaves the progress score, and [`Self::recent_output`] corroborates
    /// no prompt (`specs/Agent-Anti-Halting.md`, "Output unknown").
    pub output_unknown: Option<Arc<AtomicBool>>,
    /// Whether forward progress makes the verdict [`Verdict::Progressing`]
    /// instead of [`Verdict::Stalled`]. With it `false` the engine judges
    /// only what the command waits in, and never answers progressing (a
    /// reminder about a stall already concluded asks this way).
    pub progress_aware: bool,
    /// Whether a progress-aware diagnosis runs the ladder to the end instead
    /// of stopping at the first level that sees progress. The verdict is
    /// still [`Verdict::Progressing`] when any level saw the tree progress
    /// or its focus active; only the bundle is the full ladder's.
    ///
    /// A caller that has used up its deadline extensions sets it: it wants
    /// the full classification for the bundle, yet a command that is
    /// working must still never be concluded stalled
    /// (`specs/Agent-Anti-Halting.md` `AAH-AREQ3` and § "The conclusion,
    /// and what reaches the agent's queue"). Ignored when
    /// [`Self::progress_aware`] is `false`.
    pub full_ladder: bool,
}

impl DiagnosisRequest {
    /// A request for `pid` with no context.
    pub fn new(pid: u32) -> Self {
        Self {
            pid,
            command: None,
            running_for: Duration::ZERO,
            recent_output: None,
            output_bytes: None,
            output_unknown: None,
            progress_aware: true,
            full_ladder: false,
        }
    }

    /// Set the command line.
    #[must_use]
    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    /// Set how long the command has been running.
    #[must_use]
    pub fn with_running_for(mut self, running_for: Duration) -> Self {
        self.running_for = running_for;
        self
    }

    /// Set the recent output.
    #[must_use]
    pub fn with_recent_output(mut self, output: impl Into<String>) -> Self {
        self.recent_output = Some(output.into());
        self
    }

    /// Share the caller's output byte counter.
    #[must_use]
    pub fn with_output_bytes(mut self, counter: Arc<AtomicU64>) -> Self {
        self.output_bytes = Some(counter);
        self
    }

    /// Share the caller's output-unknown flag ([`Self::output_unknown`]).
    #[must_use]
    pub fn with_output_unknown(mut self, flag: Arc<AtomicBool>) -> Self {
        self.output_unknown = Some(flag);
        self
    }

    /// Whether the command's output is unknown now.
    pub fn output_is_unknown(&self) -> bool {
        self.output_unknown.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    /// Set whether progress ends the diagnosis.
    #[must_use]
    pub fn with_progress_aware(mut self, progress_aware: bool) -> Self {
        self.progress_aware = progress_aware;
        self
    }

    /// Set whether a progress-aware diagnosis runs the full ladder instead
    /// of stopping at the first sign of progress ([`Self::full_ladder`]).
    #[must_use]
    pub fn with_full_ladder(mut self, full_ladder: bool) -> Self {
        self.full_ladder = full_ladder;
        self
    }

    /// Whether progress, once seen, ends the ladder at that level.
    pub(crate) fn stops_on_progress(&self) -> bool {
        self.progress_aware && !self.full_ladder
    }
}

/// What the ladder reports while it works. Diagnostic detail, never a
/// decision — exactly the [`LadderEvent::Escalating`] steps of M7's
/// vocabulary ([`Self::ladder_event`]).
#[derive(Debug, Clone, PartialEq)]
pub enum DiagnosisProgress {
    /// A level started.
    LevelStarted {
        /// The command's pid.
        pid: u32,
        /// The level.
        level: DiagnosticLevel,
    },
    /// A level finished with an interim classification.
    LevelCompleted {
        /// The command's pid.
        pid: u32,
        /// The level.
        level: DiagnosticLevel,
        /// What the ladder believes after it.
        classification: Classification,
    },
}

impl DiagnosisProgress {
    /// The level this is about.
    pub fn level(&self) -> DiagnosticLevel {
        match self {
            Self::LevelStarted { level, .. } | Self::LevelCompleted { level, .. } => *level,
        }
    }

    /// The M7 escalation step.
    pub fn escalation_step(&self) -> EscalationStep {
        match self {
            Self::LevelStarted { level, .. } => EscalationStep::DiagnosisStarted { level: *level },
            Self::LevelCompleted { .. } => EscalationStep::DiagnosisCompleted,
        }
    }

    /// The M7 ladder event: always [`LadderEvent::Escalating`].
    pub fn ladder_event(&self) -> LadderEvent {
        let pid = match self {
            Self::LevelStarted { pid, .. } | Self::LevelCompleted { pid, .. } => *pid,
        };
        LadderEvent::Escalating {
            pid,
            step: self.escalation_step(),
        }
    }
}

/// What the diagnosis decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The command is stalled; the bundle says on what.
    Stalled,
    /// The command is making forward progress and should be given more time
    /// (only when the request was progress-aware; with
    /// [`DiagnosisRequest::full_ladder`], after the whole ladder ran).
    Progressing {
        /// What progress was seen.
        reason: String,
    },
}

/// The result of one diagnosis.
#[derive(Debug, Clone)]
pub struct DiagnosisOutcome {
    /// Stalled or progressing.
    pub verdict: Verdict,
    /// The evidence. Not yet redacted: the conclusion step redacts it before
    /// it is persisted.
    pub bundle: HangEvidenceBundle,
    /// How long the diagnosis took.
    pub elapsed: Duration,
}

impl DiagnosisOutcome {
    /// Whether the verdict is [`Verdict::Stalled`].
    pub fn is_stalled(&self) -> bool {
        self.verdict == Verdict::Stalled
    }
}
