// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core type definitions for AgentHarborFS

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn validate_canonical_lower_hex(
    value: &str,
    expected_len: usize,
    identifier: &str,
) -> Result<(), String> {
    if value.len() != expected_len {
        return Err(format!(
            "Invalid {identifier} length: expected {expected_len} lowercase hex characters, got {}",
            value.len()
        ));
    }

    if let Some((index, byte)) = value
        .bytes()
        .enumerate()
        .find(|(_, byte)| !matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!(
            "Invalid {identifier}: expected canonical lowercase hex, found byte 0x{byte:02x} at offset {index}"
        ));
    }

    Ok(())
}

/// 64 bits no other call, in this process or any other, returns: a BLAKE3
/// hash of the process id, the current time in nanoseconds, a per-process
/// counter, the thread and a stack address. Not cryptographic, and not
/// meant to be: callers that must never collide (blob names) still create
/// with `create_new` and retry.
pub(crate) fn unique_random_u64() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let local = 0u8;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&nanos.to_le_bytes());
    hasher.update(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hasher.update(format!("{:?}", std::thread::current().id()).as_bytes());
    hasher.update(&(std::ptr::addr_of!(local) as usize).to_le_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&hasher.finalize().as_bytes()[..8]);
    u64::from_le_bytes(out)
}

/// Opaque snapshot identifier (ULID-like)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SnapshotId(pub [u8; 16]);

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::with_capacity(Self::ENCODED_HEX_LEN);
        for &byte in &self.0 {
            s.push_str(&format!("{:02x}", byte));
        }
        f.write_str(&s)
    }
}

impl FromStr for SnapshotId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        validate_canonical_lower_hex(s, Self::ENCODED_HEX_LEN, "snapshot ID")?;

        let mut bytes = [0u8; 16];
        for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
            bytes[i] =
                u8::from_str_radix(std::str::from_utf8(chunk).map_err(|_| "Invalid UTF-8")?, 16)
                    .map_err(|_| "Invalid hex digit")?;
        }

        Ok(SnapshotId(bytes))
    }
}

/// Content-addressed AgentHarborFS snapshot identifier.
///
/// The task-management REST surface uses this identifier in addition to local
/// `SnapshotId`s so snapshots can be verified and compared across machines.
/// The wire form follows
/// `ah1s:<algorithm>:<lowercase-rfc4648-base32-root-hash>[:<size-bytes>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHarborFsSnapshotIdentifier {
    pub algorithm: String,
    pub root_hash: String,
    pub size_bytes: Option<u64>,
}

impl AgentHarborFsSnapshotIdentifier {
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

impl fmt::Display for AgentHarborFsSnapshotIdentifier {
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

impl FromStr for AgentHarborFsSnapshotIdentifier {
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

/// Verifiable metadata for an AgentHarborFS snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHarborFsSnapshotMetadata {
    pub id: SnapshotId,
    pub name: Option<String>,
    pub created_at_unix_ms: u64,
    pub root_hash: String,
    pub content_identifier: AgentHarborFsSnapshotIdentifier,
    pub size_bytes: u64,
}

impl SnapshotId {
    /// Width of the canonical lowercase hexadecimal wire encoding.
    pub const ENCODED_HEX_LEN: usize = 32;

    pub fn new() -> Self {
        Self(Self::generate_ulid())
    }

    fn generate_ulid() -> [u8; 16] {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;

        // ULID-like: a millisecond timestamp (so ids sort by creation time)
        // and 64 unpredictable bits, so ids never repeat across processes
        // and restarts (AgentHarborFS-Persistence.md § Identifiers).
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&now.to_be_bytes());
        bytes[8..16].copy_from_slice(&unique_random_u64().to_be_bytes());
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
        validate_canonical_lower_hex(s, Self::ENCODED_HEX_LEN, "branch ID")?;

        let id = u64::from_str_radix(s, 16).map_err(|e| format!("Invalid hex digit: {}", e))?;

        Ok(BranchId(id))
    }
}

impl BranchId {
    /// Width of the canonical lowercase hexadecimal wire encoding.
    ///
    /// AgentHarborFS used a 32-character branch encoding before branches migrated
    /// from 128-bit byte arrays to `u64`. That migration was coordinated
    /// across the protocol and mount paths; accepting the old width here
    /// would make a current 32-character [`SnapshotId`] ambiguous with a
    /// branch ID.
    pub const ENCODED_HEX_LEN: usize = 16;

    pub fn new() -> Self {
        Self(Self::generate_id())
    }

    fn generate_id() -> u64 {
        // Unpredictable, so ids never repeat across processes and restarts
        // (AgentHarborFS-Persistence.md § Identifiers); never the default
        // branch's 0.
        loop {
            let id = unique_random_u64();
            if id != Self::DEFAULT.0 {
                return id;
            }
        }
    }

