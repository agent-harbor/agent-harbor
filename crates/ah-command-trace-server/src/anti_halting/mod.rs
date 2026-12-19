// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Anti-Halting Monitor Integration
//!
//! This module orchestrates hang detection and diagnosis for agent-executed commands.
//! It integrates multiple diagnostic crates to provide comprehensive process monitoring,
//! timeout management, and context overflow prevention.
//!
//! # Architecture
//!
//! The anti-halting system consists of several components:
//!
//! - [`AntiHaltingConfig`]: Configuration for timeouts, limits, and detection thresholds
//! - [`AntiHaltingMonitor`]: Main orchestrator that coordinates all diagnostic subsystems
//! - [`AgentFeedback`] and [`FeedbackKind`]: Structured feedback for agent context injection
//! - [`AntiHaltingEvent`] and [`EventEmitter`]: SSE event emission for real-time updates
//! - [`ProcessTimeouts`]: `[anti_halting.process_timeouts]` — each concluded
//!   stall's delivery (`monitor` or `auto_background`) and the exponential
//!   backoff of the reminders while the command stays stuck
//!
//! # Diagnostic Subsystems
//!
//! The monitor integrates:
//!
//! - **Progress monitoring** (`ah-hang-diag`): Detects hangs via progress sampling
//! - **Output guarding** (`ah-output-guard`): Prevents context overflow from large outputs
//! - **Loop detection** (`ah-loop-detector`): Detects repeated command patterns
//! - **Stall detection** (`ah-stall-detector`): Monitors agent thinking patterns
//! - **Process inspection** (`ah-proc-inspect`): Low-level process state inspection
//! - **Process containment** (`ah-proc-contain`): Manages process groups for termination
//!
//! # Usage
//!
//! ```ignore
//! use ah_command_trace_server::anti_halting::{
//!     AntiHaltingConfig, AntiHaltingMonitor, AgentFeedback,
//! };
//!
//! // Create monitor with default configuration
//! let config = AntiHaltingConfig::default();
//! let mut monitor = AntiHaltingMonitor::new(config);
//!
//! // Start monitoring a process
//! monitor.start_monitoring(pid)?;
//!
//! // Process output as it arrives
//! let feedback = monitor.process_output(output_chunk)?;
//!
//! // Check for hang conditions
//! if let Some(diagnosis) = monitor.check_status()? {
//!     // Handle the diagnosis
//! }
//! ```
//!
//! # Safety
//!
//! This module denies the use of `unwrap` and `expect` to ensure robust error handling
//! during process monitoring operations.

#![deny(clippy::unwrap_used, clippy::expect_used)]

mod config;
mod events;
mod feedback;
mod monitor;
mod process_timeouts;

/// The loop detector's test outcome, re-exported so a caller that feeds
/// [`AntiHaltingMonitor::record_test_run`] does not have to depend on
/// `ah-loop-detector` directly.
pub use ah_loop_detector::TestResult;
pub use config::{
    AntiHaltingConfig, AntiHaltingSettings, BehaviourTuning, DEFAULT_EVIDENCE_DIR, DiagnosticDepth,
    DiagnosticsConfig, EngineTuning, InteractiveBackgroundSettings, InvestigatorSettings,
    LoopDetectorSettings, NoticeLevel, OutputGuardSettings, OverloadResumeSettings,
    PROXY_SILENCE_ACTIONS, PROXY_SILENCE_ACTIONS_DEFERRED, PROXY_SILENCE_ACTIONS_HONOURED,
    ProxySilenceSettings, SettingsNotice, ThinkingStallSettings, TimeoutSettings,
    parse_settings_duration, settings_notices,
};
pub use events::{
    AntiHaltingEvent, AntiHaltingTimelineContext, BehaviourEventForwarder, BroadcastEventEmitter,
    ChannelEventEmitter, EventEmitter, LadderEventForwarder, LoggingEventEmitter, RecoveryAction,
    StallIncident, stall_type_for,
};
pub use feedback::{
    AgentFeedback, FeedbackKind, feedback_from_classification, feedback_from_loop_pattern,
    feedback_from_output_summary, feedback_from_stall,
};
pub use monitor::{AntiHaltingMonitor, HangAction, HangCheckResult, MonitorError, MonitorResult};
pub use process_timeouts::{
    BackoffSchedule, CommandLaunch, DEFAULT_BACKOFF_MULTIPLIER, DEFAULT_MAX_NOTIFICATION_INTERVAL,
    DEFAULT_PROCESS_TIMEOUT_INITIAL, ForegroundDeliveryCapability, ManualClock, MonitorClock,
    PROCESS_TIMEOUT_KEYS, ProcessTimeoutMode, ProcessTimeoutOverrideError, ProcessTimeoutProblem,
    ProcessTimeoutSettings, ProcessTimeouts, ReminderSchedule, ResolvedDelivery, SystemClock,
};

#[cfg(test)]
mod tests;
