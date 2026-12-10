// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS Core — Cross-platform filesystem core implementation
//!
//! This crate provides the core VFS, snapshots, branches, and storage
//! functionality for AgentHarborFS, with platform adapters providing the glue.

pub mod config;
pub mod error;
pub mod platform;
pub mod types;

// Re-export key types for convenience
pub use config::{
    BackstoreMode, CachePolicy, CaseSensitivity, FsConfig, FsLimits, MaterializationMode,
    MemoryPolicy, OutsideWorkspacePolicy, PathPolicyConfig,
};
pub use error::FsError;
pub use types::*;

// Core implementation modules
pub mod archive;
pub mod bump_allocator;
#[cfg(unix)]
pub(crate) mod caller_credentials;
pub(crate) mod casefold;
pub mod copy_up_stats;
pub mod device_allocator;
pub(crate) mod node_tables;
pub mod overlay;
pub mod path_classify;
pub(crate) mod persist;
pub(crate) mod persistence;
pub mod reflink;
pub mod session_backstore;
pub mod storage;
pub mod vfs;
#[cfg(windows)]
pub mod win_host_object;
pub mod workspace;

// Re-export main types
pub use vfs::{DirfdMapping, FsCore, PID, PathCategory};

// Test-only mock implementations
#[cfg(test)]
pub mod testing;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod test_export;

#[cfg(test)]
mod test_materialization;
