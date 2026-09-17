// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for AgentHarborFS mode setup.

use std::path::PathBuf;
use std::time::Duration;

/// Backstore specification for AgentHarborFS.
///
/// Determines how file data is persisted during AgentHarborFS operations.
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

/// Configuration for `AgentHarborFsMode::setup()`.
#[derive(Debug, Clone)]
pub struct ModeConfig {
    /// Backstore configuration (InMemory, HostFs, RamDisk).
    pub backstore: BackstoreSpec,

    /// Base directory for the overlay lower layer (optional).
    ///
    /// When provided, both modes operate as overlay filesystems:
    /// - The `base_dir` becomes the **lower layer** (read-only base filesystem)
    /// - The `backstore` becomes the **upper layer** (where new/modified files are written)
    ///
    /// Files from the lower layer are visible and can be read. On first write,
    /// the file is copied to the upper layer (copy-up semantics).
    ///
    /// If `base_dir` is None, both modes operate without overlay:
    /// - InterposeMode: uses a new temp directory as the working directory
    /// - FuseMode: provides an empty filesystem starting point
    pub base_dir: Option<PathBuf>,

    /// Timeout for setup operations (daemon start, mount ready).
    pub timeout: Duration,

    /// Optional label for logging/debugging.
    pub label: Option<String>,

    /// FUSE-specific: run standalone (spawn agentharborfs-fuse-host) vs daemon mode.
    ///
    /// Default: true (standalone) - no sudo required, better for test iteration.
    pub fuse_standalone: bool,

    /// FUSE-specific: path to daemon socket (only used when fuse_standalone=false).
    pub daemon_socket: Option<PathBuf>,

    /// FSKit-specific: size of the sparse backing disk image in megabytes.
    ///
    /// FSKit requires a raw disk image as a backing store. Default is 50 MB,
    /// matching the size used in the reference shell test.
    pub sparse_device_size_mb: u32,

    /// FSKit-specific: whether to use the BumpAllocator backend for kernel-assisted I/O.
    ///
    /// When true, the FSKit extension's FsCore will be reconfigured after mount
    /// to use BumpAllocator mode backed by the raw device, enabling physical
    /// extent reporting for kernel-assisted I/O (blockmapFile).
    ///
    /// Default: false (InMemory mode).
    pub use_bump_allocator: bool,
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
            sparse_device_size_mb: 50,
            use_bump_allocator: false,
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

    /// Sets the sparse backing disk image size in megabytes (FSKit mode).
    pub fn with_sparse_device_size_mb(mut self, size_mb: u32) -> Self {
        self.sparse_device_size_mb = size_mb;
        self
    }

    /// Enables or disables BumpAllocator backend for kernel-assisted I/O (FSKit mode).
    pub fn with_bump_allocator(mut self, enabled: bool) -> Self {
        self.use_bump_allocator = enabled;
        self
    }
}
