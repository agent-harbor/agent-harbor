// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Protocol definitions for communication between sandbox helper and supervisor.
//!
//! This module defines the message types used for bidirectional communication
//! between the sandboxed process (via the seccomp notification handler) and
//! the supervisor (which makes allow/deny decisions).
//!
//! ## Protocol Overview
//!
//! The supervisor protocol uses a request-response pattern:
//!
//! 1. The sandbox intercepts a filesystem syscall via seccomp notify
//! 2. It sends a `SupervisorRequest` containing:
//!    - A unique `request_id` for correlation
//!    - A `FilesystemRequest` with path, operation, and pid
//! 3. The supervisor evaluates the request against its policy
//! 4. It sends back a `SupervisorResponse` with:
//!    - The matching `request_id`
//!    - A `FilesystemResponse` with allow/deny and optional reason
//!
//! ## Message Correlation
//!
//! Each request is assigned a unique monotonically increasing ID. This allows
//! the client to match responses to their original requests, even if responses
//! arrive out of order (though this is unlikely with the current design).
//!
//! ## Timeout Handling
//!
//! Clients should implement timeouts when waiting for responses. If a response
//! is not received within the timeout period, the client should treat the
//! request as denied to avoid blocking the sandboxed process indefinitely.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

pub mod policy;
pub mod policy_manager;
pub mod resolver_control;
pub mod supervisor;
pub mod supervisor_service;

pub use resolver_control::ResolverControlMessage;

/// Global request ID counter for generating unique request IDs.
///
/// This counter is shared across all supervisor clients in the process.
/// Using `Relaxed` ordering is sufficient since we only need uniqueness,
/// not any particular ordering relationship with other memory operations.
static REQUEST_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generates a new unique request ID.
///
/// Request IDs are monotonically increasing u64 values starting from 1.
/// ID 0 is reserved and never returned.
///
/// # Thread Safety
///
/// This function is thread-safe and can be called concurrently from
/// multiple threads.
pub fn generate_request_id() -> u64 {
    REQUEST_ID_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Message types for helper-supervisor communication
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum Message {
    /// Filesystem access request
    #[serde(rename = "fs_request")]
    FilesystemRequest(FilesystemRequest),

    /// Response to filesystem access request
    #[serde(rename = "fs_response")]
    FilesystemResponse(FilesystemResponse),

    /// Audit log entry
    #[serde(rename = "audit")]
    Audit(AuditEntry),

    /// Escape request from sandbox to supervisor (M22)
    #[serde(rename = "escape_request")]
    EscapeRequest(EscapeRequest),

    /// Escape response from supervisor to sandbox (M22)
    #[serde(rename = "escape_response")]
    EscapeResponse(EscapeResponse),
}

/// Filesystem access request from sandbox
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilesystemRequest {
    pub path: String,
    pub operation: String,
    pub pid: u32,
}

/// Response to filesystem access request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilesystemResponse {
    pub allow: bool,
    pub reason: Option<String>,
}

/// Audit log entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub timestamp: u64,
    pub event: String,
    pub details: serde_json::Value,
}

// =============================================================================
// ESCAPE HATCH PROTOCOL (M22)
// =============================================================================
//
// The escape hatch allows a sandboxed process to request execution of a command
// outside the sandbox, mediated by the supervisor. This is necessary because
// NO_NEW_PRIVS (M18) blocks sudo and all setuid binaries inside the sandbox.
//
// The escape flow:
// 1. Sandboxed process sends an EscapeRequest to the supervisor
// 2. Supervisor authenticates the request (e.g., via PAM) -- future work
// 3. Supervisor runs the command outside the sandbox if approved
// 4. Supervisor returns an EscapeResponse with the outcome
//
// Every escape attempt is audited regardless of outcome.
//
// See: https://man7.org/linux/man-pages/man2/prctl.2.html (PR_SET_NO_NEW_PRIVS)

/// Request to escape the sandbox and execute a command on the host.
///
/// This message is sent by a sandboxed process to the supervisor when
/// it needs to perform a privileged operation that is blocked by
/// NO_NEW_PRIVS (e.g., `sudo apt install`, running a privileged debugger).
///
/// ## Security Model
///
/// - Every escape request requires interactive authentication (no passwordless escalation)
/// - The supervisor mediates all escape requests (runs outside the sandbox)
/// - All escape attempts are audited with full details
/// - The `command` field specifies what to run; an empty vec means "open a host shell"
///
/// ## Wire Format
///
/// ```json
/// {
///   "session_id": "abc123",
///   "requesting_pid": 1234,
///   "command": ["apt", "install", "vim"],
///   "timestamp": 1700000000
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EscapeRequest {
    /// Identifier for the sandbox session originating the request.
    pub session_id: String,
    /// PID of the process inside the sandbox that is requesting escape.
    pub requesting_pid: u32,
    /// Command to execute outside the sandbox. An empty vec means "open a host shell".
    pub command: Vec<String>,
    /// Unix timestamp (seconds since epoch) when the request was created.
    pub timestamp: u64,
}

/// Response to an escape request from the supervisor.
///
/// Indicates whether the escape was allowed and, if denied, the reason.
///
/// ## Wire Format
///
/// ```json
/// {
///   "allowed": false,
///   "reason": "Escape disabled by policy"
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EscapeResponse {
    /// Whether the escape request was approved.
    pub allowed: bool,
    /// Human-readable reason for the decision (typically set on denial).
    pub reason: Option<String>,
}

