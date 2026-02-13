// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Matrix - Stuck Commands Test Infrastructure (M34)
//!
//! This crate provides test infrastructure for verifying anti-halting integration
//! with third-party agents (starting with Claude Code). It runs the stuck-command
//! scenarios from M33 and verifies that:
//!
//! 1. The agent observes `[AH-ANTI-HALT]` feedback messages in terminal output
//! 2. Follow-up LLM requests include the diagnostic information
//! 3. The agent takes appropriate recovery action based on feedback
//! 4. No infinite loops occur after anti-halting intervention
//!
//! # Architecture
//!
//! Tests use the existing E2E infrastructure with these components:
//!
//! - **LLM API Proxy**: Configured for Anthropic API format (Claude Code)
//! - **Scenario Files**: M33 stuck-command scenarios from `tests/scenarios/stuck-commands/`
//! - **Anti-Halting Monitor**: Injects `[AH-ANTI-HALT]` feedback into PTY output
//! - **Agent**: Claude Code (or other agents) running in terminal environment
//!
//! # Test Flow
//!
//! ```text
//! 1. Agent executes command (e.g., stuck_stdin)
//! 2. Command hangs (waits for stdin input)
//! 3. Anti-halting monitor detects hang condition
//! 4. Monitor injects [AH-ANTI-HALT] feedback into PTY output
//! 5. Agent observes feedback as terminal output
//! 6. Agent sends next message to LLM including the feedback
//! 7. LLM API Proxy returns scripted recovery response
//! 8. Agent takes recovery action (e.g., sends Ctrl-C, tries different approach)
//! 9. Test verifies proper recovery behavior
//! ```
//!
//! # Key References
//!
//! - `tests/scenarios/stuck-commands/` - M33 scenario files
//! - `tests/e2e-tests/acp-client-runs-scenario/` - E2E test infrastructure
//! - `specs/Public/Agent-Anti-Halting.md` - Anti-halting specification
//! - `crates/ah-command-trace-server/src/anti_halting/` - Feedback generation

pub mod config;
pub mod runner;
pub mod verification;

// Re-export key types for test convenience
pub use config::AntiHaltingTestConfig;
pub use runner::{AgentMatrixRunner, StuckCommandTestResult};
pub use verification::{
    FeedbackVerification, LlmRequestVerification, RecoveryBehaviorVerification, VerificationResult,
};
