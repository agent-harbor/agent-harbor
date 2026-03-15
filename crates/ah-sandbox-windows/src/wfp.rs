// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows Filtering Platform (WFP) types and interfaces for kernel-level
//! network enforcement.
//!
//! This module defines the interface for managing WFP filter rules that provide
//! kernel-level network isolation for sandbox sessions. The actual WFP engine
//! operations require elevated privileges and will be implemented by a
//! privileged daemon service in a future milestone.
//!
//! # Architecture
//!
//! ```text
//! ┌──────────────────────────────────────────────┐
//! │          Sandbox Session                      │
//! │  (user-mode, interpose DLL hooks)             │
//! ├──────────────────────────────────────────────┤
//! │          WFP Rule Set (this module)           │
//! │  Defines filter policies per-session          │
//! ├──────────────────────────────────────────────┤
//! │          Privileged Daemon (future)           │
//! │  Calls WFP engine APIs to install filters     │
//! └──────────────────────────────────────────────┘
//! ```

use std::fmt;

/// A set of WFP (Windows Filtering Platform) filter rules associated with a
/// sandbox session.
///
/// Each session gets its own `WfpRuleSet` which tracks installed filters for
/// cleanup when the session terminates.
#[derive(Debug)]
pub struct WfpRuleSet {
    /// Unique identifier for the sandbox session.
    pub session_id: String,
    /// Handle to the WFP engine session (opaque HANDLE).
    /// `None` until the privileged service opens the engine.
    pub engine_handle: Option<usize>,
    /// IDs of installed WFP filters, used for cleanup on session teardown.
    pub filter_ids: Vec<u64>,
}

/// Network filtering policy to apply via WFP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WfpPolicy {
    /// Block all inbound and outbound network traffic.
    BlockAll,
    /// Allow outbound traffic only (no inbound connections).
    AllowOutbound,
    /// Allow traffic only to/from specific destinations.
    AllowList(Vec<String>),
}

/// Errors that can occur during WFP operations.
#[derive(Debug)]
pub enum WfpError {
    /// The operation requires a privileged service that is not yet implemented.
    NotImplemented(String),
    /// Failed to open the WFP engine.
    EngineOpen(String),
    /// Failed to add a WFP filter.
    FilterAdd(String),
    /// Failed to remove a WFP filter.
    FilterRemove(String),
}

impl fmt::Display for WfpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WfpError::NotImplemented(msg) => write!(f, "WFP not implemented: {msg}"),
            WfpError::EngineOpen(msg) => write!(f, "WFP engine open failed: {msg}"),
            WfpError::FilterAdd(msg) => write!(f, "WFP filter add failed: {msg}"),
            WfpError::FilterRemove(msg) => write!(f, "WFP filter remove failed: {msg}"),
        }
    }
}

impl std::error::Error for WfpError {}

impl WfpRuleSet {
    /// Create a new WFP rule set for a sandbox session.
    ///
    /// This creates the rule set metadata only. No WFP engine operations are
    /// performed until `install()` is called (which currently requires the
    /// privileged daemon service).
    pub fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            engine_handle: None,
            filter_ids: Vec::new(),
        }
    }

    /// Install WFP filters according to the given policy.
    ///
    /// # Errors
    ///
    /// Currently always returns `WfpError::NotImplemented` because WFP filter
    /// installation requires a privileged service that is not yet available.
    /// The full implementation will:
    ///
    /// 1. Open a WFP engine session via `FwpmEngineOpen0`
    /// 2. Begin a transaction via `FwpmTransactionBegin0`
    /// 3. Add filters via `FwpmFilterAdd0` based on the policy
    /// 4. Commit the transaction via `FwpmTransactionCommit0`
    /// 5. Store filter IDs for later cleanup
    pub fn install(&mut self, _policy: &WfpPolicy) -> Result<(), WfpError> {
        Err(WfpError::NotImplemented(
            "WFP rules require privileged service (not yet implemented)".into(),
        ))
    }

    /// Remove all installed WFP filters for this session.
    ///
    /// If no filters are installed (or the engine handle is not open), this
    /// is a no-op.
    ///
    /// # Errors
    ///
    /// Returns `WfpError::FilterRemove` if a filter could not be removed, or
    /// `WfpError::NotImplemented` if the privileged service is not available.
    pub fn remove_all(&mut self) -> Result<(), WfpError> {
        if self.filter_ids.is_empty() {
            return Ok(());
        }

        if self.engine_handle.is_none() {
            // No engine handle — filters were never actually installed
            self.filter_ids.clear();
            return Ok(());
        }

        Err(WfpError::NotImplemented(
            "WFP filter removal requires privileged service (not yet implemented)".into(),
        ))
    }

    /// Returns true if any WFP filters are currently installed.
    pub fn has_filters(&self) -> bool {
        !self.filter_ids.is_empty() && self.engine_handle.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wfp_ruleset_new() {
        let rs = WfpRuleSet::new("test-session-1");
        assert_eq!(rs.session_id, "test-session-1");
        assert!(rs.engine_handle.is_none());
        assert!(rs.filter_ids.is_empty());
    }

    #[test]
    fn test_wfp_install_returns_not_implemented() {
        let mut rs = WfpRuleSet::new("test-session-2");
        let result = rs.install(&WfpPolicy::BlockAll);
        assert!(result.is_err());
        match result {
            Err(WfpError::NotImplemented(msg)) => {
                assert!(msg.contains("privileged service"));
            }
            _ => panic!("expected NotImplemented error"),
        }
    }

    #[test]
    fn test_wfp_remove_all_empty_is_ok() {
        let mut rs = WfpRuleSet::new("test-session-3");
        let result = rs.remove_all();
        assert!(result.is_ok());
    }

    #[test]
    fn test_wfp_remove_all_no_engine_clears_ids() {
        let mut rs = WfpRuleSet::new("test-session-4");
        rs.filter_ids.push(42);
        rs.filter_ids.push(43);
        // No engine handle — remove_all should clear IDs and succeed
        let result = rs.remove_all();
        assert!(result.is_ok());
        assert!(rs.filter_ids.is_empty());
    }

    #[test]
    fn test_wfp_has_filters() {
        let mut rs = WfpRuleSet::new("test-session-5");
        assert!(!rs.has_filters());

        rs.filter_ids.push(1);
        // Still no engine handle
        assert!(!rs.has_filters());

        rs.engine_handle = Some(0xDEAD);
        assert!(rs.has_filters());
    }

    #[test]
    fn test_wfp_policy_variants() {
        let p1 = WfpPolicy::BlockAll;
        let p2 = WfpPolicy::AllowOutbound;
        let p3 = WfpPolicy::AllowList(vec!["10.0.0.1".to_string()]);
        assert_ne!(p1, p2);
        assert_ne!(p2, p3);
    }

    #[test]
    fn test_wfp_error_display() {
        let e = WfpError::NotImplemented("test".into());
        assert!(format!("{e}").contains("not implemented"));

        let e = WfpError::EngineOpen("test".into());
        assert!(format!("{e}").contains("engine open"));

        let e = WfpError::FilterAdd("test".into());
        assert!(format!("{e}").contains("filter add"));

        let e = WfpError::FilterRemove("test".into());
        assert!(format!("{e}").contains("filter remove"));
    }
}
