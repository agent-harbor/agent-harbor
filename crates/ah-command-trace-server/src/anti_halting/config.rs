// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration for the anti-halting system.
//!
//! This module provides [`AntiHaltingConfig`], which controls the behavior of
//! the anti-halting monitor including timeouts, output limits, and detection
//! thresholds.
//!
//! # Default Configuration
//!
//! The default configuration is tuned for typical agent use cases:
//!
//! - 30-second initial timeout before diagnostics begin
//! - Progress-aware timeout extension enabled
//! - 10,000 line / 10MB output limit before truncation
//! - Loop and stall detection enabled
//!
//! # Environment-Specific Configuration
//!
//! For CI/CD environments, use [`AntiHaltingConfig::non_interactive()`] which
//! applies more aggressive timeouts and automatic flag injection for common
//! commands.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

use super::process_timeouts::{PROCESS_TIMEOUT_KEYS, ProcessTimeoutSettings, ProcessTimeouts};

/// Default initial timeout before diagnostic escalation begins.
pub const DEFAULT_INITIAL_TIMEOUT_SECS: u64 = 30;

/// Default maximum output lines before truncation.
pub const DEFAULT_MAX_OUTPUT_LINES: usize = 10_000;

/// Default maximum output bytes before truncation (10 MB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 10 * 1024 * 1024;

/// Default head lines to preserve when truncating output.
pub const DEFAULT_HEAD_LINES: usize = 30;

/// Default tail lines to preserve when truncating output.
pub const DEFAULT_TAIL_LINES: usize = 20;

/// Default directory evidence bundles are persisted under, relative to the
/// monitored command's working directory — the `.ah/diagnostics/` location
/// `specs/Agent-Anti-Halting.md` § "Mitigation Actions" prints in its
/// `FULL EVIDENCE:` line.
pub const DEFAULT_EVIDENCE_DIR: &str = ".ah/diagnostics";

fn default_evidence_dir() -> PathBuf {
    PathBuf::from(DEFAULT_EVIDENCE_DIR)
}

/// How deep the diagnostic escalation ladder may go (`[anti_halting.diagnostics]
/// level`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DiagnosticDepth {
    /// Escalate as far as needed (L3).
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// Stop after L0.
    L0,
    /// Stop after L1.
    L1,
    /// Stop after L2.
    L2,
    /// Up to L3.
    L3,
    /// The spec's L4 (core and runtime dumps). The engine implements no L4,
    /// so this runs up to L3; it is accepted so a configuration written
    /// against the spec's `auto|L0|L1|L2|L3|L4` does not fail to load.
    L4,
}

impl DiagnosticDepth {
    /// The deepest level the engine runs.
    #[must_use]
    pub fn max_level(self) -> ah_hang_diag::DiagnosticLevel {
        use ah_hang_diag::DiagnosticLevel;
        match self {
            Self::Auto | Self::L3 | Self::L4 => DiagnosticLevel::L3,
            Self::L0 => DiagnosticLevel::L0,
            Self::L1 => DiagnosticLevel::L1,
            Self::L2 => DiagnosticLevel::L2,
        }
    }
}

/// `[anti_halting.diagnostics]` (`specs/Agent-Anti-Halting.md` §
/// "Configuration"): what the `HangDiagnosticEngine` may do when a command
/// passes its deadline. Durations are written with a unit — `"250ms"`,
/// `"5s"`, `"1m"` — because these fields mix millisecond and second scales
/// (and the sibling `initial_timeout` reads a bare number as seconds), so a
/// bare number would be ambiguous and is refused.
///
/// `freeze_before_capture` is read but not acted on here: freezing the
/// process group is a Linux cgroup v2 operation (Agent Notification Channel
/// M13), and has no macOS counterpart. The spec's `artifacts_dir` is
/// [`AntiHaltingConfig::evidence_dir`] (which accepts that name too).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticsConfig {
    /// How deep the ladder may go (`auto`, `L0`–`L3`). Default `auto`.
    pub level: DiagnosticDepth,
    /// Hard cap on diagnostic time per incident. Default 5 s.
    #[serde(with = "duration_text")]
    pub budget: Duration,
    /// Stack samples per thread at L2. Default 5.
    pub stack_samples: usize,
    /// Window the stack samples are spread over. Default 250 ms.
    #[serde(with = "duration_text")]
    pub stack_sample_window: Duration,
    /// Inspect socket states at L3. Default true.
    pub capture_network: bool,
    /// Record the stuck process's open descriptors. Default true.
    pub capture_open_fds: bool,
    /// Run non-destructive runtime probes (JVM `jcmd`, Node.js reports when
    /// enabled). Default true.
    pub capture_runtime_dumps: bool,
    /// Persist the evidence bundle of a concluded stall. Default true; when
    /// false the conclusion is reported without a bundle reference.
    pub store_artifacts: bool,
    /// Where bundles are persisted (`artifacts_dir`). `None` is the default
    /// `.ah/diagnostics`; [`AntiHaltingSettings::to_monitor_config`] makes it
    /// the monitor's [`AntiHaltingConfig::evidence_dir`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifacts_dir: Option<PathBuf>,
    /// Freeze the command's process group before capturing evidence
    /// (`freeze_before_capture`): a Linux cgroup v2 operation, not
    /// honoured yet (Agent Notification Channel M13) and not applicable on
    /// macOS; see [`settings_notices`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freeze_before_capture: Option<bool>,
}

impl Default for DiagnosticsConfig {
    fn default() -> Self {
        Self {
            level: DiagnosticDepth::Auto,
            budget: ah_hang_diag::engine::DEFAULT_TOTAL_BUDGET,
            stack_samples: ah_hang_diag::engine::DEFAULT_STACK_SAMPLES,
            stack_sample_window: ah_hang_diag::engine::DEFAULT_STACK_SAMPLE_WINDOW,
            capture_network: true,
            capture_open_fds: true,
            capture_runtime_dumps: true,
            store_artifacts: true,
            artifacts_dir: None,
            freeze_before_capture: None,
        }
    }
}

impl DiagnosticsConfig {
    /// The engine configuration these settings select.
    #[must_use]
    pub fn to_engine_config(&self) -> ah_hang_diag::EngineConfig {
        let mut config = ah_hang_diag::EngineConfig::default()
            .with_max_level(self.level.max_level())
            .with_total_budget(self.budget)
            .with_capture_network(self.capture_network)
            .with_capture_runtime_dumps(self.capture_runtime_dumps);
        config.stack_samples = self.stack_samples.max(1);
        config.stack_sample_window = self.stack_sample_window;
        config.capture_open_fds = self.capture_open_fds;
        config
    }
}

/// Configuration for the anti-halting system.
///
/// This struct controls all aspects of the anti-halting monitor's behavior,
/// including timeout management, output limits, and detection features.
///
/// # Example
///
/// ```
/// use ah_command_trace_server::anti_halting::AntiHaltingConfig;
/// use std::time::Duration;
///
/// let config = AntiHaltingConfig::default()
///     .with_initial_timeout(Duration::from_secs(60))
///     .with_max_output_lines(5_000)
///     .with_loop_detection(true);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntiHaltingConfig {
    /// Initial timeout before diagnostics begin.
    ///
    /// When a command runs longer than this duration without completing,
    /// the monitor will begin progress sampling to determine if the process
    /// is making forward progress or is stuck.
    ///
    /// Default: 30 seconds
    #[serde(with = "humantime_serde")]
    pub initial_timeout: Duration,

    /// Whether to use progress-aware timeout extension.
    ///
    /// When enabled, the monitor tracks CPU usage, I/O activity, and output
    /// production. If a process is making measurable progress, the timeout
    /// is automatically extended to avoid killing legitimate long-running
    /// operations.
    ///
    /// Default: true
    pub progress_aware: bool,

    /// Maximum number of output lines before triggering truncation.
    ///
    /// When output exceeds this limit, the monitor will capture head/tail
    /// samples and redirect the remainder to a file, preventing context
    /// overflow in the agent.
    ///
    /// Default: 10,000 lines
    pub max_output_lines: usize,

    /// Maximum output bytes before triggering truncation.
    ///
    /// Similar to `max_output_lines`, but based on total byte count.
    /// Whichever limit is reached first will trigger truncation.
    ///
    /// Default: 10 MB (10,485,760 bytes)
    pub max_output_bytes: usize,

    /// Number of head lines to preserve when truncating.
    ///
    /// When output is truncated, this many lines from the beginning
    /// are preserved for the agent's context.
    ///
    /// Default: 30 lines
    pub head_lines: usize,

    /// Number of tail lines to preserve when truncating.
    ///
    /// When output is truncated, this many lines from the end
    /// are preserved for the agent's context.
    ///
    /// Default: 20 lines
    pub tail_lines: usize,

    /// Whether to enable loop detection.
    ///
    /// When enabled, the monitor tracks command patterns and detects
    /// when the agent appears to be stuck in a repetitive loop
    /// (e.g., running the same command repeatedly without progress).
    ///
    /// Default: true
    pub loop_detection: bool,

    /// Whether to enable stall detection.
    ///
    /// When enabled, the monitor tracks agent activity patterns and
    /// detects situations like analysis paralysis (many API calls but
    /// no file modifications) or research loops (reading files repeatedly
    /// without making changes).
    ///
    /// Default: true
    pub stall_detection: bool,

    /// Whether running in non-interactive mode.
    ///
    /// When enabled, the monitor applies stricter timeouts and may
    /// automatically inject flags for commands that typically require
    /// user interaction (e.g., `npm --yes`, `apt -y`).
    ///
    /// Default: false (auto-detected from environment)
    pub non_interactive: bool,

    /// Command loop detection threshold.
    ///
    /// Number of consecutive similar commands required to trigger
    /// loop detection. Higher values reduce false positives but
    /// delay detection.
    ///
    /// Default: 3
    pub loop_threshold: usize,

    /// Stall timeout duration.
    ///
    /// Duration without meaningful workspace changes before triggering
    /// stall detection.
    ///
    /// Default: 5 minutes
    #[serde(with = "humantime_serde")]
    pub stall_timeout: Duration,

    /// Timeout extensions granted on the first sign of progress.
    ///
    /// When progress-aware timeout extension is enabled, a diagnosis that
    /// sees the command progressing stops there and extends the deadline,
    /// this many times. After that each deadline runs the full diagnostic
    /// ladder: a command it still finds progressing is extended again (a
    /// working command is never concluded stalled,
    /// `specs/Agent-Anti-Halting.md` `AAH-AREQ3`), and one found stalled is
    /// concluded with the number of extensions it was granted in its
    /// evidence. With 0, the full ladder runs from the first deadline: a
    /// working command is still extended.
    ///
    /// Default: 10
    pub max_timeout_extensions: u32,

    /// Progress sampling interval.
    ///
    /// How frequently to sample process progress when monitoring
    /// a potentially stuck process.
    ///
    /// Default: 1 second
    #[serde(with = "humantime_serde")]
    pub sampling_interval: Duration,

    /// Where a concluded stall's evidence bundle is persisted.
    ///
    /// The bundle is what a class-1 notification points at, so the monitor
    /// writes it here (redacted, in the dated layout
    /// `ah_hang_diag::ArtifactStore` uses) before it reports the conclusion,
    /// and reports the bundle's **absolute** path so the reference resolves
    /// from any working directory. A relative value is resolved against the
    /// process's working directory at the time of the conclusion.
    ///
    /// Default: `.ah/diagnostics`
    #[serde(default = "default_evidence_dir", alias = "artifacts_dir")]
    pub evidence_dir: PathBuf,

    /// What the diagnostic engine may do (`[anti_halting.diagnostics]`).
    #[serde(default)]
    pub diagnostics: DiagnosticsConfig,

    /// Whether the monitor runs at all (`[anti_halting] enabled`). A
    /// component that instantiates monitors for live commands starts none
    /// when this is false. Default: true.
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// How long a progressing command's deadline is extended by
    /// (`[anti_halting.timeouts] extension_increment`). `None` is half of
    /// [`Self::initial_timeout`] (see [`Self::extension_duration`]).
    #[serde(skip)]
    pub extension_increment: Option<Duration>,

    /// What a concluded stall's bundle is redacted of beyond the credential
    /// patterns (`[anti_halting.redaction]`).
    #[serde(default)]
    pub redaction: ah_hang_diag::RedactionPolicy,

    /// The output guard's line rate limit, lines per second
    /// (`[anti_halting.output_guard] line_rate_limit`). Default 1000.
    #[serde(default = "default_line_rate_limit")]
    pub line_rate_limit: usize,

    /// How the engine judges progress and reads stacks and prompts
    /// (`[anti_halting.timeouts]` scoring keys, `[anti_halting]
    /// interactive_patterns`).
    #[serde(default)]
    pub engine_tuning: EngineTuning,

    /// How a concluded stall is delivered and how often it is reminded
    /// (`[anti_halting.process_timeouts]`, validated). The monitor reads the
    /// reminder schedule from it; the mode is resolved per command by the
    /// monitor's owner ([`ProcessTimeouts::resolve`]) and handed to the
    /// monitor as the delivery its conclusion records.
    #[serde(skip)]
    pub process_timeouts: ProcessTimeouts,

    /// `[anti_halting.loop_detector]` and `[anti_halting.thinking_stall]`
    /// beyond the two knobs [`Self::loop_threshold`] and
    /// [`Self::stall_timeout`] already carry.
    #[serde(default)]
    pub behaviour: BehaviourTuning,

    /// `[anti_halting.interactive_background]`: the `auto_background` takeover's
    /// [`ah_background_proc::BackgroundProcessManager`] configuration. Resolved
    /// by the monitor's owner, not the monitor itself, so it is skipped from
    /// the monitor-config wire shape like [`Self::process_timeouts`].
    #[serde(skip)]
    pub interactive_background: InteractiveBackgroundSettings,
}

fn default_true() -> bool {
    true
}

fn default_line_rate_limit() -> usize {
    ah_output_guard::OutputGuardConfig::default().line_rate_limit
}

/// The engine knobs `[anti_halting]` sets beside `[anti_halting.diagnostics]`
/// (`specs/Agent-Anti-Halting.md` § "Progress-Aware Timeouts"). `None` keeps
/// the engine's own value, which its fixtures are calibrated against.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineTuning {
    /// Progress score at or above which a command is progressing
    /// (`progress_threshold`, 0–1; the engine's default 0.1).
    pub progress_threshold: Option<f64>,
    /// Progress score below which a command is diagnosed rather than given a
    /// short extension (`stuck_threshold`, 0–1; the engine's default is half
    /// of `progress_threshold`).
    pub stuck_threshold: Option<f64>,
    /// EWMA smoothing factor of the progress score (`ewma_alpha`, 0–1
    /// exclusive of 0; default 0.3).
    pub ewma_alpha: Option<f64>,
    /// Identical stack samples a stable stack needs (`stable_stack_samples`,
    /// default 3).
    pub stable_stack_samples: Option<usize>,
    /// Prompt patterns (regular expressions) beside the built-in ones
    /// (`interactive_patterns`).
    pub interactive_patterns: Vec<String>,
}

/// The loop detector's and thinking-stall detector's knobs
/// (`specs/Agent-Anti-Halting.md` §§ "Agent Loop Detector" and "Agent
/// Thinking Stall Detector"), beyond the two
/// [`AntiHaltingConfig::loop_threshold`] and
/// [`AntiHaltingConfig::stall_timeout`] already carry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BehaviourTuning {
    /// `[anti_halting.loop_detector] window_size`: how many of the agent's
    /// recent actions the loop detector keeps. Default 20.
    pub loop_window: usize,
    /// `[anti_halting.loop_detector] file_read_repeat_threshold`. Default 3.
    pub read_loop_threshold: usize,
    /// `[anti_halting.loop_detector] test_repeat_threshold`. Default 3.
    pub test_loop_threshold: usize,
    /// `[anti_halting.loop_detector] oscillation_cycles`: how many `A→B`
    /// cycles, with nothing changed between them, are an `oscillation`.
    /// Default 3 — the spec's "A→B→A→B pattern >2 cycles".
    pub oscillation_cycles: usize,
    /// `[anti_halting.loop_detector] min_diff_percent`, as the similarity
    /// score the detector compares with: two commands that differ by less
    /// than this percentage are "the same". Default 5 % → 0.95.
    pub loop_similarity_threshold: f64,
    /// `[anti_halting.thinking_stall] warning_timeout`: how long without a
    /// meaningful change before the monitor logs an advisory (it publishes
    /// nothing — only [`AntiHaltingConfig::stall_timeout`] concludes).
    /// Default 5 minutes.
    pub stall_warning_timeout: Duration,
    /// `[anti_halting.thinking_stall] track_file_edits`: whether a file the
    /// agent wrote counts as meaningful progress. Default true. With it off
    /// the thinking-stall detector ignores writes, which makes a stall far
    /// easier to reach — the key exists because an operator may want exactly
    /// that for a session whose work is not edits.
    pub track_file_edits: bool,
    /// `[anti_halting.thinking_stall] track_tool_call_rate`: whether the
    /// agent's model turns count toward `analysis_paralysis`. Default true.
    pub track_tool_call_rate: bool,
}

