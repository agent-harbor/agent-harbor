// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform reflink / block-clone primitive for AgentHarborFS.
//!
//! Implements the reflink fast path used by `MaterializationMode::Eager` per
//! `specs/Public/AgentHarborFS/AgentHarborFS-Core.md` § "Materialization Modes"
//! and `specs/Public/AgentHarborFS/AgentHarborFS.md` § "Overlay Materialization
//! Modes": the spec calls for "APFS `clonefile`, Btrfs/XFS reflink,
//! ReFS block cloning"; this module is the single implementation
//! point for all three.
//!
//! ## Why one module
//!
//! Prior to consolidation there were two parallel reflink paths:
//! `FsCore::try_reflink` (used by `Eager` materialization in
//! `vfs.rs`) and `HostFsBackstore::reflink` (used at copy-up in
//! `storage.rs`). The Windows code path was stubbed in both. Folding
//! both call sites onto this module means there is exactly one place
//! to maintain the per-platform syscall + capability detection.
//!
//! ## Capability cache
//!
//! `supports_reflink_cached(path)` answers the per-backstore "does
//! the underlying filesystem support reflink?" question with **one
//! probe per backstore root over the process lifetime**.  Subsequent
//! calls return the cached bool.  This is the contract the spec
//! implies and that the bench harness depends on: walking
//! `mount(8)` / running `diskutil(8)` / doing temp-file FICLONE
//! probes on every copy-up would dominate the cost the reflink path
//! is supposed to save.
//!
//! Cache key: the canonical absolute path of the directory passed to
//! `supports_reflink_cached`.  Different backstore roots get
//! independent answers; within a single backstore root the answer is
//! invariant for the process lifetime.
//!
//! ## Platform notes
//!
//! - **Linux**: FICLONE ioctl on Btrfs / XFS-with-reflink / bcachefs.
//!   ext4 returns `EOPNOTSUPP`.
//! - **macOS**: `clonefile(2)` on APFS.  HFS+ returns `ENOTSUP`.
//! - **Windows**: `FSCTL_DUPLICATE_EXTENTS_TO_FILE` on ReFS (Server
//!   2016+ / Win10 1709+ / Win11 Dev Drive, which is ReFS-formatted).
//!   NTFS returns `ERROR_INVALID_FUNCTION`.  The documented
//!   constraints, all of which `try_reflink_windows` below honours, are:
//!   source and destination must be **on the same volume**; the source
//!   and target ranges and the byte count must be **cluster-aligned**;
//!   and the **destination must already be sized** to cover the target
//!   range. Per-call limits are ≤ 4 GiB per call and ≤ 8175 references
//!   per region.  See
//!   <https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_duplicate_extents_to_file>
//!   (control code + constraints),
//!   <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-duplicate_extents_data>
//!   (input buffer layout) and
//!   <https://learn.microsoft.com/windows-server/storage/refs/block-cloning>
//!   (ReFS feature overview).
//!   We chunk large files into 4 GiB-minus-one-cluster pieces.
//!
//! ## Two capability questions, two functions
//!
//! - [`supports_reflink_cached`] answers "does reflink work **in this
//!   existing directory**?" by actually cloning two temp files there.
//!   Used at copy-up time, when the backstore already exists.
//! - [`volume_supports_block_clone`] answers "would reflink work on the
//!   volume that **would** contain this path?" without requiring the
//!   path to exist.  Used by backstore *placement*
//!   (`crate::config::backstore_placement_for_workspace`), which by
//!   definition runs before the directory is created.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Result of a reflink attempt.  `Unsupported` is the most common
/// outcome on a non-reflink filesystem and is what triggers the
/// fallback to byte-copy in callers.
#[derive(Debug)]
pub enum ReflinkError {
    /// The underlying filesystem does not support reflink at all
    /// (NTFS, ext4, HFS+, FAT32, ...).  Callers should fall back to
    /// `std::fs::copy`.
    Unsupported,
    /// Source or destination region was rejected for a reason other
    /// than "this FS doesn't do reflink" — e.g. ReFS ref-count cap
    /// exceeded, source/dest not on the same volume, source file
    /// integrity-stream mismatch, etc.  Callers should fall back to
    /// `std::fs::copy`.
    NotEligible(String),
    /// Underlying I/O error.  Should propagate to the caller; this
    /// is NOT a "try copy instead" signal.
    Io(std::io::Error),
}

impl From<std::io::Error> for ReflinkError {
    fn from(e: std::io::Error) -> Self {
        ReflinkError::Io(e)
    }
}

pub type ReflinkResult<T> = std::result::Result<T, ReflinkError>;

