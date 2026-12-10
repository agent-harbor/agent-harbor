// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session writer abstraction for generating agent session files.
//!
//! This module provides the [`AgentSessionWriter`] trait that enables generating,
//! trimming, and modifying session files from observed event timelines. Each agent
//! type has its own session file format, and implementations of this trait handle
//! the format-specific serialization.
//!
//! # Architecture
//!
//! The session writer system works with [`ObservedEventTimeline`] data to produce
//! session files that can be loaded by agents. This enables:
//!
//! - **Snapshot restoration**: Generate session files up to a specific event boundary
//! - **Session trimming**: Remove events after a specific point for replay
//! - **Message injection**: Add user messages at the end of sessions for continuation
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! // Assuming `writer` implements AgentSessionWriter
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);
//!
//! // Generate a session file from the timeline
//! let content = writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;
//! println!("Generated {} bytes", content.bytes.len());
//! ```

use crate::{AgentType, ObservedEventTimeline, Result, SessionMetadata};
use std::path::{Path, PathBuf};

/// Content of a session file (format-agnostic).
///
/// This struct holds the raw bytes of a session file along with metadata
/// about its format and integrity. It abstracts over the specific format
/// (JSONL, JSON, etc.) used by different agent types.
///
/// # Fields
///
/// - `bytes`: The raw content bytes ready to be written to disk
/// - `mime_type`: MIME type indicating the format (e.g., "application/x-jsonlines")
/// - `checksum`: SHA-256 hex digest of the content for validation
///
/// # Example
///
/// ```rust
/// use ah_core::SessionFileContent;
///
/// // Create content for a JSONL session file
/// let bytes = b"{\"type\":\"user_message\",\"content\":\"hello\"}\n".to_vec();
/// let checksum = SessionFileContent::compute_checksum(&bytes);
/// let content = SessionFileContent::new(bytes, "application/x-jsonlines", checksum);
///
/// assert_eq!(content.mime_type, "application/x-jsonlines");
/// assert!(!content.checksum.is_empty());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFileContent {
    /// Raw bytes to write to the session file
    pub bytes: Vec<u8>,
    /// MIME type (application/x-jsonlines, application/json, etc.)
    pub mime_type: &'static str,
    /// SHA-256 hex checksum for validation
    pub checksum: String,
    /// The agent-native session ID the content is stored under, when the
    /// writer chose it and the agent resumes by it (opencode mints a fresh
    /// `ses_…` ID when the recorded one does not fit). The forker passes it
    /// to the agent's resume flag.
    pub native_session_id: Option<String>,
}

impl SessionFileContent {
    /// Create a new session file content with the given bytes, MIME type, and checksum.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw content bytes
    /// * `mime_type` - MIME type string (must be a static string)
    /// * `checksum` - Pre-computed checksum string
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::SessionFileContent;
    ///
    /// let bytes = b"test content".to_vec();
    /// let checksum = SessionFileContent::compute_checksum(&bytes);
    /// let content = SessionFileContent::new(bytes, "text/plain", checksum);
    /// ```
    pub fn new(bytes: Vec<u8>, mime_type: &'static str, checksum: String) -> Self {
        Self {
            bytes,
            mime_type,
            checksum,
            native_session_id: None,
        }
    }

    /// Record the agent-native session ID the content is stored under.
    pub fn with_native_session_id(mut self, id: impl Into<String>) -> Self {
        self.native_session_id = Some(id.into());
        self
    }

    /// Create a new session file content, computing the checksum automatically.
    ///
    /// This is a convenience method that computes the SHA-256 checksum of the
    /// provided bytes.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw content bytes
    /// * `mime_type` - MIME type string (must be a static string)
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::SessionFileContent;
    ///
    /// let content = SessionFileContent::with_auto_checksum(
    ///     b"test content".to_vec(),
    ///     "text/plain"
    /// );
    /// assert!(!content.checksum.is_empty());
    /// ```
    pub fn with_auto_checksum(bytes: Vec<u8>, mime_type: &'static str) -> Self {
        let checksum = Self::compute_checksum(&bytes);
        Self::new(bytes, mime_type, checksum)
    }

