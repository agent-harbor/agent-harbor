// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS - High-level client library with transport abstraction.
//!
//! This crate provides a unified interface for interacting with AgentHarborFS,
//! abstracting over different transport backends:
//!
//! - **Interpose mode**: DYLD_INSERT_LIBRARIES injection on macOS
//! - **FUSE mode**: User-space filesystem on Linux and macOS (macFUSE/FUSE-T)
//! - **FSKit mode**: Apple's native user-space filesystem framework (macOS 15.4+)
//!
//! # Overview
//!
//! The main abstraction is the [`AgentHarborFsMode`] trait, which defines the contract
//! for transport backends. Each mode provides:
//!
//! - `setup()` - Initialize the AgentHarborFS environment
//! - `execute_command()` - Run a command in the AgentHarborFS context
//! - `teardown()` - Clean up resources
//! - `supports()` - Query capability support
//!
//! # Usage
//!
//! ```ignore
//! use agentharborfs::{AgentHarborFsMode, ModeConfig, Transport, requested_transport};
//! use agentharborfs::modes::{InterposeMode, FuseMode, FSKitMode};
//!
//! // Select transport based on environment variable or platform default
//! let transport = requested_transport();
//!
//! let mode: Box<dyn AgentHarborFsMode> = match transport {
//!     Transport::Interpose => Box::new(InterposeMode::new()),
//!     Transport::Fuse => Box::new(FuseMode::new()),
//!     Transport::FSKit => Box::new(FSKitMode::new()),
//! };
//!
//! let config = ModeConfig::default();
//! let result = mode.setup(&config).await?;
//! let output = mode.execute_command("ls", &["-la"], &result.working_dir).await?;
//! mode.teardown().await?;
//! ```
//!
//! # Capabilities
//!
//! Different modes support different capabilities. Use [`AgentHarborFsMode::supports()`]
//! to check for capability support before using capability-dependent features:
//!
//! ```ignore
//! use agentharborfs::Capability;
//!
//! if mode.supports(Capability::Ioctl) {
//!     // Run ioctl-based operations
//! } else {
//!     // Use alternative approach or skip
//! }
//! ```
//!
//! # Platform Support
//!
//! | Platform | Interpose | FUSE | FSKit |
//! |----------|-----------|------|-------|
//! | macOS    | Yes       | Yes (macFUSE or FUSE-T) | Yes (macOS 15.4+) |
//! | Linux    | No        | Yes (libfuse) | No |
//! | Windows  | No        | Planned (WinFSP) | No |

pub mod capability;
pub mod config;
pub mod error;
pub mod hdiutil;
pub mod mode;
pub mod modes;
pub mod output;
pub mod pool;
pub mod transport;

// Re-export key types at crate root for convenience
pub use capability::Capability;
pub use config::{BackstoreSpec, ModeConfig};
pub use error::AgentHarborFsError;
pub use mode::AgentHarborFsMode;
pub use modes::{FSKitMode, FuseMode, InterposeMode, WinFspMode};
pub use output::{CommandOutput, SetupResult};
pub use transport::{ENV_TRANSPORT, Transport, requested_transport};
