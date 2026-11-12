// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`EngineConfig`]: the knobs of `[anti_halting.diagnostics]`
//! (`specs/Agent-Anti-Halting.md` § "Configuration") the engine honours.

use std::time::Duration;

use crate::budget::{L0_BUDGET_MS, L1_BUDGET_MS, L2_BUDGET_MS, L3_BUDGET_MS};
use crate::evidence::DiagnosticLevel;
use crate::progress::ScoringConfig;

/// The spec's default hard cap on diagnostic time per incident.
pub const DEFAULT_TOTAL_BUDGET: Duration = Duration::from_secs(5);

/// The spec's default number of stack samples per thread.
pub const DEFAULT_STACK_SAMPLES: usize = 5;

/// The spec's default stack sampling window.
pub const DEFAULT_STACK_SAMPLE_WINDOW: Duration = Duration::from_millis(250);

/// The spec's escalation stop: "if classification.confidence > 0.9 return".
pub const DEFAULT_EARLY_STOP_CONFIDENCE: f32 = 0.9;

/// How many processes of a command's tree L0 classifies to find the focus.
pub const DEFAULT_MAX_TREE_PROCESSES: usize = 16;

/// The shortest span a progress-aware diagnosis observes the command over
/// before it judges whether the command is progressing.
///
/// Progress is a rate (`specs/Agent-Anti-Halting.md` § "Diagnostic
/// Escalation Ladder"), and a rate measured over a window shorter than the
/// command's own rhythm of work reads zero for a command that is working:
/// a download writing a chunk every 50 ms does nothing at all in any 10 ms
/// slice between two chunks. Without a floor the window was whatever the
/// levels happened to take -- on Linux, where L1 reads `/proc` once and L2
/// returns at once when kernel stacks are unreadable, a few milliseconds --
/// so the verdict on a writing command was a coin toss weighted by how long
/// its sleeps were. 400 ms is macOS's L1 interval
/// (`macos::L1_INTERVAL`), which already spanned this window and
/// is why the same command was judged reliably on macOS; it fits inside
/// L1's 1 s budget.
pub const DEFAULT_PROGRESS_WINDOW: Duration = Duration::from_millis(400);

/// Engine configuration. See the module documentation.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// The deepest level to run (`level = "L0" | ... | "L3"`; `auto` is L3).
    /// L4 (dumps) is not implemented by this engine.
    pub max_level: DiagnosticLevel,
    /// Hard cap on the whole diagnosis (`budget`, default 5 s). Each level's
    /// own budget is clamped to what remains of this.
    pub total_budget: Duration,
    /// Per-level budgets: L0 ≤ 200 ms, L1 ≤ 1 s, L2 ≤ 3 s, L3 ≤ 10 s
    /// (`specs/Agent-Anti-Halting.md` § "Diagnostic Escalation Ladder").
    pub level_budgets: [Duration; 4],
    /// Stop escalating once a level reaches this confidence.
    pub early_stop_confidence: f32,
    /// Stack samples per thread (`stack_samples`).
    pub stack_samples: usize,
    /// Window the stack samples are spread over (`stack_sample_window`).
    pub stack_sample_window: Duration,
    /// Inspect socket states at L3 (`capture_network`).
    pub capture_network: bool,
    /// Record the focus process's descriptors in the bundle
    /// (`capture_open_fds`).
    pub capture_open_fds: bool,
    /// Run runtime-native probes (JVM thread dumps, Node.js reports) that are
    /// safe for the process (`capture_runtime_dumps`).
    pub capture_runtime_dumps: bool,
    /// How many processes of the tree L0 classifies when looking for the
    /// process the hang is in.
    pub max_tree_processes: usize,
    /// EWMA progress scoring parameters (`[anti_halting.timeouts]`
    /// `ewma_alpha`, `progress_threshold`, `stuck_threshold`).
    pub scoring: ScoringConfig,
    /// Stack samples required before a stable stack is read as one
    /// (`[anti_halting.timeouts] stable_stack_samples`, default 3).
    pub stable_stack_samples: usize,
    /// Prompt patterns (regular expressions) a command's output is matched
    /// against, beside the built-in ones (`[anti_halting]
    /// interactive_patterns`).
    pub interactive_patterns: Vec<String>,
    /// The least time a progress-aware diagnosis lets pass between its
    /// first progress sample (L0) and the one it judges progress on (L1),
    /// clamped to L1's budget. See [`DEFAULT_PROGRESS_WINDOW`].
    pub progress_window: Duration,
}

/// The spec's default number of identical stack samples a stable stack
/// needs.
pub const DEFAULT_STABLE_STACK_SAMPLES: usize = 3;

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_level: DiagnosticLevel::L3,
            total_budget: DEFAULT_TOTAL_BUDGET,
            level_budgets: [
                Duration::from_millis(L0_BUDGET_MS),
                Duration::from_millis(L1_BUDGET_MS),
                Duration::from_millis(L2_BUDGET_MS),
                Duration::from_millis(L3_BUDGET_MS),
            ],
            early_stop_confidence: DEFAULT_EARLY_STOP_CONFIDENCE,
            stack_samples: DEFAULT_STACK_SAMPLES,
            stack_sample_window: DEFAULT_STACK_SAMPLE_WINDOW,
            capture_network: true,
            capture_open_fds: true,
            capture_runtime_dumps: true,
            max_tree_processes: DEFAULT_MAX_TREE_PROCESSES,
            scoring: ScoringConfig::default(),
            stable_stack_samples: DEFAULT_STABLE_STACK_SAMPLES,
            interactive_patterns: Vec::new(),
            progress_window: DEFAULT_PROGRESS_WINDOW,
        }
    }
}

impl EngineConfig {
    /// The budget of `level`.
    pub fn level_budget(&self, level: DiagnosticLevel) -> Duration {
        self.level_budgets[usize::from(level.as_u8()).min(3)]
    }

    /// The interval between stack samples: the window spread over the
    /// sample count.
    pub fn stack_sample_interval(&self) -> Duration {
        let samples = u32::try_from(self.stack_samples.max(1)).unwrap_or(u32::MAX);
        (self.stack_sample_window / samples).max(Duration::from_millis(1))
    }

    /// Set the deepest level.
    #[must_use]
    pub fn with_max_level(mut self, level: DiagnosticLevel) -> Self {
        self.max_level = level;
        self
    }

    /// Set the hard cap.
    #[must_use]
    pub fn with_total_budget(mut self, budget: Duration) -> Self {
        self.total_budget = budget;
        self
    }

    /// Set one level's budget.
    #[must_use]
    pub fn with_level_budget(mut self, level: DiagnosticLevel, budget: Duration) -> Self {
        self.level_budgets[usize::from(level.as_u8()).min(3)] = budget;
        self
    }

    /// Set the early-stop confidence.
    #[must_use]
    pub fn with_early_stop_confidence(mut self, confidence: f32) -> Self {
        self.early_stop_confidence = confidence;
        self
    }

    /// Enable or disable L3 socket inspection.
    #[must_use]
    pub fn with_capture_network(mut self, enabled: bool) -> Self {
        self.capture_network = enabled;
        self
    }

    /// Set the progress observation window.
    #[must_use]
    pub fn with_progress_window(mut self, window: Duration) -> Self {
        self.progress_window = window;
        self
    }

    /// Enable or disable runtime probes.
    #[must_use]
    pub fn with_capture_runtime_dumps(mut self, enabled: bool) -> Self {
        self.capture_runtime_dumps = enabled;
        self
    }
}