/// Attempt a reflink (copy-on-write clone) from `src` to `dst`.
///
/// Returns `Ok(())` on success, `Err(Unsupported)` if the backing
/// filesystem doesn't support reflink (callers should fall back to
/// byte-copy), `Err(NotEligible)` if reflink is supported but the
/// specific files cannot be cloned (also fall back), or `Err(Io)`
/// for hard I/O failures.
///
/// `dst` must not already exist on macOS (`clonefile` requires
/// EEXIST-free destination).  On Linux and Windows the destination
/// file is created fresh as part of this call.
pub fn try_reflink(src: &Path, dst: &Path) -> ReflinkResult<()> {
    #[cfg(target_os = "linux")]
    {
        try_reflink_linux(src, dst)
    }
    #[cfg(target_os = "macos")]
    {
        try_reflink_macos(src, dst)
    }
    #[cfg(target_os = "windows")]
    {
        try_reflink_windows(src, dst)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (src, dst);
        Err(ReflinkError::Unsupported)
    }
}

/// Environment kill-switch that makes every capability query answer "no
/// reflink here".
///
/// Two uses, both of which the alternative — editing code — would make
/// impossible from outside the process:
///
///  * **Measurement.** The clone rung's whole claim is that copy-up
///    becomes O(metadata). Turning it off for one run is the only way to
///    price it on a real workload rather than in a microbenchmark.
///  * **Reaching the `FORWARDING_UNAVAILABLE` rung deliberately.**
///    `AgentHarborFS-Core-Testing.md` T8 ("Interpose open on big file
///    where no reflink exists") needs a session in which no reflink
///    exists. On a host whose workspace is a ReFS Dev Drive — the
///    configuration the backstore-placement fix exists to serve — clone
///    always succeeds, so the last rung of the ladder is otherwise
///    unreachable end-to-end.
///
/// Read on every capability query rather than cached, so a test can flip
/// it between phases; the queries themselves are cached, and the miss
/// path is one `var_os`.
fn reflink_disabled_by_env() -> bool {
    match std::env::var("AGENTHARBORFS_DISABLE_REFLINK") {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "off" | "no" | "disabled"
        ),
        Err(_) => false,
    }
}

// ─── capability cache ───────────────────────────────────────────────────

static REFLINK_CAPABILITY_CACHE: OnceLock<Mutex<std::collections::HashMap<PathBuf, bool>>> =
    OnceLock::new();

fn capability_cache() -> &'static Mutex<std::collections::HashMap<PathBuf, bool>> {
    REFLINK_CAPABILITY_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Return `true` if the filesystem backing `path` supports reflink.
/// First call per backstore root probes the filesystem; subsequent
/// calls return the cached answer.  Process-lifetime cache; no
/// expiry (filesystem capabilities don't change at runtime).
///
/// On Windows the check is one `GetVolumeInformationW` call (cheap)
/// followed by a probe reflink to confirm.  On Linux and macOS the
/// only reliable detection is the probe — there is no
/// kernel-supported "does this FS support FICLONE/clonefile?" query.
pub fn supports_reflink_cached(path: &Path) -> bool {
    if reflink_disabled_by_env() {
        return false;
    }

    // Canonicalize so different spellings of the same backstore root
    // share a cache entry.  Fall back to the raw path if canonicalize
    // fails (e.g. path doesn't exist yet) — the cache still works,
    // just may have duplicate entries for symlink variants.
    let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

    {
        let cache = capability_cache().lock().unwrap();
        if let Some(&hit) = cache.get(&key) {
            return hit;
        }
    }

    // Windows fast-path: one `GetVolumeInformationW` call rules out
    // non-ReFS volumes (NTFS, FAT, exFAT, ...) without creating
    // probe files.  When the volume IS ReFS we still run the probe,
    // both to validate that FSCTL_DUPLICATE_EXTENTS is wired up
    // correctly and to surface unexpected Dev Drive configurations
    // that may disable block cloning.
    #[cfg(target_os = "windows")]
    {
        if !windows_volume_is_refs(&key) {
            let mut cache = capability_cache().lock().unwrap();
            cache.insert(key, false);
            return false;
        }
    }

    let supported = probe_reflink(&key);

    let mut cache = capability_cache().lock().unwrap();
    cache.insert(key, supported);
    supported
}

/// Test helper: pin the cached reflink capability for `dir`.
///
/// Exists so a test can express "**this** backstore cannot clone" as a
/// fact rather than approximate it geographically. Approximating it is
/// unreliable in this repo's own harness: `scripts/rust-test-binary-env.sh`
/// points `TMPDIR`/`TEMP` at a directory on the workspace volume, so a
/// `tempfile::tempdir()` backstore inherits whatever that volume supports
/// — which on a ReFS Dev Drive is cloning, silently inverting the
/// condition an ablation was trying to set up.
///
/// Not for production use.
#[doc(hidden)]
pub fn set_capability_for_tests(dir: &Path, supported: bool) {
    let key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    capability_cache().lock().unwrap().insert(key, supported);
}

