// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System detection routines for the onboarding wizard.
//!
//! This module now delegates to ah-core::onboard for the actual detection logic.
//! Types are re-exported for backward compatibility with the wizard.

// Re-export types and functions from ah-core
pub use ah_core::onboard::{
    BrowserMigrationResult, DetectedAgent, DetectedBrowserProfile, DetectedMultiplexer,
    detect_agents, detect_browser_profiles, detect_multiplexers, migrate_browser_cookies,
};

// Re-exported for use in wizard tests.
#[cfg(test)]
pub use ah_core::onboard::ServiceCookieStatus;
