// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core type definitions for AgentFS

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Opaque snapshot identifier (ULID-like)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SnapshotId(pub [u8; 16]);

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Convert to base32hex string (ULID format)
        let mut s = String::with_capacity(26);
        for &byte in &self.0 {
            s.push_str(&format!("{:02x}", byte));
        }
        f.write_str(&s)
    }
}

impl FromStr for SnapshotId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 32 {
            return Err("Invalid length".to_string());
        }

        let mut bytes = [0u8; 16];
        for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
            if chunk.len() != 2 {
                return Err("Invalid hex".to_string());
            }
            bytes[i] =
                u8::from_str_radix(std::str::from_utf8(chunk).map_err(|_| "Invalid UTF-8")?, 16)
                    .map_err(|_| "Invalid hex digit")?;
        }

        Ok(SnapshotId(bytes))
    }
}

/// Content-addressed AgentFS snapshot identifier.
///
/// The task-management REST surface uses this identifier in addition to local
/// `SnapshotId`s so snapshots can be verified and compared across machines.
/// The wire form follows
/// `ah1s:<algorithm>:<lowercase-rfc4648-base32-root-hash>[:<size-bytes>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFsSnapshotIdentifier {
    pub algorithm: String,
    pub root_hash: String,
    pub size_bytes: Option<u64>,
}

impl AgentFsSnapshotIdentifier {
    pub const PREFIX: &'static str = "ah1s";
    pub const BLAKE3_ALGORITHM: &'static str = "b3";

    pub fn blake3(root_hash: impl Into<String>, size_bytes: u64) -> Result<Self, String> {
        let identifier = Self {
            algorithm: Self::BLAKE3_ALGORITHM.to_string(),
            root_hash: root_hash.into(),
            size_bytes: Some(size_bytes),
        };
        identifier.validate()?;
        Ok(identifier)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.algorithm != Self::BLAKE3_ALGORITHM {
            return Err(format!(
                "unsupported snapshot identifier algorithm: {}",
                self.algorithm
            ));
        }

        if self.root_hash.is_empty() {
            return Err("snapshot identifier root hash is empty".to_string());
        }

        if self.root_hash.bytes().any(|byte| !matches!(byte, b'a'..=b'z' | b'2'..=b'7')) {
            return Err(
                "snapshot identifier root hash must be lowercase RFC4648 base32 without padding"
                    .to_string(),
            );
        }

        Ok(())
    }
}

impl fmt::Display for AgentFsSnapshotIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.size_bytes {
            Some(size_bytes) => write!(
                f,
                "{}:{}:{}:{}",
                Self::PREFIX,
                self.algorithm,
                self.root_hash,
                size_bytes
            ),
            None => write!(f, "{}:{}:{}", Self::PREFIX, self.algorithm, self.root_hash),
        }
    }
}

impl FromStr for AgentFsSnapshotIdentifier {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = value.split(':').collect();
        if !(3..=4).contains(&parts.len()) {
            return Err("snapshot identifier must be ah1s:<algo>:<root-hash>[:<size>]".to_string());
        }
        if parts[0] != Self::PREFIX {
            return Err("snapshot identifier must start with ah1s".to_string());
        }

        let size_bytes = if parts.len() == 4 {
            Some(
                parts[3]
                    .parse::<u64>()
                    .map_err(|_| "snapshot identifier size must be a base10 u64".to_string())?,
            )
        } else {
            None
        };

        let identifier = Self {
            algorithm: parts[1].to_string(),
            root_hash: parts[2].to_string(),
            size_bytes,
        };
        identifier.validate()?;
        Ok(identifier)
    }
}

/// Verifiable metadata for an AgentFS snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFsSnapshotMetadata {
    pub id: SnapshotId,
    pub name: Option<String>,
    pub created_at_unix_ms: u64,
    pub root_hash: String,
    pub content_identifier: AgentFsSnapshotIdentifier,
    pub size_bytes: u64,
}