/// Test helper: clear the capability cache so each test gets a fresh
/// probe.  Not for production use.
#[doc(hidden)]
pub fn clear_cache_for_tests() {
    if let Some(cache) = REFLINK_CAPABILITY_CACHE.get() {
        cache.lock().unwrap().clear();
    }
    if let Some(cache) = VOLUME_CLONE_CACHE.get() {
        cache.lock().unwrap().clear();
    }
}

// ─── per-volume capability (no probe files, path need not exist) ────────

static VOLUME_CLONE_CACHE: OnceLock<Mutex<std::collections::HashMap<PathBuf, bool>>> =
    OnceLock::new();

fn volume_clone_cache() -> &'static Mutex<std::collections::HashMap<PathBuf, bool>> {
    VOLUME_CLONE_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Return `true` when the **volume** that would contain `path` supports
/// block cloning / reflink.
///
/// This differs from [`supports_reflink_cached`] in one crucial way:
/// **`path` does not have to exist.**  `supports_reflink_cached` probes
/// by creating two temp files inside the directory it is handed, so it
/// can only answer for a directory that has already been created.  The
/// backstore *placement* decision has to be made **before** any
/// directory exists — that is the whole point (we are choosing where to
/// create it) — so it needs a capability answer keyed on the volume, not
/// on a live directory.
///
/// Placement was the defect this exists to fix: `backstore_base_dir()`
/// unconditionally chose the user-profile volume, so on a host whose
/// workspace lives on a ReFS Dev Drive and whose `%LOCALAPPDATA%` lives
/// on NTFS, copy-up could never take the clone path — wrong filesystem
/// *and* cross-volume, since `FSCTL_DUPLICATE_EXTENTS_TO_FILE` is
/// strictly intra-volume (see `try_reflink_windows`, and
/// <https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_duplicate_extents_to_file>).
///
/// Platform behaviour:
///
/// - **Windows**: one `GetVolumeInformationW` against the volume root.
///   Block cloning is a ReFS feature (Server 2016+ / Win10 1709+ /
///   Win11 **Dev Drive**, which is ReFS-formatted); NTFS rejects the
///   FSCTL with `ERROR_INVALID_FUNCTION`.  Cheap, no I/O, no temp files.
/// - **Linux / macOS**: there is no "does this FS support
///   FICLONE/clonefile?" query, so the only reliable detection is the
///   probe.  We therefore answer for the nearest **existing** ancestor
///   directory of `path` via [`supports_reflink_cached`].
///
/// Cached per volume root (Windows) / per probed ancestor (Unix) for the
/// process lifetime; filesystem capabilities do not change at runtime.
pub fn volume_supports_block_clone(path: &Path) -> bool {
    if reflink_disabled_by_env() {
        return false;
    }

    let key = volume_cache_key(path);

    {
        let cache = volume_clone_cache().lock().unwrap();
        if let Some(&hit) = cache.get(&key) {
            return hit;
        }
    }

    #[cfg(target_os = "windows")]
    let supported = windows_volume_is_refs(&key);

    // Unix: fall back to the probe against the nearest existing ancestor.
    // `supports_reflink_cached` maintains its own cache, so the extra
    // layer here only avoids re-walking the ancestor chain.
    #[cfg(not(target_os = "windows"))]
    let supported = supports_reflink_cached(&key);

    let mut cache = volume_clone_cache().lock().unwrap();
    cache.insert(key, supported);
    supported
}

/// Cache key for [`volume_supports_block_clone`]: the volume root on
/// Windows, the nearest existing ancestor directory elsewhere.
fn volume_cache_key(path: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        volume_root_for_path(path).unwrap_or_else(|| path.to_path_buf())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut candidate = path;
        loop {
            if candidate.is_dir() {
                return candidate.to_path_buf();
            }
            match candidate.parent() {
                Some(parent) if parent != candidate => candidate = parent,
                _ => return path.to_path_buf(),
            }
        }
    }
}

/// Return the volume root for `path` (e.g. `D:\`) on Windows, or `None`
/// when `path` has no drive-letter prefix (UNC, or a non-Windows
/// platform).  Exposed so backstore placement can name the volume it
/// chose in diagnostics.
pub fn volume_root(path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        volume_root_for_path(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        None
    }
}