    /// Special default branch ID for the initial branch
    pub const DEFAULT: BranchId = BranchId(0);
}

impl Default for BranchId {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod identifier_encoding_tests {
    use super::{BranchId, SnapshotId};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/agentharborfs-core-identifiers");
            std::fs::create_dir_all(&directory).expect("create identifier test log directory");
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock before Unix epoch")
                .as_nanos();
            let sequence = LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(
                "{name}-{}-{nanos}-{sequence}.log",
                std::process::id()
            ));
            let file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique identifier test log");
            let mut log = Self { path, file };
            log.record(format!("test={name}"));
            log
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write identifier test log");
            self.file.flush().expect("flush identifier test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[test]
    fn agentharborfs_id_text_encodings_are_canonical_and_unambiguous() {
        let mut log = TestLog::new("agentharborfs-id-text-encodings-canonical-unambiguous");
        let branch = BranchId(0x0123_4567_89ab_cdef);
        let branch_text = branch.to_string();
        let snapshot = SnapshotId([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]);
        let snapshot_text = snapshot.to_string();
        log.record(format!(
            "branch={branch_text}\nsnapshot={snapshot_text}\nbranch_width={}\nsnapshot_width={}",
            BranchId::ENCODED_HEX_LEN,
            SnapshotId::ENCODED_HEX_LEN
        ));

        assert_eq!(branch_text.len(), BranchId::ENCODED_HEX_LEN);
        assert_eq!(branch_text.parse::<BranchId>(), Ok(branch));
        assert_eq!(snapshot_text.len(), SnapshotId::ENCODED_HEX_LEN);
        assert_eq!(snapshot_text.parse::<SnapshotId>(), Ok(snapshot));

        let invalid_branches = [
            "0123456789ABCDEF",
            "0123456789abcde",
            "0123456789abcdef0",
            "00000000000000000123456789abcdef",
            "0123456789abcde/",
        ];
        for value in invalid_branches {
            let result = value.parse::<BranchId>();
            log.record(format!("rejected_branch={value:?} result={result:?}"));
            assert!(result.is_err(), "noncanonical branch ID was accepted");
        }

        let invalid_snapshots = [
            "0123456789ABCDEFFEDCBA9876543210",
            "0123456789abcdef",
            "0123456789abcdeffedcba987654321/",
        ];
        for value in invalid_snapshots {
            let result = value.parse::<SnapshotId>();
            log.record(format!("rejected_snapshot={value:?} result={result:?}"));
            assert!(result.is_err(), "noncanonical snapshot ID was accepted");
        }
    }
}

/// Branch information
#[derive(Clone, Debug)]
pub struct BranchInfo {
    pub id: BranchId,
    pub parent: Option<SnapshotId>,
    /// The branch's genesis parent (`AgentHarborFS-Core.md` § Branching and
    /// Branch Directory Model): the branch its snapshot was taken of. It may
    /// no longer exist.
    pub parent_branch: Option<BranchId>,
    pub name: Option<String>,
    /// The materialization mode used when this branch was created.
    /// See [AgentHarborFS.md §Overlay Materialization Modes] for semantics.
    pub materialization_mode: crate::config::MaterializationMode,
    /// Whether this branch is "sealed" from lower layer visibility.
    /// When true (Eager mode), files not in the upper layer are NOT visible.
    pub sealed_from_lower: bool,
}

/// A listed snapshot and its genesis facts ([`crate::FsCore::snapshot_records`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub id: SnapshotId,
    pub name: Option<String>,
    /// The branch the snapshot was taken of; `None` for the lower layer.
    pub source_branch: Option<BranchId>,
    /// The source branch was deleted; the snapshot remains only while a
    /// branch made from it lives.
    pub orphaned: bool,
}

/// Snapshot byte-cost figures (Milestone 3 — AgentHarborFS-FUSE per-snapshot
/// byte counter, 2026-06-01).
///
/// Returned by [`crate::FsCore::snapshot_info`].  Backs the
/// `Response::SnapshotInfo` payload sent over the daemon RPC and the
/// `SnapshotUsage { used_bytes, referenced_bytes }` values the
/// `ah-fs-snapshots::AgentHarborFsProvider` returns for FUSE-mode sessions.
///
/// See the doc-comment on each field for the precise definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SnapshotInfoData {
    /// Bytes that would be reclaimed if this snapshot were destroyed.
    ///
    /// Computed by walking every File node reachable from the
    /// snapshot's root and summing `StreamState::size` for those whose
    /// underlying `ContentId` is referenced by EXACTLY ONE place in
    /// the whole content store (i.e., this snapshot is the sole
    /// referrer).  A `ContentId` shared with another snapshot or any
    /// live branch contributes nothing — dropping THIS snapshot would
    /// not free its backing storage.
    pub used_bytes: u64,
    /// Total content bytes visible through the snapshot's root.
    ///
    /// Sum of every `StreamState::size` reachable from
    /// `Snapshot::root_id` with no refcount filtering.  Always
    /// `>= used_bytes`; the remainder is the slice shared with
    /// parents/siblings.  An empty snapshot reports `0`.
    pub referenced_bytes: u64,
}

/// Opaque handle identifier
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HandleId(pub u64);