impl Default for BehaviourTuning {
    fn default() -> Self {
        let loops = ah_loop_detector::LoopDetectorConfig::default();
        Self {
            loop_window: loops.history_depth,
            read_loop_threshold: loops.read_loop_threshold,
            test_loop_threshold: loops.test_loop_threshold,
            oscillation_cycles: loops.oscillation_cycles,
            loop_similarity_threshold: loops.similarity_threshold,
            stall_warning_timeout: Duration::from_secs(5 * 60),
            track_file_edits: true,
            track_tool_call_rate: true,
        }
    }
}

impl EngineTuning {
    /// Apply the valid knobs to `config` (invalid ones are reported by
    /// [`settings_notices`] and left at the engine's value).
    pub fn apply(&self, config: &mut ah_hang_diag::EngineConfig) {
        let unit = |value: &f64| (0.0..=1.0).contains(value);
        if let Some(threshold) = self.progress_threshold.filter(unit) {
            config.scoring.progress_threshold = threshold;
        }
        if let Some(threshold) = self.stuck_threshold.filter(unit) {
            config.scoring.stuck_threshold = Some(threshold);
        }
        if let Some(alpha) = self.ewma_alpha.filter(|alpha| *alpha > 0.0 && *alpha <= 1.0) {
            config.scoring.ewma_alpha = alpha;
        }
        if let Some(samples) = self.stable_stack_samples.filter(|samples| *samples >= 1) {
            config.stable_stack_samples = samples;
            config.scoring.stable_stack_threshold = samples;
        }
        config.interactive_patterns = self.interactive_patterns.clone();
    }
}

impl Default for AntiHaltingConfig {
    fn default() -> Self {
        Self {
            initial_timeout: Duration::from_secs(DEFAULT_INITIAL_TIMEOUT_SECS),
            progress_aware: true,
            max_output_lines: DEFAULT_MAX_OUTPUT_LINES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            head_lines: DEFAULT_HEAD_LINES,
            tail_lines: DEFAULT_TAIL_LINES,
            loop_detection: true,
            stall_detection: true,
            non_interactive: false,
            loop_threshold: 3,
            stall_timeout: Duration::from_secs(300), // 5 minutes
            max_timeout_extensions: 10,
            sampling_interval: Duration::from_secs(1),
            evidence_dir: default_evidence_dir(),
            diagnostics: DiagnosticsConfig::default(),
            enabled: true,
            extension_increment: None,
            redaction: ah_hang_diag::RedactionPolicy::default(),
            line_rate_limit: default_line_rate_limit(),
            engine_tuning: EngineTuning::default(),
            process_timeouts: ProcessTimeouts::default(),
            behaviour: BehaviourTuning::default(),
            interactive_background: InteractiveBackgroundSettings::default(),
        }
    }
}

impl AntiHaltingConfig {
    /// Creates a new configuration with default values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a configuration optimized for non-interactive (CI/CD) environments.
    ///
    /// This configuration:
    /// - Sets `non_interactive` to true
    /// - Uses shorter timeouts
    /// - Has stricter output limits
    #[must_use]
    pub fn non_interactive() -> Self {
        Self {
            initial_timeout: Duration::from_secs(60),
            progress_aware: true,
            max_output_lines: 5_000,
            max_output_bytes: 5 * 1024 * 1024, // 5 MB
            head_lines: 50,
            tail_lines: 30,
            loop_detection: true,
            stall_detection: true,
            non_interactive: true,
            loop_threshold: 2,                       // More sensitive in CI
            stall_timeout: Duration::from_secs(180), // 3 minutes
            max_timeout_extensions: 5,
            sampling_interval: Duration::from_secs(1),
            evidence_dir: default_evidence_dir(),
            diagnostics: DiagnosticsConfig::default(),
            enabled: true,
            extension_increment: None,
            redaction: ah_hang_diag::RedactionPolicy::default(),
            line_rate_limit: default_line_rate_limit(),
            engine_tuning: EngineTuning::default(),
            process_timeouts: ProcessTimeouts::default(),
            behaviour: BehaviourTuning::default(),
            interactive_background: InteractiveBackgroundSettings::default(),
        }
    }

    /// Creates a permissive configuration for long-running operations.
    ///
    /// This configuration:
    /// - Uses longer timeouts
    /// - Allows more output
    /// - Has higher thresholds for loop/stall detection
    #[must_use]
    pub fn permissive() -> Self {
        Self {
            initial_timeout: Duration::from_secs(300), // 5 minutes
            progress_aware: true,
            max_output_lines: 100_000,
            max_output_bytes: 100 * 1024 * 1024, // 100 MB
            head_lines: 100,
            tail_lines: 50,
            loop_detection: true,
            stall_detection: true,
            non_interactive: false,
            loop_threshold: 5,
            stall_timeout: Duration::from_secs(600), // 10 minutes
            max_timeout_extensions: 20,
            sampling_interval: Duration::from_secs(2),
            evidence_dir: default_evidence_dir(),
            diagnostics: DiagnosticsConfig::default(),
            enabled: true,
            extension_increment: None,
            redaction: ah_hang_diag::RedactionPolicy::default(),
            line_rate_limit: default_line_rate_limit(),
            engine_tuning: EngineTuning::default(),
            process_timeouts: ProcessTimeouts::default(),
            behaviour: BehaviourTuning::default(),
            interactive_background: InteractiveBackgroundSettings::default(),
        }
    }

    /// Sets the initial timeout before diagnostics begin.
    #[must_use]
    pub fn with_initial_timeout(mut self, timeout: Duration) -> Self {
        self.initial_timeout = timeout;
        self
    }

    /// Enables or disables progress-aware timeout extension.
    #[must_use]
    pub fn with_progress_aware(mut self, enabled: bool) -> Self {
        self.progress_aware = enabled;
        self
    }

    /// Sets the maximum output lines before truncation.
    #[must_use]
    pub fn with_max_output_lines(mut self, lines: usize) -> Self {
        self.max_output_lines = lines;
        self
    }

    /// Sets the maximum output bytes before truncation.
    #[must_use]
    pub fn with_max_output_bytes(mut self, bytes: usize) -> Self {
        self.max_output_bytes = bytes;
        self
    }

    /// Sets the number of head lines to preserve when truncating.
    #[must_use]
    pub fn with_head_lines(mut self, lines: usize) -> Self {
        self.head_lines = lines;
        self
    }

    /// Sets the number of tail lines to preserve when truncating.
    #[must_use]
    pub fn with_tail_lines(mut self, lines: usize) -> Self {
        self.tail_lines = lines;
        self
    }

    /// Enables or disables loop detection.
    #[must_use]
    pub fn with_loop_detection(mut self, enabled: bool) -> Self {
        self.loop_detection = enabled;
        self
    }

    /// Enables or disables stall detection.
    #[must_use]
    pub fn with_stall_detection(mut self, enabled: bool) -> Self {
        self.stall_detection = enabled;
        self
    }

    /// Sets non-interactive mode.
    #[must_use]
    pub fn with_non_interactive(mut self, enabled: bool) -> Self {
        self.non_interactive = enabled;
        self
    }

    /// Sets the loop detection threshold.
    #[must_use]
    pub fn with_loop_threshold(mut self, threshold: usize) -> Self {
        self.loop_threshold = threshold;
        self
    }

    /// Sets the stall timeout duration.
    #[must_use]
    pub fn with_stall_timeout(mut self, timeout: Duration) -> Self {
        self.stall_timeout = timeout;
        self
    }

    /// Sets the maximum number of timeout extensions.
    #[must_use]
    pub fn with_max_timeout_extensions(mut self, max: u32) -> Self {
        self.max_timeout_extensions = max;
        self
    }

    /// Sets the progress sampling interval.
    #[must_use]
    pub fn with_sampling_interval(mut self, interval: Duration) -> Self {
        self.sampling_interval = interval;
        self
    }

    /// Sets where concluded stalls' evidence bundles are persisted.
    #[must_use]
    pub fn with_evidence_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.evidence_dir = dir.into();
        self
    }

    /// Sets the diagnostic engine settings.
    #[must_use]
    pub fn with_diagnostics(mut self, diagnostics: DiagnosticsConfig) -> Self {
        self.diagnostics = diagnostics;
        self
    }

    /// Enables or disables the monitor (`[anti_halting] enabled`).
    #[must_use]
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Sets how long a progressing command's deadline is extended by.
    #[must_use]
    pub fn with_extension_increment(mut self, increment: Duration) -> Self {
        self.extension_increment = Some(increment);
        self
    }

    /// Sets what concluded stalls' bundles are redacted of.
    #[must_use]
    pub fn with_redaction(mut self, redaction: ah_hang_diag::RedactionPolicy) -> Self {
        self.redaction = redaction;
        self
    }

    /// Sets the interactive background-management policy
    /// (`[anti_halting.interactive_background]`).
    #[must_use]
    pub fn with_interactive_background(
        mut self,
        interactive_background: InteractiveBackgroundSettings,
    ) -> Self {
        self.interactive_background = interactive_background;
        self
    }

    /// Sets the process-timeout delivery policy (`[anti_halting.process_timeouts]`).
    #[must_use]
    pub fn with_process_timeouts(mut self, process_timeouts: ProcessTimeouts) -> Self {
        self.process_timeouts = process_timeouts;
        self
    }

    /// How long a deadline is extended when the command is making progress:
    /// [`Self::extension_increment`], or half of the initial timeout.
    #[must_use]
    pub fn extension_duration(&self) -> Duration {
        self.extension_increment
            .unwrap_or(self.initial_timeout / 2)
            .max(Duration::from_millis(1))
    }

    /// Converts this config into an `OutputGuardConfig` for the output guard.
    #[must_use]
    pub fn to_output_guard_config(&self) -> ah_output_guard::OutputGuardConfig {
        let mut config = ah_output_guard::OutputGuardConfig::default()
            .with_max_lines(self.max_output_lines)
            .with_max_bytes(self.max_output_bytes)
            .with_head_lines(self.head_lines)
            .with_tail_lines(self.tail_lines);
        config.line_rate_limit = self.line_rate_limit;
        config
    }

    /// The diagnostic engine's configuration: [`DiagnosticsConfig`] and the
    /// [`EngineTuning`] knobs.
    #[must_use]
    pub fn to_engine_config(&self) -> ah_hang_diag::EngineConfig {
        let mut config = self.diagnostics.to_engine_config();
        self.engine_tuning.apply(&mut config);
        config
    }

    /// Converts this config into a `LoopDetectorConfig` for the loop detector.
    #[must_use]
    pub fn to_loop_detector_config(&self) -> ah_loop_detector::LoopDetectorConfig {
        let tuning = &self.behaviour;
        ah_loop_detector::LoopDetectorConfig::default()
            .with_history_depth(tuning.loop_window.max(1))
            .with_command_loop_threshold(self.loop_threshold.max(1))
            .with_read_loop_threshold(tuning.read_loop_threshold.max(1))
            .with_test_loop_threshold(tuning.test_loop_threshold.max(1))
            .with_oscillation_cycles(tuning.oscillation_cycles.max(1))
            .with_similarity_threshold(tuning.loop_similarity_threshold.clamp(0.0, 1.0))
    }

    /// Converts this config into a `StallDetectorConfig` for the stall detector.
    #[must_use]
    pub fn to_stall_detector_config(&self) -> ah_stall_detector::StallDetectorConfig {
        ah_stall_detector::StallDetectorConfig::default().with_stall_timeout(self.stall_timeout)
    }
}

/// The `[anti_halting]` configuration table as `specs/Agent-Anti-Halting.md`
/// § "Configuration" writes it — what a live monitor is built from.
///
/// [`AntiHaltingConfig`] is the monitor's own runtime configuration; this is
/// the user-facing shape, mapped onto it by [`Self::to_monitor_config`]:
///
/// | Key | Honoured as |
/// | --- | --- |
/// | `enabled` | whether live command execution runs monitors at all |
/// | `interactive_patterns` | prompt patterns beside the engine's built-in ones |
/// | `[timeouts] base_timeout` | the deadline before the ladder starts (`initial_timeout`), not before `min_runtime_before_stuck_check` |
/// | `[timeouts] extension_increment` | how far a progressing command's deadline moves |
/// | `[timeouts] max_extended_timeout` | the deadline up to which a diagnosis ends early, with an extension, at the first sign of progress (`max_timeout_extensions`); later deadlines run the full ladder, which extends a command still progressing |
/// | `[timeouts] sample_interval` | how often a live monitor is checked |
/// | `[timeouts] progress_threshold`, `stuck_threshold`, `ewma_alpha`, `stable_stack_samples` | the engine's progress scoring and stack reading ([`EngineTuning`]) |
/// | `[diagnostics]` | [`DiagnosticsConfig`] (with `artifacts_dir` the evidence directory) |
/// | `[redaction] redact_private_ips`, `redact_credentials_in_urls`, `custom_patterns`, `sensitive_paths` | [`ah_hang_diag::RedactionPolicy`] |
/// | `[output_guard] max_lines`, `max_bytes`, `line_rate_limit`, `preview_head_lines`, `preview_tail_lines` | the output guard the monitor feeds |
/// | `[process_timeouts] mode`, `initial_timeout`, `backoff_multiplier`, `max_notification_interval` | [`ProcessTimeouts`]: each conclusion's delivery and its reminder schedule |
/// | `[proxy_silence] enabled`, `threshold`, `on_silence`, `unattended_only` | [`ProxySilenceSettings`]: the LLM proxy's session-silence detector (`specs/Halt-Discovery.md` § "Session silence detection") |
/// | `[overload_resume] max_attempts`, `first_interval`, `max_interval`, `prompt`, `max_hold` | [`OverloadResumeSettings`]: the recorder's resume of a session a provider overload stopped (`specs/Halt-Discovery.md` § "Resuming after an overload the proxy could not absorb") |
///
/// Every other key is reported by [`settings_notices`] — with the milestone
/// that will honour it, or why it is refused — never silently accepted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AntiHaltingSettings {
    /// `[anti_halting] enabled`. Default true.
    pub enabled: bool,
    /// `[anti_halting] interactive_patterns`.
    pub interactive_patterns: Vec<String>,
    /// `[anti_halting.timeouts]`.
    pub timeouts: TimeoutSettings,
    /// `[anti_halting.diagnostics]`.
    pub diagnostics: DiagnosticsConfig,
    /// `[anti_halting.redaction]`.
    pub redaction: ah_hang_diag::RedactionPolicy,
    /// `[anti_halting.output_guard]`.
    pub output_guard: OutputGuardSettings,
    /// `[anti_halting.process_timeouts]`.
    #[serde(alias = "process-timeouts")]
    pub process_timeouts: ProcessTimeoutSettings,
    /// `[anti_halting.interactive_background]`.
    #[serde(alias = "interactive-background")]
    pub interactive_background: InteractiveBackgroundSettings,
    /// `[anti_halting.loop_detector]`.
    #[serde(alias = "loop-detector")]
    pub loop_detector: LoopDetectorSettings,
    /// `[anti_halting.thinking_stall]`.
    #[serde(alias = "thinking-stall")]
    pub thinking_stall: ThinkingStallSettings,
    /// `[anti_halting.proxy_silence]`. Underscores only — see
    /// [`ProxySilenceSettings`].
    pub proxy_silence: ProxySilenceSettings,
    /// `[anti_halting.overload_resume]`. Underscores only — see
    /// [`OverloadResumeSettings`].
    pub overload_resume: OverloadResumeSettings,
}

