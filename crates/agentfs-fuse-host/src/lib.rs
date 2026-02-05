// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS FUSE Host Library
//!
//! This crate provides the FUSE filesystem adapter for AgentFS, enabling
//! agent workspaces to be mounted as native filesystems on Linux (libfuse)
//! and macOS (macFUSE).
//!
//! # Architecture
//!
//! The crate is structured as:
//! - `adapter` module: The core FUSE adapter implementation (`AgentFsFuse`)
//! - CLI binary: A standalone `agentfs-fuse-host` command (main.rs)
//!
//! For the standalone `agentfs-fuse` binary distributed in `agent-harbor-fs`
//! packages, see the `agentfs-fuse` crate which re-exports this library.
//!
//! # Feature Flags
//!
//! - `fuse` (default): Enable FUSE support. Required on Linux/macOS.
//!
//! # Example
//!
//! ```ignore
//! use agentfs_fuse_host::AgentFsFuse;
//! use agentfs_core::FsConfig;
//!
//! let config = FsConfig::default();
//! let filesystem = AgentFsFuse::new(config)?;
//! // Use fuser::spawn_mount2 to mount the filesystem
//! ```

/// FUSE adapter module - maps FUSE operations to AgentFS Core calls.
#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
pub mod adapter;

// Re-export the main adapter type for convenience
#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
pub use adapter::AgentFsFuse;

// Re-export agentfs_core types that users will need
pub use agentfs_core::FsConfig;
