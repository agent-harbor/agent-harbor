// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS FUSE Host Library
//!
//! This crate provides the FUSE filesystem adapter for AgentHarborFS, enabling
//! agent workspaces to be mounted as native filesystems on Linux (libfuse)
//! and macOS (macFUSE).
//!
//! # Architecture
//!
//! The crate is structured as:
//! - `adapter` module: The core FUSE adapter implementation (`AgentHarborFsFuse`)
//! - CLI binary: A standalone `agentharborfs-fuse-host` command (main.rs)
//!
//! For the standalone `agentharborfs-fuse` binary distributed in `agent-harbor-fs`
//! packages, see the `agentharborfs-fuse` crate which re-exports this library.
//!
//! # Feature Flags
//!
//! - `fuse` (default): Enable FUSE support. Required on Linux/macOS.
//!
//! # Example
//!
//! ```ignore
//! use agentharborfs_fuse_host::AgentHarborFsFuse;
//! use agentharborfs_core::FsConfig;
//!
//! let config = FsConfig::default();
//! let filesystem = AgentHarborFsFuse::new(config)?;
//! // Use fuser::spawn_mount2 to mount the filesystem
//! ```

/// FUSE adapter module - maps FUSE operations to AgentHarborFS Core calls.
#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
pub mod adapter;

// Re-export the main adapter type for convenience
#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
pub use adapter::AgentHarborFsFuse;

/// Making the setuid `fusermount3` reachable before an unprivileged mount.
/// Shared by every FUSE mount this crate makes (the host's main mount and the
/// branch view).
#[cfg(target_os = "linux")]
pub mod fusermount;

/// The options every mount has.
#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
pub mod mount_options;

/// Mounting a core that another transport of the same process also serves.
#[cfg(all(feature = "fuse", target_os = "linux"))]
pub mod branch_view;

// Re-export agentharborfs_core types that users will need
pub use agentharborfs_core::FsConfig;