impl Default for AntiHaltingSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interactive_patterns: Vec::new(),
            timeouts: TimeoutSettings::default(),
            diagnostics: DiagnosticsConfig::default(),
            redaction: ah_hang_diag::RedactionPolicy::default(),
            output_guard: OutputGuardSettings::default(),
            process_timeouts: ProcessTimeoutSettings::default(),
            interactive_background: InteractiveBackgroundSettings::default(),
            loop_detector: LoopDetectorSettings::default(),
            thinking_stall: ThinkingStallSettings::default(),
            proxy_silence: ProxySilenceSettings::default(),
            overload_resume: OverloadResumeSettings::default(),
        }
    }
}

/// `[anti_halting.overload_resume]` (`specs/Halt-Discovery.md` § "Resuming
/// after an overload the proxy could not absorb" → Configuration, HD-AREQ6),
/// with the spec's defaults.
///
/// Like `[anti_halting.proxy_silence]` this does not configure the
/// in-process Anti-Halting Monitor: the launcher hands these values to the
/// recorder, whose overload-resume rule (`ah_recorder::overload_resume`)
/// opens an episode when a turn ends after the proxy handed an overload back
/// to the agent, and runs the resume schedule under them.
///
/// **Validated as it is read.** A value the rule cannot run under is
/// refused, with an error naming the key, rather than replaced: both
/// durations need a unit (a bare number is refused, as every `[anti_halting]`
/// duration refuses one), `first_interval` must be longer than zero and no
/// longer than `max_interval` (the schedule doubles from the one to the
/// other), `prompt` must not be empty, and `max_attempts` must be a whole
/// number that fits a `u32`. A refused value makes the `[anti_halting]`
/// table unusable, which the loader reports with this error, as it does
/// for any value of the wrong type here.
///
/// **`max_attempts`, `prompt` and `max_hold` are read from trusted scopes
/// only** (`ah_cli::security_floor::floor_overload_resume`): `prompt` is
/// typed into the session as Agent Harbor's own input, `max_attempts = 0`
/// turns the resume off, and `max_hold` trades the proxy's absorption
/// (HD-AREQ1) against the resume (a short cap hands every overload back at
/// once, a long one keeps a turn held), so a repository's
/// `.agents/config.toml` may set none of them; its value is ignored and
/// reported. The launcher applies that floor before it hands the values to
/// the recorder. `first_interval` and `max_interval` carry no floor.
///
/// `max_hold` (HD-AREQ7) is the longest the proxy may hold one agent turn
/// in total, across the agent's re-sends, before it stops absorbing and
/// hands the overload back at once. It does not pace the recorder: the
/// recorder declares it to the capture proxy of the command it records
/// (`ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV`), in
/// whole milliseconds. A duration with a unit, at least 1ms, default 60
/// minutes.
///
/// **This subsection takes the underscore spelling only**, as
/// `[anti_halting.proxy_silence]` does and for the same reason: the floor
/// matches the literal dotted path a layer wrote, so a second accepted
/// spelling of a floored key would be a bypass. A kebab spelling is reported
/// by [`settings_notices`] and ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawOverloadResumeSettings")]
pub struct OverloadResumeSettings {
    /// How many scheduled wakes an episode may take. `0` disables overload
    /// resume ([`Self::enabled`]). Default 1000.
    pub max_attempts: u32,
    /// The first wait after the stopped turn. Default 2 minutes.
    #[serde(serialize_with = "duration_text::serialize")]
    pub first_interval: Duration,
    /// The longest wait the doubling reaches. Default 15 minutes.
    #[serde(serialize_with = "duration_text::serialize")]
    pub max_interval: Duration,
    /// What the recorder types into the session to resume it.
    pub prompt: String,
    /// The longest the proxy holds one agent turn in total across the
    /// agent's re-sends (HD-AREQ7). Default 60 minutes.
    #[serde(serialize_with = "duration_text::serialize")]
    pub max_hold: Duration,
}

/// `[anti_halting.overload_resume] prompt`'s default.
const OVERLOAD_RESUME_DEFAULT_PROMPT: &str = "The session was interrupted due to Codex server \
     overload. Please resume all work. (Sent automatically by Agent Harbor.)";

impl Default for OverloadResumeSettings {
    fn default() -> Self {
        Self {
            max_attempts: 1000,
            first_interval: Duration::from_secs(2 * 60),
            max_interval: Duration::from_secs(15 * 60),
            prompt: OVERLOAD_RESUME_DEFAULT_PROMPT.to_string(),
            max_hold: Duration::from_secs(60 * 60),
        }
    }
}

impl OverloadResumeSettings {
    /// Whether overload resume is on: `max_attempts = 0` disables it
    /// (HD-AREQ6).
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.max_attempts > 0
    }

    /// Whether the values relate as the resume schedule needs: a positive
    /// `first_interval` no longer than `max_interval`, and a `prompt` with
    /// something in it. The error names the key and says why.
    ///
    /// # Errors
    ///
    /// The first relation that does not hold.
    pub fn validate(&self) -> Result<(), String> {
        if self.first_interval.is_zero() {
            return Err(
                "[anti_halting.overload_resume] first_interval must be longer than zero: the \
                 recorder waits it before the first wake"
                    .to_string(),
            );
        }
        if self.first_interval > self.max_interval {
            return Err(format!(
                "[anti_halting.overload_resume] first_interval ({}ms) is longer than \
                 max_interval ({}ms): the wait doubles from first_interval up to max_interval",
                self.first_interval.as_millis(),
                self.max_interval.as_millis()
            ));
        }
        if self.prompt.trim().is_empty() {
            return Err(
                "[anti_halting.overload_resume] prompt is empty: it is what the recorder types \
                 into the session to resume it"
                    .to_string(),
            );
        }
        // Under 1ms, zero included: a zero cap would hand every overload
        // back at once, and the cap reaches the proxy in whole milliseconds
        // (`AH_OVERLOAD_MAX_TURN_HOLD_MS`), where a shorter one reads `0`,
        // which the proxy takes for no cap at all.
        if self.max_hold < Duration::from_millis(1) {
            return Err(format!(
                "[anti_halting.overload_resume] max_hold ({}us) must be at least 1ms: a zero cap \
                 would hand every overload back at once, with no absorption at all, and the cap \
                 is declared to the proxy in whole milliseconds, where a shorter one would read \
                 0, which is no cap",
                self.max_hold.as_micros()
            ));
        }
        Ok(())
    }
}

/// `[anti_halting.overload_resume]` as written, before it is validated into
/// [`OverloadResumeSettings`]. Each value is kept as it was written so the
/// refusal can name the key and quote the value: `duration_text`'s own error
/// cannot say which key it was reading.
#[derive(Deserialize)]
#[serde(default)]
struct RawOverloadResumeSettings {
    max_attempts: serde_json::Value,
    first_interval: serde_json::Value,
    max_interval: serde_json::Value,
    prompt: serde_json::Value,
    max_hold: serde_json::Value,
}

impl Default for RawOverloadResumeSettings {
    fn default() -> Self {
        let defaults = OverloadResumeSettings::default();
        let duration =
            |duration: Duration| serde_json::Value::String(format!("{}ms", duration.as_millis()));
        Self {
            max_attempts: defaults.max_attempts.into(),
            first_interval: duration(defaults.first_interval),
            max_interval: duration(defaults.max_interval),
            prompt: defaults.prompt.into(),
            max_hold: duration(defaults.max_hold),
        }
    }
}

/// `value`, written for the duration `key`, or the refusal naming the key.
fn overload_resume_duration(key: &str, value: &serde_json::Value) -> Result<Duration, String> {
    match value {
        serde_json::Value::String(text) => duration_text::parse(text).ok_or_else(|| {
            format!(
                "[anti_halting.overload_resume] {key} = {value} is not a duration: write it with \
                 a unit on every term, e.g. \"90s\", \"2m\" or \"1h30m\""
            )
        }),
        serde_json::Value::Number(_) => Err(format!(
            "[anti_halting.overload_resume] {key} = {value} is a bare number, which is refused: \
             write it with a unit, e.g. \"2m\""
        )),
        _ => Err(format!(
            "[anti_halting.overload_resume] {key} = {value} is not a duration: write it as text \
             with a unit, e.g. \"2m\""
        )),
    }
}

impl TryFrom<RawOverloadResumeSettings> for OverloadResumeSettings {
    type Error = String;

    fn try_from(raw: RawOverloadResumeSettings) -> Result<Self, Self::Error> {
        let max_attempts = raw
            .max_attempts
            .as_u64()
            .and_then(|count| u32::try_from(count).ok())
            .ok_or_else(|| {
                format!(
                    "[anti_halting.overload_resume] max_attempts = {} is not a count of attempts: \
                     write a whole number from 0 (which disables overload resume) to {}",
                    raw.max_attempts,
                    u32::MAX
                )
            })?;
        let first_interval = overload_resume_duration("first_interval", &raw.first_interval)?;
        let max_interval = overload_resume_duration("max_interval", &raw.max_interval)?;
        let max_hold = overload_resume_duration("max_hold", &raw.max_hold)?;
        let serde_json::Value::String(prompt) = raw.prompt else {
            return Err(format!(
                "[anti_halting.overload_resume] prompt = {} is not text",
                raw.prompt
            ));
        };
        let settings = Self {
            max_attempts,
            first_interval,
            max_interval,
            prompt,
            max_hold,
        };
        settings.validate()?;
        Ok(settings)
    }
}

/// `[anti_halting.proxy_silence]` (`specs/Halt-Discovery.md` § "Session
/// silence detection" → Configuration, HD-AREQ2), with the spec's defaults.
///
/// Unlike the other subsections this one does not configure the in-process
/// Anti-Halting Monitor: the detector lives in the LLM proxy, which is a
/// separate process, so the launcher passes these as flags
/// (`--proxy-silence-threshold`, `--proxy-silence-on`,
/// `--proxy-silence-unattended-only`) when it starts the proxy.
///
/// **`on_silence` is a security-critical key**
/// (`SecurityCriticalKey::AntiHaltingProxySilenceOnSilence`,
/// `specs/Configuration.md` § "Security-critical keys and the monotonic
/// policy floor"): `investigate` launches an agent session that reads the
/// stalled session's evidence and files issues into a repository, so a
/// repository's own configuration may only ask for `notify`. The other three
/// keys carry no floor — they decide only whether, and how soon, an incident
/// is recorded.
///
/// **This subsection takes the underscore spelling only.** The other
/// `[anti_halting]` subsections accept a kebab alias; this one must not,
/// because the policy floor matches the **literal** dotted path a layer
/// wrote, so a second accepted spelling of a floored key would be a bypass.
/// A kebab spelling is reported by [`settings_notices`] rather than silently
/// ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxySilenceSettings {
    /// Whether the proxy watches the session for silence. Default `true`
    /// (HD-AREQ8, operator 2026-12-07: "On by default, notify").
    pub enabled: bool,
    /// How long without a new LLM request before the session counts as
    /// silent. Default 10 minutes; needs a unit, so a bare number is refused.
    #[serde(with = "duration_text")]
    pub threshold: Duration,
    /// What to do with a silence incident: `"notify"` (the default) or
    /// `"investigate"`. An unknown value, and one this build does not act on
    /// yet, are reported by [`settings_notices`] and treated as `"notify"`.
    pub on_silence: String,
    /// Whether a `turn_ended` silence is suppressed in an attended session —
    /// one a human has typed into since the turn ended. Default `true`.
    pub unattended_only: bool,
    /// `[anti_halting.proxy_silence.investigator]`: what `on_silence =
    /// "investigate"` launches. Ignored under `on_silence = "notify"`.
    pub investigator: InvestigatorSettings,
}

impl Default for ProxySilenceSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: Duration::from_secs(10 * 60),
            on_silence: "notify".to_string(),
            unattended_only: true,
            investigator: InvestigatorSettings::default(),
        }
    }
}

/// `[anti_halting.proxy_silence.investigator]` (`specs/Halt-Discovery.md` §
/// "Investigation of silent sessions" → Launch, HD-AREQ3), with the spec's
/// defaults.
///
/// These settings are read only when `on_silence = "investigate"`, which is
/// itself security-critical and floored at `notify`
/// (see [`ProxySilenceSettings`]): a repository cannot ask for an
/// investigation, so it cannot reach these keys either.
///
/// **Underscores only**, for the same reason the parent table takes them:
/// the policy floor matches the literal dotted path, and a second accepted
/// spelling under a floored table is a bypass waiting to be found. A kebab
/// spelling is reported by [`settings_notices`].
///
/// The settings do not travel through the LLM proxy — the proxy carries only
/// the `on_silence` choice. The launcher resolves and floors them and passes
/// them to the recorder, which owns the launch
/// (`ah_cli::agent_launchers::proxy_silence_recorder_args`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InvestigatorSettings {
    /// The agent that investigates: any agent a direct launcher can start.
    /// Default `claude`.
    pub agent: String,
    /// The model it runs. Empty (the default) leaves the agent's own.
    pub model: String,
    /// How many investigations of **one** stalled session may run at once.
    /// Default 1.
    ///
    /// Per stalled session, like `cooldown`, because the recorder is the
    /// only process that exists for exactly one stalled session and for the
    /// whole of its life. A fleet-wide cap would need a registry no part of
    /// Agent Harbor keeps today, and a limit that cannot be enforced is
    /// worse than one whose scope is stated.
    pub max_concurrent: usize,
    /// How long after an investigation of this session before another may
    /// start. Default 1 hour; needs a unit, so a bare number is refused.
    #[serde(with = "duration_text")]
    pub cooldown: Duration,
    /// How long an investigation may run before it is stopped and its
    /// verdict read as `inconclusive`. Default 30 minutes; needs a unit.
    #[serde(with = "duration_text")]
    pub time_budget: Duration,
    /// The repository bug reports are filed in. Empty (the default) files
    /// none: a `novel` verdict is still recorded and delivered, and the
    /// recorder says why no issue was written, rather than guessing a
    /// repository to write into.
    pub issue_repository: String,
    /// A file of the operator's instructions, added to the investigation's
    /// task after Agent Harbor's own (HD-AREQ9, `specs/Halt-Discovery.md` §
    /// "The operator's prompt file"). Empty (the default) adds none.
    ///
    /// Only the **path** is configuration. The text is read where it is
    /// used, by `ah_tui::silence_investigation::read_operator_prompt`: by
    /// the launcher at launch, where a file it cannot use turns the
    /// session's investigation back to `notify`, and by the recorder for
    /// each investigation, so an edited file reaches running sessions.
    pub prompt_file: String,
}

impl Default for InvestigatorSettings {
    fn default() -> Self {
        Self {
            agent: "claude".to_string(),
            model: String::new(),
            max_concurrent: 1,
            cooldown: Duration::from_secs(3_600),
            time_budget: Duration::from_secs(30 * 60),
            issue_repository: String::new(),
            prompt_file: String::new(),
        }
    }
}

impl ProxySilenceSettings {
    /// Whether `on_silence` names an action this build **performs**.
    ///
    /// `false` both for a spelling nobody knows and for one this build knows
    /// but has not implemented (`investigate`, which is H4's). Either way
    /// [`settings_notices`] says so and the detector falls back to `notify`,
    /// so the launcher must not pass the action on: an action the proxy
    /// would carry to a recorder that cannot act on it is the silent no-op
    /// the notice exists to prevent.
    #[must_use]
    pub fn on_silence_is_honoured(&self) -> bool {
        PROXY_SILENCE_ACTIONS_HONOURED.contains(&self.on_silence.trim())
    }

    /// Whether `on_silence` names an action this build knows of at all,
    /// honoured or deferred.
    #[must_use]
    pub fn on_silence_is_known(&self) -> bool {
        PROXY_SILENCE_ACTIONS.contains(&self.on_silence.trim())
    }
}

