// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scenario-driven tests for the TUI.
//!
//! This module contains test scenarios that exercise the TUI through declarative
//! scenario definitions. Each scenario simulates a sequence of SSE events, key
//! inputs, and assertions against the ViewModel state.
//!
//! ## Scenario Categories
//!
//! - `command_execution`: Command start/chunk/end flow
//! - `thought_card`: Agent thought rendering
//! - `file_operations`: Read/Edit/Delete card scenarios
//! - `plan_card`: Plan entries and updates
//! - `user_input`: User input card scenarios

pub mod activity_fidelity;
pub mod command_execution;
pub mod dual_ui_parity;
pub mod file_operations;
pub mod plan_card;
pub mod preservation;
pub mod thought_card;
pub mod user_input;