// =============================================================================
// SUPERVISOR REQUEST-RESPONSE PROTOCOL
// =============================================================================
//
// These types wrap the basic request/response types with correlation IDs
// to enable reliable bidirectional communication.

/// A filesystem access request wrapped with a unique correlation ID.
///
/// This envelope type is used in the supervisor protocol to enable
/// request-response correlation. The `request_id` allows the client
/// to match incoming responses with their original requests.
///
/// ## Wire Format
///
/// When serialized to JSON:
/// ```json
/// {
///   "request_id": 12345,
///   "payload": {
///     "path": "/etc/passwd",
///     "operation": "read",
///     "pid": 1234
///   }
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorRequest {
    /// Unique identifier for this request, used to correlate responses.
    pub request_id: u64,
    /// The actual filesystem request payload.
    pub payload: FilesystemRequest,
}

impl SupervisorRequest {
    /// Creates a new supervisor request with an auto-generated unique ID.
    pub fn new(payload: FilesystemRequest) -> Self {
        Self {
            request_id: generate_request_id(),
            payload,
        }
    }

    /// Creates a new supervisor request with a specific ID.
    ///
    /// This is primarily useful for testing or when implementing
    /// custom ID generation strategies.
    pub fn with_id(request_id: u64, payload: FilesystemRequest) -> Self {
        Self {
            request_id,
            payload,
        }
    }
}

/// A filesystem access response wrapped with the correlation ID.
///
/// This envelope type contains the response to a `SupervisorRequest`.
/// The `request_id` must match the original request's ID so the client
/// can correctly route the response.
///
/// ## Wire Format
///
/// When serialized to JSON:
/// ```json
/// {
///   "request_id": 12345,
///   "payload": {
///     "allow": true,
///     "reason": null
///   }
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorResponse {
    /// The ID of the request this response is for.
    pub request_id: u64,
    /// The actual response payload.
    pub payload: FilesystemResponse,
}

impl SupervisorResponse {
    /// Creates a new response for the given request ID.
    pub fn new(request_id: u64, payload: FilesystemResponse) -> Self {
        Self {
            request_id,
            payload,
        }
    }

    /// Creates an allow response for the given request ID.
    pub fn allow(request_id: u64) -> Self {
        Self {
            request_id,
            payload: FilesystemResponse {
                allow: true,
                reason: None,
            },
        }
    }

    /// Creates a deny response for the given request ID with an optional reason.
    pub fn deny(request_id: u64, reason: Option<String>) -> Self {
        Self {
            request_id,
            payload: FilesystemResponse {
                allow: false,
                reason,
            },
        }
    }
}

// =============================================================================
// ESCAPE REQUEST-RESPONSE PROTOCOL (M22)
// =============================================================================
//
// These types wrap escape requests/responses with correlation IDs,
// mirroring the SupervisorRequest/SupervisorResponse pattern for
// filesystem access. Escape requests use a separate channel to avoid
// breaking the existing filesystem protocol.

/// An escape request wrapped with a unique correlation ID.
///
/// This envelope type is used in the supervisor protocol to enable
/// request-response correlation for escape hatch requests. The
/// `request_id` allows the client to match responses to requests.
///
/// ## Wire Format
///
/// ```json
/// {
///   "request_id": 12345,
///   "payload": {
///     "session_id": "abc123",
///     "requesting_pid": 1234,
///     "command": ["apt", "install", "vim"],
///     "timestamp": 1700000000
///   }
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorEscapeRequest {
    /// Unique identifier for this request, used to correlate responses.
    pub request_id: u64,
    /// The actual escape request payload.
    pub payload: EscapeRequest,
}

impl SupervisorEscapeRequest {
    /// Creates a new escape request with an auto-generated unique ID.
    pub fn new(payload: EscapeRequest) -> Self {
        Self {
            request_id: generate_request_id(),
            payload,
        }
    }

    /// Creates a new escape request with a specific ID (useful for testing).
    pub fn with_id(request_id: u64, payload: EscapeRequest) -> Self {
        Self {
            request_id,
            payload,
        }
    }
}

/// An escape response wrapped with the correlation ID.
///
/// This envelope type contains the response to a `SupervisorEscapeRequest`.
/// The `request_id` must match the original request's ID.
///
/// ## Wire Format
///
/// ```json
/// {
///   "request_id": 12345,
///   "payload": {
///     "allowed": false,
///     "reason": "Escape disabled by policy"
///   }
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorEscapeResponse {
    /// The ID of the request this response is for.
    pub request_id: u64,
    /// The actual escape response payload.
    pub payload: EscapeResponse,
}

impl SupervisorEscapeResponse {
    /// Creates a new escape response for the given request ID.
    pub fn new(request_id: u64, payload: EscapeResponse) -> Self {
        Self {
            request_id,
            payload,
        }
    }

    /// Creates an "allowed" escape response for the given request ID.
    pub fn allow(request_id: u64) -> Self {
        Self {
            request_id,
            payload: EscapeResponse {
                allowed: true,
                reason: None,
            },
        }
    }

    /// Creates a "denied" escape response for the given request ID.
    pub fn deny(request_id: u64, reason: Option<String>) -> Self {
        Self {
            request_id,
            payload: EscapeResponse {
                allowed: false,
                reason,
            },
        }
    }
}

/// Default timeout for supervisor requests in milliseconds.
///
/// If a response is not received within this time, the request is
/// considered timed out and will be denied by default.
pub const DEFAULT_SUPERVISOR_TIMEOUT_MS: u64 = 30_000; // 30 seconds