/// The actions `[anti_halting.proxy_silence] on_silence` may name.
pub const PROXY_SILENCE_ACTIONS: &[&str] = &["notify", "investigate"];

/// The actions this build actually performs.
///
/// `investigate` joined this list in Halt-Discovery H4; the launcher's gate
/// is the single [`ProxySilenceSettings::on_silence_is_honoured`] predicate,
/// so moving a value between these two lists is all it takes.
pub const PROXY_SILENCE_ACTIONS_HONOURED: &[&str] = &["notify", "investigate"];

/// The actions this build accepts but does not perform yet, and who owns
/// them. Reported by [`settings_notices`], never silently ignored.
///
/// Empty since H4. Kept — rather than deleted with its reporting arm —
/// because it is how the next unimplemented action is announced, and
/// because the arm it feeds is covered by a test that proves an accepted
/// no-op is reported rather than silently dropped.
pub const PROXY_SILENCE_ACTIONS_DEFERRED: &[(&str, &str)] = &[];

/// `[anti_halting.loop_detector]` (`specs/Agent-Anti-Halting.md` § "Agent
/// Loop Detector" → "Configuration"), with the spec's defaults. Every key is
/// honoured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopDetectorSettings {
    /// Whether the loop detector runs. Default `true`.
    pub enabled: bool,
    /// How many of the agent's recent actions are kept. Default 20.
    #[serde(alias = "window-size")]
    pub window_size: usize,
    /// Repeats of one command before a `command_loop`. Default 3.
    #[serde(alias = "command-repeat-threshold")]
    pub command_repeat_threshold: usize,
    /// Repeats of one file read before a `read_loop`. Default 3.
    #[serde(alias = "file-read-repeat-threshold")]
    pub file_read_repeat_threshold: usize,
    /// Repeats of one failing test command before a `test_loop`. Default 3.
    #[serde(alias = "test-repeat-threshold")]
    pub test_repeat_threshold: usize,
    /// `A→B` cycles, with nothing changed between them, before an
    /// `oscillation`. Default 3.
    #[serde(alias = "oscillation-cycles")]
    pub oscillation_cycles: usize,
    /// Below this percentage of difference two commands are "the same".
    /// Default 5.
    #[serde(alias = "min-diff-percent")]
    pub min_diff_percent: f64,
}

impl Default for LoopDetectorSettings {
    fn default() -> Self {
        let defaults = BehaviourTuning::default();
        Self {
            enabled: true,
            window_size: defaults.loop_window,
            command_repeat_threshold: AntiHaltingConfig::default().loop_threshold,
            file_read_repeat_threshold: defaults.read_loop_threshold,
            test_repeat_threshold: defaults.test_loop_threshold,
            oscillation_cycles: defaults.oscillation_cycles,
            min_diff_percent: (1.0 - defaults.loop_similarity_threshold) * 100.0,
        }
    }
}

/// `[anti_halting.thinking_stall]` (`specs/Agent-Anti-Halting.md` § "Agent
/// Thinking Stall Detector" → "Configuration"), with the spec's defaults.
///
/// The keys this build does **not** honour are reported by
/// [`settings_notices`] rather than silently accepted:
/// `track_status_updates` and `track_evidence_accumulation` (the live
/// monitor observes neither milestone-file progress nor evidence artifacts
/// as a progress signal), `min_tool_call_rate` (the detector classifies by
/// counts since the baseline, not by a rate) and
/// `monitored_paths`/`excluded_paths` (the file signals are the agent's own
/// tool calls and the shim's writes, not a workspace scan).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThinkingStallSettings {
    /// Whether the thinking-stall detector runs. Default `true`.
    pub enabled: bool,
    /// How long without a meaningful change before an advisory is logged.
    /// Default 5 minutes; needs a unit.
    #[serde(with = "duration_text", alias = "warning-timeout")]
    pub warning_timeout: Duration,
    /// How long without a meaningful change before a stall is concluded.
    /// Default 10 minutes; needs a unit.
    #[serde(with = "duration_text", alias = "stall-timeout")]
    pub stall_timeout: Duration,
    /// Whether a file the agent wrote counts as meaningful progress.
    /// Default `true`.
    #[serde(alias = "track-file-edits")]
    pub track_file_edits: bool,
    /// Whether the agent's model turns count toward `analysis_paralysis`.
    /// Default `true`.
    #[serde(alias = "track-tool-call-rate")]
    pub track_tool_call_rate: bool,
}

impl Default for ThinkingStallSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            warning_timeout: Duration::from_secs(5 * 60),
            stall_timeout: Duration::from_secs(10 * 60),
            track_file_edits: true,
            track_tool_call_rate: true,
        }
    }
}

/// `[anti_halting.interactive_background]` (`specs/Agent-Anti-Halting.md` §
/// "Interactive Process Background Management" → "Configuration"), with the
/// spec's defaults. This is the `auto_background` takeover's
/// [`ah_background_proc::BackgroundProcessManager`] configuration: whether a
/// hung foreground command may be taken over at all, how long a taken-over
/// process survives without interaction before it is auto-terminated, how many
/// may be managed at once, and whether the `[AH-ANTI-HALT]` block shows
/// recommended non-interactive alternatives. Honoured from Agent Notification
/// Channel M11 phase 2 (the takeover and its process-containment handles).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InteractiveBackgroundSettings {
    /// Whether to take a hung foreground command over rather than only
    /// notifying. Default `true`.
    pub enabled: bool,
    /// How long a taken-over process may remain in the background without
    /// interaction before it is auto-terminated. Default 5 minutes; needs a
    /// unit.
    #[serde(with = "duration_text")]
    pub timeout: Duration,
    /// The most taken-over processes managed at once. Default 10.
    #[serde(alias = "max-concurrent")]
    pub max_concurrent: usize,
    /// Whether the `[AH-ANTI-HALT]` block shows recommended non-interactive
    /// alternatives. Default `true`.
    #[serde(alias = "show-alternatives")]
    pub show_alternatives: bool,
}

impl Default for InteractiveBackgroundSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout: Duration::from_secs(5 * 60),
            max_concurrent: 10,
            show_alternatives: true,
        }
    }
}

impl InteractiveBackgroundSettings {
    /// The configuration for the background process manager that enforces
    /// these settings.
    #[must_use]
    pub fn to_manager_config(&self) -> ah_background_proc::ManagerConfig {
        ah_background_proc::ManagerConfig::default()
            .with_enabled(self.enabled)
            .with_timeout(self.timeout)
            .with_max_processes(self.max_concurrent)
            .with_show_alternatives(self.show_alternatives)
    }
}

/// `[anti_halting.timeouts]` (`specs/Agent-Anti-Halting.md` § "Progress-Aware
/// Timeouts"), with the spec's defaults. Durations need a unit. The scoring
/// keys default to the engine's own values (`None`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeoutSettings {
    /// The deadline before diagnosis starts. Default 5 minutes.
    #[serde(with = "duration_text")]
    pub base_timeout: Duration,
    /// The deadline up to which a diagnosis ends early, with an extension,
    /// at the first sign of progress; later deadlines run the full ladder,
    /// and a command still progressing is extended again (`AAH-AREQ3`).
    /// Default 30 minutes.
    #[serde(with = "duration_text")]
    pub max_extended_timeout: Duration,
    /// How far each extension moves the deadline. Default 60 seconds.
    #[serde(with = "duration_text")]
    pub extension_increment: Duration,
    /// How often a live monitor checks its commands. Default 500 ms.
    #[serde(with = "duration_text")]
    pub sample_interval: Duration,
    /// The earliest a command may be diagnosed, however short
    /// `base_timeout` is (startup false positives). Default 30 seconds.
    #[serde(with = "duration_text")]
    pub min_runtime_before_stuck_check: Duration,
    /// See [`EngineTuning::progress_threshold`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_threshold: Option<f64>,
    /// See [`EngineTuning::stuck_threshold`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stuck_threshold: Option<f64>,
    /// See [`EngineTuning::ewma_alpha`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ewma_alpha: Option<f64>,
    /// See [`EngineTuning::stable_stack_samples`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stable_stack_samples: Option<usize>,
}

impl Default for TimeoutSettings {
    fn default() -> Self {
        Self {
            base_timeout: Duration::from_secs(5 * 60),
            max_extended_timeout: Duration::from_secs(30 * 60),
            extension_increment: Duration::from_secs(60),
            sample_interval: Duration::from_millis(500),
            min_runtime_before_stuck_check: Duration::from_secs(30),
            progress_threshold: None,
            stuck_threshold: None,
            ewma_alpha: None,
            stable_stack_samples: None,
        }
    }
}

/// The keys of `[anti_halting.output_guard]` the live monitor's output
/// guard takes (`specs/Agent-Anti-Halting.md` § "Output Guard"). `None`
/// keeps the monitor's own value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputGuardSettings {
    /// Lines before the guard redirects (`max_lines`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<usize>,
    /// Bytes before the guard redirects (`max_bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
    /// Lines per second (`line_rate_limit`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_rate_limit: Option<usize>,
    /// Head lines kept (`preview_head_lines`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_head_lines: Option<usize>,
    /// Tail lines kept (`preview_tail_lines`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_tail_lines: Option<usize>,
}

impl AntiHaltingSettings {
    /// The monitor configuration these settings select.
    ///
    /// The extension budget is expressed the way the monitor counts it: the
    /// number of `extension_increment`s that fit between the first deadline
    /// and `max_extended_timeout` (rounded up, so the last extension reaches
    /// the maximum), none when the maximum is not past it. None does not
    /// stop a working command from being extended: every deadline then runs
    /// the full ladder (`AAH-AREQ3`). The first deadline is `base_timeout`,
    /// but never before `min_runtime_before_stuck_check`.
    #[must_use]
    pub fn to_monitor_config(&self) -> AntiHaltingConfig {
        let timeouts = &self.timeouts;
        let first_deadline = timeouts.base_timeout.max(timeouts.min_runtime_before_stuck_check);
        let increment = timeouts.extension_increment.max(Duration::from_millis(1));
        let extensions =
            timeouts.max_extended_timeout.checked_sub(first_deadline).map_or(0, |headroom| {
                headroom.as_nanos().div_ceil(increment.as_nanos())
            });
        let mut config = AntiHaltingConfig::default()
            .with_enabled(self.enabled)
            .with_initial_timeout(first_deadline)
            .with_extension_increment(increment)
            .with_max_timeout_extensions(u32::try_from(extensions).unwrap_or(u32::MAX))
            .with_sampling_interval(timeouts.sample_interval.max(Duration::from_millis(10)))
            .with_diagnostics(self.diagnostics.clone())
            .with_redaction(self.redaction.clone())
            .with_process_timeouts(self.process_timeouts.validated().0)
            .with_interactive_background(self.interactive_background.clone());
        // `[anti_halting.loop_detector]` and `[anti_halting.thinking_stall]`.
        let loops = &self.loop_detector;
        let stall = &self.thinking_stall;
        config = config
            .with_loop_detection(loops.enabled)
            .with_loop_threshold(loops.command_repeat_threshold.max(1))
            .with_stall_detection(stall.enabled)
            .with_stall_timeout(stall.stall_timeout);
        config.behaviour = BehaviourTuning {
            loop_window: loops.window_size.max(1),
            read_loop_threshold: loops.file_read_repeat_threshold.max(1),
            test_loop_threshold: loops.test_repeat_threshold.max(1),
            oscillation_cycles: loops.oscillation_cycles.max(1),
            // A percentage of allowed difference is a similarity floor; an
            // out-of-range value is clamped rather than refused, and
            // reported by `settings_notices`.
            loop_similarity_threshold: 1.0 - (loops.min_diff_percent.clamp(0.0, 100.0) / 100.0),
            stall_warning_timeout: stall.warning_timeout,
            track_file_edits: stall.track_file_edits,
            track_tool_call_rate: stall.track_tool_call_rate,
        };
        if let Some(dir) = &self.diagnostics.artifacts_dir {
            config = config.with_evidence_dir(dir.clone());
        }
        config.engine_tuning = EngineTuning {
            progress_threshold: timeouts.progress_threshold,
            stuck_threshold: timeouts.stuck_threshold,
            ewma_alpha: timeouts.ewma_alpha,
            stable_stack_samples: timeouts.stable_stack_samples,
            interactive_patterns: self.interactive_patterns.clone(),
        };
        let guard = &self.output_guard;
        if let Some(lines) = guard.max_lines.filter(|lines| *lines > 0) {
            config.max_output_lines = lines;
        }
        if let Some(bytes) = guard.max_bytes.filter(|bytes| *bytes > 0) {
            config.max_output_bytes = bytes;
        }
        if let Some(rate) = guard.line_rate_limit.filter(|rate| *rate > 0) {
            config.line_rate_limit = rate;
        }
        if let Some(lines) = guard.preview_head_lines {
            config.head_lines = lines;
        }
        if let Some(lines) = guard.preview_tail_lines {
            config.tail_lines = lines;
        }
        config
    }
}

/// How loudly a [`SettingsNotice`] is to be said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    /// The key is set and not honoured, or its value is unusable.
    Warn,
    /// The key does not apply on this platform.
    Debug,
}

/// A key of `[anti_halting]` that is set but not (fully) honoured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsNotice {
    /// The key, dotted under `anti_halting` (`process_timeouts`,
    /// `redaction.enabled`).
    pub key: String,
    /// What happens to it, and which milestone honours it.
    pub message: String,
    /// How loudly to say it.
    pub level: NoticeLevel,
}

/// Tables of `[anti_halting]` owned by later milestones, and who owns them.
const DEFERRED_TABLES: &[(&str, &str)] = &[
    (
        "process_grouping",
        "its Linux cgroup v2 / pidfd and Windows Job Object keys are Agent Notification \
         Channel M13 (macOS process-tree containment is wired)",
    ),
    (
        "diagnostic_agent",
        "no milestone implements the diagnostic agent yet (docs/archive/milestone-status/Agent-Anti-Halting.md \
         names none)",
    ),
];

/// The keys of `[anti_halting.proxy_silence]` this build honours
/// (`specs/Halt-Discovery.md` § "Session silence detection").
const PROXY_SILENCE_KEYS: &[&str] = &["enabled", "threshold", "on_silence", "unattended_only"];

/// The subtables of `[anti_halting.proxy_silence]` this build honours, and
/// the keys each takes.
const PROXY_SILENCE_TABLES: &[(&str, &[&str])] = &[("investigator", INVESTIGATOR_KEYS)];

/// The keys of `[anti_halting.proxy_silence.investigator]`
/// (`specs/Halt-Discovery.md` § "Investigation of silent sessions").
const INVESTIGATOR_KEYS: &[&str] = &[
    "agent",
    "model",
    "max_concurrent",
    "cooldown",
    "time_budget",
    "issue_repository",
    "prompt_file",
];

/// Tables of `[anti_halting.proxy_silence]` owned by later milestones.
///
/// Empty since Halt-Discovery H4 undeferred `investigator`. Kept for the
/// next one, and because the arm that reports a deferred table is what
/// keeps an accepted-and-ignored table from being silent.
const PROXY_SILENCE_DEFERRED_TABLES: &[(&str, &str)] = &[];

/// The keys of `[anti_halting.overload_resume]` (`specs/Halt-Discovery.md` §
/// "Resuming after an overload the proxy could not absorb" → Configuration),
/// all honoured.
const OVERLOAD_RESUME_KEYS: &[&str] = &[
    "max_attempts",
    "first_interval",
    "max_interval",
    "prompt",
    "max_hold",
];

/// The keys of `[anti_halting.interactive_background]`.
const INTERACTIVE_BACKGROUND_KEYS: &[&str] =
    &["enabled", "timeout", "max_concurrent", "show_alternatives"];

/// The keys of `[anti_halting.loop_detector]`, all honoured.
const LOOP_DETECTOR_KEYS: &[&str] = &[
    "enabled",
    "window_size",
    "command_repeat_threshold",
    "file_read_repeat_threshold",
    "test_repeat_threshold",
    "oscillation_cycles",
    "min_diff_percent",
];

/// The keys of `[anti_halting.thinking_stall]` this build honours.
const THINKING_STALL_KEYS: &[&str] = &[
    "enabled",
    "warning_timeout",
    "stall_timeout",
    "track_file_edits",
    "track_tool_call_rate",
];