impl HandleId {
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// An open file handle, as `FsCore::open_file_handles_under` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFileHandleInfo {
    pub id: HandleId,
    /// The PID the handle was opened under.
    pub owner: u32,
    /// The branch the handle's object is in.
    pub branch: BranchId,
    /// The path, within `branch`, the handle was opened by.
    pub path: std::path::PathBuf,
    pub read: bool,
    pub write: bool,
}

/// Which open file handles a count covers
/// ([`crate::FsCore::count_open_file_handles`]): a server maps the path a
/// caller names, in its own namespace, to the branch and path its opens
/// resolve to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenHandleScope {
    /// Every open file handle, of every branch (a mount's root, or its
    /// `/branches` directory, which holds every branch).
    Every,
    /// Every open file handle of one branch (a mount's `/branches/<id>`).
    Branch(BranchId),
    /// The open file handles of a branch whose recorded path is the path or
    /// lies under it, compared component by component.
    Under(BranchId, std::path::PathBuf),
    /// None: the path names nothing that can hold an open file.
    Nothing,
}

/// How many open file handles a scope holds, and how many of them are open
/// for reading and for writing. Names no file, handle or owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenFileHandleCounts {
    pub total: u64,
    pub read: u64,
    pub write: u64,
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

/// Which component of a path that names nothing a lookup stopped at
/// (`FsCore::missing_component`).
///
/// POSIX answers `ENOENT` either way; Windows tells the two apart —
/// `STATUS_OBJECT_NAME_NOT_FOUND` / `ERROR_FILE_NOT_FOUND` for
/// [`Self::Name`], `STATUS_OBJECT_PATH_NOT_FOUND` / `ERROR_PATH_NOT_FOUND`
/// for [`Self::Directory`]
/// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingComponent {
    /// The last component: the directory that would hold it is there.
    Name,
    /// A component before the last: a directory on the way is missing, or
    /// is not a directory.
    Directory,
}

/// The kind of a link node (a `NodeKind::Symlink` in the branch).
///
/// POSIX has one kind of symbolic link.  Windows has three link objects that
/// software creates and tells apart, and `Local-Sandboxing-on-Windows.md`
/// § 1.2 requires each to be stored in the branch and to report itself as it
/// does outside the sandbox (Windows-Sandbox-Transparency M2):
///
/// * a **symbolic link to a file** — `CreateSymbolicLinkW` without
///   `SYMBOLIC_LINK_FLAG_DIRECTORY` (`mklink`), and what POSIX `symlink(2)`
///   creates;
/// * a **directory symbolic link** — `SYMBOLIC_LINK_FLAG_DIRECTORY`
///   (`mklink /D`); a directory to the Win32 layer;
/// * a **junction / mount point** — `IO_REPARSE_TAG_MOUNT_POINT` set with
///   `FSCTL_SET_REPARSE_POINT` on an empty directory (`mklink /J`).
///
/// Both symbolic-link kinds carry `IO_REPARSE_TAG_SYMLINK`; a junction
/// carries `IO_REPARSE_TAG_MOUNT_POINT` (MS-FSCC 2.1.2.1,
/// <https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/c8e77b37-3909-4fe6-a4ea-2b9d423b1ee4>).
/// Following a link is the same for all three: the target replaces the path
/// up to the link (see `FsCore::link_target_path`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LinkKind {
    /// A symbolic link to a file (and every POSIX symbolic link).
    #[default]
    Symlink,
    /// A Windows directory symbolic link.
    DirectorySymlink,
    /// A Windows junction (mount point).
    Junction,
}

/// What a rename may do to an object that already has its new name.
///
/// A POSIX `rename(2)` replaces it — a file with a file, an empty directory
/// with a directory. A Windows rename replaces it only when the caller asks,
/// and then by NTFS's rules (`Local-Sandboxing-on-Windows.md` § 1.2; the
/// `FILE_RENAME_INFORMATION_EX` flags,
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>),
/// as measured on the host (`rename_probe`, 2026-10-07):
///
/// * without `replace_if_exists`, any existing object is a collision
///   ([`crate::FsError::AlreadyExists`]: `ERROR_ALREADY_EXISTS`,
///   `STATUS_OBJECT_NAME_COLLISION`) — a directory, a read-only, open or
///   delete-pending file alike;
/// * with it and without `posix_semantics`, a file or a directory replaces a
///   *file*, but not a directory, a read-only file (unless
///   `ignore_readonly_attribute`) or a file that is open
///   ([`crate::FsError::AccessDenied`]);
/// * with POSIX semantics a file replaces a file — an open one too, which
///   its opens keep reading, unless one of them does not share delete
///   ([`crate::FsError::Busy`]: `STATUS_SHARING_VIOLATION`) — but not a
///   directory ([`crate::FsError::IsADirectory`]: `STATUS_FILE_IS_A_DIRECTORY`)
///   nor a read-only file; a directory replaces only an empty directory
///   ([`crate::FsError::NotADirectory`] for a file,
///   [`crate::FsError::DirectoryNotEmpty`] for a directory that is not).
///
/// A case-only rename of an object (`a.txt` → `A.TXT`) replaces nothing,
/// whatever the flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RenameReplace {
    /// POSIX `rename(2)`.
    #[default]
    Posix,
    /// A Windows rename with these `FILE_RENAME_*` flags.
    Windows {
        /// `FILE_RENAME_REPLACE_IF_EXISTS` / `MOVEFILE_REPLACE_EXISTING` /
        /// `ReplaceIfExists`.
        replace_if_exists: bool,
        /// `FILE_RENAME_POSIX_SEMANTICS`.
        posix_semantics: bool,
        /// `FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`.
        ignore_readonly_attribute: bool,
    },
}

