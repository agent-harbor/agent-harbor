// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration persistence for the onboarding wizard.
//!
//! This module now delegates to ah-core::onboard for the actual configuration
//! persistence logic. Types are re-exported for backward compatibility with
//! the existing wizard implementation.

// Re-export types and functions from ah-core
pub use ah_core::onboard::{
    UserSelections as OnboardSelections, persist_selections, read_existing_selections,
    user_config_path,
};
