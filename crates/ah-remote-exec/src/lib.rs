// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSH remote execution abstraction for Agent Harbor.
//!
//! This crate provides a reusable abstraction for executing commands on remote hosts
//! via SSH. It supports multiple authentication methods, per-OS command dispatch,
//! ControlMaster connection multiplexing, and automatic retry of transient errors.
//!
//! # Features
//!
//! - **Multiple authentication methods**: SSH key files, passwords (via sshpass), or SSH agent
//! - **Per-OS command dispatch**: Automatic shell selection (bash/zsh/PowerShell)
//! - **ControlMaster support**: Connection multiplexing for improved performance
//! - **Transient error handling**: Automatic retry with configurable backoff
//! - **Mock executor**: For testing without actual SSH connections
//! - **File transfer**: SCP-based copy_to and copy_from operations
//!
//! # Architecture
//!
//! The crate is organized around the [`RemoteExecutor`] trait, which defines the
//! interface for remote command execution. Two implementations are provided:
//!
//! - [`SshRemoteExecutor`]: Real SSH implementation using system SSH client
//! - [`MockRemoteExecutor`]: Mock implementation for testing
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                     RemoteExecutor Trait                         │
//! │  exec() | copy_to() | copy_from() | is_reachable()              │
//! └─────────────────────────────────────────────────────────────────┘
//!                    ▲                          ▲
//!                    │                          │
//!     ┌──────────────┴──────────┐    ┌─────────┴───────────┐
//!     │   SshRemoteExecutor      │    │ MockRemoteExecutor  │
//!     │   - SSH/SCP execution    │    │ - Scripted responses│
//!     │   - ControlMaster        │    │ - Command recording │
//!     │   - Auth methods         │    │ - Error simulation  │
//!     └──────────────────────────┘    └─────────────────────┘
//! ```
//!
//! # Quick Start
//!
//! ## Basic Remote Execution
//!
//! ```ignore
//! use ah_remote_exec::{SshRemoteExecutor, RemoteHost, SshConfig, RemoteExecutor};
//! use ah_domain_types::OperatingSystem;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! // Configure the remote host
//! let host = RemoteHost::with_key_file(
//!     "server.example.com",
//!     "admin",
//!     "/home/admin/.ssh/id_ed25519",
//!     OperatingSystem::Linux,
//! );
//!
//! // Create the executor (starts ControlMaster if enabled)
//! let executor = SshRemoteExecutor::new(host, SshConfig::for_testing()).await?;
//!
//! // Execute a command
//! let output = executor.exec("uname -a", Duration::from_secs(30)).await?;
//! println!("Kernel: {}", output.stdout);
//!
//! // Check if host is reachable
//! if executor.is_reachable(Duration::from_secs(5)).await? {
//!     println!("Host is up!");
//! }
//! # Ok::<(), ah_remote_exec::RemoteExecError>(())
//! # });
//! ```
//!
//! ## Testing with Mock Executor
//!
//! ```
//! use ah_remote_exec::{MockRemoteExecutor, ScriptedResponse, RemoteExecutor};
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let mut mock = MockRemoteExecutor::new("test-host", "testuser");
//!
//! // Script expected responses
//! mock.script_response("uname -a", ScriptedResponse::success("Linux test-host 5.15.0"));
//! mock.script_response("bad_cmd", ScriptedResponse::failure(127, "command not found"));
//!
//! // Execute commands
//! let output = mock.exec("uname -a", Duration::from_secs(30)).await.unwrap();
//! assert_eq!(output.stdout, "Linux test-host 5.15.0");
//!
//! // Verify command was executed
//! assert!(mock.was_executed("uname -a"));
//! # });
//! ```
//!
//! # Authentication Methods
//!
//! The crate supports three authentication methods via [`AuthMethod`]:
//!
//! ## SSH Key File
//!
//! ```ignore
//! let host = RemoteHost::with_key_file(
//!     "server.example.com",
//!     "admin",
//!     "/path/to/id_ed25519",
//!     OperatingSystem::Linux,
//! );
//! ```
//!
//! ## Password (via sshpass)
//!
//! ```ignore
//! let host = RemoteHost::with_password(
//!     "server.example.com",
//!     "admin",
//!     "password123",
//!     OperatingSystem::Linux,
//! );
//! ```
//!
//! ## SSH Agent
//!
//! ```ignore
//! let host = RemoteHost::with_agent(
//!     "server.example.com",
//!     "admin",
//!     OperatingSystem::Linux,
//! );
//! ```
//!
//! # ControlMaster
//!
//! SSH ControlMaster allows multiple SSH sessions to share a single TCP connection,
//! significantly reducing connection overhead. This is especially useful when
//! executing many commands in sequence.
//!
//! ControlMaster is enabled by default in [`SshConfig`] and can be disabled:
//!
//! ```ignore
//! let config = SshConfig {
//!     use_control_master: false,
//!     ..SshConfig::default()
//! };
//! ```
//!
//! # Error Handling
//!
//! The crate provides detailed error types via [`RemoteExecError`]:
//!
//! - `ConnectionFailed`: SSH connection could not be established
//! - `AuthenticationFailed`: Authentication was rejected
//! - `CommandFailed`: Command executed but returned non-zero exit
//! - `CommandTimeout`: Command exceeded the timeout
//! - `FileCopyFailed`: SCP transfer failed
//! - `TransientError`: Temporary error that may succeed on retry
//!
//! Transient errors are automatically retried based on [`RetryConfig`]:
//!
//! ```ignore
//! let config = SshConfig {
//!     retry: RetryConfig {
//!         max_attempts: 3,
//!         backoff: Duration::from_secs(2),
//!         exponential_backoff: true,
//!         max_backoff: Duration::from_secs(30),
//!     },
//!     ..SshConfig::default()
//! };
//! ```
//!
//! # Per-OS Command Dispatch
//!
//! Commands are automatically wrapped for the target operating system:
//!
//! - **Linux**: `bash -lc 'command'`
//! - **macOS**: `zsh -lc 'command'`
//! - **Windows**: `powershell -NoProfile -Command "command"`
//!
//! This ensures consistent execution environments across different operating systems.
//!
//! # References
//!
//! - OpenSSH documentation: <https://www.openssh.com/manual.html>
//! - SSH ControlMaster: <https://man.openbsd.org/ssh_config.5#ControlMaster>
//! - sshpass: <https://linux.die.net/man/1/sshpass>

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod config;
pub mod control_master;
pub mod error;
pub mod events;
pub mod executor;
pub mod mock;
pub mod pinned;
pub mod ssh;
pub mod streamlocal;

/// Reusable test fixtures (local sshd, …). Compiled only when the
/// `test-support` feature is enabled.
#[cfg(feature = "test-support")]
pub mod test_support;

// Re-export commonly used types at the crate root for convenience.
pub use config::{AuthMethod, RemoteHost, RetryConfig, SshConfig};
pub use control_master::ControlMaster;
pub use error::{RemoteExecError, Result};
pub use events::RemoteExecEvent;
pub use executor::{ExecOptions, ExecOutput, RemoteExecutor};
pub use mock::{MockRemoteExecutor, ScriptedResponse};
pub use pinned::{PinnedSshTarget, StdioOutput};
pub use ssh::SshRemoteExecutor;
pub use streamlocal::{StreamLocalForward, build_streamlocal_forward_argv};

// Re-export domain types that are part of our public API.
pub use ah_domain_types::{OperatingSystem, Tag};
