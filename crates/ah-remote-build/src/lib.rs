// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote build execution for multi-OS VM fleets.
//!
//! This crate provides functionality for executing builds and tests on remote VMs
//! after synchronizing source code via Mutagen. It supports per-OS build profiles,
//! environment variable forwarding, and comprehensive logging.
//!
//! # Overview
//!
//! The crate integrates with:
//! - `ah-remote-exec`: For SSH command execution on remote hosts
//! - `ah-mutagen-sync`: For file synchronization before builds
//! - `ah-domain-types`: For operating system and tag types
//!
//! # Features
//!
//! - **Per-OS build profiles**: Different build commands for Linux, macOS, Windows
//! - **Nix dev shell support**: Uses project's Nix flake for reproducible builds
//! - **Incremental builds**: Mutagen keeps target/ directory in sync
//! - **Environment forwarding**: Pass env vars to remote build commands
//! - **Host overrides**: Customize builds for specific hosts
//! - **Comprehensive logging**: Each build/test creates a unique log file
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                     Remote Build Workflow                           │
//! │                                                                     │
//! │  RemoteBuildConfig    RemoteBuild         BuildResult/TestResult    │
//! │        │                  │                        │                │
//! │        ▼                  ▼                        ▼                │
//! │   ┌─────────┐      ┌─────────────┐         ┌─────────────┐         │
//! │   │ Profile │ ───▶ │   build()   │ ───────▶│  exit_code  │         │
//! │   │  Linux  │      │   test()    │         │  duration   │         │
//! │   │  macOS  │      └─────────────┘         │  log_path   │         │
//! │   │ Windows │            │                 │  stdout     │         │
//! │   └─────────┘            │                 │  stderr     │         │
//! │                          ▼                 └─────────────┘         │
//! │                   ┌─────────────┐                                   │
//! │                   │ Mutagen     │                                   │
//! │                   │   flush()   │                                   │
//! │                   └─────────────┘                                   │
//! │                          │                                          │
//! │                          ▼                                          │
//! │                   ┌─────────────┐                                   │
//! │                   │ SSH exec    │                                   │
//! │                   │ via ah-     │                                   │
//! │                   │ remote-exec │                                   │
//! │                   └─────────────┘                                   │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Quick Start
//!
//! ## Execute a Build
//!
//! ```ignore
//! use ah_remote_build::{RemoteBuild, RemoteBuildConfig};
//! use ah_remote_exec::{RemoteHost, SshRemoteExecutor, SshConfig};
//! use ah_domain_types::OperatingSystem;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! let host = RemoteHost::with_key_file(
//!     "linux-vm",
//!     "user",
//!     "/path/to/key",
//!     OperatingSystem::Linux,
//! );
//!
//! let executor = SshRemoteExecutor::new(host.clone(), SshConfig::for_testing()).await?;
//! let config = RemoteBuildConfig::default();
//!
//! let remote_build = RemoteBuild::without_sync(
//!     Box::new(executor),
//!     host,
//!     "~/workspace/my-project",
//!     config,
//! );
//!
//! let result = remote_build.build(Duration::from_secs(600)).await?;
//! if result.is_success() {
//!     println!("Build succeeded!");
//! } else {
//!     println!("Build failed. See log: {}", result.log_path.display());
//! }
//! # Ok::<(), ah_remote_build::RemoteBuildError>(())
//! # });
//! ```
//!
//! ## Per-OS Build Profiles
//!
//! | OS      | Default Build Command                        |
//! |---------|----------------------------------------------|
//! | Linux   | `nix develop --command cargo build`          |
//! | macOS   | `nix develop --command cargo build`          |
//! | Windows | `cargo build` (pre-installed rustup)         |
//!
//! ## Configuration File (TOML)
//!
//! ```toml
//! project-name = "my-project"
//! log-dir = "logs/remote-builds"
//! build-timeout-secs = 600
//! test-timeout-secs = 600
//!
//! [profiles.linux]
//! build-command = "nix develop --command cargo build"
//! test-command = "nix develop --command cargo test"
//! env = { RUST_BACKTRACE = "1" }
//!
//! [profiles.windows]
//! build-command = "cargo build"
//! test-command = "cargo test"
//!
//! [[host-overrides]]
//! host = "special-linux-vm"
//! build-command = "make build"
//! ```
//!
//! # Log File Pattern
//!
//! Following the project's test writing guidelines:
//! - Each build/test creates a unique log file
//! - On success: minimal output to console
//! - On failure: print path and size of log file
//!
//! Log files are named: `{operation}_{host}_{timestamp}_{uuid}.log`
//!
//! # References
//!
//! - Nix develop: <https://nixos.org/manual/nix/stable/command-ref/new-cli/nix3-develop>
//! - Cargo build: <https://doc.rust-lang.org/cargo/commands/cargo-build.html>
//! - Mutagen: <https://mutagen.io/>

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod build;
pub mod config;
pub mod error;
pub mod events;
pub mod result;

// Re-export commonly used types at the crate root for convenience.
pub use build::RemoteBuild;
pub use config::{
    BuildProfile, DEFAULT_BUILD_COMMAND_LINUX, DEFAULT_BUILD_COMMAND_MACOS,
    DEFAULT_BUILD_COMMAND_WINDOWS, DEFAULT_BUILD_TIMEOUT_SECS, DEFAULT_FLUSH_TIMEOUT_SECS,
    DEFAULT_TEST_TIMEOUT_SECS, HostOverride, RemoteBuildConfig,
};
pub use error::{RemoteBuildError, Result};
pub use events::{BuildKind, OutputStream, RemoteBuildEvent, RemoteBuildEventSender};
pub use result::{BuildResult, TestResult};

// Re-export domain types that are part of our public API.
pub use ah_domain_types::OperatingSystem;