impl RenameReplace {
    /// The Windows rename `flags` (`FILE_RENAME_*`, as
    /// `agentharborfs_proto::messages::WindowsRename` carries them) ask for.
    pub fn windows(flags: u32) -> Self {
        use agentharborfs_proto::messages::WindowsRename as W;
        RenameReplace::Windows {
            replace_if_exists: flags & W::REPLACE_IF_EXISTS != 0,
            posix_semantics: flags & W::POSIX_SEMANTICS != 0,
            ignore_readonly_attribute: flags & W::IGNORE_READONLY_ATTRIBUTE != 0,
        }
    }
}

impl LinkKind {
    /// Is the link a directory to the Win32 layer
    /// (`FILE_ATTRIBUTE_DIRECTORY` alongside `FILE_ATTRIBUTE_REPARSE_POINT`)?
    pub fn is_directory(self) -> bool {
        matches!(self, LinkKind::DirectorySymlink | LinkKind::Junction)
    }

    /// The control-plane wire code (`agentharborfs_proto::messages::LINK_KIND_*`).
    pub fn wire_code(self) -> u8 {
        use agentharborfs_proto::messages as m;
        match self {
            LinkKind::Symlink => m::LINK_KIND_SYMLINK,
            LinkKind::DirectorySymlink => m::LINK_KIND_DIRECTORY_SYMLINK,
            LinkKind::Junction => m::LINK_KIND_JUNCTION,
        }
    }

    /// The kind a wire code names, or `None` for a code that names none.
    pub fn from_wire_code(code: u8) -> Option<Self> {
        use agentharborfs_proto::messages as m;
        match code {
            m::LINK_KIND_SYMLINK => Some(LinkKind::Symlink),
            m::LINK_KIND_DIRECTORY_SYMLINK => Some(LinkKind::DirectorySymlink),
            m::LINK_KIND_JUNCTION => Some(LinkKind::Junction),
            _ => None,
        }
    }

    /// The Windows reparse tag the link reports.
    pub fn reparse_tag(self) -> u32 {
        agentharborfs_proto::messages::reparse_tag_for_link_kind(self.wire_code())
    }

    /// Which kind a host link is, from its (unfollowed) file type; `None`
    /// when it is no link.  A host junction is reported as a directory
    /// symbolic link: both are directories with a reparse point, and telling
    /// them apart needs the reparse tag, which std does not expose.
    pub fn of_host_file_type(file_type: &std::fs::FileType) -> Option<Self> {
        if !file_type.is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            if file_type.is_symlink_dir() {
                return Some(LinkKind::DirectorySymlink);
            }
        }
        Some(LinkKind::Symlink)
    }

    /// Which kind a host object with reparse tag `tag` is — a mount point
    /// is a junction, a symbolic link is a directory or a file one as the
    /// object is (`is_dir`, its `FILE_ATTRIBUTE_DIRECTORY`) — or `None` for
    /// any other tag, which names no link (MS-FSCC 2.1.2.1,
    /// <https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/c8e77b37-3909-4fe6-a4ea-2b9d423b1ee4>).
    pub fn of_reparse_tag(tag: u32, is_dir: bool) -> Option<Self> {
        use agentharborfs_proto::messages as m;
        match tag {
            m::IO_REPARSE_TAG_MOUNT_POINT => Some(LinkKind::Junction),
            m::IO_REPARSE_TAG_SYMLINK if is_dir => Some(LinkKind::DirectorySymlink),
            m::IO_REPARSE_TAG_SYMLINK => Some(LinkKind::Symlink),
            _ => None,
        }
    }
}

/// What a query of an object **by name** reads
/// ([`FsCore::queried_by_name`](crate::FsCore::queried_by_name);
/// `NtQueryInformationByName`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueriedByName {
    /// The host object that holds the object's metadata, as an absolute
    /// host path: the lower layer's object for one the branch has not
    /// changed, its copy in the backstore for one it has, the host's own
    /// object outside the workspace. `None` for an object of the branch with
    /// no host object of its own (a link node before anything opened the
    /// link itself).
    pub host_object: Option<std::path::PathBuf>,
    /// A host object on the volume the branch's objects are stored on (the
    /// backstore root), for what describes a volume rather than an object
    /// when [`Self::host_object`] is `None`.
    pub volume_object: Option<std::path::PathBuf>,
    /// The object's identity as the overlay gives it
    /// ([`ObjectIdentity::file_index`]); `0` for none (outside the
    /// workspace the host object's own is reported).
    pub file_index: u64,
}

