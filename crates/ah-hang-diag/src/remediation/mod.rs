// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remediation strategies for blocked processes.
//!
//! This module provides templates and utilities for generating
//! remediation actions based on hang diagnosis results.
//!
//! # Overview
//!
//! When a process is classified as blocked, the remediation module
//! provides suggested actions to resolve the issue. Actions are
//! categorized by type and prioritized based on their invasiveness
//! and likelihood of success.
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::BlockedCategory;
//! use ah_hang_diag::remediation::{get_remediation_actions, RemediationActionType};
//!
//! // Get remediation suggestions for an interactive process
//! let actions = get_remediation_actions(BlockedCategory::Interactive);
//!
//! // Find the highest-priority action
//! if let Some(action) = actions.first() {
//!     println!("Suggested: {} - {}", action.action_type, action.description);
//!     if let Some(ref example) = action.example {
//!         println!("Example: {}", example);
//!     }
//! }
//! ```

mod templates;

pub use templates::{
    RemediationAction, RemediationActionType, get_primary_action, get_remediation_actions,
    get_remediation_actions_by_type,
};
