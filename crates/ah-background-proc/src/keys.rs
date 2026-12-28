// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Key sending functionality for interactive background processes.
//!
//! This module provides functions for sending keyboard input to background
//! processes via their PTY master file descriptor. It supports both regular
//! text input and special control keys.
//!
//! # Terminal Control Sequences
//!
//! Control characters are sent as raw bytes to the PTY. The terminal driver
//! interprets these according to the terminal's stty settings:
//!
//! | Key     | Byte(s) | Terminal Action                        |
//! |---------|---------|----------------------------------------|
//! | Ctrl-C  | 0x03    | SIGINT to foreground process group     |
//! | Ctrl-D  | 0x04    | EOF on input / logout                  |
//! | Ctrl-Z  | 0x1A    | SIGTSTP (suspend) to foreground        |
//! | Enter   | 0x0D    | Carriage return (newline in raw mode)  |
//! | Tab     | 0x09    | Tab character / completion trigger     |
//! | Escape  | 0x1B    | Escape / start of escape sequence      |
//!
//! # Platform Support
//!
//! Key sending requires a raw file descriptor to the PTY master. This is
//! only supported on Unix-like systems. On Windows, different mechanisms
//! (ConPTY) would be needed.
//!
//! # Example (Unix only)
//!
//! ```no_run
//! # #[cfg(unix)]
//! # fn main() {
//! use ah_background_proc::keys::{send_keys, send_special_key, SpecialKey};
//! use std::os::unix::io::RawFd;
//!
//! fn interact_with_process(pty_fd: RawFd) -> Result<(), ah_background_proc::keys::KeySendError> {
//!     // Send a text response
//!     send_keys(pty_fd, "yes")?;
//!
//!     // Send Enter to confirm
//!     send_special_key(pty_fd, SpecialKey::Enter)?;
//!
//!     Ok(())
//! }
//! # }
//! # #[cfg(not(unix))]
//! # fn main() {}
//! ```

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// File descriptor type for PTY operations.
///
/// On Unix systems, this is an `i32` representing the file descriptor number.
/// The PTY master fd can be obtained from PTY creation utilities or passed
/// from a process recorder.
#[cfg(unix)]
pub type RawFd = std::os::unix::io::RawFd;

/// Placeholder type for non-Unix systems.
#[cfg(not(unix))]
pub type RawFd = i32;

/// Special keyboard keys that can be sent to a terminal.
///
/// These represent control characters and special keys that have
/// specific meanings in terminal interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SpecialKey {
    /// Enter/Return key (carriage return, 0x0D).
    ///
    /// Typically confirms input or submits a command.
    Enter,

    /// Ctrl-C (0x03).
    ///
    /// Sends SIGINT to the foreground process group, typically
    /// interrupting the current operation.
    CtrlC,

    /// Ctrl-D (0x04).
    ///
    /// Sends EOF on input. In a shell, this typically logs out
    /// or exits the current program.
    CtrlD,

    /// Ctrl-Z (0x1A).
    ///
    /// Sends SIGTSTP to suspend the foreground process.
    /// The process can be resumed with `fg` or `bg`.
    CtrlZ,

    /// Tab key (0x09).
    ///
    /// Used for autocompletion in many shells and applications.
    Tab,

    /// Escape key (0x1B).
    ///
    /// Used to cancel operations or start escape sequences in
    /// applications like vim.
    Escape,
}