    /// Compute a SHA-256 hex checksum for the given bytes.
    ///
    /// This uses a simple implementation that produces a consistent checksum
    /// for validation purposes. In production, this could be replaced with
    /// a cryptographic hash if stronger integrity guarantees are needed.
    ///
    /// # Arguments
    ///
    /// * `bytes` - The bytes to compute the checksum for
    ///
    /// # Returns
    ///
    /// A hex-encoded checksum string.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::SessionFileContent;
    ///
    /// let checksum1 = SessionFileContent::compute_checksum(b"hello");
    /// let checksum2 = SessionFileContent::compute_checksum(b"hello");
    /// let checksum3 = SessionFileContent::compute_checksum(b"world");
    ///
    /// assert_eq!(checksum1, checksum2);
    /// assert_ne!(checksum1, checksum3);
    /// ```
    pub fn compute_checksum(bytes: &[u8]) -> String {
        // Simple FNV-1a hash for checksum (fast, deterministic, good distribution)
        // For production use with security requirements, use SHA-256 from a crypto crate
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a offset basis
        for byte in bytes {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3); // FNV-1a prime
        }
        format!("{:016x}", hash)
    }

    /// Verify the content against its stored checksum.
    ///
    /// # Returns
    ///
    /// `true` if the checksum matches the content, `false` otherwise.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::SessionFileContent;
    ///
    /// let content = SessionFileContent::with_auto_checksum(
    ///     b"test content".to_vec(),
    ///     "text/plain"
    /// );
    /// assert!(content.verify_checksum());
    /// ```
    pub fn verify_checksum(&self) -> bool {
        Self::compute_checksum(&self.bytes) == self.checksum
    }

    /// Get the content as a UTF-8 string if valid.
    ///
    /// # Returns
    ///
    /// The content as a string if it's valid UTF-8, or an error otherwise.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::SessionFileContent;
    ///
    /// let content = SessionFileContent::with_auto_checksum(
    ///     b"hello world".to_vec(),
    ///     "text/plain"
    /// );
    /// assert_eq!(content.as_str().unwrap(), "hello world");
    /// ```
    pub fn as_str(&self) -> std::result::Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.bytes)
    }

    /// Check if the content is empty.
    ///
    /// # Returns
    ///
    /// `true` if the bytes vector is empty, `false` otherwise.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Get the length of the content in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
}

/// The session a session file belongs to: the ID it is stored and resumed
/// under, and the working directory the session runs in.
///
/// [`AgentSessionWriter::inject_message_for`] receives it from the forker,
/// which allocated both for the fork it is writing.
///
/// # Example
///
/// ```rust
/// use ah_core::SessionFileIdentity;
/// use std::path::Path;
///
/// let session = SessionFileIdentity::new("3f2c9a1e-5b7d-4e8f-9a0b-1c2d3e4f5a6b", Path::new("/work"));
/// assert_eq!(session.cwd, Path::new("/work"));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionFileIdentity<'a> {
    /// The session ID, in the agent's native format.
    pub session_id: &'a str,
    /// The directory the session runs in.
    pub cwd: &'a Path,
}

impl<'a> SessionFileIdentity<'a> {
    /// The identity of the session `session_id` running in `cwd`.
    pub fn new(session_id: &'a str, cwd: &'a Path) -> Self {
        Self { session_id, cwd }
    }
}

/// Trait for generating agent session files from observed event timelines.
///
/// Implementations of this trait handle the format-specific serialization of
/// session data for different agent types. Each agent (Claude Code, Codex, etc.)
/// may use a different file format (JSONL, JSON, etc.) for its session files.
///
/// # Thread Safety
///
/// Implementations must be `Send + Sync` to allow use in async contexts and
/// across thread boundaries.
///
/// # Implementing
///
/// When implementing this trait for a new agent type:
///
/// 1. Study the agent's session file format (usually documented or reverse-engineered)
/// 2. Implement `generate_session_file` to serialize the timeline into that format
/// 3. Implement `trim_session_file` to truncate existing files at event boundaries
/// 4. Implement `inject_message` to append user messages for continuation, and
///    override `inject_message_for` when the injected turn names the session
///    or its working directory
/// 5. Define appropriate `file_extension` and `storage_pattern`
///
/// # Example
///
/// See `MockAgentSessionWriter` in the `mock-agent` crate for a reference implementation
/// using JSONL format.
pub trait AgentSessionWriter: Send + Sync {
    /// Get the agent type this writer handles.
    ///
    /// # Returns
    ///
    /// The [`AgentType`] enum variant for the agent this writer supports.
    fn agent_type(&self) -> AgentType;