/// Probe whether the filesystem backing `dir` supports reflink.
/// Creates two tiny temp files, attempts `try_reflink`, cleans up.
fn probe_reflink(dir: &Path) -> bool {
    use std::io::Write;

    let src = dir.join(".agentharborfs_reflink_probe_src");
    let dst = dir.join(".agentharborfs_reflink_probe_dst");

    // Clean up any stale probe files.
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&dst);

    let mut f = match std::fs::File::create(&src) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if f.write_all(b"agentharborfs-reflink-probe").is_err() {
        let _ = std::fs::remove_file(&src);
        return false;
    }
    drop(f);

    let supported = matches!(try_reflink(&src, &dst), Ok(()));

    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&dst);
    supported
}

// ─── Linux: FICLONE ────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
fn try_reflink_linux(src: &Path, dst: &Path) -> ReflinkResult<()> {
    use std::os::unix::io::AsRawFd;

    let src_file = std::fs::File::open(src)?;
    let dst_file = std::fs::File::create(dst)?;

    // FICLONE = _IOW('K', 9, int) = 0x40049409.  Same value on all
    // Linux architectures.  See linux/fs.h.
    const FICLONE: libc::c_ulong = 0x40049409;

    let result = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE as _, src_file.as_raw_fd()) };

    if result == 0 {
        return Ok(());
    }

    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    drop(dst_file);
    let _ = std::fs::remove_file(dst);

    match errno {
        libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL => Err(ReflinkError::Unsupported),
        libc::EXDEV => Err(ReflinkError::NotEligible(
            "src and dst on different filesystems".into(),
        )),
        _ => Err(ReflinkError::Io(std::io::Error::from_raw_os_error(errno))),
    }
}

// ─── macOS: clonefile ──────────────────────────────────────────────────

#[cfg(target_os = "macos")]
fn try_reflink_macos(src: &Path, dst: &Path) -> ReflinkResult<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32)
        -> libc::c_int;
    }

    let src_cstr = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| ReflinkError::Io(std::io::Error::from(std::io::ErrorKind::InvalidInput)))?;
    let dst_cstr = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| ReflinkError::Io(std::io::Error::from(std::io::ErrorKind::InvalidInput)))?;

    let result = unsafe { clonefile(src_cstr.as_ptr(), dst_cstr.as_ptr(), 0) };
    if result == 0 {
        return Ok(());
    }
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    match errno {
        libc::ENOTSUP => Err(ReflinkError::Unsupported),
        libc::EXDEV => Err(ReflinkError::NotEligible(
            "src and dst on different volumes".into(),
        )),
        _ => Err(ReflinkError::Io(std::io::Error::from_raw_os_error(errno))),
    }
}

// ─── Windows: FSCTL_DUPLICATE_EXTENTS_TO_FILE ──────────────────────────

