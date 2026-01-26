// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSZ-based notification protocol types for expected events.
//!
//! This module defines the binary protocol used to notify listeners (like the
//! snapshot daemon) about expected events extracted from LLM responses. The
//! protocol uses SSZ (Simple Serialize) encoding for efficiency and type safety.
//!
//! # Protocol Overview
//!
//! The LLM API proxy sends `ExpectedEventRequest` messages when it extracts
//! tool_use blocks from LLM responses. Listeners acknowledge receipt with
//! `ExpectedEventResponse` messages.
//!
//! ## Message Flow
//!
//! ```text
//! LLM API Proxy                          Snapshot Daemon
//!      |                                       |
//!      |--- ExpectedEventRequest::Event -->    |  (tool_use extracted)
//!      |<-- ExpectedEventResponse::Ack ----    |
//!      |                                       |
//!      |--- ExpectedEventRequest::Event -->    |  (another tool_use)
//!      |<-- ExpectedEventResponse::Ack ----    |
//!      |                                       |
//!      |--- ExpectedEventRequest::SessionEnd ->|  (LLM response complete)
//!      |<-- ExpectedEventResponse::Ack ----    |
//! ```
//!
//! # SSZ Type Constraints
//!
//! SSZ has specific requirements that affect our type definitions:
//! - Strings must be represented as `Vec<u8>`
//! - Timestamps use nanoseconds as `u64`
//! - Enums use union encoding with variant selector byte
//!
//! # Example
//!
//! ```rust
//! use llm_api_proxy::notification_socket::{ExpectedEventRequest, ExpectedEventData};
//! use ssz::Encode;
//!
//! let event_data = ExpectedEventData {
//!     session_id: b"session-123".to_vec(),
//!     event_index: 0,
//!     tool_name: b"read_file".to_vec(),
//!     tool_use_id: b"toolu_abc123".to_vec(),
//!     signature_type: 0, // FilePath
//!     signature_value: b"src/main.rs".to_vec(),
//!     may_modify_fs: false,
//!     source_format: 1, // Anthropic
//!     received_at_ns: 1234567890_000_000_000,
//! };
//!
//! let request = ExpectedEventRequest::Event(event_data);
//! let encoded = request.as_ssz_bytes();
//! ```

use ssz_derive::{Decode, Encode};

/// Expected event notification sent from proxy to listeners.
///
/// This is the top-level message type sent over the notification socket.
/// Each variant represents a different type of notification.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventRequest {
    /// A new expected event was extracted from an LLM response.
    Event(ExpectedEventData),
    /// The LLM response is complete (session/turn ended).
    ///
    /// The payload is the session_id as bytes.
    SessionEnd(Vec<u8>),
}

/// Data for an expected event notification.
///
/// This structure contains all the information needed for listeners to
/// understand what tool execution is expected and whether it may modify
/// the filesystem.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ExpectedEventData {
    /// Session identifier (UTF-8 encoded)
    pub session_id: Vec<u8>,
    /// Sequential index in the expected event timeline
    pub event_index: u32,
    /// Tool name (UTF-8 encoded, e.g., "read_file", "bash")
    pub tool_name: Vec<u8>,
    /// Tool use ID from the LLM response (UTF-8 encoded)
    ///
    /// For Anthropic: "toolu_..." prefix
    /// For OpenAI: "call_..." prefix
    pub tool_use_id: Vec<u8>,
    /// Type of signature for matching
    ///
    /// - 0: FilePath - `signature_value` contains the file path
    /// - 1: CommandPrefix - `signature_value` contains the command prefix
    /// - 2: ArgsHash - `signature_value` contains the hex hash
    pub signature_type: u8,
    /// Signature value (interpretation depends on signature_type)
    pub signature_value: Vec<u8>,
    /// Whether this tool may modify the filesystem
    ///
    /// When true, listeners should prepare for filesystem changes
    /// (e.g., take a pre-execution snapshot).
    pub may_modify_fs: bool,
    /// Source format of the LLM response
    ///
    /// - 0: OpenAI
    /// - 1: Anthropic
    pub source_format: u8,
    /// When the LLM response was received (nanoseconds since Unix epoch)
    pub received_at_ns: u64,
}

