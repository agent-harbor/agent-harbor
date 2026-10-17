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
/// `freeze_before_capture` is not here: freezing the process group is a
/// Linux cgroup v2 operation of the containment layer, not of the engine.
/// The spec's `artifacts_dir` is [`AntiHaltingConfig::evidence_dir`] (which
/// accepts that name too).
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

    /// Maximum timeout extensions allowed.
    ///
    /// When progress-aware timeout extension is enabled, this limits
    /// how many times the timeout can be extended. After this many
    /// extensions, the process will be terminated regardless of progress.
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

    /// How long a deadline is extended when the command is making progress.
    #[must_use]
    pub fn extension_duration(&self) -> Duration {
        (self.initial_timeout / 2).max(Duration::from_millis(1))
    }

    /// Converts this config into an `OutputGuardConfig` for the output guard.
    #[must_use]
    pub fn to_output_guard_config(&self) -> ah_output_guard::OutputGuardConfig {
        ah_output_guard::OutputGuardConfig::default()
            .with_max_lines(self.max_output_lines)
            .with_max_bytes(self.max_output_bytes)
            .with_head_lines(self.head_lines)
            .with_tail_lines(self.tail_lines)
    }

    /// Converts this config into a `LoopDetectorConfig` for the loop detector.
    #[must_use]
    pub fn to_loop_detector_config(&self) -> ah_loop_detector::LoopDetectorConfig {
        ah_loop_detector::LoopDetectorConfig::default()
            .with_command_loop_threshold(self.loop_threshold)
    }

    /// Converts this config into a `StallDetectorConfig` for the stall detector.
    #[must_use]
    pub fn to_stall_detector_config(&self) -> ah_stall_detector::StallDetectorConfig {
        ah_stall_detector::StallDetectorConfig::default().with_stall_timeout(self.stall_timeout)
    }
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

/// Durations as `"<n>ms"` text, read from `"250ms"`, `"5s"`, `"2m"` or
/// `"1h"` — the form `specs/Agent-Anti-Halting.md`'s configuration examples
/// use. The unit is required (see [`DiagnosticsConfig`]).
mod duration_text {
    use serde::{Deserialize, Deserializer, Serializer, de};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&format!("{}ms", duration.as_millis()))
    }

    pub(super) fn parse(text: &str) -> Option<Duration> {
        let text = text.trim();
        let digits = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
        let value: u64 = text[..digits].parse().ok()?;
        match text[digits..].trim() {
            "ms" => Some(Duration::from_millis(value)),
            "s" => Some(Duration::from_secs(value)),
            "m" => Some(Duration::from_secs(value.checked_mul(60)?)),
            "h" => Some(Duration::from_secs(value.checked_mul(3_600)?)),
            _ => None,
        }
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
                "invalid duration {text:?}: expected e.g. \"250ms\", \"5s\", \"2m\""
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