/// Where a Windows interpose open is served from
/// (`FsCore::fd_open_windows_resolve_target`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsOpenTarget {
    /// The object the daemon opens: a backstore path for a workspace object,
    /// or a host path for a passthrough / carve-out one.
    pub path: std::path::PathBuf,
    /// Non-zero when the open named a link node itself (`O_NOFOLLOW`): the
    /// reparse tag it reports.  `path` is then an empty placeholder of the
    /// link's type — a link is never materialised as a reparse point.
    pub reparse_tag: u32,
    /// The file index of the workspace object the open names
    /// ([`ObjectIdentity::file_index`] of
    /// [`FsCore::object_identity_in_branch`](crate::FsCore::object_identity_in_branch)),
    /// which `path` — the object's copy in the backstore — does not report
    /// itself (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity"). `0`
    /// when `path` is the host object itself (a carve-out or a read-only
    /// passthrough), whose own identity is the object's, and for an object
    /// with none.
    pub file_index: u64,
    /// Whether the open made the object the open names, when the overlay
    /// decides it: `Some(true)` when it did not exist in the branch before
    /// this open, `Some(false)` when it did.  The daemon cannot tell from
    /// its own open of `path`, which for a workspace object is the object's
    /// copy in the backstore, materialised before it is opened; the shim
    /// reports it as the host would (`CreateFileW`'s `ERROR_ALREADY_EXISTS`,
    /// `NtCreateFile`'s `IoStatusBlock.Information`;
    /// `Local-Sandboxing-on-Windows.md` § 1.2).  An overlay-backed cache
    /// object (§ 5.2 row 2) is decided the same way, by its session copy and
    /// the host cache together.  `None` when `path` is the object the open
    /// names (a passthrough or carve-out host object): whether the daemon's
    /// own open of `path` created it is then the answer.
    pub created: Option<bool>,
    /// `path` names a FILE the open creates that does not exist yet: the
    /// caller's own open of `path` must make it (`CREATE_NEW`, with the
    /// attributes the open names), so the program's handle is the one that
    /// created it
    /// ([`FsCore::fd_open_windows_resolve_target_for_open`](crate::FsCore::fd_open_windows_resolve_target_for_open)).
    /// Always `false` from the resolvers that make it themselves.
    pub create_pending: bool,
}

/// Directory entry information
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub len: u64,
    /// Which link a link entry (`is_symlink`) is, when known — what a
    /// Windows directory listing reports for it (Windows-Sandbox-Transparency
    /// M3).  `None` for every other entry.
    pub link_kind: Option<LinkKind>,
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

/// What identifies a file-system object for as long as it exists, as a file
/// system that reports file identities gives it — Windows'
/// `FileInternalInformation::IndexNumber`, which with the volume serial
/// number is what programs compare to decide whether two paths name the same
/// file (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8 "File
/// identity"). [`FsCore::object_identity_in_branch`](crate::FsCore::object_identity_in_branch)
/// answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectIdentity {
    /// A node of the core with no host object of its own: created in a
    /// branch, or copied up from a lower object that other names also reach
    /// (a hard link — the copy is then a different file from the object the
    /// other names still show). Its node id: unique in the core, kept for
    /// the node's life, renames included.
    Node(u64),
    /// A host object's own file index: a lower-layer object the branch has
    /// not changed, or the node it was copied up into, which keeps it — the
    /// object the program saw before the copy-up is the one it sees after,
    /// and the host object is no longer reachable under that name.
    Host(u64),
}

impl ObjectIdentity {
    /// Set on every [`ObjectIdentity::Node`] index: bit 47, with the top 16
    /// bits zero. An NTFS file index is an MFT segment reference — a 48-bit
    /// record number under a 16-bit sequence number that is never 0 for a
    /// record in use, and record numbers bounded by the MFT's size (2^47
    /// records would be a 128 PiB MFT) — and a ReFS index carries its own
    /// tag in the top bits (measured 2026-10-05: `0x6000…`, `0x3000…`), so no
    /// host object on the volume a redirected drive reports has an index in
    /// this range.
    /// <https://learn.microsoft.com/windows/win32/devnotes/mft-segment-reference>
    pub const NODE_INDEX_TAG: u64 = 1 << 47;

    /// The 64-bit file index this identity is reported as: the host's own,
    /// or the node id in the [`Self::NODE_INDEX_TAG`] range (node ids are
    /// allocated from 1 upward and stay far below 2^47).
    pub fn file_index(self) -> u64 {
        match self {
            ObjectIdentity::Host(index) => index,
            ObjectIdentity::Node(id) => Self::NODE_INDEX_TAG | (id & (Self::NODE_INDEX_TAG - 1)),
        }
    }
}

/// The host's identity of a lower-layer object ([`LowerFs::identity`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LowerIdentity {
    /// The host's 64-bit file index.
    pub file_index: u64,
    /// How many names (hard links) the object has.
    pub links: u32,
}