/// Response from listeners acknowledging expected event notifications.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventResponse {
    /// Acknowledgement of a received event.
    ///
    /// The payload is the event_index that was acknowledged.
    Ack(u32),
    /// Error response indicating a problem processing the event.
    ///
    /// The payload is the error message (UTF-8 encoded).
    Error(Vec<u8>),
}

/// Signature type constants for `ExpectedEventData::signature_type`.
pub mod signature_types {
    /// Signature is a file path (for file operations like read_file, write_file)
    pub const FILE_PATH: u8 = 0;
    /// Signature is a command prefix (for shell commands like bash)
    pub const COMMAND_PREFIX: u8 = 1;
    /// Signature is a hash of the full arguments (fallback)
    pub const ARGS_HASH: u8 = 2;
}

/// Source format constants for `ExpectedEventData::source_format`.
pub mod source_formats {
    /// OpenAI API format
    pub const OPENAI: u8 = 0;
    /// Anthropic API format
    pub const ANTHROPIC: u8 = 1;
}

impl ExpectedEventData {
    /// Create a new ExpectedEventData from an ExpectedEvent.
    ///
    /// This is a convenience method for converting from the higher-level
    /// `ah_core::expected_events::ExpectedEvent` type.
    pub fn from_expected_event(
        event: &ah_core::expected_events::ExpectedEvent,
        session_id: &str,
    ) -> Self {
        use ah_core::expected_events::{ApiFormat, ToolArgsSignature};

        let (signature_type, signature_value) = match &event.signature {
            ToolArgsSignature::FilePath(path) => (
                signature_types::FILE_PATH,
                path.to_string_lossy().into_owned().into_bytes(),
            ),
            ToolArgsSignature::CommandPrefix(prefix) => {
                (signature_types::COMMAND_PREFIX, prefix.as_bytes().to_vec())
            }
            ToolArgsSignature::ArgsHash(hash) => {
                (signature_types::ARGS_HASH, hash.as_bytes().to_vec())
            }
        };

        let source_format = match event.source_format {
            ApiFormat::OpenAi => source_formats::OPENAI,
            ApiFormat::Anthropic => source_formats::ANTHROPIC,
        };

        Self {
            session_id: session_id.as_bytes().to_vec(),
            event_index: event.index as u32,
            tool_name: event.tool_name.as_bytes().to_vec(),
            tool_use_id: event.id.as_bytes().to_vec(),
            signature_type,
            signature_value,
            may_modify_fs: event.may_modify_fs,
            source_format,
            received_at_ns: event.received_at.timestamp_nanos_opt().unwrap_or(0) as u64,
        }
    }

