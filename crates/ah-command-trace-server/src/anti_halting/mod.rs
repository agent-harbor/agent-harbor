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

pub use config::{
    AntiHaltingConfig, AntiHaltingSettings, DEFAULT_EVIDENCE_DIR, DiagnosticDepth,
    DiagnosticsConfig, EngineTuning, NoticeLevel, OutputGuardSettings, SettingsNotice,
    TimeoutSettings, settings_notices,
};
pub use events::{
    AntiHaltingEvent, BroadcastEventEmitter, ChannelEventEmitter, EventEmitter,
    LadderEventForwarder, LoggingEventEmitter, RecoveryAction, StallIncident, stall_type_for,
};
pub use feedback::{
    AgentFeedback, FeedbackKind, feedback_from_classification, feedback_from_loop_pattern,
    feedback_from_output_summary, feedback_from_stall,
};
pub use monitor::{AntiHaltingMonitor, HangAction, HangCheckResult, MonitorError, MonitorResult};

#[cfg(test)]
mod tests;