/// What a Windows open of an object reports of it besides its identity —
/// its `FILE_ATTRIBUTE_*` bits, size, allocation size and four times, the
/// fields of `FILE_NETWORK_OPEN_INFORMATION`
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/ns-wdm-_file_network_open_information>)
/// — and so what every listing and by-name query of the object reports
/// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 "File
/// size and times"). A workspace object keeps all of it where it keeps its
/// data: on its copy in the session backstore once it has one, else on the
/// lower object ([`FsCore::object_metadata_in_branch`](crate::FsCore::object_metadata_in_branch)).
/// Times are `FILETIME`s (100 ns since 1601-01-01 UTC).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObjectMetadata {
    pub attributes: u32,
    /// `EndOfFile`.
    pub size: u64,
    /// `AllocationSize`.
    pub allocation_size: u64,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
}

/// One of the `.` and `..` entries of a Windows directory listing, as
/// `FsCore::listing_dot_entries` reports it
/// (`agentharborfs_proto::dot_entries`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListingDotEntry {
    /// `.` or `..`.
    pub name: &'static str,
    /// The file index the entry reports as its `FileId`; 0 for none.
    pub file_index: u64,
    /// What the entry reports of the object it stands for; `None` when that
    /// is not known.
    pub metadata: Option<ObjectMetadata>,
}

impl From<ObjectMetadata> for agentharborfs_proto::messages::WindowsMetadata {
    /// The wire form a daemon reply carries
    /// (`LstatResponse::windows`, `DirEntry::windows`); the attributes
    /// travel in a field of their own.
    fn from(m: ObjectMetadata) -> Self {
        Self {
            size: m.size,
            allocation_size: m.allocation_size,
            creation_time: m.creation_time,
            last_access_time: m.last_access_time,
            last_write_time: m.last_write_time,
            change_time: m.change_time,
        }
    }
}

/// What a name in the lower layer is to a path walk
/// ([`LowerFs::lookup`]): a final link is not followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LowerObject {
    /// A directory (not a link to one).
    Directory,
    /// A link: its target as stored and its kind.
    Link { target: String, kind: LinkKind },
    /// Anything else — a file, a device, a reparse point that names no link.
    Other,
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

    /// The host's identity of the object at `abs_path`, a final link not
    /// followed: `Ok(None)` when it exists but the platform reports no
    /// identity the core uses (everywhere but Windows), `FsError::NotFound`
    /// when it does not exist.
    fn identity(
        &self,
        abs_path: &std::path::Path,
    ) -> crate::error::FsResult<Option<LowerIdentity>> {
        self.stat(abs_path).map(|_| None)
    }

    /// What the name `abs_path` is, a final link not followed — the question
    /// a path walk asks of each component (`FsCore::expand_branch_links`).
    /// `FsError::NotFound` when nothing has that name.  The default asks
    /// [`Self::stat`] and, for a link, [`Self::readlink`].
    fn lookup(&self, abs_path: &std::path::Path) -> crate::error::FsResult<LowerObject> {
        let attrs = self.stat(abs_path)?;
        if attrs.is_symlink {
            let target = self.readlink(abs_path)?;
            return Ok(LowerObject::Link {
                target: target.to_string_lossy().into_owned(),
                kind: LinkKind::Symlink,
            });
        }
        Ok(if attrs.is_dir {
            LowerObject::Directory
        } else {
            LowerObject::Other
        })
    }

    /// The host path of the object `abs_path` names, for a caller that hands
    /// that object to the host itself rather than reading it through this
    /// trait — the reflink copy-up, which clones the host file into the
    /// backstore (`FsCore::copy_up_from_lower`). It must name the very file
    /// [`Self::open_ro`] would read, so it is the provider's own mapping:
    /// `abs_path` may be overlay-relative (FUSE, WinFSP) or the host path
    /// itself (interpose). `None` when the lower layer is no host tree.
    fn host_path(&self, abs_path: &std::path::Path) -> Option<std::path::PathBuf> {
        let _ = abs_path;
        None
    }

    /// The host identities of the entries of the directory at `abs_dir`, by
    /// name, from one listing; empty where the platform reports none.
    fn identities_in(
        &self,
        abs_dir: &std::path::Path,
    ) -> crate::error::FsResult<Vec<(String, LowerIdentity)>> {
        let _ = abs_dir;
        Ok(Vec::new())
    }

    /// The Windows `FILE_ATTRIBUTE_*` bits of the object at `abs_path`, a
    /// final link not followed (`GetFileAttributesW`): `Ok(None)` when it
    /// exists but the platform has no such attributes (everywhere but
    /// Windows), `FsError::NotFound` when it does not exist.
    fn file_attributes(&self, abs_path: &std::path::Path) -> crate::error::FsResult<Option<u32>> {
        self.stat(abs_path).map(|_| None)
    }

    /// What a Windows open of the object at `abs_path` reports of it, a
    /// final link not followed ([`ObjectMetadata`]): `Ok(None)` when it
    /// exists but the platform keeps no such record (everywhere but
    /// Windows), `FsError::NotFound` when it does not exist.
    fn metadata(
        &self,
        abs_path: &std::path::Path,
    ) -> crate::error::FsResult<Option<ObjectMetadata>> {
        self.stat(abs_path).map(|_| None)
    }

    /// [`Self::metadata`] of the entries of the directory at `abs_dir`, by
    /// name, from one listing — what the host's own listing of it reports;
    /// empty where the platform keeps none.
    fn metadata_in(
        &self,
        abs_dir: &std::path::Path,
    ) -> crate::error::FsResult<Vec<(String, ObjectMetadata)>> {
        let _ = abs_dir;
        Ok(Vec::new())
    }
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
    ///
    /// The on-disk location is keyed by `snapshot_id`, **not** by the snapshot's
    /// human-readable name. Per
    /// `specs/AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md`, snapshots
    /// "have unique identifiers ... and can be given human-readable names for
    /// convenience" — the name is caller-supplied display metadata and is never
    /// a durable identifier. Deriving the directory from the name instead let
    /// arbitrary callers inject path syntax:
    ///
    /// * A name carrying an ISO-8601 timestamp (`...T10:00:01.000Z...`) made
    ///   `create_dir_all` fail with `ERROR_INVALID_NAME` (os error 123) on
    ///   Windows, where `:` is the NTFS alternate-data-stream separator (the
    ///   same spec, "Filename Rules", lists `:` among the characters Windows
    ///   forbids). That surfaced as a hard 500 from `POST /snapshots`.
    /// * A name containing `..` or a separator escaped the backstore entirely.
    ///
    /// Taking `SnapshotId` (16 bytes rendered as 32 lowercase hex characters)
    /// makes both classes unrepresentable *by construction* rather than by
    /// validation, so no future caller can reintroduce them.
    fn snapshot_clonefile_materialize(
        &self,
        snapshot_id: SnapshotId,
        upper_files: &[(std::path::PathBuf, std::path::PathBuf)],
    ) -> crate::error::FsResult<()>;

    // -------------------------------------------------------------------------
    // Materialization support methods (used by Eager mode)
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

