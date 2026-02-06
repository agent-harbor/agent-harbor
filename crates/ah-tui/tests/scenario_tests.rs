// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario-driven tests for the TUI.
//!
//! This test crate exercises the TUI through declarative scenario definitions,
//! providing comprehensive coverage of the AgentSessionViewModel behavior.
//!
//! ## Test Categories
//!
//! - `scenarios::command_execution`: Command start/chunk/end flow
//! - `scenarios::thought_card`: Agent thought rendering
//! - `scenarios::file_operations`: Read/Edit/Delete card scenarios
//! - `scenarios::plan_card`: Plan entries and updates
//! - `scenarios::user_input`: User input card scenarios
//!
//! ## Running Tests
//!
//! ```bash
//! # Run all scenario tests
//! just test-rust-single scenario_tests
//!
//! # Update golden files
//! UPDATE_GOLDENS=1 just test-rust-single scenario_tests
//! ```

mod scenario_runner;
mod scenarios;

// Re-export the runner for use in scenarios
pub use scenario_runner::{ScenarioRunner, ScenarioRunnerConfig, ScenarioResult};