impl SpecialKey {
    /// Returns all available special keys.
    ///
    /// Useful for iteration or documentation purposes.
    #[must_use]
    pub fn all() -> &'static [SpecialKey] {
        &[
            SpecialKey::Enter,
            SpecialKey::CtrlC,
            SpecialKey::CtrlD,
            SpecialKey::CtrlZ,
            SpecialKey::Tab,
            SpecialKey::Escape,
        ]
    }

    /// Returns a human-readable description of this key.
    #[must_use]
    pub fn description(&self) -> &'static str {
        match self {
            SpecialKey::Enter => "Enter/Return - confirm input",
            SpecialKey::CtrlC => "Ctrl-C - interrupt/cancel",
            SpecialKey::CtrlD => "Ctrl-D - end of input/logout",
            SpecialKey::CtrlZ => "Ctrl-Z - suspend process",
            SpecialKey::Tab => "Tab - autocomplete",
            SpecialKey::Escape => "Escape - cancel/exit mode",
        }
    }

    /// Returns a short display name for this key.
    #[must_use]
    pub fn display_name(&self) -> &'static str {
        match self {
            SpecialKey::Enter => "Enter",
            SpecialKey::CtrlC => "Ctrl-C",
            SpecialKey::CtrlD => "Ctrl-D",
            SpecialKey::CtrlZ => "Ctrl-Z",
            SpecialKey::Tab => "Tab",
            SpecialKey::Escape => "Esc",
        }
    }
}

/// Convert a special key to its byte representation.
///
/// This returns the raw bytes that should be written to the PTY
/// to simulate pressing this key.
///
/// # Arguments
///
/// * `key` - The special key to convert
///
/// # Returns
///
/// A static byte slice containing the key's representation.
///
/// # Example
///
/// ```
/// use ah_background_proc::keys::{key_to_bytes, SpecialKey};
///
/// assert_eq!(key_to_bytes(SpecialKey::Enter), &[0x0D]);
/// assert_eq!(key_to_bytes(SpecialKey::CtrlC), &[0x03]);
/// ```
#[must_use]
pub fn key_to_bytes(key: SpecialKey) -> &'static [u8] {
    match key {
        // Carriage return (CR) - standard Enter key
        SpecialKey::Enter => &[0x0D],
        // ETX (End of Text) - Ctrl-C
        SpecialKey::CtrlC => &[0x03],
        // EOT (End of Transmission) - Ctrl-D
        SpecialKey::CtrlD => &[0x04],
        // SUB (Substitute) - Ctrl-Z
        SpecialKey::CtrlZ => &[0x1A],
        // HT (Horizontal Tab) - Tab
        SpecialKey::Tab => &[0x09],
        // ESC (Escape)
        SpecialKey::Escape => &[0x1B],
    }
}

/// Errors that can occur when sending keys to a PTY.
#[derive(Debug, Error)]
pub enum KeySendError {
    /// The file descriptor is invalid (negative or closed).
    #[error("invalid file descriptor: {fd}")]
    InvalidFd {
        /// The invalid file descriptor value
        fd: RawFd,
    },

    /// An I/O error occurred while writing to the PTY.
    #[error("I/O error writing to PTY: {0}")]
    IoError(#[from] std::io::Error),

    /// The write operation completed but wrote fewer bytes than expected.
    ///
    /// This is unusual for terminal writes but could indicate a problem
    /// with the PTY.
    #[error("partial write: wrote {written} of {expected} bytes")]
    PartialWrite {
        /// Number of bytes actually written
        written: usize,
        /// Number of bytes that should have been written
        expected: usize,
    },

    /// Key sending is not supported on this platform.
    #[error("key sending not supported on this platform")]
    NotSupported,
}

/// Send text input to a process via its PTY master.
///
/// This writes the given string as raw bytes to the PTY. The process
/// attached to the PTY slave will receive this as keyboard input.
///
/// # Arguments
///
/// * `pty_fd` - Raw file descriptor of the PTY master
/// * `input` - Text to send to the process
///
/// # Errors
///
/// Returns an error if:
/// - The file descriptor is invalid
/// - The write operation fails
/// - Only partial data was written
///
/// # Example
///
/// ```no_run
/// use ah_background_proc::keys::send_keys;
///
/// // Send "yes" to a confirmation prompt
/// let fd = 3; // PTY master fd
/// send_keys(fd, "yes").expect("Failed to send input");
/// ```
#[cfg(unix)]
pub fn send_keys(pty_fd: RawFd, input: &str) -> Result<(), KeySendError> {
    if pty_fd < 0 {
        return Err(KeySendError::InvalidFd { fd: pty_fd });
    }

    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(());
    }

