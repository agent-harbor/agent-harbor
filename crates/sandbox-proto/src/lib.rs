// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Protocol definitions for communication between sandbox helper and supervisor.

use serde::{Deserialize, Serialize};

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
}
