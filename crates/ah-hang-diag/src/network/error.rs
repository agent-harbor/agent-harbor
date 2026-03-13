// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for network diagnosis operations.
//!
//! This module defines the [`NetworkDiagError`] enum which covers all
//! error conditions that may occur during network socket enumeration
//! and diagnosis.

use std::fmt;

/// Errors that can occur during network diagnosis operations.
///
/// These errors cover the range of issues that may arise when
/// attempting to enumerate and inspect sockets for a process.
///
/// # Error Handling Strategy
///
/// - **ProcessNotFound**: The target process has exited; no further action needed.
/// - **PermissionDenied**: Retry with elevated privileges or skip this process.
/// - **Timeout**: Return partial results if available; may need more time.
/// - **IoError**: Log and retry; may indicate transient conditions.
/// - **ParseError**: Log for debugging; may indicate kernel version differences.
/// - **UnsupportedPlatform**: Use alternative methods or gracefully degrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkDiagError {
    /// The specified process was not found.
    ///
    /// This typically indicates that the process with the given PID
    /// has already terminated or never existed.
    ProcessNotFound(u32),

    /// Permission was denied when attempting to inspect the process.
    ///
    /// This can occur when:
    /// - The diagnosing process doesn't have sufficient privileges
    /// - Security modules (e.g., SELinux, AppArmor) restrict access
    /// - Container isolation prevents inspection
    PermissionDenied(String),

    /// The diagnostic operation exceeded its time budget.
    ///
    /// Network diagnosis can be time-consuming for processes with
    /// many sockets. When the budget is exceeded, partial results
    /// may be available.
    Timeout,

    /// An I/O error occurred during socket enumeration.
    ///
    /// This wraps system errors that occur when reading process
    /// information from `/proc` or calling system APIs.
    IoError(String),

    /// Failed to parse socket information.
    ///
    /// This can occur when:
    /// - The format of `/proc` files differs from expected (kernel version)
    /// - Socket information is malformed or incomplete
    ParseError(String),

    /// The current platform is not supported for network diagnosis.
    ///
    /// This error is returned when attempting to use network diagnosis
    /// features on a platform without a native implementation.
    UnsupportedPlatform,
}

impl NetworkDiagError {
    /// Creates an I/O error from a string message.
    pub fn io(msg: impl Into<String>) -> Self {
        NetworkDiagError::IoError(msg.into())
    }

    /// Creates a parse error from a string message.
    pub fn parse(msg: impl Into<String>) -> Self {
        NetworkDiagError::ParseError(msg.into())
    }

    /// Creates a permission denied error from a string message.
    pub fn permission(msg: impl Into<String>) -> Self {
        NetworkDiagError::PermissionDenied(msg.into())
    }

    /// Returns whether this error is retryable.
    ///
    /// Some errors (like timeouts or I/O errors) may succeed on retry,
    /// while others (like process not found) are permanent.
    pub fn is_retryable(&self) -> bool {
        match self {
            NetworkDiagError::ProcessNotFound(_) => false, // Process is gone
            NetworkDiagError::PermissionDenied(_) => false, // Won't change
            NetworkDiagError::Timeout => true,             // May succeed with more time
            NetworkDiagError::IoError(_) => true,          // May be transient
            NetworkDiagError::ParseError(_) => false,      // Unlikely to change
            NetworkDiagError::UnsupportedPlatform => false, // Platform won't change
        }
    }

    /// Returns whether this error indicates the process is no longer available.
    pub fn process_unavailable(&self) -> bool {
        matches!(self, NetworkDiagError::ProcessNotFound(_))
    }
}

impl fmt::Display for NetworkDiagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetworkDiagError::ProcessNotFound(pid) => {
                write!(f, "process not found: {}", pid)
            }
            NetworkDiagError::PermissionDenied(msg) => {
                write!(f, "permission denied: {}", msg)
            }
            NetworkDiagError::Timeout => {
                write!(f, "network diagnosis timeout exceeded")
            }
            NetworkDiagError::IoError(msg) => {
                write!(f, "I/O error: {}", msg)
            }
            NetworkDiagError::ParseError(msg) => {
                write!(f, "parse error: {}", msg)
            }
            NetworkDiagError::UnsupportedPlatform => {
                write!(f, "unsupported platform for network diagnosis")
            }
        }
    }
}

impl std::error::Error for NetworkDiagError {}

impl From<std::io::Error> for NetworkDiagError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => {
                // Could be either process not found or file not found
                // We'll use IoError and let the caller refine if needed
                NetworkDiagError::IoError(format!("not found: {}", err))
            }
            std::io::ErrorKind::PermissionDenied => {
                NetworkDiagError::PermissionDenied(err.to_string())
            }
            _ => NetworkDiagError::IoError(err.to_string()),
        }
    }
}

/// Conversion from the main DiagError type for interoperability.
impl From<crate::DiagError> for NetworkDiagError {
    fn from(err: crate::DiagError) -> Self {
        match err {
            crate::DiagError::ProcessNotFound(pid) => NetworkDiagError::ProcessNotFound(pid),
            crate::DiagError::PermissionDenied(msg) => NetworkDiagError::PermissionDenied(msg),
            crate::DiagError::Timeout => NetworkDiagError::Timeout,
            crate::DiagError::InspectionError(msg) => NetworkDiagError::IoError(msg),
            crate::DiagError::UnsupportedPlatform => NetworkDiagError::UnsupportedPlatform,
        }
    }
}

/// Conversion to the main DiagError type for interoperability.
impl From<NetworkDiagError> for crate::DiagError {
    fn from(err: NetworkDiagError) -> Self {
        match err {
            NetworkDiagError::ProcessNotFound(pid) => crate::DiagError::ProcessNotFound(pid),
            NetworkDiagError::PermissionDenied(msg) => crate::DiagError::PermissionDenied(msg),
            NetworkDiagError::Timeout => crate::DiagError::Timeout,
            NetworkDiagError::IoError(msg) => crate::DiagError::InspectionError(msg),
            NetworkDiagError::ParseError(msg) => {
                crate::DiagError::InspectionError(format!("parse error: {}", msg))
            }
            NetworkDiagError::UnsupportedPlatform => crate::DiagError::UnsupportedPlatform,
        }
    }
}
