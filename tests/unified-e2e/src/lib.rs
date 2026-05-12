// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified E2E test infrastructure.
//!
//! Combines all Agent Harbor subsystems: Manager Agent, fleet execution,
//! communication channels, and multi-role LLM scenarios.

pub mod channel_harness;
pub mod complete_rest;
pub mod evidence;
pub mod orchestrator;
pub mod presence_tracker;
pub mod process_orchestrator;
pub mod scenario_fixture;
pub mod test_prereqs;