/// The keys of `[anti_halting.thinking_stall]` the spec defines that the live
/// monitor does not observe a signal for, and why. Reported, never silently
/// accepted.
const THINKING_STALL_UNOBSERVED_KEYS: &[(&str, &str)] = &[
    (
        "track_status_updates",
        "is not honoured: the live monitor does not read a milestone file's deliverable or \
         verification counts as a progress signal; a file the agent writes counts, whichever \
         file it is",
    ),
    (
        "track_evidence_accumulation",
        "is not honoured: evidence artifacts are written by the hang ladder, not by the agent, \
         so their count is not a signal of the agent's own progress",
    ),
    (
        "min_tool_call_rate",
        "is not honoured: the thinking-stall detector classifies by what has happened since its \
         baseline (model turns, reads, writes), not by a per-minute rate",
    ),
    (
        "monitored_paths",
        "is not honoured: the file signals are the agent's own file-tool calls and the command \
         shim's writes, not a scan of the workspace, so there is no path set to restrict",
    ),
    ("excluded_paths", "is not honoured: see monitored_paths"),
];

/// The keys each honoured table models.
const TIMEOUT_KEYS: &[&str] = &[
    "base_timeout",
    "max_extended_timeout",
    "extension_increment",
    "sample_interval",
    "min_runtime_before_stuck_check",
    "progress_threshold",
    "stuck_threshold",
    "ewma_alpha",
    "stable_stack_samples",
];
const DIAGNOSTICS_KEYS: &[&str] = &[
    "level",
    "budget",
    "stack_samples",
    "stack_sample_window",
    "capture_network",
    "capture_open_fds",
    "capture_runtime_dumps",
    "store_artifacts",
    "artifacts_dir",
    "freeze_before_capture",
];
const REDACTION_KEYS: &[&str] = &[
    "redact_private_ips",
    "redact_credentials_in_urls",
    "custom_patterns",
    "sensitive_paths",
    "enabled",
    "redact_env_vars",
];
const OUTPUT_GUARD_KEYS: &[&str] = &[
    "max_lines",
    "max_bytes",
    "line_rate_limit",
    "preview_head_lines",
    "preview_tail_lines",
];
/// `[anti_halting.output_guard]` keys the guard's redirection and retention
/// own (Agent-Anti-Halting M23); the live monitor only observes output.
const OUTPUT_GUARD_DEFERRED_KEYS: &[&str] = &[
    "enabled",
    "output_dir",
    "warn_patterns",
    "immediate_redirect_patterns",
    "retention_hours",
    "max_total_size",
];

