// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared IPC protocol types for the Windows sandbox supervisor.
//!
//! This crate defines the message types exchanged between the supervisor process
//! and the interpose shim DLL over a named pipe. Messages are newline-delimited
//! JSON.
//!
//! # Protocol
//!
//! 1. The shim sends an [`AccessRequest`] when a filesystem operation targets
//!    an unknown (uncached) path.
//! 2. The supervisor evaluates the request against its [`PolicyStore`] and
//!    sends back an [`AccessResponse`].
//! 3. The shim caches the decision and either allows or denies the operation.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use serde::{Deserialize, Serialize};

/// Named pipe prefix used for supervisor IPC.
pub const PIPE_PREFIX: &str = r"\\.\pipe\ah-sandbox-";

/// Default timeout for supervisor responses in milliseconds.
pub const DEFAULT_APPROVAL_TIMEOUT_MS: u64 = 30_000;

/// A request from the interpose shim to the supervisor asking whether a
/// filesystem access should be allowed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccessRequest {
    /// Monotonically increasing request identifier.
    pub id: u64,
    /// Session identifier for the sandbox instance.
    pub session_id: String,
    /// Process ID of the requesting process.
    pub pid: u32,
    /// Executable path of the requesting process.
    pub exe: String,
    /// The filesystem operation being requested.
    pub operation: FsOperation,
    /// The target path (host path, before any overlay rewriting).
    pub path: String,
    /// Raw flags from the Win32 API call (e.g., dwDesiredAccess).
    pub flags: u32,
}

/// Filesystem operations that can be mediated by the supervisor.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum FsOperation {
    /// Opening an existing file for reading.
    Open,
    /// Creating a new file or opening for writing.
    Create,
    /// Deleting a file or directory.
    Delete,
    /// Renaming or moving a file.
    Rename,
    /// Querying file metadata (attributes, size, etc.).
    Metadata,
    /// Enumerating directory contents.
    Enumerate,
}

/// The supervisor's response to an [`AccessRequest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccessResponse {
    /// Must match the `id` of the corresponding [`AccessRequest`].
    pub id: u64,
    /// The access decision.
    pub decision: Decision,
}

/// The decision made by the supervisor for a given path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Decision {
    /// Allow this specific access (not persisted).
    Allow,
    /// Deny this specific access (not persisted).
    Deny,
    /// Allow and persist the decision at the given scope.
    AllowPersist {
        /// The scope at which to persist this approval.
        scope: PolicyScope,
    },
    /// Deny and persist the decision at the given scope.
    DenyPersist {
        /// The scope at which to persist this denial.
        scope: PolicyScope,
    },
}

impl Decision {
    /// Returns `true` if this decision allows access.
    pub fn is_allow(&self) -> bool {
        matches!(self, Decision::Allow | Decision::AllowPersist { .. })
    }

    /// Returns `true` if this decision denies access.
    pub fn is_deny(&self) -> bool {
        matches!(self, Decision::Deny | Decision::DenyPersist { .. })
    }
}

/// The scope at which a policy decision is persisted.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum PolicyScope {
    /// Valid only for the current sandbox session.
    Session,
    /// Persisted per-user across sessions.
    User,
    /// Persisted per-project.
    Project,
    /// Persisted organization-wide (lowest priority).
    Organization,
}

/// Serialize a message to a newline-delimited JSON string.
///
/// Returns the JSON string with a trailing newline.
pub fn serialize_message<T: Serialize>(msg: &T) -> Result<String, serde_json::Error> {
    let mut json = serde_json::to_string(msg)?;
    json.push('\n');
    Ok(json)
}

/// Deserialize a message from a JSON string (with or without trailing newline).
pub fn deserialize_message<T: for<'de> Deserialize<'de>>(
    json: &str,
) -> Result<T, serde_json::Error> {
    serde_json::from_str(json.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_access_request_roundtrip() {
        let req = AccessRequest {
            id: 42,
            session_id: "test-session".to_string(),
            pid: 1234,
            exe: r"C:\Windows\cmd.exe".to_string(),
            operation: FsOperation::Open,
            path: r"C:\Users\test\file.txt".to_string(),
            flags: 0x80000000, // GENERIC_READ
        };

        let json = serialize_message(&req).unwrap_or_else(|e| panic!("serialize failed: {e}"));
        assert!(json.ends_with('\n'));

        let deserialized: AccessRequest =
            deserialize_message(&json).unwrap_or_else(|e| panic!("deserialize failed: {e}"));
        assert_eq!(req, deserialized);
    }

    #[test]
    fn test_access_response_roundtrip() {
        let resp = AccessResponse {
            id: 42,
            decision: Decision::AllowPersist {
                scope: PolicyScope::User,
            },
        };

        let json = serialize_message(&resp).unwrap_or_else(|e| panic!("serialize failed: {e}"));
        let deserialized: AccessResponse =
            deserialize_message(&json).unwrap_or_else(|e| panic!("deserialize failed: {e}"));
        assert_eq!(resp, deserialized);
    }

    #[test]
    fn test_decision_predicates() {
        assert!(Decision::Allow.is_allow());
        assert!(!Decision::Allow.is_deny());
        assert!(Decision::Deny.is_deny());
        assert!(!Decision::Deny.is_allow());

        let allow_persist = Decision::AllowPersist {
            scope: PolicyScope::Session,
        };
        assert!(allow_persist.is_allow());
        assert!(!allow_persist.is_deny());

        let deny_persist = Decision::DenyPersist {
            scope: PolicyScope::User,
        };
        assert!(deny_persist.is_deny());
        assert!(!deny_persist.is_allow());
    }

    #[test]
    fn test_all_fs_operations_serialize() {
        let ops = [
            FsOperation::Open,
            FsOperation::Create,
            FsOperation::Delete,
            FsOperation::Rename,
            FsOperation::Metadata,
            FsOperation::Enumerate,
        ];
        for op in &ops {
            let json =
                serde_json::to_string(op).unwrap_or_else(|e| panic!("serialize failed: {e}"));
            let deserialized: FsOperation = serde_json::from_str(&json)
                .unwrap_or_else(|e| panic!("deserialize failed: {e}"));
            assert_eq!(*op, deserialized);
        }
    }

    #[test]
    fn test_all_policy_scopes_serialize() {
        let scopes = [
            PolicyScope::Session,
            PolicyScope::User,
            PolicyScope::Project,
            PolicyScope::Organization,
        ];
        for scope in &scopes {
            let json =
                serde_json::to_string(scope).unwrap_or_else(|e| panic!("serialize failed: {e}"));
            let deserialized: PolicyScope = serde_json::from_str(&json)
                .unwrap_or_else(|e| panic!("deserialize failed: {e}"));
            assert_eq!(*scope, deserialized);
        }
    }
}