/// A Unix file descriptor that exposes ONLY metadata syscalls.
///
/// `MetadataOnlyFd` is the daemon-side cache for fds opened against
/// workspace-passthrough files (Milestone 2, 2026-06-01).  When
/// `FsCore::fd_open` creates a new file on the workspace lower_dir
/// and ships the kernel fd to the caller via `SCM_RIGHTS`, the
/// daemon opens the SAME path a SECOND time and wraps the result in
/// `MetadataOnlyFd` so `lstat`/`stat`/`fstat` on the upper VFS node
/// can answer from the cached fd via `fstat(2)` instead of probing
/// `lower_fs.stat` on every call.
///
/// # Why "metadata only"?
///
/// The caller's SCM_RIGHTS'd fd and the daemon's cached fd point to
/// the same kernel inode but live in two independent **open file
/// descriptions** (the spec opens the path twice, NOT `dup(2)` of a
/// single fd).  Independent OFDs means independent file offsets and
/// independent file-status flags — the daemon's cached fd CANNOT
/// corrupt the caller's read/write position.
///
/// However: the close-twin design only buys you safety if the daemon
/// never calls a byte-oriented syscall on its fd in the first place.
/// A future maintainer who adds, say, `read_all_for_validation` to
/// this type would silently re-introduce the OFD-sharing bug the
/// twin-open design is meant to prevent (you'd think you're safe
/// because the OFDs are separate, then someone refactors the code
/// to `dup` the shipped fd to save a syscall, and now offset is
/// shared again and the read corrupts every concurrent caller).
///
/// **Therefore the API surface is the explicit allow-list:**
/// `fstat`, `fchmod`, `fchown`, `ftruncate`, `fsync`.  Every one of
/// these is offset-independent — they take an fd and operate on the
/// inode-level state, never on the file position.
///
/// **NEVER add** `read`, `write`, `lseek`, `pread`, `pwrite`,
/// `readv`, `writev`, `sendfile`, or any other byte-oriented
/// syscall to this type.  The type-system shape (no `Deref<Target =
/// RawFd>`, no public `as_raw_fd`) is the invariant enforcement.
///
/// # Lifecycle
///
/// `Drop` calls `close(2)`.  The single way to extract the inner
/// `RawFd` is `into_raw_for_scm_rights`, whose `unsafe` is
/// documentation rather than memory-safety: callers must either
/// ship the fd to a child process via `SCM_RIGHTS` (where the
/// receiving process owns the closing duty) or `libc::close` it
/// themselves.  Forgetting to close a leaked `RawFd` leaks a fd
/// table slot — annoying, not unsafe.
#[cfg(unix)]
#[derive(Debug)]
pub struct MetadataOnlyFd {
    fd: std::os::unix::io::RawFd,
}

#[cfg(unix)]
impl MetadataOnlyFd {
    /// Wrap an owned `RawFd`.
    ///
    /// The caller is transferring ownership of `fd` to the returned
    /// `MetadataOnlyFd`; `Drop` will `close(2)` it.  `fd` must be a
    /// valid open file descriptor and must NOT be used elsewhere
    /// after this call returns (closing it twice via two
    /// `MetadataOnlyFd`s, or via a manual `close` after wrapping,
    /// would be a fd-table use-after-free — same hazard class as
    /// any double-close, not specific to this type).
    pub fn from_raw_fd(fd: std::os::unix::io::RawFd) -> Self {
        Self { fd }
    }