impl SnapshotId {
    pub fn new() -> Self {
        Self(Self::generate_ulid())
    }

    fn generate_ulid() -> [u8; 16] {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;

        // Simple ULID-like generation: timestamp + random bytes
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&now.to_be_bytes());
        // For simplicity, use a counter for the remaining bytes
        // In production, this should use proper randomness
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        bytes[8..16].copy_from_slice(&count.to_be_bytes());
        bytes
    }
}

impl Default for SnapshotId {
    fn default() -> Self {
        Self::new()
    }
}

/// Opaque branch identifier
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BranchId(pub u64);

impl std::fmt::Display for BranchId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Output exactly 16 hex characters (zero-padded)
        write!(f, "{:016x}", self.0)
    }
}

impl std::str::FromStr for BranchId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 16 {
            return Err(format!(
                "Invalid length: expected 16 hex characters, got {}",
                s.len()
            ));
        }

        let id = u64::from_str_radix(s, 16).map_err(|e| format!("Invalid hex digit: {}", e))?;

        Ok(BranchId(id))
    }
}

impl BranchId {
    pub fn new() -> Self {
        Self(Self::generate_id())
    }

    fn generate_id() -> u64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;

        // Simple ID generation: timestamp in high bits + counter in low bits
        // For simplicity, use a counter for uniqueness
        // In production, this should use proper randomness
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);

        // Combine timestamp (upper 32 bits) with counter (lower 32 bits)
        ((now & 0xFFFFFFFF) << 32) | (count & 0xFFFFFFFF)
    }

    /// Special default branch ID for the initial branch
    pub const DEFAULT: BranchId = BranchId(0);
}

impl Default for BranchId {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Branch information
#[derive(Clone, Debug)]
pub struct BranchInfo {
    pub id: BranchId,
    pub parent: Option<SnapshotId>,
    pub name: Option<String>,
    /// The materialization mode used when this branch was created.
    /// See [AgentFS.md §Overlay Materialization Modes] for semantics.
    pub materialization_mode: crate::config::MaterializationMode,
    /// Whether this branch is "sealed" from lower layer visibility.
    /// When true (Eager/CloneEager modes), files not in the upper layer are NOT visible.
    pub sealed_from_lower: bool,
}

/// Opaque handle identifier
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HandleId(pub u64);

impl HandleId {
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// File timestamps
#[derive(Clone, Copy, Debug)]
pub struct FileTimes {
    pub atime: i64,
    pub atime_nsec: u32,
    pub mtime: i64,
    pub mtime_nsec: u32,
    pub ctime: i64,
    pub ctime_nsec: u32,
    pub birthtime: i64,
    pub birthtime_nsec: u32,
}

/// File permissions
#[derive(Clone, Debug, PartialEq)]
pub struct FileMode {
    pub read: bool,
    pub write: bool,
    pub exec: bool,
}

/// Additional metadata describing non-regular files
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpecialNodeKind {
    Fifo,
    CharDevice { dev: u64 },
    BlockDevice { dev: u64 },
    Socket,
}

impl SpecialNodeKind {
    pub fn rdev(&self) -> u64 {
        match self {
            SpecialNodeKind::Fifo | SpecialNodeKind::Socket => 0,
            SpecialNodeKind::CharDevice { dev } | SpecialNodeKind::BlockDevice { dev } => *dev,
        }
    }
}

/// File attributes
#[derive(Clone, Debug)]
pub struct Attributes {
    pub len: u64,
    pub times: FileTimes,
    pub uid: u32,
    pub gid: u32,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub special_kind: Option<SpecialNodeKind>,
    pub nlink: u32,
    pub mode_user: FileMode,
    pub mode_group: FileMode,
    pub mode_other: FileMode,
    pub mode_bits: u32,
}

impl Attributes {
    /// Convert the mode fields to a numeric Unix mode
    pub fn mode(&self) -> u32 {
        use crate::platform;

        let mut mode = self.mode_bits & 0o7000;

        // Add file type
        if self.is_dir {
            mode |= platform::S_IFDIR;
        } else if self.is_symlink {
            mode |= platform::S_IFLNK;
        } else if let Some(kind) = &self.special_kind {
            mode |= match kind {
                SpecialNodeKind::Fifo => platform::S_IFIFO,
                SpecialNodeKind::CharDevice { .. } => platform::S_IFCHR,
                SpecialNodeKind::BlockDevice { .. } => platform::S_IFBLK,
                SpecialNodeKind::Socket => platform::S_IFSOCK,
            };
        } else {
            mode |= platform::S_IFREG;
        }

        // Add permissions
        if self.mode_user.read {
            mode |= platform::S_IRUSR;
        }
        if self.mode_user.write {
            mode |= platform::S_IWUSR;
        }
        if self.mode_user.exec {
            mode |= platform::S_IXUSR;
        }

        if self.mode_group.read {
            mode |= platform::S_IRGRP;
        }
        if self.mode_group.write {
            mode |= platform::S_IWGRP;
        }
        if self.mode_group.exec {
            mode |= platform::S_IXGRP;
        }

        if self.mode_other.read {
            mode |= platform::S_IROTH;
        }
        if self.mode_other.write {
            mode |= platform::S_IWOTH;
        }
        if self.mode_other.exec {
            mode |= platform::S_IXOTH;
        }

        mode
    }

