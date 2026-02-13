// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for hang diagnosis fixtures.
//!
//! This module provides the [`FixtureError`] type for handling errors that can occur
//! when spawning and interacting with fixture binaries.

use std::io;

/// Errors that can occur when working with fixture binaries.
#[derive(Debug)]
pub enum FixtureError {
    /// The fixture binary was not found at the expected path.
    ///
    /// This typically occurs when the fixtures haven't been built yet.
    /// Build with: `cargo build -p ah-hang-diag-fixtures`
    BinaryNotFound {
        /// The name of the fixture that wasn't found.
        name: String,
        /// The path where the binary was expected.
        path: String,
    },

    /// An I/O error occurred while spawning or communicating with the fixture.
    Io(io::Error),

    /// The fixture did not send the ready signal within the timeout.
    ///
    /// This could indicate that:
    /// - The fixture crashed before reaching the stuck state
    /// - The fixture is taking too long to initialize
    /// - The ready signal was not sent correctly
    ReadyTimeout {
        /// The name of the fixture that timed out.
        name: String,
        /// The timeout duration in milliseconds.
        timeout_ms: u64,
    },

    /// The fixture process exited unexpectedly before sending the ready signal.
    UnexpectedExit {
        /// The name of the fixture that exited.
        name: String,
        /// The exit code, if available.
        exit_code: Option<i32>,
        /// Stderr output from the fixture, if captured.
        stderr: Option<String>,
    },

    /// The fixture sent an invalid ready signal.
    InvalidReadySignal {
        /// The name of the fixture.
        name: String,
        /// What was received instead of the expected signal.
        received: String,
    },
}

impl std::fmt::Display for FixtureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FixtureError::BinaryNotFound { name, path } => {
                write!(
                    f,
                    "Fixture binary '{}' not found at '{}'. Build with: cargo build -p ah-hang-diag-fixtures",
                    name, path
                )
            }
            FixtureError::Io(err) => {
                write!(f, "I/O error: {}", err)
            }
            FixtureError::ReadyTimeout { name, timeout_ms } => {
                write!(
                    f,
                    "Fixture '{}' did not send ready signal within {}ms timeout",
                    name, timeout_ms
                )
            }
            FixtureError::UnexpectedExit {
                name,
                exit_code,
                stderr,
            } => {
                write!(f, "Fixture '{}' exited unexpectedly", name)?;
                if let Some(code) = exit_code {
                    write!(f, " with code {}", code)?;
                }
                if let Some(err) = stderr {
                    if !err.is_empty() {
                        write!(f, ": {}", err)?;
                    }
                }
                Ok(())
            }
            FixtureError::InvalidReadySignal { name, received } => {
                write!(
                    f,
                    "Fixture '{}' sent invalid ready signal: expected 'READY', got '{}'",
                    name, received
                )
            }
        }
    }
}

impl std::error::Error for FixtureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FixtureError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for FixtureError {
    fn from(err: io::Error) -> Self {
        FixtureError::Io(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    #[test]
    fn test_binary_not_found_display() {
        let err = FixtureError::BinaryNotFound {
            name: "hang_stdin_block".to_string(),
            path: "/path/to/binary".to_string(),
        };
        let msg = err.to_string();
        assert!(msg.contains("hang_stdin_block"));
        assert!(msg.contains("/path/to/binary"));
        assert!(msg.contains("cargo build"));
    }

    #[test]
    fn test_io_error_display() {
        let io_err = io::Error::new(io::ErrorKind::PermissionDenied, "access denied");
        let err = FixtureError::Io(io_err);
        let msg = err.to_string();
        assert!(msg.contains("I/O error"));
    }

    #[test]
    fn test_ready_timeout_display() {
        let err = FixtureError::ReadyTimeout {
            name: "hang_deadlock".to_string(),
            timeout_ms: 5000,
        };
        let msg = err.to_string();
        assert!(msg.contains("hang_deadlock"));
        assert!(msg.contains("5000ms"));
    }

    #[test]
    fn test_unexpected_exit_display() {
        let err = FixtureError::UnexpectedExit {
            name: "hang_futex".to_string(),
            exit_code: Some(1),
            stderr: Some("error message".to_string()),
        };
        let msg = err.to_string();
        assert!(msg.contains("hang_futex"));
        assert!(msg.contains("code 1"));
        assert!(msg.contains("error message"));
    }

    #[test]
    fn test_invalid_ready_signal_display() {
        let err = FixtureError::InvalidReadySignal {
            name: "hang_network".to_string(),
            received: "STARTED".to_string(),
        };
        let msg = err.to_string();
        assert!(msg.contains("hang_network"));
        assert!(msg.contains("STARTED"));
    }

    #[test]
    fn test_from_io_error() {
        let io_err = io::Error::new(io::ErrorKind::NotFound, "file not found");
        let err: FixtureError = io_err.into();
        assert!(matches!(err, FixtureError::Io(_)));
    }

    #[test]
    fn test_error_source() {
        let io_err = io::Error::new(io::ErrorKind::NotFound, "file not found");
        let err = FixtureError::Io(io_err);
        assert!(err.source().is_some());

        let err = FixtureError::ReadyTimeout {
            name: "test".to_string(),
            timeout_ms: 1000,
        };
        assert!(err.source().is_none());
    }
}