/// What `table` (the resolved `[anti_halting]` table) sets that is not
/// honoured, or is unusable — for the caller to say once. Keys the spec
/// gives to a later milestone name it; refused values say why; unknown keys
/// and invalid values (thresholds outside 0–1, patterns that are not regular
/// expressions) are reported and left at their defaults.
#[must_use]
pub fn settings_notices(table: &serde_json::Value) -> Vec<SettingsNotice> {
    let mut notices = Vec::new();
    let Some(table) = table.as_object() else {
        return notices;
    };
    let warn = |key: String, message: String| SettingsNotice {
        key,
        message,
        level: NoticeLevel::Warn,
    };
    let invalid_regex = |value: &serde_json::Value| {
        value.as_str().is_some_and(|pattern| regex::Regex::new(pattern).is_err())
    };
    for (key, value) in table {
        let normalized = key.replace('-', "_");
        match normalized.as_str() {
            "enabled" => {}
            "interactive_patterns" => {
                for pattern in value.as_array().into_iter().flatten() {
                    if invalid_regex(pattern) {
                        notices.push(warn(
                            "interactive_patterns".into(),
                            format!("{pattern} is not a valid regular expression and is ignored"),
                        ));
                    }
                }
            }
            "process_timeouts" => {
                for inner in value.as_object().into_iter().flatten().map(|(inner, _)| inner) {
                    let inner_normalized = inner.replace('-', "_");
                    if !PROCESS_TIMEOUT_KEYS.contains(&inner_normalized.as_str()) {
                        notices.push(warn(
                            format!("process_timeouts.{inner_normalized}"),
                            "is not an [anti_halting] key and is ignored".into(),
                        ));
                    }
                }
                // A value of the wrong type makes the whole table unusable,
                // which the loader reports with the parse error; what parses
                // but cannot be used is reported here, with what replaces it.
                if let Ok(settings) =
                    serde_json::from_value::<ProcessTimeoutSettings>(normalized_keys(value))
                {
                    for problem in settings.validated().1 {
                        notices.push(warn(
                            format!("process_timeouts.{}", problem.key),
                            problem.message,
                        ));
                    }
                }
            }
            "loop_detector" => {
                for (inner, inner_value) in value.as_object().into_iter().flatten() {
                    let inner_normalized = inner.replace('-', "_");
                    if !LOOP_DETECTOR_KEYS.contains(&inner_normalized.as_str()) {
                        notices.push(warn(
                            format!("loop_detector.{inner_normalized}"),
                            "is not an [anti_halting] key and is ignored".into(),
                        ));
                        continue;
                    }
                    if inner_normalized == "min_diff_percent"
                        && !inner_value.as_f64().is_some_and(|v| (0.0..=100.0).contains(&v))
                    {
                        notices.push(warn(
                            "loop_detector.min_diff_percent".into(),
                            format!(
                                "{inner_value} is not a percentage between 0 and 100; it is \
                                 clamped into that range"
                            ),
                        ));
                    }
                }
            }
            "thinking_stall" => {
                for inner in value.as_object().into_iter().flatten().map(|(inner, _)| inner) {
                    let inner_normalized = inner.replace('-', "_");
                    if let Some((_, reason)) = THINKING_STALL_UNOBSERVED_KEYS
                        .iter()
                        .find(|(key, _)| *key == inner_normalized)
                    {
                        notices.push(warn(
                            format!("thinking_stall.{inner_normalized}"),
                            (*reason).to_string(),
                        ));
                        continue;
                    }
                    if !THINKING_STALL_KEYS.contains(&inner_normalized.as_str()) {
                        notices.push(warn(
                            format!("thinking_stall.{inner_normalized}"),
                            "is not an [anti_halting] key and is ignored".into(),
                        ));
                    }
                }
            }
            "proxy_silence" => {
                // Underscores only: `on_silence` is floored, and the floor
                // matches the literal dotted path, so a second accepted
                // spelling would be a bypass. Reported rather than ignored,
                // because a table that is silently dropped is the failure
                // mode these notices exist to prevent.
                if key.contains('-') {
                    notices.push(warn(
                        key.clone(),
                        "is spelled with dashes; [anti_halting.proxy_silence] takes underscores \
                         only, and this table is ignored"
                            .into(),
                    ));
                    continue;
                }
                for (inner, inner_value) in value.as_object().into_iter().flatten() {
                    if inner.contains('-') {
                        notices.push(warn(
                            format!("proxy_silence.{inner}"),
                            "is spelled with dashes; [anti_halting.proxy_silence] takes \
                             underscores only, and this key is ignored"
                                .into(),
                        ));
                        continue;
                    }
                    let inner_normalized = inner.replace('-', "_");
                    if let Some((_, owner)) = PROXY_SILENCE_DEFERRED_TABLES
                        .iter()
                        .find(|(table, _)| *table == inner_normalized)
                    {
                        notices.push(warn(
                            format!("proxy_silence.{inner_normalized}"),
                            format!("is not honoured yet: {owner}"),
                        ));
                        continue;
                    }
                    // A subtable this build honours: validate its own keys,
                    // with the same underscores-only rule, rather than
                    // treating the table itself as an unknown key.
                    if let Some((_, keys)) =
                        PROXY_SILENCE_TABLES.iter().find(|(table, _)| *table == inner_normalized)
                    {
                        for (leaf, _) in inner_value.as_object().into_iter().flatten() {
                            if leaf.contains('-') {
                                notices.push(warn(
                                    format!("proxy_silence.{inner_normalized}.{leaf}"),
                                    "is spelled with dashes; \
                                     [anti_halting.proxy_silence.investigator] takes underscores \
                                     only, and this key is ignored"
                                        .into(),
                                ));
                                continue;
                            }
                            if !keys.contains(&leaf.as_str()) {
                                notices.push(warn(
                                    format!("proxy_silence.{inner_normalized}.{leaf}"),
                                    "is not an [anti_halting] key and is ignored".into(),
                                ));
                            }
                        }
                        continue;
                    }
                    if !PROXY_SILENCE_KEYS.contains(&inner_normalized.as_str()) {
                        notices.push(warn(
                            format!("proxy_silence.{inner_normalized}"),
                            "is not an [anti_halting] key and is ignored".into(),
                        ));
                        continue;
                    }
                    // What parses but cannot be used is reported here, with
                    // what replaces it; a value of the wrong type makes the
                    // whole table unusable and the loader reports that.
                    if inner_normalized == "on_silence" {
                        let action = inner_value.as_str().map(str::trim);
                        match action {
                            Some(action) if PROXY_SILENCE_ACTIONS_HONOURED.contains(&action) => {}
                            // A spelling this build knows but does not act on
                            // yet. Reported for the same reason a deferred
                            // table is: a key that is accepted and silently
                            // does nothing is worse than one that is refused.
                            Some(action)
                                if PROXY_SILENCE_ACTIONS_DEFERRED
                                    .iter()
                                    .any(|(value, _)| *value == action) =>
                            {
                                let owner = PROXY_SILENCE_ACTIONS_DEFERRED
                                    .iter()
                                    .find(|(value, _)| *value == action)
                                    .map(|(_, owner)| *owner)
                                    .unwrap_or_default();
                                notices.push(warn(
                                    "proxy_silence.on_silence".into(),
                                    format!(
                                        "= {action:?} is not honoured yet: {owner}; the incident \
                                         is only notified"
                                    ),
                                ));
                            }
                            _ => notices.push(warn(
                                "proxy_silence.on_silence".into(),
                                format!(
                                    "{inner_value} is not \"notify\" or \"investigate\"; the \
                                     incident is only notified"
                                ),
                            )),
                        }
                    }
                }
            }
            "overload_resume" => {
                // Underscores only, as for `proxy_silence`: `max_attempts`
                // and `prompt` are floored by the literal dotted path, so a
                // second accepted spelling would be a bypass. Every key is
                // honoured; a value it refuses makes the table unusable,
                // which the loader reports with the refusal.
                if key.contains('-') {
                    notices.push(warn(
                        key.clone(),
                        "is spelled with dashes; [anti_halting.overload_resume] takes \
                         underscores only, and this table is ignored"
                            .into(),
                    ));
                    continue;
                }
                for inner in value.as_object().into_iter().flatten().map(|(inner, _)| inner) {
                    if inner.contains('-') {
                        notices.push(warn(
                            format!("overload_resume.{inner}"),
                            "is spelled with dashes; [anti_halting.overload_resume] takes \
                             underscores only, and this key is ignored"
                                .into(),
                        ));
                        continue;
                    }
                    if !OVERLOAD_RESUME_KEYS.contains(&inner.as_str()) {
                        notices.push(warn(
                            format!("overload_resume.{inner}"),
                            "is not an [anti_halting] key and is ignored".into(),
                        ));
                    }
                }
            }
            "interactive_background" => {
                for inner in value.as_object().into_iter().flatten().map(|(inner, _)| inner) {
                    let inner_normalized = inner.replace('-', "_");
                    if !INTERACTIVE_BACKGROUND_KEYS.contains(&inner_normalized.as_str()) {
                        notices.push(warn(
                            format!("interactive_background.{inner_normalized}"),
                            "is not an [anti_halting] key and is ignored".into(),
                        ));
                    }
                }
            }
            "timeouts" | "diagnostics" | "redaction" | "output_guard" => {
                let known: &[&str] = match normalized.as_str() {
                    "timeouts" => TIMEOUT_KEYS,
                    "diagnostics" => DIAGNOSTICS_KEYS,
                    "redaction" => REDACTION_KEYS,
                    _ => OUTPUT_GUARD_KEYS,
                };
                for (inner, inner_value) in value.as_object().into_iter().flatten() {
                    let inner_normalized = inner.replace('-', "_");
                    let dotted = format!("{normalized}.{inner_normalized}");
                    if normalized == "output_guard"
                        && OUTPUT_GUARD_DEFERRED_KEYS.contains(&inner_normalized.as_str())
                    {
                        notices.push(warn(
                            dotted,
                            "is not honoured: the output guard's redirection and retention are \
                             Agent-Anti-Halting M23's (docs/archive/milestone-status/Agent-Anti-Halting.md); \
                             the live monitor only observes command output"
                                .into(),
                        ));
                        continue;
                    }
                    if !known.contains(&inner_normalized.as_str()) {
                        notices.push(warn(
                            dotted,
                            "is not an [anti_halting] key and is ignored".into(),
                        ));
                        continue;
                    }
                    match dotted.as_str() {
                        "timeouts.progress_threshold" | "timeouts.stuck_threshold" => {
                            if !inner_value.as_f64().is_some_and(|v| (0.0..=1.0).contains(&v)) {
                                notices.push(warn(
                                    dotted,
                                    format!("{inner_value} is not a score between 0 and 1; the engine's default is used"),
                                ));
                            }
                        }
                        "timeouts.ewma_alpha" => {
                            if !inner_value.as_f64().is_some_and(|v| v > 0.0 && v <= 1.0) {
                                notices.push(warn(
                                    dotted,
                                    format!("{inner_value} is not a smoothing factor in (0, 1]; the engine's default is used"),
                                ));
                            }
                        }
                        "timeouts.stable_stack_samples" => {
                            if inner_value.as_u64().is_none_or(|v| v < 1) {
                                notices.push(warn(
                                    dotted,
                                    format!("{inner_value} is not a positive sample count; the engine's default is used"),
                                ));
                            }
                        }
                        "diagnostics.freeze_before_capture" => {
                            notices.push(if cfg!(target_os = "linux") {
                                warn(
                                    dotted,
                                    "is not honoured yet: freezing the process group is a cgroup v2 \
                                     operation Agent Notification Channel M13 adds"
                                        .into(),
                                )
                            } else {
                                SettingsNotice {
                                    key: dotted,
                                    message: "does not apply on this platform (a Linux cgroup v2 \
                                              operation); evidence is captured without freezing"
                                        .into(),
                                    level: NoticeLevel::Debug,
                                }
                            });
                        }
                        "redaction.enabled" => {
                            if inner_value.as_bool() == Some(false) {
                                notices.push(warn(
                                    dotted,
                                    "= false is refused: evidence is always redacted before it is \
                                     stored (specs/Agent-Anti-Halting.md § \"Evidence Redaction Policy\")"
                                        .into(),
                                ));
                            }
                        }
                        "redaction.redact_env_vars" => {
                            if inner_value.as_bool() == Some(false) {
                                notices.push(warn(
                                    dotted,
                                    "= false has no effect: evidence bundles never capture process \
                                     environments, and secret-named NAME=value assignments in \
                                     command lines are always redacted"
                                        .into(),
                                ));
                            }
                        }
                        "redaction.custom_patterns" => {
                            for custom in inner_value.as_array().into_iter().flatten() {
                                if custom.get("pattern").is_none_or(invalid_regex) {
                                    notices.push(warn(
                                        dotted.clone(),
                                        format!("{custom} has no valid `pattern` regular expression and is ignored"),
                                    ));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            other => match DEFERRED_TABLES.iter().find(|(table, _)| *table == other) {
                Some((_, owner)) => notices.push(warn(
                    other.to_string(),
                    format!("is not honoured yet: {owner}"),
                )),
                None => notices.push(warn(
                    other.to_string(),
                    "is not an [anti_halting] key and is ignored".into(),
                )),
            },
        }
    }
    notices
}

/// `table` with its keys spelled with underscores (the configuration may
/// spell them with dashes), dropping keys that are not known so a typo is
/// reported once, as unknown, rather than again as a parse failure.
fn normalized_keys(table: &serde_json::Value) -> serde_json::Value {
    let Some(map) = table.as_object() else {
        return table.clone();
    };
    serde_json::Value::Object(
        map.iter()
            .map(|(key, value)| (key.replace('-', "_"), value.clone()))
            .filter(|(key, _)| PROCESS_TIMEOUT_KEYS.contains(&key.as_str()))
            .collect(),
    )
}

/// Module for humantime-based serialization of Duration.
///
/// This allows Duration fields to be serialized as human-readable strings
/// like "30s" or "5m" instead of numeric seconds.
mod humantime_serde {
    use serde::{self, Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    /// Serializes a Duration to a string representation in seconds.
    ///
    /// # Errors
    ///
    /// This function should not fail for valid Duration values.
    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        // Serialize as seconds for simplicity
        serializer.serialize_u64(duration.as_secs())
    }

    /// Deserializes a Duration from a seconds value.
    ///
    /// # Errors
    ///
    /// Returns an error if the value cannot be parsed as a u64.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let secs = u64::deserialize(deserializer)?;
        Ok(Duration::from_secs(secs))
    }
}

/// Parse a duration in the spelling `[anti_halting]` settings use (`"250ms"`,
/// `"5s"`, `"2m"`, `"1h"`). `None` when the unit is missing or unknown, which
/// is how a bare number is refused.
///
/// Public so the processes that receive one of these settings as a command
/// line flag — the LLM proxy's `--proxy-silence-threshold` — read it with the
/// same parser the configuration does, and refuse the same spellings.
#[must_use]
pub fn parse_settings_duration(text: &str) -> Option<Duration> {
    duration_text::parse(text)
}

/// Durations in humantime spelling: a sequence of `<integer><unit>` terms,
/// summed — `"250ms"`, `"5s"`, `"2m"`, `"1h"`, and compound forms such as
/// `"1h30m"` or `"2m 30s"`.
///
/// This is the form `specs/Agent-Anti-Halting.md`'s configuration examples
/// use and the one `specs/Halt-Discovery.md` § "Session silence detection"
/// asks for by name ("humantime; a bare number is refused"). **The unit is
/// required on every term**, which is how a bare number is refused: a
/// duration without one is ambiguous (see [`DiagnosticsConfig`]), and
/// refusing it is deliberate.
///
/// Hand-rolled rather than the `humantime` crate: the crate is not a
/// dependency of this workspace, and the grammar a configuration duration
/// needs is this small. The unit spellings are humantime's, so a value
/// written for that crate parses here.
pub(crate) mod duration_text {
    use serde::{Deserialize, Deserializer, Serializer, de};
    use std::time::Duration;

    /// The most terms one duration may have. A bound rather than no bound:
    /// the parser runs on untrusted configuration text, and nothing legible
    /// needs more than "1h30m15s250ms".
    const MAX_TERMS: usize = 8;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&format!("{}ms", duration.as_millis()))
    }

    /// One `<unit>` of humantime's vocabulary, as a duration of `value` of
    /// them. `None` for a unit this parser does not know, which refuses the
    /// whole duration rather than guessing.
    fn term(value: u64, unit: &str) -> Option<Duration> {
        let seconds = match unit {
            "ms" | "msec" | "msecs" | "millis" | "millisecond" | "milliseconds" => {
                return Some(Duration::from_millis(value));
            }
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
            "d" | "day" | "days" => 86_400,
            _ => return None,
        };
        value.checked_mul(seconds).map(Duration::from_secs)
    }

    pub(crate) fn parse(text: &str) -> Option<Duration> {
        let mut rest = text.trim();
        if rest.is_empty() {
            return None;
        }
        let mut total = Duration::ZERO;
        for _ in 0..MAX_TERMS {
            // The value.
            let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            if digits == 0 {
                return None;
            }
            let value: u64 = rest[..digits].parse().ok()?;
            rest = rest[digits..].trim_start();
            // The unit, which every term must carry: a trailing value with
            // none is the bare number this refuses.
            let unit = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
            if unit == 0 {
                return None;
            }
            total = total.checked_add(term(value, &rest[..unit])?)?;
            rest = rest[unit..].trim_start();
            if rest.is_empty() {
                return Some(total);
            }
        }
        None
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer).map_err(|_| {
            de::Error::custom("a duration needs a unit: write e.g. \"250ms\", \"5s\" or \"2m\"")
        })?;
        parse(&text).ok_or_else(|| {
            de::Error::custom(format!(
                "invalid duration {text:?}: expected e.g. \"250ms\", \"5s\", \"2m\", \"1h30m\""
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `[anti_halting.diagnostics]` reads the spec's shape and maps onto the
    /// engine configuration.
    #[test]
    fn test_diagnostics_config_maps_to_the_engine() {
        let config: AntiHaltingConfig = serde_json::from_value(serde_json::json!({
            "initial_timeout": 30,
            "progress_aware": true,
            "max_output_lines": 100,
            "max_output_bytes": 1000,
            "head_lines": 1,
            "tail_lines": 1,
            "loop_detection": true,
            "stall_detection": true,
            "non_interactive": false,
            "loop_threshold": 3,
            "stall_timeout": 60,
            "max_timeout_extensions": 2,
            "sampling_interval": 1,
            "artifacts_dir": "/var/tmp/evidence",
            "diagnostics": {
                "level": "L2",
                "budget": "3s",
                "stack_samples": 8,
                "stack_sample_window": "400ms",
                "capture_network": false,
                "store_artifacts": false
            }
        }))
        .expect("parse");
        assert_eq!(config.evidence_dir, PathBuf::from("/var/tmp/evidence"));
        assert_eq!(config.diagnostics.level, DiagnosticDepth::L2);
        let l4: DiagnosticsConfig =
            serde_json::from_value(serde_json::json!({ "level": "L4" })).expect("L4 loads");
        assert_eq!(
            l4.to_engine_config().max_level,
            ah_hang_diag::DiagnosticLevel::L3
        );
        assert!(!config.diagnostics.store_artifacts);
        assert!(
            config.diagnostics.capture_runtime_dumps,
            "unset fields keep their defaults"
        );
        let engine = config.diagnostics.to_engine_config();
        assert_eq!(engine.max_level, ah_hang_diag::DiagnosticLevel::L2);
        assert_eq!(engine.total_budget, Duration::from_secs(3));
        assert_eq!(engine.stack_samples, 8);
        assert_eq!(engine.stack_sample_interval(), Duration::from_millis(50));
        assert!(!engine.capture_network);

        assert_eq!(duration_text::parse("2m"), Some(Duration::from_secs(120)));
        assert_eq!(
            duration_text::parse("250 ms"),
            Some(Duration::from_millis(250))
        );
        assert_eq!(duration_text::parse("5 parsecs"), None);
        // A bare number is ambiguous next to `initial_timeout` (seconds):
        // refused, as text or as a number.
        assert_eq!(duration_text::parse("5"), None);
        let bare: Result<DiagnosticsConfig, _> =
            serde_json::from_value(serde_json::json!({ "budget": 5 }));
        assert!(
            bare.as_ref().is_err_and(|error| error.to_string().contains("needs a unit")),
            "{bare:?}"
        );
        let round_trip: DiagnosticsConfig = serde_json::from_str(
            &serde_json::to_string(&DiagnosticsConfig::default()).expect("ser"),
        )
        .expect("de");
        assert_eq!(round_trip, DiagnosticsConfig::default());
    }

    /// The spec's `[anti_halting]` table loads with the spec's defaults and
    /// maps onto the monitor: `base_timeout` is the deadline, the extensions
    /// between it and `max_extended_timeout` are counted in
    /// `extension_increment`s, `artifacts_dir` is the evidence directory and
    /// `redact_private_ips` the redaction policy, and
    /// `[anti_halting.process_timeouts]` the monitor's delivery policy; the
    /// keys this does not model are accepted and ignored.
    #[test]
    fn test_anti_halting_settings_follow_the_spec() {
        let defaults = AntiHaltingSettings::default().to_monitor_config();
        assert!(defaults.enabled);
        assert_eq!(defaults.initial_timeout, Duration::from_secs(300));
        assert_eq!(defaults.extension_duration(), Duration::from_secs(60));
        assert_eq!(
            defaults.max_timeout_extensions, 25,
            "5m + 25 × 60s = the spec's 30m maximum"
        );
        assert_eq!(defaults.sampling_interval, Duration::from_millis(500));
        assert_eq!(defaults.evidence_dir, PathBuf::from(DEFAULT_EVIDENCE_DIR));
        assert!(!defaults.redaction.redact_private_ips);
        assert!(defaults.redaction.redact_credentials_in_urls);
        let engine_defaults = defaults.to_engine_config();
        let calibrated = ah_hang_diag::EngineConfig::default();
        assert_eq!(
            engine_defaults.scoring.progress_threshold,
            calibrated.scoring.progress_threshold
        );
        assert_eq!(
            engine_defaults.stable_stack_samples,
            calibrated.stable_stack_samples
        );

        let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "enabled": false,
            "interactive_patterns": ["Deploy to production\\?"],
            "process_timeouts": {
                "mode": "auto_background",
                "initial_timeout": "90s",
                "backoff_multiplier": 3.0,
                "max_notification_interval": "1h"
            },
            "timeouts": {
                "base_timeout": "2s",
                "max_extended_timeout": "5s",
                "extension_increment": "2s",
                "sample_interval": "100ms",
                "min_runtime_before_stuck_check": "0s",
                "progress_threshold": 0.4,
                "stuck_threshold": 0.2,
                "ewma_alpha": 0.6,
                "stable_stack_samples": 5
            },
            "diagnostics": { "budget": "3s", "artifacts_dir": "/var/tmp/ah-evidence", "freeze_before_capture": true },
            "redaction": {
                "enabled": true,
                "redact_private_ips": true,
                "redact_credentials_in_urls": false,
                "custom_patterns": [{ "pattern": "acct-[0-9]{6}", "replacement": "[ACCOUNT]" }],
                "sensitive_paths": ["vault/"]
            },
            "output_guard": { "max_lines": 500, "max_bytes": 4096, "line_rate_limit": 50, "preview_head_lines": 3, "preview_tail_lines": 2 }
        }))
        .expect("the spec's table loads");
        let config = settings.to_monitor_config();
        assert!(!config.enabled);
        assert_eq!(config.initial_timeout, Duration::from_secs(2));
        // `[process_timeouts]`: the delivery policy, separate from the
        // ladder's deadline above.
        assert_eq!(
            config.process_timeouts.mode,
            super::super::ProcessTimeoutMode::AutoBackground
        );
        assert_eq!(
            config.process_timeouts.backoff.initial(),
            Duration::from_secs(90)
        );
        assert_eq!(config.process_timeouts.backoff.multiplier(), 3.0);
        assert_eq!(
            config.process_timeouts.backoff.cap(),
            Duration::from_secs(3600)
        );
        assert_eq!(
            defaults.process_timeouts,
            super::super::ProcessTimeouts::default(),
            "unset, the spec's defaults (auto, 60s, 2.0, 30m)"
        );
        let dashed: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "process-timeouts": { "mode": "monitor", "initial-timeout": "5s" }
        }))
        .expect("the dashed spelling loads");
        let dashed = dashed.to_monitor_config().process_timeouts;
        assert_eq!(dashed.mode, super::super::ProcessTimeoutMode::Monitor);
        assert_eq!(dashed.backoff.initial(), Duration::from_secs(5));
        assert_eq!(config.extension_duration(), Duration::from_secs(2));
        assert_eq!(config.max_timeout_extensions, 2, "ceil(3s / 2s)");
        assert_eq!(config.sampling_interval, Duration::from_millis(100));
        assert_eq!(config.diagnostics.budget, Duration::from_secs(3));
        assert_eq!(config.diagnostics.freeze_before_capture, Some(true));
        assert_eq!(config.evidence_dir, PathBuf::from("/var/tmp/ah-evidence"));
        // The engine: progress scoring, stack reading and prompts.
        let engine = config.to_engine_config();
        assert_eq!(engine.scoring.progress_threshold, 0.4);
        assert_eq!(engine.scoring.stuck_threshold, Some(0.2));
        assert_eq!(engine.scoring.ewma_alpha, 0.6);
        assert_eq!(engine.stable_stack_samples, 5);
        assert_eq!(engine.scoring.stable_stack_threshold, 5);
        assert_eq!(engine.interactive_patterns, ["Deploy to production\\?"]);
        // Redaction.
        assert!(config.redaction.redact_private_ips);
        assert!(!config.redaction.redact_credentials_in_urls);
        // An account id no built-in pattern knows is redacted by the custom
        // pattern; URL credentials are kept when that pattern is turned off.
        assert_eq!(
            ah_hang_diag::evidence::redact_text(
                "deploy acct-123456 https://u:p@h/x",
                &config.redaction
            ),
            "deploy [ACCOUNT] https://u:p@h/x"
        );
        assert!(ah_hang_diag::evidence::looks_like_secret_path_with(
            "/srv/vault/token",
            &config.redaction
        ));
        // The output guard the monitor feeds.
        let guard = config.to_output_guard_config();
        assert_eq!(
            (guard.max_lines, guard.max_bytes, guard.line_rate_limit),
            (500, 4096, 50)
        );
        assert_eq!((guard.head_lines, guard.tail_lines), (3, 2));

        // A command is never diagnosed before the minimum runtime, however
        // short the base timeout.
        let early: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "timeouts": { "base_timeout": "2s", "min_runtime_before_stuck_check": "30s", "max_extended_timeout": "90s", "extension_increment": "30s" }
        }))
        .expect("loads");
        let early = early.to_monitor_config();
        assert_eq!(early.initial_timeout, Duration::from_secs(30));
        assert_eq!(early.max_timeout_extensions, 2, "30s + 2 × 30s = 90s");

        let no_headroom: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "timeouts": { "base_timeout": "10m", "max_extended_timeout": "5m" }
        }))
        .expect("loads");
        assert_eq!(no_headroom.to_monitor_config().max_timeout_extensions, 0);

        let bare: Result<AntiHaltingSettings, _> =
            serde_json::from_value(serde_json::json!({ "timeouts": { "base_timeout": 30 } }));
        assert!(bare.is_err(), "a bare number is ambiguous and refused");

        // Out-of-range knobs keep the engine's value.
        let wild: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "timeouts": { "progress_threshold": 3.0, "ewma_alpha": 0.0, "stable_stack_samples": 0 }
        }))
        .expect("loads");
        let wild = wild.to_monitor_config().to_engine_config();
        assert_eq!(
            wild.scoring.progress_threshold,
            calibrated.scoring.progress_threshold
        );
        assert_eq!(wild.scoring.ewma_alpha, calibrated.scoring.ewma_alpha);
        assert_eq!(wild.stable_stack_samples, calibrated.stable_stack_samples);
    }

    /// HD-AREQ8 (operator, 2026-12-07: "On by default, notify"): with no
    /// `[anti_halting.proxy_silence]` table at all, and with an
    /// `[anti_halting]` table that does not mention it, the detector is on
    /// and only notifies. An investigation still has to be asked for.
    #[test]
    fn test_proxy_silence_is_on_by_default_and_notifies() {
        let expect_on = |silence: &ProxySilenceSettings, case: &str| {
            assert!(silence.enabled, "{case}: the detector is on by default");
            assert_eq!(silence.on_silence, "notify", "{case}: and it notifies");
            assert!(
                silence.on_silence_is_honoured(),
                "{case}: with an action this build performs, so the launcher passes it"
            );
            assert!(
                silence.unattended_only,
                "{case}: attended turn ends stay quiet"
            );
            // Anti-vacuity: the defaults are the spec's whole row, not a
            // struct nobody reads.
            assert_eq!(silence.threshold, Duration::from_secs(600), "{case}");
        };
        expect_on(&ProxySilenceSettings::default(), "the type's default");
        expect_on(
            &AntiHaltingSettings::default().proxy_silence,
            "the [anti_halting] default",
        );
        let unrelated: AntiHaltingSettings =
            serde_json::from_value(serde_json::json!({ "enabled": true }))
                .expect("an [anti_halting] table without the subsection loads");
        expect_on(&unrelated.proxy_silence, "a table that does not mention it");

        // The negative control: it is a default, not a constant.
        let off: AntiHaltingSettings =
            serde_json::from_value(serde_json::json!({ "proxy_silence": { "enabled": false } }))
                .expect("`enabled = false` loads");
        assert!(!off.proxy_silence.enabled, "`enabled = false` turns it off");
    }

    /// `[anti_halting.proxy_silence]` follows `specs/Halt-Discovery.md`
    /// § "Session silence detection" → Configuration: the spec's defaults,
    /// every key, the dashed spelling, and the bare-number refusal the
    /// threshold shares with every other duration here.
    #[test]
    fn test_proxy_silence_settings_follow_the_spec() {
        assert_eq!(
            AntiHaltingSettings::default().proxy_silence,
            ProxySilenceSettings {
                enabled: true,
                threshold: Duration::from_secs(600),
                on_silence: "notify".to_string(),
                unattended_only: true,
                investigator: InvestigatorSettings::default(),
            },
            "the spec's defaults: on (HD-AREQ8), 10m, notify, unattended only"
        );

        let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "proxy_silence": {
                "enabled": true,
                "threshold": "30s",
                "on_silence": "investigate",
                "unattended_only": false
            }
        }))
        .expect("the spec's table loads");
        assert_eq!(
            settings.proxy_silence,
            ProxySilenceSettings {
                enabled: true,
                threshold: Duration::from_secs(30),
                on_silence: "investigate".to_string(),
                unattended_only: false,
                investigator: InvestigatorSettings::default(),
            }
        );
        assert!(
            settings.proxy_silence.on_silence_is_known(),
            "`investigate` is a spelling this build knows"
        );
        assert!(
            settings.proxy_silence.on_silence_is_honoured(),
            "and since Halt-Discovery H4 it is one this build performs, so the launcher passes \
             it on"
        );
        assert!(
            ProxySilenceSettings::default().on_silence_is_honoured(),
            "the default is an action this build performs"
        );

        // Compound humantime, which the spec's "humantime" wording allows
        // and a single-term parser refuses.
        let compound: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "proxy_silence": { "threshold": "1h30m" }
        }))
        .expect("a compound duration loads");
        assert_eq!(compound.proxy_silence.threshold, Duration::from_secs(5_400));
        assert_eq!(
            parse_settings_duration("2m 30s"),
            Some(Duration::from_secs(150))
        );
        assert_eq!(
            parse_settings_duration("1h30m15s250ms"),
            Some(Duration::from_secs(5_415) + Duration::from_millis(250))
        );
        for refused in ["", "600", "5 parsecs", "m", "1h30", "1h 30"] {
            assert_eq!(
                parse_settings_duration(refused),
                None,
                "{refused:?} has a term without a unit, or a unit nobody knows"
            );
        }

        let partial: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "proxy_silence": { "enabled": false }
        }))
        .expect("a partial table loads");
        assert!(
            !partial.proxy_silence.enabled,
            "the key that is set is read"
        );
        assert_eq!(
            partial.proxy_silence.threshold,
            Duration::from_secs(600),
            "an unset key keeps its default"
        );
        assert!(
            partial.proxy_silence.unattended_only,
            "and so does this one"
        );

        // Underscores only. `on_silence` is a floored key and the policy
        // floor matches the literal dotted path, so a second accepted
        // spelling would be a bypass; the kebab form is ignored AND
        // reported, never silently dropped.
        // Since HD-AREQ8 the default is on, so the kebab table tries to
        // turn it *off*: a table that were read would show.
        let kebab: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "proxy-silence": { "enabled": false },
            "proxy_silence": { "on_silence": "notify" }
        }))
        .expect("the kebab table is ignored, not a parse error");
        assert!(
            kebab.proxy_silence.enabled,
            "`proxy-silence` is not a spelling of `proxy_silence`"
        );
        let said = settings_notices(&serde_json::json!({
            "proxy-silence": { "enabled": true },
            "proxy_silence": { "on-silence": "notify" }
        }));
        assert!(
            said.iter().any(|notice| notice.key == "proxy-silence"
                && notice.message.contains("underscores only")),
            "the kebab table is reported: {said:#?}"
        );
        assert!(
            said.iter().any(|notice| notice.key == "proxy_silence.on-silence"
                && notice.message.contains("underscores only")),
            "and so is a kebab key inside it: {said:#?}"
        );

        let bare: Result<AntiHaltingSettings, _> = serde_json::from_value(serde_json::json!({
            "proxy_silence": { "threshold": 600 }
        }));
        assert!(
            bare.is_err(),
            "a bare-number threshold is ambiguous and refused"
        );
        assert!(
            serde_json::from_value::<AntiHaltingSettings>(serde_json::json!({
                "proxy_silence": { "threshold": "600" }
            }))
            .is_err(),
            "a unitless string is refused for the same reason"
        );

        // The launcher and the proxy read the same spelling with the same
        // parser, so the flag refuses exactly what the key refuses.
        assert_eq!(
            parse_settings_duration("10m"),
            Some(Duration::from_secs(600))
        );
        assert_eq!(parse_settings_duration("600"), None);
    }

    /// `[anti_halting.proxy_silence.investigator]` follows
    /// `specs/Halt-Discovery.md` § "Investigation of silent sessions" →
    /// Launch: the spec's defaults, every key, and the same duration
    /// discipline the parent table has.
    #[test]
    fn test_investigator_settings_follow_the_spec() {
        assert_eq!(
            InvestigatorSettings::default(),
            InvestigatorSettings {
                agent: "claude".to_string(),
                model: String::new(),
                max_concurrent: 1,
                cooldown: Duration::from_secs(3_600),
                time_budget: Duration::from_secs(1_800),
                // The spec shows a path here; an unset repository files no
                // issue rather than guessing one.
                issue_repository: String::new(),
                // HD-AREQ9: no operator instructions unless a file is named.
                prompt_file: String::new(),
            },
            "the spec's defaults: claude, the agent's own model, 1, 1h, 30m"
        );

        let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "proxy_silence": {
                "enabled": true,
                "on_silence": "investigate",
                "investigator": {
                    "agent": "codex",
                    "model": "gpt-5",
                    "max_concurrent": 2,
                    "cooldown": "15m",
                    "time_budget": "1h30m",
                    "issue_repository": "~/ah/dev/agent-harbor",
                    "prompt_file": "~/.config/agent-harbor/investigator.md"
                }
            }
        }))
        .expect("the spec's table loads");
        assert_eq!(
            settings.proxy_silence.investigator,
            InvestigatorSettings {
                agent: "codex".to_string(),
                model: "gpt-5".to_string(),
                max_concurrent: 2,
                cooldown: Duration::from_secs(900),
                time_budget: Duration::from_secs(5_400),
                issue_repository: "~/ah/dev/agent-harbor".to_string(),
                prompt_file: "~/.config/agent-harbor/investigator.md".to_string(),
            }
        );

        // Both durations take the parent table's parser, so a bare number
        // is refused here for the same reason `threshold` refuses one.
        for key in ["cooldown", "time_budget"] {
            assert!(
                serde_json::from_value::<AntiHaltingSettings>(serde_json::json!({
                    "proxy_silence": { "investigator": { key: 600 } }
                }))
                .is_err(),
                "{key} needs a unit"
            );
        }
    }

    /// Every unsupported key under `[anti_halting.proxy_silence]` and its
    /// `investigator` subtable is reported rather than silently accepted,
    /// and the underscores-only rule reaches the subtable's own keys.
    #[test]
    fn test_unhonoured_proxy_silence_keys_are_reported() {
        let subtable = settings_notices(&serde_json::json!({
            "proxy_silence": {
                "on_silence": "investigate",
                "investigator": {
                    "agent": "claude",
                    "prompt_file": "/etc/agent-harbor/investigator.md",
                    "max-concurrent": 2,
                    "retries": 3
                }
            }
        }));
        let reported = |notices: &[SettingsNotice], key: &str, needle: &str| {
            let notice = notices
                .iter()
                .find(|notice| notice.key == key)
                .unwrap_or_else(|| panic!("{key} is not reported: {notices:#?}"));
            assert!(
                notice.message.contains(needle),
                "{key}: {} does not mention {needle:?}",
                notice.message
            );
            assert_eq!(notice.level, NoticeLevel::Warn);
        };
        reported(
            &subtable,
            "proxy_silence.investigator.max-concurrent",
            "underscores only",
        );
        reported(
            &subtable,
            "proxy_silence.investigator.retries",
            "is not an [anti_halting] key",
        );
        assert!(
            subtable.iter().all(|notice| notice.key != "proxy_silence.investigator"),
            "the subtable itself is honoured since Halt-Discovery H4: {subtable:#?}"
        );
        assert!(
            subtable.iter().all(|notice| notice.key != "proxy_silence.investigator.agent"),
            "a key the subtable takes is not reported: {subtable:#?}"
        );
        assert!(
            subtable
                .iter()
                .all(|notice| notice.key != "proxy_silence.investigator.prompt_file"),
            "HD-AREQ9's `prompt_file` is a key the subtable takes: {subtable:#?}"
        );
        assert!(
            subtable.iter().all(|notice| notice.key != "proxy_silence.on_silence"),
            "`investigate` is an action this build performs: {subtable:#?}"
        );

        let notices = settings_notices(&serde_json::json!({
            "proxy_silence": {
                "enabled": true,
                "threshold": "30s",
                "on_silence": "page_me",
                "unattended-only": true,
                "nonsense": 1
            }
        }));
        let said = |key: &str, needle: &str| {
            let notice = notices
                .iter()
                .find(|notice| notice.key == key)
                .unwrap_or_else(|| panic!("{key} is not reported: {notices:#?}"));
            assert!(
                notice.message.contains(needle),
                "{key}: {} does not mention {needle:?}",
                notice.message
            );
            assert_eq!(notice.level, NoticeLevel::Warn);
        };
        said("proxy_silence.nonsense", "is not an [anti_halting] key");
        said("proxy_silence.on_silence", "notify");
        assert!(
            settings_notices(&serde_json::json!({
                "proxy_silence": { "on_silence": "notify" }
            }))
            .iter()
            .all(|notice| notice.key != "proxy_silence.on_silence"),
            "the action this build performs is not reported"
        );
        for honoured in ["enabled", "threshold", "unattended_only"] {
            let key = format!("proxy_silence.{honoured}");
            assert!(
                !notices.iter().any(|notice| notice.key == key),
                "{key} is honoured and must not be reported: {notices:#?}"
            );
        }
        assert!(
            !notices.iter().any(|notice| notice.key == "proxy_silence"),
            "the subsection itself is known: {notices:#?}"
        );
    }

    /// `[anti_halting.overload_resume]` (`specs/Halt-Discovery.md` §
    /// "Resuming after an overload the proxy could not absorb" →
    /// Configuration): the spec's defaults, which leave the feature on, and
    /// every key read in the underscore spelling, the only one it takes.
    #[test]
    fn test_overload_resume_settings_follow_the_spec() {
        let defaults = OverloadResumeSettings {
            max_attempts: 1000,
            first_interval: Duration::from_secs(120),
            max_interval: Duration::from_secs(900),
            prompt: "The session was interrupted due to Codex server overload. Please resume all \
                     work. (Sent automatically by Agent Harbor.)"
                .to_string(),
            max_hold: Duration::from_secs(3_600),
        };
        assert_eq!(
            AntiHaltingSettings::default().overload_resume,
            defaults,
            "the spec's defaults: 1000 attempts, 2m doubling to 15m, the spec's prompt, a 60m \
             cap on one turn's hold"
        );
        assert!(defaults.enabled(), "on by default");
        for table in [
            serde_json::json!({}),
            serde_json::json!({ "overload_resume": {} }),
        ] {
            let settings: AntiHaltingSettings =
                serde_json::from_value(table.clone()).expect("an absent or empty table loads");
            assert_eq!(settings.overload_resume, defaults, "{table}");
        }

        let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": {
                "max_attempts": 7,
                "first_interval": "250ms",
                "max_interval": "1h30m",
                "prompt": "Carry on."
            }
        }))
        .expect("the spec's table loads");
        assert_eq!(
            settings.overload_resume,
            OverloadResumeSettings {
                max_attempts: 7,
                first_interval: Duration::from_millis(250),
                max_interval: Duration::from_secs(5_400),
                prompt: "Carry on.".to_string(),
                max_hold: Duration::from_secs(3_600),
            }
        );

        let partial: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "max_interval": "30m" }
        }))
        .expect("a partial table loads");
        assert_eq!(
            partial.overload_resume,
            OverloadResumeSettings {
                max_interval: Duration::from_secs(1_800),
                ..defaults.clone()
            },
            "an unset key keeps its default"
        );

        // Underscores only: `max_attempts` and `prompt` are floored by
        // their literal dotted path, so a kebab spelling is not read (and
        // `settings_notices` reports it).
        let kebab: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload-resume": { "max_attempts": 0 },
            "overload_resume": { "max-attempts": 0, "first-interval": "1m" }
        }))
        .expect("kebab spellings are ignored, not a parse error");
        assert_eq!(
            kebab.overload_resume, defaults,
            "neither a kebab table nor a kebab key is a spelling of this table's keys"
        );

        // A settings value survives being written out and read back: the
        // durations are written with a unit.
        let round_trip: AntiHaltingSettings =
            serde_json::from_value(serde_json::to_value(&settings).expect("serialize"))
                .expect("the written settings read back");
        assert_eq!(round_trip.overload_resume, settings.overload_resume);
    }

    /// `max_hold` (HD-AREQ7, `specs/Halt-Discovery.md` → Configuration):
    /// a duration with a unit, read like the table's other durations and
    /// written back with one; a bare number, a unitless string and zero are
    /// refused, naming the key; and it is a key the table knows.
    #[test]
    fn test_overload_resume_max_hold_is_a_positive_duration() {
        let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "max_hold": "1h30m" }
        }))
        .expect("a duration loads");
        assert_eq!(
            settings.overload_resume.max_hold,
            Duration::from_secs(5_400)
        );
        let scaled: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "max_hold": "750ms" }
        }))
        .expect("a scaled cap loads");
        assert_eq!(scaled.overload_resume.max_hold, Duration::from_millis(750));
        let shortest: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "max_hold": "1ms" }
        }))
        .expect("the shortest cap the proxy can be told loads");
        assert_eq!(shortest.overload_resume.max_hold, Duration::from_millis(1));
        let round_trip: AntiHaltingSettings =
            serde_json::from_value(serde_json::to_value(&settings).expect("serialize"))
                .expect("the written settings read back");
        assert_eq!(
            round_trip.overload_resume.max_hold,
            Duration::from_secs(5_400)
        );
        for (value, says) in [
            (serde_json::json!(3600), "bare number"),
            (serde_json::json!("3600"), "unit"),
            (serde_json::json!("0s"), "zero"),
            (serde_json::json!(false), "max_hold"),
        ] {
            let error = serde_json::from_value::<AntiHaltingSettings>(serde_json::json!({
                "overload_resume": { "max_hold": value.clone() }
            }))
            .expect_err("refused")
            .to_string();
            assert!(
                error.contains("max_hold") && error.contains(says),
                "{value} is refused, naming max_hold: {error}"
            );
        }
        let notices = settings_notices(&serde_json::json!({
            "overload_resume": { "max_hold": "90m" }
        }));
        assert!(
            !notices.iter().any(|notice| notice.key.contains("max_hold")),
            "max_hold is a key of the table: {notices:#?}"
        );
    }

    /// A `max_hold` under a millisecond is refused like a zero one. The
    /// cap reaches the proxy in whole milliseconds
    /// (`AH_OVERLOAD_MAX_TURN_HOLD_MS`), where such a value reads `0`, and
    /// `0` there means no cap at all: the opposite of what was asked. The
    /// configuration's own duration text has no unit below `ms`, so this
    /// guards the settings built in code, which `validate` checks too.
    #[test]
    fn test_overload_resume_max_hold_under_a_millisecond_is_refused() {
        for short in [Duration::from_micros(500), Duration::from_micros(999)] {
            let settings = OverloadResumeSettings {
                max_hold: short,
                ..OverloadResumeSettings::default()
            };
            let error = settings.validate().expect_err("a sub-millisecond cap is refused");
            assert!(
                error.contains("max_hold") && error.contains("1ms"),
                "{short:?} is refused, naming max_hold and the 1ms floor: {error}"
            );
        }
        let shortest = OverloadResumeSettings {
            max_hold: Duration::from_millis(1),
            ..OverloadResumeSettings::default()
        };
        assert_eq!(shortest.validate(), Ok(()), "1ms is the shortest cap");
    }

    /// `max_attempts = 0` disables overload resume (HD-AREQ6); any other
    /// count leaves it on.
    #[test]
    fn test_overload_resume_max_attempts_zero_disables_it() {
        let off: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "max_attempts": 0 }
        }))
        .expect("0 is a valid count");
        assert_eq!(off.overload_resume.max_attempts, 0);
        assert!(!off.overload_resume.enabled());
        let one: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "max_attempts": 1 }
        }))
        .expect("1 is a valid count");
        assert!(one.overload_resume.enabled());
    }

    /// The values `[anti_halting.overload_resume]` refuses, each with an
    /// error naming the key: a duration without a unit (a bare number, or a
    /// unitless string), a zero `first_interval`, a `first_interval` longer
    /// than `max_interval`, an empty `prompt`, and a `max_attempts` that is
    /// not a count.
    #[test]
    fn test_overload_resume_refuses_unusable_values() {
        let refused = |table: serde_json::Value| -> String {
            match serde_json::from_value::<AntiHaltingSettings>(serde_json::json!({
                "overload_resume": table.clone()
            })) {
                Ok(settings) => panic!("{table} was accepted: {:?}", settings.overload_resume),
                Err(error) => error.to_string(),
            }
        };
        for key in ["first_interval", "max_interval"] {
            let bare = refused(serde_json::json!({ key: 120 }));
            assert!(
                bare.contains(key) && bare.contains("bare number"),
                "a bare number is refused, naming {key}: {bare}"
            );
            let unitless = refused(serde_json::json!({ key: "120" }));
            assert!(
                unitless.contains(key) && unitless.contains("unit"),
                "a unitless string is refused, naming {key}: {unitless}"
            );
            let other = refused(serde_json::json!({ key: true }));
            assert!(other.contains(key), "{other}");
        }
        let zero = refused(serde_json::json!({ "first_interval": "0s" }));
        assert!(
            zero.contains("first_interval") && zero.contains("zero"),
            "a zero first wait is refused: {zero}"
        );
        let inverted =
            refused(serde_json::json!({ "first_interval": "20m", "max_interval": "15m" }));
        assert!(
            inverted.contains("first_interval") && inverted.contains("max_interval"),
            "a first wait past the cap is refused: {inverted}"
        );
        let past_default_cap = refused(serde_json::json!({ "first_interval": "16m" }));
        assert!(
            past_default_cap.contains("max_interval"),
            "against the default cap too: {past_default_cap}"
        );
        for prompt in [
            serde_json::json!(""),
            serde_json::json!("  \n"),
            serde_json::json!(5),
        ] {
            let error = refused(serde_json::json!({ "prompt": prompt }));
            assert!(error.contains("prompt"), "{prompt} is refused: {error}");
        }
        for count in [
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!("10"),
            serde_json::json!(u64::from(u32::MAX) + 1),
        ] {
            let error = refused(serde_json::json!({ "max_attempts": count }));
            assert!(
                error.contains("max_attempts"),
                "{count} is refused: {error}"
            );
        }

        // The boundaries that are accepted.
        let equal: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "first_interval": "15m", "max_interval": "15m" }
        }))
        .expect("a first wait equal to the cap is a schedule that never doubles");
        assert_eq!(
            equal.overload_resume.first_interval,
            equal.overload_resume.max_interval
        );
        let max: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "overload_resume": { "max_attempts": u32::MAX }
        }))
        .expect("the largest count");
        assert_eq!(max.overload_resume.max_attempts, u32::MAX);
    }

    /// `[anti_halting.overload_resume]` is honoured: its own keys are not
    /// reported, an unknown key inside it is, and so are the kebab
    /// spellings of the table and of a key, which it does not read.
    #[test]
    fn test_unknown_overload_resume_keys_are_reported() {
        let notices = settings_notices(&serde_json::json!({
            "overload_resume": {
                "max_attempts": 5,
                "first_interval": "1m",
                "max_interval": "10m",
                "prompt": "go on",
                "jitter": "5s",
                "max-interval": "20m"
            },
            "overload-resume": { "max_attempts": 5 }
        }));
        let said = |key: &str, needle: &str| {
            notices
                .iter()
                .any(|notice| notice.key == key && notice.message.contains(needle))
        };
        assert!(
            said("overload_resume.jitter", "not an [anti_halting] key"),
            "{notices:#?}"
        );
        assert!(said("overload-resume", "underscores only"), "{notices:#?}");
        assert!(
            said("overload_resume.max-interval", "underscores only"),
            "{notices:#?}"
        );
        for honoured in [
            "overload_resume",
            "overload_resume.max_attempts",
            "overload_resume.first_interval",
            "overload_resume.max_interval",
            "overload_resume.prompt",
        ] {
            assert!(
                !notices.iter().any(|notice| notice.key == honoured),
                "{honoured}: {notices:#?}"
            );
        }
        assert_eq!(notices.len(), 3, "{notices:#?}");
    }

    /// `[anti_halting.interactive_background]` loads with the spec's defaults
    /// (enabled, 5m, 10, alternatives shown) and every key's documented
    /// spelling, rides the monitor configuration, and becomes the background
    /// process manager's configuration — the `auto_background` takeover's
    /// policy (Agent Notification Channel M11 phase 2).
    #[test]
    fn test_interactive_background_settings_follow_the_spec() {
        let defaults = AntiHaltingSettings::default().to_monitor_config();
        assert_eq!(
            defaults.interactive_background,
            InteractiveBackgroundSettings {
                enabled: true,
                timeout: Duration::from_secs(300),
                max_concurrent: 10,
                show_alternatives: true,
            }
        );
        let manager = defaults.interactive_background.to_manager_config();
        assert!(manager.enabled);
        assert_eq!(manager.default_timeout, Duration::from_secs(300));
        assert_eq!(manager.max_processes, 10);
        assert!(manager.show_alternatives);

        let settings: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "interactive_background": {
                "enabled": false,
                "timeout": "90s",
                "max_concurrent": 2,
                "show_alternatives": false
            }
        }))
        .expect("the spec's table loads");
        let manager = settings.to_monitor_config().interactive_background.to_manager_config();
        assert!(!manager.enabled);
        assert_eq!(manager.default_timeout, Duration::from_secs(90));
        assert_eq!(manager.max_processes, 2);
        assert!(!manager.show_alternatives);

        let dashed: AntiHaltingSettings = serde_json::from_value(serde_json::json!({
            "interactive-background": { "max-concurrent": 3, "show-alternatives": false }
        }))
        .expect("the dashed spelling loads");
        let dashed = dashed.to_monitor_config().interactive_background;
        assert_eq!(dashed.max_concurrent, 3);
        assert!(!dashed.show_alternatives);
        assert!(dashed.enabled, "an unset key keeps its default");

        let bare: Result<AntiHaltingSettings, _> = serde_json::from_value(serde_json::json!({
            "interactive_background": { "timeout": 300 }
        }));
        assert!(
            bare.is_err(),
            "a bare-number timeout is ambiguous and refused"
        );
    }

    /// Every key of `[anti_halting]` that is set and not honoured is
    /// reported, with the milestone that honours it or why it is refused;
    /// honoured keys and harmless values are not.
    #[test]
    fn test_unhonoured_anti_halting_keys_are_reported() {
        let notices = settings_notices(&serde_json::json!({
            "enabled": true,
            "interactive_patterns": ["ok", "(unclosed"],
            "process_timeouts": {
                "mode": "monitor",
                "initial_timeout": "2m",
                "backoff_multiplier": 0.5,
                "max_notification_interval": "1m",
                "jitter": "5s"
            },
            "interactive_background": { "enabled": true, "max_concurrent": 4, "frobnicate": true },
            "process_grouping": { "linux_use_cgroup_v2": true },
            "loop_detector": { "enabled": true, "frobnicate": 1 },
            "thinking_stall": { "enabled": true, "min_tool_call_rate": 0.5 },
            "diagnostic_agent": { "enabled": true },
            "timeouts": { "base_timeout": "5m", "stuck_threshold": 2.0, "warp_factor": 9 },
            "diagnostics": { "level": "auto", "freeze_before_capture": true },
            "redaction": {
                "enabled": false,
                "redact_env_vars": false,
                "custom_patterns": [{ "pattern": "[", "replacement": "x" }, { "pattern": "ok", "replacement": "x" }]
            },
            "output_guard": { "max_lines": 10, "output_dir": ".ah/output", "retention_hours": 24 },
            "frobnicate": true
        }));
        let said = |key: &str, needle: &str| {
            notices
                .iter()
                .any(|notice| notice.key == key && notice.message.contains(needle))
        };
        // `[process_timeouts]` is honoured (M11): nothing says it is not, but
        // what cannot be used is reported, with what replaces it.
        assert!(
            !notices.iter().any(|notice| notice.key == "process_timeouts"),
            "{notices:#?}"
        );
        assert!(
            said("process_timeouts.backoff_multiplier", "at least 1"),
            "{notices:#?}"
        );
        assert!(said(
            "process_timeouts.max_notification_interval",
            "shorter than initial_timeout"
        ));
        assert!(said("process_timeouts.jitter", "not an [anti_halting] key"));
        for honoured in ["process_timeouts.mode", "process_timeouts.initial_timeout"] {
            assert!(
                !notices.iter().any(|notice| notice.key == honoured),
                "{honoured}: {notices:#?}"
            );
        }
        // `[interactive_background]` is honoured (M11 phase 2): its table is
        // not reported as deferred, but an unknown key inside it still is.
        assert!(
            !notices.iter().any(|notice| notice.key == "interactive_background"),
            "{notices:#?}"
        );
        assert!(said(
            "interactive_background.frobnicate",
            "not an [anti_halting] key"
        ));
        for honoured in [
            "interactive_background.enabled",
            "interactive_background.max_concurrent",
        ] {
            assert!(
                !notices.iter().any(|notice| notice.key == honoured),
                "{honoured}: {notices:#?}"
            );
        }
        assert!(said("process_grouping", "M13"));
        // The two behavioural tables are honoured (M12): neither is reported
        // as deferred, an unknown key inside one still is, and a key naming
        // a signal the live monitor does not observe says which and why.
        for honoured in [
            "loop_detector",
            "thinking_stall",
            "loop_detector.enabled",
            "thinking_stall.enabled",
        ] {
            assert!(
                !notices.iter().any(|notice| notice.key == honoured),
                "{honoured}: {notices:#?}"
            );
        }
        assert!(said(
            "loop_detector.frobnicate",
            "not an [anti_halting] key"
        ));
        assert!(said("thinking_stall.min_tool_call_rate", "baseline"));
        assert!(said("diagnostic_agent", "no milestone"));
        assert!(said("interactive_patterns", "(unclosed"));
        assert!(said("timeouts.stuck_threshold", "between 0 and 1"));
        assert!(said("timeouts.warp_factor", "not an [anti_halting] key"));
        assert!(said("redaction.enabled", "refused"));
        assert!(said("redaction.redact_env_vars", "no effect"));
        assert!(said("redaction.custom_patterns", "\"["));
        assert!(said("output_guard.output_dir", "M23"));
        assert!(said("output_guard.retention_hours", "M23"));
        assert!(said("frobnicate", "not an [anti_halting] key"));
        let freeze = notices
            .iter()
            .find(|notice| notice.key == "diagnostics.freeze_before_capture")
            .expect("freeze_before_capture is reported");
        if cfg!(target_os = "linux") {
            assert!(freeze.message.contains("M13") && freeze.level == NoticeLevel::Warn);
        } else {
            assert_eq!(freeze.level, NoticeLevel::Debug, "not applicable here");
        }
        for honoured in [
            "enabled",
            "timeouts.base_timeout",
            "diagnostics.level",
            "output_guard.max_lines",
        ] {
            assert!(
                !notices.iter().any(|notice| notice.key == honoured),
                "{honoured}: {notices:#?}"
            );
        }
        assert_eq!(
            notices
                .iter()
                .filter(|notice| notice.key == "redaction.custom_patterns")
                .count(),
            1,
            "only the invalid pattern"
        );
        assert!(settings_notices(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn test_default_config() {
        let config = AntiHaltingConfig::default();

        assert_eq!(config.initial_timeout, Duration::from_secs(30));
        assert!(config.progress_aware);
        assert_eq!(config.max_output_lines, 10_000);
        assert_eq!(config.max_output_bytes, 10 * 1024 * 1024);
        assert!(config.loop_detection);
        assert!(config.stall_detection);
        assert!(!config.non_interactive);
    }

    #[test]
    fn test_non_interactive_config() {
        let config = AntiHaltingConfig::non_interactive();

        assert!(config.non_interactive);
        assert_eq!(config.initial_timeout, Duration::from_secs(60));
        assert_eq!(config.max_output_lines, 5_000);
        assert_eq!(config.loop_threshold, 2);
    }

    #[test]
    fn test_permissive_config() {
        let config = AntiHaltingConfig::permissive();

        assert_eq!(config.initial_timeout, Duration::from_secs(300));
        assert_eq!(config.max_output_lines, 100_000);
        assert_eq!(config.loop_threshold, 5);
        assert_eq!(config.max_timeout_extensions, 20);
    }

    #[test]
    fn test_config_builder() {
        let config = AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_secs(60))
            .with_progress_aware(false)
            .with_max_output_lines(5000)
            .with_max_output_bytes(1024 * 1024)
            .with_head_lines(10)
            .with_tail_lines(5)
            .with_loop_detection(false)
            .with_stall_detection(false)
            .with_non_interactive(true)
            .with_loop_threshold(5)
            .with_stall_timeout(Duration::from_secs(120))
            .with_max_timeout_extensions(5)
            .with_sampling_interval(Duration::from_millis(500));

        assert_eq!(config.initial_timeout, Duration::from_secs(60));
        assert!(!config.progress_aware);
        assert_eq!(config.max_output_lines, 5000);
        assert_eq!(config.max_output_bytes, 1024 * 1024);
        assert_eq!(config.head_lines, 10);
        assert_eq!(config.tail_lines, 5);
        assert!(!config.loop_detection);
        assert!(!config.stall_detection);
        assert!(config.non_interactive);
        assert_eq!(config.loop_threshold, 5);
        assert_eq!(config.stall_timeout, Duration::from_secs(120));
        assert_eq!(config.max_timeout_extensions, 5);
        assert_eq!(config.sampling_interval, Duration::from_millis(500));
    }

    #[test]
    fn test_to_output_guard_config() {
        let config = AntiHaltingConfig::default()
            .with_max_output_lines(500)
            .with_max_output_bytes(50000)
            .with_head_lines(10)
            .with_tail_lines(5);

        let guard_config = config.to_output_guard_config();

        assert_eq!(guard_config.max_lines, 500);
        assert_eq!(guard_config.max_bytes, 50000);
        assert_eq!(guard_config.head_lines, 10);
        assert_eq!(guard_config.tail_lines, 5);
    }

    #[test]
    fn test_to_loop_detector_config() {
        let config = AntiHaltingConfig::default().with_loop_threshold(7);

        let loop_config = config.to_loop_detector_config();

        assert_eq!(loop_config.command_loop_threshold, 7);
    }

    #[test]
    fn test_to_stall_detector_config() {
        let config = AntiHaltingConfig::default().with_stall_timeout(Duration::from_secs(120));

        let stall_config = config.to_stall_detector_config();

        assert_eq!(stall_config.stall_timeout, Duration::from_secs(120));
    }

    #[test]
    fn test_config_serialization() {
        let config = AntiHaltingConfig::default();
        let json = serde_json::to_string(&config);
        assert!(json.is_ok());

        let json_str = json.unwrap_or_default();
        let restored: Result<AntiHaltingConfig, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok());

        if let Ok(r) = restored {
            assert_eq!(r.initial_timeout, config.initial_timeout);
            assert_eq!(r.max_output_lines, config.max_output_lines);
            assert_eq!(r.loop_detection, config.loop_detection);
        }
    }
}