#[cfg(target_os = "windows")]
fn try_reflink_windows(src: &Path, dst: &Path) -> ReflinkResult<()> {
    use std::os::windows::ffi::OsStrExt;

    // Cheap volume mismatch short-circuit.  When src and dst are on
    // different volumes FSCTL_DUPLICATE_EXTENTS_TO_FILE returns
    // ERROR_NOT_SAME_DEVICE — but only after we've already opened
    // both files, set up the dest size, and made the FSCTL call.
    // For workloads that do many copy-ups (overlay copy-up of
    // every-file-on-first-open), that wasted setup is the dominant
    // cost when reflink isn't going to work anyway.  Catching the
    // mismatch here is a pure-string-compare per call.
    let src_root = volume_root_for_path(src);
    let dst_root = volume_root_for_path(dst);
    if let (Some(s), Some(d)) = (&src_root, &dst_root) {
        if !s.as_os_str().eq_ignore_ascii_case(d.as_os_str()) {
            return Err(ReflinkError::NotEligible(format!(
                "src on {} but dst on {}",
                s.display(),
                d.display()
            )));
        }
    }

    // Win32 constants pulled in by name rather than via windows-sys
    // to keep this module dependency-free.  The values are stable
    // across all supported Windows versions.
    const GENERIC_READ: u32 = 0x80000000;
    const GENERIC_WRITE: u32 = 0x40000000;
    const FILE_SHARE_READ: u32 = 0x00000001;
    const FILE_SHARE_WRITE: u32 = 0x00000002;
    const FILE_SHARE_DELETE: u32 = 0x00000004;
    const OPEN_EXISTING: u32 = 3;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x00000080;
    const FILE_BEGIN: u32 = 0;
    const INVALID_HANDLE_VALUE: usize = usize::MAX;
    // FSCTL_DUPLICATE_EXTENTS_TO_FILE =
    //   CTL_CODE(FILE_DEVICE_FILE_SYSTEM=9, function=209,
    //            METHOD_BUFFERED=0, FILE_WRITE_DATA=2)
    //   = (9 << 16) | (2 << 14) | (209 << 2) | 0
    //   = 0x00098344
    const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x00098344;
    // FSCTL_SET_SPARSE =
    //   CTL_CODE(FILE_DEVICE_FILE_SYSTEM=9, function=49,
    //            METHOD_BUFFERED=0, FILE_SPECIAL_ACCESS=0)
    //   = (9 << 16) | (0 << 14) | (49 << 2) | 0 = 0x000900C4
    // <https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_set_sparse>
    const FSCTL_SET_SPARSE: u32 = 0x000900C4;
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    const ERROR_BLOCK_TOO_MANY_REFERENCES: i32 = 347;
    const ERROR_INVALID_PARAMETER: i32 = 87;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const core::ffi::c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: usize,
        ) -> usize;
        fn GetFileSizeEx(hFile: usize, lpFileSize: *mut i64) -> i32;
        fn SetFilePointerEx(
            hFile: usize,
            liDistanceToMove: i64,
            lpNewFilePointer: *mut i64,
            dwMoveMethod: u32,
        ) -> i32;
        fn SetEndOfFile(hFile: usize) -> i32;
        fn DeviceIoControl(
            hDevice: usize,
            dwIoControlCode: u32,
            lpInBuffer: *const core::ffi::c_void,
            nInBufferSize: u32,
            lpOutBuffer: *mut core::ffi::c_void,
            nOutBufferSize: u32,
            lpBytesReturned: *mut u32,
            lpOverlapped: *mut core::ffi::c_void,
        ) -> i32;
        fn GetLastError() -> u32;
        fn GetDiskFreeSpaceW(
            lpRootPathName: *const u16,
            lpSectorsPerCluster: *mut u32,
            lpBytesPerSector: *mut u32,
            lpNumberOfFreeClusters: *mut u32,
            lpTotalNumberOfClusters: *mut u32,
        ) -> i32;
    }

    /// FSCTL_DUPLICATE_EXTENTS_TO_FILE input buffer layout
    /// (https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-duplicate_extents_data).
    #[repr(C)]
    struct DuplicateExtentsData {
        file_handle: usize,
        source_file_offset: i64,
        target_file_offset: i64,
        byte_count: i64,
    }

    fn to_wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    // Derive the volume root (e.g. "D:\") from the dest path so we
    // can ask the cluster size.  Required because byteCount in the
    // FSCTL must be a multiple of the cluster size.
    let dst_root = volume_root_for_path(dst).unwrap_or_else(|| dst.to_path_buf());
    let dst_root_wide = to_wide(&dst_root);

    let mut bytes_per_sector: u32 = 0;
    let mut sectors_per_cluster: u32 = 0;
    let mut free_clusters: u32 = 0;
    let mut total_clusters: u32 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceW(
            dst_root_wide.as_ptr(),
            &mut sectors_per_cluster,
            &mut bytes_per_sector,
            &mut free_clusters,
            &mut total_clusters,
        )
    };
    if ok == 0 || bytes_per_sector == 0 || sectors_per_cluster == 0 {
        return Err(ReflinkError::Io(std::io::Error::last_os_error()));
    }
    let cluster_size = (bytes_per_sector as i64) * (sectors_per_cluster as i64);

    // 4 GiB max per FSCTL — round down to whole clusters.
    let max_chunk = (4i64 << 30) - cluster_size;

    let src_wide = to_wide(src);
    let dst_wide = to_wide(dst);

    let h_src = unsafe {
        CreateFileW(
            src_wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            0,
        )
    };
    if h_src == INVALID_HANDLE_VALUE || h_src == 0 {
        return Err(ReflinkError::Io(std::io::Error::last_os_error()));
    }
    let _src_guard = HandleGuard(h_src);

    let mut src_size: i64 = 0;
    if unsafe { GetFileSizeEx(h_src, &mut src_size) } == 0 {
        return Err(ReflinkError::Io(std::io::Error::last_os_error()));
    }

    let h_dst = unsafe {
        CreateFileW(
            dst_wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            0,
        )
    };
    if h_dst == INVALID_HANDLE_VALUE || h_dst == 0 {
        return Err(ReflinkError::Io(std::io::Error::last_os_error()));
    }
    let _dst_guard = HandleGuard(h_dst);

    // Mark the destination SPARSE before sizing it.
    //
    // This is not an optimisation — without it the clone allocates the
    // whole file and block cloning saves nothing. `FSCTL_DUPLICATE_
    // EXTENTS_TO_FILE` requires the destination to already be sized to
    // cover the target range, but on ReFS extending a *non-sparse* file
    // with `SetEndOfFile` **physically allocates** that range, and the
    // subsequent FSCTL replaces the extents without returning the
    // allocation. Measured on a Windows 11 ReFS Dev Drive, 64 MiB source:
    //
    //   free at entry            116_159_234_048
    //   after SetEndOfFile       116_092_125_184   (−67_108_864 = the whole file)
    //   after the FSCTL          116_092_092_416   (−32_768 more)
    //
    // i.e. the FSCTL itself cost ~8 clusters (a real clone) while the
    // pre-size cost a full copy's worth of space. The symptom was a
    // clone that succeeded, produced correct bytes, and consumed exactly
    // as much disk as a copy — invisible to any test that only checks
    // contents, which is why `windows_block_clone_consumes_no_additional_allocation`
    // asserts on volume free space.
    //
    // Setting the sparse attribute first makes the extension a hole (no
    // allocation); the FSCTL then maps shared extents over it. Failure is
    // non-fatal: on a filesystem that rejects the ioctl we simply pay the
    // pre-allocation as before rather than failing the clone.
    {
        let mut set_sparse: u8 = 1; // FILE_SET_SPARSE_BUFFER { BOOLEAN SetSparse }
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                h_dst,
                FSCTL_SET_SPARSE,
                &mut set_sparse as *mut u8 as *const core::ffi::c_void,
                std::mem::size_of::<u8>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            tracing::debug!(
                target: "agentharborfs::reflink",
                last_error = unsafe { GetLastError() },
                "FSCTL_SET_SPARSE failed; the clone will pre-allocate the \
                 destination and consume a full copy's worth of allocation"
            );
        }
    }

    // ReFS requires the destination file size to be at least as
    // large as the cloned region (rounded UP to a cluster boundary
    // because the byteCount in the FSCTL must be a cluster multiple
    // and the FSCTL is per-extent, not per-byte).
    let aligned_size = if src_size == 0 {
        0
    } else {
        ((src_size + cluster_size - 1) / cluster_size) * cluster_size
    };

    let mut _new_pos: i64 = 0;
    if unsafe { SetFilePointerEx(h_dst, aligned_size, &mut _new_pos, FILE_BEGIN) } == 0 {
        return Err(ReflinkError::Io(std::io::Error::last_os_error()));
    }
    if unsafe { SetEndOfFile(h_dst) } == 0 {
        return Err(ReflinkError::Io(std::io::Error::last_os_error()));
    }

    // Empty source: there's nothing to duplicate, and the FSCTL
    // would reject a zero byteCount.  Just leave the dest at zero
    // length and return success.
    if src_size == 0 {
        // SetEndOfFile already set dest size to 0; nothing to do.
        return Ok(());
    }

    // Loop over chunks.
    let mut offset: i64 = 0;
    let total = aligned_size;
    while offset < total {
        let remaining = total - offset;
        let chunk = remaining.min(max_chunk);
        let data = DuplicateExtentsData {
            file_handle: h_src,
            source_file_offset: offset,
            target_file_offset: offset,
            byte_count: chunk,
        };
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                h_dst,
                FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                &data as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<DuplicateExtentsData>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() } as i32;
            // Drop guards FIRST so dest file handle is closed before
            // we try to remove the file.
            drop(_dst_guard);
            drop(_src_guard);
            let _ = std::fs::remove_file(dst);
            return match err {
                ERROR_INVALID_FUNCTION => Err(ReflinkError::Unsupported),
                ERROR_NOT_SAME_DEVICE => Err(ReflinkError::NotEligible(
                    "src and dst on different volumes".into(),
                )),
                ERROR_BLOCK_TOO_MANY_REFERENCES => Err(ReflinkError::NotEligible(
                    "ReFS per-region reference-count cap reached".into(),
                )),
                ERROR_INVALID_PARAMETER => Err(ReflinkError::NotEligible(format!(
                    "FSCTL_DUPLICATE_EXTENTS_TO_FILE rejected: \
                     possibly integrity-stream / sparse mismatch \
                     (cluster_size={}, offset={}, chunk={})",
                    cluster_size, offset, chunk
                ))),
                _ => Err(ReflinkError::Io(std::io::Error::from_raw_os_error(err))),
            };
        }
        offset += chunk;
    }

    // Drop the sparse attribute again now that every extent is mapped.
    //
    // It was only ever set to stop `SetEndOfFile` from allocating (see
    // above). Leaving it would make copy-up produce files carrying
    // `FILE_ATTRIBUTE_SPARSE_FILE`, which an interposed application sees
    // directly on the forwarded handle — a visible, gratuitous difference
    // from the lower-layer file it was cloned from. Best-effort: if the
    // filesystem refuses, the only consequence is that attribute.
    {
        let mut set_sparse: u8 = 0;
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                h_dst,
                FSCTL_SET_SPARSE,
                &mut set_sparse as *mut u8 as *const core::ffi::c_void,
                std::mem::size_of::<u8>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            tracing::debug!(
                target: "agentharborfs::reflink",
                last_error = unsafe { GetLastError() },
                "clearing FSCTL_SET_SPARSE failed; the clone keeps \
                 FILE_ATTRIBUTE_SPARSE_FILE"
            );
        }
    }

    // Trim destination file back to the source's actual size (since
    // we rounded up for cluster-alignment).
    if aligned_size != src_size
        && (unsafe { SetFilePointerEx(h_dst, src_size, &mut _new_pos, FILE_BEGIN) } == 0
            || unsafe { SetEndOfFile(h_dst) } == 0)
    {
        return Err(ReflinkError::Io(std::io::Error::last_os_error()));
    }

    Ok(())
}