    pub fn rdev(&self) -> u64 {
        self.special_kind.as_ref().map(|k| k.rdev()).unwrap_or(0)
    }
}

/// Directory entry information
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub len: u64,
}

/// Extended attribute entry
#[derive(Clone, Debug)]
pub struct XattrEntry {
    pub name: String,
    pub value: Vec<u8>,
}

/// Stream specification (for ADS)
#[derive(Clone, Debug)]
pub struct StreamSpec {
    pub name: String,
}

/// File open options
#[derive(Clone, Debug, Default)]
pub struct OpenOptions {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub truncate: bool,
    pub append: bool,
    pub share: Vec<ShareMode>,
    pub stream: Option<String>,
}

/// Share mode for Windows compatibility
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareMode {
    Read,
    Write,
    Delete,
}

/// Lock kind for byte-range locking
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockKind {
    Shared,
    Exclusive,
}

/// Byte range lock specification
#[derive(Clone, Copy, Debug)]
pub struct LockRange {
    pub offset: u64,
    pub len: u64,
    pub kind: LockKind,
}

/// Fallocate mode (optional operation)
#[derive(Clone, Copy, Debug)]
pub enum FallocateMode {
    Allocate,
    PunchHole,
}

/// Content identifier for storage backend
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentId(pub u64);

impl ContentId {
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// Event kinds for filesystem change notifications
#[cfg(feature = "events")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    Created {
        path: String,
    },
    Removed {
        path: String,
    },
    Modified {
        path: String,
    },
    Renamed {
        from: String,
        to: String,
    },
    BranchCreated {
        id: BranchId,
        name: Option<String>,
    },
    SnapshotCreated {
        id: SnapshotId,
        name: Option<String>,
    },
}

/// Event sink trait for receiving filesystem change notifications
#[cfg(feature = "events")]
pub trait EventSink: Send + Sync {
    fn on_event(&self, evt: &EventKind);
}

/// Opaque event subscription identifier
#[cfg(feature = "events")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubscriptionId(pub u64);

#[cfg(feature = "events")]
impl SubscriptionId {
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// Filesystem statistics
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsStats {
    pub branches: u32,
    pub snapshots: u32,
    pub open_handles: u32,
    pub bytes_in_memory: u64,
    pub bytes_spilled: u64,
}

/// Lower filesystem provider trait for overlay mode
/// This trait defines the interface to read from the underlying ("lower") filesystem
/// when no upper entry exists in the overlay branch.
#[cfg_attr(test, mockall::automock)]
pub trait LowerFs: Send + Sync {
    /// Get attributes for a path in the lower filesystem
    fn stat(&self, abs_path: &std::path::Path) -> crate::error::FsResult<Attributes>;

