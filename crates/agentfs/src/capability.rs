// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability detection for AgentFS transport backends.
//!
//! Different transport backends (interpose vs FUSE) and FUSE implementations
//! (macFUSE vs FUSE-T) support different capabilities. This module provides
//! a unified way to query capability support at runtime.

/// Capabilities that may vary between AgentFS transport backends.
///
/// Use `AgentFsMode::supports(capability)` to check if a specific capability
/// is available in the current mode before using capability-dependent features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// ioctl support for control operations.
    ///
    /// - Interpose mode: Always supported (native syscalls)
    /// - FUSE mode with macFUSE: Supported
    /// - FUSE mode with FUSE-T: Not supported (FUSE-T limitation)
    Ioctl,

    /// Memory-mapped file I/O (mmap).
    ///
    /// - Interpose mode: Always supported (native syscalls)
    /// - FUSE mode: May have limitations depending on implementation
    Mmap,

    /// Extended attributes (xattr).
    ///
    /// - Interpose mode: Always supported
    /// - FUSE mode: Supported on both macFUSE and FUSE-T
    Xattr,

    /// File locking (flock, fcntl locks).
    ///
    /// - Interpose mode: Always supported
    /// - FUSE mode: Supported with some limitations
    Locking,

    /// kqueue/FSEvents for file system notifications.
    ///
    /// - Interpose mode: Always supported (native)
    /// - FUSE mode: May have limitations
    FsEvents,

    /// Symbolic link operations.
    ///
    /// - All modes: Supported
    Symlink,

    /// Hard link operations.
    ///
    /// - All modes: Supported
    Hardlink,

    /// FIFO (named pipe) operations.
    ///
    /// - All modes: Supported
    Fifo,

    /// Socket file operations.
    ///
    /// - All modes: Supported
    Socket,

    /// Device file operations (block/char devices).
    ///
    /// - All modes: Limited support (typically read-only or simulated)
    Device,

    /// 64-bit inode numbers.
    ///
    /// - All modes: Supported on modern macOS
    Inode64,
}

impl Capability {
    /// Returns a human-readable description of this capability.
    pub fn description(&self) -> &'static str {
        match self {
            Capability::Ioctl => "ioctl system calls for control operations",
            Capability::Mmap => "memory-mapped file I/O",
            Capability::Xattr => "extended file attributes",
            Capability::Locking => "file locking (flock/fcntl)",
            Capability::FsEvents => "filesystem event notifications (kqueue/FSEvents)",
            Capability::Symlink => "symbolic links",
            Capability::Hardlink => "hard links",
            Capability::Fifo => "named pipes (FIFOs)",
            Capability::Socket => "Unix domain sockets",
            Capability::Device => "device files",
            Capability::Inode64 => "64-bit inode numbers",
        }
    }
}