    // Use nix::unistd::write for the actual write operation.
    // This is a thin wrapper around the write(2) syscall.
    // Reference: https://man7.org/linux/man-pages/man2/write.2.html
    use std::os::unix::io::BorrowedFd;
    // SAFETY: We've verified that pty_fd is non-negative, and the caller
    // is responsible for ensuring the fd is valid and refers to a PTY master.
    let borrowed_fd = unsafe { BorrowedFd::borrow_raw(pty_fd) };

    let written = nix::unistd::write(borrowed_fd, bytes)
        .map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;

    if written != bytes.len() {
        return Err(KeySendError::PartialWrite {
            written,
            expected: bytes.len(),
        });
    }

    Ok(())
}

/// Send a special key to a process via its PTY master.
///
/// This sends the appropriate control sequence for the given special key.
/// The process will receive this as if the user had pressed the key.
///
/// # Arguments
///
/// * `pty_fd` - Raw file descriptor of the PTY master
/// * `key` - The special key to send
///
/// # Errors
///
/// Returns an error if the write operation fails.
///
/// # Example
///
/// ```no_run
/// use ah_background_proc::keys::{send_special_key, SpecialKey};
///
/// // Send Ctrl-C to interrupt a process
/// let fd = 3; // PTY master fd
/// send_special_key(fd, SpecialKey::CtrlC).expect("Failed to send Ctrl-C");
/// ```
#[cfg(unix)]
pub fn send_special_key(pty_fd: RawFd, key: SpecialKey) -> Result<(), KeySendError> {
    if pty_fd < 0 {
        return Err(KeySendError::InvalidFd { fd: pty_fd });
    }

    let bytes = key_to_bytes(key);

    use std::os::unix::io::BorrowedFd;
    // SAFETY: We've verified that pty_fd is non-negative, and the caller
    // is responsible for ensuring the fd is valid and refers to a PTY master.
    let borrowed_fd = unsafe { BorrowedFd::borrow_raw(pty_fd) };

    let written = nix::unistd::write(borrowed_fd, bytes)
        .map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;

    if written != bytes.len() {
        return Err(KeySendError::PartialWrite {
            written,
            expected: bytes.len(),
        });
    }

    Ok(())
}

/// Stub implementation for non-Unix systems.
#[cfg(not(unix))]
pub fn send_keys(_pty_fd: RawFd, _input: &str) -> Result<(), KeySendError> {
    Err(KeySendError::NotSupported)
}

/// Stub implementation for non-Unix systems.
#[cfg(not(unix))]
pub fn send_special_key(_pty_fd: RawFd, _key: SpecialKey) -> Result<(), KeySendError> {
    Err(KeySendError::NotSupported)
}

/// Send a text response followed by Enter.
///
/// This is a convenience function for the common pattern of typing
/// a response and pressing Enter to confirm.
///
/// # Arguments
///
/// * `pty_fd` - Raw file descriptor of the PTY master
/// * `response` - Text to send before Enter
///
/// # Errors
///
/// Returns an error if any write operation fails.
///
/// # Example
///
/// ```no_run
/// use ah_background_proc::keys::send_response;
///
/// // Answer "yes" to a prompt and press Enter
/// send_response(3, "yes").expect("Failed to send response");
/// ```
pub fn send_response(pty_fd: RawFd, response: &str) -> Result<(), KeySendError> {
    send_keys(pty_fd, response)?;
    send_special_key(pty_fd, SpecialKey::Enter)?;
    Ok(())
}