    /// Get the session ID as a string.
    pub fn session_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.session_id)
    }

    /// Get the tool name as a string.
    pub fn tool_name_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.tool_name)
    }

    /// Get the tool use ID as a string.
    pub fn tool_use_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.tool_use_id)
    }

    /// Get the signature value as a string.
    pub fn signature_value_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.signature_value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssz::{Decode, Encode};

    /// Test SSZ encoding and decoding of ExpectedEventData.
    #[test]
    fn test_notification_socket_ssz_roundtrip() {
        let event_data = ExpectedEventData {
            session_id: b"test-session-123".to_vec(),
            event_index: 42,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_abc123xyz".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"src/main.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 1_706_300_000_000_000_000,
        };

        // Encode
        let encoded = event_data.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventData::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventData");

        assert_eq!(decoded, event_data);
        assert_eq!(decoded.session_id_str().unwrap(), "test-session-123");
        assert_eq!(decoded.tool_name_str().unwrap(), "read_file");
        assert_eq!(decoded.tool_use_id_str().unwrap(), "toolu_abc123xyz");
        assert_eq!(decoded.signature_value_str().unwrap(), "src/main.rs");
    }

    /// Test SSZ roundtrip for ExpectedEventRequest::Event variant.
    #[test]
    fn test_expected_event_request_event_roundtrip() {
        let event_data = ExpectedEventData {
            session_id: b"session-456".to_vec(),
            event_index: 0,
            tool_name: b"bash".to_vec(),
            tool_use_id: b"call_xyz789".to_vec(),
            signature_type: signature_types::COMMAND_PREFIX,
            signature_value: b"cargo".to_vec(),
            may_modify_fs: true,
            source_format: source_formats::OPENAI,
            received_at_ns: 1_706_300_000_000_000_000,
        };

        let request = ExpectedEventRequest::Event(event_data);

        // Encode
        let encoded = request.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventRequest");

        assert_eq!(decoded, request);

        // Verify variant contents
        match decoded {
            ExpectedEventRequest::Event(data) => {
                assert_eq!(data.tool_name_str().unwrap(), "bash");
                assert!(data.may_modify_fs);
            }
            _ => panic!("Expected Event variant"),
        }
    }

    /// Test SSZ roundtrip for ExpectedEventRequest::SessionEnd variant.
    #[test]
    fn test_expected_event_request_session_end_roundtrip() {
        let request = ExpectedEventRequest::SessionEnd(b"session-789".to_vec());

        // Encode
        let encoded = request.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventRequest");

        assert_eq!(decoded, request);

        // Verify variant contents
        match decoded {
            ExpectedEventRequest::SessionEnd(session_id) => {
                assert_eq!(std::str::from_utf8(&session_id).unwrap(), "session-789");
            }
            _ => panic!("Expected SessionEnd variant"),
        }
    }

    /// Test SSZ roundtrip for ExpectedEventResponse::Ack variant.
    #[test]
    fn test_expected_event_response_ack_roundtrip() {
        let response = ExpectedEventResponse::Ack(42);

        // Encode
        let encoded = response.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventResponse");

        assert_eq!(decoded, response);

        match decoded {
            ExpectedEventResponse::Ack(idx) => assert_eq!(idx, 42),
            _ => panic!("Expected Ack variant"),
        }
    }

    /// Test SSZ roundtrip for ExpectedEventResponse::Error variant.
    #[test]
    fn test_expected_event_response_error_roundtrip() {
        let response = ExpectedEventResponse::Error(b"Something went wrong".to_vec());

        // Encode
        let encoded = response.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventResponse");

        assert_eq!(decoded, response);

        match decoded {
            ExpectedEventResponse::Error(msg) => {
                assert_eq!(std::str::from_utf8(&msg).unwrap(), "Something went wrong");
            }
            _ => panic!("Expected Error variant"),
        }
    }

    /// Test conversion from ExpectedEvent to ExpectedEventData.
    #[test]
    fn test_from_expected_event() {
        use ah_core::expected_events::{ApiFormat, ExpectedEvent};

        let event = ExpectedEvent::new(
            "toolu_test123".to_string(),
            5,
            "write_file".to_string(),
            serde_json::json!({"path": "/tmp/test.txt", "content": "hello"}),
            ApiFormat::Anthropic,
        );

        let data = ExpectedEventData::from_expected_event(&event, "my-session");

        assert_eq!(data.session_id_str().unwrap(), "my-session");
        assert_eq!(data.event_index, 5);
        assert_eq!(data.tool_name_str().unwrap(), "write_file");
        assert_eq!(data.tool_use_id_str().unwrap(), "toolu_test123");
        assert_eq!(data.signature_type, signature_types::FILE_PATH);
        assert_eq!(data.signature_value_str().unwrap(), "/tmp/test.txt");
        assert!(data.may_modify_fs);
        assert_eq!(data.source_format, source_formats::ANTHROPIC);
        assert!(data.received_at_ns > 0);
    }

    /// Test signature type constants.
    #[test]
    fn test_signature_type_constants() {
        assert_eq!(signature_types::FILE_PATH, 0);
        assert_eq!(signature_types::COMMAND_PREFIX, 1);
        assert_eq!(signature_types::ARGS_HASH, 2);
    }

    /// Test source format constants.
    #[test]
    fn test_source_format_constants() {
        assert_eq!(source_formats::OPENAI, 0);
        assert_eq!(source_formats::ANTHROPIC, 1);
    }

    /// Test encoding size is reasonable.
    #[test]
    fn test_encoding_size() {
        let event_data = ExpectedEventData {
            session_id: b"session-123".to_vec(),
            event_index: 0,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_abc".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"src/main.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 0,
        };

        let encoded = event_data.as_ssz_bytes();

        // SSZ encoding should be compact
        // The total data size is around 60 bytes, SSZ adds minimal overhead
        assert!(encoded.len() < 200, "Encoded size should be compact");
        assert!(encoded.len() > 50, "Encoded size should contain all data");
    }
}
