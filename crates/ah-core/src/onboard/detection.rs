// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! System detection routines for onboarding.
//!
//! This module will be populated with logic moved from:
//! - `ah-cli/src/onboard/detection.rs`
//!
//! TODO: Move the following functions:
//! - `detect_multiplexers()` - detects tmux/zellij/screen
//! - `detect_agents()` - detects agents with auth status
//! - `parse_multiplexer_status()`
//! - `display_name_for_multiplexer()`
//! - `normalise_agent_name()`
//!
//! CHALLENGE: The ah-cli implementation depends on `crate::health` module
//! which would need to be either:
//! 1. Also moved to ah-core, or
//! 2. Made available as a dependency (ah-cli -> ah-core -> ah-cli circular dep)
//! 3. Duplicated (not ideal)
//!
//! Recommended approach: Extract health detection logic to a shared location.

use super::types::{DetectedAgent, DetectedMultiplexer};

/// Detect all supported terminal multiplexers and their availability.
///
/// TODO: Move implementation from ah-cli/src/onboard/detection.rs
pub fn detect_multiplexers() -> Vec<DetectedMultiplexer> {
    unimplemented!("TODO: Move from ah-cli/src/onboard/detection.rs")
}

/// Detect all supported agents and their availability/auth status.
///
/// TODO: Move implementation from ah-cli/src/onboard/detection.rs
pub async fn detect_agents() -> Vec<DetectedAgent> {
    unimplemented!("TODO: Move from ah-cli/src/onboard/detection.rs")
}
