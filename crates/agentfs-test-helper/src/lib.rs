// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem-agnostic test commands for AgentFS e2e testing.
//!
//! This crate provides a set of test commands that exercise filesystem operations
//! using raw libc calls. These commands are designed to be transport-agnostic and
//! can be used for both interpose-mode and FUSE-mode testing of AgentFS.
//!
//! # Module Organization
//!
//! - [`file_ops`] - Basic file operations (open, read, write, close)
//! - [`dir_ops`] - Directory operations (opendir, readdir, closedir)
//! - [`attr_ops`] - Attribute and metadata operations (stat, chmod, truncate, etc.)
//! - [`special`] - Namespace mutations and platform-specific tests
//!
//! # Usage
//!
//! Commands are typically invoked through a test helper binary that dispatches
//! to the appropriate function based on command-line arguments.

#![allow(clippy::disallowed_methods)]

use serde::{Deserialize, Serialize};

// Re-export modules
pub mod attr_ops;
pub mod dir_ops;
pub mod file_ops;
pub mod special;

/// Result type for test command execution.
///
/// This type is designed to be JSON-serializable for easy parsing by test harnesses.
/// Commands should return this type to communicate their success/failure status
/// along with any relevant output data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    /// Whether the command succeeded
    pub success: bool,

    /// Human-readable message describing the result
    pub message: String,

    /// Optional structured data from the command (JSON-serializable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,

    /// Error code if the command failed (typically errno)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<i32>,
}

impl CommandResult {
    /// Create a successful result with a message
    pub fn success(message: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
            data: None,
            error_code: None,
        }
    }

    /// Create a successful result with a message and data
    pub fn success_with_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            success: true,
            message: message.into(),
            data: Some(data),
            error_code: None,
        }
    }

    /// Create a failure result with a message
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
            data: None,
            error_code: None,
        }
    }

    /// Create a failure result with a message and error code
    pub fn failure_with_code(message: impl Into<String>, error_code: i32) -> Self {
        Self {
            success: false,
            message: message.into(),
            data: None,
            error_code: Some(error_code),
        }
    }

    /// Print the result as JSON to stdout
    pub fn print_json(&self) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            println!("{}", json);
        }
    }
}

/// List of all available test commands.
///
/// This is useful for displaying help information and for test harnesses
/// to enumerate available tests.
pub fn available_commands() -> Vec<&'static str> {
    // `mut` is needed on macOS where we push fsevents-test; unused on other platforms.
    #[allow(unused_mut)]
    let mut commands = vec![
        // File operations
        "basic-open",
        "large-file",
        "multiple-files",
        "inode64-test",
        "fopen-test",
        // Directory operations
        "directory-ops",
        // Attribute operations
        "readlink-test",
        "metadata-ops",
        // Special/namespace operations
        "namespace-ops",
        // Dirfd resolution tests (T25 series)
        "--test-t25-1",
        "--test-t25-2",
        "--test-t25-3",
        "--test-t25-4",
        "--test-t25-5",
        "--test-t25-6",
        "--test-t25-7",
        "--test-t25-8",
        "--test-t25-9",
        "--test-t25-10",
        "--test-t25-11",
        "--test-t25-12",
        "--test-t25-13",
        "--test-t25-14",
        "--test-t25-15",
        // Extended attributes, ACLs, and flags tests
        "test-xattr-roundtrip",
        "test-acl-operations",
        "test-file-flags",
        "test-copyfile-clonefile",
        "test-getattrlist",
        // Event notification tests
        "kqueue-doorbell-test",
        "collision-hygiene-test",
        "kevent-test",
        // Lifecycle tests
        "lifecycle-fd-close-test",
        "lifecycle-process-exit-test",
        "lifecycle-daemon-restart-test",
        // Misc
        "unicode-test",
        "dummy",
    ];

    #[cfg(target_os = "macos")]
    commands.push("fsevents-test");

    commands
}