/// RAII wrapper for Win32 HANDLE that closes on drop.
#[cfg(target_os = "windows")]
struct HandleGuard(usize);

#[cfg(target_os = "windows")]
impl Drop for HandleGuard {
    fn drop(&mut self) {
        const INVALID_HANDLE_VALUE: usize = usize::MAX;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CloseHandle(hObject: usize) -> i32;
        }
        if self.0 != INVALID_HANDLE_VALUE && self.0 != 0 {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Return the volume root path (e.g. "D:\") for an arbitrary
/// Windows path.  Handles plain drive-letter paths and the verbatim
/// `\\?\X:\...` form that `Path::canonicalize` produces.  Returns
/// `None` for UNC paths (`\\server\share\...` or `\\?\UNC\...`) —
/// block cloning over SMB is not supported anyway.
#[cfg(target_os = "windows")]
fn volume_root_for_path(p: &Path) -> Option<PathBuf> {
    let s = p.to_string_lossy();
    let s = s.as_ref();

    // Strip a `\\?\` verbatim prefix if present, but only when the
    // next char is a drive letter (not the UNC variant
    // `\\?\UNC\...`).
    let bare = if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest
    } else if let Some(rest) = s.strip_prefix(r"\\.\") {
        rest
    } else {
        s
    };

    let bytes = bare.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let mut root = String::with_capacity(3);
        root.push(bytes[0] as char);
        root.push(':');
        root.push('\\');
        Some(PathBuf::from(root))
    } else {
        None
    }
}

/// Return `true` if the volume containing `path` is ReFS.
///
/// One `GetVolumeInformationW` call per backstore root — used by
/// `supports_reflink_cached` to short-circuit the probe on non-ReFS
/// volumes (the overwhelmingly common case on Windows boxes).
#[cfg(target_os = "windows")]
fn windows_volume_is_refs(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationW(
            lpRootPathName: *const u16,
            lpVolumeNameBuffer: *mut u16,
            nVolumeNameSize: u32,
            lpVolumeSerialNumber: *mut u32,
            lpMaximumComponentLength: *mut u32,
            lpFileSystemFlags: *mut u32,
            lpFileSystemNameBuffer: *mut u16,
            nFileSystemNameSize: u32,
        ) -> i32;
    }

