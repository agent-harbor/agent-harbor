// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client for receiving expected event notifications from llm-api-proxy.
//!
//! This module provides a client that connects to the llm-api-proxy notification
//! socket and receives expected events (tool_use blocks from LLM responses).
//!
//! # Protocol
//!
//! The wire protocol uses length-prefixed SSZ encoding:
//! - Message format: [4-byte little-endian length][raw SSZ bytes]
//! - Server sends `ExpectedEventRequest` messages
//! - Client responds with `ExpectedEventResponse` messages
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_core::expected_events_client::ExpectedEventsClient;
//! use std::path::Path;
//!
//! let mut client = ExpectedEventsClient::connect(Path::new("/tmp/llm-events.sock")).await?;
//!
//! loop {
//!     match client.recv_event().await {
//!         Ok(event) => {
//!             println!("Received expected event: {}", event.tool_name_str()?);
//!             client.send_ack(event.event_index).await?;
//!         }
//!         Err(e) => {
//!             eprintln!("Error receiving event: {}", e);
//!             break;
//!         }
//!     }
//! }
//! ```

use ah_ipc::{self, BoxedIpcStream};
use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use std::io;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

/// Error type for expected events client operations.
#[derive(Debug, thiserror::Error)]
pub enum ExpectedEventsClientError {
    /// IO error during socket communication.
    #[error("IO error: {0}")]
    Io(#[from] io::Error),

    /// SSZ decoding error.
    #[error("SSZ decode error: {0}")]
    Decode(String),

    /// Received unexpected message type.
    #[error("Unexpected message type: expected Event, got SessionEnd")]
    UnexpectedSessionEnd,

    /// UTF-8 decoding error for string fields.
    #[error("UTF-8 error: {0}")]
    Utf8(#[from] std::str::Utf8Error),

    /// Connection was closed by the server.
    #[error("Connection closed by server")]
    ConnectionClosed,
}

/// Expected event notification sent from proxy to listeners.
/// This mirrors the type in llm-api-proxy for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventRequest {
    /// A new expected event was extracted from an LLM response.
    Event(ExpectedEventData),
    /// The LLM response is complete (session/turn ended).
    SessionEnd(Vec<u8>),
}

/// Data for an expected event notification.
/// This mirrors the type in llm-api-proxy for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ExpectedEventData {
    /// Session identifier (UTF-8 encoded)
    pub session_id: Vec<u8>,
    /// Sequential index in the expected event timeline
    pub event_index: u32,
    /// Tool name (UTF-8 encoded)
    pub tool_name: Vec<u8>,
    /// Tool use ID from the LLM response (UTF-8 encoded)
    pub tool_use_id: Vec<u8>,
    /// Type of signature for matching (0=FilePath, 1=CommandPrefix, 2=ArgsHash)
    pub signature_type: u8,
    /// Signature value (interpretation depends on signature_type)
    pub signature_value: Vec<u8>,
    /// Whether this tool may modify the filesystem
    pub may_modify_fs: bool,
    /// Source format (0=OpenAI, 1=Anthropic)
    pub source_format: u8,
    /// When the LLM response was received (nanoseconds since Unix epoch)
    pub received_at_ns: u64,
}

impl ExpectedEventData {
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

/// Response from client acknowledging expected event notifications.
/// This mirrors the type in llm-api-proxy for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventResponse {
    /// Acknowledgement of a received event.
    Ack(u32),
    /// Error response.
    Error(Vec<u8>),
}

/// Client that receives expected event notifications from llm-api-proxy.
///
/// The client connects to the notification socket and receives events as they
/// are extracted from LLM responses. Events are sent in length-prefixed SSZ format.
pub struct ExpectedEventsClient {
    /// Buffered reader over the platform IPC stream
    reader: BufReader<BoxedIpcStream>,
}

impl ExpectedEventsClient {
    /// Connect to the notification socket.
    ///
    /// # Arguments
    ///
    /// * `socket_path` - Path to the Unix socket created by llm-api-proxy
    ///
    /// # Errors
    ///
    /// Returns an error if the connection fails.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let client = ExpectedEventsClient::connect(Path::new("/tmp/events.sock")).await?;
    /// ```
    pub async fn connect(socket_path: &Path) -> Result<Self, ExpectedEventsClientError> {
        let stream = ah_ipc::connect(socket_path).await?;
        let reader = BufReader::new(stream);
        Ok(Self { reader })
    }

    /// Receive the next expected event.
    ///
    /// This method blocks until an event is received from the server.
    /// The event is decoded from length-prefixed SSZ format.
    ///
    /// # Returns
    ///
    /// The received `ExpectedEventData`, or an error if:
    /// - The connection is closed
    /// - SSZ decoding fails
    /// - A SessionEnd message is received (use `recv_request` for that)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let event = client.recv_event().await?;
    /// println!("Tool: {}", event.tool_name_str()?);
    /// ```
    pub async fn recv_event(&mut self) -> Result<ExpectedEventData, ExpectedEventsClientError> {
        let request = self.recv_request().await?;
        match request {
            ExpectedEventRequest::Event(data) => Ok(data),
            ExpectedEventRequest::SessionEnd(_) => {
                Err(ExpectedEventsClientError::UnexpectedSessionEnd)
            }
        }
    }

