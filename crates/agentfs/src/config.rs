// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for AgentFS mode setup.

use std::path::PathBuf;
use std::time::Duration;

/// Backstore specification for AgentFS.
///
/// Determines how file data is persisted during AgentFS operations.
#[derive(Debug, Clone, Default)]
pub enum BackstoreSpec {
    /// In-memory storage, data is lost when the session ends.
    #[default]
    InMemory,

    /// Host filesystem storage, data persists in a directory on the host.
    HostFs {
        /// Root directory for the backstore.
        root: PathBuf,
        /// Whether to prefer native snapshots when available.
        prefer_native: bool,
    },

    /// RAM disk storage with a size limit.
    RamDisk {
        /// Size limit in megabytes.
        size_mb: u32,
    },
}

impl BackstoreSpec {
    /// Returns a short label for this backstore type (for logging/display).
    pub fn label(&self) -> &'static str {
        match self {
            BackstoreSpec::InMemory => "inmemory",
            BackstoreSpec::HostFs { .. } => "hostfs",
            BackstoreSpec::RamDisk { .. } => "ramdisk",
        }
    }
}

/// Configuration for `AgentFsMode::setup()`.
#[derive(Debug, Clone)]
pub struct ModeConfig {
    /// Backstore configuration (InMemory, HostFs, RamDisk).
    pub backstore: BackstoreSpec,

    /// Base directory for test files (optional, will create temp dir if None).
    ///
    /// - For InterposeMode: this becomes the "lower dir" (read-only base)
    /// - For FuseMode: files are created under the mount point
    pub base_dir: Option<PathBuf>,

    /// Timeout for setup operations (daemon start, mount ready).
    pub timeout: Duration,

    /// Optional label for logging/debugging.
    pub label: Option<String>,

    /// FUSE-specific: run standalone (spawn agentfs-fuse-host) vs daemon mode.
    ///
    /// Default: true (standalone) - no sudo required, better for test iteration.
    pub fuse_standalone: bool,

    /// FUSE-specific: path to daemon socket (only used when fuse_standalone=false).
    pub daemon_socket: Option<PathBuf>,
}

impl Default for ModeConfig {
    fn default() -> Self {
        Self {
            backstore: BackstoreSpec::InMemory,
            base_dir: None,
            timeout: Duration::from_secs(30),
            label: None,
            fuse_standalone: true,
            daemon_socket: None,
        }
    }
}

impl ModeConfig {
    /// Creates a new ModeConfig with the specified backstore.
    pub fn with_backstore(backstore: BackstoreSpec) -> Self {
        Self {
            backstore,
            ..Default::default()
        }
    }

    /// Sets the timeout for setup operations.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets a label for logging/debugging.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets the base directory for test files.
    pub fn with_base_dir(mut self, base_dir: PathBuf) -> Self {
        self.base_dir = Some(base_dir);
        self
    }

    /// Configures FUSE mode to use standalone operation (default).
    pub fn fuse_standalone(mut self) -> Self {
        self.fuse_standalone = true;
        self.daemon_socket = None;
        self
    }

    /// Configures FUSE mode to use daemon-managed mounts.
    pub fn fuse_daemon(mut self, socket_path: PathBuf) -> Self {
        self.fuse_standalone = false;
        self.daemon_socket = Some(socket_path);
        self
    }
}
