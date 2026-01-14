// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS mode implementations.
//!
//! This module contains implementations of the `AgentFsMode` trait for different
//! transport backends:
//!
//! - `InterposeMode`: DYLD_INSERT_LIBRARIES injection on macOS
//! - `FuseMode`: FUSE filesystem mount
//!
//! # Platform Support
//!
//! - **macOS**: Both interpose and FUSE modes are supported
//! - **Linux**: Only FUSE mode is supported

mod fuse;
mod interpose;

pub use fuse::FuseMode;
pub use interpose::InterposeMode;

// Re-export utility functions for macOS interpose mode
#[cfg(target_os = "macos")]
pub use interpose::{find_daemon_path, find_dylib_path};

// Re-export FUSE host path finder for tests
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use fuse::find_fuse_host_path;
