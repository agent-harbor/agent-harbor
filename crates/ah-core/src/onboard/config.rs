// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration persistence for onboarding selections.
//!
//! This module will be populated with logic moved from:
//! - `ah-cli/src/onboard/config_writer.rs`
//!
//! TODO: Move the following functions:
//! - `persist_selections()`
//! - `read_existing_selections()`
//! - `user_config_path()`
//! - `atomic_write()`
//! - `OnboardConfigError` type

use super::types::UserSelections;
use std::path::PathBuf;

/// Persist user selections to the configuration file.
///
/// TODO: Move implementation from ah-cli/src/onboard/config_writer.rs
pub fn persist_selections(_selections: &UserSelections) -> anyhow::Result<()> {
    unimplemented!("TODO: Move from ah-cli/src/onboard/config_writer.rs")
}

/// Read existing selections from the user config if available.
///
/// TODO: Move implementation from ah-cli/src/onboard/config_writer.rs
pub fn read_existing_selections() -> (Option<String>, Vec<String>) {
    unimplemented!("TODO: Move from ah-cli/src/onboard/config_writer.rs")
}

/// Return the user-scoped configuration file path.
///
/// TODO: Move implementation from ah-cli/src/onboard/config_writer.rs
pub fn user_config_path() -> PathBuf {
    unimplemented!("TODO: Move from ah-cli/src/onboard/config_writer.rs")
}