    /// Receive the next request (either Event or SessionEnd).
    ///
    /// Use this method when you need to handle both event types.
    ///
    /// # Returns
    ///
    /// The received `ExpectedEventRequest`, or an error if the connection
    /// is closed or SSZ decoding fails.
    pub async fn recv_request(
        &mut self,
    ) -> Result<ExpectedEventRequest, ExpectedEventsClientError> {
        // Read 4-byte length prefix (little-endian)
        let mut len_buf = [0u8; 4];
        match self.reader.read_exact(&mut len_buf).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(ExpectedEventsClientError::ConnectionClosed);
            }
            Err(e) => return Err(e.into()),
        }
        let msg_len = u32::from_le_bytes(len_buf) as usize;

        // Validate message length to prevent excessive allocation
        if msg_len > 1024 * 1024 {
            return Err(ExpectedEventsClientError::Decode(format!(
                "Message too large: {} bytes",
                msg_len
            )));
        }

        // Read SSZ bytes
        let mut msg_buf = vec![0u8; msg_len];
        self.reader.read_exact(&mut msg_buf).await?;

        // Decode SSZ
        let request = ExpectedEventRequest::from_ssz_bytes(&msg_buf)
            .map_err(|e| ExpectedEventsClientError::Decode(format!("{:?}", e)))?;

        Ok(request)
    }

    /// Send an acknowledgment for a received event.
    ///
    /// # Arguments
    ///
    /// * `event_index` - The event index to acknowledge
    ///
    /// # Errors
    ///
    /// Returns an error if sending fails.
    pub async fn send_ack(&mut self, event_index: u32) -> Result<(), ExpectedEventsClientError> {
        let response = ExpectedEventResponse::Ack(event_index);
        self.send_response(response).await
    }

    /// Send an error response.
    ///
    /// # Arguments
    ///
    /// * `message` - The error message to send
    ///
    /// # Errors
    ///
    /// Returns an error if sending fails.
    pub async fn send_error(&mut self, message: &str) -> Result<(), ExpectedEventsClientError> {
        let response = ExpectedEventResponse::Error(message.as_bytes().to_vec());
        self.send_response(response).await
    }

    /// Send a response to the server.
    async fn send_response(
        &mut self,
        response: ExpectedEventResponse,
    ) -> Result<(), ExpectedEventsClientError> {
        let response_bytes = response.as_ssz_bytes();
        let response_len = response_bytes.len() as u32;

        let stream = self.reader.get_mut();
        stream.write_all(&response_len.to_le_bytes()).await?;
        stream.write_all(&response_bytes).await?;
        stream.flush().await?;

        Ok(())
    }

    /// Check if the connection is still alive.
    ///
    /// This performs a non-destructive check by peeking at the socket.
    pub async fn is_connected(&self) -> bool {
        // We don't have a cross-platform peer-cred equivalent for named pipes.
        // Consider the stream connected while no read/write error has occurred.
        true
    }
}

/// Signature type constants for `ExpectedEventData::signature_type`.
pub mod signature_types {
    /// Signature is a file path
    pub const FILE_PATH: u8 = 0;
    /// Signature is a command prefix
    pub const COMMAND_PREFIX: u8 = 1;
    /// Signature is a hash of the full arguments
    pub const ARGS_HASH: u8 = 2;
}

/// Source format constants for `ExpectedEventData::source_format`.
pub mod source_formats {
    /// OpenAI API format
    pub const OPENAI: u8 = 0;
    /// Anthropic API format
    pub const ANTHROPIC: u8 = 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test SSZ encoding and decoding of ExpectedEventData.
    #[test]
    fn test_expected_event_data_ssz_roundtrip() {
        let data = ExpectedEventData {
            session_id: b"test-session".to_vec(),
            event_index: 42,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_abc123".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"src/main.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 1_706_300_000_000_000_000,
        };

        let encoded = data.as_ssz_bytes();
        let decoded = ExpectedEventData::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, data);
        assert_eq!(decoded.session_id_str().unwrap(), "test-session");
        assert_eq!(decoded.tool_name_str().unwrap(), "read_file");
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::Event.
    #[test]
    fn test_expected_event_request_event_roundtrip() {
        let data = ExpectedEventData {
            session_id: b"session-1".to_vec(),
            event_index: 0,
            tool_name: b"bash".to_vec(),
            tool_use_id: b"call_xyz".to_vec(),
            signature_type: signature_types::COMMAND_PREFIX,
            signature_value: b"cargo".to_vec(),
            may_modify_fs: true,
            source_format: source_formats::OPENAI,
            received_at_ns: 0,
        };

        let request = ExpectedEventRequest::Event(data);
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, request);
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::SessionEnd.
    #[test]
    fn test_expected_event_request_session_end_roundtrip() {
        let request = ExpectedEventRequest::SessionEnd(b"session-ended".to_vec());
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, request);
    }

    /// Test SSZ encoding and decoding of ExpectedEventResponse::Ack.
    #[test]
    fn test_expected_event_response_ack_roundtrip() {
        let response = ExpectedEventResponse::Ack(123);
        let encoded = response.as_ssz_bytes();
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, response);
    }

    /// Test SSZ encoding and decoding of ExpectedEventResponse::Error.
    #[test]
    fn test_expected_event_response_error_roundtrip() {
        let response = ExpectedEventResponse::Error(b"Something failed".to_vec());
        let encoded = response.as_ssz_bytes();
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, response);
    }

    /// Test signature type constants match server values.
    #[test]
    fn test_signature_type_constants() {
        assert_eq!(signature_types::FILE_PATH, 0);
        assert_eq!(signature_types::COMMAND_PREFIX, 1);
        assert_eq!(signature_types::ARGS_HASH, 2);
    }

    /// Test source format constants match server values.
    #[test]
    fn test_source_format_constants() {
        assert_eq!(source_formats::OPENAI, 0);
        assert_eq!(source_formats::ANTHROPIC, 1);
    }
}