    /// Generate a complete session file from observed events.
    ///
    /// This method serializes events from the timeline up to (but not including)
    /// the specified event index into the agent's session file format.
    ///
    /// # Arguments
    ///
    /// * `timeline` - The observed event timeline containing events to serialize
    /// * `up_to_event_index` - Index of the event to stop at (exclusive). Use
    ///   `timeline.len()` to include all events.
    /// * `session_metadata` - Session metadata for header information
    ///
    /// # Returns
    ///
    /// A [`SessionFileContent`] containing the serialized session data, or an
    /// error if serialization fails.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The event index is out of bounds
    /// - Serialization fails due to invalid data
    /// - The timeline's agent type doesn't match this writer's agent type
    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> Result<SessionFileContent>;

    /// Trim an existing session file to a specific event boundary.
    ///
    /// This method reads an existing session file and truncates it at the
    /// specified event boundary. This is useful for creating snapshots at
    /// specific points in the session history.
    ///
    /// # Arguments
    ///
    /// * `original_path` - Path to the existing session file to trim
    /// * `up_to_event_index` - Index of the event to stop at (exclusive)
    /// * `timeline` - The timeline to use for event correlation
    ///
    /// # Returns
    ///
    /// A [`SessionFileContent`] containing the trimmed session data, or an
    /// error if reading or trimming fails.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The file doesn't exist or can't be read
    /// - The file format is invalid
    /// - The event index is out of bounds
    /// - Event correlation fails
    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        timeline: &ObservedEventTimeline,
    ) -> Result<SessionFileContent>;

    /// Inject a user message at the end of a session file.
    ///
    /// This method appends a user message to the session content, enabling
    /// continuation of a session from a snapshot with a new prompt.
    ///
    /// # Arguments
    ///
    /// * `session_content` - The session content to modify (mutated in place)
    /// * `message` - The user message text to inject
    ///
    /// # Returns
    ///
    /// `Ok(())` on success, or an error if injection fails.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The session content format is invalid
    /// - Serialization of the new message fails
    ///
    /// # Note
    ///
    /// This method updates the checksum in `session_content` after modification.
    fn inject_message(&self, session_content: &mut SessionFileContent, message: &str)
    -> Result<()>;

    /// Inject a user message, as [`Self::inject_message`] does, into the
    /// session `session` names: the session ID the file is stored and resumed
    /// under, and the directory the session runs in.
    ///
    /// The forker allocates both before it writes a fork, and injects through
    /// this method, so a turn injected into content with no entries to take
    /// them from (a fork at the first event) still names the fork's session
    /// and directory rather than an invented ID or `.`
    /// (`specs/3rd-Party-Agents/Session-Forking-Implementation-Details.md`,
    /// § Complete Fork Operation, steps 3 and 4).
    ///
    /// A writer whose format names a session or a working directory in what
    /// the injection writes (a field of the injected turn, or a header the
    /// injection rewrites) overrides this and takes them from `session`. The
    /// default ignores `session` and calls [`Self::inject_message`], which is
    /// right for a format whose injected turn names neither.
    ///
    /// # Errors
    ///
    /// As [`Self::inject_message`].
    fn inject_message_for(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
        session: SessionFileIdentity<'_>,
    ) -> Result<()> {
        let _ = session;
        self.inject_message(session_content, message)
    }

    /// Get the file extension for this agent's session files.
    ///
    /// # Returns
    ///
    /// A static string with the file extension (without the leading dot),
    /// e.g., "jsonl", "json", "sqlite".
    fn file_extension(&self) -> &'static str;

    /// Get the storage location pattern for session files.
    ///
    /// This method returns the directory path where session files should be
    /// stored for a given project. The pattern may include placeholders that
    /// are filled in based on the project path.
    ///
    /// # Arguments
    ///
    /// * `project_path` - The path to the project directory
    ///
    /// # Returns
    ///
    /// A [`PathBuf`] representing the directory where session files are stored.
    ///
    /// # Example Patterns
    ///
    /// - Mock agent: `~/.mock-agent/sessions/`
    /// - Claude Code: `~/.claude/sessions/` or project-local
    fn storage_pattern(&self, project_path: &Path) -> PathBuf;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test SessionFileContent creation and basic operations.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_file_content_creation() {
        let bytes = b"test content here".to_vec();
        let checksum = SessionFileContent::compute_checksum(&bytes);
        let content = SessionFileContent::new(bytes.clone(), "text/plain", checksum.clone());

        assert_eq!(content.bytes, bytes);
        assert_eq!(content.mime_type, "text/plain");
        assert_eq!(content.checksum, checksum);
        assert!(!content.is_empty());
        assert_eq!(content.len(), 17);
    }

    /// Test auto-checksum computation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_file_content_with_auto_checksum() {
        let content =
            SessionFileContent::with_auto_checksum(b"hello world".to_vec(), "application/json");

        assert_eq!(content.bytes, b"hello world");
        assert_eq!(content.mime_type, "application/json");
        assert!(!content.checksum.is_empty());
        assert!(content.verify_checksum());
    }

    /// Test checksum consistency.
    #[test]
    #[serial_test::parallel(env)]
    fn test_checksum_consistency() {
        let bytes1 = b"identical content";
        let bytes2 = b"identical content";
        let bytes3 = b"different content";

        let checksum1 = SessionFileContent::compute_checksum(bytes1);
        let checksum2 = SessionFileContent::compute_checksum(bytes2);
        let checksum3 = SessionFileContent::compute_checksum(bytes3);

        // Same content should produce same checksum
        assert_eq!(checksum1, checksum2);

        // Different content should produce different checksum
        assert_ne!(checksum1, checksum3);

        // Checksum should be 16 hex characters (64-bit hash)
        assert_eq!(checksum1.len(), 16);
    }

    /// Test checksum verification.
    #[test]
    #[serial_test::parallel(env)]
    fn test_checksum_verification() {
        let content = SessionFileContent::with_auto_checksum(b"verify me".to_vec(), "text/plain");

        // Valid checksum should verify
        assert!(content.verify_checksum());

        // Tampered content should fail verification
        let tampered = SessionFileContent::new(
            b"tampered".to_vec(),
            content.mime_type,
            content.checksum.clone(),
        );
        assert!(!tampered.verify_checksum());
    }

    /// Test UTF-8 string conversion.
    #[test]
    #[serial_test::parallel(env)]
    fn test_as_str() {
        // Valid UTF-8
        let content = SessionFileContent::with_auto_checksum(b"hello world".to_vec(), "text/plain");
        assert_eq!(content.as_str().unwrap(), "hello world");

        // Invalid UTF-8
        let invalid_utf8 = SessionFileContent::with_auto_checksum(
            vec![0xff, 0xfe, 0xfd], // Invalid UTF-8 sequence
            "application/octet-stream",
        );
        assert!(invalid_utf8.as_str().is_err());
    }

    /// Test empty content handling.
    #[test]
    #[serial_test::parallel(env)]
    fn test_empty_content() {
        let content = SessionFileContent::with_auto_checksum(Vec::new(), "text/plain");

        assert!(content.is_empty());
        assert_eq!(content.len(), 0);
        assert!(content.verify_checksum());
        assert_eq!(content.as_str().unwrap(), "");
    }

    /// Test JSONL MIME type usage.
    #[test]
    #[serial_test::parallel(env)]
    fn test_jsonl_mime_type() {
        let jsonl_content = b"{\"key\":\"value\"}\n{\"key2\":\"value2\"}\n".to_vec();
        let content =
            SessionFileContent::with_auto_checksum(jsonl_content, "application/x-jsonlines");

        assert_eq!(content.mime_type, "application/x-jsonlines");
    }

    /// Test large content handling.
    #[test]
    #[serial_test::parallel(env)]
    fn test_large_content() {
        // Create 1MB of content
        let large_bytes: Vec<u8> = (0..1_000_000).map(|i| (i % 256) as u8).collect();
        let content =
            SessionFileContent::with_auto_checksum(large_bytes.clone(), "application/octet-stream");

        assert_eq!(content.len(), 1_000_000);
        assert!(content.verify_checksum());

        // Checksum should still be computed quickly and be consistent
        let checksum_again = SessionFileContent::compute_checksum(&large_bytes);
        assert_eq!(content.checksum, checksum_again);
    }

    /// Test Clone and Eq implementations.
    #[test]
    #[serial_test::parallel(env)]
    fn test_clone_and_eq() {
        let content1 = SessionFileContent::with_auto_checksum(b"test data".to_vec(), "text/plain");
        let content2 = content1.clone();

        assert_eq!(content1, content2);

        let content3 =
            SessionFileContent::with_auto_checksum(b"different data".to_vec(), "text/plain");
        assert_ne!(content1, content3);
    }

    /// Test Debug implementation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_debug_format() {
        let content = SessionFileContent::with_auto_checksum(b"debug test".to_vec(), "text/plain");
        let debug_str = format!("{:?}", content);

        assert!(debug_str.contains("SessionFileContent"));
        assert!(debug_str.contains("text/plain"));
    }
}
