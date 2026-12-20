// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! C API definitions for AgentHarborFS FFI
//!
//! # Safety
//! All FFI functions in this module require that:
//! - All pointer arguments are valid, properly aligned, and point to initialized memory (or null where documented).
//! - String pointers (`*const c_char`) point to valid null-terminated C strings.
//! - Output pointers (`*mut`) point to writable memory of the expected size.
//! - The `fs` handle passed to functions must have been obtained from `af_fs_create` and not yet destroyed.
//!
//! Violating these preconditions results in undefined behavior.

#![allow(clippy::missing_safety_doc)] // Safety documented at module level above

use agentharborfs_core::{
    CachePolicy, CaseSensitivity, FsConfig, FsCore, FsLimits, MemoryPolicy, OpenOptions,
};
use agentharborfs_proto::{
    BranchGenesisInfo, BranchInfo, HandlesListRequest, Request, Response, SnapshotCreateRequest,
    SnapshotGenesisInfo, SnapshotInfo, SnapshotListRequest,
};
use ssz::{Decode, Encode};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex};

// Global registry for filesystem instances
lazy_static::lazy_static! {
    pub(crate) static ref FS_INSTANCES: Mutex<HashMap<u64, Arc<FsCore>>> = Mutex::new(HashMap::new());
    static ref NEXT_ID: Mutex<u64> = Mutex::new(1);
}

/// Clone out the `Arc<FsCore>` for `fs` and release the global `FS_INSTANCES`
/// lock BEFORE doing any work on the core. Holding the global map lock across a
/// core call is what previously wedged the whole extension: a single blocking
/// host `stat` in the overlay lower-fs fallback pinned the lock and stalled every
/// operation on every mount. Returning an owned `Arc` lets each operation run
/// without the global lock; per-mount synchronization lives inside `FsCore`.
fn get_core(fs: AfFs) -> Option<Arc<FsCore>> {
    FS_INSTANCES.lock().unwrap().get(&fs).map(Arc::clone)
}

/// Opaque filesystem handle (just an ID)
pub type AfFs = u64;

/// Snapshot ID (16 bytes)
#[repr(C)]
pub struct AfSnapshotId {
    pub bytes: [u8; 16],
}

/// Branch ID (8 bytes, u64)
#[repr(C)]
pub struct AfBranchId {
    pub id: u64,
}

/// Handle ID
pub type AfHandleId = u64;

/// Result codes matching POSIX errno where applicable
#[repr(C)]
pub enum AfResult {
    AfOk = 0,
    AfErrPerm = 1,         // EPERM
    AfErrNotFound = 2,     // ENOENT
    AfErrBadf = 9,         // EBADF
    AfErrAcces = 13,       // EACCES
    AfErrBusy = 16,        // EBUSY
    AfErrExists = 17,      // EEXIST
    AfErrNotDir = 20,      // ENOTDIR
    AfErrIsDir = 21,       // EISDIR
    AfErrInval = 22,       // EINVAL
    AfErrMfile = 24,       // EMFILE
    AfErrNospc = 28,       // ENOSPC
    AfErrRofs = 30,        // EROFS
    AfErrNameTooLong = 63, // ENAMETOOLONG
    AfErrNotEmpty = 66,    // ENOTEMPTY
    AfErrLoop = 62,        // ELOOP
    AfErrUnsupported = 95, // ENOTSUP
}

/// Process registration functions
#[no_mangle]
pub unsafe extern "C" fn af_register_process(
    fs: AfFs,
    pid: u32,
    parent_pid: u32,
    uid: u32,
    gid: u32,
    out_pid: *mut u32,
) -> AfResult {
    if out_pid.is_null() {
        return AfResult::AfErrInval;
    }

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let registered_pid = core.register_process(pid, parent_pid, uid, gid);
    unsafe { *out_pid = registered_pid.as_u32() };
    AfResult::AfOk
}

/// Identity-only process registration (no branch inheritance).
/// For use by adapters that resolve branches from path prefixes (FSKit, WinFsp).
#[no_mangle]
pub unsafe extern "C" fn af_register_process_identity(
    fs: AfFs,
    pid: u32,
    uid: u32,
    gid: u32,
    out_pid: *mut u32,
) -> AfResult {
    if out_pid.is_null() {
        return AfResult::AfErrInval;
    }

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let registered_pid = core.register_process_identity_simple(pid, uid, gid);
    unsafe { *out_pid = registered_pid.as_u32() };
    AfResult::AfOk
}

/// Lifecycle functions
#[no_mangle]
pub unsafe extern "C" fn af_fs_create(config_json: *const c_char, out_fs: *mut AfFs) -> AfResult {
    if config_json.is_null() || out_fs.is_null() {
        return AfResult::AfErrInval;
    }

    // Parse config JSON
    let c_str = unsafe { CStr::from_ptr(config_json) };
    let config_str = match c_str.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let config: serde_json::Value = match serde_json::from_str(config_str) {
        Ok(c) => c,
        Err(_) => return AfResult::AfErrInval,
    };

    // Create FsConfig from JSON
    let fs_config = FsConfig {
        case_sensitivity: CaseSensitivity::InsensitivePreserving, // Default for macOS
        memory: MemoryPolicy {
            max_bytes_in_memory: config.get("max_memory_bytes").and_then(|v| v.as_u64()),
            spill_directory: config
                .get("spill_directory")
                .and_then(|v| v.as_str())
                .map(|s| s.into()),
        },
        limits: FsLimits {
            max_open_handles: config
                .get("max_open_handles")
                .and_then(|v| v.as_u64())
                .unwrap_or(65536) as u32,
            max_branches: config.get("max_branches").and_then(|v| v.as_u64()).unwrap_or(256) as u32,
            max_snapshots: config.get("max_snapshots").and_then(|v| v.as_u64()).unwrap_or(4096)
                as u32,
        },
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false, // macOS uses xattrs instead of ADS
        track_events: true,
        security: agentharborfs_core::config::SecurityPolicy::default(),
        backstore: match config.get("backstore") {
            Some(bs) => {
                let bs_type = bs.get("type").and_then(|v| v.as_str()).unwrap_or("in_memory");
                match bs_type {
                    "bump_allocator" => {
                        let device_path =
                            bs.get("device_path").and_then(|v| v.as_str()).unwrap_or("");
                        let block_size =
                            bs.get("block_size").and_then(|v| v.as_u64()).unwrap_or(4096);
                        if device_path.is_empty() {
                            agentharborfs_core::config::BackstoreMode::InMemory
                        } else {
                            agentharborfs_core::config::BackstoreMode::BumpAllocator {
                                device_path: device_path.into(),
                                block_size,
                            }
                        }
                    }
                    _ => agentharborfs_core::config::BackstoreMode::InMemory,
                }
            }
            None => agentharborfs_core::config::BackstoreMode::InMemory,
        },
        overlay: agentharborfs_core::config::OverlayConfig::default(),
        interpose: agentharborfs_core::config::InterposeConfig::default(),
    };

    // Create FsCore instance
    let fs_core = match FsCore::new(fs_config) {
        Ok(core) => core,
        Err(_) => return AfResult::AfErrInval,
    };

    // Store in registry and return ID
    let mut instances = FS_INSTANCES.lock().unwrap();
    let mut next_id = NEXT_ID.lock().unwrap();
    let id = *next_id;
    *next_id += 1;

    instances.insert(id, Arc::new(fs_core));
    unsafe { *out_fs = id };

    AfResult::AfOk
}

#[no_mangle]
pub unsafe extern "C" fn af_fs_destroy(fs: AfFs) -> AfResult {
    let mut instances = FS_INSTANCES.lock().unwrap();
    instances.remove(&fs);
    AfResult::AfOk
}