    /// `fstat(2)` on the cached fd.
    ///
    /// Returns the kernel `libc::stat` struct.  Used by the daemon's
    /// `lstat`/`stat` path for workspace-passthrough files so the
    /// reported size/mtime reflect any writes the caller has made
    /// through the SCM_RIGHTS'd twin fd without re-walking the host
    /// path.
    pub fn fstat(&self) -> std::io::Result<libc::stat> {
        // SAFETY: `self.fd` is owned by Self and remains valid until
        // Drop.  `fstat` writes into the provided `libc::stat` slot
        // and does not retain the pointer.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::fstat(self.fd, &mut st) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(st)
    }

    /// `fchmod(2)` on the cached fd.
    pub fn fchmod(&self, mode: libc::mode_t) -> std::io::Result<()> {
        let rc = unsafe { libc::fchmod(self.fd, mode) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `fchown(2)` on the cached fd.
    pub fn fchown(&self, uid: libc::uid_t, gid: libc::gid_t) -> std::io::Result<()> {
        let rc = unsafe { libc::fchown(self.fd, uid, gid) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `ftruncate(2)` on the cached fd.
    pub fn ftruncate(&self, length: libc::off_t) -> std::io::Result<()> {
        let rc = unsafe { libc::ftruncate(self.fd, length) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `fsync(2)` on the cached fd.
    pub fn fsync(&self) -> std::io::Result<()> {
        let rc = unsafe { libc::fsync(self.fd) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `futimens(2)` on the cached fd.
    ///
    /// `times[0]` is the access time, `times[1]` is the modification
    /// time.  Pass `UTIME_NOW` / `UTIME_OMIT` in `tv_nsec` to request
    /// "now" / "leave unchanged" respectively (POSIX semantics).
    ///
    /// Used by `utimensat`/`futimes` to keep the on-disk inode times
    /// in sync with the upper VFS node times whenever a workspace
    /// passthrough file has a cached fd.  Without this, `stat` via
    /// `MetadataOnlyFd::fstat` would keep returning the kernel's
    /// "real" times even after a successful `utimensat` because the
    /// VFS-only update never propagated to disk.
    pub fn futimens(&self, times: &[libc::timespec; 2]) -> std::io::Result<()> {
        let rc = unsafe { libc::futimens(self.fd, times.as_ptr()) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Extract the raw fd for `SCM_RIGHTS` shipping.
    ///
    /// **This is the only way out of `MetadataOnlyFd`.**  The
    /// `unsafe` keyword is documentation, not a memory-safety
    /// marker: after this call returns the wrapper has been forgotten
    /// (no `Drop` will run on the inner fd), so the caller takes over
    /// the closing duty.  Two sound options:
    ///
    /// 1. Ship the fd to a peer process via `SCM_RIGHTS` and the
    ///    kernel transfers ownership to the receiver, which is then
    ///    responsible for `close(2)`.
    /// 2. `libc::close(fd)` manually.
    ///
    /// Anything else leaks a fd table slot.  Note that the Milestone
    /// 2 cached-fd path does NOT use this exit — the cached fd lives
    /// on the upper VFS node and is dropped (and thus closed) when
    /// the close-session hook evicts it.  The exit exists for
    /// completeness in case a future caller wants to flip a metadata
    /// fd into a shippable fd without re-opening.
    ///
    /// # Safety
    ///
    /// Caller takes over the close obligation — see body of doc.  No
    /// undefined behaviour is possible from misuse here, only fd
    /// leaks (annoying, not unsound), but the `unsafe` makes the
    /// hand-off explicit at call sites.
    #[allow(dead_code)]
    pub unsafe fn into_raw_for_scm_rights(self) -> std::os::unix::io::RawFd {
        let fd = self.fd;
        // Forget self so Drop doesn't run and close the fd out from
        // under the caller.
        std::mem::forget(self);
        fd
    }
}

#[cfg(unix)]
impl Drop for MetadataOnlyFd {
    fn drop(&mut self) {
        // SAFETY: `self.fd` was given to us by `from_raw_fd` with the
        // contract that ownership transfers here.  Closing here is
        // the documented Drop behaviour.  Any error from close(2) is
        // intentionally ignored — the only realistic error is EBADF,
        // which would indicate a double-close bug elsewhere; logging
        // here would be noise during the close-session cleanup the
        // type was designed for.
        unsafe {
            libc::close(self.fd);
        }
    }
}

// SAFETY: `RawFd` is `i32`, which is `Send + Sync` on its own.
// `MetadataOnlyFd` exposes only inode-level syscalls, all of which
// are thread-safe at the kernel level for a given fd.  The wrapper
// has no interior mutability and the inner fd is never aliased.
#[cfg(unix)]
unsafe impl Send for MetadataOnlyFd {}
#[cfg(unix)]
unsafe impl Sync for MetadataOnlyFd {}