/// Send multiple keys in sequence.
///
/// This is useful for sending a series of control characters or
/// complex key sequences.
///
/// # Arguments
///
/// * `pty_fd` - Raw file descriptor of the PTY master
/// * `keys` - Slice of special keys to send in order
///
/// # Errors
///
/// Returns an error if any write operation fails. If an error occurs,
/// some keys may have been sent before the failure.
///
/// # Example
///
/// ```no_run
/// use ah_background_proc::keys::{send_key_sequence, SpecialKey};
///
/// // Send Tab Tab Enter (double-tab completion then confirm)
/// send_key_sequence(3, &[SpecialKey::Tab, SpecialKey::Tab, SpecialKey::Enter])
///     .expect("Failed to send sequence");
/// ```
pub fn send_key_sequence(pty_fd: RawFd, keys: &[SpecialKey]) -> Result<(), KeySendError> {
    for &key in keys {
        send_special_key(pty_fd, key)?;
    }
    Ok(())
}

/// One segment of a [`KeySequence`]: literal text the user typed, or a
/// special key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeySegment {
    /// Literal UTF-8 text, written to the terminal verbatim.
    Text(String),
    /// A control/special key, written as its [`key_to_bytes`] representation.
    Special(SpecialKey),
}

/// An ordered sequence of keystrokes for a backgrounded process's terminal.
///
/// This is the writable counterpart of [`crate::PtySnapshot`]
/// (`specs/Agent-Anti-Halting.md` § "Interactive Process Background
/// Management"): `ah agent send-keys` renders one from its flags — literal
/// text plus `--enter` / `--ctrl-c` / `--ctrl-d` / `--ctrl-z` / `--escape` /
/// `--tab` — and [`BackgroundProcessManager::send_keys`](crate::BackgroundProcessManager::send_keys)
/// writes [`Self::to_bytes`] to the taken-over process's PTY master. Keeping
/// the rendering here means the CLI and the manager cannot disagree about what
/// `"y" --enter` means on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeySequence {
    segments: Vec<KeySegment>,
}

impl KeySequence {
    /// An empty sequence.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A sequence of a single literal text segment.
    #[must_use]
    pub fn from_text(text: impl Into<String>) -> Self {
        Self::new().text(text)
    }

    /// Append literal text.
    #[must_use]
    pub fn text(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.is_empty() {
            self.segments.push(KeySegment::Text(text));
        }
        self
    }

    /// Append a special key.
    #[must_use]
    pub fn key(mut self, key: SpecialKey) -> Self {
        self.segments.push(KeySegment::Special(key));
        self
    }

    /// Append Enter.
    #[must_use]
    pub fn enter(self) -> Self {
        self.key(SpecialKey::Enter)
    }

    /// The raw bytes to write to a PTY master, in order.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for segment in &self.segments {
            match segment {
                KeySegment::Text(text) => bytes.extend_from_slice(text.as_bytes()),
                KeySegment::Special(key) => bytes.extend_from_slice(key_to_bytes(*key)),
            }
        }
        bytes
    }

    /// Whether the sequence would write nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.to_bytes().is_empty()
    }

    /// The segments, in order.
    #[must_use]
    pub fn segments(&self) -> &[KeySegment] {
        &self.segments
    }
}

/// The most bytes one [`PersonKeys`] may carry: far more than anyone types
/// between two sends, and small enough that a request stays one short line.
pub const MAX_PERSON_KEYS_BYTES: usize = 16 * 1024;

/// Keys a **person** typed into a command that waits for them (the inbox
/// card's terminal, `POST /api/v1/sessions/{id}/commands/{commandId}/keys`):
/// the bytes their terminal sent, verbatim.
///
/// They may be a password, so they appear nowhere but in the command's
/// terminal (`specs/REST-Service/API.md` § Commands Handed to a Person,
/// "Keys stay out of every transcript"). Their [`Debug`] form is their
/// length alone, so a log line or a panic message that formats a request
/// carrying them cannot print them. On the wire they are one base64 string.
#[derive(Clone, PartialEq, Eq)]
pub struct PersonKeys(Vec<u8>);

impl PersonKeys {
    /// The keys `bytes`.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The bytes to write to the command's terminal.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// How many bytes they are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for PersonKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PersonKeys({} bytes, not shown)", self.0.len())
    }
}