/// Configure overlay root on an existing FsCore (for FSKit extension).
/// This allows the VFS to serve files from the host filesystem at `lower_root`.
#[no_mangle]
pub unsafe extern "C" fn af_set_overlay_root(fs: AfFs, lower_root: *const c_char) -> AfResult {
    if lower_root.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(lower_root) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let mut instances = FS_INSTANCES.lock().unwrap();
    let core = match instances.get_mut(&fs).and_then(Arc::get_mut) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    match core.set_overlay_root(Path::new(path_str)) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Configure backstore to use BumpAllocator mode on an existing FsCore (for FSKit extension).
/// This switches the storage backend from InMemory to BumpAllocator backed by a device path,
/// enabling kernel-assisted I/O via physical extent reporting.
///
/// # Parameters
/// - `fs`: Handle to the FsCore instance
/// - `device_path`: NUL-terminated C string with the path to the backing device (e.g., "/dev/disk8")
/// - `block_size`: Block alignment size in bytes (typically 4096)
#[no_mangle]
pub unsafe extern "C" fn af_set_backstore(
    fs: AfFs,
    device_path: *const c_char,
    block_size: u64,
) -> AfResult {
    if device_path.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(device_path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let mut instances = FS_INSTANCES.lock().unwrap();
    let core = match instances.get_mut(&fs).and_then(Arc::get_mut) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    match core.set_backstore_bump_allocator(Path::new(path_str), block_size) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Create a BumpAllocator backstore with an internally-managed temp file.
///
/// This is the sandbox-safe alternative to `af_set_backstore` — it does not
/// require the caller to open a device path. A temporary backing file of
/// `capacity_bytes` is created automatically.
///
/// # Parameters
/// - `fs`: Handle to the FsCore instance
/// - `capacity_bytes`: Size of the backing file in bytes
/// - `block_size`: Block alignment size in bytes (typically 4096)
#[no_mangle]
pub unsafe extern "C" fn af_set_backstore_create(
    fs: AfFs,
    capacity_bytes: u64,
    block_size: u64,
) -> AfResult {
    tracing::info!(
        "af_set_backstore_create: fs={}, capacity_bytes={}, block_size={}",
        fs,
        capacity_bytes,
        block_size
    );
    let mut instances = FS_INSTANCES.lock().unwrap();
    let core = match instances.get_mut(&fs).and_then(Arc::get_mut) {
        Some(c) => c,
        None => {
            tracing::error!("af_set_backstore_create: invalid fs handle {}", fs);
            return AfResult::AfErrInval;
        }
    };
    match core.create_backstore_bump_allocator(capacity_bytes, block_size) {
        Ok(()) => {
            tracing::info!("af_set_backstore_create: SUCCESS");
            AfResult::AfOk
        }
        Err(e) => {
            tracing::error!("af_set_backstore_create: FAILED: {:?}", e);
            fs_error_to_af_result(&e)
        }
    }
}

/// Create a BumpAllocator backstore in an explicit directory.
///
/// This variant is intended for test and development FSKit extensions that
/// receive a worktree-local backing directory in the `user.afs.backstore`
/// payload. It avoids leaking sparse capacity-mode files into the app
/// extension container temp directory.
///
/// # Parameters
/// - `fs`: Handle to the FsCore instance
/// - `capacity_bytes`: Size of the backing file in bytes
/// - `block_size`: Block alignment size in bytes
/// - `backing_dir`: NUL-terminated directory path for the backing file
#[no_mangle]
pub unsafe extern "C" fn af_set_backstore_create_in_dir(
    fs: AfFs,
    capacity_bytes: u64,
    block_size: u64,
    backing_dir: *const c_char,
) -> AfResult {
    if backing_dir.is_null() {
        return AfResult::AfErrInval;
    }
    let backing_dir_str = match unsafe { CStr::from_ptr(backing_dir) }.to_str() {
        Ok(s) if !s.is_empty() => s,
        _ => return AfResult::AfErrInval,
    };

    tracing::info!(
        "af_set_backstore_create_in_dir: fs={}, capacity_bytes={}, block_size={}, backing_dir={}",
        fs,
        capacity_bytes,
        block_size,
        backing_dir_str
    );

    let mut instances = FS_INSTANCES.lock().unwrap();
    let core = match instances.get_mut(&fs).and_then(Arc::get_mut) {
        Some(c) => c,
        None => {
            tracing::error!("af_set_backstore_create_in_dir: invalid fs handle {}", fs);
            return AfResult::AfErrInval;
        }
    };
    match core.create_backstore_bump_allocator_in_dir(
        capacity_bytes,
        block_size,
        Path::new(backing_dir_str),
    ) {
        Ok(()) => {
            tracing::info!("af_set_backstore_create_in_dir: SUCCESS");
            AfResult::AfOk
        }
        Err(e) => {
            tracing::error!("af_set_backstore_create_in_dir: FAILED: {:?}", e);
            fs_error_to_af_result(&e)
        }
    }
}

/// Classification of paths in the synthetic branch directory structure.
///
/// The FSKit mount exposes branches as `/branches/<16-hex-id>/...` paths.
/// This enum classifies a mount-relative path for dispatch to the right core method.
enum ResolvedBranchPath<'a> {
    /// Root directory "/"
    Root,
    /// The /branches container directory
    BranchesContainer,
    /// Root of a specific branch: /branches/<16-hex>
    BranchRoot(agentharborfs_core::BranchId),
    /// Path within a branch: /branches/<16-hex>/path/to/file
    BranchPath(agentharborfs_core::BranchId, &'a str),
    /// Regular path (not a branch path) — pass through to default branch
    Regular,
}

/// Parse a mount-relative path into its branch classification.
fn resolve_branch_path(path: &str) -> ResolvedBranchPath<'_> {
    if path == "/" {
        return ResolvedBranchPath::Root;
    }
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    if trimmed == "branches" {
        return ResolvedBranchPath::BranchesContainer;
    }
    if let Some(rest) = trimmed.strip_prefix("branches/") {
        // rest is "<hex-id>" or "<hex-id>/subpath"
        let (hex_id, subpath) = match rest.find('/') {
            Some(pos) => (&rest[..pos], Some(&rest[pos..])),
            None => (rest, None),
        };
        if let Ok(branch_id) = hex_id.parse::<agentharborfs_core::BranchId>() {
            match subpath {
                Some(p) => return ResolvedBranchPath::BranchPath(branch_id, p),
                None => return ResolvedBranchPath::BranchRoot(branch_id),
            }
        }
    }
    ResolvedBranchPath::Regular
}

/// Write synthetic directory attributes into the output buffer (same binary format as af_getattr).
fn write_synthetic_dir_attrs(out_attrs: *mut u8, attrs_size: usize) -> AfResult {
    let min = 60usize;
    if attrs_size < min {
        return AfResult::AfErrInval;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    unsafe {
        let base = out_attrs;
        // len = 4096 (directory size)
        std::ptr::copy_nonoverlapping(4096u64.to_le_bytes().as_ptr(), base.add(0), 8);
        // file_type = 1 (directory)
        *base.add(8) = 1u8;
        // mode = drwxr-xr-x (0o40755)
        std::ptr::copy_nonoverlapping(0o40755u32.to_le_bytes().as_ptr(), base.add(9), 4);
        // uid = 0, gid = 0
        std::ptr::copy_nonoverlapping(0u32.to_le_bytes().as_ptr(), base.add(13), 4);
        std::ptr::copy_nonoverlapping(0u32.to_le_bytes().as_ptr(), base.add(17), 4);
        // nlink = 2 (. and ..)
        std::ptr::copy_nonoverlapping(2u32.to_le_bytes().as_ptr(), base.add(21), 4);
        // times = now
        std::ptr::copy_nonoverlapping(now.to_le_bytes().as_ptr(), base.add(25), 8);
        std::ptr::copy_nonoverlapping(now.to_le_bytes().as_ptr(), base.add(33), 8);
        std::ptr::copy_nonoverlapping(now.to_le_bytes().as_ptr(), base.add(41), 8);
        std::ptr::copy_nonoverlapping(now.to_le_bytes().as_ptr(), base.add(49), 8);
    }
    AfResult::AfOk
}

/// Write Attributes to the binary output buffer (same format as af_getattr).
fn write_attrs_to_buffer(
    attrs: &agentharborfs_core::Attributes,
    out_attrs: *mut u8,
    attrs_size: usize,
) -> AfResult {
    let min = 60usize;
    if attrs_size < min {
        return AfResult::AfErrInval;
    }

    let file_type = if attrs.is_symlink {
        2u8
    } else if attrs.is_dir {
        1u8
    } else if let Some(ref sk) = attrs.special_kind {
        match sk {
            agentharborfs_core::SpecialNodeKind::Fifo => 3u8,
            agentharborfs_core::SpecialNodeKind::CharDevice { .. } => 4u8,
            agentharborfs_core::SpecialNodeKind::BlockDevice { .. } => 5u8,
            agentharborfs_core::SpecialNodeKind::Socket => 6u8,
        }
    } else {
        0u8
    };

    let mut mode: u32 = 0;
    if attrs.mode_user.read {
        mode |= 0o400;
    }
    if attrs.mode_user.write {
        mode |= 0o200;
    }
    if attrs.mode_user.exec {
        mode |= 0o100;
    }
    if attrs.mode_group.read {
        mode |= 0o040;
    }
    if attrs.mode_group.write {
        mode |= 0o020;
    }
    if attrs.mode_group.exec {
        mode |= 0o010;
    }
    if attrs.mode_other.read {
        mode |= 0o004;
    }
    if attrs.mode_other.write {
        mode |= 0o002;
    }
    if attrs.mode_other.exec {
        mode |= 0o001;
    }
    if attrs.is_dir {
        mode |= 0o040000;
    } else if attrs.is_symlink {
        mode |= 0o120000;
    } else {
        mode |= 0o100000;
    }

    unsafe {
        let base = out_attrs;
        std::ptr::copy_nonoverlapping(attrs.len.to_le_bytes().as_ptr(), base.add(0), 8);
        *base.add(8) = file_type;
        std::ptr::copy_nonoverlapping(mode.to_le_bytes().as_ptr(), base.add(9), 4);
        std::ptr::copy_nonoverlapping(attrs.uid.to_le_bytes().as_ptr(), base.add(13), 4);
        std::ptr::copy_nonoverlapping(attrs.gid.to_le_bytes().as_ptr(), base.add(17), 4);
        std::ptr::copy_nonoverlapping(attrs.nlink.to_le_bytes().as_ptr(), base.add(21), 4);
        std::ptr::copy_nonoverlapping(attrs.times.atime.to_le_bytes().as_ptr(), base.add(25), 8);
        std::ptr::copy_nonoverlapping(attrs.times.mtime.to_le_bytes().as_ptr(), base.add(33), 8);
        std::ptr::copy_nonoverlapping(attrs.times.ctime.to_le_bytes().as_ptr(), base.add(41), 8);
        std::ptr::copy_nonoverlapping(
            attrs.times.birthtime.to_le_bytes().as_ptr(),
            base.add(49),
            8,
        );
    }
    AfResult::AfOk
}

/// Convert FsError to AfResult (POSIX errno values)
fn fs_error_to_af_result(err: &agentharborfs_core::FsError) -> AfResult {
    match err {
        agentharborfs_core::FsError::NotFound => AfResult::AfErrNotFound,
        agentharborfs_core::FsError::AlreadyExists => AfResult::AfErrExists,
        agentharborfs_core::FsError::AccessDenied => AfResult::AfErrAcces,
        agentharborfs_core::FsError::OperationNotPermitted => AfResult::AfErrPerm,
        agentharborfs_core::FsError::InvalidArgument => AfResult::AfErrInval,
        agentharborfs_core::FsError::Busy => AfResult::AfErrBusy,
        agentharborfs_core::FsError::NoSpace => AfResult::AfErrNospc,
        agentharborfs_core::FsError::Unsupported => AfResult::AfErrUnsupported,
        agentharborfs_core::FsError::DirectoryNotEmpty => AfResult::AfErrNotEmpty,
        agentharborfs_core::FsError::IsADirectory => AfResult::AfErrIsDir,
        agentharborfs_core::FsError::NotADirectory => AfResult::AfErrNotDir,
        agentharborfs_core::FsError::InvalidName => AfResult::AfErrNameTooLong,
        agentharborfs_core::FsError::BadFileDescriptor => AfResult::AfErrBadf,
        agentharborfs_core::FsError::ReadOnlyFilesystem => AfResult::AfErrRofs,
        agentharborfs_core::FsError::TooManySymlinks => AfResult::AfErrLoop,
        agentharborfs_core::FsError::TooManyOpenFiles => AfResult::AfErrMfile,
        _ => AfResult::AfErrInval,
    }
}

/// Identity-space tag for overlay pass-through (lower-only) items.
///
/// `FsCore::allocate_node_id` hands out real node IDs from a monotonic counter,
/// so the high bit is never set for an upper-layer node. Tagging synthetic
/// identities with it keeps the two spaces provably disjoint, so `af_open_by_id`
/// — which expects a real `NodeId` — can never mistake a pass-through identity
/// for an openable upper node and silently operate on the wrong file.
const PASSTHROUGH_IDENTITY_TAG: u64 = 1u64 << 63;

/// Stable, unique identity for a path that exists only in the overlay's lower
/// layer (i.e. has no upper node yet).
///
/// Adapters key file identity on this value. The FSKit extension in particular
/// uses it for its `FSItem` cache, its per-item open-handle table, and the
/// `fileID` the kernel binds vnode identity to
/// (`adapters/macos/xcode/AgentHarborFSKitExtension/.../AgentHarborFsVolume.swift`,
/// `lookupItem`).
///
/// Before this existed, `af_resolve_id` returned `AfErrNotFound` for every
/// lower-only path and the Swift adapter — which only *logs* that failure — left
/// its `nodeId` at its initial `0`. Every pass-through path therefore collapsed
/// onto `itemCache[0]`, one shared `FSItem`, and `fileID == .invalid`. The first
/// pass-through lookup's file type won that shared vnode, so any *nested*
/// pass-through path became unreachable: inside an `agentharborfs-fskit` workspace
/// `[ -f koch.nim ]` succeeded while `[ -f config/build_config.txt ]` failed,
/// which is what broke the `bench-nim` agentharborfs-fskit cell. The aliased
/// per-item open-handle table was additionally able to hand back a handle
/// belonging to a different file.
///
/// Entropy comes from the canonical generator shared with the FUSE adapter
/// (`agentharborfs_core::path_classify::generate_inode`, see
/// `specs/AgentHarborFS/Branch-Directory-Architecture.md` §"Inode Number
/// Uniqueness"): mixing `branch_id` keeps the same lower file distinct across
/// branches, and mixing the path keeps distinct files distinct within a branch.
/// `node_id` is 0 by construction — there is no upper node yet.
fn passthrough_identity(branch_id: agentharborfs_core::BranchId, subpath: &std::path::Path) -> u64 {
    PASSTHROUGH_IDENTITY_TAG
        | agentharborfs_core::path_classify::generate_inode(branch_id, subpath, 0)
}

/// Resolve a path to internal node ID and parent ID for stable identity mapping on adapters
#[no_mangle]
pub unsafe extern "C" fn af_resolve_id(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    out_node_id: *mut u64,
    out_parent_id: *mut u64,
) -> AfResult {
    if path.is_null() || out_node_id.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);

    // Handle synthetic branch paths: /branches, /branches/<id>, /branches/<id>/path
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::Root | ResolvedBranchPath::Regular => {
            // Pass through to default resolution
            let path = Path::new(path_str);
            match core.resolve_path_public(pid_ref, path) {
                Ok((nid, pid_opt)) => {
                    // An upper node exists — but if the LOWER layer also
                    // provides this path, the upper node is a copy-up of it and
                    // the file's identity must not change just because it was
                    // written to. Keep reporting the pass-through identity.
                    //
                    // Letting it change is not cosmetic. FSKit binds kernel
                    // vnode identity to this value, and when it changes under
                    // the kernel it silently STOPS DISPATCHING `removeItem`:
                    // `unlink()` returns 0, the adapter is never told, and the
                    // file is still there on the next `stat`. That is exactly
                    // what `test_overlay_recreate` and
                    // `test_overlay_metadata_mutation` were reporting — both
                    // touch the file (copying it up, and so changing its
                    // identity) before deleting it.
                    if core.lower_layer_provides(pid_ref, path) {
                        let branch = core
                            .get_process_branch_binding(pid)
                            .unwrap_or(agentharborfs_core::BranchId::DEFAULT);
                        unsafe {
                            *out_node_id = passthrough_identity(branch, path);
                            if !out_parent_id.is_null() {
                                *out_parent_id = 0;
                            }
                        }
                        return AfResult::AfOk;
                    }
                    unsafe {
                        *out_node_id = nid;
                        if !out_parent_id.is_null() {
                            *out_parent_id = pid_opt.unwrap_or(0);
                        }
                    }
                    AfResult::AfOk
                }
                // No upper node — but the path may exist in the overlay's lower
                // layer. This is the MOUNT-ROOT counterpart of the pass-through
                // identity minted in the `BranchPath` arm below, and it matters
                // just as much: the FSKit overlay corpus uses the mount point
                // itself as its working directory, so `/lower_file.txt` arrives
                // here as `Regular`, never as `BranchPath`. `resolve_path_public`
                // walks only the upper layer, so it reported NotFound while
                // `af_getattr` (which does fall back to the lower layer) reported
                // the real size. The adapter only logs the resolve failure and
                // leaves `nodeId == 0`, collapsing every lower-only path onto
                // `itemCache[0]` with `fileID == .invalid`, which is why `ls -l`
                // showed the right size while `cat` returned NUL bytes.
                //
                // `getattr` is the authority on existence: it applies the
                // overlay-enabled, branch-not-sealed and whiteout rules.
                Err(agentharborfs_core::FsError::NotFound) => {
                    if core.getattr(pid_ref, path).is_err() {
                        return AfResult::AfErrNotFound;
                    }
                    // Mint the identity against the branch this process is bound
                    // to, so the same lower path stays distinct across branches
                    // (see `passthrough_identity`). Unbound processes serve the
                    // mount root from the default branch, matching
                    // `FsCore::branch_for_process`.
                    let branch = core
                        .get_process_branch_binding(pid)
                        .unwrap_or(agentharborfs_core::BranchId::DEFAULT);
                    unsafe {
                        *out_node_id = passthrough_identity(branch, path);
                        // Leave the parent unset for the same reason as the
                        // branch arm: there is no upper parent NodeId to report.
                        if !out_parent_id.is_null() {
                            *out_parent_id = 0;
                        }
                    }
                    AfResult::AfOk
                }
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        ResolvedBranchPath::BranchesContainer => {
            // Synthetic /branches directory — use a well-known synthetic ID
            unsafe {
                *out_node_id = 0xAF_B0A0_0000u64;
                if !out_parent_id.is_null() {
                    *out_parent_id = 2; // FSKit rootDirectory ID
                }
            }
            AfResult::AfOk
        }
        ResolvedBranchPath::BranchRoot(branch_id) => {
            // Validate the branch exists
            let branches = core.branch_list();
            if branches.iter().any(|b| b.id == branch_id) {
                unsafe {
                    // Use branch ID as the node ID (shifted to avoid collisions)
                    *out_node_id = 0xAF_B0000000 | (branch_id.0 & 0x00FF_FFFF);
                    if !out_parent_id.is_null() {
                        *out_parent_id = 0xAF_B0A0_0000u64;
                    }
                }
                AfResult::AfOk
            } else {
                AfResult::AfErrNotFound
            }
        }
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            // Resolve path within the branch
            let subpath = Path::new(subpath);
            match core.resolve_path_in_branch_public(branch_id, pid_ref, subpath) {
                Ok((nid, pid_opt)) => {
                    // Identity must survive copy-up here for the same reason as
                    // in the `Regular` arm above: a file that came from the
                    // lower layer keeps the identity it was first published
                    // with, so an adapter that binds vnode identity to it does
                    // not see the file swapped out from under it on first
                    // write.
                    if core.lower_layer_provides(pid_ref, subpath) {
                        unsafe {
                            *out_node_id = passthrough_identity(branch_id, subpath);
                            if !out_parent_id.is_null() {
                                *out_parent_id = 0;
                            }
                        }
                        return AfResult::AfOk;
                    }
                    unsafe {
                        *out_node_id = nid;
                        if !out_parent_id.is_null() {
                            *out_parent_id = pid_opt.unwrap_or(0);
                        }
                    }
                    AfResult::AfOk
                }
                // No upper node. The path may still exist in the overlay's lower
                // layer — the normal case for a pass-through read of the source
                // workspace, which `getattr_in_branch` and `opendir_in_branch`
                // both serve. Such items still need a stable, unique identity,
                // so mint a tagged one rather than failing and letting adapters
                // alias them all onto identity 0 (see `passthrough_identity`).
                //
                // `getattr_in_branch` is the authority on whether the path
                // actually exists: it applies the overlay-enabled,
                // branch-not-sealed and whiteout rules. Ask it instead of
                // duplicating that policy here, so a whiteout (deleted from the
                // lower layer) still correctly reports NotFound.
                Err(agentharborfs_core::FsError::NotFound) => {
                    if core.getattr_in_branch(branch_id, pid_ref, subpath).is_err() {
                        return AfResult::AfErrNotFound;
                    }
                    unsafe {
                        *out_node_id = passthrough_identity(branch_id, subpath);
                        // Leave the parent unset: adapters fall back to the
                        // identity of the directory item they already hold,
                        // which is authoritative here — an upper parent NodeId
                        // would disagree with the synthetic branch-root identity
                        // that `ResolvedBranchPath::BranchRoot` reports for `/`.
                        if !out_parent_id.is_null() {
                            *out_parent_id = 0;
                        }
                    }
                    AfResult::AfOk
                }
                Err(e) => fs_error_to_af_result(&e),
            }
        }
    }
}

/// Snapshot operations
#[no_mangle]
pub unsafe extern "C" fn af_snapshot_create(
    fs: AfFs,
    name: *const c_char,
    out_id: *mut AfSnapshotId,
) -> AfResult {
    if out_id.is_null() {
        return AfResult::AfErrInval;
    }

    let name_str = if name.is_null() {
        None
    } else {
        match unsafe { CStr::from_ptr(name) }.to_str() {
            Ok(s) => Some(s),
            Err(_) => return AfResult::AfErrInval,
        }
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    match core.snapshot_create(name_str) {
        Ok(snapshot_id) => {
            unsafe { (*out_id).bytes.copy_from_slice(&snapshot_id.0) };
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Control plane operations - accepts raw SSZ request bytes, returns raw SSZ response bytes.
///
/// Decodes SSZ-encoded `Request`, dispatches to the appropriate FsCore method,
/// and encodes the SSZ `Response` into the output buffer.
#[no_mangle]
pub unsafe extern "C" fn af_control_request(
    fs: AfFs,
    request_data: *const u8,
    request_len: usize,
    response_data: *mut u8,
    response_max_len: usize,
    response_actual_len: *mut usize,
) -> AfResult {
    if request_data.is_null() || response_data.is_null() || response_actual_len.is_null() {
        return AfResult::AfErrInval;
    }

    let request_bytes = unsafe { std::slice::from_raw_parts(request_data, request_len) };

    let request = match Request::from_ssz_bytes(request_bytes) {
        Ok(r) => r,
        Err(_) => {
            let resp = Response::error("SSZ decode error".into(), Some(22));
            return write_response(resp, response_data, response_max_len, response_actual_len);
        }
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => {
            let resp = Response::error("Invalid filesystem handle".into(), Some(22));
            return write_response(resp, response_data, response_max_len, response_actual_len);
        }
    };

    let response = handle_control_request(&core, request);
    write_response(
        response,
        response_data,
        response_max_len,
        response_actual_len,
    )
}

fn handle_control_request(core: &FsCore, request: Request) -> Response {
    match request {
        Request::SnapshotCreate((_, req)) => handle_snapshot_create(core, req),
        Request::SnapshotList(_) => {
            handle_snapshot_list(core, SnapshotListRequest {}, request.wants_genesis())
        }
        Request::BranchCreate((_, req)) => handle_branch_create(core, req),
        Request::BranchList(_) => handle_branch_list(core, request.wants_genesis()),
        Request::SnapshotExport((_, _)) => Response::error(
            "Snapshot export not supported via FFI control".into(),
            Some(95),
        ),
        Request::SnapshotExportRelease((_, _)) => Response::error(
            "Snapshot export release not supported via FFI control".into(),
            Some(95),
        ),
        Request::BranchDelete((_, req)) => handle_branch_delete(core, req),
        Request::SnapshotDelete((_, req)) => handle_snapshot_delete(core, req),
        // How many open file handles lie under a path, and nothing more
        // (`AgentHarborFS-Control-Messages.md` § Operations): no caller of
        // this path is daemon-scoped, so it gets counts, never the owners,
        // ids or paths of other processes' opens.
        Request::HandlesList((_, req)) => handles_count_reply(core, &req),
        Request::BranchBind((_, _)) => Response::error(
            "BranchBind not supported in FSKit mode. Use branch directories instead.".into(),
            Some(95),
        ),
        _ => Response::error("Unsupported control operation".into(), Some(95)),
    }
}

/// The reply to a `handles.list` control request on this library's control
/// path (`af_control_request`, which the FSKit extension serves through the
/// mount's `user.afs.rpc` extended attribute): counts only
/// (`AgentHarborFS-Control-Messages.md` § Operations). The prefix is
/// resolved by [`handles_count_scope`], as [`af_open`] resolves a path.
pub fn handles_count_reply(core: &FsCore, request: &HandlesListRequest) -> Response {
    core.handles_count_reply(request, handles_count_scope)
}

/// The open file handles a `handles.list` prefix covers on this library's
/// mount layout, resolved as [`af_open`] resolves a path (see
/// [`resolve_branch_path`]): `/branches/<id>/…` is a path in branch `<id>`,
/// `/branches/<id>` that whole branch, and `/` and `/branches` hold every
/// branch. Any other path is a path in the default branch, where a control
/// request, which names no process, resolves it (`FsCore::open` resolves a
/// path in the opener's bound branch, and an unbound one in the default).
pub fn handles_count_scope(prefix: &str) -> agentharborfs_core::OpenHandleScope {
    use agentharborfs_core::OpenHandleScope;
    match resolve_branch_path(prefix) {
        ResolvedBranchPath::Root | ResolvedBranchPath::BranchesContainer => OpenHandleScope::Every,
        ResolvedBranchPath::BranchRoot(branch) => OpenHandleScope::Branch(branch),
        ResolvedBranchPath::BranchPath(branch, path) => {
            OpenHandleScope::Under(branch, PathBuf::from(path))
        }
        ResolvedBranchPath::Regular => {
            OpenHandleScope::Under(agentharborfs_core::BranchId::DEFAULT, PathBuf::from(prefix))
        }
    }
}

fn handle_snapshot_create(core: &FsCore, req: SnapshotCreateRequest) -> Response {
    let name_str = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
    tracing::debug!(
        ?name_str,
        branch_id = ?req.branch_id.as_ref().map(|b| String::from_utf8_lossy(b).to_string()),
        "handle_snapshot_create"
    );
    let snapshot_result = if let Some(ref branch_bytes) = req.branch_id {
        let branch_hex = String::from_utf8_lossy(branch_bytes);
        tracing::debug!(
            branch_hex = %branch_hex,
            branch_bytes_len = branch_bytes.len(),
            "snapshot_create: parsing branch_id"
        );
        match branch_hex.parse::<agentharborfs_core::types::BranchId>() {
            Ok(bid) => {
                tracing::debug!(%bid, "snapshot_create: parsed BranchId, calling snapshot_create_for_branch");
                core.snapshot_create_for_branch(bid, name_str.as_deref())
            }
            Err(e) => {
                tracing::warn!(?e, "snapshot_create: FAILED to parse BranchId");
                Err(agentharborfs_core::FsError::InvalidArgument)
            }
        }
    } else {
        tracing::debug!("snapshot_create: no branch_id, calling snapshot_create on default branch");
        core.snapshot_create(name_str.as_deref())
    };
    match snapshot_result {
        Ok(snapshot_id) => {
            tracing::debug!(%snapshot_id, "snapshot_create: SUCCESS");
            let snapshots = core.snapshot_list();
            let name = snapshots
                .iter()
                .find(|(id, _)| *id == snapshot_id)
                .and_then(|(_, name)| name.clone());

            Response::snapshot_create(SnapshotInfo {
                id: snapshot_id.to_string().into_bytes(),
                name: name.map(|s| s.into_bytes()),
            })
        }
        Err(e) => {
            tracing::warn!(?e, "snapshot_create: ERROR");
            Response::error(format!("{:?}", e), Some(map_fs_error(&e)))
        }
    }
}

/// `snapshot.list`, at the version the request asked for (version 2 adds
/// each snapshot's source branch and orphan flag).
fn handle_snapshot_list(core: &FsCore, _req: SnapshotListRequest, with_genesis: bool) -> Response {
    let infos = core
        .snapshot_records()
        .into_iter()
        .map(|s| SnapshotGenesisInfo {
            id: s.id.to_string().into_bytes(),
            name: s.name.map(String::into_bytes),
            source_branch: s.source_branch.map(|b| b.to_string()).unwrap_or_default().into_bytes(),
            orphaned: s.orphaned,
        })
        .collect();
    Response::snapshot_list_reply(with_genesis, infos)
}

fn handle_branch_create(core: &FsCore, req: agentharborfs_proto::BranchCreateRequest) -> Response {
    let from_str = String::from_utf8_lossy(&req.from).to_string();
    let name_str = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
    tracing::debug!(?from_str, ?name_str, "handle_branch_create");
    let snapshot_id: agentharborfs_core::SnapshotId = match from_str.parse() {
        Ok(id) => {
            tracing::debug!(%id, "branch_create: parsed snapshot_id");
            id
        }
        Err(_) => {
            tracing::warn!(?from_str, "branch_create: FAILED to parse snapshot_id");
            return Response::error("Invalid snapshot ID".into(), Some(22));
        }
    };
    match core.branch_create_from_snapshot(snapshot_id, name_str.as_deref()) {
        Ok(branch_id) => {
            tracing::debug!(%branch_id, "branch_create: SUCCESS");
            let branches = core.branch_list();
            match branches.iter().find(|b| b.id == branch_id) {
                Some(info) => {
                    tracing::debug!(
                        ?info.name,
                        ?info.parent,
                        "branch_create: found in list"
                    );
                    Response::branch_create(BranchInfo {
                        id: info.id.to_string().into_bytes(),
                        name: info.name.clone().map(|s| s.into_bytes()),
                        parent: info.parent.map(|p| p.to_string()).unwrap_or_default().into_bytes(),
                    })
                }
                None => {
                    tracing::warn!("branch_create: branch NOT found in list after creation");
                    Response::error("Branch created but not found in list".into(), Some(5))
                }
            }
        }
        Err(e) => {
            tracing::warn!(?e, "branch_create: ERROR");
            Response::error(format!("{:?}", e), Some(map_fs_error(&e)))
        }
    }
}

fn handle_branch_delete(core: &FsCore, req: agentharborfs_proto::BranchDeleteRequest) -> Response {
    let branch_str = String::from_utf8_lossy(&req.branch).to_string();
    tracing::info!(?branch_str, force = req.force, "handle_branch_delete");
    let branch_id: agentharborfs_core::BranchId = match branch_str.parse() {
        Ok(id) => {
            tracing::info!(%id, "branch_delete: parsed branch_id");
            id
        }
        Err(_) => {
            tracing::warn!(?branch_str, "branch_delete: FAILED to parse branch_id");
            return Response::error("Invalid branch ID".into(), Some(22));
        }
    };
    match core.branch_delete(branch_id, req.force) {
        Ok(bytes_reclaimed) => {
            tracing::info!(%branch_id, bytes_reclaimed, "branch_delete: SUCCESS");
            Response::branch_delete(req.branch, bytes_reclaimed)
        }
        Err(e) => {
            tracing::warn!(?e, "branch_delete: ERROR");
            Response::error(format!("{:?}", e), Some(map_fs_error(&e)))
        }
    }
}

/// `snapshot.delete`: delete the snapshot and reclaim what only it held;
/// `EBUSY` while a live branch was made from it
/// (`AgentHarborFS-Control-Messages.md` § Operations).
fn handle_snapshot_delete(
    core: &FsCore,
    req: agentharborfs_proto::SnapshotDeleteRequest,
) -> Response {
    let snapshot_str = String::from_utf8_lossy(&req.snapshot).to_string();
    let snapshot_id: agentharborfs_core::SnapshotId = match snapshot_str.parse() {
        Ok(id) => id,
        Err(_) => return Response::error("Invalid snapshot ID".into(), Some(22)),
    };
    match core.snapshot_delete_reclaiming(snapshot_id) {
        Ok(bytes_reclaimed) => Response::snapshot_delete(req.snapshot, bytes_reclaimed),
        Err(agentharborfs_core::FsError::Busy) => Response::error(
            format!("snapshot {snapshot_str} is in use: a live branch was made from it"),
            Some(16),
        ),
        Err(e) => Response::error(format!("{:?}", e), Some(map_fs_error(&e))),
    }
}

/// `branch.list`, at the version the request asked for (version 2 adds each
/// branch's genesis parent).
fn handle_branch_list(core: &FsCore, with_genesis: bool) -> Response {
    let branches = core.branch_list();
    let infos = branches
        .into_iter()
        .map(|b| BranchGenesisInfo {
            id: b.id.to_string().into_bytes(),
            name: b.name.clone().map(|s| s.into_bytes()),
            parent: b.parent.map(|p| p.to_string()).unwrap_or_default().into_bytes(),
            parent_branch: b.parent_branch.map(|b| b.to_string()).unwrap_or_default().into_bytes(),
        })
        .collect();
    Response::branch_list_reply(with_genesis, infos)
}

fn map_fs_error(error: &agentharborfs_core::FsError) -> u32 {
    match error {
        agentharborfs_core::FsError::NotFound => 2,
        agentharborfs_core::FsError::AlreadyExists => 17,
        agentharborfs_core::FsError::AccessDenied => 13,
        agentharborfs_core::FsError::OperationNotPermitted => 1,
        agentharborfs_core::FsError::InvalidArgument => 22,
        agentharborfs_core::FsError::Busy => 16,
        agentharborfs_core::FsError::NoSpace => 28,
        agentharborfs_core::FsError::Unsupported => 95,
        _ => 5,
    }
}

unsafe fn write_response(
    response: Response,
    response_data: *mut u8,
    response_max_len: usize,
    response_actual_len: *mut usize,
) -> AfResult {
    let response_bytes = response.as_ssz_bytes();
    if response_bytes.len() > response_max_len {
        return AfResult::AfErrInval;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(response_bytes.as_ptr(), response_data, response_bytes.len());
        *response_actual_len = response_bytes.len();
    }
    AfResult::AfOk
}

/// Branch operations (legacy - kept for compatibility)
#[no_mangle]
pub unsafe extern "C" fn af_branch_create_from_snapshot(
    fs: AfFs,
    snap: AfSnapshotId,
    name: *const c_char,
    out_id: *mut AfBranchId,
) -> AfResult {
    if out_id.is_null() {
        return AfResult::AfErrInval;
    }

    let name_str = if name.is_null() {
        None
    } else {
        match unsafe { CStr::from_ptr(name) }.to_str() {
            Ok(s) => Some(s),
            Err(_) => return AfResult::AfErrInval,
        }
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let snapshot_id = agentharborfs_core::SnapshotId(snap.bytes);

    match core.branch_create_from_snapshot(snapshot_id, name_str) {
        Ok(branch_id) => {
            unsafe { (*out_id).id = branch_id.0 };
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Bind a process to a branch (interpose mode only)
#[no_mangle]
pub unsafe extern "C" fn af_bind_process_to_branch_for_interpose(
    fs: AfFs,
    pid: u32,
    branch: AfBranchId,
) -> AfResult {
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let branch_id = agentharborfs_core::BranchId(branch.id);

    match core.bind_process_to_branch_for_interpose_with_pid(branch_id, pid) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Check if a branch exists
#[no_mangle]
pub unsafe extern "C" fn af_branch_exists(
    fs: AfFs,
    branch: AfBranchId,
    out_exists: *mut bool,
) -> AfResult {
    if out_exists.is_null() {
        return AfResult::AfErrInval;
    }

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let branch_id = agentharborfs_core::BranchId(branch.id);
    let exists = core.branch_exists(branch_id);
    unsafe { *out_exists = exists };
    AfResult::AfOk
}

/// List all branches (returns JSON array in the output buffer)
/// Output format: JSON array of objects with id (hex string), name (optional), parent (hex string)
#[no_mangle]
pub unsafe extern "C" fn af_branch_list(
    fs: AfFs,
    out_buffer: *mut u8,
    buffer_size: usize,
) -> AfResult {
    if out_buffer.is_null() || buffer_size == 0 {
        return AfResult::AfErrInval;
    }

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let branches = core.branch_list();

    // Convert to JSON array
    let mut json_items = Vec::new();
    for branch in branches {
        let id_str = branch.id.to_string();
        let parent_str = branch.parent.map(|p| p.to_string()).unwrap_or_else(|| "null".to_string());
        let name_str =
            branch.name.map(|n| format!("\"{}\"", n)).unwrap_or_else(|| "null".to_string());

        let item = format!(
            "{{\"id\":\"{}\",\"parent\":{},\"name\":{}}}",
            id_str, parent_str, name_str
        );
        json_items.push(item);
    }

    let json_str = format!("[{}]", json_items.join(","));
    let json_bytes = json_str.as_bytes();

    if json_bytes.len() + 1 > buffer_size {
        // Buffer too small
        return AfResult::AfErrInval;
    }

    unsafe {
        ptr::copy_nonoverlapping(json_bytes.as_ptr(), out_buffer, json_bytes.len());
        *out_buffer.add(json_bytes.len()) = 0; // null terminator
    }

    AfResult::AfOk
}

/// File operations (minimal set)
#[no_mangle]
pub unsafe extern "C" fn af_mkdir(fs: AfFs, pid: u32, path: *const c_char, mode: u32) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }

    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    let result = match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            core.mkdir_in_branch(branch_id, pid_ref, Path::new(subpath), mode)
        }
        _ => core.mkdir(pid_ref, Path::new(path_str), mode),
    };
    match result {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn af_open(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    options_json: *const c_char,
    out_h: *mut AfHandleId,
) -> AfResult {
    if path.is_null() || options_json.is_null() || out_h.is_null() {
        return AfResult::AfErrInval;
    }

    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let options_str = match unsafe { CStr::from_ptr(options_json) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    // Parse options JSON - simplified for now
    let options: serde_json::Value = match serde_json::from_str(options_str) {
        Ok(o) => o,
        Err(_) => return AfResult::AfErrInval,
    };

    let open_options = OpenOptions {
        read: options.get("read").and_then(|v| v.as_bool()).unwrap_or(false),
        write: options.get("write").and_then(|v| v.as_bool()).unwrap_or(false),
        create: options.get("create").and_then(|v| v.as_bool()).unwrap_or(false),
        truncate: options.get("truncate").and_then(|v| v.as_bool()).unwrap_or(false),
        append: options.get("append").and_then(|v| v.as_bool()).unwrap_or(false),
        share: vec![], // Simplified
        stream: None,  // macOS uses xattrs instead
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);

    // Handle branch paths: /branches/<id>/path → open_in_branch
    let result = match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            if open_options.create {
                core.create_in_branch(branch_id, pid_ref, Path::new(subpath), &open_options)
            } else {
                core.open_in_branch(branch_id, pid_ref, Path::new(subpath), &open_options)
            }
        }
        _ => {
            if open_options.create {
                core.create(pid_ref, Path::new(path_str), &open_options)
            } else {
                core.open(pid_ref, Path::new(path_str), &open_options)
            }
        }
    };

    match result {
        Ok(handle_id) => {
            unsafe { *out_h = handle_id.0 };
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Create child by parent id and raw name bytes (0=file,1=dir)
#[no_mangle]
pub unsafe extern "C" fn af_create_child_by_id(
    fs: AfFs,
    parent_id: u64,
    name_ptr: *const u8,
    name_len: usize,
    item_type: u32,
    mode: u32,
    out_node_id: *mut u64,
) -> AfResult {
    if name_ptr.is_null() || out_node_id.is_null() {
        return AfResult::AfErrInval;
    }
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let name = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
    // Map synthetic branch root IDs to the actual root node (1).
    // af_resolve_id returns 0xAF_B0000000 | branch_bits for branch roots.
    let actual_parent_id = if parent_id & 0xFF_FF00_0000u64 == 0xAF_B000_0000u64 {
        1u64 // root node
    } else {
        parent_id
    };
    // Object numbers are per branch; this id-only entry point has always
    // addressed the default branch's tree (branch roots map to node 1 above).
    match core.create_child_by_id(
        agentharborfs_core::BranchId::DEFAULT,
        actual_parent_id,
        name,
        item_type,
        mode,
    ) {
        Ok(nid) => {
            unsafe {
                *out_node_id = nid;
            }
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn af_read(
    fs: AfFs,
    pid: u32,
    h: AfHandleId,
    off: u64,
    buf: *mut u8,
    len: u32,
    out_read: *mut u32,
) -> AfResult {
    if buf.is_null() || out_read.is_null() {
        return AfResult::AfErrInval;
    }

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let buffer = unsafe { std::slice::from_raw_parts_mut(buf, len as usize) };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match core.read(pid_ref, agentharborfs_core::HandleId(h), off, buffer) {
        Ok(bytes_read) => {
            unsafe { *out_read = bytes_read as u32 };
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn af_write(
    fs: AfFs,
    pid: u32,
    h: AfHandleId,
    off: u64,
    buf: *const u8,
    len: u32,
    out_written: *mut u32,
) -> AfResult {
    if buf.is_null() || out_written.is_null() {
        return AfResult::AfErrInval;
    }

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let buffer = unsafe { std::slice::from_raw_parts(buf, len as usize) };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match core.write(pid_ref, agentharborfs_core::HandleId(h), off, buffer) {
        Ok(bytes_written) => {
            unsafe { *out_written = bytes_written as u32 };
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn af_close(fs: AfFs, pid: u32, h: AfHandleId) -> AfResult {
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match core.close(pid_ref, agentharborfs_core::HandleId(h)) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Open by internal node id
#[no_mangle]
pub unsafe extern "C" fn af_open_by_id(
    fs: AfFs,
    pid: u32,
    node_id: u64,
    options_json: *const c_char,
    out_h: *mut AfHandleId,
) -> AfResult {
    if options_json.is_null() || out_h.is_null() {
        return AfResult::AfErrInval;
    }

    let options_str = match unsafe { CStr::from_ptr(options_json) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let options: serde_json::Value = match serde_json::from_str(options_str) {
        Ok(o) => o,
        Err(_) => return AfResult::AfErrInval,
    };
    let open_options = OpenOptions {
        read: options.get("read").and_then(|v| v.as_bool()).unwrap_or(false),
        write: options.get("write").and_then(|v| v.as_bool()).unwrap_or(false),
        create: options.get("create").and_then(|v| v.as_bool()).unwrap_or(false),
        truncate: options.get("truncate").and_then(|v| v.as_bool()).unwrap_or(false),
        append: options.get("append").and_then(|v| v.as_bool()).unwrap_or(false),
        share: vec![],
        stream: None,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);

    match core.open_by_id(pid_ref, node_id, &open_options) {
        Ok(handle_id) => {
            unsafe {
                *out_h = handle_id.0;
            }
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Get filesystem statistics
#[no_mangle]
pub unsafe extern "C" fn af_stats(fs: AfFs, out_stats: *mut u8, stats_size: usize) -> AfResult {
    if out_stats.is_null() || stats_size == 0 {
        return AfResult::AfErrInval;
    }

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let stats = core.stats();

    // Binary format: branches(u32) + snapshots(u32) + open_handles(u32) + bytes_in_memory(u64) + bytes_spilled(u64)
    // Total: 4 + 4 + 4 + 8 + 8 = 28 bytes
    if stats_size < 28 {
        return AfResult::AfErrInval;
    }

    unsafe {
        // Helper to write unaligned integers in little-endian order
        let base = out_stats;
        std::ptr::copy_nonoverlapping(stats.branches.to_le_bytes().as_ptr(), base.add(0), 4);
        std::ptr::copy_nonoverlapping(stats.snapshots.to_le_bytes().as_ptr(), base.add(4), 4);
        std::ptr::copy_nonoverlapping(stats.open_handles.to_le_bytes().as_ptr(), base.add(8), 4);
        std::ptr::copy_nonoverlapping(
            stats.bytes_in_memory.to_le_bytes().as_ptr(),
            base.add(12),
            8,
        );
        std::ptr::copy_nonoverlapping(stats.bytes_spilled.to_le_bytes().as_ptr(), base.add(20), 8);
    }
    AfResult::AfOk
}

/// Get file attributes
#[no_mangle]
pub unsafe extern "C" fn af_getattr(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    out_attrs: *mut u8,
    attrs_size: usize,
) -> AfResult {
    if path.is_null() || out_attrs.is_null() || attrs_size == 0 {
        return AfResult::AfErrInval;
    }

    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);

    // Handle synthetic branch paths
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchesContainer => {
            return write_synthetic_dir_attrs(out_attrs, attrs_size);
        }
        ResolvedBranchPath::BranchRoot(branch_id) => {
            // Validate branch exists, then return synthetic dir attrs
            let branches = core.branch_list();
            if branches.iter().any(|b| b.id == branch_id) {
                return write_synthetic_dir_attrs(out_attrs, attrs_size);
            } else {
                return AfResult::AfErrNotFound;
            }
        }
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            // Dispatch to branch-specific getattr
            match core.getattr_in_branch(branch_id, pid_ref, std::path::Path::new(subpath)) {
                Ok(attrs) => {
                    return write_attrs_to_buffer(&attrs, out_attrs, attrs_size);
                }
                Err(e) => return fs_error_to_af_result(&e),
            }
        }
        _ => {} // Root and Regular fall through to default
    }

    match core.getattr(pid_ref, std::path::Path::new(path_str)) {
        Ok(attrs) => {
            // Rich binary format for FSKit bridge (little endian):
            // off 0:  len              u64
            // off 8:  file_type        u8  (0=file,1=dir,2=symlink)
            // off 9:  mode             u32 (POSIX mode)
            // off 13: uid              u32
            // off 17: gid              u32
            // off 21: atime            i64 (seconds)
            // off 29: mtime            i64
            // off 21: nlink            u32
            // off 25: atime            i64
            // off 33: mtime            i64
            // off 41: ctime            i64
            // off 49: birthtime        i64
            // total 57 bytes; align to 60 for safety
            let min = 60usize;
            if attrs_size < min {
                return AfResult::AfErrInval;
            }

            let file_type = if attrs.is_symlink {
                2u8
            } else if attrs.is_dir {
                1u8
            } else if let Some(ref sk) = attrs.special_kind {
                match sk {
                    agentharborfs_core::SpecialNodeKind::Fifo => 3u8,
                    agentharborfs_core::SpecialNodeKind::CharDevice { .. } => 4u8,
                    agentharborfs_core::SpecialNodeKind::BlockDevice { .. } => 5u8,
                    agentharborfs_core::SpecialNodeKind::Socket => 6u8,
                }
            } else {
                0u8
            };

            // Synthesize a POSIX-like mode from per-class FileMode and dir bit
            let mut mode: u32 = 0;
            let (ur, uw, ux) = (
                attrs.mode_user.read,
                attrs.mode_user.write,
                attrs.mode_user.exec,
            );
            let (gr, gw, gx) = (
                attrs.mode_group.read,
                attrs.mode_group.write,
                attrs.mode_group.exec,
            );
            let (or, ow, ox) = (
                attrs.mode_other.read,
                attrs.mode_other.write,
                attrs.mode_other.exec,
            );
            if ur {
                mode |= 0o400
            }
            if uw {
                mode |= 0o200
            }
            if ux {
                mode |= 0o100
            }
            if gr {
                mode |= 0o040
            }
            if gw {
                mode |= 0o020
            }
            if gx {
                mode |= 0o010
            }
            if or {
                mode |= 0o004
            }
            if ow {
                mode |= 0o002
            }
            if ox {
                mode |= 0o001
            }
            if attrs.is_dir {
                mode |= 0o040000
            } else if attrs.is_symlink {
                mode |= 0o120000
            } else {
                mode |= 0o100000
            }

            unsafe {
                let base = out_attrs;
                std::ptr::copy_nonoverlapping(attrs.len.to_le_bytes().as_ptr(), base.add(0), 8);
                *base.add(8) = file_type;
                std::ptr::copy_nonoverlapping(mode.to_le_bytes().as_ptr(), base.add(9), 4);
                std::ptr::copy_nonoverlapping(attrs.uid.to_le_bytes().as_ptr(), base.add(13), 4);
                std::ptr::copy_nonoverlapping(attrs.gid.to_le_bytes().as_ptr(), base.add(17), 4);
                std::ptr::copy_nonoverlapping(attrs.nlink.to_le_bytes().as_ptr(), base.add(21), 4);
                std::ptr::copy_nonoverlapping(
                    attrs.times.atime.to_le_bytes().as_ptr(),
                    base.add(25),
                    8,
                );
                std::ptr::copy_nonoverlapping(
                    attrs.times.mtime.to_le_bytes().as_ptr(),
                    base.add(33),
                    8,
                );
                std::ptr::copy_nonoverlapping(
                    attrs.times.ctime.to_le_bytes().as_ptr(),
                    base.add(41),
                    8,
                );
                std::ptr::copy_nonoverlapping(
                    attrs.times.birthtime.to_le_bytes().as_ptr(),
                    base.add(49),
                    8,
                );
            }
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Set times (utimens-like) on a path
#[no_mangle]
pub unsafe extern "C" fn af_set_times(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    atime: i64,
    mtime: i64,
    ctime: i64,
    birthtime: i64,
) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    let times = agentharborfs_core::FileTimes {
        atime,
        atime_nsec: 0,
        mtime,
        mtime_nsec: 0,
        ctime,
        ctime_nsec: 0,
        birthtime,
        birthtime_nsec: 0,
    };
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            match core.set_times_in_branch(branch_id, pid_ref, std::path::Path::new(subpath), times)
            {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        _ => match core.set_times(pid_ref, std::path::Path::new(path_str), times) {
            Ok(()) => AfResult::AfOk,
            Err(e) => fs_error_to_af_result(&e),
        },
    }
}

/// Set mode (chmod-like)
#[no_mangle]
pub unsafe extern "C" fn af_set_mode(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    mode: u32,
) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            match core.set_mode_in_branch(branch_id, pid_ref, std::path::Path::new(subpath), mode) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        _ => match core.set_mode(pid_ref, std::path::Path::new(path_str), mode) {
            Ok(()) => AfResult::AfOk,
            Err(e) => fs_error_to_af_result(&e),
        },
    }
}

/// Truncate file by path to a given length.
///
/// Called by the FSKit extension when `setAttributes(.size)` is invoked
/// (which is how macOS translates `ftruncate()` on FSKit volumes).
#[no_mangle]
pub unsafe extern "C" fn af_truncate(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    length: u64,
) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            match core.truncate_in_branch(branch_id, pid_ref, Path::new(subpath), length) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        _ => match core.truncate(pid_ref, Path::new(path_str), length) {
            Ok(()) => AfResult::AfOk,
            Err(e) => fs_error_to_af_result(&e),
        },
    }
}

/// Set owner (chown-like)
#[no_mangle]
pub unsafe extern "C" fn af_set_owner(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    uid: u32,
    gid: u32,
) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            match core.set_owner_in_branch(
                branch_id,
                pid_ref,
                std::path::Path::new(subpath),
                uid,
                gid,
            ) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        _ => match core.set_owner(pid_ref, std::path::Path::new(path_str), uid, gid) {
            Ok(()) => AfResult::AfOk,
            Err(e) => fs_error_to_af_result(&e),
        },
    }
}

/// Rename path (no overwrite)
#[no_mangle]
pub unsafe extern "C" fn af_rename(
    fs: AfFs,
    pid: u32,
    old_path: *const c_char,
    new_path: *const c_char,
) -> AfResult {
    if old_path.is_null() || new_path.is_null() {
        return AfResult::AfErrInval;
    }
    let old_str = match unsafe { CStr::from_ptr(old_path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let new_str = match unsafe { CStr::from_ptr(new_path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    match (resolve_branch_path(old_str), resolve_branch_path(new_str)) {
        (
            ResolvedBranchPath::BranchPath(old_branch, old_sub),
            ResolvedBranchPath::BranchPath(new_branch, new_sub),
        ) => {
            if old_branch != new_branch {
                return AfResult::AfErrInval; // cross-branch rename not supported
            }
            match core.rename_in_branch(
                old_branch,
                pid_ref,
                std::path::Path::new(old_sub),
                std::path::Path::new(new_sub),
            ) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        (ResolvedBranchPath::BranchPath(..), _) | (_, ResolvedBranchPath::BranchPath(..)) => {
            AfResult::AfErrInval // cross-branch rename not supported
        }
        _ => {
            match core.rename(
                pid_ref,
                std::path::Path::new(old_str),
                std::path::Path::new(new_str),
            ) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
    }
}

/// Enumerate directory names (NUL-delimited into buffer)
#[no_mangle]
pub unsafe extern "C" fn af_readdir(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    out_buf: *mut u8,
    buf_size: usize,
    out_len: *mut usize,
) -> AfResult {
    if path.is_null() || out_buf.is_null() || out_len.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core_ref = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);

    // Handle synthetic branch paths in readdir
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::Root => {
            // Root directory: return real entries + synthetic "branches" and ".agentharborfs"
            let mut offset = 0usize;
            // First add entries from the default branch's root
            if let Ok(entries) = core_ref.readdir_plus_raw(pid_ref, std::path::Path::new("/")) {
                for (name_bytes, _attrs) in entries {
                    let need = name_bytes.len() + 1;
                    if offset + need > buf_size {
                        break;
                    }
                    unsafe {
                        ptr::copy_nonoverlapping(
                            name_bytes.as_ptr(),
                            out_buf.add(offset),
                            name_bytes.len(),
                        );
                        *out_buf.add(offset + name_bytes.len()) = 0;
                    }
                    offset += need;
                }
            }
            // Add synthetic "branches" entry
            let branches_name = b"branches";
            if offset + branches_name.len() < buf_size {
                unsafe {
                    ptr::copy_nonoverlapping(
                        branches_name.as_ptr(),
                        out_buf.add(offset),
                        branches_name.len(),
                    );
                    *out_buf.add(offset + branches_name.len()) = 0;
                }
                offset += branches_name.len() + 1;
            }
            unsafe {
                *out_len = offset;
            }
            return AfResult::AfOk;
        }
        ResolvedBranchPath::BranchesContainer => {
            // List all branch IDs as directory entries
            let branches = core_ref.branch_list();
            let mut offset = 0usize;
            for branch in branches {
                let name = format!("{}", branch.id);
                let name_bytes = name.as_bytes();
                let need = name_bytes.len() + 1;
                if offset + need > buf_size {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        name_bytes.as_ptr(),
                        out_buf.add(offset),
                        name_bytes.len(),
                    );
                    *out_buf.add(offset + name_bytes.len()) = 0;
                }
                offset += need;
            }
            unsafe {
                *out_len = offset;
            }
            return AfResult::AfOk;
        }
        ResolvedBranchPath::BranchRoot(branch_id) => {
            // List root of specific branch
            let handle =
                match core_ref.opendir_in_branch(branch_id, pid_ref, std::path::Path::new("/")) {
                    Ok(h) => h,
                    Err(e) => return fs_error_to_af_result(&e),
                };
            let mut offset = 0usize;
            while let Ok(Some(entry)) = core_ref.readdir(pid_ref, handle) {
                let name_bytes = entry.name.as_bytes();
                let need = name_bytes.len() + 1;
                if offset + need > buf_size {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        name_bytes.as_ptr(),
                        out_buf.add(offset),
                        name_bytes.len(),
                    );
                    *out_buf.add(offset + name_bytes.len()) = 0;
                }
                offset += need;
            }
            unsafe {
                *out_len = offset;
            }
            return AfResult::AfOk;
        }
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            let handle =
                match core_ref.opendir_in_branch(branch_id, pid_ref, std::path::Path::new(subpath))
                {
                    Ok(h) => h,
                    Err(e) => return fs_error_to_af_result(&e),
                };
            let mut offset = 0usize;
            while let Ok(Some(entry)) = core_ref.readdir(pid_ref, handle) {
                let name_bytes = entry.name.as_bytes();
                let need = name_bytes.len() + 1;
                if offset + need > buf_size {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        name_bytes.as_ptr(),
                        out_buf.add(offset),
                        name_bytes.len(),
                    );
                    *out_buf.add(offset + name_bytes.len()) = 0;
                }
                offset += need;
            }
            unsafe {
                *out_len = offset;
            }
            return AfResult::AfOk;
        }
        ResolvedBranchPath::Regular => {}
    }

    match core_ref.readdir_plus_raw(pid_ref, std::path::Path::new(path_str)) {
        Ok(entries) => {
            let mut offset = 0usize;
            for (name_bytes, _attrs) in entries {
                let need = name_bytes.len() + 1; // plus NUL
                if offset + need > buf_size {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        name_bytes.as_ptr(),
                        out_buf.add(offset),
                        name_bytes.len(),
                    );
                }
                offset += name_bytes.len();
                unsafe {
                    *out_buf.add(offset) = 0;
                }
                offset += 1;
            }
            unsafe {
                *out_len = offset;
            }
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Xattr get
#[no_mangle]
pub unsafe extern "C" fn af_xattr_get(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    name: *const c_char,
    out_buf: *mut u8,
    buf_size: usize,
    out_len: *mut usize,
) -> AfResult {
    if path.is_null() || name.is_null() || out_buf.is_null() || out_len.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let name_str = match unsafe { CStr::from_ptr(name) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    match core.xattr_get(pid_ref, std::path::Path::new(path_str), name_str) {
        Ok(val) => {
            let n = val.len().min(buf_size);
            unsafe {
                ptr::copy_nonoverlapping(val.as_ptr(), out_buf, n);
                *out_len = n;
            }
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Xattr set
#[no_mangle]
pub unsafe extern "C" fn af_xattr_set(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    name: *const c_char,
    value: *const u8,
    value_len: usize,
) -> AfResult {
    if path.is_null() || name.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let name_str = match unsafe { CStr::from_ptr(name) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    let val = if value.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(value, value_len).to_vec() }
    };
    match core.xattr_set(pid_ref, std::path::Path::new(path_str), name_str, &val) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Xattr list - returns NUL-delimited names
#[no_mangle]
pub unsafe extern "C" fn af_xattr_list(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    out_buf: *mut u8,
    buf_size: usize,
    out_len: *mut usize,
) -> AfResult {
    if path.is_null() || out_buf.is_null() || out_len.is_null() {
        return AfResult::AfErrInval;
    }
    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };
    let pid_ref = &agentharborfs_core::PID::new(pid);
    match core.xattr_list(pid_ref, std::path::Path::new(path_str)) {
        Ok(names) => {
            let mut offset = 0usize;
            for n in names {
                let bytes = n.as_bytes();
                let need = bytes.len() + 1;
                if offset + need > buf_size {
                    break;
                }
                unsafe {
                    ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.add(offset), bytes.len());
                }
                offset += bytes.len();
                unsafe {
                    *out_buf.add(offset) = 0;
                }
                offset += 1;
            }
            unsafe {
                *out_len = offset;
            }
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Remove directory
#[no_mangle]
pub unsafe extern "C" fn af_rmdir(fs: AfFs, pid: u32, path: *const c_char) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }

    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            match core.rmdir_in_branch(branch_id, pid_ref, std::path::Path::new(subpath)) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        _ => match core.rmdir(pid_ref, std::path::Path::new(path_str)) {
            Ok(()) => AfResult::AfOk,
            Err(e) => fs_error_to_af_result(&e),
        },
    }
}

/// Unlink file
#[no_mangle]
pub unsafe extern "C" fn af_unlink(fs: AfFs, pid: u32, path: *const c_char) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }

    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            match core.unlink_in_branch(branch_id, pid_ref, std::path::Path::new(subpath)) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        _ => match core.unlink(pid_ref, std::path::Path::new(path_str)) {
            Ok(()) => AfResult::AfOk,
            Err(e) => fs_error_to_af_result(&e),
        },
    }
}

/// Create hard link
#[no_mangle]
pub unsafe extern "C" fn af_link(
    fs: AfFs,
    pid: u32,
    oldpath: *const c_char,
    newpath: *const c_char,
) -> AfResult {
    if oldpath.is_null() || newpath.is_null() {
        return AfResult::AfErrInval;
    }

    let oldpath_str = match unsafe { CStr::from_ptr(oldpath) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let newpath_str = match unsafe { CStr::from_ptr(newpath) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match (
        resolve_branch_path(oldpath_str),
        resolve_branch_path(newpath_str),
    ) {
        (
            ResolvedBranchPath::BranchPath(branch_id, old_sub),
            ResolvedBranchPath::BranchPath(branch_id2, new_sub),
        ) if branch_id == branch_id2 => {
            match core.link_in_branch(
                branch_id,
                pid_ref,
                std::path::Path::new(old_sub),
                std::path::Path::new(new_sub),
            ) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        (ResolvedBranchPath::BranchPath(..), ResolvedBranchPath::BranchPath(..)) => {
            // Cross-branch hard links are not supported
            AfResult::AfErrInval
        }
        _ => {
            match core.link(
                pid_ref,
                std::path::Path::new(oldpath_str),
                std::path::Path::new(newpath_str),
            ) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
    }
}

/// Create special node (FIFO, device, etc.)
#[no_mangle]
pub unsafe extern "C" fn af_mknod(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    mode: u32,
    dev: u64,
) -> AfResult {
    if path.is_null() {
        return AfResult::AfErrInval;
    }

    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match core.mknod(pid_ref, std::path::Path::new(path_str), mode, dev) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Create symbolic link
#[no_mangle]
pub unsafe extern "C" fn af_symlink(
    fs: AfFs,
    pid: u32,
    target: *const c_char,
    linkpath: *const c_char,
) -> AfResult {
    if target.is_null() || linkpath.is_null() {
        return AfResult::AfErrInval;
    }

    let target_str = match unsafe { CStr::from_ptr(target) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let linkpath_str = match unsafe { CStr::from_ptr(linkpath) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    match resolve_branch_path(linkpath_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            match core.symlink_in_branch(
                branch_id,
                pid_ref,
                std::path::Path::new(target_str),
                std::path::Path::new(subpath),
            ) {
                Ok(()) => AfResult::AfOk,
                Err(e) => fs_error_to_af_result(&e),
            }
        }
        _ => match core.symlink(pid_ref, target_str, std::path::Path::new(linkpath_str)) {
            Ok(()) => AfResult::AfOk,
            Err(e) => fs_error_to_af_result(&e),
        },
    }
}

/// Read symbolic link
#[no_mangle]
pub unsafe extern "C" fn af_readlink(
    fs: AfFs,
    pid: u32,
    path: *const c_char,
    out_target: *mut c_char,
    target_size: usize,
) -> AfResult {
    if path.is_null() || out_target.is_null() || target_size == 0 {
        return AfResult::AfErrInval;
    }

    let path_str = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    let pid_ref = &agentharborfs_core::PID::new(pid);
    let result = match resolve_branch_path(path_str) {
        ResolvedBranchPath::BranchPath(branch_id, subpath) => {
            core.readlink_in_branch(branch_id, pid_ref, std::path::Path::new(subpath))
        }
        _ => core.readlink(pid_ref, std::path::Path::new(path_str)),
    };
    match result {
        Ok(target) => {
            let target_bytes = target.as_bytes();
            let len = target_bytes.len().min(target_size - 1);

            unsafe {
                ptr::copy_nonoverlapping(target_bytes.as_ptr(), out_target as *mut u8, len);
                *out_target.add(len) = 0; // null terminator
            }

            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Physical extent on the backing device.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AfBlockExtent {
    /// Byte offset from the start of the device.
    pub device_offset: u64,
    /// Length in bytes.
    pub length: u64,
}

/// Get the physical extents for a file's content on the backing device.
/// This is used by FSKit's blockmapFile() to enable kernel-direct I/O.
///
/// Returns AfOk on success, error code on failure.
/// `out_count` is set to the number of extents written to `out_extents`.
/// If the backend doesn't support physical extent mapping, returns AfOk with out_count=0.
#[no_mangle]
pub unsafe extern "C" fn af_get_file_extents(
    fs: AfFs,
    branch_id_ptr: *const c_char,
    path_ptr: *const c_char,
    offset: u64,
    length: u64,
    out_extents: *mut AfBlockExtent,
    max_extents: u32,
    out_count: *mut u32,
) -> AfResult {
    if branch_id_ptr.is_null() || path_ptr.is_null() || out_extents.is_null() || out_count.is_null()
    {
        return AfResult::AfErrInval;
    }

    let branch_str = match unsafe { CStr::from_ptr(branch_id_ptr) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let branch_id: agentharborfs_core::BranchId = match branch_str.parse() {
        Ok(id) => id,
        Err(_) => return AfResult::AfErrInval,
    };

    let path_str = match unsafe { CStr::from_ptr(path_ptr) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    match core.get_file_physical_extent(branch_id, Path::new(path_str), offset, length) {
        Ok(extents) => {
            let count = extents.len().min(max_extents as usize);
            for (i, &(dev_offset, len)) in extents.iter().take(count).enumerate() {
                unsafe {
                    *out_extents.add(i) = AfBlockExtent {
                        device_offset: dev_offset,
                        length: len,
                    };
                }
            }
            unsafe { *out_count = count as u32 };
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Blockmap a file for kernel-offloaded I/O.
///
/// For writes (`is_write=1`): triggers COW if needed, allocates device extents.
/// For reads (`is_write=0`): resolves extent chain (including COW fallthrough).
///
/// Returns AfOk on success. `out_count` is set to the number of extents.
#[no_mangle]
pub unsafe extern "C" fn af_blockmap_file(
    fs: AfFs,
    branch_id_ptr: *const c_char,
    path_ptr: *const c_char,
    offset: u64,
    length: u64,
    is_write: u32,
    out_extents: *mut AfBlockExtent,
    max_extents: u32,
    out_count: *mut u32,
) -> AfResult {
    if branch_id_ptr.is_null() || path_ptr.is_null() || out_extents.is_null() || out_count.is_null()
    {
        return AfResult::AfErrInval;
    }

    let branch_str = match unsafe { CStr::from_ptr(branch_id_ptr) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let branch_id: agentharborfs_core::BranchId = if branch_str == "default" {
        agentharborfs_core::BranchId::DEFAULT
    } else {
        match branch_str.parse() {
            Ok(id) => id,
            Err(_) => return AfResult::AfErrInval,
        }
    };
    let path_str = match unsafe { CStr::from_ptr(path_ptr) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    match core.blockmap_file(
        branch_id,
        Path::new(path_str),
        offset,
        length,
        is_write != 0,
    ) {
        Ok(extents) => {
            let count = extents.len().min(max_extents as usize);
            for (i, &(dev_offset, len)) in extents.iter().take(count).enumerate() {
                unsafe {
                    *out_extents.add(i) = AfBlockExtent {
                        device_offset: dev_offset,
                        length: len,
                    };
                }
            }
            unsafe { *out_count = count as u32 };
            AfResult::AfOk
        }
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Notify the VFS that kernel I/O completed (FSKit `completeIO`).
///
/// Updates file size metadata after the kernel wrote directly to the
/// block device, bypassing the VFS write path.
#[no_mangle]
pub unsafe extern "C" fn af_complete_io(
    fs: AfFs,
    branch_id_ptr: *const c_char,
    path_ptr: *const c_char,
    offset: u64,
    length: u64,
    is_write: u32,
) -> AfResult {
    if branch_id_ptr.is_null() || path_ptr.is_null() {
        return AfResult::AfErrInval;
    }

    let branch_str = match unsafe { CStr::from_ptr(branch_id_ptr) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };
    let branch_id: agentharborfs_core::BranchId = if branch_str == "default" {
        agentharborfs_core::BranchId::DEFAULT
    } else {
        match branch_str.parse() {
            Ok(id) => id,
            Err(_) => return AfResult::AfErrInval,
        }
    };
    let path_str = match unsafe { CStr::from_ptr(path_ptr) }.to_str() {
        Ok(s) => s,
        Err(_) => return AfResult::AfErrInval,
    };

    let core = match get_core(fs) {
        Some(c) => c,
        None => return AfResult::AfErrInval,
    };

    match core.complete_io(
        branch_id,
        Path::new(path_str),
        offset,
        length,
        is_write != 0,
    ) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Initialize the device allocator for kernel-offloaded I/O.
///
/// Switches the FsCore's storage backend to `DeviceAllocatorBackend`
/// with the given device capacity and block size. Must be called before
/// any file operations on the offloaded volume.
#[no_mangle]
pub unsafe extern "C" fn af_init_device_allocator(
    fs: AfFs,
    device_capacity: u64,
    block_size: u64,
) -> AfResult {
    tracing::info!(
        "af_init_device_allocator: fs={}, capacity={}, block_size={}",
        fs,
        device_capacity,
        block_size
    );

    let mut instances = FS_INSTANCES.lock().unwrap();
    let core = match instances.get_mut(&fs).and_then(Arc::get_mut) {
        Some(c) => c,
        None => {
            tracing::error!("af_init_device_allocator: fs handle {} not found", fs);
            return AfResult::AfErrInval;
        }
    };

    let backend = agentharborfs_core::device_allocator::DeviceAllocatorBackend::new(
        device_capacity,
        block_size,
    );
    core.set_storage(std::sync::Arc::new(backend));
    AfResult::AfOk
}

/// Set the aggregate capacity, in bytes, that the storage backend enforces
/// and that `statfs` advertises.
///
/// The user-space (InMemory) counterpart of `af_init_device_allocator`: an
/// adapter that mounts a volume of a known size calls exactly one of the two,
/// depending on which backstore the mount selected, so the volume's advertised
/// size always matches the limit the core enforces.
///
/// Passing 0 means "no limit".
///
/// Returns `AfErrUnsupported` when the active backend does not enforce a
/// capacity (e.g. the device allocator, whose capacity is fixed at init).
#[no_mangle]
pub unsafe extern "C" fn af_set_memory_limit(fs: AfFs, max_bytes: u64) -> AfResult {
    tracing::info!("af_set_memory_limit: fs={}, max_bytes={}", fs, max_bytes);

    let core = match get_core(fs) {
        Some(c) => c,
        None => {
            tracing::error!("af_set_memory_limit: fs handle {} not found", fs);
            return AfResult::AfErrInval;
        }
    };

    let limit = if max_bytes == 0 {
        None
    } else {
        Some(max_bytes)
    };
    match core.set_memory_limit(limit) {
        Ok(()) => AfResult::AfOk,
        Err(e) => fs_error_to_af_result(&e),
    }
}

/// Aggregate capacity, in bytes, that the active storage backend enforces.
///
/// Adapters report this as the volume size so that the space a volume
/// advertises and the space the core will actually hand out are the same
/// number by construction, rather than two constants maintained separately.
///
/// Returns 0 for an unknown handle, and `u64::MAX` when the backend enforces
/// no limit.
#[no_mangle]
pub unsafe extern "C" fn af_capacity_bytes(fs: AfFs) -> u64 {
    match get_core(fs) {
        Some(core) => core.capacity_bytes().unwrap_or(u64::MAX),
        None => {
            tracing::error!("af_capacity_bytes: fs handle {} not found", fs);
            0
        }
    }
}

/// The answer [`af_fs_enforces_permissions`] gives for a handle it does not
/// know: no answer, as distinct from either setting.
pub const AF_ENFORCES_PERMISSIONS_UNKNOWN_HANDLE: i32 = -1;

/// Whether the core behind `fs` enforces POSIX permissions: its
/// `security.enforce_posix_permissions` setting
/// (`specs/AgentHarborFS/AgentHarborFS-Permissions.md` § Configuration).
///
/// The FSKit adapter decides with it what a call that carries no caller
/// identity does (`specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md`
/// § Caller Identity, SEC-984): it asks the core each time and keeps no copy,
/// so the core's configuration is the only place the setting lives.
///
/// Returns 1 when the core enforces permissions, 0 when it does not, and
/// [`AF_ENFORCES_PERMISSIONS_UNKNOWN_HANDLE`] (-1) for an unknown handle.
#[no_mangle]
pub unsafe extern "C" fn af_fs_enforces_permissions(fs: AfFs) -> i32 {
    match get_core(fs) {
        Some(core) => i32::from(core.config().security.enforce_posix_permissions),
        None => {
            tracing::error!("af_fs_enforces_permissions: fs handle {} not found", fs);
            AF_ENFORCES_PERMISSIONS_UNKNOWN_HANDLE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssz::{Decode, Encode};
    use std::ffi::CString;

    fn create_test_fs() -> u64 {
        let config = r#"{"max_memory_bytes": 67108864, "max_open_handles": 1024, "max_branches": 10, "max_snapshots": 10}"#;
        let c_config = CString::new(config).unwrap();
        let mut handle: u64 = 0;
        let result = unsafe { af_fs_create(c_config.as_ptr(), &mut handle) };
        assert_eq!(result as i32, 0, "af_fs_create should succeed");
        assert!(handle > 0, "handle should be non-zero");
        handle
    }

    /// A pass-through file's identity must not change when it is copied up.
    ///
    /// Adapters bind kernel object identity to what `af_resolve_id` reports.
    /// On FSKit, an identity that changes under the kernel makes it silently
    /// stop dispatching `removeItem` — `unlink()` returns 0, the adapter is
    /// never called, and the file is still there on the next `stat()`. That
    /// was the failure behind `test_overlay_recreate` and
    /// `test_overlay_metadata_mutation`: both mutate the file (copying it up)
    /// before deleting it, and the in-extension trace showed the same path
    /// resolving first to a pass-through identity and then to a real node id.
    ///
    /// The identity is only required to be STABLE, not to have any particular
    /// value, so that is what this asserts.
    #[test]
    fn passthrough_identity_survives_copy_up() {
        let lower = tempfile::tempdir().expect("tempdir");
        std::fs::write(lower.path().join("f.txt"), b"LOWER").unwrap();

        let fs = create_test_fs();
        let lower_root = CString::new(lower.path().to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { af_set_overlay_root(fs, lower_root.as_ptr()) } as i32,
            0
        );

        let path = CString::new("/f.txt").unwrap();
        let resolve = || {
            let (mut nid, mut par) = (0u64, 0u64);
            let rc = unsafe { af_resolve_id(fs, 1, path.as_ptr(), &mut nid, &mut par) } as i32;
            (rc, nid)
        };

        let (rc_before, id_before) = resolve();
        assert_eq!(rc_before, 0, "a lower-only path must resolve");
        assert_ne!(
            id_before & PASSTHROUGH_IDENTITY_TAG,
            0,
            "a lower-only path must carry the pass-through tag"
        );

        // Write to it — this copies the file up into the upper layer.
        let options = CString::new(r#"{"read":true,"write":true}"#).unwrap();
        let mut handle = 0u64;
        assert_eq!(
            unsafe { af_open(fs, 1, path.as_ptr(), options.as_ptr(), &mut handle) } as i32,
            0,
            "opening a lower file for write must succeed"
        );
        let data = b"UPPER";
        let mut written = 0u32;
        assert_eq!(
            unsafe {
                af_write(
                    fs,
                    1,
                    handle,
                    0,
                    data.as_ptr(),
                    data.len() as u32,
                    &mut written,
                )
            } as i32,
            0,
            "writing must succeed"
        );
        assert_eq!(unsafe { af_close(fs, 1, handle) } as i32, 0);

        let (rc_after, id_after) = resolve();
        assert_eq!(rc_after, 0, "the path must still resolve after copy-up");
        assert_eq!(
            id_after, id_before,
            "identity MUST survive copy-up; a change here makes FSKit stop \
             dispatching removeItem, so unlink() succeeds without deleting"
        );

        // And once deleted it must be gone, not resurrected from the lower layer.
        assert_eq!(
            unsafe { af_unlink(fs, 1, path.as_ptr()) } as i32,
            0,
            "unlink must succeed"
        );
        let (rc_deleted, _) = resolve();
        assert_ne!(
            rc_deleted, 0,
            "a deleted pass-through file must not resolve"
        );
    }

    /// A file that never existed below keeps its real node id — the stable
    /// identity above must not swallow ordinary upper-only files.
    #[test]
    fn upper_only_file_keeps_its_real_node_identity() {
        let lower = tempfile::tempdir().expect("tempdir");
        let fs = create_test_fs();
        let lower_root = CString::new(lower.path().to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { af_set_overlay_root(fs, lower_root.as_ptr()) } as i32,
            0
        );

        let path = CString::new("/fresh.txt").unwrap();
        let options = CString::new(r#"{"read":true,"write":true,"create":true}"#).unwrap();
        let mut handle = 0u64;
        assert_eq!(
            unsafe { af_open(fs, 1, path.as_ptr(), options.as_ptr(), &mut handle) } as i32,
            0,
            "creating an upper-only file must succeed"
        );
        assert_eq!(unsafe { af_close(fs, 1, handle) } as i32, 0);

        let (mut nid, mut par) = (0u64, 0u64);
        assert_eq!(
            unsafe { af_resolve_id(fs, 1, path.as_ptr(), &mut nid, &mut par) } as i32,
            0,
            "an upper-only file must resolve"
        );
        assert_eq!(
            nid & PASSTHROUGH_IDENTITY_TAG,
            0,
            "a file with no lower-layer counterpart must report its real node \
             id, not a synthetic pass-through identity"
        );
    }

    /// A volume must never advertise more space than the core will hand out.
    ///
    /// Regression test for an FSKit mount that reported 20 GiB free through
    /// `statfs` while its core enforced a hardcoded 64 MiB ceiling: ordinary
    /// writes and truncates failed with ENOSPC on a volume `df` called empty,
    /// and `test_large_file_ops2` failed at "truncate to 10MB" for the
    /// InMemory backstore while the BumpAllocator case passed.
    ///
    /// Asserts the invariant rather than any particular number, so it also
    /// fails if the two values are ever wired to separate sources again.
    #[test]
    fn advertised_capacity_matches_the_enforced_limit() {
        let fs = create_test_fs();

        let capacity = 8 * 1024 * 1024u64;
        assert_eq!(
            unsafe { af_set_memory_limit(fs, capacity) } as i32,
            0,
            "af_set_memory_limit must succeed for the InMemory backstore"
        );
        assert_eq!(
            unsafe { af_capacity_bytes(fs) },
            capacity,
            "the capacity reported to adapters must be the one just set"
        );

        // Writing within the limit succeeds...
        let path = CString::new("/within.bin").unwrap();
        let options = CString::new(r#"{"read":true,"write":true,"create":true}"#).unwrap();
        let mut handle = 0u64;
        assert_eq!(
            unsafe { af_open(fs, 1, path.as_ptr(), options.as_ptr(), &mut handle) } as i32,
            0,
            "creating a file must succeed"
        );
        assert_eq!(
            unsafe { af_truncate(fs, 1, path.as_ptr(), capacity / 2) } as i32,
            0,
            "a truncate well inside the advertised capacity must succeed — this is \
             the operation that failed with ENOSPC when the enforced limit was \
             unrelated to the advertised one"
        );
        assert_eq!(
            unsafe { af_close(fs, 1, handle) } as i32,
            0,
            "close must succeed"
        );

        // ...and past it fails, so the advertised figure is not a fiction.
        let big = CString::new("/beyond.bin").unwrap();
        let mut h2 = 0u64;
        assert_eq!(
            unsafe { af_open(fs, 1, big.as_ptr(), options.as_ptr(), &mut h2) } as i32,
            0,
            "creating the second file must succeed"
        );
        assert_ne!(
            unsafe { af_truncate(fs, 1, big.as_ptr(), capacity * 4) } as i32,
            0,
            "exceeding the advertised capacity must fail, otherwise the number \
             adapters publish is meaningless"
        );
        assert_eq!(
            unsafe { af_close(fs, 1, h2) } as i32,
            0,
            "close must succeed"
        );
    }

    /// `af_set_memory_limit(0)` means "no ceiling".
    #[test]
    fn zero_memory_limit_means_unlimited() {
        let fs = create_test_fs();
        assert_eq!(
            unsafe { af_set_memory_limit(fs, 0) } as i32,
            0,
            "clearing the limit must succeed"
        );
        assert_eq!(
            unsafe { af_capacity_bytes(fs) },
            u64::MAX,
            "an absent ceiling must be reported as unlimited, not as zero — \
             zero would make adapters advertise a full volume"
        );
    }

    fn do_control_request(fs: u64, request: Request) -> Response {
        let request_bytes = request.as_ssz_bytes();
        let mut response_buf = vec![0u8; 4096];
        let mut actual_len: usize = 0;

        let result = unsafe {
            af_control_request(
                fs,
                request_bytes.as_ptr(),
                request_bytes.len(),
                response_buf.as_mut_ptr(),
                response_buf.len(),
                &mut actual_len,
            )
        };
        assert_eq!(result as i32, 0, "af_control_request should return Ok");
        assert!(actual_len > 0, "response should have non-zero length");

        Response::from_ssz_bytes(&response_buf[..actual_len])
            .expect("Response SSZ decode should succeed")
    }

    /// Regression: `af_resolve_id` must serve overlay lower-only paths at the
    /// MOUNT ROOT, not only under `/branches/<id>/`.
    ///
    /// The FSKit overlay corpus (`test_overlay_read_lower` and friends in
    /// `crates/agentharborfs/tests/shared_fs_tests.rs`) uses the mount point itself as
    /// its working directory (`modes/fskit.rs` returns `mount_point` as
    /// `SetupResult::working_dir`), so every path the extension hands to
    /// `af_resolve_id` looks like `/lower_file.txt` — classified `Regular`, not
    /// `BranchPath`. The `Regular` arm calls `resolve_path_public`, which walks
    /// only the UPPER layer and has no lower fallback, so it returned NotFound
    /// while `af_getattr` (which does fall back, via `should_fallback_to_lower`)
    /// happily reported the real 13-byte size. The adapter only logs the
    /// resolve failure and leaves `nodeId == 0`, aliasing every lower-only path
    /// onto `itemCache[0]` with `fileID == .invalid`
    /// (`AgentHarborFsVolume.swift` lookupItem) — hence `ls -l` showing 13 bytes while
    /// `cat` returns 13 NULs.
    #[test]
    fn overlay_lower_only_path_resolves_at_mount_root() {
        let lower = tempfile::tempdir().expect("tempdir");
        std::fs::write(lower.path().join("lower_file.txt"), b"LOWER_CONTENT").unwrap();
        std::fs::create_dir(lower.path().join("lower_dir")).unwrap();
        std::fs::write(lower.path().join("lower_dir/nested.txt"), b"NESTED_LOWER").unwrap();

        let fs = create_test_fs();
        let lower_root = CString::new(lower.path().to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { af_set_overlay_root(fs, lower_root.as_ptr()) } as i32,
            0,
            "af_set_overlay_root must succeed"
        );

        // No branch is created: the extension serves the mount root from the
        // DEFAULT branch (`branch_for_process` falls back to `BranchId::DEFAULT`,
        // which `create_root_directory` marks `sealed_from_lower: false`).
        let resolve = |rel: &str| -> (i32, u64) {
            let c_path = CString::new(rel).unwrap();
            let mut node_id = 0u64;
            let mut parent_id = 0u64;
            let rc = unsafe {
                af_resolve_id(fs, 1, c_path.as_ptr(), &mut node_id, &mut parent_id) as i32
            };
            (rc, node_id)
        };

        // Sanity: `af_getattr` already reports the real size for the same path.
        // That asymmetry is the defect — the kernel caches this size and then
        // zero-fills the read because the item has no identity.
        let mut attrs = [0u8; 64];
        let c_file = CString::new("/lower_file.txt").unwrap();
        let grc = unsafe { af_getattr(fs, 1, c_file.as_ptr(), attrs.as_mut_ptr(), attrs.len()) };
        assert_eq!(grc as i32, 0, "af_getattr must serve the lower-only path");
        let size = u64::from_le_bytes(attrs[..8].try_into().unwrap());
        assert_eq!(size, 13, "af_getattr must report the real lower-layer size");

        let (rc_file, id_file) = resolve("/lower_file.txt");
        assert_eq!(
            rc_file, 0,
            "af_resolve_id must resolve a lower-only file at the mount root"
        );
        assert_ne!(
            id_file, 0,
            "mount-root lower-only file must not get identity 0"
        );

        let (rc_dir, id_dir) = resolve("/lower_dir");
        assert_eq!(
            rc_dir, 0,
            "af_resolve_id must resolve a lower-only directory at the mount root"
        );
        let (rc_nested, id_nested) = resolve("/lower_dir/nested.txt");
        assert_eq!(
            rc_nested, 0,
            "af_resolve_id must resolve a NESTED lower-only path at the mount root"
        );
        assert_ne!(id_dir, 0);
        assert_ne!(id_nested, 0);
        assert_ne!(id_file, id_dir, "distinct paths need distinct identities");
        assert_ne!(
            id_file, id_nested,
            "distinct paths need distinct identities"
        );
        assert_ne!(id_dir, id_nested, "distinct paths need distinct identities");

        // And the content must read through at the mount root, not zeros.
        let options = CString::new(r#"{"read":true,"write":false}"#).unwrap();
        let mut handle = 0u64;
        let orc = unsafe { af_open(fs, 1, c_file.as_ptr(), options.as_ptr(), &mut handle) } as i32;
        assert_eq!(
            orc, 0,
            "af_open by mount-root path must open a lower-only file"
        );
        let mut buf = [0u8; 13];
        let mut got = 0u32;
        let rrc = unsafe {
            af_read(
                fs,
                1,
                handle,
                0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
            )
        } as i32;
        assert_eq!(rrc, 0, "af_read must succeed");
        assert_eq!(
            &buf[..got as usize],
            b"LOWER_CONTENT",
            "mount-root lower-only file must read real content, not zeros"
        );
    }

    /// Deleting an overlay pass-through file at the MOUNT ROOT must make it
    /// stay deleted.
    ///
    /// `unlink` on a lower-only path has no upper node to remove, so it must
    /// record a WHITEOUT; otherwise the next lookup falls through to the lower
    /// layer and the file reappears. Observed through FSKit as `unlink()`
    /// returning 0 while the very next `stat()` still succeeds
    /// (`overlay_ops.rs` `test_overlay_recreate` / `test_overlay_metadata_mutation`).
    ///
    /// Uses mount-root paths deliberately: an earlier probe used
    /// `/branches/<id>/...` and therefore exercised a different `af_resolve_id`
    /// arm, which is how a real mount-root defect was missed.
    #[test]
    fn unlink_of_overlay_passthrough_at_mount_root_stays_deleted() {
        let lower = tempfile::tempdir().expect("tempdir");
        std::fs::write(lower.path().join("lower_only.txt"), b"DELETE_ME").unwrap();

        let fs = create_test_fs();
        let lower_root = CString::new(lower.path().to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { af_set_overlay_root(fs, lower_root.as_ptr()) } as i32,
            0,
            "af_set_overlay_root must succeed"
        );

        let path = CString::new("/lower_only.txt").unwrap();

        // Visible before deletion.
        let mut attrs = [0u8; 64];
        assert_eq!(
            unsafe { af_getattr(fs, 1, path.as_ptr(), attrs.as_mut_ptr(), attrs.len()) } as i32,
            0,
            "the lower-only file must be visible before deletion"
        );

        assert_eq!(
            unsafe { af_unlink(fs, 1, path.as_ptr()) } as i32,
            0,
            "unlink of a lower-only file must succeed"
        );

        // And GONE afterwards — this is the assertion that fails through FSKit.
        let rc =
            unsafe { af_getattr(fs, 1, path.as_ptr(), attrs.as_mut_ptr(), attrs.len()) } as i32;
        assert_ne!(
            rc, 0,
            "a deleted pass-through file must NOT be resurrected by the lower layer \
             (unlink must record a whiteout)"
        );

        let mut node_id = 0u64;
        let mut parent_id = 0u64;
        let rrc =
            unsafe { af_resolve_id(fs, 1, path.as_ptr(), &mut node_id, &mut parent_id) } as i32;
        assert_ne!(rrc, 0, "af_resolve_id must not resolve a whited-out path");
    }

    /// Same as `unlink_of_overlay_passthrough_at_mount_root_stays_deleted`, but
    /// the file is OPENED AND READ before being unlinked.
    ///
    /// That single extra step is the whole point of this test. Reading a
    /// pass-through file copies it up, so the unlink no longer takes
    /// `FsCore::unlink`'s `Err(NotFound)` arm (which whiteouts unconditionally)
    /// but the `Ok(...)` arm, whose whiteout is guarded by an extra
    /// `lower_fs.stat(path)` probe. A regression in that guard resurrects the
    /// file: `unlink()` returns 0 and the very next `stat()` still succeeds.
    ///
    /// The read-free variant above passes even when this one fails, which is why
    /// it missed the defect that `test_overlay_recreate` and
    /// `test_overlay_metadata_mutation` were reporting through FSKit — there,
    /// every realistic access pattern reads before deleting.
    #[test]
    fn unlink_after_read_of_overlay_passthrough_stays_deleted() {
        let lower = tempfile::tempdir().expect("tempdir");
        std::fs::write(lower.path().join("lower_only.txt"), b"DELETE_ME").unwrap();

        let fs = create_test_fs();
        let lower_root = CString::new(lower.path().to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { af_set_overlay_root(fs, lower_root.as_ptr()) } as i32,
            0,
            "af_set_overlay_root must succeed"
        );

        let path = CString::new("/lower_only.txt").unwrap();

        // Read it first — this is what copies the file up into the upper layer.
        let options = CString::new(r#"{"read":true,"write":false}"#).unwrap();
        let mut handle = 0u64;
        assert_eq!(
            unsafe { af_open(fs, 1, path.as_ptr(), options.as_ptr(), &mut handle) } as i32,
            0,
            "opening a lower-only file for read must succeed"
        );
        let mut buf = [0u8; 32];
        let mut got = 0u32;
        assert_eq!(
            unsafe {
                af_read(
                    fs,
                    1,
                    handle,
                    0,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut got,
                )
            } as i32,
            0,
            "reading a lower-only file must succeed"
        );
        assert_eq!(
            &buf[..got as usize],
            b"DELETE_ME",
            "read must return the lower bytes"
        );
        assert_eq!(
            unsafe { af_close(fs, 1, handle) } as i32,
            0,
            "close must succeed"
        );

        assert_eq!(
            unsafe { af_unlink(fs, 1, path.as_ptr()) } as i32,
            0,
            "unlink of a read-then-deleted lower-only file must succeed"
        );

        let mut attrs = [0u8; 64];
        let rc =
            unsafe { af_getattr(fs, 1, path.as_ptr(), attrs.as_mut_ptr(), attrs.len()) } as i32;
        assert_ne!(
            rc, 0,
            "a pass-through file that was READ before being deleted must stay deleted; \
             copy-up on read must not defeat the unlink whiteout"
        );

        // And it must be re-creatable afterwards, with the NEW content winning
        // over the lower layer's — the `test_overlay_recreate` scenario.
        let create_opts = CString::new(r#"{"read":true,"write":true,"create":true}"#).unwrap();
        let mut h2 = 0u64;
        assert_eq!(
            unsafe { af_open(fs, 1, path.as_ptr(), create_opts.as_ptr(), &mut h2) } as i32,
            0,
            "re-creating a whited-out path must succeed"
        );
        let fresh = b"RECREATED";
        let mut written = 0u32;
        assert_eq!(
            unsafe {
                af_write(
                    fs,
                    1,
                    h2,
                    0,
                    fresh.as_ptr(),
                    fresh.len() as u32,
                    &mut written,
                )
            } as i32,
            0,
            "writing the re-created file must succeed"
        );
        let mut buf2 = [0u8; 32];
        let mut got2 = 0u32;
        assert_eq!(
            unsafe {
                af_read(
                    fs,
                    1,
                    h2,
                    0,
                    buf2.as_mut_ptr(),
                    buf2.len() as u32,
                    &mut got2,
                )
            } as i32,
            0,
            "reading back the re-created file must succeed"
        );
        assert_eq!(
            &buf2[..got2 as usize],
            fresh,
            "the re-created file must return its OWN content, not the lower layer's"
        );
        assert_eq!(
            unsafe { af_close(fs, 1, h2) } as i32,
            0,
            "close must succeed"
        );
    }

    /// Probe mirroring exactly what the FSKit extension does: configure the
    /// overlay root on a live FsCore, create a branch, then resolve + read a
    /// path that exists ONLY in the lower layer.
    ///
    /// Added while chasing an FSKit-only failure where `af_resolve_id` returned
    /// NotFound for lower-only paths even though the extension had successfully
    /// applied the overlay root. This isolates "core cannot serve lower-only
    /// paths in a branch" from "the FSKit adapter/sandbox cannot".
    #[test]
    fn overlay_lower_only_path_is_readable_through_a_branch() {
        let lower = tempfile::tempdir().expect("tempdir");
        std::fs::write(lower.path().join("lower_file.txt"), b"LOWER_CONTENT").unwrap();

        let fs = create_test_fs();
        let lower_root = CString::new(lower.path().to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { af_set_overlay_root(fs, lower_root.as_ptr()) } as i32,
            0,
            "af_set_overlay_root must succeed"
        );

        let snapshot = match do_control_request(fs, Request::snapshot_create(None, None)) {
            Response::SnapshotCreate(resp) => String::from_utf8(resp.snapshot.id).unwrap(),
            other => panic!("expected SnapshotCreate, got {other:?}"),
        };
        let branch = match do_control_request(fs, Request::branch_create(snapshot, None)) {
            Response::BranchCreate(resp) => String::from_utf8(resp.branch.id).unwrap(),
            other => panic!("expected BranchCreate, got {other:?}"),
        };

        // 1. identity must resolve for the lower-only path
        let path = CString::new(format!("/branches/{branch}/lower_file.txt")).unwrap();
        let mut node_id = 0u64;
        let mut parent_id = 0u64;
        let rc =
            unsafe { af_resolve_id(fs, 1, path.as_ptr(), &mut node_id, &mut parent_id) } as i32;
        assert_eq!(
            rc, 0,
            "af_resolve_id must resolve a lower-only path in a branch"
        );

        // 2. and the CONTENT must come back, not zeros. This is the assertion the
        //    FSKit overlay corpus fails on (`test_overlay_read_lower`).
        let options = CString::new(r#"{"read":true,"write":false}"#).unwrap();
        let mut handle = 0u64;
        let orc = unsafe { af_open(fs, 1, path.as_ptr(), options.as_ptr(), &mut handle) } as i32;
        assert_eq!(orc, 0, "af_open by path must open a lower-only file");

        let mut buf = [0u8; 13];
        let mut got = 0u32;
        let rrc = unsafe {
            af_read(
                fs,
                1,
                handle,
                0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
            )
        } as i32;
        assert_eq!(rrc, 0, "af_read must succeed");
        assert_eq!(
            &buf[..got as usize],
            b"LOWER_CONTENT",
            "lower-only file must read through with real content, not zeros"
        );
    }

    /// Regression: every overlay pass-through (lower-only) path must get a
    /// distinct, non-zero, stable identity from `af_resolve_id`.
    ///
    /// `af_resolve_id` used to consult only the upper layer, so any path that
    /// existed solely in the overlay's lower layer returned `AfErrNotFound`. The
    /// FSKit adapter only *logs* that failure and leaves its `nodeId` at `0`, so
    /// every pass-through path collapsed onto one shared `FSItem`
    /// (`itemCache[0]`) with `fileID == .invalid`. The first such lookup's file
    /// type won the shared kernel vnode, which made *nested* pass-through paths
    /// unreachable: inside an `agentharborfs-fskit` workspace `[ -f koch.nim ]`
    /// succeeded while `[ -f config/build_config.txt ]` failed, breaking the
    /// `bench-nim` agentharborfs-fskit cell. The same aliasing let the adapter's
    /// per-item handle table return a handle belonging to a different file.
    ///
    /// Spec: `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md` — each
    /// branch "provides a complete overlaid view of the baseline filesystem".
    #[test]
    fn resolve_id_gives_overlay_passthrough_paths_distinct_identities() {
        // Lower layer holds a nested layout that exists ONLY below, mirroring
        // the Nim checkout shape that exposed this.
        let lower = tempfile::tempdir().expect("tempdir");
        std::fs::write(lower.path().join("koch.nim"), b"# stage0\n").unwrap();
        std::fs::create_dir(lower.path().join("config")).unwrap();
        std::fs::write(
            lower.path().join("config").join("build_config.txt"),
            b"nim_csourcesUrl=https://example.invalid/csources_v3\n",
        )
        .unwrap();

        let fs = create_test_fs();
        let lower_root = CString::new(lower.path().to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { af_set_overlay_root(fs, lower_root.as_ptr()) } as i32,
            0,
            "af_set_overlay_root should succeed"
        );

        let snapshot = match do_control_request(fs, Request::snapshot_create(None, None)) {
            Response::SnapshotCreate(resp) => String::from_utf8(resp.snapshot.id).unwrap(),
            other => panic!("expected SnapshotCreate, got {other:?}"),
        };
        let branch = match do_control_request(fs, Request::branch_create(snapshot, None)) {
            Response::BranchCreate(resp) => String::from_utf8(resp.branch.id).unwrap(),
            other => panic!("expected BranchCreate, got {other:?}"),
        };

        let resolve = |rel: &str| -> (i32, u64) {
            let path = format!("/branches/{branch}/{rel}");
            let c_path = CString::new(path).unwrap();
            let mut node_id = 0u64;
            let mut parent_id = 0u64;
            let rc = unsafe {
                af_resolve_id(fs, 1, c_path.as_ptr(), &mut node_id, &mut parent_id) as i32
            };
            (rc, node_id)
        };

        // A top-level and a NESTED lower-only path. Both must resolve, and the
        // nested one is the case that regressed.
        let (rc_top, id_top) = resolve("koch.nim");
        assert_eq!(rc_top, 0, "top-level pass-through path must resolve");
        let (rc_dir, id_dir) = resolve("config");
        assert_eq!(rc_dir, 0, "pass-through directory must resolve");
        let (rc_nested, id_nested) = resolve("config/build_config.txt");
        assert_eq!(
            rc_nested, 0,
            "NESTED pass-through path must resolve; failing here is the defect \
             that made [ -f config/build_config.txt ] fail under agentharborfs-fskit"
        );

        // Non-zero: identity 0 is what the adapter aliases on.
        for (label, id) in [
            ("koch.nim", id_top),
            ("config", id_dir),
            ("config/build_config.txt", id_nested),
        ] {
            assert_ne!(id, 0, "{label} must not resolve to identity 0");
        }

        // Distinct: a shared identity is what collapsed them onto one vnode.
        assert_ne!(
            id_top, id_dir,
            "distinct paths must get distinct identities"
        );
        assert_ne!(
            id_top, id_nested,
            "distinct paths must get distinct identities"
        );
        assert_ne!(
            id_dir, id_nested,
            "distinct paths must get distinct identities"
        );

        // Stable: the adapter caches by identity, so repeated lookups of the
        // same path must agree or the cache would fragment per lookup.
        assert_eq!(
            resolve("config/build_config.txt").1,
            id_nested,
            "identity must be stable"
        );

        // Disjoint from real upper node IDs, so `af_open_by_id` can never
        // confuse the two spaces.
        for (label, id) in [("koch.nim", id_top), ("config", id_dir)] {
            assert_ne!(
                id & PASSTHROUGH_IDENTITY_TAG,
                0,
                "{label} identity must carry the pass-through tag"
            );
        }

        // A path absent from BOTH layers must still be NotFound.
        let (rc_missing, _) = resolve("definitely-not-here.txt");
        assert_ne!(rc_missing, 0, "a path in neither layer must not resolve");
    }

    #[test]
    fn test_control_request_snapshot_create_roundtrip() {
        let fs = create_test_fs();

        let request = Request::snapshot_create(Some("test-snap".to_string()), None);
        let response = do_control_request(fs, request);

        match &response {
            Response::SnapshotCreate(resp) => {
                assert!(!resp.snapshot.id.is_empty());
            }
            Response::Error(err) => {
                panic!(
                    "Got error: {} (code={:?})",
                    String::from_utf8_lossy(&err.error),
                    err.code
                );
            }
            other => panic!("Expected SnapshotCreate, got: {:?}", other),
        }

        let list_resp = do_control_request(fs, Request::snapshot_list());
        match &list_resp {
            Response::SnapshotList(resp) => {
                assert!(!resp.snapshots.is_empty());
            }
            other => panic!("Expected SnapshotList, got: {:?}", other),
        }

        unsafe { af_fs_destroy(fs) };
    }

    #[test]
    fn test_control_request_with_framing_like_fskit() {
        // Simulates the FSKit protocol: client frames SSZ, extension strips/reframes
        let fs = create_test_fs();

        let request = Request::snapshot_create(Some("framed-test".to_string()), None);
        let payload = request.as_ssz_bytes();

        // Client framing: [4-byte LE length][SSZ payload]
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);

        // Swift side: strip frame, call af_control_request
        let frame_len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
        let ssz_payload = &frame[4..4 + frame_len];

        let mut response_buf = vec![0u8; 4096];
        let mut actual_len: usize = 0;
        let result = unsafe {
            af_control_request(
                fs,
                ssz_payload.as_ptr(),
                ssz_payload.len(),
                response_buf.as_mut_ptr(),
                response_buf.len(),
                &mut actual_len,
            )
        };
        assert_eq!(result as i32, 0);
        assert!(actual_len > 0);

        // Swift side: frame the response
        let mut framed_response = Vec::with_capacity(4 + actual_len);
        framed_response.extend_from_slice(&(actual_len as u32).to_le_bytes());
        framed_response.extend_from_slice(&response_buf[..actual_len]);

        // Client side: strip frame, decode
        let resp_len = u32::from_le_bytes([
            framed_response[0],
            framed_response[1],
            framed_response[2],
            framed_response[3],
        ]) as usize;
        let resp_ssz = &framed_response[4..4 + resp_len];

        let response = Response::from_ssz_bytes(resp_ssz)
            .expect("Response SSZ decode should succeed after framing roundtrip");

        match response {
            Response::SnapshotCreate(_) => {}
            other => panic!("Expected SnapshotCreate, got: {:?}", other),
        }

        unsafe { af_fs_destroy(fs) };
    }

    /// `af_open` with `options` as `pid`, returning the handle.
    fn open_as(fs: u64, pid: u32, path: &str, options: &str) -> u64 {
        let path_c = CString::new(path).unwrap();
        let options = CString::new(options).unwrap();
        let mut handle = 0u64;
        assert_eq!(
            unsafe { af_open(fs, pid, path_c.as_ptr(), options.as_ptr(), &mut handle) } as i32,
            0,
            "open {path}"
        );
        handle
    }

    /// The raw reply of `af_control_request` to `handles.list prefix`, in
    /// the 4096-byte buffer the FSKit extension uses.
    fn handles_list_raw(fs: u64, prefix: &str) -> Vec<u8> {
        let request = Request::handles_list(prefix.to_string()).as_ssz_bytes();
        let mut buffer = vec![0u8; 4096];
        let mut len = 0usize;
        let rc = unsafe {
            af_control_request(
                fs,
                request.as_ptr(),
                request.len(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut len,
            )
        };
        assert_eq!(rc as i32, 0, "af_control_request for handles.list {prefix}");
        buffer.truncate(len);
        buffer
    }

    /// The count reply to `handles.list prefix` on the control path.
    fn handles_count(fs: u64, prefix: &str) -> agentharborfs_proto::HandlesCountResponse {
        match Response::from_ssz_bytes(&handles_list_raw(fs, prefix)).expect("an SSZ reply") {
            Response::HandlesCount(reply) => {
                assert_eq!(reply.path_prefix, prefix.as_bytes(), "the prefix is echoed");
                reply
            }
            other => panic!("expected a handles.list count reply for {prefix}, got {other:?}"),
        }
    }

    const CREATE_RW: &str = r#"{"read":true,"write":true,"create":true}"#;
    const OPEN_RW: &str = r#"{"read":true,"write":true}"#;
    const OPEN_RO: &str = r#"{"read":true}"#;

    /// `handles.list` through the control entry point the FSKit extension
    /// calls (`af_control_request`): an open made by `af_open` counts under
    /// its directory, by mode, until its `af_close`. The shared filesystem
    /// suite relies on this to check, after each case on FSKit, that every
    /// open of a file was closed.
    #[test]
    fn handles_list_counts_an_open_until_its_close() {
        let fs = create_test_fs();
        let dir = CString::new("/pairing").unwrap();
        assert_eq!(unsafe { af_mkdir(fs, 1, dir.as_ptr(), 0o755) } as i32, 0);

        let created = open_as(fs, 1, "/pairing/held", CREATE_RW);
        assert_eq!(unsafe { af_close(fs, 1, created) } as i32, 0);
        assert_eq!(
            handles_count(fs, "/pairing").total,
            0,
            "the create's handle was closed"
        );

        let rw = open_as(fs, 1, "/pairing/held", OPEN_RW);
        let ro = open_as(fs, 2, "/pairing/held", OPEN_RO);
        let reply = handles_count(fs, "/pairing");
        assert_eq!((reply.total, reply.read, reply.write), (2, 2, 1));
        assert_eq!(
            handles_count(fs, "/pairing/held").total,
            2,
            "the file itself"
        );
        assert_eq!(
            handles_count(fs, "/").total,
            2,
            "the root covers every open"
        );
        assert_eq!(
            handles_count(fs, "/other").total,
            0,
            "another directory has none"
        );
        assert_eq!(handles_count(fs, "/pair").total, 0, "compared by component");

        assert_eq!(unsafe { af_close(fs, 1, rw) } as i32, 0);
        let reply = handles_count(fs, "/pairing");
        assert_eq!((reply.total, reply.read, reply.write), (1, 1, 0));
        assert_eq!(unsafe { af_close(fs, 2, ro) } as i32, 0);
        assert_eq!(handles_count(fs, "/pairing").total, 0, "closed");

        // Many opens of long paths: the reply is counts, whatever the paths.
        let long = format!("/pairing/{}", "n".repeat(200));
        let mut handles = vec![open_as(fs, 1, &long, CREATE_RW)];
        for _ in 0..40 {
            handles.push(open_as(fs, 1, &long, OPEN_RW));
        }
        assert_eq!(handles_count(fs, "/pairing").total, 41);
        for handle in handles {
            assert_eq!(unsafe { af_close(fs, 1, handle) } as i32, 0);
        }
        assert_eq!(handles_count(fs, "/pairing").total, 0);

        // The longest accepted prefix still fits the extension's buffer; a
        // longer one, a relative one and a non-UTF-8 one are refused.
        let longest = format!(
            "/{}",
            "p".repeat(agentharborfs_proto::HANDLES_LIST_MAX_PREFIX_BYTES - 1)
        );
        assert_eq!(handles_count(fs, &longest).total, 0);
        for refused in [format!("{longest}q"), "pairing".to_string()] {
            match Response::from_ssz_bytes(&handles_list_raw(fs, &refused)).unwrap() {
                Response::Error(err) => assert_eq!(err.code, Some(22), "{refused}"),
                other => panic!("{refused} must be refused, got {other:?}"),
            }
        }

        unsafe { af_fs_destroy(fs) };
    }

    /// No caller of the control path is daemon-scoped, so its `handles.list`
    /// reply carries counts only: no path, no owner PID, no handle id. Checked on
    /// the bytes the extension would hand back, so a reply of any shape
    /// that leaks a name or a PID fails it.
    #[test]
    fn handles_list_on_the_control_path_names_no_file_handle_or_process() {
        const SECRET_NAME: &str = "secret-name-7c1e";
        const OWNER: u32 = 0x5EC0_4D3C;
        let fs = create_test_fs();
        let dir = CString::new("/pairing").unwrap();
        assert_eq!(unsafe { af_mkdir(fs, 1, dir.as_ptr(), 0o755) } as i32, 0);
        let path = format!("/pairing/{SECRET_NAME}");
        let created = open_as(fs, OWNER, &path, CREATE_RW);
        let held = open_as(fs, OWNER, &path, OPEN_RO);

        let contains = |haystack: &[u8], needle: &[u8]| {
            haystack.windows(needle.len()).any(|window| window == needle)
        };
        for prefix in ["/", "/pairing"] {
            let raw = handles_list_raw(fs, prefix);
            let reply = Response::from_ssz_bytes(&raw).expect("an SSZ reply");
            assert!(
                matches!(reply, Response::HandlesCount(ref r) if r.total == 2),
                "handles.list {prefix} on the control path must be a count reply of 2, got {reply:?}"
            );
            assert!(
                !contains(&raw, SECRET_NAME.as_bytes()),
                "handles.list {prefix} disclosed an open file's name: {reply:?}"
            );
            assert!(
                !contains(&raw, &OWNER.to_le_bytes()) && !contains(&raw, &OWNER.to_be_bytes()),
                "handles.list {prefix} disclosed an opener's PID: {reply:?}"
            );
        }

        assert_eq!(unsafe { af_close(fs, OWNER, held) } as i32, 0);
        assert_eq!(unsafe { af_close(fs, OWNER, created) } as i32, 0);
        unsafe { af_fs_destroy(fs) };
    }

    /// A prefix is resolved as `af_open` resolves a path: `/branches/<id>/…`
    /// is a path in that branch, any other path one in the default branch.
    /// So a count covers only what lies under the path named: another
    /// branch's opens of the same path never count, `/branches/<id>` covers
    /// that branch alone, and `/` and `/branches` cover every branch.
    #[test]
    fn handles_list_counts_only_what_lies_under_the_path_in_its_branch() {
        let fs = create_test_fs();
        let dir = CString::new("/case").unwrap();
        assert_eq!(unsafe { af_mkdir(fs, 1, dir.as_ptr(), 0o755) } as i32, 0);
        let snapshot = match do_control_request(fs, Request::snapshot_create(None, None)) {
            Response::SnapshotCreate(resp) => String::from_utf8(resp.snapshot.id).unwrap(),
            other => panic!("expected SnapshotCreate, got {other:?}"),
        };
        let branch = match do_control_request(fs, Request::branch_create(snapshot, None)) {
            Response::BranchCreate(resp) => String::from_utf8(resp.branch.id).unwrap(),
            other => panic!("expected BranchCreate, got {other:?}"),
        };

        // One open of /case/f in the default branch, two in the new branch.
        let default_open = open_as(fs, 1, "/case/f", CREATE_RW);
        let in_branch = format!("/branches/{branch}/case/f");
        let branch_opens = [
            open_as(fs, 1, &in_branch, CREATE_RW),
            open_as(fs, 1, &in_branch, OPEN_RO),
        ];

        assert_eq!(
            handles_count(fs, "/case").total,
            1,
            "the default branch's only"
        );
        assert_eq!(
            handles_count(fs, &format!("/branches/{branch}/case")).total,
            2
        );
        assert_eq!(handles_count(fs, &format!("/branches/{branch}")).total, 2);
        assert_eq!(
            handles_count(fs, &format!("/branches/{branch}/other")).total,
            0
        );
        assert_eq!(handles_count(fs, "/branches").total, 3, "every branch");
        assert_eq!(handles_count(fs, "/").total, 3, "every branch");

        assert_eq!(unsafe { af_close(fs, 1, default_open) } as i32, 0);
        for handle in branch_opens {
            assert_eq!(unsafe { af_close(fs, 1, handle) } as i32, 0);
        }
        assert_eq!(handles_count(fs, "/").total, 0);
        unsafe { af_fs_destroy(fs) };
    }

    #[test]
    fn test_control_request_invalid_handle_returns_valid_error() {
        let request = Request::snapshot_create(Some("test".to_string()), None);
        let request_bytes = request.as_ssz_bytes();
        let mut response_buf = vec![0u8; 4096];
        let mut actual_len: usize = 0;

        let result = unsafe {
            af_control_request(
                999999,
                request_bytes.as_ptr(),
                request_bytes.len(),
                response_buf.as_mut_ptr(),
                response_buf.len(),
                &mut actual_len,
            )
        };

        assert_eq!(
            result as i32, 0,
            "should return Ok even for error responses"
        );
        assert!(actual_len > 0);

        let response = Response::from_ssz_bytes(&response_buf[..actual_len])
            .expect("Error response should be valid SSZ");

        match response {
            Response::Error(err) => {
                let msg = String::from_utf8_lossy(&err.error);
                assert!(msg.contains("Invalid filesystem handle"), "got: {}", msg);
            }
            other => panic!("Expected Error, got: {:?}", other),
        }
    }

    #[test]
    fn test_af_get_file_extents_with_bump_allocator() {
        use tempfile::NamedTempFile;

        // Create a backing file for the BumpAllocator
        let tmp = NamedTempFile::new().unwrap();
        let backing_path = tmp.path().to_path_buf();
        // Pre-size the file so BumpAllocatorBackend::new can mmap it
        std::fs::File::create(&backing_path).unwrap().set_len(1 << 20).unwrap();

        let fs_config = agentharborfs_core::FsConfig {
            case_sensitivity: agentharborfs_core::CaseSensitivity::InsensitivePreserving,
            memory: agentharborfs_core::MemoryPolicy {
                max_bytes_in_memory: Some(1 << 20),
                spill_directory: None,
            },
            limits: agentharborfs_core::FsLimits {
                max_open_handles: 128,
                max_branches: 8,
                max_snapshots: 8,
            },
            cache: agentharborfs_core::CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: agentharborfs_core::config::SecurityPolicy::default(),
            backstore: agentharborfs_core::config::BackstoreMode::BumpAllocator {
                device_path: backing_path,
                block_size: 4096,
            },
            overlay: agentharborfs_core::config::OverlayConfig::default(),
            interpose: agentharborfs_core::config::InterposeConfig::default(),
        };

        let fs_core = agentharborfs_core::FsCore::new(fs_config).unwrap();

        // Register in FS_INSTANCES
        let fs_id = {
            let mut instances = FS_INSTANCES.lock().unwrap();
            let mut next_id = NEXT_ID.lock().unwrap();
            let id = *next_id;
            *next_id += 1;
            instances.insert(id, Arc::new(fs_core));
            id
        };

        // Get the default branch ID
        let branch_hex = {
            let instances = FS_INSTANCES.lock().unwrap();
            let core = instances.get(&fs_id).unwrap();
            let branches = core.branch_list();
            assert!(!branches.is_empty(), "should have at least one branch");
            format!("{}", branches[0].id)
        };

        // Create a file via FFI
        let file_path_str = format!("/branches/{}/testfile.txt", branch_hex);
        let file_path_c = CString::new(file_path_str).unwrap();
        let opts =
            CString::new(r#"{"read":true,"write":true,"create":true,"truncate":true}"#).unwrap();
        let mut h: u64 = 0;
        let rc = unsafe { af_open(fs_id, 0, file_path_c.as_ptr(), opts.as_ptr(), &mut h) } as i32;
        assert_eq!(rc, 0, "af_open should succeed");

        // Write data
        let data = b"hello bump allocator world!";
        let mut written: u32 = 0;
        let rc = unsafe {
            af_write(
                fs_id,
                0,
                h,
                0,
                data.as_ptr(),
                data.len() as u32,
                &mut written,
            )
        } as i32;
        assert_eq!(rc, 0, "af_write should succeed");
        assert_eq!(written, data.len() as u32);
        unsafe { af_close(fs_id, 0, h) };

        // Call af_get_file_extents
        let branch_c = CString::new(branch_hex.clone()).unwrap();
        let path_in_branch = CString::new("/testfile.txt").unwrap();
        let mut extents = [AfBlockExtent {
            device_offset: 0,
            length: 0,
        }; 4];
        let mut count: u32 = 0;

        let rc = unsafe {
            af_get_file_extents(
                fs_id,
                branch_c.as_ptr(),
                path_in_branch.as_ptr(),
                0,
                0, // 0 means entire file
                extents.as_mut_ptr(),
                4,
                &mut count,
            )
        } as i32;
        assert_eq!(rc, 0, "af_get_file_extents should succeed");
        assert_eq!(count, 1, "should return exactly one extent");
        assert_eq!(
            extents[0].length,
            data.len() as u64,
            "extent length should match written data length"
        );
        // device_offset should be valid (non-negative, within the backing file)
        assert!(
            extents[0].device_offset < (1 << 20),
            "device_offset should be within backing file capacity"
        );

        // Test with offset
        let mut count2: u32 = 0;
        let rc = unsafe {
            af_get_file_extents(
                fs_id,
                branch_c.as_ptr(),
                path_in_branch.as_ptr(),
                5,
                10,
                extents.as_mut_ptr(),
                4,
                &mut count2,
            )
        } as i32;
        assert_eq!(rc, 0, "af_get_file_extents with offset should succeed");
        assert_eq!(count2, 1);
        assert_eq!(extents[0].length, 10);
        assert_eq!(
            extents[0].device_offset,
            5, // offset 5 from the start of the content's physical extent
            "device_offset should account for requested offset"
        );

        unsafe { af_fs_destroy(fs_id) };
    }

    /// Register a core built from `config` under a fresh handle, as
    /// `af_fs_create` does for the configuration it parses. `af_fs_create`
    /// takes no security settings, so a test that needs a core enforcing
    /// permissions builds it here.
    fn register_test_core(config: agentharborfs_core::FsConfig) -> u64 {
        let fs_core = agentharborfs_core::FsCore::new(config).unwrap();
        let mut instances = FS_INSTANCES.lock().unwrap();
        let mut next_id = NEXT_ID.lock().unwrap();
        let id = *next_id;
        *next_id += 1;
        instances.insert(id, Arc::new(fs_core));
        id
    }

    /// `af_fs_enforces_permissions` reports the core's own
    /// `security.enforce_posix_permissions`: 1 for a core built to enforce
    /// permissions, 0 for the core `af_fs_create` builds (SEC-984). The FSKit
    /// adapter refuses identity-less calls only on the strength of this answer.
    #[test]
    fn test_af_fs_enforces_permissions_reports_the_core_setting() {
        let enforcing = register_test_core(agentharborfs_core::FsConfig {
            security: agentharborfs_core::config::SecurityPolicy {
                enforce_posix_permissions: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let default_core = create_test_fs();

        assert_eq!(
            unsafe { af_fs_enforces_permissions(enforcing) },
            1,
            "a core configured with enforce_posix_permissions must report 1"
        );
        assert_eq!(
            unsafe { af_fs_enforces_permissions(default_core) },
            0,
            "the core af_fs_create builds does not enforce permissions and must report 0"
        );

        unsafe { af_fs_destroy(enforcing) };
        unsafe { af_fs_destroy(default_core) };
    }

    /// An unknown handle (never issued, or destroyed) gets the defined
    /// no-answer value, never 0 or 1, so a caller cannot read a missing core
    /// as either setting.
    #[test]
    fn test_af_fs_enforces_permissions_rejects_an_unknown_handle() {
        let destroyed = register_test_core(agentharborfs_core::FsConfig {
            security: agentharborfs_core::config::SecurityPolicy {
                enforce_posix_permissions: true,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(unsafe { af_fs_enforces_permissions(destroyed) }, 1);
        unsafe { af_fs_destroy(destroyed) };

        assert_eq!(
            unsafe { af_fs_enforces_permissions(destroyed) },
            AF_ENFORCES_PERMISSIONS_UNKNOWN_HANDLE,
            "a destroyed handle must get the unknown-handle answer"
        );
        assert_eq!(
            unsafe { af_fs_enforces_permissions(u64::MAX) },
            AF_ENFORCES_PERMISSIONS_UNKNOWN_HANDLE,
            "a handle that was never issued must get the unknown-handle answer"
        );
        assert_eq!(AF_ENFORCES_PERMISSIONS_UNKNOWN_HANDLE, -1);
    }
}