    /// Open a file for read-only access in the lower filesystem
    fn open_ro(
        &self,
        abs_path: &std::path::Path,
    ) -> crate::error::FsResult<Box<dyn std::io::Read + Send>>;

    /// List directory contents in the lower filesystem
    fn readdir(&self, abs_dir: &std::path::Path) -> crate::error::FsResult<Vec<DirEntry>>;

    /// Read symbolic link target in the lower filesystem
    fn readlink(&self, abs_path: &std::path::Path) -> crate::error::FsResult<std::path::PathBuf>;

    /// Get extended attribute from the lower filesystem
    fn getxattr(&self, abs_path: &std::path::Path, name: &str) -> crate::error::FsResult<Vec<u8>>;

    /// List extended attributes from the lower filesystem
    fn listxattr(&self, abs_path: &std::path::Path) -> crate::error::FsResult<Vec<String>>;
}

/// Backstore trait for managing upper layer storage
/// The backstore manages the storage location for copied-up files in overlay mode.
pub trait Backstore: Send + Sync {
    /// Check if this backstore supports native snapshots (e.g., APFS, ZFS, Btrfs)
    fn supports_native_snapshots(&self) -> bool;

    /// Create a native snapshot of the backstore if supported
    fn snapshot_native(&self, snapshot_name: &str) -> crate::error::FsResult<()>;

    /// Check if this backstore supports native reflink/clone operations
    fn supports_native_reflink(&self) -> bool;

    /// Create a reflink/clone of a file within the backstore
    fn reflink(
        &self,
        from_path: &std::path::Path,
        to_path: &std::path::Path,
    ) -> crate::error::FsResult<()>;

    /// Get the root path of this backstore
    fn root_path(&self) -> std::path::PathBuf;

    /// Get the mount point of this backstore (for RAM disk backstores)
    fn mount_point(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Downcast to concrete type for testing/advanced operations
    fn as_any(&self) -> &dyn std::any::Any;

    /// Materialize overlay files using clonefile for snapshot persistence
    /// This creates a persistent copy of upper layer files using filesystem-native CoW
    fn snapshot_clonefile_materialize(
        &self,
        snapshot_name: &str,
        upper_files: &[(std::path::PathBuf, std::path::PathBuf)],
    ) -> crate::error::FsResult<()>;

    // -------------------------------------------------------------------------
    // Materialization support methods (used by Eager/CloneEager modes)
    // -------------------------------------------------------------------------

    /// Create a directory in the backstore at the given relative path.
    /// Creates parent directories as needed.
    fn create_dir(&self, relative_path: &std::path::Path) -> crate::error::FsResult<()>;

    /// Create a symbolic link in the backstore.
    fn create_symlink(
        &self,
        relative_path: &std::path::Path,
        target: &std::path::Path,
    ) -> crate::error::FsResult<()>;

    /// Write content to a file in the backstore, creating it if it doesn't exist.
    fn write_file(
        &self,
        relative_path: &std::path::Path,
        content: &[u8],
    ) -> crate::error::FsResult<()>;

    /// Set the mode (permissions) of a file in the backstore.
    fn set_mode(&self, relative_path: &std::path::Path, mode: u32) -> crate::error::FsResult<()>;
}

/// Information about a backstore configuration
#[derive(Debug, Clone)]
pub struct BackstoreInfo {
    /// Root path of the backstore
    pub root_path: std::path::PathBuf,
    /// Whether the backstore supports native snapshots
    pub supports_native_snapshots: bool,
    /// Mount point (for RamDisk backstores)
    pub mount_point: Option<std::path::PathBuf>,
}