#[cfg(test)]
mod tests {
    use super::*;

    // ==========================================================================
    // FilesystemRequest Tests
    // ==========================================================================

    /// Verifies that FilesystemRequest can be serialized to JSON with correct field names.
    #[test]
    fn test_filesystem_request_serialization() {
        let request = FilesystemRequest {
            path: "/etc/passwd".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let json = serde_json::to_string(&request).unwrap();

        // Verify the JSON contains expected fields
        assert!(
            json.contains(r#""path":"/etc/passwd""#),
            "JSON should contain path field"
        );
        assert!(
            json.contains(r#""operation":"read""#),
            "JSON should contain operation field"
        );
        assert!(
            json.contains(r#""pid":1234"#),
            "JSON should contain pid field"
        );
    }

    /// Verifies that FilesystemRequest can be deserialized from JSON.
    #[test]
    fn test_filesystem_request_deserialization() {
        let json = r#"{"path":"/home/user/file.txt","operation":"write","pid":5678}"#;

        let request: FilesystemRequest = serde_json::from_str(json).unwrap();

        assert_eq!(request.path, "/home/user/file.txt");
        assert_eq!(request.operation, "write");
        assert_eq!(request.pid, 5678);
    }

    /// Verifies that FilesystemRequest round-trips correctly through JSON.
    #[test]
    fn test_filesystem_request_roundtrip() {
        let original = FilesystemRequest {
            path: "/complex/path with spaces/file.txt".to_string(),
            operation: "execute".to_string(),
            pid: 99999,
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: FilesystemRequest = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.path, original.path);
        assert_eq!(deserialized.operation, original.operation);
        assert_eq!(deserialized.pid, original.pid);
    }

    /// Verifies that FilesystemRequest handles special characters in paths.
    #[test]
    fn test_filesystem_request_special_characters() {
        let request = FilesystemRequest {
            path: "/path/with\"quotes\"/and\\backslash/file.txt".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        let json = serde_json::to_string(&request).unwrap();
        let deserialized: FilesystemRequest = serde_json::from_str(&json).unwrap();

        assert_eq!(
            deserialized.path, request.path,
            "Special characters should be preserved"
        );
    }

    /// Verifies that FilesystemRequest deserialization fails on missing fields.
    #[test]
    fn test_filesystem_request_missing_field_fails() {
        let json_missing_path = r#"{"operation":"read","pid":1234}"#;
        let result: Result<FilesystemRequest, _> = serde_json::from_str(json_missing_path);
        assert!(result.is_err(), "Should fail when path is missing");

        let json_missing_operation = r#"{"path":"/test","pid":1234}"#;
        let result: Result<FilesystemRequest, _> = serde_json::from_str(json_missing_operation);
        assert!(result.is_err(), "Should fail when operation is missing");

        let json_missing_pid = r#"{"path":"/test","operation":"read"}"#;
        let result: Result<FilesystemRequest, _> = serde_json::from_str(json_missing_pid);
        assert!(result.is_err(), "Should fail when pid is missing");
    }

    // ==========================================================================
    // FilesystemResponse Tests
    // ==========================================================================

    /// Verifies that FilesystemResponse with allow=true serializes correctly.
    #[test]
    fn test_filesystem_response_allow_serialization() {
        let response = FilesystemResponse {
            allow: true,
            reason: None,
        };

        let json = serde_json::to_string(&response).unwrap();

        assert!(
            json.contains(r#""allow":true"#),
            "JSON should contain allow:true"
        );
        assert!(
            json.contains(r#""reason":null"#),
            "JSON should contain reason:null"
        );
    }

    /// Verifies that FilesystemResponse with allow=false and reason serializes correctly.
    #[test]
    fn test_filesystem_response_deny_serialization() {
        let response = FilesystemResponse {
            allow: false,
            reason: Some("Access denied by policy".to_string()),
        };

        let json = serde_json::to_string(&response).unwrap();

        assert!(
            json.contains(r#""allow":false"#),
            "JSON should contain allow:false"
        );
        assert!(
            json.contains(r#""reason":"Access denied by policy""#),
            "JSON should contain reason"
        );
    }

    /// Verifies that FilesystemResponse can be deserialized from JSON.
    #[test]
    fn test_filesystem_response_deserialization() {
        let json_allow = r#"{"allow":true,"reason":null}"#;
        let response: FilesystemResponse = serde_json::from_str(json_allow).unwrap();
        assert!(response.allow);
        assert!(response.reason.is_none());

        let json_deny = r#"{"allow":false,"reason":"Not permitted"}"#;
        let response: FilesystemResponse = serde_json::from_str(json_deny).unwrap();
        assert!(!response.allow);
        assert_eq!(response.reason, Some("Not permitted".to_string()));
    }

    /// Verifies that FilesystemResponse round-trips correctly.
    #[test]
    fn test_filesystem_response_roundtrip() {
        let original = FilesystemResponse {
            allow: false,
            reason: Some("Path not in allow list".to_string()),
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: FilesystemResponse = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.allow, original.allow);
        assert_eq!(deserialized.reason, original.reason);
    }

    // ==========================================================================
    // AuditEntry Tests
    // ==========================================================================

    /// Verifies that AuditEntry can be serialized with simple details.
    #[test]
    fn test_audit_entry_serialization_simple() {
        let entry = AuditEntry {
            timestamp: 1700000000,
            event: "fs_access".to_string(),
            details: serde_json::json!({"action": "denied"}),
        };

        let json = serde_json::to_string(&entry).unwrap();

        assert!(
            json.contains(r#""timestamp":1700000000"#),
            "JSON should contain timestamp"
        );
        assert!(
            json.contains(r#""event":"fs_access""#),
            "JSON should contain event"
        );
        assert!(
            json.contains(r#""details":"#),
            "JSON should contain details"
        );
    }

    /// Verifies that AuditEntry can handle complex nested details.
    #[test]
    fn test_audit_entry_complex_details() {
        let entry = AuditEntry {
            timestamp: 1700000000,
            event: "fs_access".to_string(),
            details: serde_json::json!({
                "path": "/etc/passwd",
                "operation": "open",
                "pid": 1234,
                "allowed": false,
                "flags": {
                    "read": true,
                    "write": false
                },
                "stats": [1, 2, 3]
            }),
        };

        let json = serde_json::to_string(&entry).unwrap();
        let deserialized: AuditEntry = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.timestamp, 1700000000);
        assert_eq!(deserialized.event, "fs_access");
        assert_eq!(deserialized.details["path"], "/etc/passwd");
        assert_eq!(deserialized.details["allowed"], false);
        assert_eq!(deserialized.details["flags"]["read"], true);
    }

    /// Verifies that AuditEntry can be deserialized from JSON.
    #[test]
    fn test_audit_entry_deserialization() {
        let json = r#"{"timestamp":1234567890,"event":"policy_update","details":{"old":"deny","new":"allow"}}"#;

        let entry: AuditEntry = serde_json::from_str(json).unwrap();

        assert_eq!(entry.timestamp, 1234567890);
        assert_eq!(entry.event, "policy_update");
        assert_eq!(entry.details["old"], "deny");
        assert_eq!(entry.details["new"], "allow");
    }

    /// Verifies that AuditEntry round-trips correctly.
    #[test]
    fn test_audit_entry_roundtrip() {
        let original = AuditEntry {
            timestamp: 9999999999,
            event: "sandbox_exit".to_string(),
            details: serde_json::json!({
                "exit_code": 0,
                "duration_secs": 123.45
            }),
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: AuditEntry = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.timestamp, original.timestamp);
        assert_eq!(deserialized.event, original.event);
        assert_eq!(deserialized.details["exit_code"], 0);
    }

    // ==========================================================================
    // Message Envelope Tests
    // ==========================================================================

    /// Verifies that Message variants can be serialized to JSON and deserialized back
    /// with all fields preserved correctly.
    #[test]
    fn test_message_filesystem_request_serialization() {
        let request = Message::FilesystemRequest(FilesystemRequest {
            path: "/etc/passwd".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        });

        let json = serde_json::to_string(&request).unwrap();

        // Verify the tagged enum format
        assert!(
            json.contains(r#""type":"fs_request""#),
            "JSON should contain type tag: {}",
            json
        );
        assert!(
            json.contains(r#""data":"#),
            "JSON should contain data field"
        );

        let deserialized: Message = serde_json::from_str(&json).unwrap();

        match deserialized {
            Message::FilesystemRequest(req) => {
                assert_eq!(req.path, "/etc/passwd");
                assert_eq!(req.operation, "read");
                assert_eq!(req.pid, 1234);
            }
            _ => panic!("Wrong message type"),
        }
    }

    /// Verifies that Message::FilesystemResponse serializes with correct tag.
    #[test]
    fn test_message_filesystem_response_serialization() {
        let response = Message::FilesystemResponse(FilesystemResponse {
            allow: true,
            reason: None,
        });

        let json = serde_json::to_string(&response).unwrap();

        assert!(
            json.contains(r#""type":"fs_response""#),
            "JSON should contain type:fs_response tag: {}",
            json
        );

        let deserialized: Message = serde_json::from_str(&json).unwrap();

        match deserialized {
            Message::FilesystemResponse(resp) => {
                assert!(resp.allow);
                assert!(resp.reason.is_none());
            }
            _ => panic!("Wrong message type"),
        }
    }

    /// Verifies that Message::Audit serializes with correct tag.
    #[test]
    fn test_message_audit_serialization() {
        let audit = Message::Audit(AuditEntry {
            timestamp: 1700000000,
            event: "test".to_string(),
            details: serde_json::json!({"key": "value"}),
        });

        let json = serde_json::to_string(&audit).unwrap();

        assert!(
            json.contains(r#""type":"audit""#),
            "JSON should contain type:audit tag: {}",
            json
        );

        let deserialized: Message = serde_json::from_str(&json).unwrap();

        match deserialized {
            Message::Audit(entry) => {
                assert_eq!(entry.timestamp, 1700000000);
                assert_eq!(entry.event, "test");
            }
            _ => panic!("Wrong message type"),
        }
    }

    /// Verifies that unknown message types fail to deserialize.
    #[test]
    fn test_message_unknown_type_fails() {
        let json = r#"{"type":"unknown_type","data":{"foo":"bar"}}"#;

        let result: Result<Message, _> = serde_json::from_str(json);
        assert!(
            result.is_err(),
            "Unknown message type should fail to deserialize"
        );
    }

    /// Verifies that malformed JSON fails to parse.
    #[test]
    fn test_message_malformed_json_fails() {
        let malformed_cases = [
            r#"{"type":"fs_request""#,                      // Missing closing brace
            r#"{"type":"fs_request",}"#,                    // Trailing comma
            r#"not json at all"#,                           // Not JSON
            r#"{"type":"fs_request","data":{"path":123}}"#, // Wrong type for path
        ];

        for json in malformed_cases {
            let result: Result<Message, _> = serde_json::from_str(json);
            assert!(
                result.is_err(),
                "Malformed JSON should fail to parse: {}",
                json
            );
        }
    }

    /// Verifies that pretty-printed JSON parses correctly.
    #[test]
    fn test_message_pretty_json() {
        let request = Message::FilesystemRequest(FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        });

        let pretty_json = serde_json::to_string_pretty(&request).unwrap();

        // Pretty JSON should have newlines
        assert!(
            pretty_json.contains('\n'),
            "Pretty JSON should have newlines"
        );

        // Should still parse correctly
        let deserialized: Message = serde_json::from_str(&pretty_json).unwrap();
        match deserialized {
            Message::FilesystemRequest(req) => {
                assert_eq!(req.path, "/test");
            }
            _ => panic!("Wrong message type"),
        }
    }

    /// Verifies that Clone implementation works for all types.
    #[test]
    fn test_types_are_cloneable() {
        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };
        let cloned_request = request.clone();
        assert_eq!(cloned_request.path, request.path);

        let response = FilesystemResponse {
            allow: true,
            reason: Some("test".to_string()),
        };
        let cloned_response = response.clone();
        assert_eq!(cloned_response.allow, response.allow);

        let audit = AuditEntry {
            timestamp: 1,
            event: "test".to_string(),
            details: serde_json::json!({}),
        };
        let cloned_audit = audit.clone();
        assert_eq!(cloned_audit.timestamp, audit.timestamp);

        let message = Message::FilesystemRequest(request);
        let cloned_message = message.clone();
        match (message, cloned_message) {
            (Message::FilesystemRequest(a), Message::FilesystemRequest(b)) => {
                assert_eq!(a.path, b.path);
            }
            _ => panic!("Clone should preserve message type"),
        }
    }

    /// Verifies that Debug implementation works for all types.
    #[test]
    fn test_types_are_debuggable() {
        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };
        let debug_str = format!("{:?}", request);
        assert!(debug_str.contains("FilesystemRequest"));
        assert!(debug_str.contains("/test"));

        let response = FilesystemResponse {
            allow: true,
            reason: None,
        };
        let debug_str = format!("{:?}", response);
        assert!(debug_str.contains("FilesystemResponse"));

        let audit = AuditEntry {
            timestamp: 1,
            event: "test".to_string(),
            details: serde_json::json!({}),
        };
        let debug_str = format!("{:?}", audit);
        assert!(debug_str.contains("AuditEntry"));

        let message = Message::Audit(audit);
        let debug_str = format!("{:?}", message);
        assert!(debug_str.contains("Audit"));
    }

    // ==========================================================================
    // SupervisorRequest Tests
    // ==========================================================================

    /// Verifies that generate_request_id returns unique, monotonically increasing IDs.
    #[test]
    fn test_generate_request_id_uniqueness() {
        let id1 = generate_request_id();
        let id2 = generate_request_id();
        let id3 = generate_request_id();

        assert!(id1 > 0, "Request ID should be non-zero");
        assert!(id2 > id1, "Request IDs should be monotonically increasing");
        assert!(id3 > id2, "Request IDs should be monotonically increasing");
    }

    /// Verifies that SupervisorRequest::new generates a unique ID automatically.
    #[test]
    fn test_supervisor_request_new_generates_id() {
        let payload = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let request1 = SupervisorRequest::new(payload.clone());
        let request2 = SupervisorRequest::new(payload.clone());

        assert!(request1.request_id > 0, "Request ID should be non-zero");
        assert_ne!(
            request1.request_id, request2.request_id,
            "Each request should have a unique ID"
        );
        assert_eq!(request1.payload.path, "/test");
    }

    /// Verifies that SupervisorRequest::with_id uses the provided ID.
    #[test]
    fn test_supervisor_request_with_id() {
        let payload = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let request = SupervisorRequest::with_id(42, payload);

        assert_eq!(
            request.request_id, 42,
            "Request ID should be the provided value"
        );
        assert_eq!(request.payload.path, "/test");
    }

    /// Verifies SupervisorRequest serialization.
    #[test]
    fn test_supervisor_request_serialization() {
        let request = SupervisorRequest::with_id(
            12345,
            FilesystemRequest {
                path: "/etc/passwd".to_string(),
                operation: "read".to_string(),
                pid: 1234,
            },
        );

        let json = serde_json::to_string(&request).unwrap();

        assert!(
            json.contains(r#""request_id":12345"#),
            "JSON should contain request_id: {}",
            json
        );
        assert!(
            json.contains(r#""payload":"#),
            "JSON should contain payload: {}",
            json
        );
        assert!(
            json.contains(r#""/etc/passwd""#),
            "JSON should contain path: {}",
            json
        );
    }

    /// Verifies SupervisorRequest deserialization.
    #[test]
    fn test_supervisor_request_deserialization() {
        let json = r#"{"request_id":99999,"payload":{"path":"/home/user/file.txt","operation":"write","pid":5678}}"#;

        let request: SupervisorRequest = serde_json::from_str(json).unwrap();

        assert_eq!(request.request_id, 99999);
        assert_eq!(request.payload.path, "/home/user/file.txt");
        assert_eq!(request.payload.operation, "write");
        assert_eq!(request.payload.pid, 5678);
    }

    /// Verifies SupervisorRequest round-trips correctly.
    #[test]
    fn test_supervisor_request_roundtrip() {
        let original = SupervisorRequest::with_id(
            999,
            FilesystemRequest {
                path: "/path/with spaces/file.txt".to_string(),
                operation: "execute".to_string(),
                pid: 1,
            },
        );

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: SupervisorRequest = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.request_id, original.request_id);
        assert_eq!(deserialized.payload.path, original.payload.path);
        assert_eq!(deserialized.payload.operation, original.payload.operation);
        assert_eq!(deserialized.payload.pid, original.payload.pid);
    }

    // ==========================================================================
    // SupervisorResponse Tests
    // ==========================================================================

    /// Verifies SupervisorResponse::new creates a response with the given payload.
    #[test]
    fn test_supervisor_response_new() {
        let payload = FilesystemResponse {
            allow: true,
            reason: Some("Allowed by policy".to_string()),
        };

        let response = SupervisorResponse::new(42, payload);

        assert_eq!(response.request_id, 42);
        assert!(response.payload.allow);
        assert_eq!(
            response.payload.reason,
            Some("Allowed by policy".to_string())
        );
    }

    /// Verifies SupervisorResponse::allow creates an allow response.
    #[test]
    fn test_supervisor_response_allow() {
        let response = SupervisorResponse::allow(123);

        assert_eq!(response.request_id, 123);
        assert!(response.payload.allow);
        assert!(response.payload.reason.is_none());
    }

    /// Verifies SupervisorResponse::deny creates a deny response.
    #[test]
    fn test_supervisor_response_deny() {
        let response = SupervisorResponse::deny(456, Some("Not in allow list".to_string()));

        assert_eq!(response.request_id, 456);
        assert!(!response.payload.allow);
        assert_eq!(
            response.payload.reason,
            Some("Not in allow list".to_string())
        );
    }

    /// Verifies SupervisorResponse::deny with no reason.
    #[test]
    fn test_supervisor_response_deny_no_reason() {
        let response = SupervisorResponse::deny(789, None);

        assert_eq!(response.request_id, 789);
        assert!(!response.payload.allow);
        assert!(response.payload.reason.is_none());
    }

    /// Verifies SupervisorResponse serialization.
    #[test]
    fn test_supervisor_response_serialization() {
        let response = SupervisorResponse::deny(12345, Some("Access denied".to_string()));

        let json = serde_json::to_string(&response).unwrap();

        assert!(
            json.contains(r#""request_id":12345"#),
            "JSON should contain request_id: {}",
            json
        );
        assert!(
            json.contains(r#""allow":false"#),
            "JSON should contain allow:false: {}",
            json
        );
        assert!(
            json.contains(r#""reason":"Access denied""#),
            "JSON should contain reason: {}",
            json
        );
    }

    /// Verifies SupervisorResponse deserialization.
    #[test]
    fn test_supervisor_response_deserialization() {
        let json = r#"{"request_id":99999,"payload":{"allow":true,"reason":null}}"#;

        let response: SupervisorResponse = serde_json::from_str(json).unwrap();

        assert_eq!(response.request_id, 99999);
        assert!(response.payload.allow);
        assert!(response.payload.reason.is_none());
    }

    /// Verifies SupervisorResponse round-trips correctly.
    #[test]
    fn test_supervisor_response_roundtrip() {
        let original = SupervisorResponse::deny(888, Some("Policy violation".to_string()));

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: SupervisorResponse = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.request_id, original.request_id);
        assert_eq!(deserialized.payload.allow, original.payload.allow);
        assert_eq!(deserialized.payload.reason, original.payload.reason);
    }

    /// Verifies SupervisorRequest and SupervisorResponse are cloneable.
    #[test]
    fn test_supervisor_types_are_cloneable() {
        let request = SupervisorRequest::with_id(
            1,
            FilesystemRequest {
                path: "/test".to_string(),
                operation: "read".to_string(),
                pid: 1,
            },
        );
        let cloned_request = request.clone();
        assert_eq!(cloned_request.request_id, request.request_id);
        assert_eq!(cloned_request.payload.path, request.payload.path);

        let response = SupervisorResponse::allow(2);
        let cloned_response = response.clone();
        assert_eq!(cloned_response.request_id, response.request_id);
        assert_eq!(cloned_response.payload.allow, response.payload.allow);
    }

    /// Verifies the default timeout constant is reasonable.
    #[test]
    fn test_default_supervisor_timeout() {
        // Should be at least 1 second and at most 5 minutes.
        // Use const blocks since these are compile-time constant checks.
        const { assert!(DEFAULT_SUPERVISOR_TIMEOUT_MS >= 1000) };
        const { assert!(DEFAULT_SUPERVISOR_TIMEOUT_MS <= 300_000) };
    }

    // ==========================================================================
    // EscapeRequest Tests (M22)
    // ==========================================================================

    /// Verifies that EscapeRequest can be serialized to JSON with correct field names.
    #[test]
    fn test_escape_request_serialization() {
        let request = EscapeRequest {
            session_id: "sess-abc123".to_string(),
            requesting_pid: 42,
            command: vec!["apt".to_string(), "install".to_string(), "vim".to_string()],
            timestamp: 1700000000,
        };

        let json = serde_json::to_string(&request).unwrap();

        assert!(
            json.contains(r#""session_id":"sess-abc123""#),
            "JSON should contain session_id field: {}",
            json
        );
        assert!(
            json.contains(r#""requesting_pid":42"#),
            "JSON should contain requesting_pid field: {}",
            json
        );
        assert!(
            json.contains(r#""command":["apt","install","vim"]"#),
            "JSON should contain command field: {}",
            json
        );
        assert!(
            json.contains(r#""timestamp":1700000000"#),
            "JSON should contain timestamp field: {}",
            json
        );
    }

    /// Verifies that EscapeRequest can be deserialized from JSON.
    #[test]
    fn test_escape_request_deserialization() {
        let json =
            r#"{"session_id":"s1","requesting_pid":99,"command":["sudo","ls"],"timestamp":12345}"#;

        let request: EscapeRequest = serde_json::from_str(json).unwrap();

        assert_eq!(request.session_id, "s1");
        assert_eq!(request.requesting_pid, 99);
        assert_eq!(request.command, vec!["sudo", "ls"]);
        assert_eq!(request.timestamp, 12345);
    }

    /// Verifies that EscapeRequest round-trips correctly through JSON,
    /// including the edge case of an empty command (meaning "open host shell").
    #[test]
    fn test_escape_request_roundtrip() {
        let original = EscapeRequest {
            session_id: "session-with-spaces and special chars!".to_string(),
            requesting_pid: 1,
            command: vec![], // Empty = open host shell
            timestamp: 9999999999,
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: EscapeRequest = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.session_id, original.session_id);
        assert_eq!(deserialized.requesting_pid, original.requesting_pid);
        assert!(
            deserialized.command.is_empty(),
            "Empty command should be preserved"
        );
        assert_eq!(deserialized.timestamp, original.timestamp);
    }

    /// Verifies that EscapeRequest deserialization fails on missing fields.
    #[test]
    fn test_escape_request_missing_field_fails() {
        // Missing session_id
        let json = r#"{"requesting_pid":1,"command":[],"timestamp":0}"#;
        assert!(
            serde_json::from_str::<EscapeRequest>(json).is_err(),
            "Should fail when session_id is missing"
        );

        // Missing requesting_pid
        let json = r#"{"session_id":"s","command":[],"timestamp":0}"#;
        assert!(
            serde_json::from_str::<EscapeRequest>(json).is_err(),
            "Should fail when requesting_pid is missing"
        );

        // Missing command
        let json = r#"{"session_id":"s","requesting_pid":1,"timestamp":0}"#;
        assert!(
            serde_json::from_str::<EscapeRequest>(json).is_err(),
            "Should fail when command is missing"
        );

        // Missing timestamp
        let json = r#"{"session_id":"s","requesting_pid":1,"command":[]}"#;
        assert!(
            serde_json::from_str::<EscapeRequest>(json).is_err(),
            "Should fail when timestamp is missing"
        );
    }

    // ==========================================================================
    // EscapeResponse Tests (M22)
    // ==========================================================================

    /// Verifies that EscapeResponse with allowed=true serializes correctly.
    #[test]
    fn test_escape_response_allow_serialization() {
        let response = EscapeResponse {
            allowed: true,
            reason: None,
        };

        let json = serde_json::to_string(&response).unwrap();

        assert!(
            json.contains(r#""allowed":true"#),
            "JSON should contain allowed:true: {}",
            json
        );
        assert!(
            json.contains(r#""reason":null"#),
            "JSON should contain reason:null: {}",
            json
        );
    }

    /// Verifies that EscapeResponse with allowed=false and reason serializes correctly.
    #[test]
    fn test_escape_response_deny_serialization() {
        let response = EscapeResponse {
            allowed: false,
            reason: Some("Escape disabled by policy".to_string()),
        };

        let json = serde_json::to_string(&response).unwrap();

        assert!(
            json.contains(r#""allowed":false"#),
            "JSON should contain allowed:false: {}",
            json
        );
        assert!(
            json.contains(r#""reason":"Escape disabled by policy""#),
            "JSON should contain reason: {}",
            json
        );
    }

    /// Verifies that EscapeResponse round-trips correctly through JSON.
    #[test]
    fn test_escape_response_roundtrip() {
        let original = EscapeResponse {
            allowed: false,
            reason: Some("Authentication failed".to_string()),
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: EscapeResponse = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.allowed, original.allowed);
        assert_eq!(deserialized.reason, original.reason);
    }

    // ==========================================================================
    // EscapeRequest/Response Message Envelope Tests (M22)
    // ==========================================================================

    /// Verifies that Message::EscapeRequest serializes with the correct tagged enum format.
    #[test]
    fn test_escape_request_message_envelope() {
        let escape_req = Message::EscapeRequest(EscapeRequest {
            session_id: "test-session".to_string(),
            requesting_pid: 1234,
            command: vec!["whoami".to_string()],
            timestamp: 1700000000,
        });

        let json = serde_json::to_string(&escape_req).unwrap();

        assert!(
            json.contains(r#""type":"escape_request""#),
            "JSON should contain type tag: {}",
            json
        );
        assert!(
            json.contains(r#""data":"#),
            "JSON should contain data field: {}",
            json
        );

        // Verify round-trip
        let deserialized: Message = serde_json::from_str(&json).unwrap();
        match deserialized {
            Message::EscapeRequest(req) => {
                assert_eq!(req.session_id, "test-session");
                assert_eq!(req.requesting_pid, 1234);
                assert_eq!(req.command, vec!["whoami"]);
                assert_eq!(req.timestamp, 1700000000);
            }
            _ => panic!("Expected EscapeRequest variant"),
        }
    }

    /// Verifies that Message::EscapeResponse serializes with the correct tagged enum format.
    #[test]
    fn test_escape_response_message_envelope() {
        let escape_resp = Message::EscapeResponse(EscapeResponse {
            allowed: false,
            reason: Some("Denied by supervisor".to_string()),
        });

        let json = serde_json::to_string(&escape_resp).unwrap();

        assert!(
            json.contains(r#""type":"escape_response""#),
            "JSON should contain type tag: {}",
            json
        );

        // Verify round-trip
        let deserialized: Message = serde_json::from_str(&json).unwrap();
        match deserialized {
            Message::EscapeResponse(resp) => {
                assert!(!resp.allowed);
                assert_eq!(resp.reason, Some("Denied by supervisor".to_string()));
            }
            _ => panic!("Expected EscapeResponse variant"),
        }
    }

    // ==========================================================================
    // SupervisorEscapeRequest/Response Tests (M22)
    // ==========================================================================

    /// Verifies that SupervisorEscapeRequest::new generates a unique ID automatically.
    #[test]
    fn test_supervisor_escape_request_new_generates_id() {
        let payload = EscapeRequest {
            session_id: "test".to_string(),
            requesting_pid: 1,
            command: vec![],
            timestamp: 0,
        };

        let req1 = SupervisorEscapeRequest::new(payload.clone());
        let req2 = SupervisorEscapeRequest::new(payload.clone());

        assert!(req1.request_id > 0, "Request ID should be non-zero");
        assert_ne!(
            req1.request_id, req2.request_id,
            "Each request should have a unique ID"
        );
    }

    /// Verifies that SupervisorEscapeRequest::with_id uses the provided ID.
    #[test]
    fn test_supervisor_escape_request_with_id() {
        let payload = EscapeRequest {
            session_id: "test".to_string(),
            requesting_pid: 1,
            command: vec!["ls".to_string()],
            timestamp: 42,
        };

        let request = SupervisorEscapeRequest::with_id(999, payload);
        assert_eq!(request.request_id, 999);
        assert_eq!(request.payload.session_id, "test");
    }

    /// Verifies SupervisorEscapeRequest serialization round-trip.
    #[test]
    fn test_supervisor_escape_request_roundtrip() {
        let original = SupervisorEscapeRequest::with_id(
            555,
            EscapeRequest {
                session_id: "sess-1".to_string(),
                requesting_pid: 42,
                command: vec!["apt".to_string(), "update".to_string()],
                timestamp: 1700000000,
            },
        );

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: SupervisorEscapeRequest = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.request_id, original.request_id);
        assert_eq!(deserialized.payload.session_id, original.payload.session_id);
        assert_eq!(
            deserialized.payload.requesting_pid,
            original.payload.requesting_pid
        );
        assert_eq!(deserialized.payload.command, original.payload.command);
        assert_eq!(deserialized.payload.timestamp, original.payload.timestamp);
    }

    /// Verifies SupervisorEscapeResponse helper constructors.
    #[test]
    fn test_supervisor_escape_response_constructors() {
        let allow = SupervisorEscapeResponse::allow(100);
        assert_eq!(allow.request_id, 100);
        assert!(allow.payload.allowed);
        assert!(allow.payload.reason.is_none());

        let deny = SupervisorEscapeResponse::deny(200, Some("Not authorized".to_string()));
        assert_eq!(deny.request_id, 200);
        assert!(!deny.payload.allowed);
        assert_eq!(deny.payload.reason, Some("Not authorized".to_string()));

        let deny_no_reason = SupervisorEscapeResponse::deny(300, None);
        assert_eq!(deny_no_reason.request_id, 300);
        assert!(!deny_no_reason.payload.allowed);
        assert!(deny_no_reason.payload.reason.is_none());
    }

    /// Verifies SupervisorEscapeResponse serialization round-trip.
    #[test]
    fn test_supervisor_escape_response_roundtrip() {
        let original = SupervisorEscapeResponse::deny(777, Some("Policy violation".to_string()));

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: SupervisorEscapeResponse = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.request_id, original.request_id);
        assert_eq!(deserialized.payload.allowed, original.payload.allowed);
        assert_eq!(deserialized.payload.reason, original.payload.reason);
    }

    /// Verifies that all escape types implement Clone and Debug correctly.
    #[test]
    fn test_escape_types_are_cloneable_and_debuggable() {
        let request = EscapeRequest {
            session_id: "test".to_string(),
            requesting_pid: 1,
            command: vec!["echo".to_string()],
            timestamp: 0,
        };
        let cloned = request.clone();
        assert_eq!(cloned.session_id, request.session_id);
        let debug = format!("{:?}", request);
        assert!(debug.contains("EscapeRequest"));

        let response = EscapeResponse {
            allowed: true,
            reason: None,
        };
        let cloned = response.clone();
        assert_eq!(cloned.allowed, response.allowed);
        let debug = format!("{:?}", response);
        assert!(debug.contains("EscapeResponse"));

        let sup_req = SupervisorEscapeRequest::with_id(1, request);
        let cloned = sup_req.clone();
        assert_eq!(cloned.request_id, sup_req.request_id);

        let sup_resp = SupervisorEscapeResponse::allow(1);
        let cloned = sup_resp.clone();
        assert_eq!(cloned.request_id, sup_resp.request_id);
    }
}