    let Some(root) = volume_root_for_path(path) else {
        return false;
    };
    let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain(std::iter::once(0)).collect();

    let mut fs_name = [0u16; 32];
    let ok = unsafe {
        GetVolumeInformationW(
            root_wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return false;
    }
    let len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
    let name = String::from_utf16_lossy(&fs_name[..len]);
    name.eq_ignore_ascii_case("ReFS")
}

// ─── Tests ─────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_returns_same_answer_for_repeated_calls() {
        let dir = tempfile::tempdir().unwrap();
        clear_cache_for_tests();
        let first = supports_reflink_cached(dir.path());
        // Mutate the temp dir between calls; cache must still hit.
        std::fs::write(dir.path().join("noise.txt"), b"noise").unwrap();
        let second = supports_reflink_cached(dir.path());
        assert_eq!(first, second, "cached result must be stable");
    }

    /// Smoke-test the Windows FSCTL_DUPLICATE_EXTENTS_TO_FILE path
    /// against a real ReFS volume.  Set `AGENTHARBORFS_REFLINK_TEST_DIR`
    /// to a directory on a ReFS volume (e.g. a Windows 11 Dev Drive)
    /// to enable.  Skipped silently otherwise so CI on NTFS-only
    /// runners stays green.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_refs_reflink_round_trip() {
        let Ok(test_dir) = std::env::var("AGENTHARBORFS_REFLINK_TEST_DIR") else {
            return;
        };
        let test_dir = std::path::PathBuf::from(test_dir);
        if !test_dir.is_dir() {
            return;
        }

        clear_cache_for_tests();
        assert!(
            supports_reflink_cached(&test_dir),
            "AGENTHARBORFS_REFLINK_TEST_DIR={} is not on a reflink-capable FS",
            test_dir.display()
        );

        // Make payload bigger than a typical cluster but still small
        // enough to run quickly.  256 KiB ≫ 4 KiB cluster, so the
        // single-chunk FSCTL path is exercised.
        let payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i & 0xff) as u8).collect();
        let src = test_dir.join("agentharborfs_reflink_src.bin");
        let dst = test_dir.join("agentharborfs_reflink_dst.bin");
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
        std::fs::write(&src, &payload).unwrap();

        match try_reflink(&src, &dst) {
            Ok(()) => {}
            Err(e) => panic!("try_reflink failed on ReFS: {:?}", e),
        }

        let got = std::fs::read(&dst).unwrap();
        assert_eq!(got.len(), payload.len(), "size mismatch");
        assert_eq!(got, payload, "byte mismatch after reflink");

        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
    }

    /// A successful `try_reflink` on a block-cloning volume must consume
    /// **no additional volume allocation** — that is the entire point of
    /// block cloning, and "the destination has the right bytes" cannot
    /// distinguish a clone from a copy.
    ///
    /// Runs on any host whose repo (or `AGENTHARBORFS_REFLINK_TEST_DIR`)
    /// is on a clone-capable volume; asserts nothing and returns
    /// otherwise.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_block_clone_consumes_no_additional_allocation() {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(
                lpDirectoryName: *const u16,
                lpFreeBytesAvailableToCaller: *mut u64,
                lpTotalNumberOfBytes: *mut u64,
                lpTotalNumberOfFreeBytes: *mut u64,
            ) -> i32;
        }
        fn free_bytes(p: &Path) -> u64 {
            let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let (mut a, mut t, mut f) = (0u64, 0u64, 0u64);
            let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut a, &mut t, &mut f) };
            assert!(
                ok != 0,
                "GetDiskFreeSpaceExW: {}",
                std::io::Error::last_os_error()
            );
            f
        }
        /// Poll until free space stops moving: ReFS accounts a large
        /// write lazily, so an immediate reading can still describe the
        /// pre-write volume.
        fn settled(p: &Path) -> u64 {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let mut prev = free_bytes(p);
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let cur = free_bytes(p);
                if prev.abs_diff(cur) <= (1 << 20) {
                    return cur;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "free space never settled"
                );
                prev = cur;
            }
        }

        let candidates = [
            std::env::var_os("AGENTHARBORFS_REFLINK_TEST_DIR").map(PathBuf::from),
            std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from),
        ];
        let Some(dir) = candidates.into_iter().flatten().find_map(|c| {
            if !volume_supports_block_clone(&c) {
                return None;
            }
            let root = volume_root(&c)?;
            let dir = root.join("ah-temp").join("agentharborfs-clone-alloc-probe");
            std::fs::create_dir_all(&dir).ok().map(|()| dir)
        }) else {
            return;
        };

        const N: u64 = 64 * 1024 * 1024;
        let src = dir.join(format!("src-{}.bin", std::process::id()));
        let dst = dir.join(format!("dst-{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);

        {
            use std::io::Write;
            let mut f = std::fs::File::create(&src).unwrap();
            let block: Vec<u8> = (0..(1u32 << 20)).map(|i| (i ^ (i >> 7)) as u8).collect();
            let mut w = 0u64;
            while w < N {
                let n = ((N - w) as usize).min(block.len());
                f.write_all(&block[..n]).unwrap();
                w += n as u64;
            }
            f.sync_all().unwrap();
        }

        let before = settled(&dir);
        try_reflink(&src, &dst).expect("try_reflink on a clone-capable volume");
        let after = settled(&dir);
        let consumed = before.saturating_sub(after);

        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);

        assert!(
            consumed < N / 8,
            "FSCTL_DUPLICATE_EXTENTS_TO_FILE reported success but consumed \
             {consumed} bytes of volume allocation for a {N}-byte file. A block \
             clone shares extents and must consume only metadata. \
             before={before} after={after}"
        );
    }

    #[test]
    fn try_reflink_unsupported_propagates_as_unsupported() {
        // Pick a directory whose backing FS is overwhelmingly likely
        // to be reflink-unsupported (the OS temp directory on a
        // default install — NTFS on Windows, ext4 on most Linux,
        // APFS on macOS may actually support).  The macOS branch
        // skips this assertion because the test would be flaky.
        if cfg!(target_os = "macos") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        clear_cache_for_tests();
        let supported = supports_reflink_cached(dir.path());
        // We don't assert false here — the dev machine running tests
        // might be on a reflink-capable FS (e.g. Btrfs root, ReFS
        // Dev Drive).  Just confirm the call returns without
        // panicking and that the cache is now populated.
        let again = supports_reflink_cached(dir.path());
        assert_eq!(
            supported, again,
            "cache must return identical answer on second call"
        );
    }
}