impl Serialize for PersonKeys {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use base64::Engine as _;
        serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for PersonKeys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use base64::Engine as _;
        let encoded = String::deserialize(deserializer)?;
        // The decoder's error names an offset, never the input.
        base64::engine::general_purpose::STANDARD
            .decode(encoded.as_bytes())
            .map(Self)
            .map_err(|error| serde::de::Error::custom(format!("keys are not base64: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::fd::AsRawFd;

    /// A person's keys never show themselves outside the command's
    /// terminal: not in their debug form, nor in that of a control request
    /// carrying them. The wire form (the socket between the REST server and
    /// the recorder) round-trips them.
    #[test]
    #[cfg(unix)]
    fn person_keys_show_only_their_length() {
        let keys = PersonKeys::new(b"hunter2-secret\r".to_vec());
        let request = crate::control::ControlRequest::new(crate::control::ControlOp::PersonKeys {
            id: "cmd-1".to_string(),
            keys: keys.clone(),
        });
        for shown in [
            format!("{keys:?}"),
            format!("{request:?}"),
            format!("{request:#?}"),
        ] {
            assert!(!shown.contains("hunter2"), "{shown}");
            assert!(shown.contains("15 bytes"), "{shown}");
        }
        let wire = serde_json::to_string(&request).expect("serialize");
        let back: crate::control::ControlRequest = serde_json::from_str(&wire).expect("parse");
        assert_eq!(back, request);
        assert!(serde_json::from_str::<PersonKeys>("\"not base64!\"").is_err());
    }

    /// Test key_to_bytes returns correct byte values
    #[test]
    fn test_key_to_bytes() {
        assert_eq!(key_to_bytes(SpecialKey::Enter), &[0x0D]);
        assert_eq!(key_to_bytes(SpecialKey::CtrlC), &[0x03]);
        assert_eq!(key_to_bytes(SpecialKey::CtrlD), &[0x04]);
        assert_eq!(key_to_bytes(SpecialKey::CtrlZ), &[0x1A]);
        assert_eq!(key_to_bytes(SpecialKey::Tab), &[0x09]);
        assert_eq!(key_to_bytes(SpecialKey::Escape), &[0x1B]);
    }

    /// Test Enter key bytes
    #[test]
    fn test_send_enter() {
        let enter_bytes = key_to_bytes(SpecialKey::Enter);
        assert_eq!(enter_bytes.len(), 1);
        assert_eq!(enter_bytes[0], 0x0D); // Carriage return
    }

    /// Test Ctrl-C bytes
    #[test]
    fn test_send_ctrl_c() {
        let ctrl_c_bytes = key_to_bytes(SpecialKey::CtrlC);
        assert_eq!(ctrl_c_bytes.len(), 1);
        assert_eq!(ctrl_c_bytes[0], 0x03); // ETX
    }

    /// Test all special keys have valid bytes
    #[test]
    fn test_all_keys_have_bytes() {
        for key in SpecialKey::all() {
            let bytes = key_to_bytes(*key);
            assert!(!bytes.is_empty(), "Key {:?} has no bytes", key);
        }
    }

    /// Test SpecialKey descriptions
    #[test]
    fn test_key_descriptions() {
        for key in SpecialKey::all() {
            let desc = key.description();
            assert!(!desc.is_empty(), "Key {:?} has empty description", key);
            let name = key.display_name();
            assert!(!name.is_empty(), "Key {:?} has empty display name", key);
        }
    }

    /// Test SpecialKey serialization
    #[test]
    fn test_key_serialization() {
        for key in SpecialKey::all() {
            let json = serde_json::to_string(key);
            assert!(json.is_ok(), "Failed to serialize {:?}", key);

            let json_str = match &json {
                Ok(s) => s.as_str(),
                Err(_) => "",
            };
            let restored: Result<SpecialKey, _> = serde_json::from_str(json_str);
            assert!(restored.is_ok(), "Failed to deserialize {:?}", key);

            if let Ok(r) = restored {
                assert_eq!(&r, key);
            }
        }
    }

    /// Test invalid file descriptor error
    #[cfg(unix)]
    #[test]
    fn test_invalid_fd_error() {
        let result = send_keys(-1, "test");
        assert!(matches!(result, Err(KeySendError::InvalidFd { fd: -1 })));

        let result = send_special_key(-1, SpecialKey::Enter);
        assert!(matches!(result, Err(KeySendError::InvalidFd { fd: -1 })));
    }

    /// Test sending to closed fd fails with I/O error
    #[cfg(unix)]
    #[test]
    fn test_closed_fd_error() {
        // Create a pipe, close the write end, try to write
        let pipe = nix::unistd::pipe();
        let Ok((read_fd, write_fd)) = pipe else {
            // Skip test if pipe creation fails
            return;
        };

        // Save the raw fd before closing (close takes ownership of OwnedFd)
        let raw_write_fd = write_fd.as_raw_fd();

        // Close the write fd
        let _ = nix::unistd::close(write_fd);
        let _ = nix::unistd::close(read_fd);

        // Try to write to the closed fd - should fail
        let result = send_keys(raw_write_fd, "test");
        assert!(matches!(result, Err(KeySendError::IoError(_))));
    }

    /// Test empty input is handled correctly
    #[cfg(unix)]
    #[test]
    fn test_empty_input() {
        // Empty input should succeed without writing
        // Use a deliberately invalid fd - since we write nothing,
        // the invalid fd shouldn't cause an error
        let result = send_keys(999, "");
        assert!(result.is_ok());
    }

    /// Test key sequence helper
    #[cfg(unix)]
    #[test]
    fn test_key_sequence_with_invalid_fd() {
        // Verify that send_key_sequence calls send_special_key correctly
        // by checking that it fails with invalid fd
        let result = send_key_sequence(-1, &[SpecialKey::Tab]);
        assert!(matches!(result, Err(KeySendError::InvalidFd { fd: -1 })));
    }

    /// Test send_response helper
    #[cfg(unix)]
    #[test]
    fn test_send_response_with_invalid_fd() {
        // Verify that send_response fails correctly with invalid fd
        let result = send_response(-1, "test");
        assert!(matches!(result, Err(KeySendError::InvalidFd { fd: -1 })));
    }

    /// Test KeySendError display
    #[test]
    fn test_error_display() {
        let invalid_fd = KeySendError::InvalidFd { fd: -1 };
        assert!(invalid_fd.to_string().contains("-1"));

        let partial = KeySendError::PartialWrite {
            written: 5,
            expected: 10,
        };
        assert!(partial.to_string().contains("5"));
        assert!(partial.to_string().contains("10"));

        let not_supported = KeySendError::NotSupported;
        assert!(not_supported.to_string().contains("not supported"));
    }

    /// What the key-sending functions write is exactly what the process at
    /// the other end reads: the text's bytes, a special key's control byte,
    /// a response followed by Enter, and a key sequence in order. A test
    /// that sends only to an invalid or closed descriptor cannot tell a
    /// successful write reported as a failure from a real failure.
    #[cfg(unix)]
    #[test]
    fn sent_input_arrives_byte_for_byte() {
        use std::io::Read;
        use std::os::fd::AsRawFd;

        // std's pipe is close-on-exec, so no child that a test running
        // alongside this one spawns can inherit the write end and hold the
        // pipe open after `drop(write_end)`.
        let (mut read_end, write_end) = std::io::pipe().expect("pipe");
        let fd = write_end.as_raw_fd();
        send_keys(fd, "yes").expect("text is written");
        send_special_key(fd, SpecialKey::CtrlC).expect("a special key is written");
        send_response(fd, "hunter2").expect("a response is written");
        send_key_sequence(fd, &[SpecialKey::Tab, SpecialKey::Escape])
            .expect("a key sequence is written");
        drop(write_end);

        let mut received = Vec::new();
        read_end.read_to_end(&mut received).expect("read the pipe");
        assert_eq!(received, b"yes\x03hunter2\r\t\x1b");
    }

    /// Only a negative descriptor is refused as invalid: descriptor 0 is an
    /// open descriptor like any other (empty input writes nothing to it).
    #[cfg(unix)]
    #[test]
    fn descriptor_zero_is_not_refused_as_invalid() {
        assert!(send_keys(0, "").is_ok());
    }

    /// Each key's description starts with the key's display name and differs
    /// from every other key's, so the list an agent is shown
    /// ([`crate::available_special_keys`]) tells the keys apart.
    #[test]
    fn each_key_description_names_its_key_and_differs_from_the_others() {
        let mut seen = std::collections::HashSet::new();
        for key in SpecialKey::all() {
            let description = key.description();
            assert!(
                description.starts_with(key.display_name()),
                "{key:?}: {description:?}"
            );
            assert!(
                seen.insert(description),
                "{key:?} shares its description {description:?}"
            );
        }
        assert_eq!(seen.len(), 6, "one description per key");
    }

    /// A key sequence is empty exactly when it would send nothing: a new
    /// one, or one of only empty text. A lone key, or any text, is input.
    #[test]
    fn a_key_sequence_is_empty_only_when_it_sends_nothing() {
        assert!(KeySequence::new().is_empty());
        assert!(KeySequence::from_text("").text("").is_empty());
        assert!(!KeySequence::new().enter().is_empty());
        assert!(!KeySequence::new().key(SpecialKey::CtrlC).is_empty());
        assert!(!KeySequence::from_text("y").is_empty());
    }

    /// A person's keys are empty only when they carry no bytes (the REST
    /// layer refuses an empty request).
    #[test]
    fn person_keys_are_empty_only_without_bytes() {
        assert!(PersonKeys::new(Vec::new()).is_empty());
        assert!(!PersonKeys::new(b"\r".to_vec()).is_empty());
    }

    /// The most a person may type in one request is the 16384 bytes
    /// `specs/REST-Service/API.md` (`POST …/commands/{commandId}/keys`, "1 to
    /// 16384 of them") promises; the REST layer enforces this constant.
    #[test]
    fn a_person_may_send_up_to_16384_bytes_at_once() {
        assert_eq!(MAX_PERSON_KEYS_BYTES, 16_384);
    }

    /// The environment variable that turns
    /// [`a_special_key_sent_to_descriptor_zero_is_written`] into the child
    /// process that sends the key.
    #[cfg(unix)]
    const SEND_TO_DESCRIPTOR_ZERO: &str = "AH_BACKGROUND_PROC_TEST_SEND_TO_DESCRIPTOR_ZERO";

    /// Only a negative descriptor is refused as invalid: a special key sent to
    /// descriptor 0 is written there. A test must not write into the test
    /// harness's own stdin, so the key is sent by a child process (this test
    /// binary, re-run as this test) whose descriptor 0 is the write end of a
    /// pipe that the test reads.
    #[cfg(unix)]
    #[test]
    fn a_special_key_sent_to_descriptor_zero_is_written() {
        use ah_process_output::ReliableOutput;
        use std::io::Read;

        if std::env::var_os(SEND_TO_DESCRIPTOR_ZERO).is_some() {
            send_special_key(0, SpecialKey::CtrlC).expect("Ctrl-C is written to descriptor 0");
            return;
        }
        // std's pipe is close-on-exec: only the child below, which receives
        // the write end as its stdin, holds it once the test's copy is
        // dropped with the command.
        let (mut read_end, write_end) = std::io::pipe().expect("pipe");
        let child =
            std::process::Command::new(std::env::current_exe().expect("the test binary's path"))
                .args([
                    "keys::tests::a_special_key_sent_to_descriptor_zero_is_written",
                    "--exact",
                    "--test-threads=1",
                ])
                .env(SEND_TO_DESCRIPTOR_ZERO, "1")
                .stdin(write_end)
                .reliable_output()
                .expect("run the child");
        assert!(
            child.status.success(),
            "the child sent the key ({}): {}{}",
            child.status,
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        let mut received = Vec::new();
        read_end.read_to_end(&mut received).expect("read the pipe");
        assert_eq!(received, b"\x03");
    }
}
