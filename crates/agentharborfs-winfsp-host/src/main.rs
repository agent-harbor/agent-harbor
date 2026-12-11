// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS WinFsp host.
//!
//! This adapter exposes AgentHarborFS branches under `\\branches\\<branch-id>` and a minimal
//! control namespace under `\\.agentharborfs`.

use ah_logging::{CliLogLevel, CliLoggingArgs};
use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

/// Per-callback operation counters.
///
/// Compiled on every platform so its unit tests run everywhere, but only
/// *called* from the Windows adapter — the crate has no filesystem
/// implementation elsewhere (`main` bails immediately off Windows).
///
/// That deliberate split is exactly what `dead_code` reports off Windows:
/// the counters, the `OpClass` variants, and `OpTimer` have no caller on a
/// non-Windows build and cannot have one, because the only call sites live
/// behind `#[cfg(target_os = "windows")]` below. The allow is scoped to the
/// platforms where that is true rather than blanket-applied, so a genuinely
/// dead item on Windows — the platform that ships — is still reported.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod op_counters;

/// Reparse points on the volume: host links and their reparse data
/// (Windows-Sandbox-Transparency M4).
#[cfg(target_os = "windows")]
mod reparse;

#[cfg(target_os = "windows")]
use {
    agentharborfs_core::{
        BranchId, FsCore, FsError, HandleId, LinkKind, ObjectIdentity, OpenOptions, PID,
        PathCategory, PathPolicyConfig, ShareMode,
        win_host_object::{self, HostObject},
    },
    agentharborfs_proto::{
        BranchInfo, Request, Response, SnapshotInfo,
        dot_entries::{self, DotDotRecord},
        handle_query,
        reparse::{
            STATUS_IO_REPARSE_TAG_MISMATCH, STATUS_NOT_A_REPARSE_POINT, SetReparseRoute,
            check_delete_reparse, reparse_data_buffer, reparse_substitute_name, reparse_tag_of,
            route_set_reparse,
        },
        validate_request,
    },
    ah_win_short_names::{NameOracle, Root as ShortNameRoot, RootKind, resolve_short_names},
    ssz::{Decode, Encode},
    std::{
        ffi::c_void,
        path::{Component, Path},
        sync::{Arc, Mutex},
    },
    tracing::{error, info},
    winfsp::FspError,
    winfsp::{
        Result as WinFspResult, U16CStr,
        constants::FspCleanupFlags,
        filesystem::{
            DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
            VolumeInfo, WideNameInfo,
        },
        host::{FileSystemHost, VolumeParams},
        winfsp_init,
    },
    winfsp_sys::{FILE_ACCESS_RIGHTS, FILE_FLAGS_AND_ATTRIBUTES},
};

#[cfg(target_os = "windows")]
use windows_sys::Win32::{
    Foundation::{
        ERROR_PATH_NOT_FOUND, STATUS_ACCESS_DENIED, STATUS_BUFFER_TOO_SMALL, STATUS_DELETE_PENDING,
        STATUS_DIRECTORY_NOT_EMPTY, STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY,
        STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_PARAMETER, STATUS_NOT_A_DIRECTORY,
        STATUS_NOT_SUPPORTED, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND,
        STATUS_OBJECT_PATH_NOT_FOUND,
    },
    Storage::FileSystem::{
        FILE_APPEND_DATA, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_DATA, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
    },
};

#[derive(Parser)]
struct Args {
    /// Drive letter to mount (e.g. X:)
    mount_point: String,
    /// Path to a JSON config file (agentharborfs_core::FsConfig).
    /// When supplied, fully replaces the auto-derived defaults; the
    /// `--workspace-root` / `--backstore-*` / `--overlay-*` flags
    /// below are ignored.
    #[arg(long)]
    config: Option<PathBuf>,

    /// Workspace root used to derive defaults.  When omitted, the
    /// host walks up from CWD per `specs/Glossary.md`
    /// § "Workspace" — `.ah-workspace` marker → top-most multi-repo
    /// parent → nearest VCS root → CWD.
    #[arg(long)]
    workspace_root: Option<PathBuf>,

    /// Backstore mode.  Default: `hostfs` (writes spill to the
    /// directory passed via `--backstore-root`, enabling the
    /// reflink/block-clone fast path on ReFS).  `in-memory` keeps
    /// upper-layer state in RAM only.  `persistent`: a store at
    /// `--backstore-root` (default: the workspace's backstore root) whose
    /// snapshots and branches the next host on the same root reopens
    /// (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`).
    #[arg(long, value_parser = ["hostfs", "in-memory", "persistent"])]
    backstore: Option<String>,

    /// Backstore root directory.  Default:
    /// `agentharborfs_core::config::default_backstore_root(<workspace-root>)`
    /// — a per-user, per-workspace directory OUTSIDE the workspace.
    /// Created if it does not exist.  Only meaningful when
    /// `--backstore=hostfs`.
    #[arg(long)]
    backstore_root: Option<PathBuf>,

    /// Overlay mode.  Default: `auto` (enabled, lower-root =
    /// workspace).  `disabled` runs FsCore standalone with no
    /// read-through to the host filesystem.
    #[arg(long, value_parser = ["auto", "disabled"])]
    overlay: Option<String>,

    /// Overlay lower-root override.  Default: workspace root.
    /// Only meaningful when overlay is enabled.
    #[arg(long)]
    overlay_lower_root: Option<PathBuf>,

    /// Branch-creation materialization mode — see
    /// `agentharborfs_core::config::MaterializationMode`.  Default:
    /// `eager` (reflinks the lower tree at branch create time when
    /// the backstore filesystem supports it; falls back to byte-copy
    /// otherwise).  `lazy` skips upfront materialization entirely
    /// (intended for controlled CI environments).
    #[arg(long, value_parser = ["lazy", "eager"])]
    materialization_mode: Option<String>,

    /// Instance nonce chosen by whoever launched this host. Returned
    /// verbatim, with this process's id, by the `HostIdentity` control
    /// request, so the launcher can tell that the host answering at the
    /// mount point is the one it started rather than another host that
    /// already owned the mount point (`agentharborfs_proto::host_identity`).
    #[arg(long = "instance-nonce", value_parser = parse_instance_nonce)]
    instance_nonce: Option<String>,
    /// `--log-level`, `--log-format`, `--log-dir` and `--log-file`.
    #[command(flatten)]
    logging: CliLoggingArgs,
}

/// `clap` parser for `--instance-nonce`: the protocol crate's rule, so the
/// launcher and the host cannot disagree on what a nonce may contain.
fn parse_instance_nonce(raw: &str) -> Result<String, String> {
    agentharborfs_proto::host_identity::validate_instance_nonce(raw)?;
    Ok(raw.to_string())
}

#[cfg(target_os = "windows")]
// WinFSP requires a control code with custom DeviceType bit 0x8000 set and METHOD_BUFFERED.
// Equivalent to CTL_CODE(0x8000, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS).
const AGENTHARBORFS_IOCTL_CMD: u32 = 0x8000_2000;

/// The `FILE_ATTRIBUTE_*` set an object reports, as NTFS reports it: a
/// directory or an archive file, plus `FILE_ATTRIBUTE_REPARSE_POINT` when
/// it is a link (`reparse_tag != 0`) — `0x410` for a directory link, `0x420`
/// for a file symbolic link, the values the interpose shim reports for a link
/// node too (`links::link_file_attributes`).
#[cfg(target_os = "windows")]
fn object_attributes(is_dir: bool, reparse_tag: u32) -> u32 {
    let base = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_ARCHIVE
    };
    if reparse_tag != 0 {
        base | FILE_ATTRIBUTE_REPARSE_POINT
    } else {
        base
    }
}

/// The `FILE_ATTRIBUTE_*` set a host object passed through reports: the
/// host's own (`attributes`, as `GetFileAttributesW` or a listing of its
/// directory reads them), so a read-only, hidden, system, not-content-indexed
/// or temporary file is that in the sandbox too
/// (`Local-Sandboxing-on-Windows.md` § 1.2; a passthrough object is "the
/// real host object", § 5.2). What the adapter decides itself is what kind
/// of object it serves: `FILE_ATTRIBUTE_DIRECTORY` as `is_dir` says, and
/// `FILE_ATTRIBUTE_REPARSE_POINT` only for a link it reports as one
/// (`reparse_tag != 0`, as [`object_attributes`]) — a reparse point of
/// another kind is served as the object it stands for. `FILE_ATTRIBUTE_NORMAL`
/// is valid only alone, so it is the answer when nothing else is left.
#[cfg(target_os = "windows")]
fn host_object_attributes(attributes: u32, is_dir: bool, reparse_tag: u32) -> u32 {
    let mut own = attributes
        & !(FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_NORMAL);
    if is_dir {
        own |= FILE_ATTRIBUTE_DIRECTORY;
    }
    if reparse_tag != 0 {
        own |= FILE_ATTRIBUTE_REPARSE_POINT;
    }
    if own == 0 { FILE_ATTRIBUTE_NORMAL } else { own }
}

/// The attributes `GetSecurityByName` reports for a host object passed
/// through, for WinFsp's own access checks (`FspAccessCheckEx`): the object's
/// ([`host_object_attributes`]) — so WinFsp refuses a write open of a
/// read-only file and the replacement of a hidden or system one as NTFS
/// does — except a directory's `FILE_ATTRIBUTE_READONLY`, which NTFS does not
/// honour ("This attribute is not honored on directories",
/// <https://learn.microsoft.com/windows/win32/fileio/file-attribute-constants>)
/// and WinFsp would.
#[cfg(target_os = "windows")]
fn host_object_access_attributes(attributes: u32, is_dir: bool, reparse_tag: u32) -> u32 {
    let reported = host_object_attributes(attributes, is_dir, reparse_tag);
    if is_dir {
        reported & !FILE_ATTRIBUTE_READONLY
    } else {
        reported
    }
}

/// One entry of a directory listing this adapter serves.
#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListEntry {
    name: String,
    is_dir: bool,
    len: u64,
    /// The entry's reparse tag when it is a link (symbolic link or mount
    /// point), else 0.  A link is listed as NTFS lists it: with
    /// `FILE_ATTRIBUTE_REPARSE_POINT`, size 0, and the tag, which WinFsp
    /// reports in `WIN32_FIND_DATAW::dwReserved0` / the `EaSize` member of the
    /// `FILE_*_DIR_INFORMATION` classes
    /// (<https://learn.microsoft.com/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw>).
    reparse_tag: u32,
    /// The entry's file index, which WinFsp reports as the `FileId` of the
    /// `FILE_ID_*_DIR_INFORMATION` classes (MSYS2/Cygwin's `d_ino`): the one
    /// an open of the entry reports (`Local-Sandboxing-on-Windows.md` § 5.8
    /// "File identity"). 0 for the adapter's own virtual entries.
    index_number: u64,
    /// The host object's own `FILE_ATTRIBUTE_*` bits, for an entry of a
    /// host directory passed through ([`host_object_attributes`]); `None`
    /// for an entry of the adapter's own or of a branch, which is listed
    /// with [`object_attributes`].
    host_attributes: Option<u32>,
}

#[cfg(target_os = "windows")]
impl ListEntry {
    /// The `FILE_ATTRIBUTE_*` set the listing reports for this entry.
    fn attributes(&self) -> u32 {
        match self.host_attributes {
            Some(attributes) => host_object_attributes(attributes, self.is_dir, self.reparse_tag),
            None => object_attributes(self.is_dir, self.reparse_tag),
        }
    }
}

/// The `.` and `..` entries a listing of a directory holds ahead of its
/// other entries, each with the whole record it reports — what an open of
/// the object it stands for reports (`agentharborfs_proto::dot_entries`).
#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
struct DotEntries {
    /// `.`: the directory's own record.
    dot: FileInfo,
    /// `..`: its parent's, or its own without a file id
    /// ([`DotDotRecord`]).
    dot_dot: FileInfo,
}

#[cfg(target_os = "windows")]
impl From<(String, bool, u64)> for ListEntry {
    fn from((name, is_dir, len): (String, bool, u64)) -> Self {
        Self {
            name,
            is_dir,
            len,
            reparse_tag: 0,
            index_number: 0,
            host_attributes: None,
        }
    }
}

#[cfg(target_os = "windows")]
impl From<agentharborfs_core::DirEntry> for ListEntry {
    fn from(entry: agentharborfs_core::DirEntry) -> Self {
        let reparse_tag = entry.link_kind.map_or(0, LinkKind::reparse_tag);
        Self {
            is_dir: match entry.link_kind {
                Some(kind) => kind.is_directory(),
                None => entry.is_dir,
            },
            len: if reparse_tag != 0 { 0 } else { entry.len },
            name: entry.name,
            reparse_tag,
            index_number: 0,
            host_attributes: None,
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolvedPath {
    Root,
    BranchesContainer,
    BranchRoot(BranchId),
    BranchPath(BranchId, PathBuf),
    /// A ghost directory inside a branch's workspace-prefix chain.
    ///
    /// `depth` is how many prefix components have been traversed.  At
    /// `depth = 0` the path is `<mount>/branches/<id>` itself (which is
    /// also returned as `BranchRoot` for code symmetry — both should be
    /// handled identically by callers, but `BranchRoot` is kept as a
    /// separate variant so existing call sites don't need to change
    /// when the workspace prefix is empty / unset).  At
    /// `depth = prefix.len()` the path equals the workspace root — but
    /// `resolve_winfsp_path` returns `BranchPath(id, "/")` for that
    /// case rather than `BranchPrefixGhost`.
    ///
    /// `BranchPrefixGhost(id, depth)` represents
    /// `1 <= depth < prefix.len()`.
    ///
    /// `readdir` on a ghost dir returns the next prefix component **plus**
    /// whatever else the host has at the same drive-relative path, as
    /// read-only passthrough entries — see
    /// [`AgentHarborFsWinFsp::list_branch_prefix_ghost`] for why omitting
    /// them made lookup and enumeration disagree.  All other ops
    /// (`getattr` → directory, `open` → succeeds with no underlying handle,
    /// `write` / `create` / `delete` → `ACCESS_DENIED`).
    BranchPrefixGhost(BranchId, usize),
    /// A path on the redirected drive that is **not** under the
    /// branch's workspace prefix — e.g. `D:\blocksense-dev-deps\…\gcc.exe`
    /// when the branch's workspace is `D:\ah\dev\agent-harbor`.
    ///
    /// The sandbox's per-process device map redirects an entire DOS
    /// drive letter to the branch root, so *every* path on that drive
    /// arrives here, not just workspace paths.  Returning `NotFound`
    /// for these would sever the toolchain (compilers, SDKs, package
    /// caches) that lives elsewhere on the same drive, which is not
    /// what the sandbox is supposed to isolate: only the **workspace**
    /// gets overlay semantics.
    ///
    /// Per `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
    /// §5.2, the correct class for these is **Read-only passthrough**
    /// ("Read-only host access after policy approval"): reads resolve
    /// to the real host object, every write is denied with
    /// `STATUS_ACCESS_DENIED`.
    ///
    /// The payload names the drive and the **drive-relative** path
    /// (`/blocksense-dev-deps/…`); the host path is reconstructed by
    /// joining the path onto that drive's root — see
    /// `AgentHarborFsWinFsp::passthrough_drive_root`.
    ///
    /// The drive is the workspace's own for a path under
    /// `<mount>\branches\<id>\`, and another drive for a path under
    /// `<mount>\branches\<id>@<L>\` — the branch's view of a second drive a
    /// session's roots span ([`PassthroughDrive`]).
    BranchPassthrough(BranchId, PassthroughPath),
    ControlDir,
    ControlFile,
    WorkspacePath(PathBuf),
    NotFound,
}

/// Which host drive a [`ResolvedPath::BranchPassthrough`] path is on.
#[cfg(target_os = "windows")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PassthroughDrive {
    /// The drive the branch's workspace is on: a path under
    /// `<mount>\branches\<id>\` that is off the workspace prefix.
    Workspace,
    /// Another drive (upper-case letter): a path under
    /// `<mount>\branches\<id>@<L>\`.
    ///
    /// The sandbox redirects every drive a session's `--mount-rw`,
    /// `--overlay` or `--blacklist` roots are on, not only the workspace's
    /// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8). Until
    /// 2026-10-03 every such drive pointed at `<mount>\branches\<id>` too,
    /// so its paths passed through to the **workspace's** drive: with the
    /// workspace on `D:` and a carve-out on `C:`, `C:\Windows\System32\…`
    /// resolved to `D:\Windows\System32\…`, and no process could start
    /// (`STATUS_DLL_NOT_FOUND`).
    Other(char),
}

/// A drive and a drive-relative path on it — the payload of
/// [`ResolvedPath::BranchPassthrough`].
#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct PassthroughPath {
    drive: PassthroughDrive,
    /// Drive-relative, `/`-rooted (`/Windows/System32/cmd.exe`).
    rel: PathBuf,
}

#[cfg(target_os = "windows")]
impl PassthroughPath {
    fn on_workspace_drive(rel: PathBuf) -> Self {
        Self {
            drive: PassthroughDrive::Workspace,
            rel,
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Debug)]
struct FileContext {
    handle_id: Option<HandleId>,
    /// The name the object was opened by. WinFsp hands every callback that
    /// acts on a name the object's current one (`Cleanup`, `SetDelete`,
    /// `Rename`); what acts on the object itself — a query, a time change,
    /// a listing — acts on the open's object (`handle_id`), which another
    /// open may have renamed or taken the name of since
    /// ([`AgentHarborFsWinFsp::branch_open`]).
    path: String,
    is_dir: bool,
    /// Set when this handle names a **link node of the branch itself**
    /// (opened with `FILE_OPEN_REPARSE_POINT`): there is no `FsCore` handle
    /// (`handle_id` is `None`), the object is the link — its data reads as
    /// empty, deleting it removes the link — and its reparse data is the
    /// node's (Windows-Sandbox-Transparency M4).
    link_node: bool,
    /// Set when this handle refers to a
    /// [`ResolvedPath::BranchPassthrough`] target — a real host object
    /// exposed **read-only** through the redirected drive per
    /// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2
    /// row 3.  Mutually exclusive with `handle_id` (no AgentHarborFS handle
    /// exists for passthrough objects).
    passthrough: Option<PassthroughContext>,
    /// The file index of the object this handle was opened on
    /// (`FSP_FSCTL_FILE_INFO::IndexNumber`, `Local-Sandboxing-on-Windows.md`
    /// § 5.8 "File identity"), taken once the open has copied it up: the
    /// object's for its life, so `GetFileInfo` reports it without asking
    /// again. A passthrough handle reports the host's live answer instead.
    index_number: u64,
    /// The file indexes of a branch directory's entries, by name, taken on
    /// the first `ReadDirectory` and reused for the pages after it: the
    /// listing itself is fixed by the handle's first read
    /// (`FsCore::readdir_snapshot`; an open lists nothing).
    listing_index_numbers: Mutex<Option<std::collections::HashMap<String, u64>>>,
}

/// Open state for a host passthrough handle.
#[cfg(target_os = "windows")]
#[derive(Debug)]
struct PassthroughContext {
    /// Absolute host path (e.g. `D:\blocksense-dev-deps\…\gcc.exe`).
    host_path: PathBuf,
    /// A file's host handle; `None` for a directory, and once closed at the
    /// object's delete.
    file: Mutex<Option<std::fs::File>>,
    /// A directory's own host handle (a writable carve-out's from
    /// [`open_carveout_handle`], a read-only one's for its attributes; a
    /// file's is `file`); `None` for a file.
    dir: Mutex<Option<std::fs::File>>,
    /// `true` only when the target classifies as
    /// [`PathCategory::WritableCarveout`] — spec §5.2 row 4, "Persistent
    /// carve-out (opt-in)": *direct host R/W, survives past teardown*.
    /// Every other passthrough target is row 3, read-only, and its
    /// [`std::fs::File`] is opened without write access.
    writable: bool,
    /// The open was made `FILE_DELETE_ON_CLOSE`: its object is marked for
    /// deletion at its cleanup (`AgentHarborFsWinFsp::cleanup`).
    delete_on_close: bool,
    /// The access the program's open was granted (`Open` / `Create`'s
    /// `GrantedAccess`): what a query asked through it may ask of the host
    /// handle ([`AgentHarborFsWinFsp::query_host_class`]).
    granted_access: u32,
}

/// `NtCreateFile`'s `FILE_DELETE_ON_CLOSE` create option (`wdm.h`), as WinFsp
/// passes the open's options.
#[cfg(target_os = "windows")]
const FILE_DELETE_ON_CLOSE: u32 = 0x0000_1000;

/// `DELETE` (`winnt.h`).
#[cfg(target_os = "windows")]
const DELETE_ACCESS: u32 = 0x0001_0000;

/// Open the adapter's host handle on the object `host` of a writable
/// carve-out (spec § 5.2 row 4), made when a program opens or creates the
/// object through the volume and held for as long as that open lasts: a
/// directory for its attributes, a file for reading and, when `write`,
/// writing. `flags` are added to the open's flags — a link is opened as
/// itself (`FILE_FLAG_OPEN_REPARSE_POINT`), as `Open` opens it — and
/// `create` makes a new file (`CREATE_NEW`) with the settable attributes it
/// holds.
///
/// A carve-out is host passthrough, so a delete in it is the host's, kept
/// with the object as the host keeps it (`Local-Sandboxing-on-Windows.md`
/// § 1.2): a program's delete is set on this handle (`set_delete`, a
/// `FILE_DELETE_ON_CLOSE` open's `cleanup`), and from then on the host
/// itself answers every open of the name `STATUS_DELETE_PENDING`, refuses a
/// create of it and a lookup below it, takes a cancel through any open, and
/// keeps the object while any open of it is held — every open of the object
/// through the volume holds one of these handles, so the host counts the
/// opens (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
/// WinFsp reports the last cleanup of a deleted object with
/// `FspCleanupDelete` (<https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>,
/// `Cleanup`), where the name goes (`win_host_object::unlink_at_close`).
///
/// The handle asks for `DELETE` so it can carry the delete, sharing
/// everything as every adapter handle does; a host that refuses `DELETE`
/// (an ACL) gets a handle without it, and the deletes it would carry are
/// refused as the host refuses them.
#[cfg(target_os = "windows")]
fn open_carveout_handle(
    host: &Path,
    is_dir: bool,
    write: bool,
    flags: u32,
    create: Option<u32>,
) -> std::io::Result<std::fs::File> {
    open_host_handle(host, is_dir, write, true, flags, create)
}

/// Open the adapter's host handle on the object `host` that a program's
/// open through the volume holds for as long as that open lasts — a
/// writable carve-out's ([`open_carveout_handle`], `carry_delete`) or a
/// read-only object's — sharing everything, so the open keeps its object
/// whatever becomes of its name, as an open on the host does. A file's is
/// opened for reading (and writing when `write`); a directory's for what a
/// handle on it is asked through the volume: its attributes, its entries
/// (`FILE_LIST_DIRECTORY`: through it a directory another open removed is
/// still listed, as on the host,
/// `AgentHarborFsWinFsp::read_passthrough_dir_entries`), and its
/// extended-attribute information, which `FileStatLxInformation` reads
/// (`agentharborfs_proto::handle_query`). An access the host refuses (an
/// ACL) is dropped — `DELETE` first, then all but `FILE_READ_ATTRIBUTES` —
/// and what needs it is refused as the host refuses it.
#[cfg(target_os = "windows")]
fn open_host_handle(
    host: &Path,
    is_dir: bool,
    write: bool,
    carry_delete: bool,
    flags: u32,
    create: Option<u32>,
) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_EA,
    };
    let base = if is_dir {
        FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | FILE_READ_EA
    } else if write {
        GENERIC_READ | GENERIC_WRITE
    } else {
        GENERIC_READ
    };
    let delete = if carry_delete { DELETE_ACCESS } else { 0 };
    let open = |access: u32| {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(write).access_mode(access).custom_flags(if is_dir {
            flags | FILE_FLAG_BACKUP_SEMANTICS
        } else {
            flags
        });
        if let Some(attributes) = create {
            options.create_new(true).attributes(attributes);
        }
        options.open(host)
    };
    let denied = |result: &std::io::Result<std::fs::File>| matches!(result, Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied);
    let mut result = open(base | delete);
    if denied(&result) && delete != 0 {
        result = open(base);
    }
    if denied(&result) && is_dir {
        result = open(FILE_READ_ATTRIBUTES);
    }
    result
}

#[cfg(target_os = "windows")]
impl PassthroughContext {
    /// A read-only context for `host_path` holding no handle on it: the
    /// object is reached by its name.
    #[cfg(test)]
    fn named(host_path: PathBuf) -> Self {
        PassthroughContext {
            host_path,
            file: Mutex::new(None),
            dir: Mutex::new(None),
            writable: false,
            delete_on_close: false,
            granted_access: 0,
        }
    }

    /// The context of a writable carve-out open: `handle` is the file's data
    /// handle, or the directory's own handle; `granted_access` the program's
    /// open's.
    fn carveout(
        host_path: PathBuf,
        is_dir: bool,
        handle: std::fs::File,
        delete_on_close: bool,
        granted_access: u32,
    ) -> Self {
        let (file, dir) = if is_dir {
            (None, Some(handle))
        } else {
            (Some(handle), None)
        };
        PassthroughContext {
            host_path,
            file: Mutex::new(file),
            dir: Mutex::new(dir),
            writable: true,
            delete_on_close,
            granted_access,
        }
    }

    /// `op` on the adapter's host handle on the object — the file's or the
    /// directory's — or `None` when it holds none (closed at the object's
    /// delete).
    fn with_host_handle<R>(
        &self,
        op: impl FnOnce(std::os::windows::io::BorrowedHandle<'_>) -> R,
    ) -> Option<R> {
        use std::os::windows::io::AsHandle;
        for slot in [&self.file, &self.dir] {
            let guard = slot.lock().ok()?;
            if let Some(file) = guard.as_ref() {
                return Some(op(file.as_handle()));
            }
        }
        None
    }

    /// Close the adapter's host handles on the object now, rather than at
    /// `Close`: at the object's delete its name goes as the last of them is
    /// closed.
    fn close_host_handles(&self) {
        for slot in [&self.file, &self.dir] {
            if let Ok(mut guard) = slot.lock() {
                guard.take();
            }
        }
    }
}

#[cfg(target_os = "windows")]
struct AgentHarborFsWinFsp {
    core: Arc<FsCore>,
    volume_label: Mutex<String>,
    /// The `--instance-nonce` this host was started with (empty without
    /// one), returned by the `HostIdentity` control request.
    instance_nonce: Vec<u8>,
    /// Resolves 8.3 spellings before every § 5.2 classification; see
    /// [`ClassificationSpeller`].
    speller: ClassificationSpeller,
}

/// The spelling this adapter classifies a host path in: its 8.3 short
/// components that could alias a § 5.2 root resolved to the root's own
/// spelling.
///
/// # Why the adapter needs this even though the shim has it
///
/// `FsCore::classify_path` is lexical.  NTFS and FAT give most names a
/// second, DOS ("8.3") spelling that names the same object and shares no
/// prefix with the long one, so `C:\…\AHBD64~1\BLACKL~1\secret.txt` is not
/// under a `--blacklist` root spelled `C:\…\ah-blacklist-…\blacklisted-dir`
/// — yet the open this adapter then performs on the host (a
/// `BranchPassthrough` re-open, or the overlay's lower-layer read) reaches
/// exactly that file.  The interpose shim resolves such spellings before its
/// own checks (`agentharborfs-interpose-shim/src/windows/short_names.rs`,
/// 2026-09-24, after `cmd /c type` printed a blacklisted file through one),
/// but the shim is not the only way in: the kernel's image loads, loader
/// activity before the shim is attached, processes it cannot be injected
/// into, and any future hook gap reach this adapter through the § 5.8 device
/// map (or, on the WinFsp transport, directly) with nothing in front of them.
/// Enforcement here must therefore not depend on the shim having respelled
/// the path first (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.6:
/// "The shim and AgentHarborFS server must canonicalize these consistently
/// before policy lookup").
///
/// The rule — which components can alias a root, when the host is asked,
/// what is cached — is the shim's, from the shared `ah-win-short-names`
/// crate, so the two layers cannot drift apart.  The adapter asks with
/// [`ah_win_short_names::win32::DirectHostOracle`]: it runs outside the
/// sandbox, so its own drive letters are the host's.
///
/// Only the **classification** uses this spelling; the path an open is
/// performed on is never rewritten.
#[cfg(target_os = "windows")]
#[derive(Default)]
struct ClassificationSpeller {
    /// Answers about root prefixes, for the life of the process.  Roots are
    /// host objects outside every sandbox's reach, so their aliases are
    /// stable (see the crate docs for the one re-ask rule).
    aliases: ah_win_short_names::AliasCache,
    /// Built root tables, keyed by the policy roots they were built from.
    /// One host serves many branches but only a handful of distinct
    /// policies; building a table can itself cost a lookup per root written
    /// with a short component, so it is done once per policy.
    tables: Mutex<std::collections::HashMap<RootSpec, RootTable>>,
}

/// The policy roots a table is built from: each root's class and raw spelling.
#[cfg(target_os = "windows")]
type RootSpec = Vec<(RootKind, String)>;

/// A built root table, shared between the cache and its users.
#[cfg(target_os = "windows")]
type RootTable = Arc<Vec<ShortNameRoot>>;

#[cfg(target_os = "windows")]
impl ClassificationSpeller {
    /// Bound on [`Self::tables`]: past it the cache starts over rather than
    /// grow with every session a long-lived host has served.
    const MAX_TABLES: usize = 256;

    /// The roots `policy` classifies against, with `lower_root` standing in
    /// for the workspace when the policy names none (the same fallback
    /// `FsCore::classify_path` applies).
    fn root_spec(policy: &PathPolicyConfig, lower_root: Option<&Path>) -> RootSpec {
        let mut spec = Vec::new();
        let mut add = |kind: RootKind, paths: &[PathBuf]| {
            spec.extend(paths.iter().map(|p| (kind, p.to_string_lossy().into_owned())));
        };
        add(RootKind::Blacklist, &policy.blacklisted_paths);
        add(RootKind::Workspace, &policy.workspace_roots);
        add(RootKind::Overlay, &policy.overlay_paths);
        add(RootKind::Carveout, &policy.writable_carveouts);
        if policy.workspace_roots.is_empty() {
            if let Some(lower) = lower_root {
                spec.push((RootKind::Workspace, lower.to_string_lossy().into_owned()));
            }
        }
        spec
    }

    fn roots(&self, spec: RootSpec, oracle: &dyn NameOracle) -> RootTable {
        if let Some(hit) = self.tables.lock().ok().and_then(|t| t.get(&spec).cloned()) {
            return hit;
        }
        // A spelling that is not an absolute drive-letter or UNC path (the
        // zero-config `/` workspace root) can alias nothing; `Root::new`
        // declines it.
        let table: RootTable = Arc::new(
            spec.iter()
                .filter_map(|(kind, raw)| ShortNameRoot::new(*kind, raw, oracle))
                .collect(),
        );
        if let Ok(mut tables) = self.tables.lock() {
            if tables.len() >= Self::MAX_TABLES {
                tables.clear();
            }
            tables.insert(spec, Arc::clone(&table));
        }
        table
    }

    /// `path` in the spelling `policy`'s roots use, or `path` itself when
    /// nothing needed resolving — which for a path that cannot alias a root
    /// involves no file-system access at all.
    fn spell(
        &self,
        policy: &PathPolicyConfig,
        lower_root: Option<&Path>,
        path: &Path,
        oracle: &dyn NameOracle,
    ) -> PathBuf {
        let Some(lexical) = backslash_absolute(path) else {
            return path.to_path_buf();
        };
        let roots = self.roots(Self::root_spec(policy, lower_root), oracle);
        let spelled = resolve_short_names(&lexical, &roots, oracle, &self.aliases);
        if spelled == lexical {
            path.to_path_buf()
        } else {
            PathBuf::from(spelled)
        }
    }
}

/// The final host target of `path` with every reparse point (junction, mount
/// point, directory / file symlink) in it resolved, or `None` when `path`
/// cannot be resolved (it does not exist, or the platform denies the query).
///
/// Used by [`AgentHarborFsWinFsp::classify_for_branch_with`] for the § 5.11
/// defence-in-depth check: a reparse point the kernel follows must be
/// classified by what it actually reaches.  `std::fs::canonicalize` follows
/// every reparse point; on Windows it returns a `\\?\` verbatim path, so the
/// prefix is stripped for a componentwise comparison against the policy roots
/// (which are stored in their plain drive-letter / UNC spelling).
#[cfg(target_os = "windows")]
fn resolve_reparse_target(path: &Path) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(path).ok()?;
    #[cfg(target_os = "windows")]
    {
        let s = resolved.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return Some(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return Some(PathBuf::from(rest));
        }
    }
    Some(resolved)
}

/// Where the object `path` names actually lives: the links in its parent
/// resolved ([`resolve_reparse_target`]), its final component — which may be
/// a link itself — kept as named.  `None` when the parent cannot be resolved.
#[cfg(target_os = "windows")]
fn resolve_link_location(path: &Path) -> Option<PathBuf> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Some(resolve_reparse_target(parent)?.join(name)),
        _ => resolve_reparse_target(path),
    }
}

/// `path` as an absolute backslash-separated drive-letter or UNC path with
/// `.` dropped and `..` applied — the shape `resolve_short_names` expects —
/// or `None` for anything else (relative, rooted without a drive, verbatim
/// device paths), which the resolver would leave alone anyway.
#[cfg(target_os = "windows")]
fn backslash_absolute(path: &Path) -> Option<String> {
    use std::path::Prefix;
    let mut components = path.components();
    let prefix = match components.next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                format!("{}:", char::from(letter))
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
                r"\\{}\{}",
                server.to_string_lossy(),
                share.to_string_lossy()
            ),
            _ => return None,
        },
        _ => return None,
    };
    let mut parts: Vec<String> = Vec::new();
    for component in components {
        match component {
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(name) => parts.push(name.to_string_lossy().into_owned()),
        }
    }
    let mut out = prefix;
    for part in &parts {
        out.push('\\');
        out.push_str(part);
    }
    if parts.is_empty() && out.ends_with(':') {
        out.push('\\');
    }
    Some(out)
}

/// Strip a branch's workspace-prefix components off the tail of an
/// absolute **workspace root**, yielding the **drive root** that
/// workspace lives on (e.g. `D:\ah\dev\agent-harbor` minus `["ah","dev",
/// "agent-harbor"]` → `D:\`).
///
/// The two are related by construction: the prefix *is* the
/// drive-relative path of the workspace root (see
/// `agentharborfs_core::config::workspace_prefix_for_path` and
/// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
/// § "Drive-Shaped Branch Layout").  The check is componentwise and
/// case-insensitive, and **fails closed** — returning `None`, i.e. no
/// passthrough at all — if the two ever disagree, rather than guessing a
/// root and exposing an unrelated part of the host filesystem.
///
/// Returns `None` for an empty prefix: a branch whose workspace sits at
/// the branch root has no drive shape, so there is no "rest of the
/// drive" to pass through.
#[cfg(target_os = "windows")]
fn drive_root_from_lower_root(lower_root: &Path, prefix: &[String]) -> Option<PathBuf> {
    if prefix.is_empty() {
        return None;
    }
    let mut root = lower_root.to_path_buf();
    for expected in prefix.iter().rev() {
        let name = root.file_name()?.to_str()?.to_string();
        if !name.eq_ignore_ascii_case(expected) {
            return None;
        }
        root = root.parent()?.to_path_buf();
    }
    Some(root)
}

/// Pick the drive root for a branch out of the **per-branch** workspace
/// roots recorded on its `PathPolicyConfig` (spec §5.2 row 1,
/// "Workspace").
///
/// Why this exists rather than only consulting the host's global
/// `overlay.lower_root`:
///
/// One `agentharborfs-winfsp-host` process serves branches for MANY different
/// workspaces — that is the stated design property of the drive-shaped
/// layout ("Each branch carries its OWN prefix, so a single shared WinFsp
/// host process can serve overlays for many different workspaces
/// concurrently", `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
/// § "Drive-Shaped Branch Layout").  `FsConfig::overlay.lower_root`, by
/// contrast, is a single process-wide value fixed at host startup from
/// `--workspace-root`.  Deriving the drive root from it therefore only
/// worked for the ONE branch whose workspace happens to equal the host's
/// own: for every other branch the componentwise check failed, the
/// fail-closed path disabled passthrough entirely, and every
/// non-workspace path on the redirected drive resolved to
/// `STATUS_OBJECT_NAME_NOT_FOUND`.  Because the redirect covers the whole
/// drive letter, that includes the sandboxed child's own image and its
/// imported DLLs, so the child died at load time with
/// `STATUS_DLL_NOT_FOUND` (0xC0000135) — the exact opposite of M4's
/// "Ensure `ReadOnlyPassthrough` READS still succeed" and M5's "must not
/// break `rustc.exe` self-exec or `link.exe` system-lib access"
/// (`milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
/// lines 151 and 180).
///
/// The branch's own policy carries the absolute host workspace path
/// (`PathPolicyConfig::workspace_roots`, populated by
/// `ah_sandbox::PathPolicyBuilder::workspace`), which is exactly the
/// value `workspace_prefix_for_path` was applied to when the branch was
/// created — so it is the authoritative per-branch source.
///
/// Each candidate is still validated with [`drive_root_from_lower_root`],
/// so a policy listing an unrelated workspace cannot silently widen what
/// the branch exposes: only a root whose tail matches this branch's
/// prefix componentwise is accepted.
#[cfg(target_os = "windows")]
fn drive_root_from_workspace_roots(roots: &[PathBuf], prefix: &[String]) -> Option<PathBuf> {
    roots.iter().find_map(|root| drive_root_from_lower_root(root, prefix))
}

/// Join a drive-relative path (`/blocksense-dev-deps/bin/gcc.exe`) onto a
/// drive root.
///
/// The join is componentwise and **rejects any `.` or `..` segment**, so
/// a passthrough target can never escape the drive root by traversal.
/// Rejecting rather than normalizing is deliberate: WinFsp hands us
/// already-canonicalized paths, so a relative segment reaching this
/// function means something is wrong and the safe answer is to refuse.
#[cfg(target_os = "windows")]
fn join_drive_relative(drive_root: &Path, rel: &Path) -> Option<PathBuf> {
    let mut out = drive_root.to_path_buf();
    for component in rel.components() {
        match component {
            Component::RootDir | Component::Prefix(_) => {}
            Component::Normal(s) => out.push(s),
            Component::CurDir | Component::ParentDir => return None,
        }
    }
    Some(out)
}

/// The root of drive `letter` (`C:\`) as seen by a branch whose workspace
/// is on the drive rooted at `workspace_drive_root` — or `None` when
/// `letter` IS that drive.
///
/// A branch's view of its workspace's own drive is `<mount>\branches\<id>`,
/// where the workspace subtree is the overlay. Serving the same drive again
/// through `<id>@<L>` would hand out the **host** workspace — the branch's
/// lower layer — as passthrough, past the overlay, so that spelling is
/// refused rather than answered. The launcher never composes it
/// (`build_winfsp_overlay_device_map` in `crates/ah-cli/src/sandbox.rs`
/// redirects the workspace's drive to the branch root itself).
#[cfg(target_os = "windows")]
fn other_drive_root(workspace_drive_root: &Path, letter: char) -> Option<PathBuf> {
    use std::path::Prefix;
    if !letter.is_ascii_alphabetic() {
        return None;
    }
    let letter = letter.to_ascii_uppercase();
    let workspace_letter = match workspace_drive_root.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(l) | Prefix::VerbatimDisk(l) => Some(char::from(l).to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    };
    if workspace_letter == Some(letter) {
        return None;
    }
    Some(PathBuf::from(format!(r"{letter}:\")))
}

/// Copy a host object's self-relative security descriptor into
/// `buffer`, returning its size in bytes (0 when it cannot be read).
///
/// `buffer = None` is the size query WinFsp issues before it allocates.
/// A "buffer too small" failure still fills the required size, and
/// reporting it is how WinFsp learns to come back with a larger buffer.
/// Any other failure (the host object vanished, the caller lacks
/// `READ_CONTROL`) reports 0 — "no descriptor" — rather than failing the
/// query: a missing owner degrades one consumer, an error breaks every
/// open of the object.
///
/// OWNER + GROUP + DACL only. Retrieving a SACL needs `SE_SECURITY_NAME`,
/// which a sandbox host must not require.
/// <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getfilesecurityw>
#[cfg(target_os = "windows")]
fn read_host_security_descriptor(host_path: &Path, buffer: Option<&mut [c_void]>) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetFileSecurityW,
        OWNER_SECURITY_INFORMATION,
    };
    const REQUESTED: u32 =
        OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

    let wide: Vec<u16> = host_path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut needed: u32 = 0;
    let (out, capacity) = match buffer {
        None => (std::ptr::null_mut(), 0u32),
        Some(buf) => (buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32),
    };
    // SAFETY: `wide` is NUL-terminated and outlives the call; `out` is
    // either null with a zero capacity or a live slice of exactly
    // `capacity` bytes; `needed` is a live out-parameter.
    unsafe { GetFileSecurityW(wide.as_ptr(), REQUESTED, out, capacity, &mut needed) };
    needed as u64
}

/// Whether a path reached through the redirected drive as a
/// [`ResolvedPath::BranchPassthrough`] may be **written**, given its
/// [`PathCategory`].
///
/// Exhaustive on purpose — a new `PathCategory` must not default to
/// writable through this door.
///
/// * [`PathCategory::WritableCarveout`] — spec §5.2 row 4, the only
///   class an operator can opt a host path into with `--mount-rw`:
///   "Writes go directly to host filesystem, no overlay" and survive
///   teardown.
/// * [`PathCategory::ReadOnlyPassthrough`] — row 3: reads only.
/// * [`PathCategory::Blacklisted`] — row 5: denied for reads too.
/// * [`PathCategory::OverlayBackedCache`] — row 2: writes must copy-up
///   into the **session upper** and be discarded at teardown, which this
///   host-passthrough door cannot do. Denying here is correct: the
///   interpose shim routes `--overlay` paths through the AgentHarborFS
///   daemon (`OVERLAY_ROOTS` in
///   `crates/agentharborfs-interpose-shim/src/windows/mod.rs`), so a
///   correctly-hooked overlay write never arrives as a passthrough write.
///   Allowing it here would mutate the host cache — exactly what row 2
///   forbids.
/// * [`PathCategory::Workspace`] — row 1: overlay semantics, served as
///   `BranchPath`, never as passthrough. Denying is the fail-closed
///   answer if the classifier and the resolver ever disagree.
#[cfg(target_os = "windows")]
fn passthrough_write_allowed(category: PathCategory) -> bool {
    match category {
        PathCategory::WritableCarveout => true,
        PathCategory::ReadOnlyPassthrough
        | PathCategory::Blacklisted
        | PathCategory::OverlayBackedCache
        | PathCategory::Workspace => false,
    }
}

/// The `FILE_ATTRIBUTE_*` bits a file system lets a caller set
/// (`FILE_ATTRIBUTE_VALID_SET_FLAGS`, `ntifs.h`): read-only, hidden, system,
/// archive, normal, temporary, offline and not-content-indexed. The others
/// (directory, reparse point, compressed, sparse, encrypted, …) describe how
/// an object is stored and are never taken from an open's attributes.
#[cfg(target_os = "windows")]
const FILE_ATTRIBUTE_VALID_SET_FLAGS: u32 = 0x0000_31a7;

/// The attributes a file is left with when an open with `requested`
/// attributes overwrites it while it has `current` ones — WinFsp's
/// `Overwrite` contract (`replace` is its `ReplaceFileAttributes`, set for
/// `FILE_SUPERSEDE`; `FILE_OVERWRITE` and `FILE_OVERWRITE_IF`, which
/// `CreateFileW`'s `TRUNCATE_EXISTING` and `CREATE_ALWAYS` are, merge):
/// <https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>.
///
/// Only the settable bits take part. `FILE_ATTRIBUTE_ARCHIVE` is always set —
/// the overwrite modified the file, and NTFS and FAT set it then (as WinFsp's
/// `memfs` does) — so the result is never 0 and never needs
/// `FILE_ATTRIBUTE_NORMAL`, which is only valid alone.
#[cfg(target_os = "windows")]
fn overwritten_attributes(current: u32, requested: u32, replace: bool) -> u32 {
    let settable = FILE_ATTRIBUTE_VALID_SET_FLAGS & !FILE_ATTRIBUTE_NORMAL;
    let requested = requested & settable;
    let kept = if replace { 0 } else { current & settable };
    kept | requested | FILE_ATTRIBUTE_ARCHIVE
}

/// Whether an open that overwrites a file with `current` attributes must be
/// refused because it asked for `requested` ones: a hidden or system file is
/// replaced only by an open that names those attributes too. `CreateFileW`
/// documents it for `CREATE_ALWAYS` ("fails … if the file exists and has the
/// `FILE_ATTRIBUTE_HIDDEN` or `FILE_ATTRIBUTE_SYSTEM` attribute. To avoid the
/// error, specify the same attributes as the existing file",
/// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>),
/// and the file system enforces it for every overwriting disposition, which
/// is why the adapter must: WinFsp's own check sees the attributes
/// `GetSecurityByName` reported, and a passthrough object reports its
/// class's attributes, not the host's.
#[cfg(target_os = "windows")]
fn overwrite_hides_attributes(current: u32, requested: u32) -> bool {
    let guarded = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
    current & guarded & !requested != 0
}

/// Overwrite the host file `file` (open with write access) as WinFsp's
/// `Overwrite` asks: refuse it as [`overwrite_hides_attributes`] says, else
/// truncate it to nothing and give it the attributes
/// [`overwritten_attributes`] computes. Its identity is untouched — it is
/// the same host file, emptied (NTFS's own overwrite keeps the file record
/// too).
///
/// The times are left to the file system: the truncation updates the last
/// write and change times, and `FILE_BASIC_INFO` times of 0 mean "unchanged"
/// (<https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_basic_info>).
#[cfg(target_os = "windows")]
fn overwrite_host_file(file: &std::fs::File, requested: u32, replace: bool) -> WinFspResult<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx, SetFileInformationByHandle,
    };
    let handle = file.as_raw_handle();
    let size = std::mem::size_of::<FILE_BASIC_INFO>() as u32;
    // SAFETY: plain-data structure, filled by the call below.
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is the live handle `file` owns; `basic` is writable
    // for `size` bytes.
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            size,
        )
    } == 0
    {
        return Err(AgentHarborFsWinFsp::host_io_error(
            &std::io::Error::last_os_error(),
        ));
    }
    let current = basic.FileAttributes;
    if overwrite_hides_attributes(current, requested) {
        return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
    }
    file.set_len(0).map_err(|e| AgentHarborFsWinFsp::host_io_error(&e))?;
    let attributes = overwritten_attributes(current, requested, replace);
    if attributes != (current & FILE_ATTRIBUTE_VALID_SET_FLAGS) {
        let update = FILE_BASIC_INFO {
            FileAttributes: attributes,
            ..
            // SAFETY: plain data; zero times leave every time unchanged.
            unsafe { std::mem::zeroed() }
        };
        // SAFETY: as above; `update` is readable for `size` bytes.
        if unsafe {
            SetFileInformationByHandle(
                handle,
                FileBasicInfo,
                (&update as *const FILE_BASIC_INFO).cast(),
                size,
            )
        } == 0
        {
            return Err(AgentHarborFsWinFsp::host_io_error(
                &std::io::Error::last_os_error(),
            ));
        }
    }
    Ok(())
}

/// Set the times and attributes of the host object at `host` as WinFsp's
/// `SetBasicInfo` asks: `attributes` as given (`INVALID_FILE_ATTRIBUTES`
/// leaves them as they are; 0 or `FILE_ATTRIBUTE_NORMAL` clears them), each
/// time of `times` (creation, last access, last write, change) that is not
/// 0 (<https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>).
/// One `SetFileInformationByHandle(FileBasicInfo)` on a handle opened for
/// `FILE_WRITE_ATTRIBUTES` only — which a read-only file grants, so its
/// read-only attribute can be cleared — where `FILE_BASIC_INFO`'s zero
/// times and attributes mean "unchanged" as WinFsp's do
/// (<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_basic_info>).
/// A link is changed itself, as it was opened. NTFS decides what may be
/// set, and its error is the caller's.
#[cfg(target_os = "windows")]
fn set_host_basic_info(host: &Path, attributes: u32, times: [u64; 4]) -> WinFspResult<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
        INVALID_FILE_ATTRIBUTES, SetFileInformationByHandle,
    };
    // WinFsp's "unchanged" is `INVALID_FILE_ATTRIBUTES`, and it hands a
    // caller's `FILE_ATTRIBUTE_NORMAL` ("none") over as 0; `FILE_BASIC_INFO`'s
    // "unchanged" is 0, and its "none" `FILE_ATTRIBUTE_NORMAL`.
    let attributes = if attributes == INVALID_FILE_ATTRIBUTES {
        0
    } else {
        match attributes & FILE_ATTRIBUTE_VALID_SET_FLAGS & !FILE_ATTRIBUTE_NORMAL {
            0 => FILE_ATTRIBUTE_NORMAL,
            set => set,
        }
    };
    let [creation, access, write, change] = times;
    if attributes == 0 && times == [0; 4] {
        return Ok(());
    }
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(host)
        .map_err(|e| AgentHarborFsWinFsp::host_io_error(&e))?;
    let update = FILE_BASIC_INFO {
        CreationTime: creation as i64,
        LastAccessTime: access as i64,
        LastWriteTime: write as i64,
        ChangeTime: change as i64,
        FileAttributes: attributes,
    };
    // SAFETY: `file` owns a live handle; `update` is readable for its size.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&update as *const FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(AgentHarborFsWinFsp::host_io_error(
            &std::io::Error::last_os_error(),
        ));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn resolve_winfsp_path(
    path: &Path,
    branch_prefix_lookup: impl Fn(BranchId) -> Vec<String>,
) -> ResolvedPath {
    let components: Vec<_> = path.components().collect();

    if components.is_empty()
        || (components.len() == 1
            && (components[0] == Component::RootDir
                || matches!(components[0], Component::Prefix(_))))
    {
        return ResolvedPath::Root;
    }

    let start = if matches!(
        components.first(),
        Some(Component::RootDir) | Some(Component::Prefix(_))
    ) {
        1
    } else {
        0
    };

    if start >= components.len() {
        return ResolvedPath::Root;
    }

    let first = match components[start] {
        Component::Normal(s) => s,
        _ => return ResolvedPath::NotFound,
    };

    if first == "branches" {
        if components.len() == start + 1 {
            return ResolvedPath::BranchesContainer;
        }

        let branch_str = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        let branch_str = match branch_str.to_str() {
            Some(s) => s,
            None => return ResolvedPath::NotFound,
        };

        // `<id>@<L>`: the branch's view of drive `<L>:`, another drive than
        // its workspace's. The whole view is passthrough — its root is the
        // drive root — so it has no ghost chain and no overlay; whether the
        // branch may have such a view at all is decided where the drive
        // root is derived (`AgentHarborFsWinFsp::passthrough_drive_root`).
        if let Some((id_str, letter)) =
            agentharborfs_core::config::parse_other_drive_view_name(branch_str)
        {
            let Ok(branch_id) = id_str.parse::<BranchId>() else {
                return ResolvedPath::NotFound;
            };
            let mut rel = PathBuf::from("/");
            for component in &components[(start + 2)..] {
                match component {
                    Component::Normal(s) => rel.push(s),
                    _ => return ResolvedPath::NotFound,
                }
            }
            return ResolvedPath::BranchPassthrough(
                branch_id,
                PassthroughPath {
                    drive: PassthroughDrive::Other(letter),
                    rel,
                },
            );
        }

        let branch_id = match branch_str.parse::<BranchId>() {
            Ok(id) => id,
            Err(_) => return ResolvedPath::NotFound,
        };

        if components.len() == start + 2 {
            return ResolvedPath::BranchRoot(branch_id);
        }

        // Collect the under-branch components into &str for the prefix walk.
        let rest_components = &components[(start + 2)..];

        // Look up this branch's workspace prefix.
        let prefix_owned: Vec<String> = branch_prefix_lookup(branch_id);
        let workspace_prefix_components: Vec<&str> =
            prefix_owned.iter().map(|s| s.as_str()).collect();

        // No workspace prefix configured — preserve legacy mapping.
        if workspace_prefix_components.is_empty() {
            let mut branch_path = PathBuf::from("/");
            for component in rest_components {
                if let Component::Normal(s) = component {
                    branch_path.push(s);
                } else {
                    return ResolvedPath::NotFound;
                }
            }
            return ResolvedPath::BranchPath(branch_id, branch_path);
        }

        // Helper: the drive-relative path formed by every component
        // under `\branches\<id>\`.  This is what the sandboxed process
        // originally named on the redirected drive, minus the letter.
        let drive_relative = || -> Option<PathBuf> {
            let mut p = PathBuf::from("/");
            for component in rest_components {
                match component {
                    Component::Normal(s) => p.push(s),
                    _ => return None,
                }
            }
            Some(p)
        };

        // Walk rest against the workspace prefix.
        let prefix_len = workspace_prefix_components.len();
        let rest_len = rest_components.len();

        // Validate every rest component is a Normal segment up to
        // min(rest_len, prefix_len) and matches case-insensitively.
        let compare_len = rest_len.min(prefix_len);
        for i in 0..compare_len {
            let seg = match rest_components[i] {
                Component::Normal(s) => match s.to_str() {
                    Some(s) => s,
                    None => return ResolvedPath::NotFound,
                },
                _ => return ResolvedPath::NotFound,
            };
            if !seg.eq_ignore_ascii_case(workspace_prefix_components[i]) {
                // Off the workspace prefix chain: this is some OTHER
                // location on the drive the sandbox redirected — the
                // toolchain, a sibling checkout, a package cache.
                // Spec §5.2 row 3 (Read-only passthrough): resolve it
                // to the real host object, read-only.  Returning
                // `NotFound` here (the previous behavior) made the
                // whole drive disappear except the workspace, which is
                // why a genuinely-live device map could not be shipped.
                return match drive_relative() {
                    Some(rel) => ResolvedPath::BranchPassthrough(
                        branch_id,
                        PassthroughPath::on_workspace_drive(rel),
                    ),
                    None => ResolvedPath::NotFound,
                };
            }
        }

        if rest_len < prefix_len {
            // All matched so far, still inside the ghost chain.
            return ResolvedPath::BranchPrefixGhost(branch_id, rest_len);
        }

        if rest_len == prefix_len {
            // Exactly the workspace root inside the branch.
            return ResolvedPath::BranchPath(branch_id, PathBuf::from("/"));
        }

        // rest_len > prefix_len — append the trailing components after
        // the prefix to "/".
        let mut branch_path = PathBuf::from("/");
        for component in &rest_components[prefix_len..] {
            if let Component::Normal(s) = component {
                branch_path.push(s);
            } else {
                return ResolvedPath::NotFound;
            }
        }
        return ResolvedPath::BranchPath(branch_id, branch_path);
    }

    if first == ".agentharborfs" {
        if components.len() == start + 1 {
            return ResolvedPath::ControlDir;
        }

        let second = match components[start + 1] {
            Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        if second == "control" && components.len() == start + 2 {
            return ResolvedPath::ControlFile;
        }

        return ResolvedPath::NotFound;
    }

    // Paths outside branches/ and .agentharborfs/ live in the default workspace.
    let mut ws_path = PathBuf::from("/");
    for component in &components[start..] {
        if let Component::Normal(s) = component {
            ws_path.push(s);
        } else {
            return ResolvedPath::NotFound;
        }
    }
    ResolvedPath::WorkspacePath(ws_path)
}

#[cfg(target_os = "windows")]
impl AgentHarborFsWinFsp {
    fn new(core: Arc<FsCore>) -> Self {
        Self {
            core,
            volume_label: Mutex::new("AgentHarborFS".to_string()),
            instance_nonce: Vec::new(),
            speller: ClassificationSpeller::default(),
        }
    }

    /// Set the instance nonce the `HostIdentity` control request returns.
    fn with_instance_nonce(mut self, nonce: Option<&str>) -> Self {
        self.instance_nonce = nonce.map(|n| n.as_bytes().to_vec()).unwrap_or_default();
        self
    }

    /// The § 5.2 class of the host path `path` under `branch_id`'s policy —
    /// **the only way this adapter classifies**, so every enforcement point
    /// (`deny_if_blacklisted`, `deny_if_readonly_write`,
    /// `passthrough_is_writable_carveout`) sees 8.3 short spellings resolved
    /// the same way the interpose shim resolves them.  See
    /// [`ClassificationSpeller`] for why the adapter cannot rely on the shim
    /// having done it.
    fn classify_for_branch(&self, branch_id: BranchId, path: &Path) -> PathCategory {
        self.classify_for_branch_with(
            branch_id,
            path,
            &ah_win_short_names::win32::DirectHostOracle,
        )
    }

    /// [`Self::classify_for_branch`] with the oracle injected, for tests.
    fn classify_for_branch_with(
        &self,
        branch_id: BranchId,
        path: &Path,
        oracle: &dyn NameOracle,
    ) -> PathCategory {
        let config = self.core.config();
        let branch_policy = self.core.branch_path_policy(branch_id);
        let policy = branch_policy.as_ref().unwrap_or(&config.overlay.path_policy);
        let spelled =
            self.speller.spell(policy, config.overlay.lower_root.as_deref(), path, oracle);
        let lexical = self.core.classify_path_for_branch(branch_id, &spelled);
        // Defence in depth for § 5.11 "junctions / mount points / directory
        // symlinks onto the workspace volume".  The `FsCore` classifier is
        // lexical, so a reparse point the kernel follows — a junction / mount
        // point / directory symlink whose target is inside the workspace or a
        // blacklisted directory — is classified by its lexical spelling, not
        // by what an access actually reaches.  The adapter runs on the host,
        // so it can resolve the reparse points (`std::fs::canonicalize`) and
        // reclassify by the resolved target.  Only a lexically "outside" class
        // can hide a reparse point that upgrades to a stricter class, so the
        // extra host lookup is confined to those — the shim is the first line
        // (it refuses *creating* such a reparse point from inside the sandbox);
        // this catches whatever still reaches the volume (host-placed reparse
        // points, or a future hook gap).  Mirrors the 8.3 short-name half
        // (`short_spellings_of_blacklisted_paths_are_denied_without_the_shim`,
        // commit 0b86e605f).
        //
        // Only the links IN the path are followed, not a link at its final
        // component (Windows-Sandbox-Transparency M4): with reparse points
        // enabled on the volume, every operation that reaches the adapter
        // with a link as its final component is an operation on the link
        // itself — its attributes, its reparse data, deleting or renaming it
        // — because an open that follows the link is answered with
        // `STATUS_REPARSE` and comes back under the target's own name, which
        // is classified then.  Classifying the link by its target here would
        // deny reading the attributes of a carve-out junction that points
        // into the blacklist, which NTFS allows.
        if matches!(
            lexical,
            PathCategory::ReadOnlyPassthrough | PathCategory::WritableCarveout
        ) {
            if let Some(resolved) = resolve_link_location(&spelled) {
                if resolved != spelled {
                    let resolved_category =
                        self.core.classify_path_for_branch(branch_id, &resolved);
                    if matches!(
                        resolved_category,
                        PathCategory::Blacklisted | PathCategory::Workspace
                    ) {
                        return resolved_category;
                    }
                }
            }
        }
        lexical
    }

    /// [`Self::classify_for_branch`] for the branch `pid` is bound to — the
    /// same branch `FsCore::classify_path_for_pid` would use.
    fn classify_for_pid(&self, pid: &PID, path: &Path) -> PathCategory {
        self.classify_for_branch(self.core.branch_for_pid(pid), path)
    }

    /// Components of the workspace prefix recorded for `branch_id`, or
    /// the empty vector when the branch has no prefix (legacy "workspace
    /// at branch root" layout).  See `Branch::workspace_prefix` in
    /// `agentharborfs-core`.
    fn branch_prefix_components(&self, branch_id: BranchId) -> Vec<String> {
        let Some(prefix) = self.core.branch_workspace_prefix(branch_id) else {
            return Vec::new();
        };
        let trimmed = prefix.trim_start_matches('/');
        if trimmed.is_empty() {
            Vec::new()
        } else {
            trimmed.split('/').map(|s| s.to_string()).collect()
        }
    }

    /// The **drive root** of the volume this branch's workspace lives
    /// on (e.g. `D:\` for a workspace at `D:\ah\dev\agent-harbor`).
    ///
    /// Derivation: the branch's `workspace_prefix` is by construction the
    /// drive-relative POSIX path of that branch's workspace root (see
    /// `agentharborfs_core::config::workspace_prefix_for_path` and
    /// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
    /// § "Drive-Shaped Branch Layout").  Stripping the prefix's
    /// components off the tail of the workspace root therefore yields
    /// exactly the drive root — and the componentwise, case-insensitive
    /// check makes the derivation fail closed (returning `None`, i.e. no
    /// passthrough) if the two ever disagree.
    ///
    /// Two sources are consulted, in this order:
    ///
    /// 1. **The branch's own** `PathPolicyConfig::workspace_roots` (spec
    ///    §5.2 row 1) — authoritative, because one host process serves
    ///    branches for many different workspaces and this is the only
    ///    per-branch record of the workspace's absolute host path.
    /// 2. The host's process-wide `overlay.lower_root` — the legacy
    ///    single-workspace case (a host started with `--workspace-root`
    ///    equal to the branch's workspace, and any branch created without
    ///    a per-branch policy, e.g. by `ah agent fs branch create`).
    ///
    /// Consulting (1) first is what makes the read-only passthrough
    /// contract hold for EVERY branch instead of only the one whose
    /// workspace matches the host's startup `--workspace-root`.  See
    /// [`drive_root_from_workspace_roots`] for the failure mode that
    /// ordering fixes.
    fn branch_drive_root(&self, branch_id: BranchId) -> Option<PathBuf> {
        let prefix = self.branch_prefix_components(branch_id);
        if let Some(policy) = self.core.branch_path_policy(branch_id) {
            if let Some(root) = drive_root_from_workspace_roots(&policy.workspace_roots, &prefix) {
                return Some(root);
            }
        }
        let lower_root = self.core.config().overlay.lower_root.clone()?;
        drive_root_from_lower_root(&lower_root, &prefix)
    }

    /// The host root of the drive a [`ResolvedPath::BranchPassthrough`]
    /// path is on, or `None` — no passthrough at all — when the branch may
    /// not see that drive.
    ///
    /// * [`PassthroughDrive::Workspace`] — [`Self::branch_drive_root`].
    /// * [`PassthroughDrive::Other`] — see [`other_drive_root`]. The branch
    ///   must itself be drive-shaped (a sandbox branch whose workspace's
    ///   drive root is known) — the same fail-closed condition the
    ///   workspace's drive has — so a made-up `<id>@<L>` of a branch that
    ///   does not exist resolves to nothing.
    fn passthrough_drive_root(
        &self,
        branch_id: BranchId,
        drive: PassthroughDrive,
    ) -> Option<PathBuf> {
        let workspace_drive_root = self.branch_drive_root(branch_id)?;
        match drive {
            PassthroughDrive::Workspace => Some(workspace_drive_root),
            PassthroughDrive::Other(letter) => other_drive_root(&workspace_drive_root, letter),
        }
    }

    /// Absolute host path for a [`ResolvedPath::BranchPassthrough`]
    /// target, or `None` when the drive root cannot be derived.
    ///
    /// `path.rel` is the drive-relative path (`/blocksense-dev-deps/gcc.exe`).
    fn passthrough_host_path(
        &self,
        branch_id: BranchId,
        path: &PassthroughPath,
    ) -> Option<PathBuf> {
        join_drive_relative(
            &self.passthrough_drive_root(branch_id, path.drive)?,
            &path.rel,
        )
    }

    /// Whether a passthrough target may be **written**.
    ///
    /// True only for [`PathCategory::WritableCarveout`] — spec §5.2 row 4,
    /// "Persistent carve-out (opt-in) … Direct host R/W", the class an
    /// operator opts into with `ah sandbox --mount-rw <path>`
    /// (`ah_sandbox::PathPolicyBuilder::carveout` →
    /// [`agentharborfs_core::PathPolicyConfig::writable_carveouts`]).
    ///
    /// Everything else on the redirected drive is row 3, read-only
    /// passthrough, and fails closed here: an undrivable drive root, a
    /// branch with no policy, or a zero-config mount all classify away
    /// from `WritableCarveout` and therefore deny.
    ///
    /// # Why this is not simply "deny every passthrough write"
    ///
    /// It used to be, and that silently broke row 4 whenever the carve-out
    /// sat on the workspace's own drive letter. The per-process device map
    /// is drive-letter granular — it cannot redirect the workspace subtree
    /// alone — so a `--mount-rw` target on that drive arrives here as a
    /// passthrough path, and an unconditional deny turns the *opt-in
    /// writable* class into a read-only one. The contract it violates is
    /// explicit: writes "go directly to host filesystem, no overlay" and
    /// "survive past sandbox teardown"
    /// (`PathPolicyConfig::writable_carveouts`, and
    /// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2).
    ///
    /// This was latent until the device map reached descendants
    /// (`9d5735213`): before that a carve-out write issued by anything
    /// other than the directly launched child resolved the drive letter to
    /// the host volume and never reached this adapter.
    fn passthrough_is_writable_carveout(&self, branch_id: BranchId, rel: &PassthroughPath) -> bool {
        match self.passthrough_host_path(branch_id, rel) {
            Some(host) => passthrough_write_allowed(self.classify_for_branch(branch_id, &host)),
            None => false,
        }
    }

    /// The absolute host path of this branch's **workspace root** — the
    /// directory whose drive-relative form is the branch's
    /// `workspace_prefix` (e.g. `D:\ah\dev\agent-harbor` for prefix
    /// `/ah/dev/agent-harbor`).
    ///
    /// `None` when the branch has no drive shape (empty prefix) or its
    /// drive root cannot be derived — the same fail-closed condition as
    /// [`AgentHarborFsWinFsp::branch_drive_root`].
    fn branch_workspace_root(&self, branch_id: BranchId) -> Option<PathBuf> {
        let prefix = self.branch_prefix_components(branch_id);
        let mut root = self.branch_drive_root(branch_id)?;
        for component in &prefix {
            root.push(component);
        }
        Some(root)
    }

    /// The logical **host** path a branch-relative path corresponds to,
    /// for feeding the lexical `classify_path` family.
    ///
    /// `branch_relative` is rooted at the branch's workspace (`/Cargo.toml`
    /// means `<workspace>\Cargo.toml`), so the correct logical path is
    /// that path joined onto the branch's own workspace root.  Getting
    /// this right matters as soon as a branch carries a
    /// `PathPolicyConfig`: the policy's `workspace_roots` hold absolute
    /// host paths, so a logical path built from a *guessed* drive root
    /// would not be under any workspace root and every in-workspace write
    /// would classify as `ReadOnlyPassthrough` and be denied.
    ///
    /// Falls back to [`AgentHarborFsWinFsp::reconstruct_logical_path`] when the
    /// branch has no derivable workspace root, or when the join is refused
    /// (a `..` segment) — both fail closed, i.e. towards a path that does
    /// not match any workspace root rather than towards one that does.
    fn branch_logical_path(&self, branch_id: BranchId, branch_relative: &Path) -> PathBuf {
        self.branch_workspace_root(branch_id)
            .and_then(|ws| join_drive_relative(&ws, branch_relative))
            .unwrap_or_else(|| Self::reconstruct_logical_path(branch_relative))
    }

    /// The host object at `host`, not followed, read from one handle
    /// ([`win_host_object::query`]: its times, attributes, size and file
    /// index), and its link tag (`0` unless it is a symbolic link or mount
    /// point — see [`reparse::link_tag_of`]).
    fn host_object(host: &Path) -> std::io::Result<(HostObject, u32)> {
        let object = win_host_object::query(host)?;
        let tag = reparse::link_tag_of(object.attributes, object.reparse_tag);
        Ok((object, tag))
    }

    /// [`Self::host_object`] read from the adapter's own handle on it, which
    /// answers while a delete is pending on the object and its name cannot be
    /// opened.
    fn host_object_of_handle(file: &std::fs::File) -> std::io::Result<(HostObject, u32)> {
        use std::os::windows::io::AsHandle;
        let object = win_host_object::query_handle(file.as_handle())?;
        let tag = reparse::link_tag_of(object.attributes, object.reparse_tag);
        Ok((object, tag))
    }

    /// Is the host object `meta` describes a directory — a directory link
    /// included?
    fn host_is_dir(meta: &HostObject) -> bool {
        meta.is_dir()
    }

    /// Attributes for a real host object, in WinFsp's `FileInfo` shape; a
    /// link (`reparse_tag != 0`) is reported as NTFS reports it, size 0.
    /// Its times and file index are the host's own: the redirected drive
    /// reports the host volume's serial number, so the pair (serial, index)
    /// that programs compare to tell files apart is the host's
    /// (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity").
    fn passthrough_file_info(meta: &HostObject, reparse_tag: u32) -> FileInfo {
        // SAFETY: `FileInfo` is plain data; every field is set or zero.
        let mut info: FileInfo = unsafe { std::mem::zeroed() };
        let is_dir = Self::host_is_dir(meta);
        info.file_attributes = host_object_attributes(meta.attributes, is_dir, reparse_tag);
        info.reparse_tag = reparse_tag;
        let size = if is_dir || reparse_tag != 0 {
            0
        } else {
            meta.size
        };
        info.file_size = size;
        info.allocation_size = size;
        info.creation_time = meta.creation_time;
        info.last_access_time = meta.last_access_time;
        info.last_write_time = meta.last_write_time;
        info.change_time = meta.change_time;
        info.index_number = meta.file_index;
        info
    }

    /// A host I/O failure as WinFsp reports it: its Win32 code mapped to the
    /// NTSTATUS NTFS would return (`FspNtStatusFromWin32`), so the caller sees
    /// the file system's own error for, e.g., a reparse-point request NTFS
    /// refuses.
    fn host_io_error(err: &std::io::Error) -> FspError {
        match err.raw_os_error() {
            Some(code) => FspError::WIN32(code as u32),
            None => Self::passthrough_io_error(err),
        }
    }

    /// `FileInfo` for a branch object, a link node reported as the link —
    /// `FILE_ATTRIBUTE_REPARSE_POINT`, its tag, size 0 — as NTFS reports one
    /// (Windows-Sandbox-Transparency M4).
    fn branch_file_info(
        &self,
        branch_id: BranchId,
        pid: &PID,
        branch_path: &Path,
        attrs: &agentharborfs_core::Attributes,
    ) -> FileInfo {
        let mut info = self.convert_file_info(attrs);
        if attrs.is_symlink {
            if let Ok((_, kind)) = self.core.link_query_in_branch(branch_id, pid, branch_path) {
                let tag = kind.reparse_tag();
                info.file_attributes = object_attributes(kind.is_directory(), tag);
                info.reparse_tag = tag;
                info.file_size = 0;
                info.allocation_size = 0;
            }
        }
        info
    }

    /// Does the path `resolved` names pass THROUGH a link — a link node of the
    /// branch, or a host symbolic link / mount point, at any component but the
    /// last?  `get_security_by_name` then answers `STATUS_REPARSE` so WinFsp
    /// resolves it.  Virtual containers and ghost directories hold no links.
    fn path_crosses_link(&self, resolved: &ResolvedPath) -> bool {
        match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                self.core.branch_path_crosses_link(*branch_id, branch_path)
            }
            ResolvedPath::BranchPassthrough(branch_id, path) => self
                .passthrough_drive_root(*branch_id, path.drive)
                .is_some_and(|root| reparse::path_crosses_host_link(&root, &path.rel)),
            _ => false,
        }
    }

    /// The reparse data (`REPARSE_DATA_BUFFER`) of the link `resolved` names
    /// — not followed — or `None` when it names no link: a link node of the
    /// branch, formatted as the shim formats it
    /// (`agentharborfs_proto::reparse::reparse_data_buffer`), or a host link's
    /// own data, passed through unchanged.
    fn link_reparse_data(&self, resolved: &ResolvedPath) -> WinFspResult<Option<Vec<u8>>> {
        match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                match self.core.link_query_in_branch(*branch_id, &pid, branch_path) {
                    Ok((target, kind)) => Ok(reparse_data_buffer(kind.wire_code(), &target)),
                    Err(FsError::InvalidArgument) => Ok(None),
                    Err(err) => Err(Self::map_fs_error(err)),
                }
            }
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                let host = self
                    .passthrough_host_path(*branch_id, rel)
                    .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                reparse::host_link_reparse_data(&host).map_err(|e| Self::host_io_error(&e))
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::BranchPrefixGhost(_, _)
            | ResolvedPath::ControlDir
            | ResolvedPath::ControlFile
            | ResolvedPath::WorkspacePath(_) => Ok(None),
        }
    }

    /// `GetReparsePoint` / `GetReparsePointByName` for the object `resolved`
    /// names: its reparse data copied into `buffer`, or
    /// `STATUS_NOT_A_REPARSE_POINT`.  A link in a blacklisted location is
    /// denied like any other access to it (§ 5.2 row 5); where the link
    /// points is not consulted — reading a link is not following it.
    fn reparse_point_into(&self, resolved: &ResolvedPath, buffer: &mut [u8]) -> WinFspResult<u64> {
        self.deny_if_blacklisted(resolved)?;
        let data = self
            .link_reparse_data(resolved)?
            .ok_or(FspError::NTSTATUS(STATUS_NOT_A_REPARSE_POINT))?;
        let out = buffer
            .get_mut(..data.len())
            .ok_or(FspError::NTSTATUS(STATUS_BUFFER_TOO_SMALL))?;
        out.copy_from_slice(&data);
        Ok(data.len() as u64)
    }

    /// The `ResolvedPath` a handle's (or callback's) virtual path names.
    /// Remove the object of `context` — a branch or workspace object — by
    /// `name`, the name WinFsp reports it by at the cleanup that carries its
    /// delete (`FspCleanupDelete`).
    ///
    /// WinFsp's contract is that the delete is made there
    /// (<https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>,
    /// `Cleanup`: "Deletion should happen during Cleanup with the
    /// FspCleanupDelete flag set"), and with POSIX semantics that cleanup is
    /// the deleting open's own while other opens hold the object, whose name
    /// must be gone when the program's `CloseHandle` returns. Until
    /// 2026-10-09 the adapter made it at that open's `Close`, which WinFsp
    /// sends once the last reference to the file object goes — later, and
    /// by the name the open was made by, which another open may have renamed
    /// since. The opens that still hold the object keep it: the core keeps a
    /// removed object's node for the handles that hold it.
    fn remove_at_cleanup(&self, context: &FileContext, name: &str) {
        match self.resolve_context_path(name) {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                // Deleting a link removes the link, never its target; a link
                // node is no directory node even when it is a directory link.
                let is_link = self.core.link_query_in_branch(branch_id, &pid, &branch_path).is_ok();
                let result = if context.is_dir && !is_link {
                    self.core.rmdir_in_branch(branch_id, &pid, &branch_path)
                } else {
                    self.core.unlink_in_branch(branch_id, &pid, &branch_path)
                };
                if let Err(err) = result {
                    error!(?err, "delete-on-close failed");
                }
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let result = if context.is_dir {
                    self.core.rmdir(&pid, &ws_path)
                } else {
                    self.core.unlink(&pid, &ws_path)
                };
                if let Err(err) = result {
                    error!(?err, "delete-on-close failed");
                }
            }
            // Ghost dirs, branch container, root, control dir: no
            // backing entry to delete.
            _ => {}
        }
    }

    /// The core handle an open of a branch object holds its object by —
    /// `None` for a link node opened as itself and every open with no core
    /// handle.
    ///
    /// What a program does through an open acts on the object it opened,
    /// wherever that object is named now and whether or not it still has a
    /// name: on NTFS an open whose object another open renamed, removed with
    /// POSIX semantics, or replaced by renaming another file onto its name
    /// with POSIX semantics, goes on reading, writing and querying that
    /// object until it is closed
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>).
    /// The core keeps the object's node for the handles that hold it, so the
    /// adapter asks for it by this handle (`FsCore::getattr_by_handle`,
    /// `set_times_by_handle`, `handle_path_in_branch`) instead of looking up
    /// the name the open was made by again, which until 2026-10-09 failed
    /// for an object that had lost its name and answered for whatever had
    /// taken it.
    fn branch_open(context: &FileContext) -> Option<HandleId> {
        context.handle_id.filter(|_| !context.link_node)
    }

    fn resolve_context_path(&self, context_path: &str) -> ResolvedPath {
        let virtual_path = PathBuf::from(if context_path.starts_with('\\') {
            context_path.to_string()
        } else {
            format!("\\{}", context_path)
        });
        resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id))
    }

    /// Turn a byte count into the return value WinFsp's `Read` operation
    /// expects.
    ///
    /// **A zero-byte read MUST be reported as `STATUS_END_OF_FILE`, not as
    /// success with `BytesTransferred = 0`.**  That is the contract every
    /// WinFsp reference implementation follows: `memfs`'s `Read` returns
    /// `STATUS_END_OF_FILE` up front when the offset is at or past the
    /// file size, before it copies anything —
    /// <https://github.com/winfsp/winfsp/blob/master/tst/memfs/memfs.cpp>
    /// (`Read`), against the interface declared in
    /// <https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>
    /// (`FSP_FILE_SYSTEM_INTERFACE::Read`).
    ///
    /// Returning `Ok(0)` instead makes the caller retry the identical
    /// request forever: the FSD reports a successful transfer of nothing,
    /// so the requester's "read until I have my bytes" loop makes no
    /// progress and never sees EOF.  That is not a theoretical concern —
    /// it is the observed failure mode.  MSYS2's runtime reads
    /// `<git>\etc\nsswitch.conf` (211 bytes) with a 32 KiB request; the
    /// follow-up request at `offset = 211` returned `Ok(0)` and every
    /// sandboxed `bash` then span at 100 % CPU inside the loader,
    /// deadlocking the whole `sandbox_workspace_agentharborfs_windows` suite
    /// (nextest reported 360 s timeouts) once the read-only passthrough
    /// made those host files reachable through the redirected drive at
    /// all.
    ///
    /// The `expected == 0` guard keeps a genuine zero-length request
    /// (WinFsp can issue one) a success rather than an EOF error.
    fn read_result(transferred: usize, expected: usize) -> WinFspResult<u32> {
        if transferred == 0 && expected != 0 {
            return Err(FspError::NTSTATUS(STATUS_END_OF_FILE));
        }
        Ok(transferred as u32)
    }

    /// Write a directory-entry name into a `DirInfo` with the length WinFsp
    /// expects: **the characters only, without the terminating NUL**.
    ///
    /// # The defect this exists to prevent
    ///
    /// `FSP_FSCTL_DIR_INFO` is length-prefixed, not NUL-terminated: WinFsp
    /// derives the name length as `Size - sizeof(FSP_FSCTL_DIR_INFO)`
    /// (`FileNameBuf` is the trailing flexible array; WinFsp's own `memfs`
    /// sets `Size = sizeof(FSP_FSCTL_DIR_INFO) + wcslen(FileName) *
    /// sizeof(WCHAR)`).
    ///
    /// `winfsp::filesystem::WideNameInfo::set_name` appends a NUL and
    /// includes it in that size, so every entry this host reported was
    /// **one character too long, ending in U+0000**. The consequences are
    /// invisible in the common cases and fatal in the precise ones:
    ///
    /// * a plain `dir` still looks right — the trailing NUL prints as
    ///   nothing;
    /// * a *prefix* wildcard still matches (`READ*` absorbs the NUL);
    /// * but any pattern anchored at the END of the name fails. Measured
    ///   on a `README.md` entry: `READ*` and `*` matched, while `*.md`,
    ///   `README.m?` and the exact name `README.md` all returned
    ///   `ERROR_FILE_NOT_FOUND`.
    ///
    /// An exact-name query is how Win32 resolves one component of a path
    /// through a directory, so the fallout is name *lookup*, not listing:
    /// `cmd`'s `if exist <file>` reported MISSING for a file whose
    /// contents `type` printed happily, and `GetLongPathNameW` — which
    /// walks a path component by component — failed, taking
    /// Git-for-Windows' `mingw_getcwd` with it (`fatal: unable to get
    /// current working directory: No such file or directory` from any
    /// `git` process whose CWD is served by this host).
    ///
    /// `DirInfo::new()` zeroes the name buffer, so dropping the NUL from
    /// the reported length leaves the bytes beyond it zero anyway — the
    /// entry is byte-identical to what WinFsp's C samples emit.
    fn set_dir_entry_name(dir_info: &mut DirInfo<255>, name: &str) -> WinFspResult<()> {
        // Collected without a trailing NUL: the slice length IS the name
        // length WinFsp will report.
        let wide: Vec<u16> = name.encode_utf16().collect();
        dir_info.set_name_raw(wide.as_slice())
    }

    /// [`FileSystemContext::cleanup`] of a writable carve-out open (§ 5.2 row
    /// 4), whose deletes are the host's ([`open_carveout_handle`]): a
    /// `FILE_DELETE_ON_CLOSE` open marks the host object for deletion, and the
    /// object's last cleanup (`delete`) deletes it — its name gone once the
    /// adapter's handle of this open is closed, which it is here, though the
    /// handles of opens whose `Close` has not come yet still hold it. A
    /// directory with entries is kept, silently, as NTFS keeps one opened
    /// `FILE_DELETE_ON_CLOSE`. Cleanup cannot fail, so a host refusal is
    /// logged.
    fn cleanup_carveout(pt: &PassthroughContext, delete: bool) {
        if pt.delete_on_close && !delete {
            if let Some(Err(status)) =
                pt.with_host_handle(|h| win_host_object::set_delete_disposition(h, true))
            {
                tracing::debug!(status = format!("{status:#010x}"), path = %pt.host_path.display(),
                    "carve-out delete-on-close kept by the host");
            }
        }
        if !delete {
            return;
        }
        match pt.with_host_handle(win_host_object::unlink_at_close) {
            Some(Ok(())) => {}
            Some(Err(status)) => {
                tracing::debug!(status = format!("{status:#010x}"), path = %pt.host_path.display(),
                    "carve-out delete kept by the host");
            }
            None => error!(path = %pt.host_path.display(),
                "carve-out delete with no host handle to make it"),
        }
        pt.close_host_handles();
    }

    /// A failed open of the host object at `host` (by its name) as the host
    /// reports it: [`Self::passthrough_io_error`], except that a name whose
    /// object has a delete pending — which Win32 flattens into
    /// `ERROR_ACCESS_DENIED` — is `STATUS_DELETE_PENDING`, the status NTFS
    /// gives every open of it
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>),
    /// told by asking the host for it ([`win_host_object::delete_state`]).
    fn passthrough_path_error(err: &std::io::Error, host: &Path) -> FspError {
        if err.kind() == std::io::ErrorKind::PermissionDenied
            && win_host_object::delete_state(host) == win_host_object::DeleteState::Pending
        {
            return FspError::NTSTATUS(STATUS_DELETE_PENDING);
        }
        Self::passthrough_io_error(err)
    }

    fn passthrough_io_error(err: &std::io::Error) -> FspError {
        // Rust folds `ERROR_FILE_NOT_FOUND` and `ERROR_PATH_NOT_FOUND` into
        // one `NotFound` kind; the host told them apart — a missing name
        // versus a missing directory on the way — and so must the answer
        // (`Local-Sandboxing-on-Windows.md` § 1.2).
        if err.raw_os_error() == Some(ERROR_PATH_NOT_FOUND as i32) {
            return FspError::NTSTATUS(STATUS_OBJECT_PATH_NOT_FOUND);
        }
        match err.kind() {
            std::io::ErrorKind::NotFound => FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND),
            std::io::ErrorKind::PermissionDenied => FspError::NTSTATUS(STATUS_ACCESS_DENIED),
            // A name that is taken (`ERROR_FILE_EXISTS`,
            // `ERROR_ALREADY_EXISTS`): what NTFS reports for it.
            std::io::ErrorKind::AlreadyExists => FspError::NTSTATUS(STATUS_OBJECT_NAME_COLLISION),
            _ => FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND),
        }
    }

    /// Read a real host directory into the [`ListEntry`] shape the listing
    /// emitters consume, from one handle ([`win_host_object::list_dir`]):
    /// each entry with its file index and, for a link, its tag — no host
    /// query per entry.
    ///
    /// A link is listed as itself: a junction or directory symbolic link as
    /// a directory with its reparse tag (Windows-Sandbox-Transparency M4).
    fn read_host_dir_entries(host_path: &Path) -> std::io::Result<Vec<ListEntry>> {
        Ok(Self::host_list_entries(win_host_object::list_dir(
            host_path,
        )?))
    }

    /// [`Self::read_host_dir_entries`] of the host directory a passthrough
    /// open `pt` holds a handle on — the directory it was opened
    /// on, listed though another open has removed it, as the host lists it
    /// through an open of it ([`win_host_object::list_dir_handle`]) — and by
    /// its name when the open holds none that may list it.
    fn read_passthrough_dir_entries(pt: &PassthroughContext) -> std::io::Result<Vec<ListEntry>> {
        match pt.with_host_handle(win_host_object::list_dir_handle) {
            Some(Ok(entries)) => Ok(Self::host_list_entries(entries)),
            _ => Self::read_host_dir_entries(&pt.host_path),
        }
    }

    /// Host directory entries in the [`ListEntry`] shape.
    fn host_list_entries(entries: Vec<win_host_object::HostDirEntry>) -> Vec<ListEntry> {
        entries
            .into_iter()
            .map(|entry| {
                let is_dir = entry.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                let reparse_tag = reparse::link_tag_of(entry.attributes, entry.reparse_tag);
                ListEntry {
                    len: if is_dir || reparse_tag != 0 {
                        0
                    } else {
                        entry.size
                    },
                    name: entry.name,
                    is_dir,
                    reparse_tag,
                    index_number: entry.file_index,
                    host_attributes: Some(entry.attributes),
                }
            })
            .collect()
    }

    /// The resume point of a `ReadDirectory` call, as a plain string: the
    /// name of the last entry the file-system driver received, or `None`
    /// when it wants the listing from the beginning.
    fn marker_name(marker: &DirMarker) -> Option<String> {
        marker.inner_as_cstr().map(|m| m.to_string_lossy())
    }

    /// Emit one `ReadDirectory` reply: the `(name, is_dir, len)` entries of a
    /// listing that sort after `marker`, as many as fit in `buffer`, followed
    /// by the end-of-directory marker **only** when the listing is exhausted.
    ///
    /// **Every listing this adapter serves goes through here** — virtual
    /// root, `branches`, control directory, branch/workspace directories,
    /// ghost directories and pass-through host directories — so the paging
    /// contract is implemented and tested once.  Callers hand over the whole
    /// listing each time; nothing here, or in them, keeps a cursor.
    ///
    /// # The contract, per WinFsp
    ///
    /// `FSP_FILE_SYSTEM_INTERFACE::ReadDirectory` receives a `Marker` —
    /// "a file name that marks where in the directory to start reading.
    /// Files with names that are greater than (not equal to) this marker (in
    /// the directory order determined by the file system) should be returned.
    /// Can be NULL." — and fills the buffer with `FspFileSystemAddDirInfo`,
    /// which returns FALSE when an entry does not fit.  Calling
    /// `FspFileSystemAddDirInfo(NULL, …)` "adds an EOF marker"; WinFsp's own
    /// `memfs` does so only after its enumeration completes, and
    /// `FspFileSystemReadDirectoryBuffer` returns without one on a full
    /// buffer, after which the driver asks again with the last name it
    /// received as the marker.
    /// (<https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>,
    /// `ReadDirectory` and `FspFileSystemAddDirInfo`;
    /// <https://github.com/winfsp/winfsp/blob/master/tst/memfs/memfs.cpp>,
    /// `ReadDirectory`.)
    ///
    /// Three properties follow, and each has been violated in this file:
    ///
    ///  1. **No end marker on a full buffer.**  `DirInfo::finalize_buffer` is
    ///     the NULL call; it needs two bytes and a failed append leaves the
    ///     cursor unmoved, so after a buffer-full `break` it nearly always
    ///     still fits.  Every listing used to call it unconditionally, which
    ///     told the driver the directory ended after the first ~64 KiB
    ///     (~511 entries).  A plain `dir` survived — every chunk it got had
    ///     matches, so it asked again — but a query whose pattern matched
    ///     nothing in the first chunk got `STATUS_NO_SUCH_FILE`: in a sandbox,
    ///     `FindFirstFileW("…\include\stdio.h")` failed for every entry of a
    ///     1 911-entry pass-through directory past roughly the 511th, and
    ///     `GetLongPathNameW`, `cmd`'s `if exist` and every other exact-name
    ///     lookup failed with it (`docs/AgentHarborFS-Overhead-Research-Log.md`,
    ///     2026-09-23 and 2026-09-24).
    ///  2. **Resume by name, in one stable order.**  "Greater than the
    ///     marker" is only meaningful if every reply sorts the same listing
    ///     the same way, so the listing is sorted here (byte order of the
    ///     UTF-8 name — any total order works, as long as it is this one
    ///     every time).  The branch/workspace listing used to walk
    ///     `FsCore::readdir`'s positional cursor instead: the entry that did
    ///     not fit had already been consumed, so fixing (1) alone would have
    ///     dropped one entry per reply, and a restart (`marker == None` on a
    ///     handle already enumerated, as `FindFirstFile` after a previous
    ///     enumeration does) returned nothing.  The virtual root listed its
    ///     fixed entries before the workspace's regardless of order, so a
    ///     marker that sorted between them re-sent `branches`.
    ///  3. **One entry per name.**  A repeated name in one enumeration is
    ///     reported twice by `FindNextFileW`, and the second copy would be
    ///     skipped by (2) on the next reply anyway; duplicates are dropped
    ///     here, keeping the first of each name in the caller's order.
    ///
    /// Filling the buffer exactly leaves no room for the end marker; that is
    /// harmless — the next call starts past the last entry, emits nothing,
    /// and writes the marker then.
    ///
    /// # `.` and `..`
    ///
    /// `dots` are the directory's `.` and `..` entries, `None` for a volume
    /// root's listing, which holds neither (`agentharborfs_proto::dot_entries`):
    /// they are emitted first, ahead of every other entry whatever its name
    /// (`!b.txt` sorts before `.`), as NTFS, ReFS and WinFsp's `memfs` list
    /// them, and a marker naming one of them resumes past it — after `.` at
    /// `..`, after `..` at the first other entry
    /// ([`dot_entries::resume_after`]). Until 2026-10-09 no listing held
    /// them, so a wildcard find of every empty directory on the volume failed
    /// `ERROR_FILE_NOT_FOUND` where the host's succeeds (agent-harbor-pm
    /// `issues/2026-10-08-an-empty-directory-outside-the-workspace-lists-as-not-found.md`).
    fn emit_dir_entries_after(
        entries: Vec<ListEntry>,
        dots: Option<&DotEntries>,
        marker: Option<&str>,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let mut cursor = 0;
        let resume = dot_entries::resume_after(marker, dots.is_some());
        if let Some(dots) = dots {
            for (name, info, emit) in [
                (dot_entries::DOT, &dots.dot, resume.dot),
                (dot_entries::DOT_DOT, &dots.dot_dot, resume.dot_dot),
            ] {
                if !emit {
                    continue;
                }
                let mut dir_info = DirInfo::<255>::new();
                AgentHarborFsWinFsp::set_dir_entry_name(&mut dir_info, name)?;
                *dir_info.file_info_mut() = info.clone();
                if !dir_info.append_to_buffer(buffer, &mut cursor) {
                    return Ok(cursor);
                }
            }
        }
        let mut entries = entries;
        // A listing's own `.` and `..` are `dots`; a name spelled so among
        // the entries is none of the directory's.
        entries.retain(|e| !dot_entries::is_dot_entry(&e.name));
        // Stable, so `dedup_by` keeps the first occurrence in caller order.
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries.dedup_by(|later, earlier| later.name == earlier.name);

        let start = match resume.after {
            Some(m) => entries.partition_point(|e| e.name.as_str() <= m),
            None => 0,
        };
        for entry in entries.into_iter().skip(start) {
            let mut dir_info = DirInfo::<255>::new();
            AgentHarborFsWinFsp::set_dir_entry_name(&mut dir_info, entry.name.as_str())?;
            let f = dir_info.file_info_mut();
            f.file_attributes = entry.attributes();
            f.reparse_tag = entry.reparse_tag;
            f.file_size = entry.len;
            f.allocation_size = entry.len;
            f.index_number = entry.index_number;
            if !dir_info.append_to_buffer(buffer, &mut cursor) {
                // Buffer full: more entries follow.  No EOF marker — the FSD
                // asks again with the last name it received as the marker.
                return Ok(cursor);
            }
        }
        // Every entry emitted.
        let _ = DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
        Ok(cursor)
    }

    /// Enumerate a real host directory for a passthrough handle.
    ///
    /// A directory link opened as itself is an empty directory, as on NTFS:
    /// listing its host path would list the link's TARGET without that
    /// target being classified (Windows-Sandbox-Transparency M4).
    fn list_passthrough_dir(
        pt: &PassthroughContext,
        dots: Option<&DotEntries>,
        marker: Option<&str>,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        if Self::host_object(&pt.host_path).is_ok_and(|(_, tag)| tag != 0) {
            return Self::emit_dir_entries_after(Vec::new(), dots, marker, buffer);
        }
        let entries =
            Self::read_passthrough_dir_entries(pt).map_err(|e| Self::passthrough_io_error(&e))?;
        Self::emit_dir_entries_after(entries, dots, marker, buffer)
    }

    fn now_filetime(ts_sec: i64, ts_nsec: u32) -> u64 {
        // Unix epoch to FILETIME epoch offset in 100ns ticks.
        const EPOCH_DIFF_100NS: u64 = 11644473600_u64 * 10_000_000;
        if ts_sec <= 0 {
            return EPOCH_DIFF_100NS;
        }
        EPOCH_DIFF_100NS
            .saturating_add((ts_sec as u64).saturating_mul(10_000_000))
            .saturating_add((ts_nsec as u64) / 100)
    }

    fn to_virtual_path(file_name: &U16CStr) -> PathBuf {
        let mut path = file_name.to_string_lossy();
        if path.is_empty() {
            path.push('\\');
        }
        if !path.starts_with('\\') {
            path.insert(0, '\\');
        }
        PathBuf::from(path)
    }

    /// Stash the case-preserved path back into WinFsp's `OpenFileInfo`
    /// as the *normalized name* of the just-created / just-opened
    /// handle.  Without this, WinFsp's kernel driver keeps its own
    /// canonicalized form of the name (uppercased when
    /// `VolumeParams::case_sensitive_search(false)` is set — which we
    /// set for Cygwin fork compatibility) and later dispatches — most
    /// visibly the source name in the `rename` IRP — arrive at the
    /// adapter in ALL CAPS.  AgentHarborFS core does a case-sensitive path
    /// lookup, so the caps'd path dead-ends in `NotFound` and every
    /// `std::fs::rename` / `MoveFileExW` on the mount fails with
    /// `ERROR_FILE_NOT_FOUND`.  This mirrors the `set_normalized_name`
    /// call the reference `memfs-winfsp-rs` filesystem makes in its
    /// own `create` / `open` handlers on case-insensitive volumes.
    ///
    /// `file_name` is exactly what WinFsp handed us — already
    /// backslash-prefixed and case-preserved by the Win32 caller —
    /// so we hand the raw wide slice back verbatim.
    fn set_normalized_open_name(file_info: &mut OpenFileInfo, file_name: &U16CStr) {
        const BACKSLASH: u16 = b'\\' as u16;
        let name = file_name.as_slice();
        if name.is_empty() {
            // WinFsp's `set_normalized_name` still needs a valid slice.
            // An empty path can only come from the root open — pass a
            // single-backslash slice so the driver caches "root as \".
            file_info.set_normalized_name(&[BACKSLASH], None);
            return;
        }
        // `set_normalized_name` will refuse a name longer than
        // `FSP_FSCTL_TRANSACT_RSP_BUFFER_SIZEMAX` (16 KiB) in bytes.
        // AgentHarborFS's own `PATH_MAX` is 4 KiB — well below that — so we
        // let the winfsp-rs bounds check fire only if a client
        // somehow smuggles a longer path past both limits.
        file_info.set_normalized_name(name, Some(BACKSLASH));
    }

    fn get_client_pid(&self) -> PID {
        let pid = std::process::id();
        self.core.register_process_identity_simple(pid, 0, 0)
    }

    /// Read the caller's NT **`ShareAccess`** mask for the create/open
    /// request currently being serviced.
    ///
    /// # Why this has to go out of band
    ///
    /// WinFsp does not pass the share mode to the user-mode filesystem.
    /// None of `Create`, `CreateEx`, `Open` or `Overwrite` in
    /// `FSP_FILE_SYSTEM_INTERFACE` has a share parameter — only
    /// `GrantedAccess` — and the `winfsp` crate's [`FileSystemContext`]
    /// trait mirrors that exactly.  The share mask *is* present in the
    /// kernel→user transaction record, as
    /// `FSP_FSCTL_TRANSACT_REQ::Req::Create::ShareAccess`
    /// (`third_party/winfsp-sys/winfsp/inc/winfsp/fsctl.h`, the field
    /// commented `/* FILE_SHARE_{READ,WRITE,DELETE} */`), and
    /// [`FileSystemContext::with_operation_request`] is the accessor for
    /// the in-flight record — it reads the thread-local operation context
    /// that WinFsp installs for the duration of the callback.
    ///
    /// Both callers (`open` and `create`) run inside a WinFsp callback, so
    /// the thread-local context is populated and the `unsafe` contract on
    /// `with_operation_request` ("may be used only when servicing one of
    /// the `FileSystemContext` operations") is satisfied.  The union arm is
    /// `Create` for both, because the FSD sends one `Create`-kind
    /// transaction for every `IRP_MJ_CREATE` and WinFsp then dispatches it
    /// to either callback depending on the disposition.
    ///
    /// Returns `None` only if there is no operation context — which cannot
    /// happen from the two call sites, and for which the callers fail open
    /// (see `convert_open_options`).
    fn current_share_access(&self) -> Option<u32> {
        // SAFETY: called only from the `open` / `create` callbacks, where
        // WinFsp guarantees a live thread-local operation context. Reading
        // the `Create` arm of the request union is correct for both (see
        // the doc comment above); `ShareAccess` is a plain `UINT32`, so the
        // read cannot be invalidated by a wrong-arm interpretation of a
        // pointer or buffer field.
        unsafe { self.with_operation_request(|req| req.Req.Create.ShareAccess) }
    }

    /// The `FILE_RENAME_*` flags of the rename being served — WinFsp's
    /// `FSP_FSCTL_TRANSACT_REQ::Req::SetInformation::Info::RenameEx::Flags`,
    /// which the FSD fills for `FileRenameInformation` (`ReplaceIfExists`
    /// alone) and `FileRenameInformationEx` (with `FILE_RENAME_POSIX_SEMANTICS`
    /// and `FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`) alike
    /// (<https://github.com/winfsp/winfsp/blob/master/src/sys/fileinfo.c>,
    /// `FspFsvolSetRenameInformation`). The `Rename` callback carries only
    /// `ReplaceIfExists`, so this reads the in-flight request as
    /// [`Self::current_share_access`] does; `None` outside a callback.
    fn current_rename_flags(&self) -> Option<u32> {
        // SAFETY: called only from the `rename` callback, where WinFsp
        // guarantees a live thread-local operation context whose request is
        // a `SetInformation` one; `Flags` is a plain `UINT32`.
        unsafe { self.with_operation_request(|req| req.Req.SetInformation.Info.RenameEx.Flags) }
    }

    /// Translate a WinFsp create/open into core's [`OpenOptions`].
    ///
    /// `granted_access` is an NT **`ACCESS_MASK`** and `share_access` is an
    /// NT **share mask**.  These are two different bit namespaces that
    /// happen to use the same low three values, which is why they must
    /// never be read out of the same word:
    ///
    /// | value | access right (`ACCESS_MASK`) | share right (share mask) |
    /// | ----- | ---------------------------- | ------------------------ |
    /// | `0x1` | `FILE_READ_DATA`             | `FILE_SHARE_READ`        |
    /// | `0x2` | `FILE_WRITE_DATA`            | `FILE_SHARE_WRITE`       |
    /// | `0x4` | `FILE_APPEND_DATA`           | `FILE_SHARE_DELETE`      |
    ///
    /// Access-right values:
    /// <https://learn.microsoft.com/en-us/windows/win32/fileio/file-security-and-access-rights>
    /// Share-mode values (`dwShareMode`):
    /// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>
    ///
    /// This function used to derive the share vector by masking
    /// `granted_access` with `FILE_SHARE_*`.  Because of the table above
    /// that compiled, ran, and produced a share vector that was a pure
    /// alias of the *access* bits: a read-only open recorded
    /// `share = [Read]`, and an append open recorded `share = [Delete]`.
    /// Core enforces share conflicts in `FsCore::share_mode_conflicts`
    /// (`agentharborfs-core/src/vfs.rs`), so the aliased vector could deny a
    /// legitimate second open with `STATUS_ACCESS_DENIED` — e.g. a
    /// write-only open (`granted = FILE_WRITE_DATA`) recorded
    /// `share = [Write]`, after which any reader was refused even though
    /// the writer had asked for `FILE_SHARE_READ | FILE_SHARE_WRITE`.
    ///
    /// # Lossiness of the mapping, and why failing open is right
    ///
    /// Core models sharing as `Vec<ShareMode>` where the **empty vector
    /// means "unrestricted"** (`share_allows` short-circuits on
    /// `share.is_empty()`).  NT's `ShareAccess == 0` means the opposite —
    /// exclusive access — so that one value cannot be represented.  We map
    /// it to the empty vector (permissive) rather than inventing a
    /// representation, because WinFsp's FSD has *already* performed the
    /// share-access check before the callback fires: "Upon receiving this
    /// call all access checks have been performed and the user mode file
    /// system need not perform any additional checks"
    /// (`winfsp.h`, `Create`/`Open`/`CreateEx` `GrantedAccess` docs).  The
    /// kernel is the authority for Windows share semantics; core's check is
    /// belt-and-braces, so an under-restrictive core view can only ever
    /// agree with the FSD, never contradict it.  An *over*-restrictive one
    /// — which is what the aliasing bug produced — invents denials the
    /// kernel never asked for.
    ///
    /// `create_options` is deliberately unused for `truncate`: WinFsp's FSD
    /// splits overwriting dispositions (`FILE_SUPERSEDE`,
    /// `FILE_OVERWRITE`, `FILE_OVERWRITE_IF`) into a `Create`/`Open`
    /// followed by a separate `Overwrite` dispatch, so truncation is never
    /// this callback's job.
    /// Deliberately an associated function, not a method: the translation
    /// is a pure function of the three NT masks, so it stays unit-testable
    /// without a mounted volume, an `FsCore`, or a live WinFsp operation
    /// context (see `mod tests` at the end of this file).
    fn convert_open_options(
        _create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        share_access: Option<u32>,
    ) -> OpenOptions {
        let granted = granted_access;
        // Fail open when the share mask is unavailable: see the doc comment
        // — the FSD already enforced sharing, and an empty vector is core's
        // "unrestricted" encoding.
        let share = share_access.map_or_else(Vec::new, |share_access| {
            let mut share = Vec::new();
            if (share_access & FILE_SHARE_READ) != 0 {
                share.push(ShareMode::Read);
            }
            if (share_access & FILE_SHARE_WRITE) != 0 {
                share.push(ShareMode::Write);
            }
            if (share_access & FILE_SHARE_DELETE) != 0 {
                share.push(ShareMode::Delete);
            }
            share
        });

        OpenOptions {
            read: (granted & FILE_READ_DATA) != 0,
            write: (granted & FILE_WRITE_DATA) != 0 || (granted & FILE_APPEND_DATA) != 0,
            create: true,
            truncate: false,
            append: (granted & FILE_APPEND_DATA) != 0,
            share,
            stream: None,
        }
    }

    /// `FileInfo` from core attributes. Its `index_number` is 0: identity is
    /// not an attribute, and every caller that reports an object sets it
    /// ([`Self::branch_index_number`]).
    fn convert_file_info(&self, attrs: &agentharborfs_core::Attributes) -> FileInfo {
        FileInfo {
            file_attributes: if attrs.is_dir {
                FILE_ATTRIBUTE_DIRECTORY
            } else {
                FILE_ATTRIBUTE_ARCHIVE
            },
            allocation_size: attrs.len,
            file_size: attrs.len,
            creation_time: Self::now_filetime(attrs.times.birthtime, attrs.times.birthtime_nsec),
            last_access_time: Self::now_filetime(attrs.times.atime, attrs.times.atime_nsec),
            last_write_time: Self::now_filetime(attrs.times.mtime, attrs.times.mtime_nsec),
            change_time: Self::now_filetime(attrs.times.ctime, attrs.times.ctime_nsec),
            index_number: 0,
            hard_links: attrs.nlink,
            ea_size: 0,
            ..Default::default()
        }
    }

    fn fs_not_found<T>() -> WinFspResult<T> {
        Err(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))
    }

    /// [`Self::map_fs_error`] for an error of a lookup of `path` in
    /// `branch`: a path that names nothing because a directory on the way is
    /// missing (or is a file) is `STATUS_OBJECT_PATH_NOT_FOUND`, as NTFS
    /// reports it, and a missing last component
    /// `STATUS_OBJECT_NAME_NOT_FOUND` (`FsCore::missing_component_in_branch`;
    /// `Local-Sandboxing-on-Windows.md` § 1.2).
    fn map_branch_fs_error(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        err: agentharborfs_core::FsError,
    ) -> FspError {
        use agentharborfs_core::MissingComponent;
        if matches!(err, FsError::NotFound | FsError::NotADirectory)
            && self.core.missing_component_in_branch(branch, pid, path)
                == MissingComponent::Directory
        {
            return FspError::NTSTATUS(STATUS_OBJECT_PATH_NOT_FOUND);
        }
        Self::map_fs_error(err)
    }

    /// May the directory `name` — the name WinFsp reports the open's
    /// directory by now — be removed? Asked by `set_delete`
    /// when a delete disposition is set on a directory handle
    /// (`FileDispositionInformation{,Ex}`): NTFS refuses the disposition of a
    /// non-empty directory at that call with `STATUS_DIRECTORY_NOT_EMPTY`
    /// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>),
    /// and `cleanup`, which makes the removal, cannot report one. Answers for
    /// exactly the removal `cleanup` makes: a branch directory
    /// (`FsCore::check_rmdir_in_branch`; a link node is removed itself, so
    /// it is not asked about) or a workspace directory
    /// (`FsCore::check_rmdir`) — the rule `rmdir` applies, in the branch's
    /// merged view (`Local-Sandboxing-on-Windows.md` § 1.2). A writable
    /// carve-out directory is not asked about here: its disposition is the
    /// host's, set on the host directory, which judges it itself.
    ///
    /// WinFsp does not call `SetDelete` for an open with
    /// `FILE_DELETE_ON_CLOSE`; such a directory is judged by `cleanup` alone,
    /// which keeps a non-empty one, as NTFS does.
    fn check_directory_removal(&self, name: &str) -> WinFspResult<()> {
        let result = match self.resolve_context_path(name) {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                if self.core.link_query_in_branch(branch_id, &pid, &branch_path).is_ok() {
                    return Ok(());
                }
                self.core.check_rmdir_in_branch(branch_id, &pid, &branch_path)
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                self.core.check_rmdir(&pid, &ws_path)
            }
            // Ghost dirs, branch container, root, control dir: `close`
            // removes nothing there.
            _ => return Ok(()),
        };
        result.map_err(|err| match err {
            agentharborfs_core::FsError::DirectoryNotEmpty => {
                FspError::NTSTATUS(STATUS_DIRECTORY_NOT_EMPTY)
            }
            other => Self::map_fs_error(other),
        })
    }

    fn map_fs_error(err: agentharborfs_core::FsError) -> FspError {
        use agentharborfs_core::FsError;
        match err {
            FsError::NotFound => FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND),
            FsError::AlreadyExists => FspError::NTSTATUS(STATUS_OBJECT_NAME_COLLISION),
            FsError::NotADirectory => FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY),
            FsError::AccessDenied => FspError::NTSTATUS(STATUS_ACCESS_DENIED),
            _ => FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST),
        }
    }

    /// Milestone M3 (spec §5.2 row 5, `Blacklisted`): consult
    /// [`FsCore::classify_path_for_branch`] on the resolved path and
    /// return `STATUS_ACCESS_DENIED` when the category is
    /// [`PathCategory::Blacklisted`].  All other categories fall through
    /// so the caller keeps its existing behavior — M4 will add
    /// `ReadOnlyPassthrough` write-deny separately.
    ///
    /// Non-branch/non-workspace resolved paths (root, branches container,
    /// control dir, control file, branch root, ghost dirs, NotFound) have
    /// no per-entry policy meaning and are skipped: those either succeed
    /// as virtual containers or already fail with a distinct NTSTATUS in
    /// the entry point below.
    ///
    /// `WorkspacePath` classification uses the client PID's branch
    /// (matching the workspace-flavored `FsCore::getattr`/`open`/`opendir`
    /// paths, which internally resolve the branch via
    /// `branch_for_process`).
    fn deny_if_blacklisted(&self, resolved: &ResolvedPath) -> WinFspResult<()> {
        // If no sandbox policy is configured (empty host policy AND no
        // per-branch policies), skip enforcement entirely. The classifier
        // would still return `ReadOnlyPassthrough` for every path that
        // isn't under an explicit `workspace_roots` or `lower_root`, and
        // that's the correct behavior for `ah sandbox` invocations,
        // but zero-config WinFsp mounts driven by the shared test harness
        // (`agentharborfs/tests/shared_fs_tests.rs`) create files at the mount
        // root with a default `PathPolicyConfig` — those must succeed.
        if self.effective_policy_is_empty() {
            return Ok(());
        }
        let category = match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let logical = self.branch_logical_path(*branch_id, branch_path);
                self.classify_for_branch(*branch_id, &logical)
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let logical = Self::reconstruct_logical_path(ws_path);
                self.classify_for_pid(&pid, &logical)
            }
            // Read-only passthrough targets are classified against the
            // *logical* host path the agent named (the drive-relative
            // path is exactly that, minus the letter), so a blacklisted
            // location outside the workspace is still denied.
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                match self.passthrough_host_path(*branch_id, rel) {
                    // The reconstructed host path IS the drive-anchored
                    // shape `--blacklist` entries are stored in, so the
                    // classifier's lexical prefix test fires directly.
                    Some(host) => self.classify_for_branch(*branch_id, &host),
                    None => return Ok(()),
                }
            }
            // Virtual containers / control endpoints / ghost dirs / branch
            // root / NotFound: no per-entry policy meaning.  Skip.
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::BranchPrefixGhost(_, _)
            | ResolvedPath::ControlDir
            | ResolvedPath::ControlFile
            | ResolvedPath::NotFound => return Ok(()),
        };
        match category {
            PathCategory::Blacklisted => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
            PathCategory::Workspace
            | PathCategory::OverlayBackedCache
            | PathCategory::WritableCarveout
            | PathCategory::ReadOnlyPassthrough => Ok(()),
        }
    }

    /// Returns `true` when no sandbox policy has been configured — no
    /// per-branch `PathPolicyConfig` on any branch, and the host-level
    /// `overlay.path_policy` has an empty
    /// `workspace_roots`/`writable_carveouts`/`overlay_paths`/
    /// `blacklisted_paths` set. The path-class enforcement helpers
    /// short-circuit to `Ok(())` in that case so zero-config WinFsp
    /// consumers (bench harnesses, shared test suites, direct API
    /// callers) aren't gated by a `ReadOnlyPassthrough` default that
    /// only makes sense when `ah sandbox` explicitly configured
    /// a workspace.
    fn effective_policy_is_empty(&self) -> bool {
        let host = &self.core.config().overlay.path_policy;
        // Bare `workspace_roots = ["/"]` is the AgentHarborFS-root convention
        // used by `crates/agentharborfs/src/modes/winfsp.rs` when a `base_dir`
        // is configured — it declares "the whole mount is the
        // workspace", not a sandbox path-class policy. Treat it the
        // same as an empty policy so the M3/M4 deny helpers skip.
        let workspace_roots_is_bare_root = host.workspace_roots.len() == 1
            && host.workspace_roots.first().map(|p| p.as_os_str())
                == Some(std::ffi::OsStr::new("/"));
        (host.workspace_roots.is_empty() || workspace_roots_is_bare_root)
            && host.writable_carveouts.is_empty()
            && host.overlay_paths.is_empty()
            && host.blacklisted_paths.is_empty()
            && !self.core.any_branch_has_policy()
    }

    /// Milestone M4 (spec §5.2 row 3, `ReadOnlyPassthrough`): consult
    /// [`FsCore::classify_path_for_branch`] and return
    /// `STATUS_ACCESS_DENIED` for a WRITE operation whose target is either
    /// `ReadOnlyPassthrough` (row 3, the default-outside category for
    /// paths not otherwise classified) or `Blacklisted` (row 5, denied
    /// for both reads and writes — belt-and-suspenders alongside the
    /// M3 [`deny_if_blacklisted`] hooks at read entry points).
    ///
    /// This is the WinFsp-adapter half of the M4 enforcement.  The
    /// primary M4 fix is in the interpose shim's `NtCreateFile` /
    /// `NtOpenFile` hooks (the test's `bash -c "touch $RO/..."` names
    /// paths OUTSIDE the WinFsp mount, so the adapter never sees them).
    /// This adapter check catches the corner case where a write reaches
    /// the mount because the caller addressed the workspace-mapped
    /// drive letter directly — that path CAN classify as
    /// ReadOnlyPassthrough when the branch's PathPolicyConfig treats
    /// out-of-workspace-inside-mount targets that way.
    ///
    /// Non-branch/non-workspace `ResolvedPath` variants (virtual
    /// containers, control endpoints, ghost dirs, `NotFound`) skip the
    /// check because they have no per-entry policy meaning — same
    /// rationale as [`deny_if_blacklisted`].
    fn deny_if_readonly_write(&self, resolved: &ResolvedPath) -> WinFspResult<()> {
        // Spec §5.2 row 3 (Read-only passthrough): everything reachable
        // on the redirected drive that is NOT the branch's workspace is
        // host data exposed read-only — EXCEPT row 4, an explicitly
        // opted-in `--mount-rw` carve-out, which is "direct host R/W" by
        // definition (see `passthrough_is_writable_carveout`).  This deny
        // is checked BEFORE the zero-config bypass below on purpose: a
        // mount with no explicit path policy has no carve-outs, so the
        // classifier denies and the per-process device map cannot turn
        // into a write-through hole onto the very filesystem the sandbox
        // exists to protect.
        if let ResolvedPath::BranchPassthrough(branch_id, ref rel) = *resolved {
            return if self.passthrough_is_writable_carveout(branch_id, rel) {
                Ok(())
            } else {
                Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED))
            };
        }
        // Zero-config bypass — see `deny_if_blacklisted` for why.
        if self.effective_policy_is_empty() {
            return Ok(());
        }
        let category = match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let logical = self.branch_logical_path(*branch_id, branch_path);
                self.classify_for_branch(*branch_id, &logical)
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let logical = Self::reconstruct_logical_path(ws_path);
                self.classify_for_pid(&pid, &logical)
            }
            // Handled above, before the zero-config bypass — the early
            // return covers both the allow (row 4 carve-out) and the deny
            // (row 3) case, so this arm is unreachable.
            ResolvedPath::BranchPassthrough(..) => {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
            }
            ResolvedPath::Root
            | ResolvedPath::BranchesContainer
            | ResolvedPath::BranchRoot(_)
            | ResolvedPath::BranchPrefixGhost(_, _)
            | ResolvedPath::ControlDir
            | ResolvedPath::ControlFile
            | ResolvedPath::NotFound => return Ok(()),
        };
        // Exhaustive match on `PathCategory` (5 variants) — see the
        // milestone brief's rule against `_ => …` fallbacks.
        match category {
            PathCategory::Blacklisted | PathCategory::ReadOnlyPassthrough => {
                Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED))
            }
            PathCategory::Workspace
            | PathCategory::OverlayBackedCache
            | PathCategory::WritableCarveout => Ok(()),
        }
    }

    /// Convenience for handle-based WRITE entry points where the
    /// `FileContext.path` is a `String`.  Symmetric to
    /// [`AgentHarborFsWinFsp::deny_if_blacklisted_by_context_path`].
    fn deny_if_readonly_write_by_context_path(&self, context_path: &str) -> WinFspResult<()> {
        let virtual_path = PathBuf::from(if context_path.starts_with('\\') {
            context_path.to_string()
        } else {
            format!("\\{}", context_path)
        });
        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        self.deny_if_readonly_write(&resolved)
    }

    /// Reconstruct the drive-letter-anchored logical path that the agent
    /// NAMED before the per-process device map redirected the workspace's
    /// drive letter (typically `C:`) to the WinFsp branch mount root.
    ///
    /// `resolve_winfsp_path` returns paths anchored at the WinFsp virtual
    /// root:
    ///   * `BranchPath(..)`  → `\Users\…\ggiNZw\secret.txt` (the
    ///     leftovers after the branch-id + workspace-prefix walk).
    ///   * `WorkspacePath(..)` → `\Users\…\ggiNZw\secret.txt` (paths
    ///     outside `\branches\` and `\.agentharborfs\` in the mount).
    ///
    /// Neither has the drive-letter prefix — that prefix lives in the
    /// per-process device map binding installed by the sandbox launcher,
    /// NOT in the WinFsp mount namespace.
    ///
    /// But [`agentharborfs_core::PathPolicyConfig::blacklisted_paths`] is
    /// populated from CLI `--blacklist` args, which ARE drive-anchored
    /// (`C:/Users/…/ggiNZw`).  `classify_path`'s lexical `starts_with`
    /// check is component-wise: without matching drive-prefix components
    /// on both sides, no incoming WinFsp path could ever match a
    /// blacklist entry.
    ///
    /// Prepending the workspace drive letter (`C:`) reconstructs the
    /// SAME drive-anchored shape the blacklist stores, so a
    /// straightforward `starts_with` in `classify_path` fires.  We
    /// hard-code `C:` because the sandbox launcher's WinFsp overlay
    /// device map only installs a redirect for the workspace's own
    /// drive letter (currently `C:` in every M3 test — see
    /// `build_winfsp_overlay_device_map` in `crates/ah-cli/src/sandbox.rs`
    /// and the sandbox device-map log `C:→\??\C:\Users\…\branches\<id>`).
    /// Once multi-drive sandboxes reach the WinFsp adapter, this should
    /// be plumbed through from the mount config instead.
    ///
    /// The transform belongs at the adapter/shim boundary (not inside
    /// `classify_path`) because it's the physical→logical mapping that
    /// only the WinFsp layer knows — the classifier is deliberately
    /// lexical.
    ///
    /// Prefer [`AgentHarborFsWinFsp::branch_logical_path`] whenever a
    /// `BranchId` is in hand: it reconstructs the branch's OWN workspace
    /// root instead of guessing a drive letter, and only falls back here
    /// when the branch has no drive shape at all.
    fn reconstruct_logical_path(workspace_relative: &Path) -> PathBuf {
        let raw = workspace_relative.to_string_lossy();
        let mut s = String::with_capacity(raw.len() + 3);
        s.push_str("C:");
        // Guard against a workspace-relative input that lacks a leading
        // separator (both `BranchPath` and `WorkspacePath` produce
        // `/`-rooted paths today, but the walker in `resolve_winfsp_path`
        // could in principle emit a bare component — defend so we do
        // not accidentally produce a drive-relative path like `C:foo`,
        // which would resolve against the calling process's CWD.
        if !raw.starts_with(['/', '\\']) {
            s.push('/');
        }
        s.push_str(&raw);
        PathBuf::from(s)
    }

    /// Convenience for the handle-based `read` path where the
    /// `FileContext.path` is a `String`.  Resolves the virtual path back
    /// to a `ResolvedPath` and delegates to
    /// [`AgentHarborFsWinFsp::deny_if_blacklisted`].
    /// [`handle_query::HANDLE_QUERY_IOCTL`]: the host's reply to a query of a
    /// class the WinFsp driver does not implement (`FileStatInformation` and
    /// the other classes `handle_query::required_access` names), asked
    /// through the program's open `context` — so about the object that open
    /// holds — of the adapter's own host handle on it
    /// (`agentharborfs_proto::handle_query`). That handle was opened with the
    /// program's open and follows the object, so the host answers for it
    /// whatever has become of its name since: a delete pending on it, a
    /// delete with POSIX semantics that took the name, a rename on the host,
    /// another object made at the name
    /// (`Local-Sandboxing-on-Windows.md` § 1.2, "The same classes on a
    /// handle").
    ///
    /// Refused as a query through the volume would be: a class not answered
    /// this way `STATUS_INVALID_PARAMETER`, a class the open was not granted
    /// the access for (`FileStatLxInformation` without `FILE_READ_EA`)
    /// `STATUS_ACCESS_DENIED`, an object blacklisted since the open as
    /// `GetFileInfo` refuses it; an open the adapter holds no host handle for
    /// — an object of the branch, a virtual directory —
    /// `STATUS_INVALID_DEVICE_REQUEST`.
    fn query_host_class(
        &self,
        context: &FileContext,
        input: &[u8],
        output: &mut [u8],
    ) -> WinFspResult<u32> {
        let class = handle_query::parse_request(input)
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_PARAMETER))?;
        let required = handle_query::required_access(class)
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_PARAMETER))?;
        let passthrough = context
            .passthrough
            .as_ref()
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        if passthrough.granted_access & required != required {
            return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
        }
        self.deny_if_blacklisted_by_context_path(&context.path)?;
        let reply = passthrough
            .with_host_handle(|handle| {
                win_host_object::query_handle_class(handle, class, output.len())
            })
            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?
            .map_err(FspError::NTSTATUS)?;
        let out = output
            .get_mut(..reply.len())
            .ok_or(FspError::NTSTATUS(STATUS_BUFFER_TOO_SMALL))?;
        out.copy_from_slice(&reply);
        Ok(reply.len() as u32)
    }

    fn deny_if_blacklisted_by_context_path(&self, context_path: &str) -> WinFspResult<()> {
        let virtual_path = PathBuf::from(if context_path.starts_with('\\') {
            context_path.to_string()
        } else {
            format!("\\{}", context_path)
        });
        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        self.deny_if_blacklisted(&resolved)
    }

    fn fs_error_to_errno(err: &FsError) -> u32 {
        match err {
            FsError::NotFound => 2,              // ENOENT
            FsError::AlreadyExists => 17,        // EEXIST
            FsError::AccessDenied => 13,         // EACCES
            FsError::OperationNotPermitted => 1, // EPERM
            FsError::InvalidArgument => 22,      // EINVAL
            FsError::Busy => 16,                 // EBUSY
            _ => 5,                              // EIO
        }
    }

    fn extract_framed_payload(data: &[u8]) -> Result<&[u8], FspError> {
        if data.len() < 4 {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&data[..4]);
        let payload_len = u32::from_le_bytes(len_bytes) as usize;
        let end = 4 + payload_len;
        if payload_len == 0 || end > data.len() {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }
        Ok(&data[4..end])
    }

    fn frame_response_bytes(mut payload: Vec<u8>) -> Vec<u8> {
        let mut framed = Vec::with_capacity(payload.len() + 4);
        framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        framed.append(&mut payload);
        framed
    }

    fn handle_control_request(&self, input: &[u8]) -> WinFspResult<Vec<u8>> {
        let payload = Self::extract_framed_payload(input)?;
        let request = Request::from_ssz_bytes(payload)
            .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;

        if let Err(err) = validate_request(&request) {
            let response = Response::error(err.to_string(), Some(22));
            return Ok(Self::frame_response_bytes(response.as_ssz_bytes()));
        }

        match request {
            Request::SnapshotCreate((_, req)) => {
                let name = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                match self.core.snapshot_create(name.as_deref()) {
                    Ok(snapshot_id) => {
                        let snapshots = self.core.snapshot_list();
                        let name = snapshots
                            .iter()
                            .find(|(id, _)| *id == snapshot_id)
                            .and_then(|(_, snapshot_name)| snapshot_name.clone());
                        let response = Response::snapshot_create(SnapshotInfo {
                            id: snapshot_id.to_string().into_bytes(),
                            name: name.map(|n| n.into_bytes()),
                        });
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::SnapshotList(_) => {
                // Version 2 adds each snapshot's source branch and orphan flag.
                let infos = self
                    .core
                    .snapshot_records()
                    .into_iter()
                    .map(|s| agentharborfs_proto::SnapshotGenesisInfo {
                        id: s.id.to_string().into_bytes(),
                        name: s.name.map(String::into_bytes),
                        source_branch: s
                            .source_branch
                            .map(|b| b.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                        orphaned: s.orphaned,
                    })
                    .collect();
                let response = Response::snapshot_list_reply(request.wants_genesis(), infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchCreate((_, req)) => {
                let from = String::from_utf8_lossy(&req.from);
                let snapshot_id =
                    from.parse().map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                let name = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                let workspace_prefix =
                    req.workspace_prefix.as_ref().map(|p| String::from_utf8_lossy(p).to_string());
                let path_policy: Option<agentharborfs_core::PathPolicyConfig> = req
                    .path_policy_json
                    .as_ref()
                    .and_then(|bytes| match serde_json::from_slice(bytes) {
                        Ok(p) => Some(p),
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "branch_create: path_policy_json decode failed; \
                                 ignoring per-branch policy override"
                            );
                            None
                        }
                    });
                match self.core.branch_create_from_snapshot_with_policy(
                    snapshot_id,
                    name.as_deref(),
                    workspace_prefix,
                    path_policy,
                ) {
                    Ok(branch_id) => {
                        let branches = self.core.branch_list();
                        let branch = branches
                            .iter()
                            .find(|b| b.id == branch_id)
                            .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                        let response = Response::branch_create(BranchInfo {
                            id: branch.id.to_string().into_bytes(),
                            name: branch.name.clone().map(|n| n.into_bytes()),
                            parent: branch
                                .parent
                                .map(|p| p.to_string())
                                .unwrap_or_default()
                                .into_bytes(),
                        });
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            Request::BranchDelete((_, req)) => {
                let branch = String::from_utf8_lossy(&req.branch);
                let branch_id = branch
                    .parse::<BranchId>()
                    .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                match self.core.branch_delete(branch_id, req.force) {
                    Ok(bytes_reclaimed) => {
                        let response = Response::branch_delete(req.branch, bytes_reclaimed);
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(err) => {
                        let response = Response::error(
                            format!("{:?}", err),
                            Some(Self::fs_error_to_errno(&err)),
                        );
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
            }
            // `snapshot.delete`: `EBUSY` while a live branch was made from the
            // snapshot (`AgentHarborFS-Control-Messages.md` § Operations).
            Request::SnapshotDelete((_, req)) => {
                let snapshot = String::from_utf8_lossy(&req.snapshot).into_owned();
                let snapshot_id = snapshot
                    .parse::<agentharborfs_core::SnapshotId>()
                    .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                let response = match self.core.snapshot_delete_reclaiming(snapshot_id) {
                    Ok(bytes_reclaimed) => Response::snapshot_delete(req.snapshot, bytes_reclaimed),
                    Err(agentharborfs_core::FsError::Busy) => Response::error(
                        format!("snapshot {snapshot} is in use: a live branch was made from it"),
                        Some(16),
                    ),
                    Err(err) => {
                        Response::error(format!("{:?}", err), Some(Self::fs_error_to_errno(&err)))
                    }
                };
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchList(_) => {
                let branches = self.core.branch_list();
                let infos = branches
                    .into_iter()
                    .map(|branch| agentharborfs_proto::BranchGenesisInfo {
                        id: branch.id.to_string().into_bytes(),
                        name: branch.name.map(|n| n.into_bytes()),
                        parent: branch
                            .parent
                            .map(|p| p.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                        parent_branch: branch
                            .parent_branch
                            .map(|b| b.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                    })
                    .collect();
                // Version 2 adds each branch's genesis parent.
                let response = Response::branch_list_reply(request.wants_genesis(), infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            // Which host serves this mount — what a launcher checks before it
            // reports the mount ready (`agentharborfs_proto::host_identity`).
            Request::HostIdentity(_) => {
                let response =
                    Response::host_identity(std::process::id(), self.instance_nonce.clone());
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchBind((_, _)) | Request::BranchUnbind((_, _)) => {
                let response = Response::error(
                    "Branch bind operations are not supported in WinFSP path mode".to_string(),
                    Some(95),
                );
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            _ => {
                let response = Response::error("Unsupported operation".to_string(), Some(95));
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
        }
    }

    /// The virtual root: the two fixed containers plus the entries of the
    /// FsCore root (the legacy "workspace at the mount root" layout).
    fn virtual_root_entries(&self) -> Vec<ListEntry> {
        // Fixed virtual entries first, so a workspace entry of the same name
        // is the duplicate `emit_dir_entries_after` drops.
        let mut entries: Vec<ListEntry> = [".agentharborfs", "branches"]
            .iter()
            .map(|name| (name.to_string(), true, 0).into())
            .collect();
        let pid = self.get_client_pid();
        if let Ok(dir_handle) = self.core.opendir(&pid, Path::new("/")) {
            if let Ok(ws_entries) = self.core.readdir_snapshot(&pid, dir_handle) {
                entries.extend(ws_entries.into_iter().map(ListEntry::from));
            }
            let _ = self.core.close(&pid, dir_handle);
        }
        entries
    }

    /// The mount's root: a volume root, so its listing holds no `.` and
    /// `..`.
    fn list_virtual_root(&self, marker: Option<&str>, buffer: &mut [u8]) -> WinFspResult<u32> {
        Self::emit_dir_entries_after(self.virtual_root_entries(), None, marker, buffer)
    }

    /// `\branches`: one directory per branch, named by its 16-digit hex id
    /// (fixed width, so the name order is the id order).
    fn branch_entries(&self) -> Vec<ListEntry> {
        self.core
            .branch_list()
            .into_iter()
            .map(|branch| (format!("{:016x}", branch.id.0), true, 0).into())
            .collect()
    }

    /// `branch_list` iterates a hash map, so its order is arbitrary and
    /// changes as branches come and go — resuming "after the marker" by
    /// position in it (as this used to, and with an unconditional end marker)
    /// both truncated the listing after the first reply and could skip or
    /// repeat branches created between replies.
    fn list_branches(
        &self,
        dots: Option<&DotEntries>,
        marker: Option<&str>,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        Self::emit_dir_entries_after(self.branch_entries(), dots, marker, buffer)
    }

    /// Absolute host path of a branch-prefix ghost directory — the first
    /// `depth` prefix components joined onto the branch's drive root.
    ///
    /// `depth == 0` is the branch root, whose host counterpart is the drive
    /// root itself (`D:\`).  `None` when the drive root cannot be derived,
    /// which is the same fail-closed condition as
    /// [`AgentHarborFsWinFsp::branch_drive_root`].
    fn ghost_host_path(&self, branch_id: BranchId, depth: usize) -> Option<PathBuf> {
        let prefix = self.branch_prefix_components(branch_id);
        let mut host = self.branch_drive_root(branch_id)?;
        for component in prefix.iter().take(depth) {
            host.push(component);
        }
        Some(host)
    }

    /// Merge a ghost directory's host entries with the prefix component
    /// that leads to the workspace.
    ///
    /// The workspace component is guaranteed to appear as a directory even
    /// when it is absent from `host_entries` (an unreadable host directory,
    /// or a workspace root that no longer exists on the host): the chain
    /// from the branch root to the workspace must never be un-navigable.
    /// A host entry of the same name is replaced rather than duplicated —
    /// WinFsp callers treat a repeated name in one enumeration as
    /// corruption, and `dir`/`FindNextFileW` would report the workspace
    /// twice.
    ///
    /// Pure function so the merge rule is unit-testable without a mount.
    fn merge_ghost_entries(
        mut host_entries: Vec<ListEntry>,
        workspace_component: Option<&str>,
    ) -> Vec<ListEntry> {
        if let Some(name) = workspace_component {
            // The workspace directory keeps the host's index: the branch
            // root reports it too (`FsCore::object_identity_in_branch`).
            let index_number = host_entries
                .iter()
                .find(|existing| existing.name.eq_ignore_ascii_case(name))
                .map_or(0, |existing| existing.index_number);
            host_entries.retain(|existing| !existing.name.eq_ignore_ascii_case(name));
            let mut entry: ListEntry = (name.to_string(), true, 0).into();
            entry.index_number = index_number;
            host_entries.push(entry);
        }
        host_entries
    }

    /// List a branch-prefix ghost directory: the next workspace-prefix
    /// component **plus** everything else the host has at the same path.
    ///
    /// `depth` is the number of prefix components already traversed.  Used
    /// both for `BranchPrefixGhost(_, depth)` (depth >= 1) and for
    /// `BranchRoot` when the workspace prefix is non-empty (depth == 0).
    ///
    /// # Why the host entries belong here
    ///
    /// The sandbox's per-process device map redirects an entire DOS drive
    /// letter at the branch root, so every path on that drive arrives in
    /// this adapter — and per
    /// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2 row 3
    /// the non-workspace ones are **read-only passthrough**, not absent:
    /// "out-of-workspace paths on the workspace's drive MUST stay readable"
    /// (`crates/ah-cli/src/sandbox.rs`, the `use_winfsp_overlay_redirect`
    /// rationale, citing
    /// `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
    /// M4 line 151 and M5 line 180).
    ///
    /// `open` has honoured that from the start — [`ResolvedPath::BranchPassthrough`]
    /// resolves to the real host object.  This listing did not: it returned
    /// the single prefix component and nothing else, so *lookup* and
    /// *enumeration* disagreed about what exists. Every Win32 consumer that
    /// resolves a name by enumerating its parent then failed on a
    /// passthrough path while a direct open of the very same path
    /// succeeded:
    ///
    /// * `cmd /c if exist D:\<non-workspace>\file` reported MISSING while
    ///   `cmd /c type` on the same path printed its contents;
    /// * `GetLongPathNameW` — which walks a path component by component
    ///   through directory enumeration — failed, and with it
    ///   Git-for-Windows' `mingw_getcwd`, so any `git` process whose CWD sat
    ///   outside the workspace on the workspace's drive died with
    ///   `fatal: unable to get current working directory: No such file or
    ///   directory`. `git clone <source-outside-the-workspace>` spawns
    ///   exactly such a process (`git upload-pack`, CWD = the source repo).
    ///
    /// This was latent until the device map reached descendants
    /// (`9d5735213`): before that, only the directly launched child was
    /// bound, so every `git`/`cmd`/toolchain process the sandboxed shell
    /// spawned resolved the drive letter straight to the host volume and
    /// never consulted this adapter at all.
    ///
    /// A host directory that cannot be read is not an error: the guaranteed
    /// prefix component is still emitted, which degrades to exactly the old
    /// behaviour instead of failing the enumeration.
    fn list_branch_prefix_ghost(
        &self,
        branch_id: BranchId,
        depth: usize,
        dots: Option<&DotEntries>,
        marker: Option<&str>,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let prefix = self.branch_prefix_components(branch_id);
        // depth must be < prefix.len() — guarded by resolve_winfsp_path.
        let workspace_component = prefix.get(depth).map(String::as_str);
        let host_entries = self
            .ghost_host_path(branch_id, depth)
            .and_then(|host| Self::read_host_dir_entries(&host).ok())
            .unwrap_or_default();
        let entries = Self::merge_ghost_entries(host_entries, workspace_component);
        Self::emit_dir_entries_after(entries, dots, marker, buffer)
    }

    fn list_control_dir(
        &self,
        dots: Option<&DotEntries>,
        marker: Option<&str>,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        // One entry: the control file.
        Self::emit_dir_entries_after(
            vec![("control".to_string(), false, 0).into()],
            dots,
            marker,
            buffer,
        )
    }

    /// A branch or workspace directory, from the listing `opendir` fixed on
    /// the open handle.
    ///
    /// The listing is taken whole with `FsCore::readdir_snapshot` and paged
    /// by name, never by walking `FsCore::readdir`'s cursor: that cursor had
    /// already moved past the entry that did not fit in a full reply, so it
    /// was lost, and a restart from the beginning on the same handle found
    /// the cursor exhausted.  See [`Self::emit_dir_entries_after`].
    ///
    /// `dir` names the directory in a branch, whose entries are then listed
    /// with their file indexes ([`FsCore::child_identities_in_branch`]),
    /// computed once per handle and kept in `index_numbers`.
    fn list_branch_path(
        &self,
        handle: HandleId,
        dir: Option<(BranchId, &Path)>,
        index_numbers: &Mutex<Option<std::collections::HashMap<String, u64>>>,
        dots: Option<&DotEntries>,
        marker: Option<&str>,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let pid = self.get_client_pid();
        let mut entries: Vec<ListEntry> = self
            .core
            .readdir_snapshot(&pid, handle)
            .map_err(Self::map_fs_error)?
            .into_iter()
            .map(ListEntry::from)
            .collect();
        if let Some((branch_id, dir)) = dir {
            let mut cached = index_numbers.lock().unwrap_or_else(|e| e.into_inner());
            let indexes = cached.get_or_insert_with(|| {
                let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
                let identities = self.core.child_identities_in_branch(branch_id, &pid, dir, &names);
                names
                    .iter()
                    .zip(identities)
                    .map(|(name, id)| (name.to_string(), id.map_or(0, ObjectIdentity::file_index)))
                    .collect()
            });
            for entry in &mut entries {
                entry.index_number = indexes.get(&entry.name).copied().unwrap_or(0);
            }
        }
        Self::emit_dir_entries_after(entries, dots, marker, buffer)
    }

    /// The file index WinFsp reports for the object `branch_path` names in a
    /// branch (`FSP_FSCTL_FILE_INFO::IndexNumber`; `ObjectIdentity`,
    /// `Local-Sandboxing-on-Windows.md` § 5.8 "File identity"); 0 when it
    /// has none.
    fn branch_index_number(&self, branch_id: BranchId, pid: &PID, branch_path: &Path) -> u64 {
        self.core
            .object_identity_in_branch(branch_id, pid, branch_path)
            .ok()
            .flatten()
            .map_or(0, ObjectIdentity::file_index)
    }

    /// What an open of a branch-prefix ghost directory reports: the host
    /// directory it passes through — its attributes, times and file index
    /// ([`Self::passthrough_file_info`]), as for every host object the
    /// volume passes through (`Local-Sandboxing-on-Windows.md` § 1.2). A
    /// plain directory with no times when the host cannot be asked.
    ///
    /// Until 2026-10-09 a ghost reported no times at all (1601-01-01),
    /// which the `..` entry of a workspace's top directory — the ghost
    /// above it — then carried.
    fn ghost_file_info(&self, branch_id: BranchId, depth: usize) -> FileInfo {
        match self
            .ghost_host_path(branch_id, depth)
            .and_then(|host| Self::host_object(&host).ok())
        {
            Some((meta, tag)) => Self::passthrough_file_info(&meta, tag),
            None => FileInfo {
                file_attributes: FILE_ATTRIBUTE_DIRECTORY,
                ..FileInfo::default()
            },
        }
    }

    /// What `GetFileInfo` reports for the object `resolved` names through the
    /// open `context` — **the record an open reports**, which the `.` entry
    /// of a listing through the open reports too ([`Self::dot_entries`]).
    fn object_file_info(
        &self,
        context: &FileContext,
        resolved: ResolvedPath,
    ) -> WinFspResult<FileInfo> {
        // Every object but a passthrough one reports the identity taken when
        // the handle was opened (`FileContext::index_number`).
        let mut file_info = FileInfo {
            index_number: context.index_number,
            ..FileInfo::default()
        };
        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(file_info)
            }
            ResolvedPath::ControlFile => {
                file_info.file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                Ok(file_info)
            }
            // The workspace is the drive's root: the branch's own root.
            ResolvedPath::BranchRoot(branch_id)
                if self.branch_prefix_components(branch_id).is_empty() =>
            {
                file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(file_info)
            }
            ResolvedPath::BranchRoot(branch_id) => Ok(self.ghost_file_info(branch_id, 0)),
            ResolvedPath::BranchPrefixGhost(branch_id, depth) => {
                Ok(self.ghost_file_info(branch_id, depth))
            }
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                // A passthrough object is read through the adapter's handle
                // on it, which answers for the open's object whatever has
                // become of its name (a delete pending on it, a rename on
                // the host); an open made without one, by name.
                let held = context.passthrough.as_ref().and_then(|pt| {
                    pt.with_host_handle(|h| {
                        win_host_object::query_handle(h).map(|object| {
                            let tag = reparse::link_tag_of(object.attributes, object.reparse_tag);
                            (object, tag)
                        })
                    })
                });
                let (meta, tag) = match held {
                    Some(result) => result.map_err(|e| Self::passthrough_io_error(&e))?,
                    None => {
                        let host = self
                            .passthrough_host_path(branch_id, &rel)
                            .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                        Self::host_object(&host)
                            .map_err(|e| Self::passthrough_path_error(&e, &host))?
                    }
                };
                Ok(Self::passthrough_file_info(&meta, tag))
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = match Self::branch_open(context) {
                    Some(handle) => {
                        self.core.getattr_by_handle(branch_id, &pid, handle, &branch_path)
                    }
                    None => self.core.getattr_in_branch(branch_id, &pid, &branch_path),
                }
                .map_err(AgentHarborFsWinFsp::map_fs_error)?;
                let mut file_info = self.branch_file_info(branch_id, &pid, &branch_path, &attrs);
                file_info.index_number = context.index_number;
                Ok(file_info)
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?;
                let mut file_info = self.convert_file_info(&attrs);
                file_info.index_number = context.index_number;
                Ok(file_info)
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    /// What a query of the object `resolved` names **by name** reports
    /// (`GetDirInfoByName`) — what an open of it would — which the `..`
    /// entry of a listing reports for the parent ([`Self::dot_entries`]).
    fn named_object_file_info(&self, resolved: ResolvedPath) -> WinFspResult<FileInfo> {
        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                Ok(FileInfo {
                    file_attributes: FILE_ATTRIBUTE_DIRECTORY,
                    ..FileInfo::default()
                })
            }
            ResolvedPath::BranchRoot(branch_id)
                if self.branch_prefix_components(branch_id).is_empty() =>
            {
                let pid = self.get_client_pid();
                Ok(FileInfo {
                    file_attributes: FILE_ATTRIBUTE_DIRECTORY,
                    index_number: self.branch_index_number(branch_id, &pid, Path::new("/")),
                    ..FileInfo::default()
                })
            }
            ResolvedPath::BranchRoot(branch_id) => Ok(self.ghost_file_info(branch_id, 0)),
            ResolvedPath::BranchPrefixGhost(branch_id, depth) => {
                Ok(self.ghost_file_info(branch_id, depth))
            }
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                let host = self
                    .passthrough_host_path(branch_id, &rel)
                    .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                let (meta, tag) = Self::host_object(&host)
                    .map_err(|e| Self::passthrough_path_error(&e, &host))?;
                Ok(Self::passthrough_file_info(&meta, tag))
            }
            ResolvedPath::ControlFile => Ok(FileInfo {
                file_attributes: FILE_ATTRIBUTE_ARCHIVE,
                ..FileInfo::default()
            }),
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?;
                let mut file_info = self.branch_file_info(branch_id, &pid, &branch_path, &attrs);
                file_info.index_number = self.branch_index_number(branch_id, &pid, &branch_path);
                Ok(file_info)
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?;
                Ok(self.convert_file_info(&attrs))
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    /// What `..` reports on the host volume the directory `resolved` names
    /// is on ([`DotDotRecord::for_file_system`]): for a branch object, the
    /// volume of the drive the branch stands for — the volume a program
    /// compares it with — and for a host object passed through, its own.
    /// [`DotDotRecord::Parent`] for the mount's own directories, and when
    /// the volume cannot be asked ([`win_host_object::dot_dot_record`]).
    fn dot_dot_record(&self, resolved: &ResolvedPath) -> DotDotRecord {
        let host = match resolved {
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                self.passthrough_host_path(*branch_id, rel)
            }
            ResolvedPath::BranchPath(branch_id, _)
            | ResolvedPath::BranchPrefixGhost(branch_id, _)
            | ResolvedPath::BranchRoot(branch_id) => self.branch_drive_root(*branch_id),
            _ => None,
        };
        host.map_or(DotDotRecord::Parent, |host| {
            win_host_object::dot_dot_record(&host)
        })
    }

    /// The `.` and `..` entries of a listing through `context` of the
    /// directory `resolved` names — `None` for a volume root's, which holds
    /// neither: the mount's root, and the branch root a redirected drive
    /// letter's root is (`agentharborfs_proto::dot_entries`).
    ///
    /// `.` reports what an open of the directory reports — through this
    /// open, so a directory another open removed or renamed reports itself
    /// ([`Self::object_file_info`]). `..` reports what a query of its
    /// parent by name reports ([`Self::named_object_file_info`]): the parent
    /// of the name the directory has now (`listed_at`, a branch directory's
    /// current path, when it still has one), else of the name it was opened
    /// by — or, on a ReFS volume, the directory's own record without a file
    /// id, as ReFS reports it ([`Self::dot_dot_record`]). A parent that
    /// cannot be asked about (removed too, or not to be listed) is reported
    /// as ReFS reports one, so that the listing — of the directory, which
    /// is there — does not fail for it.
    ///
    /// NTFS reports the `..` of a directory removed while it is open as its
    /// own `$Extend\$Deleted` directory, where it moved the object; no other
    /// volume has one, and such a listing reports the parent the directory
    /// was removed from instead (`Local-Sandboxing-on-Windows.md` § 5.8
    /// "Directory listings").
    fn dot_entries(
        &self,
        context: &FileContext,
        resolved: &ResolvedPath,
        listed_at: Option<&Path>,
    ) -> WinFspResult<Option<DotEntries>> {
        let is_volume_root = matches!(resolved, ResolvedPath::Root | ResolvedPath::BranchRoot(_));
        if !dot_entries::lists_dot_entries(is_volume_root) {
            return Ok(None);
        }
        let dot = self.object_file_info(context, resolved.clone())?;
        let without_id = FileInfo {
            index_number: 0,
            ..dot.clone()
        };
        let dot_dot = match self.dot_dot_record(resolved) {
            DotDotRecord::DirectoryWithoutId => without_id,
            DotDotRecord::Parent => {
                let parent = match resolved {
                    ResolvedPath::BranchPath(branch_id, opened_at)
                        if opened_at.parent().is_some() =>
                    {
                        listed_at
                            .unwrap_or(opened_at)
                            .parent()
                            .map(|dir| ResolvedPath::BranchPath(*branch_id, dir.to_path_buf()))
                    }
                    _ => Self::context_virtual_path(context).parent().map(|dir| {
                        resolve_winfsp_path(dir, |id| self.branch_prefix_components(id))
                    }),
                };
                parent
                    .filter(|parent| self.deny_if_blacklisted(parent).is_ok())
                    .and_then(|parent| self.named_object_file_info(parent).ok())
                    .unwrap_or(without_id)
            }
        };
        Ok(Some(DotEntries { dot, dot_dot }))
    }

    /// The body of `ReadDirectory`: the reply to a listing through
    /// `context` of the entries after `marker`
    /// ([`Self::emit_dir_entries_after`]).
    fn list_directory(
        &self,
        context: &FileContext,
        marker: Option<&str>,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let virtual_path = Self::context_virtual_path(context);
        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        // M3: Blacklisted read-time enforcement — enumeration of a
        // blacklisted directory must fail, and no entries may leak.  We
        // deny before we synthesize any DirInfo bytes into the buffer.
        self.deny_if_blacklisted(&resolved)?;
        // Where the directory a branch handle lists is named now (the core
        // lists its own directory, wherever another open moved it); `None`
        // once another open removed it, which lists nothing.
        let listed_at = match (&resolved, context.handle_id) {
            (ResolvedPath::BranchPath(branch_id, branch_path), Some(handle))
                if !context.link_node =>
            {
                let pid = self.get_client_pid();
                self.core
                    .handle_path_in_branch(*branch_id, &pid, handle, branch_path)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?
            }
            _ => None,
        };
        // `.` and `..` lead the listing: they are asked for only by the reply
        // that may carry them — the first, or the one after either — and
        // every later reply resumes by name past them alike
        // ([`dot_entries::resume_after`]).
        let dots = if matches!(marker, None | Some(dot_entries::DOT | dot_entries::DOT_DOT)) {
            self.dot_entries(context, &resolved, listed_at.as_deref())?
        } else {
            None
        };
        let dots = dots.as_ref();
        match resolved {
            ResolvedPath::Root => self.list_virtual_root(marker, buffer),
            ResolvedPath::BranchesContainer => self.list_branches(dots, marker, buffer),
            ResolvedPath::ControlDir => self.list_control_dir(dots, marker, buffer),
            ResolvedPath::BranchPrefixGhost(branch_id, depth) => {
                self.list_branch_prefix_ghost(branch_id, depth, dots, marker, buffer)
            }
            ResolvedPath::BranchPassthrough(..) => {
                let pt = context
                    .passthrough
                    .as_ref()
                    .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                Self::list_passthrough_dir(pt, dots, marker, buffer)
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // With a non-empty workspace prefix, the branch root is
                // itself a depth-0 ghost dir: list the prefix chain plus
                // the drive root's other (read-only passthrough) entries,
                // and skip the AgentHarborFS readdir. A drive's root lists
                // no `.` and `..` (`dots` is `None`).
                if !self.branch_prefix_components(branch_id).is_empty() {
                    return self.list_branch_prefix_ghost(branch_id, 0, dots, marker, buffer);
                }
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                self.list_branch_path(
                    handle,
                    Some((branch_id, Path::new("/"))),
                    &context.listing_index_numbers,
                    dots,
                    marker,
                    buffer,
                )
            }
            // A directory link node opened as itself lists as empty but for
            // `.` and `..`, as an NTFS or ReFS junction opened as itself
            // does (M4).
            ResolvedPath::BranchPath(_, _) if context.link_node => {
                Self::emit_dir_entries_after(Vec::new(), dots, marker, buffer)
            }
            ResolvedPath::BranchPath(branch_id, _) => {
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                // Its entries' identities are asked for where the directory
                // is named now.
                self.list_branch_path(
                    handle,
                    listed_at.as_deref().map(|dir| (branch_id, dir)),
                    &context.listing_index_numbers,
                    dots,
                    marker,
                    buffer,
                )
            }
            ResolvedPath::WorkspacePath(_) => {
                let handle =
                    context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                self.list_branch_path(
                    handle,
                    None,
                    &context.listing_index_numbers,
                    dots,
                    marker,
                    buffer,
                )
            }
            _ => Err(FspError::NTSTATUS(STATUS_NOT_A_DIRECTORY)),
        }
    }

    /// The path `context` was opened by, rooted (`\branches\<id>\…`), as
    /// `resolve_winfsp_path` takes it.
    fn context_virtual_path(context: &FileContext) -> PathBuf {
        PathBuf::from(if context.path.starts_with('\\') {
            context.path.clone()
        } else {
            format!("\\{}", context.path)
        })
    }
}

#[cfg(target_os = "windows")]
impl FileSystemContext for AgentHarborFsWinFsp {
    type FileContext = FileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> WinFspResult<FileSecurity> {
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        // Counted before the blacklist check so a denied probe still shows
        // up as adapter traffic: the cost of serving it was already paid,
        // and hiding denials would understate the mount's load.
        let _t = op_counters::timed(op_counters::Op::GetSecurityByName);
        op_counters::record_classified(
            op_counters::Op::GetSecurityByName,
            op_counters::Op::GetSecurityByNamePassthrough,
            op_counters::Op::GetSecurityByNameOverlay,
            matches!(resolved, ResolvedPath::BranchPassthrough(..)),
        );
        // Attribute this callback's *time* to the same class, not just
        // its count -- see `OpTimer::attribute`.
        if let Some(t) = &_t {
            t.attribute(if matches!(resolved, ResolvedPath::BranchPassthrough(..)) {
                op_counters::Op::GetSecurityByNamePassthrough
            } else {
                op_counters::Op::GetSecurityByNameOverlay
            });
        }
        // Escape census: attribute this operation to the object it named,
        // so the § 5.8 device map's pass-through traffic is enumerable by
        // path rather than only countable in aggregate.  See the
        // `op_counters::census` module docs.
        op_counters::census::record_named(
            op_counters::census::CensusOp::GetSecurityByName,
            &path,
            matches!(resolved, ResolvedPath::BranchPassthrough(..)),
        );
        // Windows-Sandbox-Transparency M4: a path that passes THROUGH a link
        // is answered with `STATUS_REPARSE` (winfsp.h, `GetSecurityByName`),
        // found by WinFsp's own `FspFileSystemFindReparsePoint` walk (the
        // `reparse_point_resolver`, which asks `get_reparse_point_by_name`
        // about each component).  WinFsp then resolves the link and the
        // access comes back under the target's own name — through the
        // caller's § 5.8 device map for an absolute target — and is
        // classified there.  The cheap `path_crosses_link` test keeps that
        // walk off every lookup that crosses no link.
        if self.path_crosses_link(&resolved) {
            if let Some(security) = reparse_point_resolver(file_name) {
                return Ok(security);
            }
        }
        // M3: Blacklisted read-time enforcement (spec §5.2 row 5).  Deny
        // before we hand any attributes back — otherwise a probing agent
        // could enumerate the presence + type of a blacklisted target from
        // the `FileSecurity.attributes` value alone.
        self.deny_if_blacklisted(&resolved)?;
        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: FILE_ATTRIBUTE_DIRECTORY,
                })
            }
            ResolvedPath::BranchRoot(_) | ResolvedPath::BranchPrefixGhost(_, _) => {
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: FILE_ATTRIBUTE_DIRECTORY,
                })
            }
            // A link as the final component reports
            // `FILE_ATTRIBUTE_REPARSE_POINT`: WinFsp then resolves it for an
            // open that follows links and opens the link itself for one with
            // `FILE_OPEN_REPARSE_POINT` (`FspAccessCheckEx`).
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(|e| self.map_branch_fs_error(branch_id, &pid, &branch_path, e))?;
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: self
                        .branch_file_info(branch_id, &pid, &branch_path, &attrs)
                        .file_attributes,
                })
            }
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                let host = self
                    .passthrough_host_path(branch_id, &rel)
                    .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                let (meta, tag) = Self::host_object(&host)
                    .map_err(|e| Self::passthrough_path_error(&e, &host))?;
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: host_object_access_attributes(
                        meta.attributes,
                        Self::host_is_dir(&meta),
                        tag,
                    ),
                })
            }
            ResolvedPath::ControlFile => Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: 0,
                attributes: FILE_ATTRIBUTE_ARCHIVE,
            }),
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?;
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: if attrs.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_ARCHIVE
                    },
                })
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_info: &mut OpenFileInfo,
    ) -> WinFspResult<Self::FileContext> {
        let path = Self::to_virtual_path(file_name);
        // Tell WinFsp the case-preserved canonical name.  Without this
        // call, WinFsp's kernel driver keeps its own uppercase
        // canonical form (a side effect of `CaseSensitiveSearch=0` in
        // VolumeParams) and later dispatches — notably the source name
        // of a rename IRP — arrive at us as ALL-CAPS (`\FILE1.TXT`)
        // even though the file was created and opened in lowercase.
        // AgentHarborFS core does a case-sensitive path lookup, so those
        // uppercase paths dead-end in `NotFound` and every
        // `MoveFile`/`std::fs::rename` on the mount fails with
        // ERROR_FILE_NOT_FOUND.  See `memfs-winfsp-rs`, which does the
        // same call for every case-insensitive open.
        Self::set_normalized_open_name(file_info, file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        let _t = op_counters::timed(op_counters::Op::Open);
        op_counters::record_classified(
            op_counters::Op::Open,
            op_counters::Op::OpenPassthrough,
            op_counters::Op::OpenOverlay,
            matches!(resolved, ResolvedPath::BranchPassthrough(..)),
        );
        // Attribute this callback's *time* to the same class, not just
        // its count -- see `OpTimer::attribute`.
        if let Some(t) = &_t {
            t.attribute(if matches!(resolved, ResolvedPath::BranchPassthrough(..)) {
                op_counters::Op::OpenPassthrough
            } else {
                op_counters::Op::OpenOverlay
            });
        }
        op_counters::record_watched(op_counters::Op::OpenWatched, &path.to_string_lossy());
        op_counters::census::record_named(
            op_counters::census::CensusOp::Open,
            &path,
            matches!(resolved, ResolvedPath::BranchPassthrough(..)),
        );
        // M3: Blacklisted read-time enforcement.  We deny unconditionally
        // (regardless of read/write intent — see M3 brief) so no handle to
        // a blacklisted target ever escapes, whether the caller asked for
        // read only, write only, or read + write access.
        self.deny_if_blacklisted(&resolved)?;
        // M4: ReadOnlyPassthrough write-deny.  Unlike the Blacklisted
        // deny above, this one is CONDITIONAL on the caller asking for
        // write access — a read-only `open` of a ROPassthrough target
        // must still succeed (that's the whole point of the class).
        // The `granted_access` bits mirror the ones used by
        // [`convert_open_options`] to derive `OpenOptions.write`.
        let granted = granted_access;
        let write_intent = (granted & FILE_WRITE_DATA) != 0 || (granted & FILE_APPEND_DATA) != 0;
        if write_intent {
            self.deny_if_readonly_write(&resolved)?;
        }
        match resolved {
            ResolvedPath::Root | ResolvedPath::BranchesContainer | ResolvedPath::ControlDir => {
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    link_node: false,
                    passthrough: None,
                    // The mount's own namespace, which no sandboxed program
                    // reaches through a redirected drive.
                    index_number: 0,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::BranchPrefixGhost(branch_id, depth) => {
                // The host directory the ghost passes through, as
                // `GetFileInfo` reports it.
                let info = self.ghost_file_info(branch_id, depth);
                let index_number = info.index_number;
                *file_info.as_mut() = info;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    link_node: false,
                    passthrough: None,
                    index_number,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // When the workspace prefix is non-empty, the branch
                // root is itself a ghost directory whose sole entry is
                // the first prefix component.  Hand back a virtual
                // (handle-less) directory context so `read_directory`
                // can synthesize the listing.
                if !self.branch_prefix_components(branch_id).is_empty() {
                    let info = self.ghost_file_info(branch_id, 0);
                    let index_number = info.index_number;
                    *file_info.as_mut() = info;
                    return Ok(FileContext {
                        handle_id: None,
                        path: file_name.to_string_lossy(),
                        is_dir: true,
                        link_node: false,
                        passthrough: None,
                        index_number,
                        listing_index_numbers: Default::default(),
                    });
                }

                let pid = self.get_client_pid();
                let handle_id = self
                    .core
                    .opendir_in_branch(branch_id, &pid, Path::new("/"))
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?;

                let index_number = self.branch_index_number(branch_id, &pid, Path::new("/"));
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                file_info.as_mut().index_number = index_number;
                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: true,
                    link_node: false,
                    passthrough: None,
                    index_number,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(|e| self.map_branch_fs_error(branch_id, &pid, &branch_path, e))?;
                let info = self.branch_file_info(branch_id, &pid, &branch_path, &attrs);
                if attrs.is_symlink {
                    // The link node itself (M4): WinFsp resolves a link for an
                    // open that follows it before `Open` is called, so an open
                    // reaching here names the link — `FILE_OPEN_REPARSE_POINT`,
                    // or a kernel-mode open, which WinFsp does not resolve
                    // either.  No `FsCore` handle: there is no data to serve.
                    let is_dir = info.file_attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                    let index_number = self.branch_index_number(branch_id, &pid, &branch_path);
                    *file_info.as_mut() = info;
                    file_info.as_mut().index_number = index_number;
                    return Ok(FileContext {
                        handle_id: None,
                        path: file_name.to_string_lossy(),
                        is_dir,
                        link_node: true,
                        passthrough: None,
                        index_number,
                        listing_index_numbers: Default::default(),
                    });
                }
                *file_info.as_mut() = info;

                let handle_id = if attrs.is_dir {
                    self.core
                        .opendir_in_branch(branch_id, &pid, &branch_path)
                        .map_err(AgentHarborFsWinFsp::map_fs_error)?
                } else {
                    let opts = Self::convert_open_options(
                        create_options,
                        granted_access,
                        self.current_share_access(),
                    );
                    self.core
                        .open_in_branch(branch_id, &pid, &branch_path, &opts)
                        .map_err(AgentHarborFsWinFsp::map_fs_error)?
                };
                // Asked after the open, which copies a lower-layer file up:
                // the copy keeps the lower object's identity unless that
                // object has other names (`ObjectIdentity`).
                let index_number = self.branch_index_number(branch_id, &pid, &branch_path);
                file_info.as_mut().index_number = index_number;

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    link_node: false,
                    passthrough: None,
                    index_number,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                // Spec §5.2 rows 3 and 4.  `deny_if_readonly_write` above
                // has already rejected a write-intent open of a row-3
                // (read-only) target, so a write-capable handle here can
                // only be a row-4 `--mount-rw` carve-out.
                let host = self
                    .passthrough_host_path(branch_id, &rel)
                    .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                let (meta, tag) = Self::host_object(&host)
                    .map_err(|e| Self::passthrough_path_error(&e, &host))?;
                let is_dir = Self::host_is_dir(&meta);
                *file_info.as_mut() = Self::passthrough_file_info(&meta, tag);
                // Only ask the host for write access when the caller asked
                // for it AND policy allows it: requesting write
                // unconditionally would fail every read of a
                // read-only-on-disk carve-out file.
                let wants_write = (granted_access & (FILE_WRITE_DATA | FILE_APPEND_DATA)) != 0;
                let writable = self.passthrough_is_writable_carveout(branch_id, &rel);
                // A host link (M4) is opened as itself, never followed: WinFsp
                // resolves a link before `Open` for an open that follows it,
                // so one reaching here names the link (see the `BranchPath`
                // arm).  Following it on the host would reach its target
                // without that target being classified.
                let link_flags = if tag != 0 {
                    FILE_FLAG_OPEN_REPARSE_POINT
                } else {
                    0
                };
                let passthrough = if writable {
                    // A writable carve-out object is held by a host handle
                    // that can carry a delete ([`open_carveout_handle`]).
                    let handle = open_carveout_handle(&host, is_dir, wants_write, link_flags, None)
                        .map_err(|e| Self::passthrough_path_error(&e, &host))?;
                    PassthroughContext::carveout(
                        host,
                        is_dir,
                        handle,
                        create_options & FILE_DELETE_ON_CLOSE != 0,
                        granted_access,
                    )
                } else {
                    // A read-only object is held by a host handle too, so the
                    // open keeps its object whatever the host does to its
                    // name meanwhile: a rename, a delete, another object
                    // made at the name ([`open_host_handle`]).
                    let handle = open_host_handle(&host, is_dir, false, false, link_flags, None)
                        .map_err(|e| Self::passthrough_io_error(&e))?;
                    let (file, dir) = if is_dir {
                        (None, Some(handle))
                    } else {
                        (Some(handle), None)
                    };
                    PassthroughContext {
                        host_path: host,
                        file: Mutex::new(file),
                        dir: Mutex::new(dir),
                        writable,
                        delete_on_close: false,
                        granted_access,
                    }
                };
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir,
                    link_node: false,
                    passthrough: Some(passthrough),
                    index_number: meta.file_index,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::ControlFile => {
                info!(path = %file_name.to_string_lossy(), "opening control file");
                file_info.as_mut().file_attributes = FILE_ATTRIBUTE_ARCHIVE;
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: false,
                    link_node: false,
                    passthrough: None,
                    index_number: 0,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                let handle_id = if attrs.is_dir {
                    self.core.opendir(&pid, &ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?
                } else {
                    let opts = Self::convert_open_options(
                        create_options,
                        granted_access,
                        self.current_share_access(),
                    );
                    self.core
                        .open(&pid, &ws_path, &opts)
                        .map_err(AgentHarborFsWinFsp::map_fs_error)?
                };

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    link_node: false,
                    passthrough: None,
                    // The mount's default workspace, outside every branch: no
                    // sandboxed program reaches it through a redirected drive.
                    index_number: 0,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::NotFound => Self::fs_not_found(),
        }
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: FILE_ACCESS_RIGHTS,
        file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> WinFspResult<Self::FileContext> {
        let _t = op_counters::timed(op_counters::Op::Create);
        op_counters::record(op_counters::Op::Create);
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        let is_dir_create = (file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        // Seed WinFsp's canonical name cache with the case-preserved
        // path (see the identical call in `open`).  Skipping this
        // would leak the driver's ALL-CAPS canonicalization into every
        // subsequent rename IRP, breaking `std::fs::rename` after
        // create.
        Self::set_normalized_open_name(file_info, file_name);
        op_counters::census::record_named(
            op_counters::census::CensusOp::Create,
            &path,
            matches!(resolved, ResolvedPath::BranchPassthrough(..)),
        );

        // M4: WinFsp's `create` handler is only invoked for an open that
        // creates the target (`FILE_CREATE`, and `FILE_OPEN_IF`,
        // `FILE_OVERWRITE_IF` or `FILE_SUPERSEDE` when it does not exist) —
        // the FSD dispatches an open of an existing target to `open`, and
        // an overwriting one to `open` followed by `overwrite`.  So every
        // `create` invocation is unconditionally a WRITE and gets the
        // ReadOnlyPassthrough deny.
        self.deny_if_readonly_write(&resolved)?;

        match resolved {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let handle_id = if is_dir_create {
                    self.core
                        .mkdir_in_branch(branch_id, &pid, &branch_path, 0o755)
                        .map_err(|e| self.map_branch_fs_error(branch_id, &pid, &branch_path, e))?;
                    self.core
                        .opendir_in_branch(branch_id, &pid, &branch_path)
                        .map_err(AgentHarborFsWinFsp::map_fs_error)?
                } else {
                    let mut opts = Self::convert_open_options(
                        create_options,
                        granted_access,
                        self.current_share_access(),
                    );
                    opts.create = true;
                    self.core
                        .create_in_branch(branch_id, &pid, &branch_path, &opts)
                        .map_err(|e| self.map_branch_fs_error(branch_id, &pid, &branch_path, e))?
                };

                let attrs = self
                    .core
                    .getattr_in_branch(branch_id, &pid, &branch_path)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);
                let index_number = self.branch_index_number(branch_id, &pid, &branch_path);
                file_info.as_mut().index_number = index_number;

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    link_node: false,
                    passthrough: None,
                    index_number,
                    listing_index_numbers: Default::default(),
                })
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                let pid = self.get_client_pid();
                let handle_id = if is_dir_create {
                    self.core
                        .mkdir(&pid, &ws_path, 0o755)
                        .map_err(AgentHarborFsWinFsp::map_fs_error)?;
                    self.core.opendir(&pid, &ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?
                } else {
                    let mut opts = Self::convert_open_options(
                        create_options,
                        granted_access,
                        self.current_share_access(),
                    );
                    opts.create = true;
                    self.core
                        .create(&pid, &ws_path, &opts)
                        .map_err(AgentHarborFsWinFsp::map_fs_error)?
                };

                let attrs =
                    self.core.getattr(&pid, &ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?;
                *file_info.as_mut() = self.convert_file_info(&attrs);

                Ok(FileContext {
                    handle_id: Some(handle_id),
                    path: file_name.to_string_lossy(),
                    is_dir: attrs.is_dir,
                    link_node: false,
                    passthrough: None,
                    index_number: 0,
                    listing_index_numbers: Default::default(),
                })
            }
            // Spec §5.2 row 4, "Persistent carve-out (opt-in)": creation
            // inside a `--mount-rw` target goes straight to the host and
            // survives teardown.  `deny_if_readonly_write` above already
            // refused every non-carve-out passthrough path, so reaching
            // here means policy permits the write.
            ResolvedPath::BranchPassthrough(branch_id, rel) => {
                let host = self
                    .passthrough_host_path(branch_id, &rel)
                    .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                // The object is created with the attributes the open names
                // (read-only, hidden, …: the settable ones), as on the host.
                let requested =
                    file_attributes & FILE_ATTRIBUTE_VALID_SET_FLAGS & !FILE_ATTRIBUTE_NORMAL;
                let handle = if is_dir_create {
                    std::fs::create_dir(&host)
                        .map_err(|e| Self::passthrough_path_error(&e, &host))?;
                    if requested != 0 {
                        set_host_basic_info(&host, requested, [0; 4])?;
                    }
                    open_carveout_handle(&host, true, false, 0, None)
                        .map_err(|e| Self::passthrough_path_error(&e, &host))?
                } else {
                    // `create` makes a new file and never opens an existing
                    // one: WinFsp dispatches an exclusive create
                    // (`FILE_CREATE`, `CreateFileW`'s `CREATE_NEW`) here
                    // whether or not the target exists, and expects
                    // `STATUS_OBJECT_NAME_COLLISION` when it does
                    // (<https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>,
                    // `Create`); the other creating dispositions reach it
                    // only after `open` found nothing, and a host file
                    // another process made since is equally a collision.
                    // Opening it truncated instead let an exclusive create
                    // of an existing carve-out file succeed, truncating it
                    // and reporting `FILE_CREATED`.
                    open_carveout_handle(&host, false, true, 0, Some(requested))
                        .map_err(|e| Self::passthrough_path_error(&e, &host))?
                };
                let (meta, tag) = Self::host_object_of_handle(&handle)
                    .map_err(|e| Self::passthrough_io_error(&e))?;
                *file_info.as_mut() = Self::passthrough_file_info(&meta, tag);
                Ok(FileContext {
                    handle_id: None,
                    path: file_name.to_string_lossy(),
                    is_dir: is_dir_create,
                    link_node: false,
                    passthrough: Some(PassthroughContext::carveout(
                        host,
                        is_dir_create,
                        handle,
                        create_options & FILE_DELETE_ON_CLOSE != 0,
                        granted_access,
                    )),
                    index_number: meta.file_index,
                    listing_index_numbers: Default::default(),
                })
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    /// Overwrite the existing file `context` is open on: truncate it and set
    /// its attributes, as WinFsp's `Overwrite` asks
    /// (<https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>).
    ///
    /// WinFsp serves an open of an EXISTING file with an overwriting
    /// disposition — `FILE_SUPERSEDE`, `FILE_OVERWRITE`, `FILE_OVERWRITE_IF`,
    /// i.e. `CreateFileW`'s `CREATE_ALWAYS` and `TRUNCATE_EXISTING` and
    /// `cmd`'s `>` — as an `Open` followed by this call; `Create` only ever
    /// sees a file that does not exist yet. The `winfsp` crate registers
    /// `OverwriteEx`, whose default answers `STATUS_INVALID_DEVICE_REQUEST`,
    /// so until 2026-10-05 every such open failed `ERROR_INVALID_FUNCTION`
    /// ("Incorrect function.") on every file the adapter served
    /// (`Local-Sandboxing-on-Windows.md` § 1.2).
    ///
    /// The object keeps its identity — an overwrite empties a file, it does
    /// not make a new one — and its class decides what happens, as for
    /// every other write (§ 5.2):
    ///
    ///  * a writable carve-out (row 4): the host file itself, through a
    ///    handle with write access ([`overwrite_host_file`]), with the
    ///    replace-or-merge attribute rule and NTFS's refusal to replace a
    ///    hidden or system file with an open that does not name those
    ///    attributes;
    ///  * read-only passthrough (row 3) and blacklisted (row 5) objects:
    ///    `STATUS_ACCESS_DENIED`, the error every other write there gets.
    ///    An overwriting open normally fails earlier, in `Open`, because
    ///    WinFsp grants it `FILE_WRITE_DATA`; a `FILE_SUPERSEDE` open is
    ///    granted `DELETE` instead and arrives here;
    ///  * a branch object (row 1): truncated in the branch's upper layer
    ///    (the open has already copied it up). A branch object has no
    ///    stored attributes — it reports `FILE_ATTRIBUTE_ARCHIVE`, as
    ///    `Create` and `SetBasicInfo` treat it — so the attribute rule has
    ///    nothing to replace or merge; a link node opened as itself has no
    ///    data, and is left as it is.
    ///
    /// `AllocationSize` is advisory and not applied (WinFsp's `passthrough`
    /// sample does the same); extended attributes (`extra_buffer`, the
    /// `OverwriteEx` EA buffer) are not supported on this volume, as in
    /// `Create`.
    fn overwrite(
        &self,
        context: &Self::FileContext,
        file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
        replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::Overwrite);
        op_counters::record(op_counters::Op::Overwrite);
        // § 5.2: an overwrite is a write. Read-only passthrough and
        // blacklisted objects are refused before anything is touched.
        self.deny_if_readonly_write_by_context_path(&context.path)?;
        if context.is_dir {
            return Err(FspError::NTSTATUS(STATUS_FILE_IS_A_DIRECTORY));
        }
        if let Some(ref pt) = context.passthrough {
            if !pt.writable {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
            }
            {
                let mut slot = pt
                    .file
                    .lock()
                    .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                // The open asked the host only for the access the caller was
                // granted, which for `FILE_SUPERSEDE` is `DELETE`, not
                // `FILE_WRITE_DATA`; the carve-out's policy allows writing,
                // so this handle is reopened with write access (and keeps
                // it — WinFsp still checks every later request against the
                // caller's granted access). `FILE_FLAG_OPEN_REPARSE_POINT`:
                // a link is opened as itself, as `Open` opened it. It asks
                // for `DELETE` as the handle it replaces did
                // ([`open_carveout_handle`]).
                let handle = open_carveout_handle(
                    &pt.host_path,
                    false,
                    true,
                    FILE_FLAG_OPEN_REPARSE_POINT,
                    None,
                )
                .map_err(|e| Self::passthrough_path_error(&e, &pt.host_path))?;
                overwrite_host_file(&handle, file_attributes, replace_file_attributes)?;
                *slot = Some(handle);
            }
            return self.get_file_info(context, file_info);
        }
        if !context.link_node {
            let pid = self.get_client_pid();
            match self.resolve_context_path(&context.path) {
                ResolvedPath::BranchPath(branch_id, branch_path) => self
                    .core
                    .truncate_in_branch(branch_id, &pid, &branch_path, 0)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?,
                ResolvedPath::WorkspacePath(ws_path) => self
                    .core
                    .truncate(&pid, &ws_path, 0)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?,
                // The control file and the virtual containers hold no data
                // an open could replace.
                _ => return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
            }
        }
        self.get_file_info(context, file_info)
    }

    /// The last cleanup of an object a program deleted carries
    /// `FspCleanupDelete` — WinFsp counts the opens of the object and keeps
    /// the delete with it, so the open whose cleanup this is need not be the
    /// one that asked (<https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>,
    /// `Cleanup`).
    ///
    /// A writable carve-out object is deleted here, on the host: its name
    /// goes as this cleanup returns, though handles of the adapter's other
    /// opens whose `Close` has not come yet still hold it
    /// ([`win_host_object::unlink_at_close`]). A `FILE_DELETE_ON_CLOSE` open
    /// of one marks it for deletion at its own cleanup, as NTFS does: from
    /// then the object is delete-pending while another open holds it. Every
    /// other object is removed at the `close` of the open whose cleanup
    /// carried the delete.
    fn cleanup(&self, context: &Self::FileContext, file_name: Option<&U16CStr>, flags: u32) {
        let _t = op_counters::timed(op_counters::Op::Cleanup);
        op_counters::record(op_counters::Op::Cleanup);
        let delete = FspCleanupFlags::FspCleanupDelete.is_flagged(flags);
        if let Some(ref pt) = context.passthrough {
            if pt.writable {
                Self::cleanup_carveout(pt, delete);
            }
            return;
        }
        if delete {
            // The name WinFsp reports the object by now: another open may
            // have renamed it since this one opened it.
            let name = file_name.map(U16CStr::to_string_lossy);
            self.remove_at_cleanup(context, name.as_deref().unwrap_or(&context.path));
        }
    }

    fn close(&self, context: Self::FileContext) {
        let _t = op_counters::timed(op_counters::Op::Close);
        op_counters::record(op_counters::Op::Close);
        if let Some(handle_id) = context.handle_id {
            let pid = self.get_client_pid();
            if let Err(err) = self.core.close(&pid, handle_id) {
                error!(?err, "failed to close handle");
            }
        }
        // Every delete was made at the cleanup that carried it; a carve-out
        // open's host handles close with the context.
    }

    fn flush(
        &self,
        context: Option<&Self::FileContext>,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::Flush);
        op_counters::record(op_counters::Op::Flush);
        if let Some(ctx) = context {
            // Row-4 carve-out: the bytes live in a real host file, so a
            // flush must reach the disk the same way it would outside the
            // sandbox.  A failed sync is reported, not swallowed: a caller
            // that asked for durability must not be told it got it.
            if let Some(ref pt) = ctx.passthrough {
                if pt.writable {
                    let guard = pt
                        .file
                        .lock()
                        .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                    if let Some(file) = guard.as_ref() {
                        file.sync_all().map_err(|e| Self::passthrough_io_error(&e))?;
                    }
                }
                return Ok(());
            }
            if ctx.handle_id.is_some() {
                self.get_file_info(ctx, file_info)?;
            }
        }
        Ok(())
    }

    fn get_file_info(
        &self,
        context: &Self::FileContext,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::GetFileInfo);
        op_counters::record_classified(
            op_counters::Op::GetFileInfo,
            op_counters::Op::GetFileInfoPassthrough,
            op_counters::Op::GetFileInfoOverlay,
            context.passthrough.is_some(),
        );
        // Attribute this callback's *time* to the same class, not just
        // its count -- see `OpTimer::attribute`.
        if let Some(t) = &_t {
            t.attribute(if context.passthrough.is_some() {
                op_counters::Op::GetFileInfoPassthrough
            } else {
                op_counters::Op::GetFileInfoOverlay
            });
        }
        op_counters::record_watched(op_counters::Op::GetFileInfoWatched, &context.path);
        op_counters::census::record(
            op_counters::census::CensusOp::GetFileInfo,
            &context.path,
            context.passthrough.is_some(),
        );
        let virtual_path = Self::context_virtual_path(context);
        let resolved = resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        // M3: Blacklisted read-time enforcement.  Metadata queries on a
        // blacklisted handle must fail — otherwise the caller can infer
        // presence, size, and timestamps of the blacklisted target from
        // the returned FileInfo even though the file contents are gated
        // in `read`.  The `open` above already rejected blacklisted
        // targets, but we re-check because the policy could have been
        // reconfigured after the open (see the SECURITY note in
        // `classify_path`).
        self.deny_if_blacklisted(&resolved)?;
        *file_info = self.object_file_info(context, resolved)?;
        Ok(())
    }

    fn read(
        &self,
        context: &Self::FileContext,
        buffer: &mut [u8],
        offset: u64,
    ) -> WinFspResult<u32> {
        // T4 ("Interpose zero-overhead",
        // `specs/AgentHarborFS/AgentHarborFS-Core-Testing.md`:15)
        // asserts this counter stays at zero for a shimmed process's file
        // I/O, because the kernel is supposed to be serving a forwarded
        // handle instead.  See `op_counters`.
        let _t = op_counters::timed(op_counters::Op::Read);
        op_counters::record_classified(
            op_counters::Op::Read,
            op_counters::Op::ReadPassthrough,
            op_counters::Op::ReadOverlay,
            context.passthrough.is_some(),
        );
        // Attribute this callback's *time* to the same class, not just
        // its count -- see `OpTimer::attribute`.
        if let Some(t) = &_t {
            t.attribute(if context.passthrough.is_some() {
                op_counters::Op::ReadPassthrough
            } else {
                op_counters::Op::ReadOverlay
            });
        }
        op_counters::record_watched(op_counters::Op::ReadWatched, &context.path);
        op_counters::census::record(
            op_counters::census::CensusOp::Read,
            &context.path,
            context.passthrough.is_some(),
        );
        // Read-only host passthrough (spec section 5.2 row 3): serve
        // straight from the real file this handle was opened on.
        if let Some(ref pt) = context.passthrough {
            self.deny_if_blacklisted_by_context_path(&context.path)?;
            use std::io::{Read, Seek, SeekFrom};
            let mut slot =
                pt.file.lock().map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
            let file = slot.as_mut().ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
            file.seek(SeekFrom::Start(offset)).map_err(|e| Self::passthrough_io_error(&e))?;
            let mut total = 0usize;
            while total < buffer.len() {
                match file.read(&mut buffer[total..]) {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(Self::passthrough_io_error(&e)),
                }
            }
            return Self::read_result(total, buffer.len());
        }
        // A link opened as itself has no data (NTFS reads it as empty).
        if context.link_node {
            self.deny_if_blacklisted_by_context_path(&context.path)?;
            return Self::read_result(0, buffer.len());
        }
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        // M3: Blacklisted read-time enforcement.  The `open` above already
        // rejects blacklisted targets, but we re-check here because the
        // per-branch policy could have been reconfigured AFTER the handle
        // was issued, and because the handle's underlying target could be
        // a symlink whose realpath resolves into the blacklist (see the
        // SECURITY note in `crates/agentharborfs-core/src/vfs.rs` around
        // `classify_path`).
        self.deny_if_blacklisted_by_context_path(&context.path)?;
        let pid = self.get_client_pid();
        let read = self
            .core
            .read(&pid, handle, offset, buffer)
            .map_err(AgentHarborFsWinFsp::map_fs_error)?;
        Self::read_result(read, buffer.len())
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> WinFspResult<u32> {
        // Counted for the same reason as `read` above — T4 forbids both.
        let _t = op_counters::timed(op_counters::Op::Write);
        op_counters::record_classified(
            op_counters::Op::Write,
            op_counters::Op::WritePassthrough,
            op_counters::Op::WriteOverlay,
            context.passthrough.is_some(),
        );
        // Attribute this callback's *time* to the same class, not just
        // its count -- see `OpTimer::attribute`.
        if let Some(t) = &_t {
            t.attribute(if context.passthrough.is_some() {
                op_counters::Op::WritePassthrough
            } else {
                op_counters::Op::WriteOverlay
            });
        }
        op_counters::record_watched(op_counters::Op::WriteWatched, &context.path);
        op_counters::census::record(
            op_counters::census::CensusOp::Write,
            &context.path,
            context.passthrough.is_some(),
        );
        // M4: handle-based write path.  The `create` / `open` guards
        // above should have already denied any write handle to a
        // ROPassthrough target, but we re-check defensively — the
        // per-branch policy could have been reconfigured after the
        // handle was issued (see the SECURITY note in
        // `crates/agentharborfs-core/src/vfs.rs` around `classify_path`).
        self.deny_if_readonly_write_by_context_path(&context.path)?;
        // Spec §5.2 row 4 (`--mount-rw` carve-out): the bytes go straight
        // to the host file, not through the overlay, so the write persists
        // past sandbox teardown.  `writable` is false for every row-3
        // handle, and the guard above already denied those.
        if let Some(ref pt) = context.passthrough {
            if !pt.writable {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
            }
            use std::io::{Seek, SeekFrom, Write};
            let mut guard =
                pt.file.lock().map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
            let file = guard.as_mut().ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
            file.seek(SeekFrom::Start(offset)).map_err(|e| Self::passthrough_io_error(&e))?;
            file.write_all(buffer).map_err(|e| Self::passthrough_io_error(&e))?;
            // Refresh from the host so the caller sees the new size; the
            // metadata read needs the lock released.
            drop(guard);
            self.get_file_info(context, file_info)?;
            return Ok(buffer.len() as u32);
        }
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let pid = self.get_client_pid();
        let wrote = self
            .core
            .write(&pid, handle, offset, buffer)
            .map_err(AgentHarborFsWinFsp::map_fs_error)?;
        self.get_file_info(context, file_info)?;
        Ok(wrote as u32)
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> WinFspResult<u32> {
        let _t = op_counters::timed(op_counters::Op::ReadDirectory);
        op_counters::record_classified(
            op_counters::Op::ReadDirectory,
            op_counters::Op::ReadDirectoryPassthrough,
            op_counters::Op::ReadDirectoryOverlay,
            context.passthrough.is_some(),
        );
        // Attribute this callback's *time* to the same class, not just
        // its count -- see `OpTimer::attribute`.
        if let Some(t) = &_t {
            t.attribute(if context.passthrough.is_some() {
                op_counters::Op::ReadDirectoryPassthrough
            } else {
                op_counters::Op::ReadDirectoryOverlay
            });
        }
        op_counters::census::record(
            op_counters::census::CensusOp::ReadDirectory,
            &context.path,
            context.passthrough.is_some(),
        );
        let marker = Self::marker_name(&marker);
        self.list_directory(context, marker.as_deref(), buffer)
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        delete_file: bool,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::SetDelete);
        op_counters::record(op_counters::Op::SetDelete);
        // M4: deletion is a WRITE — reject on ReadOnlyPassthrough /
        // Blacklisted.  We only run the check when the caller is
        // ACTUALLY marking the handle delete-on-close (`delete_file`
        // true); a caller clearing the flag (`delete_file` false) is
        // undoing a prior state change and should always succeed even
        // if the target is now classified read-only.
        if delete_file {
            self.deny_if_readonly_write_by_context_path(&context.path)?;
        }
        // A writable carve-out's delete is the host's (§ 5.2 row 4): the
        // disposition is set on — or cleared from — the host object through
        // the adapter's handle on it, and the host judges it (a read-only
        // file, a directory with entries) and keeps it with the object
        // ([`open_carveout_handle`]).
        if let Some(ref pt) = context.passthrough {
            if !pt.writable {
                return if delete_file {
                    Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED))
                } else {
                    Ok(())
                };
            }
            return pt
                .with_host_handle(|h| win_host_object::set_delete_disposition(h, delete_file))
                .unwrap_or(Err(STATUS_ACCESS_DENIED))
                .map_err(FspError::NTSTATUS);
        }
        if delete_file && context.is_dir {
            // By the name WinFsp reports it by now: another open may have
            // renamed it since this one opened it.
            self.check_directory_removal(&file_name.to_string_lossy())?;
        }
        // Nothing is marked on the open: WinFsp keeps the delete with its
        // file node, as NTFS keeps it with the object, and reports it at the
        // object's last cleanup (`FspCleanupDelete`), whichever open that is
        // — the open that set it may close long before
        // (<https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>,
        // `SetDelete`: "This function should NEVER delete the file …
        // Deletion should happen during Cleanup with the FspCleanupDelete
        // flag set"). Until 2026-10-08 the open that set it was marked and
        // made the delete at its own close, while another open held the
        // object.
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        _set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::SetFileSize);
        op_counters::record(op_counters::Op::SetFileSize);
        // M4: `set_file_size` truncates / extends the file — a WRITE.
        self.deny_if_readonly_write_by_context_path(&context.path)?;
        // Row-4 carve-out: resize the host file directly (see `write`).
        if let Some(ref pt) = context.passthrough {
            if !pt.writable {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
            }
            {
                let guard = pt
                    .file
                    .lock()
                    .map_err(|_| FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                let file =
                    guard.as_ref().ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                file.set_len(new_size).map_err(|e| Self::passthrough_io_error(&e))?;
            }
            return self.get_file_info(context, file_info);
        }
        let handle = context.handle_id.ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
        let pid = self.get_client_pid();
        self.core
            .ftruncate(&pid, handle, new_size)
            .map_err(AgentHarborFsWinFsp::map_fs_error)?;
        self.get_file_info(context, file_info)
    }

    /// Set file or directory basic information.
    ///
    /// WinFSP invokes `SetBasicInfo` for the Windows-side equivalents of
    /// `utime(2)` / `utimensat(2)` (e.g. `touch`, `cp -p`, `tar -p`,
    /// `git checkout`'s `.git/index` mtime stamp).  The default
    /// `winfsp::filesystem::FileSystemContext::set_basic_info` returns
    /// `STATUS_INVALID_DEVICE_REQUEST`, which Cygwin / MSYS bash surfaces
    /// as `touch: setting times of '...': Invalid request code` and breaks
    /// every shell script that opens a file before reading it (POSIX
    /// `touch` on a fresh path does `open(O_CREAT) + futimens()`).
    ///
    /// FILETIME is 100-ns ticks since 1601-01-01 UTC; AgentHarborFS uses Unix
    /// epoch seconds + nanoseconds.  `FILETIME == 0` means "do not change
    /// this field" per the WinFSP / NTFS convention — we preserve the
    /// existing timestamp in that case.
    fn set_basic_info(
        &self,
        context: &Self::FileContext,
        file_attributes: u32,
        creation_time: u64,
        last_access_time: u64,
        last_write_time: u64,
        last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::SetBasicInfo);
        op_counters::record(op_counters::Op::SetBasicInfo);
        let virtual_path = Self::context_virtual_path(context);
        // M4: `set_basic_info` changes timestamps / attributes — a
        // WRITE.  Consulted before we synthesize the FILETIME
        // conversions so a ROPassthrough utime never gets close to
        // reaching AgentHarborFS.
        let resolved_for_m4 =
            resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id));
        self.deny_if_readonly_write(&resolved_for_m4)?;
        // A writable carve-out's object is the host's: its times and
        // attributes are set on the host object itself.
        if let Some(ref pt) = context.passthrough {
            if !pt.writable {
                return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
            }
            set_host_basic_info(
                &pt.host_path,
                file_attributes,
                [
                    creation_time,
                    last_access_time,
                    last_write_time,
                    last_change_time,
                ],
            )?;
            return self.get_file_info(context, file_info);
        }
        let pid = self.get_client_pid();

        // Fetch current times so the "0 means leave alone" semantics are honored
        // exactly the way NTFS does.  This also gives us the right starting
        // point for ctime/birthtime which AgentHarborFS tracks but the caller usually
        // omits.
        let current =
            match resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id)) {
                ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                    match Self::branch_open(context) {
                        Some(handle) => {
                            self.core.getattr_by_handle(branch_id, &pid, handle, branch_path)
                        }
                        None => self.core.getattr_in_branch(branch_id, &pid, branch_path),
                    }
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?
                }
                ResolvedPath::WorkspacePath(ref ws_path) => {
                    self.core.getattr(&pid, ws_path).map_err(AgentHarborFsWinFsp::map_fs_error)?
                }
                // Root / branch container / control dir / branch root /
                // ghost-dirs have no per-entry times to mutate; treat as a
                // successful no-op so the kernel's metadata round-trip
                // during `touch` etc. doesn't fail.
                _ => return self.get_file_info(context, file_info),
            };

        fn ft_to_unix(ft: u64, fallback_sec: i64, fallback_nsec: u32) -> (i64, u32) {
            const EPOCH_DIFF_100NS: u64 = 11644473600_u64 * 10_000_000;
            if ft == 0 || ft < EPOCH_DIFF_100NS {
                return (fallback_sec, fallback_nsec);
            }
            let since_unix = ft - EPOCH_DIFF_100NS; // 100-ns ticks
            let sec = (since_unix / 10_000_000) as i64;
            let nsec = ((since_unix % 10_000_000) * 100) as u32;
            (sec, nsec)
        }

        let (a_sec, a_nsec) = ft_to_unix(
            last_access_time,
            current.times.atime,
            current.times.atime_nsec,
        );
        let (m_sec, m_nsec) = ft_to_unix(
            last_write_time,
            current.times.mtime,
            current.times.mtime_nsec,
        );
        let (c_sec, c_nsec) = ft_to_unix(
            last_change_time,
            current.times.ctime,
            current.times.ctime_nsec,
        );
        let (b_sec, b_nsec) = ft_to_unix(
            creation_time,
            current.times.birthtime,
            current.times.birthtime_nsec,
        );

        let new_times = agentharborfs_core::FileTimes {
            atime: a_sec,
            atime_nsec: a_nsec,
            mtime: m_sec,
            mtime_nsec: m_nsec,
            ctime: c_sec,
            ctime_nsec: c_nsec,
            birthtime: b_sec,
            birthtime_nsec: b_nsec,
        };

        match resolve_winfsp_path(&virtual_path, |id| self.branch_prefix_components(id)) {
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                match Self::branch_open(context) {
                    Some(handle) => self.core.set_times_by_handle(
                        branch_id,
                        &pid,
                        handle,
                        &branch_path,
                        new_times,
                    ),
                    None => self.core.set_times_in_branch(branch_id, &pid, &branch_path, new_times),
                }
                .map_err(AgentHarborFsWinFsp::map_fs_error)?;
            }
            ResolvedPath::WorkspacePath(ws_path) => {
                self.core
                    .set_times(&pid, &ws_path, new_times)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)?;
            }
            // Ghost-dirs / virtual containers: no per-entry times.
            _ => {}
        }

        self.get_file_info(context, file_info)
    }

    fn rename(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::Rename);
        op_counters::record(op_counters::Op::Rename);
        let old_path = Self::to_virtual_path(file_name);
        let new_path = Self::to_virtual_path(new_file_name);

        // M4: rename mutates both the source (unlink) and the target
        // (create-or-replace) — a WRITE on both sides.  Either side
        // classifying as ReadOnlyPassthrough / Blacklisted denies the
        // whole op.
        let old_resolved = resolve_winfsp_path(&old_path, |id| self.branch_prefix_components(id));
        let new_resolved = resolve_winfsp_path(&new_path, |id| self.branch_prefix_components(id));
        self.deny_if_readonly_write(&old_resolved)?;
        self.deny_if_readonly_write(&new_resolved)?;

        // WinFsp hands the file system `FileRenameInformation`'s
        // `ReplaceIfExists` and leaves it to decide whether an existing
        // name may be replaced (the FSD itself refuses an open target unless
        // the rename has POSIX semantics): a session rename replaces only as
        // NTFS would (`agentharborfs_core::RenameReplace`;
        // `Local-Sandboxing-on-Windows.md` § 1.2). The volume takes
        // `FileRenameInformationEx` (`SupportsPosixUnlinkRename`), whose
        // flags the callback does not carry; they are read from the request
        // being served ([`Self::current_rename_flags`]).
        let flags = self.current_rename_flags().unwrap_or(u32::from(replace_if_exists));
        let how = agentharborfs_core::RenameReplace::windows(flags);

        match (
            resolve_winfsp_path(&old_path, |id| self.branch_prefix_components(id)),
            resolve_winfsp_path(&new_path, |id| self.branch_prefix_components(id)),
        ) {
            (
                ResolvedPath::BranchPath(old_branch, old_rel),
                ResolvedPath::BranchPath(new_branch, new_rel),
            ) if old_branch == new_branch => {
                let pid = self.get_client_pid();
                // The rename is the open's, of the object it holds: by the
                // name that object has now, and refused for one that has
                // none — removed with POSIX semantics, or replaced by another
                // file renamed onto its name — as NTFS refuses it
                // (`ERROR_ACCESS_DENIED`, the object reading delete-pending,
                // measured with `drive_alias_probe surviving-handle`). Until
                // 2026-10-09 the name WinFsp gave was renamed, which then
                // named the file that had replaced the open's object.
                let source = match Self::branch_open(context) {
                    Some(handle) => self
                        .core
                        .handle_path_in_branch(old_branch, &pid, handle, &old_rel)
                        .map_err(AgentHarborFsWinFsp::map_fs_error)?
                        .ok_or(FspError::NTSTATUS(STATUS_DELETE_PENDING))?,
                    None => old_rel,
                };
                self.core
                    .rename_in_branch_with(old_branch, &pid, &source, &new_rel, how)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)
            }
            (ResolvedPath::WorkspacePath(old_ws), ResolvedPath::WorkspacePath(new_ws)) => {
                let pid = self.get_client_pid();
                self.core
                    .rename_with(&pid, &old_ws, &new_ws, how)
                    .map_err(AgentHarborFsWinFsp::map_fs_error)
            }
            // Spec §5.2 row 4: both ends inside `--mount-rw` carve-outs —
            // the guards above proved that — so the rename happens on the
            // host, which is what "direct host R/W" means.  Cross-class
            // renames stay denied by the fall-through.
            (
                ResolvedPath::BranchPassthrough(old_branch, old_rel),
                ResolvedPath::BranchPassthrough(new_branch, new_rel),
            ) => {
                let old_host = self
                    .passthrough_host_path(old_branch, &old_rel)
                    .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                let new_host = self
                    .passthrough_host_path(new_branch, &new_rel)
                    .ok_or(FspError::NTSTATUS(STATUS_OBJECT_NAME_NOT_FOUND))?;
                // The host renames, replacing only as the caller asked and
                // then by its own rules (a directory, a read-only or an open
                // file is not replaced), and its NTSTATUS is the answer. The
                // rename is the program's through its own open, so it is
                // made through the adapter's handle of that open: the host
                // judges it with what the handle holds — a delete pending on
                // the object refuses it — where an open of the name would
                // fail before the rename is asked.
                let through_handle = context.passthrough.as_ref().and_then(|pt| {
                    pt.with_host_handle(|h| {
                        win_host_object::rename_handle_as_host(h, &new_host, flags)
                    })
                });
                match through_handle {
                    Some(result) => result.map_err(FspError::NTSTATUS),
                    None => {
                        win_host_object::rename_as_host(&old_host, &new_host, flags).map_err(|e| {
                            match e {
                                win_host_object::HostRenameError::Open(e) => {
                                    Self::passthrough_path_error(&e, &old_host)
                                }
                                win_host_object::HostRenameError::Status(status) => {
                                    FspError::NTSTATUS(status)
                                }
                            }
                        })
                    }
                }
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    fn get_dir_info_by_name(
        &self,
        _context: &Self::FileContext,
        file_name: &U16CStr,
        out_dir_info: &mut DirInfo,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::GetDirInfoByName);
        op_counters::record(op_counters::Op::GetDirInfoByName);
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        op_counters::census::record_named(
            op_counters::census::CensusOp::GetDirInfoByName,
            &path,
            matches!(resolved, ResolvedPath::BranchPassthrough(..)),
        );
        // M3: Blacklisted read-time enforcement.  Deny before populating
        // any DirInfo fields — otherwise a probing agent could infer
        // presence/type of a blacklisted entry from the returned
        // attributes.
        self.deny_if_blacklisted(&resolved)?;
        *out_dir_info.file_info_mut() = self.named_object_file_info(resolved)?;
        Ok(())
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::GetVolumeInfo);
        op_counters::record(op_counters::Op::GetVolumeInfo);
        let stats = self.core.stats();
        let (total, free) = store_volume_space(
            self.core.config(),
            stats.bytes_in_memory + stats.bytes_spilled,
        );
        out_volume_info.total_size = total;
        out_volume_info.free_size = free;

        let label = self
            .volume_label
            .lock()
            .map(|l| l.clone())
            .unwrap_or_else(|_| "AgentHarborFS".to_string());
        out_volume_info.set_volume_label(label);
        Ok(())
    }

    fn set_volume_label(
        &self,
        volume_label: &U16CStr,
        volume_info: &mut VolumeInfo,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::SetVolumeLabel);
        op_counters::record(op_counters::Op::SetVolumeLabel);
        let label = volume_label.to_string_lossy();
        if let Ok(mut existing) = self.volume_label.lock() {
            *existing = label.clone();
        }
        volume_info.set_volume_label(label);
        Ok(())
    }

    fn control(
        &self,
        context: &Self::FileContext,
        control_code: u32,
        input: &[u8],
        output: &mut [u8],
    ) -> WinFspResult<u32> {
        let _t = op_counters::timed(op_counters::Op::Control);
        op_counters::record(op_counters::Op::Control);
        // A query of a class WinFsp does not implement, asked through a
        // program's own open of an object.
        if control_code == handle_query::HANDLE_QUERY_IOCTL {
            return self.query_host_class(context, input, output);
        }
        // Route control requests by handle identity instead of path text.
        // For the control pseudo-file we always create a non-directory context
        // with no backing core handle.
        let is_control_handle = context.handle_id.is_none()
            && !context.is_dir
            && !context.link_node
            && context.passthrough.is_none();
        info!(
            path = %context.path,
            code = control_code,
            input_len = input.len(),
            output_len = output.len(),
            is_control_handle,
            "control request"
        );

        if !is_control_handle {
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }

        if control_code != AGENTHARBORFS_IOCTL_CMD {
            info!(
                code = control_code,
                expected = AGENTHARBORFS_IOCTL_CMD,
                "unexpected control code"
            );
            return Err(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST));
        }

        let response = self.handle_control_request(input)?;
        if response.len() > output.len() {
            return Err(FspError::NTSTATUS(STATUS_BUFFER_TOO_SMALL));
        }
        output[..response.len()].copy_from_slice(&response);
        Ok(response.len() as u32)
    }

    /// The reparse data of the link at `file_name`, not followed — the
    /// callback `FspFileSystemFindReparsePoint` and
    /// `FspFileSystemResolveReparsePoints` ask about each path component
    /// (<https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>).
    /// `STATUS_NOT_A_REPARSE_POINT` for anything that is not a link, which
    /// is how WinFsp's walk moves on to the next component.
    fn get_reparse_point_by_name(
        &self,
        file_name: &U16CStr,
        _is_directory: bool,
        buffer: &mut [u8],
    ) -> WinFspResult<u64> {
        let path = Self::to_virtual_path(file_name);
        let resolved = resolve_winfsp_path(&path, |id| self.branch_prefix_components(id));
        self.reparse_point_into(&resolved, buffer)
    }

    /// `FSCTL_GET_REPARSE_POINT` on a handle — the link itself, opened with
    /// `FILE_OPEN_REPARSE_POINT`: a host link's own reparse data, or the
    /// buffer NTFS would return for a link node of the branch
    /// (MS-FSCC 2.1.2.4 / 2.1.2.5, built as the shim builds it).
    fn get_reparse_point(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        buffer: &mut [u8],
    ) -> WinFspResult<u64> {
        self.reparse_point_into(&self.resolve_context_path(&context.path), buffer)
    }

    /// `FSCTL_SET_REPARSE_POINT` — how `mklink /J` (and `CreateSymbolicLinkW`,
    /// after it creates the empty object) makes a link
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-set-reparse-point>).
    ///
    /// A write (§ 5.2), so only a writable carve-out and the branch take one:
    ///
    /// * in a `--mount-rw` carve-out the link is **created on the host** —
    ///   § 1.2: "the carve-out is host state by declaration" — by passing the
    ///   request to the host object, so NTFS applies its own rules and every
    ///   later access through the link comes back here by the target's name
    ///   and is classified there;
    /// * in the branch it becomes a link node (the M2 representation;
    ///   `FsCore::set_link_in_branch`), with NTFS's rules.
    ///
    /// In both a name surrogate other than a symbolic link or mount point is
    /// refused (`STATUS_ACCESS_DENIED`), as the shim refuses it for the
    /// workspace: the kernel would follow it through a file-system filter
    /// this adapter never sees.  A read-only passthrough object or a virtual
    /// container is denied like any other write.
    fn set_reparse_point(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        buffer: &[u8],
    ) -> WinFspResult<()> {
        let resolved = self.resolve_context_path(&context.path);
        self.deny_if_readonly_write(&resolved)?;
        let tag = reparse_tag_of(buffer).ok_or(FspError::NTSTATUS(
            agentharborfs_proto::reparse::STATUS_IO_REPARSE_DATA_INVALID,
        ))?;
        let route = route_set_reparse(tag);
        if route == SetReparseRoute::Refuse {
            return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
        }
        match resolved {
            ResolvedPath::BranchPassthrough(..) => {
                let pt = context
                    .passthrough
                    .as_ref()
                    .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                if !pt.writable {
                    return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
                }
                reparse::host_set_reparse(&pt.host_path, buffer)
                    .map_err(|e| Self::host_io_error(&e))
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let kind = match route {
                    SetReparseRoute::LinkNode(code) => LinkKind::from_wire_code(code)
                        .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?,
                    // The branch stores links, not opaque reparse data.
                    SetReparseRoute::PassThrough | SetReparseRoute::Refuse => {
                        return Err(FspError::NTSTATUS(STATUS_NOT_SUPPORTED));
                    }
                };
                let target = reparse_substitute_name(buffer).ok_or(FspError::NTSTATUS(
                    agentharborfs_proto::reparse::STATUS_IO_REPARSE_DATA_INVALID,
                ))?;
                let pid = self.get_client_pid();
                self.core
                    .set_link_in_branch(branch_id, &pid, &branch_path, &target, kind)
                    .map_err(|err| match err {
                        FsError::DirectoryNotEmpty => {
                            FspError::NTSTATUS(STATUS_DIRECTORY_NOT_EMPTY)
                        }
                        // A link is only replaced by one with its own tag.
                        FsError::InvalidArgument => {
                            FspError::NTSTATUS(STATUS_IO_REPARSE_TAG_MISMATCH)
                        }
                        other => Self::map_fs_error(other),
                    })
            }
            _ => Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED)),
        }
    }

    /// `FSCTL_DELETE_REPARSE_POINT`: the link loses its reparse data and stays
    /// behind as an empty directory or file
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point>).
    /// A carve-out link is the host's, so the request goes to the host object;
    /// a link node is checked as NTFS checks it (the tag must be the link's
    /// own) and cleared (`FsCore::delete_link_in_branch`).
    fn delete_reparse_point(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        buffer: &[u8],
    ) -> WinFspResult<()> {
        let resolved = self.resolve_context_path(&context.path);
        self.deny_if_readonly_write(&resolved)?;
        match resolved {
            ResolvedPath::BranchPassthrough(..) => {
                let pt = context
                    .passthrough
                    .as_ref()
                    .ok_or(FspError::NTSTATUS(STATUS_INVALID_DEVICE_REQUEST))?;
                if !pt.writable {
                    return Err(FspError::NTSTATUS(STATUS_ACCESS_DENIED));
                }
                reparse::host_delete_reparse(&pt.host_path, buffer)
                    .map_err(|e| Self::host_io_error(&e))
            }
            ResolvedPath::BranchPath(branch_id, branch_path) => {
                let pid = self.get_client_pid();
                let (_, kind) = self
                    .core
                    .link_query_in_branch(branch_id, &pid, &branch_path)
                    .map_err(|err| match err {
                        FsError::InvalidArgument => FspError::NTSTATUS(STATUS_NOT_A_REPARSE_POINT),
                        other => Self::map_fs_error(other),
                    })?;
                check_delete_reparse(buffer, kind.reparse_tag()).map_err(FspError::NTSTATUS)?;
                self.core
                    .delete_link_in_branch(branch_id, &pid, &branch_path)
                    .map(|_| ())
                    .map_err(Self::map_fs_error)
            }
            _ => Err(FspError::NTSTATUS(STATUS_NOT_A_REPARSE_POINT)),
        }
    }

    /// Return an object's security descriptor.
    ///
    /// For everything AgentHarborFS itself serves this stays `0` ("no
    /// descriptor"), the historical behaviour: the volume is mounted with
    /// `persistent_acls(false)`, so WinFsp does not use our descriptors
    /// for access checks and overlay objects have no NT security identity
    /// of their own.
    ///
    /// A **read-only passthrough** object is different: it IS a real host
    /// file, and spec §5.2 row 3 exposes it as "Read-only host access".
    /// Ownership is part of what a faithful read-only view of a host file
    /// means, and at least one very common consumer depends on it: Git
    /// refuses to operate on a repository whose owner is not the current
    /// user —
    /// `fatal: detected dubious ownership in repository at '…'`
    /// (the CVE-2022-24765 hardening, see
    /// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-safedirectory>).
    /// Reporting no owner made every `git` operation on a
    /// passthrough repository fail, which is how
    /// `git clone <source-outside-the-workspace>` broke once the
    /// per-process device map reached descendants (`9d5735213`): before
    /// that, `git` resolved the source's drive letter to the host volume
    /// and read the real owner directly.
    ///
    /// `GetFileSecurityW` writes a *self-relative* descriptor straight
    /// into the caller's buffer, which is exactly the shape WinFsp wants;
    /// see
    /// <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getfilesecurityw>.
    /// OWNER + GROUP + DACL only: SACL retrieval needs
    /// `SE_SECURITY_NAME`, which a sandbox host must not require.
    fn get_security(
        &self,
        context: &Self::FileContext,
        security_descriptor: Option<&mut [c_void]>,
    ) -> WinFspResult<u64> {
        let _t = op_counters::timed(op_counters::Op::GetSecurity);
        op_counters::record(op_counters::Op::GetSecurity);
        let Some(ref pt) = context.passthrough else {
            return Ok(0);
        };
        // `GetFileSecurityW` follows a link; a link is reported with no
        // descriptor rather than with its target's, whose class it does not
        // share (M4).
        if Self::host_object(&pt.host_path).is_ok_and(|(_, tag)| tag != 0) {
            return Ok(0);
        }
        Ok(read_host_security_descriptor(
            &pt.host_path,
            security_descriptor,
        ))
    }

    fn set_security(
        &self,
        _context: &Self::FileContext,
        _security_information: u32,
        _modification_descriptor: winfsp::filesystem::ModificationDescriptor,
    ) -> WinFspResult<()> {
        let _t = op_counters::timed(op_counters::Op::SetSecurity);
        op_counters::record(op_counters::Op::SetSecurity);
        Err(FspError::NTSTATUS(STATUS_NOT_SUPPORTED))
    }
}

/// The total and free bytes the AgentHarborFS volume reports
/// (`FSP_FSCTL_VOLUME_INFO::TotalSize` / `FreeSize`): those of the host
/// volume that holds the overlay store, `BackstoreMode::HostFs`'s root,
/// where every write the branch captures lands — so the free space is what a
/// write through the volume can use. The interpose shim bounds a redirected
/// drive's available space by exactly this answer
/// (`Local-Sandboxing-on-Windows.md` § 5.8 "What a redirected drive letter
/// reports"). Free is the space available to this process's user
/// (`GetDiskFreeSpaceExW`'s `lpFreeBytesAvailableToCaller`), the host's own
/// quota-aware answer.
///
/// A store that is not on a host volume (in memory) keeps the historical
/// fixed budget: 1 GiB, less what the store holds.
///
/// Until 2026-10-05 every store reported the fixed 1 GiB, so a tool that
/// checked free space before a large build saw a 1 GiB disk
/// (issue `2026-10-04-a-redirected-drive-reports-the-agentharborfs-volumes-information-and-size`, fixed in `838b6c5efd`).
#[cfg(target_os = "windows")]
fn store_volume_space(config: &agentharborfs_core::FsConfig, bytes_held: u64) -> (u64, u64) {
    if let agentharborfs_core::BackstoreMode::HostFs { root, .. }
    | agentharborfs_core::BackstoreMode::Persistent { root } = &config.backstore
    {
        if let Some(space) = host_disk_space(root) {
            return space;
        }
    }
    const IN_MEMORY_BUDGET: u64 = 1024 * 1024 * 1024;
    (
        IN_MEMORY_BUDGET,
        IN_MEMORY_BUDGET.saturating_sub(bytes_held),
    )
}

/// `GetDiskFreeSpaceExW(path)`: the volume's total bytes and the bytes
/// available to the calling user.
/// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getdiskfreespaceexw>
#[cfg(target_os = "windows")]
fn host_disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and outlives the call; the outputs are
    // writable.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    (ok != 0 && total != 0).then_some((total, available))
}

/// Environment override for `VolumeParams::file_info_timeout`, in
/// milliseconds.
///
/// Exists so the experiment in
/// `specs/AgentHarborFS/Cygwin-Binary-Rebasing.md`
/// § "Correction (2026-09-16)" is repeatable without editing and
/// rebuilding the host, and **without changing the shipped default**.
///
/// The default of `0` disables the kernel's metadata cache. It is held in
/// place as an empirical guard against a Cygwin `fork()` failure whose
/// documented explanation has been shown to be impossible but whose
/// observation has not been disproven — see the long comment at the
/// `VolumeParams` construction site. `1000` is the value measured in
/// `docs/AgentHarborFS-Overhead-Research-Log.md` O4 to recover 22–33 % of
/// the metadata overhead.
///
/// An unparseable value is a configuration error and is reported rather
/// than silently ignored: a typo'd override that appeared to work would
/// invalidate whatever measurement it was set for.
#[cfg(target_os = "windows")]
fn cygwin_guard_file_info_timeout_ms() -> u32 {
    const ENV: &str = "AGENTHARBORFS_WINFSP_FILE_INFO_TIMEOUT_MS";
    const DEFAULT: u32 = 0;
    match std::env::var(ENV) {
        Err(_) => DEFAULT,
        Ok(raw) => match raw.trim().parse::<u32>() {
            Ok(v) => {
                eprintln!(
                    "agentharborfs-winfsp-host: {ENV}={v} overrides the default \
                     file_info_timeout({DEFAULT}) — diagnostic use only, see \
                     Cygwin-Binary-Rebasing.md"
                );
                v
            }
            Err(err) => {
                eprintln!(
                    "agentharborfs-winfsp-host: ignoring {ENV}={raw:?}: {err}; \
                     using default {DEFAULT}"
                );
                DEFAULT
            }
        },
    }
}

/// Environment override for `VolumeParams::flush_and_purge_on_cleanup`.
///
/// Same rationale and same caveats as
/// [`cygwin_guard_file_info_timeout_ms`]. Accepts the codebase's
/// conventional boolean spellings; the default is `true`.
#[cfg(target_os = "windows")]
fn cygwin_guard_flush_and_purge_on_cleanup() -> bool {
    const ENV: &str = "AGENTHARBORFS_WINFSP_FLUSH_AND_PURGE_ON_CLEANUP";
    const DEFAULT: bool = true;
    let Ok(raw) = std::env::var(ENV) else {
        return DEFAULT;
    };
    let value = match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" | "enabled" => Some(true),
        "0" | "false" | "off" | "no" | "disabled" => Some(false),
        _ => None,
    };
    match value {
        Some(v) => {
            eprintln!(
                "agentharborfs-winfsp-host: {ENV}={v} overrides the default \
                 flush_and_purge_on_cleanup({DEFAULT}) — diagnostic use only, see \
                 Cygwin-Binary-Rebasing.md"
            );
            v
        }
        None => {
            eprintln!(
                "agentharborfs-winfsp-host: ignoring unrecognized {ENV}={raw:?}; \
                 using default {DEFAULT}"
            );
            DEFAULT
        }
    }
}

/// Build the FsConfig from CLI args when no `--config` JSON is
/// supplied.  Starts from `FsConfig::for_workspace(workspace)` (the
/// HostFs + overlay + Eager-with-reflink default — see
/// `specs/Configuration.md` § "[agentharborfs]") and overrides the
/// fields the user passed explicitly.  Also applies the
/// WinFsp-host-specific Windows tweaks (case-insensitive preserving,
/// 512 MiB in-memory cap, larger handle/branch/snapshot limits,
/// 1 s attribute/entry TTL, passthrough enabled, ADS on).
///
/// When the backstore is HostFs and no `--backstore-root` was given, the
/// root is a **leased session backstore** this process allocates for
/// itself (returned alongside the config; keep it alive for the life of
/// the process). The host is always stopped with `TerminateProcess`, so it
/// can never remove its own backstore — the old fixed per-workspace
/// directory was therefore never removed at all, one per temp-dir
/// workspace ever mounted. With a lease, the next sweep (this host's
/// successor's start, any `ah` sandbox session start, or the spawner's
/// `WinFspHost` drop) reclaims it as soon as this process is gone, and
/// never before. See `agentharborfs_core::session_backstore`.
///
/// An explicit `--backstore-root` belongs to whoever passed it and is used
/// verbatim, unleased and never removed.
#[cfg(target_os = "windows")]
fn build_config_from_cli(
    args: &Args,
) -> Result<(
    agentharborfs_core::FsConfig,
    Option<agentharborfs_core::session_backstore::SessionBackstore>,
)> {
    let workspace = match args.workspace_root.clone() {
        Some(p) => p,
        None => agentharborfs_core::workspace::detect_workspace_root(&std::env::current_dir()?)
            .ok_or_else(|| anyhow::anyhow!("cannot canonicalize CWD for workspace detection"))?,
    };

    let mut config = agentharborfs_core::FsConfig::for_workspace(&workspace);
    let mut backstore_session = None;

    // Apply --backstore / --backstore-root overrides.
    let backstore_mode = args.backstore.as_deref().unwrap_or("hostfs");
    match backstore_mode {
        "in-memory" => {
            config.backstore = agentharborfs_core::BackstoreMode::InMemory;
        }
        "persistent" => {
            let root = args
                .backstore_root
                .clone()
                .unwrap_or_else(|| agentharborfs_core::config::default_backstore_root(&workspace));
            config.backstore = agentharborfs_core::BackstoreMode::Persistent { root };
        }
        "hostfs" => {
            let root = match args.backstore_root.clone() {
                Some(root) => root,
                None => {
                    let session = allocate_host_session_backstore(&workspace)?;
                    let root = session.root().to_path_buf();
                    backstore_session = Some(session);
                    root
                }
            };
            std::fs::create_dir_all(&root)?;
            config.backstore = agentharborfs_core::BackstoreMode::HostFs {
                root,
                prefer_native_snapshots: true,
            };
        }
        other => anyhow::bail!("unknown --backstore mode: {other}"),
    }

    // Apply --overlay / --overlay-lower-root.
    let overlay_mode = args.overlay.as_deref().unwrap_or("auto");
    match overlay_mode {
        "auto" => {
            if let Some(ref lower) = args.overlay_lower_root {
                config.overlay.lower_root = Some(lower.clone());
            }
            // `for_workspace` already enabled overlay; leave alone.
        }
        "disabled" => {
            config.overlay.enabled = false;
            config.overlay.lower_root = None;
        }
        other => anyhow::bail!("unknown --overlay mode: {other}"),
    }

    // Apply --materialization-mode.
    if let Some(ref m) = args.materialization_mode {
        config.overlay.materialization = match m.as_str() {
            "lazy" => agentharborfs_core::MaterializationMode::Lazy,
            "eager" => agentharborfs_core::MaterializationMode::Eager,
            other => anyhow::bail!("unknown --materialization-mode: {other}"),
        };
    }

    // WinFsp-host-specific tweaks layered on top of for_workspace defaults.
    // Windows mounts are case-preserving but case-insensitive
    // (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.6).  Go
    // through the shared helper rather than naming the variant here, so the
    // WinFsp host and the interpose daemon cannot drift apart on what a
    // Windows-facing mount means.
    config.case_sensitivity = agentharborfs_core::config::default_case_sensitivity_for_host();
    config.memory = agentharborfs_core::MemoryPolicy {
        max_bytes_in_memory: Some(512 * 1024 * 1024),
        spill_directory: None,
    };
    config.limits = agentharborfs_core::FsLimits {
        max_open_handles: 65536,
        max_branches: 256,
        max_snapshots: 4096,
    };
    config.cache = agentharborfs_core::CachePolicy {
        attr_ttl_ms: 1000,
        entry_ttl_ms: 1000,
        negative_ttl_ms: 1000,
        enable_readdir_plus: true,
        auto_cache: true,
        writeback_cache: false,
        direct_io: false,
        enable_passthrough: true,
    };
    config.enable_xattrs = true;
    config.enable_ads = true;
    config.track_events = true;

    Ok((config, backstore_session))
}

/// Sweep the workspace's backstore base for sessions whose owner is gone,
/// then allocate this host's own leased session backstore there, named
/// `<workspace-leaf>-<hash>.host-<token>` so a human can still tell which
/// workspace a directory belonged to.
#[cfg(target_os = "windows")]
fn allocate_host_session_backstore(
    workspace: &Path,
) -> Result<agentharborfs_core::session_backstore::SessionBackstore> {
    use agentharborfs_core::session_backstore::{
        HOST_SESSION_INFIX, SessionBackstore, sweep_backstore_base,
    };
    let base = agentharborfs_core::config::backstore_placement_for_workspace(workspace).base;
    let report = sweep_backstore_base(&base);
    eprintln!(
        "agentharborfs-winfsp-host: backstore sweep of {}: reclaimed {}, live {}, failed {}",
        base.display(),
        report.reclaimed.len(),
        report.live.len(),
        report.failed.len()
    );
    let prefix = format!(
        "{}{HOST_SESSION_INFIX}",
        agentharborfs_core::config::backstore_leaf_for_workspace(workspace)
    );
    SessionBackstore::create_in(&base, &prefix).map_err(|err| {
        anyhow::anyhow!(
            "allocating the host's session backstore under {}: {err}",
            base.display()
        )
    })
}

// ─────────────────────────────────────────────────────────────────────
// Startup diagnostics
//
// This binary is spawned detached, with stdout on `NUL` and stderr
// redirected into `target/<profile>/agentharborfs-winfsp-host-<mount-hash>.log`
// (`ah_fs_snapshots::winfsp_host::{host_log_path, open_host_log}` — one log
// per MOUNT, because one binary serves several mounts at once).  The caller only
// learns "the host exited before the control file appeared" plus the tail
// of that log, so anything the host does not write to stderr before dying
// is lost.
//
// The failure that motivated this block wrote exactly one line —
//
//     Error: 0xD000003A
//
// — with no operation, no path, and no decoding.  Every helper below
// exists to make sure that never happens again: the invocation is echoed
// up front, each WinFsp entry point names itself and the object it was
// working on, and status codes are rendered symbolically.
// ─────────────────────────────────────────────────────────────────────

/// `HRESULT_FROM_NT` maps an NTSTATUS into HRESULT space by setting the
/// FACILITY_NT bit.  `windows::core::Error` (what `winfsp`'s `host` module
/// returns, because `winfsp::host::fshost` uses `windows::core::Result`)
/// carries the HRESULT form, so `0xC000003A` reaches us as `0xD000003A`.
/// See <https://learn.microsoft.com/windows/win32/com/structure-of-com-error-codes>.
#[cfg(target_os = "windows")]
const FACILITY_NT_BIT: u32 = 0x1000_0000;

/// Symbolic names for the statuses the WinFsp entry points below can
/// realistically produce.  `FormatMessage` supplies prose but never the
/// `STATUS_*` identifier, and the identifier is what makes an error
/// greppable in WinFsp's sources and in MS-ERREF.
#[cfg(target_os = "windows")]
const NT_STATUS_NAMES: &[(u32, &str)] = &[
    (0xC000_0002, "STATUS_NOT_IMPLEMENTED"),
    (0xC000_000D, "STATUS_INVALID_PARAMETER"),
    (0xC000_0010, "STATUS_INVALID_DEVICE_REQUEST"),
    (0xC000_0022, "STATUS_ACCESS_DENIED"),
    (0xC000_0024, "STATUS_OBJECT_TYPE_MISMATCH"),
    (0xC000_0033, "STATUS_OBJECT_NAME_INVALID"),
    (0xC000_0034, "STATUS_OBJECT_NAME_NOT_FOUND"),
    (0xC000_0035, "STATUS_OBJECT_NAME_COLLISION"),
    (0xC000_0039, "STATUS_OBJECT_PATH_INVALID"),
    (0xC000_003A, "STATUS_OBJECT_PATH_NOT_FOUND"),
    (0xC000_003B, "STATUS_OBJECT_PATH_SYNTAX_BAD"),
    (0xC000_0043, "STATUS_SHARING_VIOLATION"),
    (0xC000_007B, "STATUS_INVALID_IMAGE_FORMAT"),
    (0xC000_009A, "STATUS_INSUFFICIENT_RESOURCES"),
    (0xC000_00BB, "STATUS_NOT_SUPPORTED"),
    (0xC000_0101, "STATUS_DIRECTORY_NOT_EMPTY"),
    (0xC000_0135, "STATUS_DLL_NOT_FOUND"),
    (0xC000_0142, "STATUS_DLL_INIT_FAILED"),
    (0xC000_0225, "STATUS_NOT_FOUND"),
];

/// Render a status code the way a human can act on it:
///
/// ```text
/// NTSTATUS 0xC000003A STATUS_OBJECT_PATH_NOT_FOUND (as HRESULT 0xD000003A): The object path was not found.
/// ```
///
/// `raw` may be either a bare NTSTATUS or its `HRESULT_FROM_NT` form; the
/// FACILITY_NT bit is stripped so both spellings decode identically.
#[cfg(target_os = "windows")]
fn describe_status(raw: u32) -> String {
    let looks_like_nt_hresult = raw & FACILITY_NT_BIT != 0 && (raw >> 30) == 0b11;
    let nt = if looks_like_nt_hresult {
        raw & !FACILITY_NT_BIT
    } else {
        raw
    };
    let name = NT_STATUS_NAMES.iter().find(|(code, _)| *code == nt).map(|(_, name)| *name);

    let mut out = format!("NTSTATUS 0x{nt:08X}");
    if let Some(name) = name {
        out.push(' ');
        out.push_str(name);
    }
    if looks_like_nt_hresult {
        out.push_str(&format!(" (as HRESULT 0x{raw:08X})"));
    }
    if let Some(text) = nt_status_message(nt) {
        out.push_str(": ");
        out.push_str(&text);
    }
    out
}

/// Resolve an NTSTATUS to its system message text via ntdll's message
/// table.  `FORMAT_MESSAGE_FROM_SYSTEM` alone does **not** cover NTSTATUS
/// values — the table lives in `ntdll.dll`, which is why the caller must
/// pass its module handle with `FORMAT_MESSAGE_FROM_HMODULE`.  See
/// <https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-formatmessagew>.
#[cfg(target_os = "windows")]
fn nt_status_message(status: u32) -> Option<String> {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        FORMAT_MESSAGE_FROM_HMODULE, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    let ntdll_name: Vec<u16> = "ntdll.dll".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `ntdll.dll` is loaded into every Win32 process, so the
    // handle is valid; `GetModuleHandleW` does not increment a refcount
    // and the returned handle must not be freed.
    let ntdll = unsafe { GetModuleHandleW(ntdll_name.as_ptr()) };
    if ntdll.is_null() {
        return None;
    }
    let mut buffer = [0u16; 512];
    // SAFETY: `buffer` is a valid writable slice of `buffer.len()` u16s,
    // and `FORMAT_MESSAGE_IGNORE_INSERTS` means the `arguments` pointer is
    // never dereferenced.
    let len = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_FROM_HMODULE | FORMAT_MESSAGE_IGNORE_INSERTS,
            ntdll.cast(),
            status,
            0,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            std::ptr::null(),
        )
    };
    if len == 0 {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..len as usize]);
    let text = text.trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// Wrap a WinFsp failure with the operation, the object it was working
/// on, and a decoded status.
///
/// # Why every call site funnels through [`FspError`]
///
/// `winfsp::host` (`FileSystemHost::new` / `mount` / `start`) reports
/// through `windows::core::Error`, and **that type must never be
/// formatted here**.  Its `Display` and `Debug` both call
/// `HRESULT::message()`, which in `windows-core` 0.52 does
///
/// ```text
/// let size = FormatMessageW(FORMAT_MESSAGE_ALLOCATE_BUFFER | FORMAT_MESSAGE_FROM_SYSTEM, …, &mut message.0, …);
/// HSTRING::from_wide(wide_trim_end(std::slice::from_raw_parts(message.0 as *const u16, size as usize)))
/// ```
///
/// `FORMAT_MESSAGE_FROM_SYSTEM` has no text for a FACILITY_NT HRESULT, so
/// `FormatMessageW` returns 0 and leaves the buffer pointer NULL — and
/// `slice::from_raw_parts(NULL, 0)` is undefined behaviour.  A release
/// build silently produces the `{:#010X}` fallback (which is exactly
/// where the original bare `Error: 0xD000003A` came from); a **debug**
/// build trips the `unsafe precondition` check and *aborts the process*.
/// Formatting the error would therefore have made the debug host die even
/// harder than it already did.
///
/// [`FspError`]'s conversion reads only `Error::code()`, never
/// `message()`, and `FspError::to_ntstatus` normalizes every variant
/// (HRESULT / WIN32 / NTSTATUS / IO) to a plain NTSTATUS we can decode
/// ourselves against ntdll's message table.  `FspError`'s own `Display`
/// is just the discriminant name (`"NTRESULT"`, `"WIN32"`, …) and is
/// deliberately not used.
#[cfg(target_os = "windows")]
fn fsp_failure(operation: &str, subject: &str, err: impl Into<FspError>) -> anyhow::Error {
    let err: FspError = err.into();
    anyhow::anyhow!(
        "{operation} failed on {subject}: {}",
        describe_status(err.to_ntstatus() as u32)
    )
}

/// Is the mount-point argument a bare drive letter (`"X:"`) rather than a
/// directory path?  WinFsp accepts both; only the directory form has a
/// filesystem object we can preflight.
#[cfg(target_os = "windows")]
fn mount_arg_is_drive_letter(mount_point: &Path) -> bool {
    let s = mount_point.to_string_lossy();
    matches!(s.as_bytes(), [c, b':'] | [c, b':', b'\\'] | [c, b':', b'/'] if c.is_ascii_alphabetic())
}

/// Diagnose a directory mount point that WinFsp will not be able to claim.
///
/// The case worth catching early is a **dangling reparse point**: WinFsp
/// implements a directory mount by stamping the directory with an
/// `IO_REPARSE_TAG_MOUNT_POINT` reparse point naming the volume device it
/// created.  If the machine stops without letting the WinFsp FSD clean up
/// (bugcheck, hard reset, power loss) the reparse point survives the
/// reboot and the volume does not.  Every path-following open of that
/// name then returns `STATUS_OBJECT_PATH_NOT_FOUND` — including WinFsp's
/// own `FspFileSystemSetMountPoint`, which is where `0xD000003A` came
/// from.
///
/// The trap that let it go unnoticed: Windows reports the Win32 spelling
/// (`ERROR_PATH_NOT_FOUND`) and Rust maps it to
/// `io::ErrorKind::NotFound`, identical to a path that simply does not
/// exist.  `symlink_metadata` opens with `FILE_FLAG_OPEN_REPARSE_POINT`
/// and is the only probe that tells the two apart.
///
/// Returns `None` when nothing is detectably wrong (including for a
/// *live* reparse point, which is a healthy mount).
#[cfg(target_os = "windows")]
fn describe_mount_point_problem(mount_point: &Path) -> Option<String> {
    if mount_arg_is_drive_letter(mount_point) {
        return None;
    }
    match std::fs::symlink_metadata(mount_point) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if std::fs::metadata(mount_point).is_ok() {
                // Traversable: a live mount or a healthy junction.
                return None;
            }
            let target = std::fs::read_link(mount_point)
                .map(|t| t.display().to_string())
                .unwrap_or_else(|_| "<unreadable>".to_string());
            Some(format!(
                "it is a DANGLING reparse point (junction) -> {target}. Its target no \
                 longer exists, so every open of this path fails with \
                 STATUS_OBJECT_PATH_NOT_FOUND (0xC000003A). This is what an unclean \
                 machine shutdown leaves behind when the WinFsp FSD never got to \
                 remove the mount point. Remove it with: rmdir \"{}\"  (that unlinks \
                 the junction only, never its target).",
                mount_point.display()
            ))
        }
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = mount_point.parent()?;
            if parent.as_os_str().is_empty() || parent.exists() {
                None
            } else {
                Some(format!(
                    "its parent directory {} does not exist; WinFsp creates the \
                     mount-point leaf but not the path above it",
                    parent.display()
                ))
            }
        }
        Err(_) => None,
    }
}

/// Whether a `FspFileSystemSetMountPoint` failure means the mount point is
/// already in use — owned by another host or volume — as opposed to unusable
/// for any other reason.
///
/// `STATUS_OBJECT_NAME_COLLISION` is what WinFsp reports for a drive letter
/// that is already defined and for a directory mount point that already
/// exists (`FspMountSet_*` in
/// <https://github.com/winfsp/winfsp/blob/master/src/dll/mount.c>). Both the
/// plain NTSTATUS and its `HRESULT_FROM_NT` form are accepted.
#[cfg(target_os = "windows")]
fn mount_status_means_in_use(status: u32) -> bool {
    let collision = STATUS_OBJECT_NAME_COLLISION as u32;
    status == collision || status == collision | FACILITY_NT_BIT
}

/// Context line attached to a `FspFileSystemSetMountPoint` failure.
#[cfg(target_os = "windows")]
fn mount_point_hint(mount_point: &Path) -> String {
    match describe_mount_point_problem(mount_point) {
        Some(problem) => format!("mount point {}: {problem}", mount_point.display()),
        None => format!(
            "mount point {} (entry present: {}, parent present: {})",
            mount_point.display(),
            std::fs::symlink_metadata(mount_point).is_ok(),
            mount_point.parent().map(|p| p.exists()).unwrap_or(false),
        ),
    }
}

/// Everything about this invocation that a post-mortem reader needs.
#[cfg(target_os = "windows")]
fn startup_banner(args: &Args) -> String {
    fn show(value: &Option<PathBuf>) -> String {
        value
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<unset>".to_string())
    }
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("<unknown: {e}>"));
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("<unknown: {e}>"));
    format!(
        "agentharborfs-winfsp-host starting\n\
         \x20 pid                   : {pid}\n\
         \x20 exe                   : {exe}\n\
         \x20 cwd                   : {cwd}\n\
         \x20 mount point           : {mount}\n\
         \x20 --config              : {config}\n\
         \x20 --workspace-root      : {workspace}\n\
         \x20 --backstore           : {backstore}\n\
         \x20 --backstore-root      : {backstore_root}\n\
         \x20 --overlay             : {overlay}\n\
         \x20 --overlay-lower-root  : {overlay_lower}\n\
         \x20 --materialization-mode: {materialization}\n\
         \x20 --instance-nonce      : {nonce}",
        pid = std::process::id(),
        mount = args.mount_point,
        config = show(&args.config),
        workspace = show(&args.workspace_root),
        backstore = args.backstore.as_deref().unwrap_or("<unset>"),
        backstore_root = show(&args.backstore_root),
        overlay = args.overlay.as_deref().unwrap_or("<unset>"),
        overlay_lower = show(&args.overlay_lower_root),
        materialization = args.materialization_mode.as_deref().unwrap_or("<unset>"),
        nonce = args.instance_nonce.as_deref().unwrap_or("<unset>"),
    )
}

/// The *effective* configuration, after CLI defaults and `--config` have
/// been resolved.  Without this the log cannot answer "which directory is
/// the overlay actually reading through?", which is the first question
/// asked of every AgentHarborFS read-through bug.
#[cfg(target_os = "windows")]
fn config_banner(config: &agentharborfs_core::FsConfig) -> String {
    let backstore = match &config.backstore {
        agentharborfs_core::BackstoreMode::InMemory => "in-memory".to_string(),
        agentharborfs_core::BackstoreMode::HostFs {
            root,
            prefer_native_snapshots,
        } => format!(
            "hostfs root={} prefer_native_snapshots={prefer_native_snapshots}",
            root.display()
        ),
        other => format!("{other:?}"),
    };
    format!(
        "agentharborfs-winfsp-host effective configuration\n\
         \x20 backstore             : {backstore}\n\
         \x20 overlay.enabled       : {enabled}\n\
         \x20 overlay.lower_root    : {lower}\n\
         \x20 overlay.materialization: {materialization:?}\n\
         \x20 overlay.visible_subdir: {subdir}",
        enabled = config.overlay.enabled,
        lower = config
            .overlay
            .lower_root
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<none>".to_string()),
        materialization = config.overlay.materialization,
        subdir = config
            .overlay
            .visible_subdir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<none>".to_string()),
    )
}

fn main() -> Result<()> {
    let args = Args::parse();
    // Through ah_logging, so that every record passes its credential-scrubbing
    // writer; AgentHarborFS daemons default to `warn`
    // (specs/Logging-Guidelines.md § "Implementation Requirements"). Set up
    // before the platform check, so the host logs alike everywhere.
    let _logging_guard = args.logging.clone().init_with_default_level(
        "agentharborfs-winfsp-host",
        false,
        CliLogLevel::Warn,
    )?;
    tracing::info!(mount_point = %args.mount_point, "AgentHarborFS WinFsp host starting");

    #[cfg(not(target_os = "windows"))]
    {
        anyhow::bail!("agentharborfs-winfsp-host is Windows-only");
    }

    #[cfg(target_os = "windows")]
    {
        // This process is normally spawned detached with stderr redirected
        // into `target/<profile>/agentharborfs-winfsp-host-<mount-hash>.log` (see
        // `ah_fs_snapshots::winfsp_host::host_log_path`).  That log is
        // the ONLY artifact anyone gets when the host dies during startup,
        // so record what we were asked to do before anything can fail.
        eprintln!("{}", startup_banner(&args));

        let _init = winfsp_init().map_err(|err| {
            fsp_failure(
                "winfsp_init (LoadLibrary winfsp-x64.dll)",
                "the WinFsp runtime DLL — is WinFsp installed, and is \
                 %ProgramFiles(x86)%\\WinFsp\\bin on PATH?",
                err,
            )
        })?;

        // `_backstore_session` holds this process's backstore lease for as
        // long as the process lives (the loop at the end never returns).
        let (config, _backstore_session) = if let Some(ref config_path) = args.config {
            let data = std::fs::read_to_string(config_path).map_err(|err| {
                anyhow::anyhow!("reading --config {}: {err}", config_path.display())
            })?;
            let config =
                serde_json::from_str::<agentharborfs_core::FsConfig>(&data).map_err(|err| {
                    anyhow::anyhow!("parsing --config {}: {err}", config_path.display())
                })?;
            (config, None)
        } else {
            build_config_from_cli(&args)?
        };
        eprintln!("{}", config_banner(&config));

        // Fail *here*, with an explanation, rather than inside WinFsp with
        // a bare status code.  See `describe_mount_point_problem`.
        if let Some(problem) = describe_mount_point_problem(Path::new(&args.mount_point)) {
            anyhow::bail!("mount point {} is unusable: {problem}", args.mount_point);
        }

        // Start counting BEFORE the filesystem is mounted, so that no
        // callback can run against an un-enabled counter set and silently
        // under-report.  Reported on stderr because the host's stderr is
        // redirected into its log file and is the only artifact an
        // operator gets (see the startup banner comment above).
        match op_counters::init(&args.mount_point) {
            Some(path) => eprintln!(
                "agentharborfs-winfsp-host: publishing per-callback operation counts and \
                 latencies to {} (every 100 ms; see the `op_counters` module docs)",
                path.display()
            ),
            None => eprintln!(
                "agentharborfs-winfsp-host: operation counters disabled (set {} to a file path \
                 to enable)",
                op_counters::COUNTERS_PATH_ENV
            ),
        }
        // The escape census is a separate gate on purpose: it must be
        // possible to enable it without enabling the aggregate counters
        // (so T4 observes nothing new) and to ablate it independently.
        match op_counters::census::init(&args.mount_point) {
            Some(path) => eprintln!(
                "agentharborfs-winfsp-host: publishing the per-PATH escape census to {} \
                 (every >= 1 s; see the `op_counters::census` module docs)",
                path.display()
            ),
            None => eprintln!(
                "agentharborfs-winfsp-host: escape census disabled (set {} to a file path \
                 to enable)",
                op_counters::CENSUS_PATH_ENV
            ),
        }

        let core = Arc::new(
            FsCore::new(config).map_err(|err| anyhow::anyhow!("FsCore::new failed: {err:?}"))?,
        );
        let context =
            AgentHarborFsWinFsp::new(core).with_instance_nonce(args.instance_nonce.as_deref());

        // -- Cygwin/MSYS2 fork compatibility on WinFsp overlay --
        //
        // Cygwin's `fork()` re-execs the parent binary in a fresh
        // child, then replays the parent's writable address space via
        // Windows section objects.  Every cygwin runtime DLL
        // (`msys-2.0.dll` for Git Bash, `cygwin1.dll` for upstream
        // Cygwin) MUST land at the same VA in the child or its
        // `DllMain` returns FALSE → child exits 0xC0000142 /
        // STATUS_DLL_INIT_FAILED → parent retries → bash gives up
        // with "fork: Resource temporarily unavailable".  See
        // <https://winfsp.dev/doc/SSHFS-Port-Case-Study/> and
        // <https://chromium.googlesource.com/chromium/src/+/master/docs/cygwin_dll_remapping_failure.md>.
        //
        // ⚠ THE RATIONALE BELOW IS WRONG, AND THE SETTINGS ARE KEPT
        // ANYWAY.  Read this paragraph before changing anything here.
        //
        // The original reasoning was: "when cwd is on a WinFsp mount,
        // the kernel driver's I/O manager + cache manager keep section
        // objects backed by user-mode VM in our address space, and any
        // still alive when fork-replay runs can sit at the VA the child
        // wants for `msys-2.0.dll`".  That cannot happen:
        //
        //   * THIS process is not the forking process.  A virtual
        //     address is per-process; allocations in
        //     `agentharborfs-winfsp-host.exe` cannot displace
        //     `msys-2.0.dll` inside `bash.exe`.
        //   * `file_info_timeout` and `flush_and_purge_on_cleanup` do
        //     not touch any client's user-mode VM.  Per WinFsp's own
        //     `FSP_FSCTL_VOLUME_PARAMS` in
        //     `winfsp-sys/winfsp/inc/winfsp/fsctl.h`, `FileInfoTimeout`
        //     (:204) is a "FileInfo/Security/VolumeInfo timeout
        //     (millis)" and `FlushAndPurgeOnCleanup` (:221) "keeps file
        //     off \"standby\" list" — a metadata cache lifetime and a
        //     system standby-list control, both declared under the
        //     header's `/* kernel-mode flags */` block (:216).
        //
        // They are NOT relaxed here regardless, because the *empirical*
        // claim — that these settings reduce the observed Cygwin fork
        // failure rate — has not been disproven, only its explanation.
        // Flipping a correctness-affecting default on the strength of an
        // argument would be exactly the mistake that produced this
        // comment.  Instead both are overridable at runtime (see the
        // env vars below) so the experiment can be run;
        // `specs/AgentHarborFS/Cygwin-Binary-Rebasing.md`
        // § "Correction (2026-09-16)" states it, and
        // `docs/AgentHarborFS-Overhead-Research-Log.md` O4/O5 record
        // that these two settings cost 22–33 % of the metadata overhead
        // on the **shipping** Windows transport.
        //
        // The original per-setting notes follow, with the same caveat:
        //
        //   * `case_sensitive_search(false)` — Cygwin case-folds
        //     internally and ships with the Windows-default
        //     case-insensitive expectation; mismatched semantics
        //     widen the window in which the kernel holds an extra
        //     cached name-lookup section per affected handle.
        //   * `AlwaysUseDoubleBuffering(0)` — winfsp-rs's
        //     `VolumeParams::new()` forcibly sets this to 1, which
        //     causes the WinFsp kernel driver to allocate per-IRP
        //     double-buffer pages inside the **calling process's**
        //     user-mode VM.  Those allocations land at exactly the
        //     high addresses Cygwin needs, and they are the only
        //     volume-params bit not exposed through the safe
        //     setter list.  Flip the bit directly via the underlying
        //     FFI struct (which is `pub(crate)` in the wrapper but
        //     `#[repr(transparent)]`).
        //   * `file_info_timeout(0)` — disables in-kernel caching of
        //     file metadata: every getattr round-trips to user-mode
        //     and the kernel never accumulates stale file-info
        //     sections in the calling process.
        //   * `flush_and_purge_on_cleanup(true)` — forces immediate
        //     cache-section drop on every Cleanup IRP (i.e. when a
        //     handle's last reference is released).  Without this,
        //     WinFsp keeps the section alive until *last-handle*
        //     close, which means the parent's still-open sections
        //     are exactly the user-mode pages that collide with the
        //     child's msys-2.0.dll remap.
        //
        // The combination measurably reduces the frequency of the
        // failure (e.g. `bench-nim-bootstrap.sh` no longer dies at
        // the first `$(grep…)`) but does NOT fully eliminate the
        // statistical Windows-VM-layout collision — that would
        // require Cygwin-side `rebaseall` or a kernel-mode WinFsp
        // change beyond the user-mode adapter's reach.  Regression
        // coverage lives in
        // `crates/agentharborfs-e2e-tests/tests/winfsp_cygwin_fork.rs`.
        let mut volume_params = VolumeParams::new();
        volume_params
            .filesystem_name("AgentHarborFS")
            .case_preserved_names(true)
            .case_sensitive_search(false)
            .unicode_on_disk(true)
            .persistent_acls(false)
            // Windows-Sandbox-Transparency M4: links on the volume — host
            // links in a carve-out or read-only passthrough directory, and
            // link nodes of the branch — are reported and resolved through
            // WinFsp's reparse-point interface (`src/reparse.rs`).  Without it
            // WinFsp's driver refuses `FSCTL_SET_REPARSE_POINT` with
            // `STATUS_INVALID_DEVICE_REQUEST`, so `mklink /J` failed in every
            // carve-out the § 5.8 device map redirects here.
            // `reparse_points_access_check` stays off: NTFS's
            // `SeCreateSymbolicLinkPrivilege` rule is applied by NTFS itself
            // for a host link (the adapter sets it on the host), and an
            // unprivileged symbolic link is allowed outside the sandbox in
            // Developer Mode, which the branch cannot tell apart.
            .reparse_points(true)
            // Kept on although the adapter implements no streams (no
            // `get_stream_info`; every open is of the default stream): the
            // bit also decides which names WinFsp accepts (`file:stream`,
            // `file::$DATA`), and changing that is not this flag's job.
            // A sandboxed program never sees this volume's flags for a
            // redirected drive: the interpose shim reports the host volume's,
            // restricted to what this stack implements, without named streams
            // (`agentharborfs_proto::volume_features`,
            // `Local-Sandboxing-on-Windows.md` § 5.8).
            .named_streams(true)
            .device_control(true)
            // POSIX semantics (2026-10-08): WinFsp's driver passes
            // `FileDispositionInformationEx` and `FileRenameInformationEx`
            // through instead of refusing them `STATUS_INVALID_PARAMETER`.
            // A POSIX-semantics delete then reaches `Cleanup` with
            // `FspCleanupDelete` at the deleting open's own cleanup, while
            // other opens hold the object, and the adapter takes the name
            // there (a carve-out's on the host, `cleanup_carveout`) — as NTFS
            // does, and as `DeleteFileW` asks for first. A rename's
            // `FILE_RENAME_*` flags are read from the request
            // (`current_rename_flags`). (winfsp.h, `Cleanup`;
            // <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>.)
            .supports_posix_unlink_rename(true)
            .read_only_volume(false)
            .file_info_timeout(cygwin_guard_file_info_timeout_ms())
            .flush_and_purge_on_cleanup(cygwin_guard_flush_and_purge_on_cleanup())
            .max_component_length(255)
            .sector_size(4096)
            .sectors_per_allocation_unit(1)
            .volume_serial_number(0xA11F_5001);

        // SAFETY: `winfsp::host::VolumeParams` is
        // `#[repr(transparent)]` over `FSP_FSCTL_VOLUME_PARAMS` —
        // see winfsp-0.11.3/src/host/volumeparams.rs.  Same layout,
        // same size, same alignment — transmuting a
        // `&mut VolumeParams` to `&mut FSP_FSCTL_VOLUME_PARAMS` is
        // a documented invariant of `#[repr(transparent)]`.
        unsafe {
            let raw: &mut winfsp_sys::FSP_FSCTL_VOLUME_PARAMS =
                std::mem::transmute(&mut volume_params);
            raw.set_AlwaysUseDoubleBuffering(0);
        }

        let mut host = FileSystemHost::new(volume_params, context).map_err(|err| {
            fsp_failure(
                "FspFileSystemCreate (FileSystemHost::new)",
                "volume parameters",
                err,
            )
        })?;
        if let Err(err) = host.mount(args.mount_point.clone()) {
            let err: FspError = err.into();
            let in_use = mount_status_means_in_use(err.to_ntstatus() as u32);
            let error = fsp_failure(
                "FspFileSystemSetMountPoint (FileSystemHost::mount)",
                &args.mount_point,
                err,
            )
            .context(mount_point_hint(Path::new(&args.mount_point)));
            if in_use {
                // Another host (or volume) owns the mount point. Exit at once,
                // with the code the launcher recognizes, rather than through
                // `main`'s generic error code 1: a launcher that sees this code
                // knows the mount point is taken and that whatever answers
                // there is not this host (`agentharborfs_proto::host_identity`).
                // Rendered exactly as `main` returning the error would be.
                eprintln!("Error: {error:?}");
                std::process::exit(
                    agentharborfs_proto::host_identity::EXIT_MOUNT_POINT_IN_USE as i32,
                );
            }
            return Err(error);
        }
        host.start().map_err(|err| {
            fsp_failure(
                "FspFileSystemStartDispatcher (FileSystemHost::start)",
                &args.mount_point,
                err,
            )
        })?;

        info!(mount = %args.mount_point, "AgentHarborFS WinFSP host started");
        println!(
            "Mounted AgentHarborFS at {}. Press Ctrl+C to stop.",
            args.mount_point
        );

        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod resolve_winfsp_path_tests {
    use super::*;

    fn bid(v: u64) -> BranchId {
        BranchId(v)
    }

    /// Format a branch path string the way WinFSP delivers it:
    /// always backslash-separated, always with a leading backslash.
    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// Build a per-branch prefix lookup closure that returns the same
    /// owned `Vec<String>` for every branch — the unit tests only
    /// exercise the path-walk logic, not the per-branch wiring.
    fn const_prefix(components: &[&str]) -> impl Fn(BranchId) -> Vec<String> {
        let owned: Vec<String> = components.iter().map(|s| s.to_string()).collect();
        move |_id| owned.clone()
    }

    #[test]
    fn branch_root_with_empty_prefix() {
        // \branches\0000000000000001  → BranchRoot(1)
        let id = bid(1);
        let path = p(&format!(r"\branches\{:016x}", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&[])),
            ResolvedPath::BranchRoot(id)
        );
    }

    #[test]
    fn branch_root_with_non_empty_prefix_still_branch_root() {
        // The variant is still BranchRoot — callers branch on
        // the branch's workspace prefix being empty to decide whether
        // to treat it as a depth-0 ghost dir.
        let id = bid(2);
        let path = p(&format!(r"\branches\{:016x}", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchRoot(id)
        );
    }

    #[test]
    fn first_prefix_component_becomes_ghost_depth_1() {
        let id = bid(3);
        let path = p(&format!(r"\branches\{:016x}\ah", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPrefixGhost(id, 1)
        );
    }

    #[test]
    fn full_prefix_resolves_to_branch_root_path() {
        let id = bid(4);
        let path = p(&format!(r"\branches\{:016x}\ah\dev", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPath(id, PathBuf::from("/"))
        );
    }

    #[test]
    fn trailing_component_after_prefix_is_branch_relative() {
        let id = bid(5);
        let path = p(&format!(r"\branches\{:016x}\ah\dev\foo", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPath(id, PathBuf::from("/foo"))
        );
    }

    /// A component that does not match the branch's workspace prefix is
    /// **read-only passthrough**, not `NotFound`.
    ///
    /// Re-grounded assertion (was `ResolvedPath::NotFound`).  The
    /// sandbox's per-process device map redirects a whole DOS drive
    /// letter into the branch root, so every path on that drive — the
    /// toolchain, sibling checkouts, package caches — arrives through
    /// this resolver.  `NotFound` made the entire drive vanish except
    /// the workspace, which is why the device map could never actually
    /// be switched on.
    ///
    /// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2
    /// classifies exactly these paths as **"Read-only passthrough —
    /// Read-only host access after policy approval"**, and §5.1 requires
    /// the sandbox to "present the host filesystem at its usual drive
    /// letters and paths"; only **Workspace** roots get "full overlay,
    /// writable, session-local upper".  So the resolver must hand back a
    /// passthrough target and the adapter must deny writes to it — which
    /// `deny_if_readonly_write` does unconditionally for this variant.
    #[test]
    fn non_matching_first_component_is_readonly_passthrough() {
        let id = bid(6);
        let path = p(&format!(r"\branches\{:016x}\bar", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPassthrough(
                id,
                PassthroughPath::on_workspace_drive(PathBuf::from("/bar"))
            )
        );
    }

    /// The mismatch can happen at any depth of the prefix chain, and the
    /// passthrough payload is the full drive-relative path (so the host
    /// path reconstruction is unambiguous).
    #[test]
    fn mismatch_deeper_in_the_prefix_chain_is_readonly_passthrough() {
        let id = bid(66);
        let path = p(&format!(r"\branches\{:016x}\ah\other\thing.txt", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev", "agent-harbor"])),
            ResolvedPath::BranchPassthrough(
                id,
                PassthroughPath::on_workspace_drive(PathBuf::from("/ah/other/thing.txt"))
            )
        );
    }

    /// `<id>@<L>` is the branch's view of drive `<L>:` (a drive other than
    /// its workspace's, redirected because a session root is on it): the
    /// view's root is that drive's root, and everything under it is
    /// passthrough on THAT drive — never the workspace prefix walk, whatever
    /// the prefix is.  Before 2026-10-03 the launcher pointed such a drive at
    /// `<id>` itself, so `C:\Windows\System32\…` resolved through the
    /// workspace's drive; see `PassthroughDrive::Other`.
    #[test]
    fn other_drive_view_is_passthrough_on_that_drive() {
        let id = bid(0xab);
        let other = |rel: &str| {
            ResolvedPath::BranchPassthrough(
                id,
                PassthroughPath {
                    drive: PassthroughDrive::Other('C'),
                    rel: PathBuf::from(rel),
                },
            )
        };
        let lookup = || const_prefix(&["ah", "dev"]);
        assert_eq!(
            resolve_winfsp_path(&p(r"\branches\00000000000000ab@C"), lookup()),
            other("/")
        );
        assert_eq!(
            resolve_winfsp_path(
                &p(r"\branches\00000000000000ab@c\Windows\System32\cmd.exe"),
                lookup()
            ),
            other("/Windows/System32/cmd.exe")
        );
        // A path that spells the workspace prefix is still just a path on
        // the other drive.
        assert_eq!(
            resolve_winfsp_path(&p(r"\branches\00000000000000ab@C\ah\dev\x"), lookup()),
            other("/ah/dev/x")
        );
    }

    /// Only `<canonical id>@<one letter>` is a drive view; anything else
    /// under `\branches\` that is not a canonical id stays `NotFound`.
    #[test]
    fn malformed_other_drive_views_are_not_found() {
        for name in [
            r"\branches\00000000000000ab@",
            r"\branches\00000000000000ab@CD",
            r"\branches\00000000000000ab@1",
            r"\branches\00000000000000AB@C",
            r"\branches\ab@C",
            r"\branches\@C",
        ] {
            assert_eq!(
                resolve_winfsp_path(&p(name), const_prefix(&["ah"])),
                ResolvedPath::NotFound,
                "{name}"
            );
        }
    }

    #[test]
    fn prefix_match_is_case_insensitive() {
        let id = bid(7);
        let path = p(&format!(r"\branches\{:016x}\AH\Dev\foo", id.0));
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::BranchPath(id, PathBuf::from("/foo"))
        );
    }

    #[test]
    fn workspace_path_is_unaffected_by_prefix() {
        // Top-level non-branches paths still resolve to WorkspacePath
        // verbatim regardless of the configured workspace prefix.
        let path = p(r"\some\file.txt");
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::WorkspacePath(PathBuf::from("/some/file.txt"))
        );
    }

    #[test]
    fn control_dir_is_unaffected_by_prefix() {
        let path = p(r"\.agentharborfs\control");
        assert_eq!(
            resolve_winfsp_path(&path, const_prefix(&["ah", "dev"])),
            ResolvedPath::ControlFile
        );
    }
}

/// Read-only passthrough: reconstructing the host path of a
/// **non-workspace** location on the redirected drive.
///
/// The sandbox's per-process device map redirects a whole DOS drive
/// letter into the branch root, so paths like
/// `D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe` arrive at this adapter
/// even though only `D:\ah\dev\agent-harbor` is the workspace.
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2
/// classifies those as **read-only passthrough** ("Read-only host access
/// after policy approval") while §5.1 requires the sandbox to "present
/// the host filesystem at its usual drive letters and paths".  These
/// tests pin both halves: the path must reconstruct to the real host
/// object (so the toolchain stays *reachable* from inside the sandbox),
/// and the reconstruction must never be able to wander off the drive
/// root.
#[cfg(all(test, target_os = "windows"))]
mod passthrough_path_tests {
    use super::{
        drive_root_from_lower_root, drive_root_from_workspace_roots, join_drive_relative,
        other_drive_root,
    };
    use std::path::{Path, PathBuf};

    fn prefix(components: &[&str]) -> Vec<String> {
        components.iter().map(|s| s.to_string()).collect()
    }

    /// One host process serves branches for MANY workspaces, so the drive
    /// root must come from the branch's OWN `workspace_roots`, never from
    /// the host's process-wide `--workspace-root`.
    ///
    /// Regression gate for the defect that made `sandbox_workspace_agentharborfs_windows`
    /// 3/27 with every failure reported as
    /// `Sandboxed command exited with code -1073741515` (0xC0000135
    /// `STATUS_DLL_NOT_FOUND`): the e2e suite's workspaces live under
    /// `std::env::temp_dir()`, while the shared test host is started with
    /// `--workspace-root D:\ah\dev\agent-harbor`.  Deriving the drive root
    /// from that global value failed the componentwise check for every
    /// such branch, the fail-closed path disabled passthrough entirely,
    /// and the sandboxed child could no longer resolve its own image or
    /// its imported DLLs on the redirected drive.
    ///
    /// The assertion is the positive contract required by
    /// `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
    /// M4 (line 151, "Ensure `ReadOnlyPassthrough` READS still succeed")
    /// and M5 (line 180, the device map "must not break `rustc.exe`
    /// self-exec or `link.exe` system-lib access").
    #[test]
    fn drive_root_comes_from_the_branch_policy_not_the_hosts_own_workspace() {
        // The branch's workspace: a temp dir on C:, 6 components deep.
        let branch_prefix = prefix(&["Users", "zahary", "AppData", "Local", "Temp", ".tmpQ5cYD4"]);
        let branch_workspace = PathBuf::from(r"C:\Users\zahary\AppData\Local\Temp\.tmpQ5cYD4");
        // The host's own `--workspace-root`, which has nothing to do with
        // this branch.
        let host_lower_root = PathBuf::from(r"D:\ah\dev\agent-harbor");

        assert_eq!(
            drive_root_from_lower_root(&host_lower_root, &branch_prefix),
            None,
            "sanity: the host's global lower_root cannot describe this branch"
        );
        assert_eq!(
            drive_root_from_workspace_roots(&[branch_workspace], &branch_prefix),
            Some(PathBuf::from(r"C:\")),
            "the branch's own §5.2 workspace root must yield its drive root, so \
             non-workspace paths on the redirected drive (the child's own \
             bash.exe, its MSYS runtime DLLs, System32) stay readable and \
             executable instead of resolving to STATUS_OBJECT_NAME_NOT_FOUND"
        );
    }

    /// A policy listing several workspaces must not widen what the branch
    /// exposes: only the root whose tail matches THIS branch's prefix is
    /// accepted, and an unrelated-only list still fails closed.
    #[test]
    fn only_a_matching_workspace_root_is_accepted() {
        let branch_prefix = prefix(&["ws", "b"]);
        let unrelated = PathBuf::from(r"E:\somewhere\else");
        let matching = PathBuf::from(r"F:\ws\b");

        assert_eq!(
            drive_root_from_workspace_roots(&[unrelated.clone(), matching.clone()], &branch_prefix),
            Some(PathBuf::from(r"F:\")),
            "the matching root must be selected even when it is not first"
        );
        assert_eq!(
            drive_root_from_workspace_roots(&[unrelated], &branch_prefix),
            None,
            "a policy with no matching workspace root must fail closed rather \
             than expose an unrelated volume read-only"
        );
        assert_eq!(
            drive_root_from_workspace_roots(&[], &branch_prefix),
            None,
            "an empty workspace_roots list must fall through, not guess"
        );
    }

    /// The bench machine's exact shape: workspace `D:\ah\dev\agent-harbor`,
    /// toolchain `D:\blocksense-dev-deps\...`.
    #[test]
    fn non_workspace_tool_on_the_redirected_drive_reconstructs_to_its_host_path() {
        let lower = PathBuf::from(r"D:\ah\dev\agent-harbor");
        let root = drive_root_from_lower_root(&lower, &prefix(&["ah", "dev", "agent-harbor"]))
            .expect("drive root must derive from lower_root + workspace prefix");
        assert_eq!(root, PathBuf::from(r"D:\"));

        let host = join_drive_relative(
            &root,
            Path::new("/blocksense-dev-deps/mingw-gcc/bin/gcc.exe"),
        )
        .expect("a non-workspace path on the redirected drive must reconstruct");
        assert_eq!(
            host,
            PathBuf::from(r"D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe"),
            "a tool outside the workspace but on the redirected drive must resolve \
             back to its real host path. Returning NotFound instead makes the entire \
             drive vanish except the workspace, which severs the compiler, the SDKs \
             and every package cache from the sandboxed build \
             (Local-Sandboxing-on-Windows.md 5.1/5.2)."
        );
    }

    /// Prefix matching is case-insensitive, like the rest of the Windows
    /// path surface.
    #[test]
    fn drive_root_derivation_is_case_insensitive() {
        let lower = PathBuf::from(r"D:\AH\Dev\Agent-Harbor");
        assert_eq!(
            drive_root_from_lower_root(&lower, &prefix(&["ah", "dev", "agent-harbor"])),
            Some(PathBuf::from(r"D:\"))
        );
    }

    /// Fail closed.  If the prefix and the lower root disagree we do NOT
    /// know which volume the branch is shaped after, and guessing would
    /// expose an unrelated part of the host filesystem read-only.
    #[test]
    fn mismatched_prefix_yields_no_drive_root() {
        let lower = PathBuf::from(r"D:\ah\dev\agent-harbor");
        assert_eq!(
            drive_root_from_lower_root(&lower, &prefix(&["ah", "dev", "something-else"])),
            None,
            "a prefix that does not match the lower root must disable passthrough \
             entirely rather than resolve against a guessed drive root"
        );
        assert_eq!(
            drive_root_from_lower_root(&lower, &prefix(&["ah", "dev", "agent-harbor", "extra"])),
            None,
            "a prefix longer than the lower root must not walk past the drive root"
        );
    }

    /// A branch whose workspace sits at the branch root has no drive
    /// shape, so there is no "rest of the drive" to pass through.
    #[test]
    fn empty_prefix_disables_passthrough() {
        assert_eq!(drive_root_from_lower_root(Path::new(r"D:\ws"), &[]), None);
    }

    /// Containment: a passthrough target can never escape the drive root.
    ///
    /// Only `..` needs an explicit guard.  `std::path::Components` is
    /// documented to normalize `.` away ("Occurrences of `.` are
    /// normalized away, except if they are at the beginning of the
    /// path"), so a `.` segment cannot change where the join lands; `..`
    /// is preserved verbatim and is the one that could walk out of the
    /// drive root.
    #[test]
    fn parent_traversal_segments_are_rejected() {
        let root = PathBuf::from(r"D:\");
        for hostile in ["/..", "/a/../../b", "/../../Windows/System32", "/a/.."] {
            assert_eq!(
                join_drive_relative(&root, Path::new(hostile)),
                None,
                "`{hostile}` must be refused, not normalized: WinFsp delivers \
                 canonicalized paths, so a `..` segment here means the input is \
                 untrustworthy and the safe answer is to expose nothing"
            );
        }
    }

    /// The companion to the above: a `.` segment is normalized by
    /// `Components` before we ever see it, so it resolves to the same
    /// host path rather than failing the open.
    #[test]
    fn current_dir_segments_are_normalized_not_rejected() {
        let root = PathBuf::from(r"D:\");
        assert_eq!(
            join_drive_relative(&root, Path::new("/a/./b")),
            Some(PathBuf::from(r"D:\a\b"))
        );
    }

    /// A branch's view of another drive passes through to THAT drive's root,
    /// and joins like the workspace's: `C:\` + `/Windows/System32/cmd.exe`.
    #[test]
    fn another_drive_resolves_to_its_own_root() {
        let root = other_drive_root(Path::new(r"D:\"), 'c').expect("C: is not D:");
        assert_eq!(root, PathBuf::from(r"C:\"));
        assert_eq!(
            join_drive_relative(&root, Path::new("/Windows/System32/cmd.exe")),
            Some(PathBuf::from(r"C:\Windows\System32\cmd.exe"))
        );
        assert_eq!(
            join_drive_relative(&root, Path::new("/")),
            Some(root.clone())
        );
        // A verbatim workspace drive root is recognised too.
        assert_eq!(
            other_drive_root(Path::new(r"\\?\D:\"), 'C'),
            Some(PathBuf::from(r"C:\"))
        );
    }

    /// The view of the workspace's OWN drive through `<id>@<L>` is refused:
    /// it would serve the host workspace — the branch's lower layer — as
    /// passthrough, past the overlay.
    #[test]
    fn the_workspace_drive_has_no_second_view() {
        assert_eq!(other_drive_root(Path::new(r"D:\"), 'D'), None);
        assert_eq!(other_drive_root(Path::new(r"D:\"), 'd'), None);
        assert_eq!(other_drive_root(Path::new(r"\\?\D:\"), 'D'), None);
        assert_eq!(other_drive_root(Path::new(r"D:\"), '1'), None);
    }
}

/// Ghost-directory listings: the prefix chain to the workspace **plus**
/// the rest of the host directory as read-only passthrough entries.
///
/// The defect these guard: `list_branch_prefix_ghost` used to emit only
/// `workspace_prefix_components[depth]`, so a ghost directory listed one
/// entry while `open` on any of its host siblings succeeded (spec §5.2
/// row 3, read-only passthrough). Lookup and enumeration disagreed, and
/// every Win32 consumer that resolves a name by enumerating its parent
/// — `cmd`'s `if exist`, `GetLongPathNameW`, and therefore
/// Git-for-Windows' `mingw_getcwd` — reported a non-workspace path on the
/// workspace's drive as missing. `git clone <outside-source>` died with
/// `fatal: unable to get current working directory: No such file or
/// directory` from the `git upload-pack` process whose CWD is that source.
#[cfg(all(test, target_os = "windows"))]
mod ghost_listing_tests {
    use super::*;

    /// `sizeof(FSP_FSCTL_DIR_INFO)` — the fixed header before `FileNameBuf`
    /// (`fsctl.h`: `UINT16 Size`, the 72-byte `FSP_FSCTL_FILE_INFO` at
    /// offset 8, a 24-byte union).  A record whose `Size` is below it is the
    /// end-of-directory marker.
    pub(super) const DIR_INFO_HEADER: usize = 104;

    /// The largest `ReadDirectory` buffer the WinFsp FSD hands user mode
    /// (`FSP_FSCTL_TRANSACT_RSP_BUFFER_SIZEMAX`, 64 KiB less the response
    /// header), which is what an exact-name `FindFirstFileW` gets.
    pub(super) const FSD_READDIR_BUFFER: usize = 65_520;

    /// Decode one reply the way the FSD does: the names it carries, and
    /// whether it ended with the end-of-directory marker.
    pub(super) fn decode_reply(buf: &[u8], len: usize) -> (Vec<String>, bool) {
        let mut names = Vec::new();
        let mut off = 0;
        while off + 2 <= len {
            let size = usize::from(u16::from_le_bytes([buf[off], buf[off + 1]]));
            if size < DIR_INFO_HEADER {
                return (names, true);
            }
            let wide: Vec<u16> = buf[off + DIR_INFO_HEADER..off + size]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            names.push(String::from_utf16(&wide).expect("the adapter emits valid UTF-16"));
            off += (size + 7) & !7;
        }
        (names, false)
    }

    /// **Regression gate for the false end-of-directory** (research log,
    /// 2026-09-24): paging a directory far larger than one FSD buffer must
    /// deliver every entry exactly once and signal the end exactly once, in
    /// the last reply.  Before the fix the first reply already carried the
    /// end marker, so the FSD believed the directory held ~500 entries and
    /// every exact-name lookup past them failed with `ERROR_FILE_NOT_FOUND`.
    #[test]
    fn paging_a_large_directory_loses_nothing_and_ends_only_at_the_end() {
        // 2 000 entries of the shape of a MinGW `include` directory.
        let mut expected: Vec<String> = (0..2000).map(|i| format!("header-{i:05}.h")).collect();
        let entries: Vec<ListEntry> =
            expected.iter().rev().map(|n| (n.clone(), false, 42).into()).collect();
        expected.sort();

        let mut received = Vec::new();
        let mut marker: Option<String> = None;
        let mut replies = 0;
        loop {
            replies += 1;
            assert!(replies <= 64, "paging did not terminate");
            let mut buf = vec![0u8; FSD_READDIR_BUFFER];
            let len = AgentHarborFsWinFsp::emit_dir_entries_after(
                entries.clone(),
                None,
                marker.as_deref(),
                &mut buf,
            )
            .expect("emit") as usize;
            let (names, eof) = decode_reply(&buf, len);
            if !eof {
                assert!(
                    !names.is_empty(),
                    "reply {replies} carried neither entries nor the end marker"
                );
            }
            if let Some(last) = names.last() {
                marker = Some(last.clone());
            }
            received.extend(names);
            if eof {
                break;
            }
        }
        assert!(
            replies >= 3,
            "2 000 entries cannot fit in fewer than three {FSD_READDIR_BUFFER}-byte replies; \
             got {replies} — the end marker was sent early"
        );
        assert_eq!(
            received.len(),
            expected.len(),
            "entries lost or duplicated across pages"
        );
        assert_eq!(received, expected);
    }

    /// A reply that the last entry fills exactly has no room for the end
    /// marker; the next call must then return the marker alone.
    #[test]
    fn a_reply_filled_exactly_is_followed_by_an_end_marker_alone() {
        let entries: Vec<ListEntry> = vec![("only-entry.h".to_string(), false, 1u64).into()];
        let record = (DIR_INFO_HEADER + 2 * "only-entry.h".len() + 7) & !7;
        let mut buf = vec![0u8; record];
        let len = AgentHarborFsWinFsp::emit_dir_entries_after(entries.clone(), None, None, &mut buf)
            .expect("emit") as usize;
        let (names, eof) = decode_reply(&buf, len);
        assert_eq!(names, vec!["only-entry.h".to_string()]);
        assert!(!eof, "the marker cannot fit in an exactly-full buffer");

        let mut buf = vec![0u8; FSD_READDIR_BUFFER];
        let len = AgentHarborFsWinFsp::emit_dir_entries_after(
            entries,
            None,
            Some("only-entry.h"),
            &mut buf,
        )
        .expect("emit") as usize;
        assert_eq!(decode_reply(&buf, len), (Vec::new(), true));
    }

    fn names(entries: &[ListEntry]) -> Vec<String> {
        let mut out: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
        out.sort();
        out
    }

    fn host(entries: &[(&str, bool, u64)]) -> Vec<ListEntry> {
        entries.iter().map(|(n, d, l)| (n.to_string(), *d, *l).into()).collect()
    }

    /// The regression gate: a ghost directory must surface its host
    /// siblings, not just the one component that leads to the workspace.
    #[test]
    fn ghost_listing_includes_host_siblings() {
        let merged = AgentHarborFsWinFsp::merge_ghost_entries(
            host(&[("src", true, 0), ("ws", true, 0), ("notes.txt", false, 17)]),
            Some("ws"),
        );
        assert_eq!(
            names(&merged),
            vec!["notes.txt".to_string(), "src".to_string(), "ws".to_string()],
            "a ghost directory that hides its host siblings makes enumeration \
             disagree with lookup: `open` on `src` succeeds as read-only \
             passthrough while `if exist`/`GetLongPathNameW` report it missing"
        );
    }

    /// The workspace component must appear exactly once even though the
    /// host directory contains it too — a repeated name in one WinFsp
    /// enumeration makes `dir` / `FindNextFileW` report it twice.
    #[test]
    fn workspace_component_is_not_duplicated_and_is_a_directory() {
        let merged = AgentHarborFsWinFsp::merge_ghost_entries(
            host(&[("ws", false, 99), ("other", true, 0)]),
            Some("ws"),
        );
        let ws: Vec<_> = merged.iter().filter(|e| e.name == "ws").collect();
        assert_eq!(ws.len(), 1, "the workspace component must appear once");
        assert!(
            ws[0].is_dir,
            "the path from the branch root to the workspace must always be \
             navigable, so the prefix component is a directory regardless of \
             what the host reports for that name"
        );
        assert_eq!(ws[0].len, 0, "directories report size 0");
    }

    /// Case-insensitive de-duplication: Windows path lookup is
    /// case-insensitive, and the volume is mounted with
    /// `case_sensitive_search(false)`, so `WS` and `ws` are one name.
    #[test]
    fn workspace_component_dedup_is_case_insensitive() {
        let merged = AgentHarborFsWinFsp::merge_ghost_entries(host(&[("WS", true, 0)]), Some("ws"));
        assert_eq!(names(&merged), vec!["ws".to_string()]);
    }

    /// An unreadable host directory must degrade to the old behaviour —
    /// the prefix chain stays navigable rather than the enumeration
    /// failing.
    #[test]
    fn unreadable_host_directory_still_yields_the_prefix_component() {
        let merged = AgentHarborFsWinFsp::merge_ghost_entries(Vec::new(), Some("ws"));
        assert_eq!(names(&merged), vec!["ws".to_string()]);
    }

    /// Past the end of the prefix chain there is no workspace component to
    /// guarantee; the listing is purely the host's.
    #[test]
    fn no_workspace_component_yields_only_host_entries() {
        let merged = AgentHarborFsWinFsp::merge_ghost_entries(host(&[("a", true, 0)]), None);
        assert_eq!(names(&merged), vec!["a".to_string()]);
    }
}

/// Directory-entry name lengths reported to WinFsp.
///
/// The defect these guard: `winfsp::filesystem::WideNameInfo::set_name`
/// NUL-terminates the name and counts the NUL in `FSP_FSCTL_DIR_INFO::Size`,
/// from which WinFsp derives the name length. Every entry this host
/// reported was therefore one character too long, ending in U+0000 —
/// invisible to a plain `dir`, invisible to a prefix wildcard, and fatal to
/// any pattern anchored at the end of the name, which is how Win32 resolves
/// a single path component through a directory. See
/// [`AgentHarborFsWinFsp::set_dir_entry_name`] for the measured symptoms.
/// Paging of the adapter's **own** listings — the virtual root, `\branches`
/// and branch/workspace directories — through FSD-sized `ReadDirectory`
/// buffers.
///
/// The defect these guard (research log, 2026-09-24): all three appended
/// WinFsp's end-of-directory marker unconditionally, so the driver took the
/// first ~64 KiB of entries for the whole directory, exactly as the
/// pass-through listing did before `321d4ab17`.  Two were also wrong in ways
/// that fixing the marker alone would have exposed: the branch/workspace
/// listing resumed by `FsCore::readdir`'s positional cursor, which had
/// already consumed the entry that did not fit (one lost per reply) and was
/// exhausted on a restart; the virtual root listed `.agentharborfs` and
/// `branches` ahead of the workspace's entries whatever their order, so a
/// reply that ended on a workspace name sorting before `branches` re-sent it.
/// Each test drives the real listing function against a real `FsCore`,
/// decodes every reply the way the driver does, and checks the three
/// properties `emit_dir_entries_after` documents.
#[cfg(all(test, target_os = "windows"))]
mod listing_paging_tests {
    use super::ghost_listing_tests::{FSD_READDIR_BUFFER, decode_reply};
    use super::*;
    use agentharborfs_core::{FsConfig, FsLimits};

    /// Entries per listing: at 104 + 2·len bytes per record, rounded to 8,
    /// this is at least three full 65 520-byte replies for every listing
    /// below.
    const MANY: usize = 1_500;

    fn host_with(limits: FsLimits) -> AgentHarborFsWinFsp {
        let config = FsConfig {
            limits,
            ..FsConfig::default()
        };
        AgentHarborFsWinFsp::new(Arc::new(FsCore::new(config).expect("FsCore::new")))
    }

    fn rw_create() -> OpenOptions {
        OpenOptions {
            read: true,
            write: true,
            create: true,
            truncate: false,
            append: false,
            share: vec![ShareMode::Read, ShareMode::Write, ShareMode::Delete],
            stream: None,
        }
    }

    /// Create `names` as empty files under `dir` (`/` or `/sub`) in the
    /// default branch.
    fn create_files(host: &AgentHarborFsWinFsp, dir: &str, names: &[String]) {
        let pid = host.get_client_pid();
        for name in names {
            let path = if dir == "/" {
                format!("/{name}")
            } else {
                format!("{dir}/{name}")
            };
            let handle = host
                .core
                .create(&pid, Path::new(&path), &rw_create())
                .unwrap_or_else(|e| panic!("create {path}: {e:?}"));
            host.core.close(&pid, handle).expect("close");
        }
    }

    /// Page a listing to its end the way the driver does: first call with no
    /// marker, then with the last name received, until a reply carries the
    /// end-of-directory marker.  Asserts the end marker arrives exactly
    /// once, in the last reply, and that no reply before it is empty (an
    /// empty reply without the marker would make the driver spin).  Returns
    /// every name received, in order, and the number of replies.
    fn page_through(
        mut list: impl FnMut(Option<&str>, &mut [u8]) -> WinFspResult<u32>,
    ) -> (Vec<String>, usize) {
        let mut received = Vec::new();
        let mut marker: Option<String> = None;
        let mut replies = 0;
        loop {
            replies += 1;
            assert!(replies <= 64, "paging did not terminate");
            let mut buf = vec![0u8; FSD_READDIR_BUFFER];
            let len = list(marker.as_deref(), &mut buf).expect("listing") as usize;
            let (names, eof) = decode_reply(&buf, len);
            assert!(
                eof || !names.is_empty(),
                "reply {replies} carried neither entries nor the end marker"
            );
            if let Some(last) = names.last() {
                marker = Some(last.clone());
            }
            received.extend(names);
            if eof {
                return (received, replies);
            }
        }
    }

    /// The whole-listing checks shared by every test: each expected name
    /// exactly once, in the order the replies are defined to use, spread over
    /// at least three replies (so the end marker was not sent early).
    fn assert_complete(what: &str, received: &[String], replies: usize, mut expected: Vec<String>) {
        expected.sort();
        expected.dedup();
        assert!(
            replies >= 3,
            "{what}: {} entries cannot fit in fewer than three {FSD_READDIR_BUFFER}-byte \
             replies; got {replies} — the end-of-directory marker was sent early",
            expected.len()
        );
        let mut seen = std::collections::HashSet::new();
        let repeated: Vec<&String> = received.iter().filter(|n| !seen.insert(*n)).collect();
        assert!(
            repeated.is_empty(),
            "{what}: names sent twice: {repeated:?}"
        );
        let missing: Vec<&String> = expected.iter().filter(|n| !seen.contains(*n)).collect();
        assert!(
            missing.is_empty(),
            "{what}: {} of {} entries never listed, first: {:?}",
            missing.len(),
            expected.len(),
            missing.iter().take(5).collect::<Vec<_>>()
        );
        assert_eq!(
            received,
            expected.as_slice(),
            "{what}: unexpected names or order"
        );
    }

    #[test]
    fn the_branches_container_pages_every_branch_exactly_once() {
        let host = host_with(FsLimits {
            max_branches: (MANY + 16) as u32,
            ..FsLimits::default()
        });
        for i in 0..MANY {
            host.core
                .branch_create_blank(Some(&format!("paging-{i}")))
                .expect("branch_create_blank");
        }
        let expected: Vec<String> =
            host.core.branch_list().iter().map(|b| format!("{:016x}", b.id.0)).collect();
        assert!(expected.len() > MANY);
        let (received, replies) = page_through(|m, buf| host.list_branches(None, m, buf));
        assert_complete("\\branches", &received, replies, expected);
    }

    #[test]
    fn the_virtual_root_pages_every_entry_exactly_once() {
        let host = host_with(FsLimits::default());
        // Every workspace name sorts BEFORE `branches` (and after
        // `.agentharborfs`), so replies end on names that the old listing,
        // which put both fixed entries first, would have answered by
        // re-sending `branches`.  One workspace entry is itself named
        // `branches`: the virtual container shadows it, listed once.
        let mut names: Vec<String> =
            (0..MANY).map(|i| format!("a-root-entry-{i:05}.txt")).collect();
        names.push("branches".to_string());
        create_files(&host, "/", &names);

        let mut expected = names;
        expected.push(".agentharborfs".to_string());
        let (received, replies) = page_through(|m, buf| host.list_virtual_root(m, buf));
        assert_complete("virtual root", &received, replies, expected);
    }

    #[test]
    fn a_branch_directory_pages_every_entry_exactly_once_and_can_restart() {
        let host = host_with(FsLimits::default());
        let pid = host.get_client_pid();
        host.core.mkdir(&pid, Path::new("/include"), 0o755).expect("mkdir");
        let names: Vec<String> = (0..MANY).rev().map(|i| format!("header-{i:05}.h")).collect();
        create_files(&host, "/include", &names);
        let handle = host.core.opendir(&pid, Path::new("/include")).expect("opendir");

        let (received, replies) = page_through(|m, buf| {
            host.list_branch_path(handle, None, &Mutex::default(), None, m, buf)
        });
        assert_complete("branch directory", &received, replies, names.clone());

        // A restart on the same handle — `FindFirstFile` after a previous
        // enumeration, `SL_RESTART_SCAN` — is a call with no marker, and
        // must list the directory again rather than find a spent cursor.
        let (again, replies) = page_through(|m, buf| {
            host.list_branch_path(handle, None, &Mutex::default(), None, m, buf)
        });
        assert_complete("branch directory, restarted", &again, replies, names);
        host.core.close(&pid, handle).expect("closedir");
    }

    /// The control directory is a one-entry listing, but it goes through the
    /// same routine: the entry, the end marker, and nothing after the marker.
    #[test]
    fn the_control_directory_lists_its_one_entry_then_ends() {
        let host = host_with(FsLimits::default());
        let mut buf = vec![0u8; FSD_READDIR_BUFFER];
        let len = host.list_control_dir(None, None, &mut buf).expect("list") as usize;
        assert_eq!(decode_reply(&buf, len), (vec!["control".to_string()], true));
        let len = host.list_control_dir(None, Some("control"), &mut buf).expect("list") as usize;
        assert_eq!(decode_reply(&buf, len), (Vec::new(), true));
    }
}

/// The adapter's own § 5.2 enforcement must not be bypassable with an 8.3
/// short spelling — **without** the interpose shim in front of it.
///
/// The defect these guard (research log, 2026-09-24, "Where I may be
/// wrong"): `deny_if_blacklisted` / `deny_if_readonly_write` classified the
/// path they were handed lexically, so `…\BLACKL~1\secret.txt` — a spelling
/// NTFS resolves to the blacklisted file — was `ReadOnlyPassthrough`, and the
/// adapter re-opened the host file for any process that reached the volume
/// without the shim (image loads, pre-shim loader activity, processes the
/// shim cannot be injected into, a future hook gap).  These tests drive the
/// adapter directly, with WinFsp-shaped virtual paths, so no shim is
/// involved at all.
///
/// Fixtures must live on a volume that generates 8.3 names; the suite's
/// `%TEMP%` (`D:`, a ReFS Dev Drive) does not, so `%LOCALAPPDATA%\Temp` is
/// tried first, and the tests skip loudly when no candidate volume does
/// (research log hazard 25).
#[cfg(all(test, target_os = "windows"))]
mod short_name_enforcement_tests {
    use super::*;
    use agentharborfs_core::FsConfig;

    fn short_path_of(path: &Path) -> Option<PathBuf> {
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide: Vec<u16> =
            path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let mut buf = vec![0u16; 1024];
        // SAFETY: `wide` is NUL-terminated; `buf` is writable for its length.
        let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        (len > 0 && (len as usize) < buf.len())
            .then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }

    /// The fixture tree, removed on drop:
    ///
    /// ```text
    /// <scratch>\
    ///   a-long-workspace-directory\            workspace root
    ///     README.md
    ///     secrets-inside-the-workspace\key.txt    blacklisted
    ///   blacklisted-outside-directory\secret.txt  blacklisted
    ///   ordinary-outside-directory\notes.txt      read-only passthrough
    /// ```
    struct Fixture {
        scratch: PathBuf,
        workspace: PathBuf,
        inside_secret: PathBuf,
        outside_secret: PathBuf,
        outside_ordinary: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.scratch);
        }
    }

    fn fixture() -> Option<Fixture> {
        let mut bases = Vec::new();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            bases.push(PathBuf::from(local).join("Temp"));
        }
        bases.push(std::env::temp_dir());
        let unique = format!(
            "ah-winfsp-short-names-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        for base in bases {
            let scratch = base.join(&unique);
            let workspace = scratch.join("a-long-workspace-directory");
            let fixture = Fixture {
                inside_secret: workspace.join("secrets-inside-the-workspace").join("key.txt"),
                outside_secret: scratch.join("blacklisted-outside-directory").join("secret.txt"),
                outside_ordinary: scratch.join("ordinary-outside-directory").join("notes.txt"),
                workspace,
                scratch,
            };
            let made = [
                &fixture.inside_secret,
                &fixture.outside_secret,
                &fixture.outside_ordinary,
            ]
            .iter()
            .all(|file| {
                file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok())
                    && std::fs::write(file, b"payload").is_ok()
            }) && std::fs::write(fixture.workspace.join("README.md"), b"readme").is_ok();
            let generates_short_names = made
                && short_path_of(&fixture.outside_secret)
                    .is_some_and(|s| s != fixture.outside_secret);
            if generates_short_names {
                return Some(fixture);
            }
        }
        None
    }

    /// A host serving one branch with the fixture's policy, as the sandbox
    /// launcher configures it: the workspace as the branch's prefix and
    /// workspace root, both secret directories blacklisted.
    fn host_for(f: &Fixture) -> (AgentHarborFsWinFsp, String) {
        let core = FsCore::new(FsConfig::default()).expect("FsCore::new");
        let policy = PathPolicyConfig {
            workspace_roots: vec![f.workspace.clone()],
            blacklisted_paths: vec![
                f.outside_secret.parent().expect("parent").to_path_buf(),
                f.inside_secret.parent().expect("parent").to_path_buf(),
            ],
            ..PathPolicyConfig::default()
        };
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let prefix = agentharborfs_core::config::workspace_prefix_for_path(&f.workspace);
        let branch = core
            .branch_create_from_snapshot_with_policy(snapshot, None, Some(prefix), Some(policy))
            .expect("branch");
        (
            AgentHarborFsWinFsp::new(Arc::new(core)),
            format!(r"\branches\{:016x}", branch.0),
        )
    }

    /// The WinFsp virtual path the device map turns a host spelling into:
    /// `C:\x\y` → `\branches\<id>\x\y`.
    fn virtual_path(branch_dir: &str, host: &Path) -> String {
        let s = host.to_string_lossy();
        let (_, rest) = s.split_once(':').expect("drive-letter path");
        format!("{branch_dir}{rest}")
    }

    fn denied(result: WinFspResult<()>) -> bool {
        matches!(result, Err(FspError::NTSTATUS(status)) if status == STATUS_ACCESS_DENIED)
    }

    /// **Regression gate.**  Every spelling of a blacklisted file is denied
    /// for reading and for writing — outside the workspace (served as
    /// `BranchPassthrough`) and inside it (served as `BranchPath`) — and
    /// short spellings of non-blacklisted paths are not over-denied.
    #[test]
    fn short_spellings_of_blacklisted_paths_are_denied_without_the_shim() {
        let Some(f) = fixture() else {
            #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
            {
                eprintln!(
                    "[skip] no candidate temp volume on this host generates 8.3 names; the \
                     ah-win-short-names fake-namespace tests still pin the resolver"
                );
            }
            return;
        };
        let (host, branch_dir) = host_for(&f);

        let outside_short = short_path_of(&f.outside_secret).expect("short spelling");
        // Inside the workspace, keep the workspace prefix long (so the
        // adapter resolves the path as `BranchPath`) and shorten only the
        // blacklisted directory — the component the lexical test missed.
        let inside_dir_short = short_path_of(f.inside_secret.parent().expect("parent"))
            .and_then(|p| p.file_name().map(|n| n.to_owned()))
            .expect("short name of the inside secret directory");
        let inside_short = f.workspace.join(&inside_dir_short).join("key.txt");
        assert_ne!(
            inside_short, f.inside_secret,
            "the volume gave the directory a short name"
        );
        #[allow(clippy::disallowed_methods)] // test-only diagnostic
        {
            eprintln!(
                "[short-names] outside {} ; inside {}",
                outside_short.display(),
                inside_short.display()
            );
        }

        for (what, spelled) in [
            ("outside, long", &f.outside_secret),
            ("outside, short", &outside_short),
            ("inside, long", &f.inside_secret),
            ("inside, short", &inside_short),
        ] {
            let path = virtual_path(&branch_dir, spelled);
            assert!(
                denied(host.deny_if_blacklisted_by_context_path(&path)),
                "{what}: reading {path} must be denied — it names a blacklisted file"
            );
            assert!(
                denied(host.deny_if_readonly_write_by_context_path(&path)),
                "{what}: writing {path} must be denied — it names a blacklisted file"
            );
        }

        // Non-vacuity: the same resolution does not deny what it must not.
        let ordinary_short = short_path_of(&f.outside_ordinary).expect("short spelling");
        let path = virtual_path(&branch_dir, &ordinary_short);
        assert!(
            host.deny_if_blacklisted_by_context_path(&path).is_ok(),
            "reading a non-blacklisted file through its short spelling ({path}) must be allowed"
        );
        let readme = virtual_path(&branch_dir, &f.workspace.join("README.md"));
        assert!(
            host.deny_if_readonly_write_by_context_path(&readme).is_ok(),
            "writing a workspace file ({readme}) must be allowed"
        );
    }

    /// Create a directory junction `link` → `target` with `mklink /J` (which
    /// needs no privilege, unlike a symlink).  Returns whether it succeeded.
    fn mklink_junction(link: &Path, target: &Path) -> bool {
        use ah_process_output::ReliableOutput;
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// **Defence-in-depth regression gate (§ 5.11 junctions).**  A junction
    /// from outside the workspace into a blacklisted directory or the
    /// workspace is classified by its RESOLVED target — even with no shim in
    /// the path — mirroring the 8.3 short-name adapter half.  The lexical
    /// classifier sees only the junction's own (outside) spelling; the adapter
    /// resolves the reparse point (`resolve_reparse_target`) before § 5.2.
    #[test]
    fn junctions_into_blacklist_or_workspace_are_reclassified_without_the_shim() {
        let Some(f) = fixture() else {
            #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
            {
                eprintln!("[skip] no candidate temp volume on this host for the fixture");
            }
            return;
        };
        // Build the host + branch exactly as `host_for` does, capturing the id.
        let core = FsCore::new(FsConfig::default()).expect("FsCore::new");
        let policy = PathPolicyConfig {
            workspace_roots: vec![f.workspace.clone()],
            blacklisted_paths: vec![
                f.outside_secret.parent().expect("parent").to_path_buf(),
                f.inside_secret.parent().expect("parent").to_path_buf(),
            ],
            ..PathPolicyConfig::default()
        };
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let prefix = agentharborfs_core::config::workspace_prefix_for_path(&f.workspace);
        let branch = core
            .branch_create_from_snapshot_with_policy(snapshot, None, Some(prefix), Some(policy))
            .expect("branch");
        let host = AgentHarborFsWinFsp::new(Arc::new(core));

        let junc_bl = f.scratch.join("junction-to-blacklist");
        let junc_ws = f.scratch.join("junction-to-workspace");
        if !mklink_junction(&junc_bl, f.outside_secret.parent().expect("parent"))
            || !mklink_junction(&junc_ws, &f.workspace)
        {
            #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
            {
                eprintln!("[skip] could not create a junction on this host");
            }
            return;
        }

        // A blacklisted file reached through the junction is Blacklisted.
        assert_eq!(
            host.classify_for_branch(branch, &junc_bl.join("secret.txt")),
            PathCategory::Blacklisted,
            "a junction from outside into a blacklisted directory must classify by its \
             resolved target, not its lexical (outside) spelling"
        );
        // A workspace file reached through the junction is Workspace.
        assert_eq!(
            host.classify_for_branch(branch, &junc_ws.join("README.md")),
            PathCategory::Workspace,
            "a junction from outside into the workspace must route through the overlay"
        );
        // Non-vacuity: an ordinary outside path (no junction) is unchanged.
        assert_eq!(
            host.classify_for_branch(branch, &f.outside_ordinary),
            PathCategory::ReadOnlyPassthrough,
            "an ordinary outside path must stay read-only passthrough"
        );
    }
}

/// A branch's view of a **second drive** (`<mount>\branches\<id>@<L>`): the
/// target the launcher gives every drive it redirects other than the
/// workspace's (`Local-Sandboxing-on-Windows.md` § 5.8). Its paths are host
/// paths on `<L>:` — not on the workspace's drive — classified by the branch's
/// policy exactly as passthrough on the workspace's drive is.
///
/// Before 2026-10-03 the launcher pointed such a drive at the branch root,
/// whose passthrough goes to the workspace's drive, and no process could
/// start in a session whose roots spanned two drives
/// (`e2e_windows_sandbox_roots_on_two_drives_run_like_one`).
#[cfg(all(test, target_os = "windows"))]
mod other_drive_view_tests {
    use super::*;
    use agentharborfs_core::FsConfig;

    /// A drive-letter directory under a per-user temp root on a drive other
    /// than `other_than`'s, created here and removed on drop; `None` on a
    /// single-drive host.
    fn scratch_off_drive(other_than: &Path) -> Option<tempfile::TempDir> {
        let letter = |p: &Path| match p.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                std::path::Prefix::Disk(l) | std::path::Prefix::VerbatimDisk(l) => {
                    Some(l.to_ascii_uppercase())
                }
                _ => None,
            },
            _ => None,
        };
        let mut bases = vec![std::env::temp_dir()];
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            bases.push(PathBuf::from(local).join("Temp"));
        }
        bases
            .into_iter()
            .filter(|b| letter(b).is_some() && letter(b) != letter(other_than))
            .find_map(|b| tempfile::Builder::new().prefix("ah-other-drive-").tempdir_in(b).ok())
    }

    #[test]
    fn a_second_drive_is_passed_through_to_itself_under_the_branch_policy() {
        let workspace_scratch = tempfile::tempdir().expect("workspace scratch");
        let workspace = workspace_scratch.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let Some(second) = scratch_off_drive(&workspace) else {
            #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
            {
                eprintln!("[skip] no temp directory on a second drive; one-drive host");
            }
            return;
        };
        let blacklisted = second.path().join("blacklisted");
        let carveout = second.path().join("carveout");
        let ordinary = second.path().join("ordinary");
        for (dir, file) in [
            (&blacklisted, "secret.txt"),
            (&carveout, "c.txt"),
            (&ordinary, "o.txt"),
        ] {
            std::fs::create_dir_all(dir).expect("fixture dir");
            std::fs::write(dir.join(file), b"payload").expect("fixture file");
        }

        let core = FsCore::new(FsConfig::default()).expect("FsCore::new");
        let policy = PathPolicyConfig {
            workspace_roots: vec![workspace.clone()],
            writable_carveouts: vec![carveout.clone()],
            blacklisted_paths: vec![blacklisted.clone()],
            ..PathPolicyConfig::default()
        };
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let prefix = agentharborfs_core::config::workspace_prefix_for_path(&workspace);
        let branch = core
            .branch_create_from_snapshot_with_policy(snapshot, None, Some(prefix), Some(policy))
            .expect("branch");
        let host = AgentHarborFsWinFsp::new(Arc::new(core));

        let drive_of = |p: &Path| p.to_string_lossy().chars().next().expect("drive letter");
        let (ws_letter, second_letter) = (drive_of(&workspace), drive_of(second.path()));
        // `X:\a\b` → `\branches\<id>@X\a\b`, as the device map turns it.
        let view = |letter: char, host_path: &Path| {
            let s = host_path.to_string_lossy();
            let (_, rest) = s.split_once(':').expect("drive-letter path");
            let name = agentharborfs_core::config::other_drive_view_name(
                &format!("{:016x}", branch.0),
                letter,
            )
            .expect("letter");
            format!(r"\branches\{name}{rest}")
        };
        let host_path_of =
            |virtual_path: &str| match resolve_winfsp_path(Path::new(virtual_path), |id| {
                host.branch_prefix_components(id)
            }) {
                ResolvedPath::BranchPassthrough(id, path) => host.passthrough_host_path(id, &path),
                other => panic!("{virtual_path} resolved to {other:?}, not passthrough"),
            };
        let denied = |r: WinFspResult<()>| matches!(r, Err(FspError::NTSTATUS(status)) if status == STATUS_ACCESS_DENIED);

        // The view passes through to the second drive itself.
        for file in [ordinary.join("o.txt"), carveout.join("c.txt")] {
            let path = view(second_letter, &file);
            assert_eq!(
                host_path_of(&path).as_deref(),
                Some(file.as_path()),
                "{path} must name the host file on its own drive"
            );
        }
        let root = view(second_letter, Path::new(&format!("{second_letter}:")));
        assert_eq!(
            host_path_of(&root),
            Some(PathBuf::from(format!(r"{second_letter}:\"))),
            "the view's root is the drive's root"
        );

        // Classes: ordinary is read-only passthrough, the carve-out is
        // writable, the blacklist is denied both ways.
        let ordinary_file = view(second_letter, &ordinary.join("o.txt"));
        assert!(host.deny_if_blacklisted_by_context_path(&ordinary_file).is_ok());
        assert!(denied(
            host.deny_if_readonly_write_by_context_path(&ordinary_file)
        ));
        let carve_file = view(second_letter, &carveout.join("c.txt"));
        assert!(host.deny_if_readonly_write_by_context_path(&carve_file).is_ok());
        let secret = view(second_letter, &blacklisted.join("secret.txt"));
        assert!(denied(host.deny_if_blacklisted_by_context_path(&secret)));
        assert!(denied(host.deny_if_readonly_write_by_context_path(&secret)));

        // No second view of the workspace's own drive (it would serve the
        // host workspace past the overlay), and no view for a branch that
        // does not exist.
        let own = view(ws_letter, &workspace.join("README.md"));
        assert_eq!(host_path_of(&own), None, "{own}");
        assert!(denied(host.deny_if_readonly_write_by_context_path(&own)));
        let stranger = format!(r"\branches\00000000deadbeef@{second_letter}\x");
        assert_eq!(host_path_of(&stranger), None, "{stranger}");
    }
}

#[cfg(all(test, target_os = "windows"))]
mod dir_entry_name_tests {
    use super::*;

    /// Decode the first `FSP_FSCTL_DIR_INFO` a `DirInfo` appends into a
    /// readdir buffer, returning `(reported_name_length_in_bytes, name)`.
    fn emitted_name(name: &str) -> (usize, String) {
        let mut info = DirInfo::<255>::new();
        AgentHarborFsWinFsp::set_dir_entry_name(&mut info, name).expect("set name");
        let mut buffer = [0u8; 1024];
        let mut cursor = 0u32;
        assert!(
            info.append_to_buffer(&mut buffer, &mut cursor),
            "one entry must fit in a 1 KiB buffer"
        );
        // `FSP_FSCTL_DIR_INFO` starts with `UINT16 Size`, and the name is
        // the trailing flexible array `FileNameBuf`, so WinFsp computes
        // the name length as `Size - sizeof(FSP_FSCTL_DIR_INFO)`.
        let size = u16::from_le_bytes([buffer[0], buffer[1]]) as usize;
        let header = std::mem::size_of::<DirInfo<0>>();
        let name_bytes = size - header;
        let units: Vec<u16> = buffer[header..header + name_bytes]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        (name_bytes, String::from_utf16(&units).expect("utf16 name"))
    }

    #[test]
    fn directory_entry_name_length_excludes_the_terminating_nul() {
        let (name_bytes, decoded) = emitted_name("README.md");
        assert_eq!(
            name_bytes,
            "README.md".encode_utf16().count() * 2,
            "WinFsp derives the entry name length from FSP_FSCTL_DIR_INFO::Size; \
             counting a terminating NUL makes every name one character too long, \
             so `*.md` and the exact name `README.md` stop matching while `READ*` \
             still does — which breaks single-component path lookup (cmd's \
             `if exist`, GetLongPathNameW, Git's mingw_getcwd)"
        );
        assert_eq!(
            decoded, "README.md",
            "the reported bytes must be exactly the name, with no trailing NUL"
        );
    }

    /// Non-ASCII names must report their UTF-16 length, not their byte
    /// length — the split is by code unit, not by `char`.
    #[test]
    fn non_ascii_entry_names_report_their_utf16_length() {
        let (name_bytes, decoded) = emitted_name("naïve-Ω.txt");
        assert_eq!(name_bytes, "naïve-Ω.txt".encode_utf16().count() * 2);
        assert_eq!(decoded, "naïve-Ω.txt");
    }

    /// Pins WHY this host cannot use `WideNameInfo::set_name`: it counts
    /// the NUL it appends. If a future winfsp-rs stops doing that, this
    /// test fails and [`AgentHarborFsWinFsp::set_dir_entry_name`] can go
    /// away.
    #[test]
    fn the_crates_set_name_still_counts_the_nul_it_appends() {
        let mut info = DirInfo::<255>::new();
        info.set_name("README.md").expect("set name");
        let mut buffer = [0u8; 1024];
        let mut cursor = 0u32;
        assert!(info.append_to_buffer(&mut buffer, &mut cursor));
        let size = u16::from_le_bytes([buffer[0], buffer[1]]) as usize;
        let name_bytes = size - std::mem::size_of::<DirInfo<0>>();
        assert_eq!(
            name_bytes,
            ("README.md".encode_utf16().count() + 1) * 2,
            "if winfsp-rs has stopped counting the terminating NUL, \
             `set_dir_entry_name` is no longer needed — drop it and call \
             `set_name` directly"
        );
    }
}

/// Write permission for host-passthrough targets reached through the
/// redirected drive letter.
///
/// The defect these guard: `deny_if_readonly_write` returned
/// `STATUS_ACCESS_DENIED` for **every** [`ResolvedPath::BranchPassthrough`]
/// before consulting the classifier, so spec §5.2 row 4 ("Persistent
/// carve-out (opt-in) … Direct host R/W", i.e. `--mount-rw`) silently
/// behaved as row 3 whenever the carve-out sat on the workspace's own
/// drive letter — which the per-process device map redirects wholesale,
/// because a device map cannot redirect a subtree. Latent until
/// `9d5735213` made the map cover descendants: before that, a carve-out
/// write from anything but the directly launched child resolved the drive
/// letter to the host volume and never reached this adapter.
/// Security descriptors for read-only passthrough targets.
///
/// The defect these guard: `get_security` returned `Ok(0)` — "no
/// descriptor" — for every object, including real host files exposed as
/// read-only passthrough (spec §5.2 row 3, "Read-only host access"). The
/// sandbox therefore reported no owner for them (`cmd /c dir /q` printed
/// `...` where the host prints `DOMAIN\user`), and Git's `safe.directory`
/// hardening refuses a repository it cannot attribute to the current
/// user: `fatal: detected dubious ownership in repository at '…'`. That
/// broke `git clone <source-outside-the-workspace>` as soon as the
/// per-process device map reached descendants (`9d5735213`) and `git`
/// stopped resolving the source's drive letter to the host volume.
#[cfg(all(test, target_os = "windows"))]
mod passthrough_security_tests {
    use super::*;

    /// Create a uniquely named file under the system temp directory and
    /// remove it on drop, so a failing assertion cannot leave litter.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "agentharborfs-winfsp-host-sd-{tag}-{}-{:?}.tmp",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            std::fs::write(&path, b"probe").expect("seed probe file");
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn a_real_host_file_yields_a_non_empty_security_descriptor() {
        let file = TempFile::new("present");
        let needed = read_host_security_descriptor(&file.0, None);
        assert!(
            needed > 0,
            "a host file must report a security-descriptor size; 0 means the \
             sandbox shows the object with no owner, and Git then refuses it \
             with `detected dubious ownership`"
        );

        let mut buffer = vec![0u8; needed as usize];
        // SAFETY: `c_void` and `u8` have the same size and alignment
        // requirements for a byte buffer that only the OS writes into.
        let as_void: &mut [c_void] = unsafe {
            std::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<c_void>(), buffer.len())
        };
        let written = read_host_security_descriptor(&file.0, Some(as_void));
        assert_eq!(
            written, needed,
            "the second call must fill exactly the size the probe reported"
        );
        assert!(
            buffer.iter().any(|&b| b != 0),
            "the descriptor buffer must actually be populated"
        );
    }

    /// A path that does not exist reports 0 rather than failing, so a
    /// vanished passthrough target degrades one consumer instead of
    /// breaking every open of the volume.
    #[test]
    fn a_missing_host_file_reports_no_descriptor_instead_of_failing() {
        let missing = std::env::temp_dir().join(format!(
            "agentharborfs-winfsp-host-sd-absent-{}",
            std::process::id()
        ));
        assert!(!missing.exists(), "probe path must not exist");
        assert_eq!(read_host_security_descriptor(&missing, None), 0);
    }
}

#[cfg(all(test, target_os = "windows"))]
mod passthrough_write_policy_tests {
    use super::*;

    #[test]
    fn only_the_writable_carveout_class_may_write_through_the_redirected_drive() {
        assert!(
            passthrough_write_allowed(PathCategory::WritableCarveout),
            "spec §5.2 row 4 makes `--mount-rw` targets direct host R/W that \
             survive teardown; denying them turns the opt-in writable class \
             into a read-only one"
        );
        for denied in [
            PathCategory::ReadOnlyPassthrough,
            PathCategory::Blacklisted,
            PathCategory::OverlayBackedCache,
            PathCategory::Workspace,
        ] {
            assert!(
                !passthrough_write_allowed(denied),
                "{denied:?} must NOT be writable through the host-passthrough \
                 door: rows 2/3/5 either forbid host writes outright or (row 2) \
                 require copy-up into the session upper, which this door cannot \
                 do, and row 1 is served as BranchPath — reaching here means the \
                 classifier and resolver disagree, so fail closed"
            );
        }
    }

    /// A host path the adapter passes through answers a missing directory
    /// on the way as the host does — `STATUS_OBJECT_PATH_NOT_FOUND` — and a
    /// missing last component as `STATUS_OBJECT_NAME_NOT_FOUND`
    /// (`Local-Sandboxing-on-Windows.md` § 1.2). Until 2026-10-06 both were
    /// the latter: Rust's `NotFound` kind covers both host codes.
    #[test]
    fn a_missing_host_path_is_told_from_a_missing_host_name() {
        let status = |path: &std::path::Path| {
            let err = std::fs::metadata(path).expect_err("nothing is there");
            match AgentHarborFsWinFsp::passthrough_io_error(&err) {
                FspError::NTSTATUS(status) => status,
                _ => panic!("{}: not an NTSTATUS", path.display()),
            }
        };
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("file.txt"), "FILE").expect("file.txt");
        assert_eq!(
            status(&dir.path().join("never")),
            STATUS_OBJECT_NAME_NOT_FOUND
        );
        assert_eq!(
            status(&dir.path().join("never").join("x.txt")),
            STATUS_OBJECT_PATH_NOT_FOUND
        );
        assert_eq!(
            status(&dir.path().join("file.txt").join("x")),
            STATUS_OBJECT_PATH_NOT_FOUND
        );
    }
}

/// Startup-diagnostics tests.
///
/// The defect these guard: the host used to die during startup writing a
/// single line — `Error: 0xD000003A` — into a detached log file, with no
/// operation, no path and no decoding, which made every AgentHarborFS WinFsp
/// startup failure on Windows undebuggable.
#[cfg(all(test, target_os = "windows"))]
mod startup_diagnostics_tests {
    use super::{FACILITY_NT_BIT, describe_mount_point_problem, describe_status};
    use std::path::Path;

    /// Create a junction at `<dir>/<name>` and then delete its target, so
    /// the junction is left dangling.  `mklink /J` needs no privileges
    /// (unlike `std::os::windows::fs::symlink_dir`).
    fn dangling_junction(dir: &Path, name: &str) -> std::path::PathBuf {
        let target = dir.join(format!("{name}-target"));
        let link = dir.join(name);
        std::fs::create_dir_all(&target).expect("create junction target");
        make_junction(&link, &target);
        std::fs::remove_dir(&target).expect("remove junction target");
        link
    }

    fn make_junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed: {status:?}");
    }

    /// The exact code from the failure, in the exact HRESULT spelling the
    /// log showed.
    #[test]
    fn decodes_the_facility_nt_hresult_that_started_this() {
        let described = describe_status(0xD000_003A);
        assert!(
            described.contains("0xC000003A"),
            "the FACILITY_NT bit must be stripped so the NTSTATUS is recognizable: {described}"
        );
        assert!(
            described.contains("STATUS_OBJECT_PATH_NOT_FOUND"),
            "the symbolic name is what makes the status greppable in WinFsp's sources \
             and in MS-ERREF: {described}"
        );
        assert!(
            described.contains("0xD000003A"),
            "the raw code as it appeared in the log must still be quoted so an operator \
             can match a historical log line to this message: {described}"
        );
    }

    /// A bare NTSTATUS (no FACILITY_NT bit) decodes identically, minus
    /// the HRESULT note.
    #[test]
    fn decodes_a_bare_ntstatus() {
        let described = describe_status(0xC000_0035);
        assert!(described.contains("0xC0000035"), "{described}");
        assert!(
            described.contains("STATUS_OBJECT_NAME_COLLISION"),
            "{described}"
        );
        assert!(
            !described.contains("as HRESULT"),
            "a bare NTSTATUS must not claim to be an HRESULT: {described}"
        );
    }

    /// Unknown codes must still round-trip a usable number rather than
    /// swallowing the failure.
    #[test]
    fn unknown_status_still_reports_its_code() {
        let described = describe_status(0xC000_ABCD);
        assert!(described.contains("0xC000ABCD"), "{described}");
    }

    #[test]
    fn facility_nt_bit_matches_the_documented_constant() {
        // HRESULT_FROM_NT(x) == x | FACILITY_NT_BIT, per
        // https://learn.microsoft.com/windows/win32/com/structure-of-com-error-codes
        assert_eq!(FACILITY_NT_BIT, 0x1000_0000);
        assert_eq!(0xC000_003A_u32 | FACILITY_NT_BIT, 0xD000_003A);
    }

    /// A dangling mount-point reparse point — the state an unclean
    /// machine shutdown leaves at `%LOCALAPPDATA%\AgentHarbor\agentharborfs` —
    /// must be diagnosed by name, before WinFsp is asked to claim it.
    #[test]
    fn dangling_mount_point_reparse_point_is_diagnosed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let link = dangling_junction(tmp.path(), "agentharborfs");

        let problem = describe_mount_point_problem(&link).unwrap_or_else(|| {
            panic!(
                "a dangling reparse point at {} was not diagnosed. WinFsp then fails \
                 with STATUS_OBJECT_PATH_NOT_FOUND and the host writes only \
                 `Error: 0xD000003A` to its detached log.",
                link.display()
            )
        });
        assert!(
            problem.contains("DANGLING"),
            "the diagnosis must name the condition: {problem}"
        );
        assert!(
            problem.contains("0xC000003A"),
            "the diagnosis must quote the status an operator will have seen: {problem}"
        );
    }

    /// A *live* reparse point is a healthy mount and must not be
    /// reported as a problem.
    #[test]
    fn live_reparse_point_is_not_a_problem() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("live");
        let link = tmp.path().join("agentharborfs");
        std::fs::create_dir_all(&target).expect("create target");
        make_junction(&link, &target);
        assert_eq!(describe_mount_point_problem(&link), None);
    }

    #[test]
    fn absent_mount_point_with_existing_parent_is_fine() {
        let tmp = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            describe_mount_point_problem(&tmp.path().join("not-created-yet")),
            None,
            "WinFsp creates the mount-point leaf itself; only the path above it must exist"
        );
    }

    #[test]
    fn missing_parent_is_diagnosed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let problem = describe_mount_point_problem(&tmp.path().join("missing").join("leaf"))
            .expect("a missing parent directory must be diagnosed");
        assert!(problem.contains("parent"), "{problem}");
    }

    #[test]
    fn drive_letter_mount_points_are_not_probed_as_paths() {
        assert_eq!(describe_mount_point_problem(Path::new("Z:")), None);
        assert_eq!(describe_mount_point_problem(Path::new("Z:\\")), None);
    }
}

/// Regression coverage for the NT **access-mask vs share-mask** confusion
/// in [`AgentHarborFsWinFsp::convert_open_options`].
///
/// The two masks are separate bit namespaces that share their low three
/// values (see the table on `convert_open_options`), so reading share bits
/// out of `granted_access` type-checks, compiles, and silently produces a
/// share vector that is an alias of the *access* bits. Nothing but a test
/// that feeds the two masks DIFFERENT values can catch that — which is
/// exactly why the defect survived: every existing exercise happened to
/// pass masks whose low bits agreed.
#[cfg(all(test, target_os = "windows"))]
mod share_access_tests {
    use super::*;

    /// Every test here is written against the identity that made the bug
    /// invisible, so pin it. If a future `windows-sys` ever renumbers these
    /// (it cannot — they are ABI) the tests below would stop being
    /// discriminating and this assertion says so out loud.
    ///
    /// Access rights:
    /// <https://learn.microsoft.com/en-us/windows/win32/fileio/file-security-and-access-rights>
    /// Share modes:
    /// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>
    #[test]
    fn access_and_share_bit_namespaces_collide_numerically() {
        assert_eq!(FILE_SHARE_READ, FILE_READ_DATA);
        assert_eq!(FILE_SHARE_WRITE, FILE_WRITE_DATA);
        assert_eq!(FILE_SHARE_DELETE, FILE_APPEND_DATA);
    }

    /// A write-only open that permits full sharing.
    ///
    /// `granted_access = FILE_WRITE_DATA` (0x2) and
    /// `share_access = FILE_SHARE_READ | WRITE | DELETE` (0x7) disagree, so
    /// this distinguishes the two sources.
    ///
    /// With the fix: `share == [Read, Write, Delete]` — the caller said all
    /// three are shareable.
    /// Without it (masking `granted_access`): `share == [Write]`, after
    /// which `FsCore::share_mode_conflicts` refuses any later reader with
    /// `STATUS_ACCESS_DENIED` even though the writer explicitly allowed
    /// `FILE_SHARE_READ`.
    #[test]
    fn share_vector_comes_from_the_share_mask_not_the_access_mask() {
        let opts = AgentHarborFsWinFsp::convert_open_options(
            0,
            FILE_WRITE_DATA,
            Some(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE),
        );
        assert_eq!(
            opts.share,
            vec![ShareMode::Read, ShareMode::Write, ShareMode::Delete],
            "the share vector must be decoded from the NT ShareAccess mask \
             (FSP_FSCTL_TRANSACT_REQ::Req::Create::ShareAccess), not from \
             granted_access. Deriving it from granted_access yields [Write] \
             here, and FsCore::share_mode_conflicts then denies every \
             subsequent reader."
        );
        // The access-derived fields must still come from granted_access.
        assert!(opts.write, "FILE_WRITE_DATA must set OpenOptions::write");
        assert!(!opts.read, "FILE_WRITE_DATA must not set OpenOptions::read");
        assert!(!opts.append, "FILE_WRITE_DATA is not FILE_APPEND_DATA");
    }

    /// The inverse aliasing: an append open that shares only for reading.
    ///
    /// `granted_access = FILE_APPEND_DATA` (0x4) and
    /// `share_access = FILE_SHARE_READ` (0x1).
    ///
    /// With the fix: `share == [Read]`.
    /// Without it: `FILE_APPEND_DATA` collides with `FILE_SHARE_DELETE`, so
    /// the old code produced `share == [Delete]` — a vector that permits
    /// neither reading nor writing and therefore denies both.
    #[test]
    fn append_access_is_not_mistaken_for_delete_sharing() {
        let opts =
            AgentHarborFsWinFsp::convert_open_options(0, FILE_APPEND_DATA, Some(FILE_SHARE_READ));
        assert_eq!(
            opts.share,
            vec![ShareMode::Read],
            "FILE_APPEND_DATA (0x4) in granted_access must not be read as \
             FILE_SHARE_DELETE (0x4) in the share vector"
        );
        assert!(opts.append, "FILE_APPEND_DATA must set OpenOptions::append");
        assert!(
            opts.write,
            "append implies write for core's copy-up decision"
        );
    }

    /// A read-only open that permits no sharing at all (`ShareAccess == 0`,
    /// i.e. NT exclusive access).
    ///
    /// Core encodes "unrestricted" as the EMPTY share vector
    /// (`FsCore::share_allows` short-circuits on `share.is_empty()`), so
    /// NT's "exclusive" cannot be represented and maps to the permissive
    /// value. That is deliberate and safe: WinFsp's FSD has already
    /// performed the share-access check before this callback runs
    /// (`winfsp.h`, `Create`/`Open` `GrantedAccess` docs), so an
    /// under-restrictive core view can only agree with the kernel, while an
    /// over-restrictive one invents denials. This test pins the direction
    /// of that trade-off so it cannot be silently inverted.
    #[test]
    fn exclusive_open_maps_to_cores_permissive_encoding() {
        let opts = AgentHarborFsWinFsp::convert_open_options(0, FILE_READ_DATA, Some(0));
        assert!(
            opts.share.is_empty(),
            "ShareAccess == 0 (exclusive) has no representation in core's \
             Vec<ShareMode>; it must map to the empty (permissive) vector \
             because the FSD is the authority for Windows share semantics"
        );
        assert!(opts.read);
        assert!(!opts.write);
    }

    /// No operation context ⇒ no share mask ⇒ fail open, for the same
    /// reason as the exclusive case above.
    #[test]
    fn absent_share_mask_fails_open() {
        let opts = AgentHarborFsWinFsp::convert_open_options(0, FILE_READ_DATA, None);
        assert!(
            opts.share.is_empty(),
            "an unavailable ShareAccess must not be fabricated from \
             granted_access; it must fall back to core's permissive encoding"
        );
    }
}

/// Reparse points on the volume (Windows-Sandbox-Transparency M4,
/// `Local-Sandboxing-on-Windows.md` § 1.2 and § 5.11): a link in a writable
/// carve-out is created on the host, a link node of the branch is set,
/// reported and removed as NTFS does it, a link is listed and described as
/// NTFS describes it, and a path THROUGH a link is handed back to WinFsp
/// (`STATUS_REPARSE`) so the access is classified where the link leads —
/// while the link itself is classified where it is.
///
/// These call the `FileSystemContext` callbacks directly, with no mounted
/// volume: what WinFsp does with the answers (resolving the link, re-parsing
/// an absolute target through the caller's device map) is its documented
/// behaviour, covered end to end by
/// `e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host`.
#[cfg(all(test, target_os = "windows"))]
mod reparse_point_tests {
    use super::*;
    use agentharborfs_core::FsConfig;
    use agentharborfs_proto::messages::{
        IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK, LINK_KIND_JUNCTION,
    };
    use winfsp::U16CString;

    /// A workspace, a writable carve-out with `ctarget\c.txt`, a read-only
    /// passthrough directory and a blacklisted directory with `secret.txt`,
    /// all on one drive, and a host serving a branch with that policy.
    struct Fixture {
        _dir: tempfile::TempDir,
        workspace: PathBuf,
        carveout: PathBuf,
        outside: PathBuf,
        blacklist: PathBuf,
        host: AgentHarborFsWinFsp,
        branch: BranchId,
        branch_dir: String,
    }

    fn fixture() -> Fixture {
        fixture_with_lower_layer(false)
    }

    /// [`fixture`], with the workspace as the branch's lower layer when
    /// `lower` — the host workspace a session's branch is made over.
    fn fixture_with_lower_layer(lower: bool) -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        // The long spelling, so the lexical policy roots match what the
        // host reports.
        let root = reparse_long_path(dir.path());
        let workspace = root.join("ws");
        let carveout = root.join("carve");
        let outside = root.join("outside");
        let blacklist = root.join("blacklisted");
        for d in [&workspace, &carveout.join("ctarget"), &outside, &blacklist] {
            std::fs::create_dir_all(d).expect("fixture dir");
        }
        std::fs::write(carveout.join("ctarget").join("c.txt"), "CARVE").expect("seed");
        std::fs::write(blacklist.join("secret.txt"), "SECRET").expect("seed");
        let config = if lower {
            FsConfig {
                overlay: agentharborfs_core::config::OverlayConfig {
                    enabled: true,
                    lower_root: Some(workspace.clone()),
                    copyup_mode: agentharborfs_core::config::CopyUpMode::Lazy,
                    ..Default::default()
                },
                ..FsConfig::default()
            }
        } else {
            FsConfig::default()
        };
        let core = FsCore::new(config).expect("FsCore::new");
        let policy = PathPolicyConfig {
            workspace_roots: vec![workspace.clone()],
            writable_carveouts: vec![carveout.clone()],
            blacklisted_paths: vec![blacklist.clone()],
            ..PathPolicyConfig::default()
        };
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let prefix = agentharborfs_core::config::workspace_prefix_for_path(&workspace);
        let branch = core
            .branch_create_from_snapshot_with_policy(snapshot, None, Some(prefix), Some(policy))
            .expect("branch");
        Fixture {
            _dir: dir,
            workspace,
            carveout,
            outside,
            blacklist,
            host: AgentHarborFsWinFsp::new(Arc::new(core)),
            branch,
            branch_dir: format!(r"\branches\{:016x}", branch.0),
        }
    }

    fn reparse_long_path(path: &Path) -> PathBuf {
        resolve_reparse_target(path).unwrap_or_else(|| path.to_path_buf())
    }

    impl Fixture {
        /// The name WinFsp hands the adapter for the host path `host`.
        fn virtual_name(&self, host: &Path) -> String {
            let s = host.to_string_lossy();
            let (_, rest) = s.split_once(':').expect("drive-letter path");
            format!("{}{rest}", self.branch_dir)
        }

        /// A handle on the host object `host` (a directory), as `open`
        /// makes one for a passthrough path.
        fn passthrough_dir_handle(&self, host: &Path, writable: bool) -> FileContext {
            FileContext {
                handle_id: None,
                path: self.virtual_name(host),
                is_dir: true,
                link_node: false,
                passthrough: Some(PassthroughContext {
                    host_path: host.to_path_buf(),
                    file: Mutex::new(None),
                    dir: Mutex::new(None),
                    writable,
                    delete_on_close: false,
                    granted_access: 0,
                }),
                index_number: 0,
                listing_index_numbers: Default::default(),
            }
        }

        /// The attributes `GetSecurityByName` reports for `host`, with a
        /// reparse-point resolver that must not be needed.
        fn attributes(&self, host: &Path) -> WinFspResult<u32> {
            let name = wide(&self.virtual_name(host));
            self.host
                .get_security_by_name(&name, None, |_| {
                    panic!("no link is crossed on the way to {}", host.display())
                })
                .map(|security| security.attributes)
        }

        /// Whether `GetSecurityByName` hands `host` back to WinFsp to resolve
        /// a link in it (the resolver is what `FspFileSystemFindReparsePoint`
        /// would run), or the error it answers instead.
        fn reparses(&self, host: &Path) -> WinFspResult<bool> {
            let name = wide(&self.virtual_name(host));
            let called = std::cell::Cell::new(false);
            let security = self.host.get_security_by_name(&name, None, |_| {
                called.set(true);
                Some(FileSecurity {
                    reparse: true,
                    sz_security_descriptor: 0,
                    attributes: 0,
                })
            })?;
            Ok(called.get() && security.reparse)
        }
    }

    fn wide(s: &str) -> U16CString {
        U16CString::from_str(s).expect("no interior NUL")
    }

    fn nt(path: &Path) -> String {
        format!(r"\??\{}", path.display())
    }

    /// `REPARSE_DATA_BUFFER` header with `tag` and no data — the input of
    /// `FSCTL_DELETE_REPARSE_POINT`.
    fn delete_header(tag: u32) -> Vec<u8> {
        let mut buf = tag.to_le_bytes().to_vec();
        buf.extend_from_slice(&[0, 0, 0, 0]);
        buf
    }

    fn mklink_junction(link: &Path, target: &Path) -> bool {
        use ah_process_output::ReliableOutput;
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn status_of<T: std::fmt::Debug>(result: WinFspResult<T>) -> i32 {
        match result {
            Err(err) => err.to_ntstatus(),
            Ok(value) => panic!("expected a failure, got {value:?}"),
        }
    }

    const DIRECTORY_LINK: u32 = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;

    /// § 1.2: "Create a link inside a writable host carve-out — created on
    /// the host".  `mklink /J` in a carve-out the § 5.8 map redirects here
    /// failed with `ERROR_INVALID_FUNCTION` before M4: the adapter had no
    /// `SetReparsePoint`.
    #[test]
    fn a_junction_set_in_a_writable_carveout_is_created_on_the_host() {
        let f = fixture();
        let link = f.carveout.join("l_junc");
        std::fs::create_dir(&link).expect("mklink /J creates an empty directory first");
        let handle = f.passthrough_dir_handle(&link, true);
        let name = wide(&handle.path);
        let data = reparse_data_buffer(LINK_KIND_JUNCTION, &nt(&f.carveout.join("ctarget")))
            .expect("buffer");
        f.host
            .set_reparse_point(&handle, &name, &data)
            .expect("FSCTL_SET_REPARSE_POINT");

        // On the host: a real junction, followed by the host's own kernel.
        assert_eq!(
            std::fs::read_to_string(link.join("c.txt")).expect("read through on the host"),
            "CARVE"
        );
        // Reported as NTFS reports it: a directory with a reparse point...
        assert_eq!(f.attributes(&link).expect("attributes"), DIRECTORY_LINK);
        // ...whose reparse data reads back unchanged...
        let mut out = vec![0u8; 16 * 1024];
        let n = f
            .host
            .get_reparse_point(&handle, &name, &mut out)
            .expect("FSCTL_GET_REPARSE_POINT");
        assert_eq!(&out[..n as usize], &data[..]);
        // Its handle lists as an empty directory, never as its target.
        let mut page = vec![0u8; 4096];
        let n = AgentHarborFsWinFsp::list_passthrough_dir(
            &PassthroughContext::named(link.clone()),
            None,
            None,
            &mut page,
        )
        .expect("list the link itself") as usize;
        assert_eq!(
            ghost_listing_tests::decode_reply(&page, n),
            (Vec::new(), true),
            "a junction opened as itself is an empty directory"
        );
        // ...and listed with its tag.
        let listed = AgentHarborFsWinFsp::read_host_dir_entries(&f.carveout).expect("list");
        let entry = listed.iter().find(|e| e.name == "l_junc").expect("listed");
        assert!(entry.is_dir, "a junction is listed as a directory");
        assert_eq!(entry.reparse_tag, IO_REPARSE_TAG_MOUNT_POINT);

        // `FSCTL_DELETE_REPARSE_POINT`: NTFS's own check, then an empty
        // directory stays behind.
        assert_eq!(
            status_of(f.host.delete_reparse_point(
                &handle,
                &name,
                &delete_header(IO_REPARSE_TAG_SYMLINK)
            )),
            STATUS_IO_REPARSE_TAG_MISMATCH
        );
        f.host
            .delete_reparse_point(&handle, &name, &delete_header(IO_REPARSE_TAG_MOUNT_POINT))
            .expect("FSCTL_DELETE_REPARSE_POINT");
        assert_eq!(
            f.attributes(&link).expect("attributes"),
            FILE_ATTRIBUTE_DIRECTORY
        );
        assert!(
            f.carveout.join("ctarget").join("c.txt").exists(),
            "the target is untouched"
        );
    }

    /// A read-only passthrough directory is host state the session may not
    /// change: a reparse point is a write like any other (§ 5.2 row 3).
    #[test]
    fn a_reparse_point_cannot_be_set_outside_a_writable_carveout() {
        let f = fixture();
        let target = f.outside.join("d");
        std::fs::create_dir(&target).expect("dir");
        let handle = f.passthrough_dir_handle(&target, false);
        let data = reparse_data_buffer(LINK_KIND_JUNCTION, &nt(&f.workspace)).expect("buffer");
        assert_eq!(
            status_of(f.host.set_reparse_point(&handle, &wide(&handle.path), &data)),
            STATUS_ACCESS_DENIED
        );
        let meta = std::fs::symlink_metadata(&target).expect("lstat");
        assert_eq!(
            reparse::host_link_tag(&meta, &target),
            None,
            "the host is unchanged"
        );
    }

    /// A link is classified where it is; a path through it where it leads.
    /// The link itself — its attributes, its reparse data — is the
    /// carve-out's, as on NTFS; reaching the blacklisted file through it is
    /// handed back to WinFsp, which comes back with the target's own name
    /// (denied there).  Before M4 the adapter classified the link by its
    /// target (so even its attributes were denied) and never reparsed.
    #[test]
    fn a_link_is_classified_where_it_is_and_a_path_through_it_where_it_leads() {
        let f = fixture();
        let link = f.carveout.join("l_bl");
        if !mklink_junction(&link, &f.blacklist) {
            return; // no junctions on this volume
        }
        assert_eq!(
            f.attributes(&link).expect("the link itself"),
            DIRECTORY_LINK
        );
        let mut out = vec![0u8; 16 * 1024];
        let n = f
            .host
            .get_reparse_point_by_name(&wide(&f.virtual_name(&link)), true, &mut out)
            .expect("reading a link is not following it");
        assert_eq!(
            reparse_substitute_name(&out[..n as usize]),
            Some(nt(&f.blacklist))
        );
        assert!(f.reparses(&link.join("secret.txt")).expect("handed to WinFsp"));
        assert_eq!(
            f.host.classify_for_branch(f.branch, &link),
            PathCategory::WritableCarveout
        );
        assert_eq!(
            f.host.classify_for_branch(f.branch, &link.join("secret.txt")),
            PathCategory::Blacklisted,
            "a host path through the link (a kernel-mode open WinFsp does not \
             resolve) is still classified by its target"
        );
        // Non-vacuity: a plain path in the carve-out is neither.
        assert!(!f.reparses(&f.carveout.join("ctarget").join("c.txt")).expect("plain"));
    }

    /// A link node of the branch (M2's representation, for a workspace path
    /// served by this adapter): set with `FSCTL_SET_REPARSE_POINT` on an
    /// empty directory, reported and listed as a junction, a path through
    /// it handed to WinFsp, and removed as NTFS removes one.
    #[test]
    fn a_link_node_in_the_branch_is_set_reported_and_removed_like_a_junction() {
        let f = fixture();
        let pid = f.host.get_client_pid();
        f.host
            .core
            .mkdir_in_branch(f.branch, &pid, Path::new("/l_junc"), 0o755)
            .expect("mkdir");
        let link = f.workspace.join("l_junc");
        let handle = FileContext {
            handle_id: None,
            path: f.virtual_name(&link),
            is_dir: true,
            link_node: false,
            passthrough: None,
            index_number: 0,
            listing_index_numbers: Default::default(),
        };
        let name = wide(&handle.path);
        let target = nt(&f.workspace.join("tdir"));
        let data = reparse_data_buffer(LINK_KIND_JUNCTION, &target).expect("buffer");
        f.host.set_reparse_point(&handle, &name, &data).expect("set");

        assert_eq!(f.attributes(&link).expect("attributes"), DIRECTORY_LINK);
        let mut out = vec![0u8; 16 * 1024];
        let n = f.host.get_reparse_point(&handle, &name, &mut out).expect("get");
        assert_eq!(
            &out[..n as usize],
            &data[..],
            "the buffer the shim returns too"
        );
        assert!(f.reparses(&link.join("inner.txt")).expect("handed to WinFsp"));

        // A second link may not replace it with another tag; NTFS's rule.
        let symlink =
            reparse_data_buffer(agentharborfs_proto::messages::LINK_KIND_SYMLINK, &target)
                .expect("buffer");
        assert_eq!(
            status_of(f.host.set_reparse_point(&handle, &name, &symlink)),
            STATUS_IO_REPARSE_TAG_MISMATCH
        );
        assert_eq!(
            status_of(f.host.delete_reparse_point(
                &handle,
                &name,
                &delete_header(IO_REPARSE_TAG_SYMLINK)
            )),
            STATUS_IO_REPARSE_TAG_MISMATCH
        );
        f.host
            .delete_reparse_point(&handle, &name, &delete_header(IO_REPARSE_TAG_MOUNT_POINT))
            .expect("delete");
        assert_eq!(
            f.attributes(&link).expect("attributes"),
            FILE_ATTRIBUTE_DIRECTORY
        );
        assert_eq!(
            status_of(f.host.delete_reparse_point(
                &handle,
                &name,
                &delete_header(IO_REPARSE_TAG_MOUNT_POINT)
            )),
            STATUS_NOT_A_REPARSE_POINT
        );
    }

    /// A link that was in the workspace before the session — in the
    /// branch's lower layer, not a link node — is reported as the junction it
    /// is, its reparse data is the host's, and a path through it is handed
    /// to WinFsp.  M4 left it reported as a plain object
    /// (`Windows-Sandbox-Transparency.milestones.org` M4, "Left as is").
    #[test]
    fn a_link_in_the_lower_layer_of_a_branch_is_reported_and_crossed_as_a_link() {
        let f = fixture_with_lower_layer(true);
        std::fs::create_dir_all(f.workspace.join("tdir")).expect("tdir");
        std::fs::write(f.workspace.join("tdir").join("inner.txt"), "INNER").expect("seed");
        let link = f.workspace.join("l_hostjunc");
        assert!(mklink_junction(&link, &f.workspace.join("tdir")));

        assert_eq!(f.attributes(&link).expect("attributes"), DIRECTORY_LINK);
        let handle = FileContext {
            handle_id: None,
            path: f.virtual_name(&link),
            is_dir: true,
            link_node: true,
            passthrough: None,
            index_number: 0,
            listing_index_numbers: Default::default(),
        };
        let mut out = vec![0u8; 16 * 1024];
        let n = f.host.get_reparse_point(&handle, &wide(&handle.path), &mut out).expect("get");
        let data = &out[..n as usize];
        assert_eq!(
            agentharborfs_proto::reparse::reparse_tag_of(data),
            Some(IO_REPARSE_TAG_MOUNT_POINT)
        );
        assert_eq!(
            agentharborfs_proto::reparse::reparse_substitute_name(data),
            Some(nt(&f.workspace.join("tdir")))
        );
        assert!(f.reparses(&link.join("inner.txt")).expect("handed to WinFsp"));
        assert_eq!(
            f.attributes(&f.workspace.join("tdir")).expect("attributes"),
            FILE_ATTRIBUTE_DIRECTORY,
            "the target is a plain directory"
        );
    }

    /// A link is listed as NTFS lists it — `FILE_ATTRIBUTE_REPARSE_POINT`,
    /// size 0, and the tag WinFsp reports as `dwReserved0` / `EaSize` — and
    /// so is a link node of the branch, from `FsCore`'s listing.
    #[test]
    fn a_link_is_listed_with_the_reparse_attribute_and_its_tag() {
        let node = agentharborfs_core::DirEntry {
            name: "l_symdir".to_string(),
            is_dir: false,
            is_symlink: true,
            len: 7,
            link_kind: Some(LinkKind::DirectorySymlink),
        };
        let entries = vec![
            ListEntry::from(node),
            ("plain.txt".to_string(), false, 5).into(),
        ];
        let mut buf = vec![0u8; 4096];
        let len = AgentHarborFsWinFsp::emit_dir_entries_after(entries, None, None, &mut buf)
            .expect("emit") as usize;
        // `FSP_FSCTL_DIR_INFO`: `UINT16 Size`, padding, then
        // `FSP_FSCTL_FILE_INFO` at 8 — FileAttributes, ReparseTag,
        // AllocationSize, FileSize.
        let mut at = 0;
        let mut seen = Vec::new();
        while at + 2 <= len {
            let size = u16::from_le_bytes([buf[at], buf[at + 1]]) as usize;
            if size < ghost_listing_tests::DIR_INFO_HEADER {
                break;
            }
            let u32_at = |o: usize| u32::from_le_bytes(buf[at + o..at + o + 4].try_into().unwrap());
            let u64_at = |o: usize| u64::from_le_bytes(buf[at + o..at + o + 8].try_into().unwrap());
            seen.push((u32_at(8), u32_at(12), u64_at(24)));
            at += (size + 7) & !7;
        }
        assert_eq!(
            seen,
            vec![
                (DIRECTORY_LINK, IO_REPARSE_TAG_SYMLINK, 0),
                (FILE_ATTRIBUTE_ARCHIVE, 0, 5)
            ]
        );
    }
}

#[cfg(all(test, target_os = "windows"))]
mod volume_space_tests {
    use super::*;
    use agentharborfs_core::{BackstoreMode, FsConfig};

    /// The AgentHarborFS volume reports the space of the host volume its
    /// overlay store is on — not the fixed 1 GiB it reported until
    /// 2026-10-05
    /// (issue `2026-10-04-a-redirected-drive-reports-the-agentharborfs-volumes-information-and-size`, fixed in `838b6c5efd`).
    #[test]
    fn a_host_store_reports_the_space_of_its_volume() {
        let store = tempfile::tempdir().expect("tempdir");
        let config = FsConfig {
            backstore: BackstoreMode::HostFs {
                root: store.path().to_path_buf(),
                prefer_native_snapshots: false,
            },
            ..FsConfig::default()
        };
        let (total, free) = store_volume_space(&config, 0);
        let (host_total, host_free) = host_disk_space(store.path()).expect("GetDiskFreeSpaceExW");
        assert_eq!(total, host_total, "the store volume's size");
        // Other work on the machine changes free space between the calls.
        let slack = 8u64 << 30;
        assert!(
            free.abs_diff(host_free) <= slack,
            "free {free} is not the store volume's {host_free}"
        );
        assert!(free <= total);
    }

    /// A store with no volume (in memory) keeps the fixed budget, less what
    /// it holds.
    #[test]
    fn an_in_memory_store_keeps_its_budget() {
        let config = FsConfig {
            backstore: BackstoreMode::InMemory,
            ..FsConfig::default()
        };
        assert_eq!(store_volume_space(&config, 0), (1 << 30, 1 << 30));
        assert_eq!(
            store_volume_space(&config, 1 << 20),
            (1 << 30, (1 << 30) - (1 << 20))
        );
        assert_eq!(store_volume_space(&config, u64::MAX), (1 << 30, 0));
    }

    /// A store root that does not exist is not a volume to report.
    #[test]
    fn a_missing_store_root_falls_back_to_the_budget() {
        let config = FsConfig {
            backstore: BackstoreMode::HostFs {
                root: PathBuf::from(r"Q:\no\such\store\root"),
                prefer_native_snapshots: false,
            },
            ..FsConfig::default()
        };
        assert_eq!(store_volume_space(&config, 0).0, 1 << 30);
    }
}

#[cfg(all(test, target_os = "windows"))]
mod file_identity_tests {
    //! The file index the adapter reports (`FSP_FSCTL_FILE_INFO::IndexNumber`,
    //! `Local-Sandboxing-on-Windows.md` § 5.8 "File identity"): a host object
    //! passed through has the host's, in `Open`, `GetFileInfo` and its
    //! directory's listing alike; a branch object has the identity the core
    //! gives it, kept through the copy-up an open makes. Until 2026-10-05
    //! every one of them was 0
    //! (issue `2026-10-05-the-winfsp-adapter-reports-file-index-0-for-every-object`, fixed in `9f1dbaff95`).
    use super::ghost_listing_tests::DIR_INFO_HEADER;
    use super::*;
    use agentharborfs_core::FsConfig;
    use agentharborfs_core::config::{CopyUpMode, OverlayConfig};
    use winfsp::U16CString;

    /// A workspace (the overlay's lower layer) holding `w.txt`, and a
    /// writable carve-out and a read-only directory each holding `one.txt`,
    /// `two.txt` and the host hard-link pair `hl-a.txt` / `hl-b.txt`; a host
    /// serving a branch over them.
    struct Fixture {
        _dir: tempfile::TempDir,
        workspace: PathBuf,
        carveout: PathBuf,
        outside: PathBuf,
        host: AgentHarborFsWinFsp,
        branch: BranchId,
        branch_dir: String,
    }

    fn fixture() -> Fixture {
        // `Open` reads the share mask from WinFsp's operation context, which
        // needs the WinFsp DLL loaded (it answers "no context" outside a
        // request).
        let _init = winfsp_init().expect("WinFsp is installed");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = resolve_reparse_target(dir.path()).unwrap_or_else(|| dir.path().to_path_buf());
        let workspace = root.join("ws");
        let carveout = root.join("carve");
        let outside = root.join("outside");
        for d in [&workspace, &carveout, &outside] {
            std::fs::create_dir_all(d).expect("fixture dir");
        }
        std::fs::write(workspace.join("w.txt"), "W").expect("seed");
        for d in [&carveout, &outside] {
            std::fs::write(d.join("one.txt"), "ONE").expect("seed");
            std::fs::write(d.join("two.txt"), "TWO").expect("seed");
            std::fs::write(d.join("hl-a.txt"), "HL").expect("seed");
            std::fs::hard_link(d.join("hl-a.txt"), d.join("hl-b.txt")).expect("hard link");
        }
        let core = FsCore::new(FsConfig {
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(workspace.clone()),
                copyup_mode: CopyUpMode::Lazy,
                ..OverlayConfig::default()
            },
            ..FsConfig::default()
        })
        .expect("FsCore::new");
        let policy = PathPolicyConfig {
            workspace_roots: vec![workspace.clone()],
            writable_carveouts: vec![carveout.clone()],
            ..PathPolicyConfig::default()
        };
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let prefix = agentharborfs_core::config::workspace_prefix_for_path(&workspace);
        let branch = core
            .branch_create_from_snapshot_with_policy(snapshot, None, Some(prefix), Some(policy))
            .expect("branch");
        Fixture {
            _dir: dir,
            workspace,
            carveout,
            outside,
            host: AgentHarborFsWinFsp::new(Arc::new(core)),
            branch,
            branch_dir: format!(r"\branches\{:016x}", branch.0),
        }
    }

    impl Fixture {
        /// The name WinFsp hands the adapter for the host path `host`.
        fn virtual_name(&self, host: &Path) -> U16CString {
            let s = host.to_string_lossy();
            let (_, rest) = s.split_once(':').expect("drive-letter path");
            U16CString::from_str(format!("{}{rest}", self.branch_dir)).expect("no NUL")
        }

        /// `Open` of `host` for reading: the handle and the `FileInfo` the
        /// open reported.
        fn open(&self, host: &Path) -> (FileContext, FileInfo) {
            /// `OpenFileInfo`'s layout (`#[repr(C)]` in the `winfsp` crate),
            /// which has no public constructor: the file information and
            /// the buffer the normalized name is written to.
            #[repr(C)]
            struct RawOpenFileInfo {
                file_info: FileInfo,
                normalized_name: *mut u16,
                normalized_name_len: u16,
            }
            let mut name_buffer = vec![0u16; 4096];
            let raw = RawOpenFileInfo {
                file_info: FileInfo::default(),
                normalized_name: name_buffer.as_mut_ptr(),
                normalized_name_len: (name_buffer.len() * 2) as u16,
            };
            // SAFETY: the same `#[repr(C)]` layout; the name buffer outlives
            // the call that writes to it.
            let mut info: OpenFileInfo = unsafe { std::mem::transmute(raw) };
            let context = self
                .host
                .open(&self.virtual_name(host), 0, FILE_READ_DATA, &mut info)
                .unwrap_or_else(|e| panic!("open {}: {e:?}", host.display()));
            let file_info = info.as_ref().clone();
            drop(name_buffer);
            (context, file_info)
        }

        fn get_file_info(&self, context: &FileContext) -> FileInfo {
            let mut info = FileInfo::default();
            self.host.get_file_info(context, &mut info).expect("GetFileInfo");
            info
        }

        /// Each entry of the listing of the directory `context` is open on,
        /// with the file index the reply carries: a branch directory when
        /// `branch_path` names it, else a passthrough one.
        fn listing(&self, context: &FileContext, branch_path: Option<&Path>) -> Vec<(String, u64)> {
            let mut buf = vec![0u8; 64 * 1024];
            let len = match branch_path {
                Some(path) => self.host.list_branch_path(
                    context.handle_id.expect("a branch handle"),
                    Some((self.branch, path)),
                    &context.listing_index_numbers,
                    None,
                    None,
                    &mut buf,
                ),
                None => AgentHarborFsWinFsp::list_passthrough_dir(
                    context.passthrough.as_ref().expect("passthrough"),
                    None,
                    None,
                    &mut buf,
                ),
            }
            .expect("listing") as usize;
            decode_indexed(&buf, len)
        }
    }

    /// `(name, IndexNumber)` of each `FSP_FSCTL_DIR_INFO` in a reply: `Size`
    /// at 0, `FileInfo` at 8 (its `IndexNumber` at 8 + 56), the name after
    /// the 104-byte header.
    fn decode_indexed(buf: &[u8], len: usize) -> Vec<(String, u64)> {
        let mut entries = Vec::new();
        let mut off = 0;
        while off + 2 <= len {
            let size = usize::from(u16::from_le_bytes([buf[off], buf[off + 1]]));
            if size < DIR_INFO_HEADER {
                break;
            }
            let index = u64::from_le_bytes(buf[off + 64..off + 72].try_into().expect("8 bytes"));
            let wide: Vec<u16> = buf[off + DIR_INFO_HEADER..off + size]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            entries.push((String::from_utf16(&wide).expect("UTF-16"), index));
            off += (size + 7) & !7;
        }
        entries
    }

    fn host(path: &Path) -> HostObject {
        win_host_object::query(path).expect("host object")
    }

    #[test]
    fn a_passthrough_object_reports_the_hosts_identity_and_times() {
        let f = fixture();
        for dir in [&f.carveout, &f.outside] {
            for name in ["one.txt", "two.txt", "hl-a.txt", "hl-b.txt"] {
                let path = dir.join(name);
                let want = host(&path);
                let (context, opened) = f.open(&path);
                for (what, info) in [("Open", opened), ("GetFileInfo", f.get_file_info(&context))] {
                    assert_eq!(
                        info.index_number,
                        want.file_index,
                        "{what} {}",
                        path.display()
                    );
                    assert_ne!(info.index_number, 0, "{what} {}", path.display());
                    assert_eq!(
                        (
                            info.creation_time,
                            info.last_access_time,
                            info.last_write_time,
                            info.change_time
                        ),
                        (
                            want.creation_time,
                            want.last_access_time,
                            want.last_write_time,
                            want.change_time
                        ),
                        "{what} {}",
                        path.display()
                    );
                }
            }
            let one = f.open(&dir.join("one.txt")).1.index_number;
            let two = f.open(&dir.join("two.txt")).1.index_number;
            let hla = f.open(&dir.join("hl-a.txt")).1.index_number;
            let hlb = f.open(&dir.join("hl-b.txt")).1.index_number;
            assert_ne!(one, two, "two files are two files");
            assert_eq!(hla, hlb, "two names of one host file are one file");

            // The directory's listing reports each entry's own index.
            let (dir_context, dir_info) = f.open(dir);
            assert_eq!(dir_info.index_number, host(dir).file_index);
            let listed = f.listing(&dir_context, None);
            assert_eq!(listed.len(), 4, "{listed:?}");
            for (name, index) in listed {
                assert_eq!(index, host(&dir.join(&name)).file_index, "{name}");
            }
        }
    }

    #[test]
    fn a_branch_object_keeps_its_identity_and_lists_with_it() {
        let f = fixture();
        let lower = f.workspace.join("w.txt");
        let lower_index = host(&lower).file_index;

        // Before any open, the name reports the lower object's identity.
        let mut dir_info = DirInfo::<255>::new();
        f.host
            .get_dir_info_by_name(
                &f.open(&f.workspace).0,
                &f.virtual_name(&lower),
                &mut dir_info,
            )
            .expect("GetDirInfoByName");
        assert_eq!(dir_info.file_info_mut().index_number, lower_index);

        // An open copies the file up; the copy keeps the identity.
        let (context, opened) = f.open(&lower);
        assert_eq!(opened.index_number, lower_index);
        assert_eq!(f.get_file_info(&context).index_number, lower_index);

        // A file created in the branch has its own, in the node range.
        let pid = f.host.get_client_pid();
        let handle = f
            .host
            .core
            .create_in_branch(
                f.branch,
                &pid,
                Path::new("/new.txt"),
                &OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    truncate: false,
                    append: false,
                    share: vec![ShareMode::Read, ShareMode::Write, ShareMode::Delete],
                    stream: None,
                },
            )
            .expect("create");
        f.host.core.close(&pid, handle).expect("close");
        let (new_context, new_info) = f.open(&f.workspace.join("new.txt"));
        let node = new_info.index_number;
        assert_eq!(node >> 48, 0, "{node:#x}");
        assert_ne!(node & ObjectIdentity::NODE_INDEX_TAG, 0, "{node:#x}");
        assert_ne!(node, lower_index);
        assert_eq!(f.get_file_info(&new_context).index_number, node);

        // The workspace directory: its own identity, and each entry listed
        // with the identity an open of it reports.
        let (ws_context, ws_info) = f.open(&f.workspace);
        assert_eq!(ws_info.index_number, host(&f.workspace).file_index);
        let mut listed = f.listing(&ws_context, Some(Path::new("/")));
        listed.sort();
        assert_eq!(
            listed,
            vec![
                ("new.txt".to_string(), node),
                ("w.txt".to_string(), lower_index)
            ]
        );
    }

    /// What a `FSP_FSCTL_DIR_INFO` reports of its object: attributes,
    /// (creation, write, change) times and file index, by name, in reply
    /// order (`FSP_FSCTL_FILE_INFO` at offset 8 of the entry).
    fn decode_records(buf: &[u8], len: usize) -> Vec<(String, u32, [u64; 3], u64)> {
        let at = |off: usize| u64::from_le_bytes(buf[off..off + 8].try_into().expect("8 bytes"));
        let mut entries = Vec::new();
        let mut off = 0;
        while off + 2 <= len {
            let size = usize::from(u16::from_le_bytes([buf[off], buf[off + 1]]));
            if size < DIR_INFO_HEADER {
                break;
            }
            let wide: Vec<u16> = buf[off + DIR_INFO_HEADER..off + size]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            entries.push((
                String::from_utf16(&wide).expect("UTF-16"),
                u32::from_le_bytes(buf[off + 8..off + 12].try_into().expect("4 bytes")),
                [at(off + 32), at(off + 48), at(off + 56)],
                at(off + 64),
            ));
            off += (size + 7) & !7;
        }
        entries
    }

    /// The whole reply of a listing through `context` from the start
    /// (`ReadDirectory` without a marker), decoded.
    fn listed_records(f: &Fixture, context: &FileContext) -> Vec<(String, u32, [u64; 3], u64)> {
        let mut buf = vec![0u8; 64 * 1024];
        let len = f.host.list_directory(context, None, &mut buf).expect("ReadDirectory");
        decode_records(&buf, len as usize)
    }

    /// The record `GetFileInfo` reports, in [`decode_records`]'s shape.
    fn record(info: &FileInfo) -> (u32, [u64; 3], u64) {
        (
            info.file_attributes,
            [info.creation_time, info.last_write_time, info.change_time],
            info.index_number,
        )
    }

    /// **Every directory the volume lists but a root lists `.` and `..`
    /// first, as NTFS and ReFS do** — a carve-out, a read-only directory
    /// outside the workspace, the workspace and an empty directory in it —
    /// `.` with what an open of the directory reports, `..` with what an
    /// open of its parent reports on NTFS, or with the directory's own
    /// record and file id 0 on ReFS (`agentharborfs_proto::dot_entries`,
    /// the volume of the fixture's temporary directory decides which).
    /// Until 2026-10-09 no listing held them, so a wildcard find of an
    /// empty directory failed `ERROR_FILE_NOT_FOUND` (agent-harbor-pm
    /// `issues/2026-10-08-an-empty-directory-outside-the-workspace-lists-as-not-found.md`).
    #[test]
    fn a_listing_leads_with_the_dot_entries_as_the_host_lists_them() {
        let f = fixture();
        std::fs::create_dir(f.carveout.join("empty")).expect("empty carve-out dir");
        std::fs::create_dir(f.outside.join("empty")).expect("empty outside dir");
        std::fs::create_dir(f.workspace.join("empty")).expect("empty workspace dir");
        let root = f.workspace.parent().expect("the fixture's root").to_path_buf();
        let refs = win_host_object::dot_dot_record(&root) == DotDotRecord::DirectoryWithoutId;
        for dir in [
            f.carveout.clone(),
            f.outside.clone(),
            f.workspace.clone(),
            f.carveout.join("empty"),
            f.outside.join("empty"),
            f.workspace.join("empty"),
        ] {
            let (context, _) = f.open(&dir);
            let own = record(&f.get_file_info(&context));
            let parent_dir = dir.parent().expect("a parent");
            let (parent_context, _) = f.open(parent_dir);
            let parent = record(&f.get_file_info(&parent_context));
            let listed = listed_records(&f, &context);
            let names: Vec<&str> = listed.iter().map(|e| e.0.as_str()).collect();
            assert_eq!(
                names.get(..2),
                Some(&[".", ".."][..]),
                "{}: {names:?}",
                dir.display()
            );
            assert_eq!(
                names.iter().filter(|n| matches!(**n, "." | "..")).count(),
                2,
                "{}: {names:?}",
                dir.display()
            );
            if dir.ends_with("empty") {
                assert_eq!(names, [".", ".."], "{}", dir.display());
            }
            let dot = (listed[0].1, listed[0].2, listed[0].3);
            let dot_dot = (listed[1].1, listed[1].2, listed[1].3);
            assert_eq!(dot, own, "{}: `.` reports the directory", dir.display());
            assert_ne!(own.2, 0, "{}: the directory has an identity", dir.display());
            let want_dot_dot = if refs { (own.0, own.1, 0) } else { parent };
            assert_eq!(
                dot_dot,
                want_dot_dot,
                "{}: `..` reports {}",
                dir.display(),
                if refs {
                    "the directory without its id (ReFS)"
                } else {
                    "the parent (NTFS)"
                }
            );
            assert_ne!(dot_dot.1, [0; 3], "{}: `..` has times", dir.display());
        }
    }

    /// The branch-prefix ghost directory above the workspace reports the
    /// host directory it passes through — its times and identity, which a
    /// workspace's top directory's `..` reports — where it reported none
    /// until 2026-10-09.
    #[test]
    fn a_ghost_directory_reports_the_host_directory_it_passes_through() {
        let f = fixture();
        let root = f.workspace.parent().expect("the fixture's root").to_path_buf();
        let want = host(&root);
        let (context, opened) = f.open(&root);
        for (what, info) in [("Open", opened), ("GetFileInfo", f.get_file_info(&context))] {
            assert_eq!(
                record(&info),
                (
                    host_object_attributes(want.attributes, true, 0),
                    [want.creation_time, want.last_write_time, want.change_time],
                    want.file_index
                ),
                "{what}"
            );
        }
    }

    /// A volume root lists neither `.` nor `..`: the mount's root and a
    /// branch root, which a redirected drive letter's root is.
    #[test]
    fn a_root_lists_no_dot_entries() {
        let f = fixture();
        let (context, _) = f.open(&f.workspace);
        for resolved in [ResolvedPath::Root, ResolvedPath::BranchRoot(f.branch)] {
            assert!(
                f.host.dot_entries(&context, &resolved, None).expect("dot entries").is_none(),
                "{resolved:?}"
            );
        }
    }

    /// A carve-out directory another open removed is listed through the open
    /// made before — `.` and `..` and nothing else — as the host lists it
    /// through such an open, not refused by the name it no longer has.
    #[test]
    fn a_removed_carveout_directory_lists_through_its_open() {
        let f = fixture();
        let gone = f.carveout.join("gone");
        std::fs::create_dir(&gone).expect("seed");
        let (context, _) = f.open(&gone);
        std::fs::remove_dir(&gone).expect("remove it on the host");
        assert!(gone.symlink_metadata().is_err(), "the name is gone");
        let listed = listed_records(&f, &context);
        let names: Vec<&str> = listed.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(names, [".", ".."]);
    }

    /// Paging past the dot entries: a reply that ends after `.` resumes at
    /// `..`, one that ends after `..` at the first other entry — `!b.txt`,
    /// which sorts before `.` and would be skipped by a resume "after `..`"
    /// by name — and the end marker comes after the last entry.
    #[test]
    fn a_listing_resumes_past_the_dot_entries() {
        let dots = DotEntries {
            dot: FileInfo {
                file_attributes: FILE_ATTRIBUTE_DIRECTORY,
                index_number: 7,
                ..FileInfo::default()
            },
            dot_dot: FileInfo {
                file_attributes: FILE_ATTRIBUTE_DIRECTORY,
                index_number: 3,
                ..FileInfo::default()
            },
        };
        let entries = || -> Vec<ListEntry> {
            vec![
                ("a.txt".to_string(), false, 1).into(),
                ("!b.txt".to_string(), false, 1).into(),
            ]
        };
        // Room for one entry per reply.
        let one = DIR_INFO_HEADER + 16;
        let mut received = Vec::new();
        let mut marker: Option<String> = None;
        for _ in 0..8 {
            let mut buf = vec![0u8; one];
            let len = AgentHarborFsWinFsp::emit_dir_entries_after(
                entries(),
                Some(&dots),
                marker.as_deref(),
                &mut buf,
            )
            .expect("emit") as usize;
            let (names, eof) = super::ghost_listing_tests::decode_reply(&buf, len);
            if let Some(last) = names.last() {
                marker = Some(last.clone());
            }
            received.extend(names);
            if eof {
                break;
            }
        }
        assert_eq!(received, [".", "..", "!b.txt", "a.txt"]);
        // The whole listing in one reply carries each record.
        let mut buf = vec![0u8; 4096];
        let len =
            AgentHarborFsWinFsp::emit_dir_entries_after(entries(), Some(&dots), None, &mut buf)
                .expect("emit") as usize;
        let indexed = decode_indexed(&buf, len);
        assert_eq!(indexed[0], (".".to_string(), 7));
        assert_eq!(indexed[1], ("..".to_string(), 3));
        // Without dot entries (a root) a marker spelled `.` is a name.
        let len = AgentHarborFsWinFsp::emit_dir_entries_after(entries(), None, Some("."), &mut buf)
            .expect("emit") as usize;
        assert_eq!(
            super::ghost_listing_tests::decode_reply(&buf, len),
            (vec!["a.txt".to_string()], true)
        );
    }
}

#[cfg(all(test, target_os = "windows"))]
mod passthrough_attribute_tests {
    //! A host object passed through — a carve-out's, a read-only
    //! directory's — reports the host object's own attributes, through an
    //! open, `GetFileInfo` and its directory's listing, and a carve-out's are
    //! set on the host object (`Local-Sandboxing-on-Windows.md` § 1.2). Until
    //! 2026-10-06 every such file reported `FILE_ATTRIBUTE_ARCHIVE` whatever
    //! the host's were, and `SetBasicInfo` on one did nothing at all
    //! (issue `2026-10-05-sandboxed-files-report-synthetic-attributes`, fixed in `9c0e2bd2d1`).
    use super::overwrite_tests::{attributes, fixture, set_attributes, with_open_file_info};
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_TEMPORARY, FILE_READ_ATTRIBUTES,
        FILE_WRITE_ATTRIBUTES,
    };

    #[test]
    fn host_attributes_are_reported_with_the_kind_the_adapter_serves() {
        let (ro, hidden, archive) = (
            FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_HIDDEN,
            FILE_ATTRIBUTE_ARCHIVE,
        );
        assert_eq!(
            host_object_attributes(ro | hidden | archive, false, 0),
            0x23
        );
        assert_eq!(
            host_object_attributes(FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, false, 0),
            FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
        );
        assert_eq!(
            host_object_attributes(FILE_ATTRIBUTE_NORMAL, false, 0),
            0x80
        );
        assert_eq!(host_object_attributes(0, false, 0), FILE_ATTRIBUTE_NORMAL);
        assert_eq!(
            host_object_attributes(hidden | FILE_ATTRIBUTE_DIRECTORY, true, 0),
            0x12
        );
        // A link is reported as the link the adapter serves; a reparse
        // point of another kind as the object it stands for.
        assert_eq!(
            host_object_attributes(archive | FILE_ATTRIBUTE_REPARSE_POINT, false, 0),
            archive
        );
        assert_eq!(host_object_attributes(hidden, false, 0xA000_000C), 0x402);
        // WinFsp's access checks see a directory's read-only attribute as
        // NTFS does: not at all. A file's they see.
        assert_eq!(
            host_object_access_attributes(ro | FILE_ATTRIBUTE_DIRECTORY, true, 0),
            FILE_ATTRIBUTE_DIRECTORY
        );
        assert_eq!(host_object_access_attributes(ro | archive, false, 0), 0x21);
    }

    #[test]
    fn a_passthrough_object_reports_the_host_objects_attributes() {
        let f = fixture();
        let carve = f.carveout.join("f.txt");
        let outside = f.outside.join("f.txt");
        set_attributes(
            &carve,
            FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE,
        );
        set_attributes(&outside, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED);
        set_attributes(&f.outside, FILE_ATTRIBUTE_HIDDEN);
        for path in [&carve, &outside, &f.outside] {
            let want = attributes(path);
            let context = f.open(path, FILE_READ_ATTRIBUTES).expect("open");
            let mut info = FileInfo::default();
            f.host.get_file_info(&context, &mut info).expect("GetFileInfo");
            assert_eq!(info.file_attributes, want, "{}", path.display());
            f.host.close(context);
        }
        let listed = AgentHarborFsWinFsp::read_host_dir_entries(&f.outside).expect("listing");
        let entry = listed.iter().find(|e| e.name == "f.txt").expect("f.txt listed");
        assert_eq!(entry.attributes(), FILE_ATTRIBUTE_NOT_CONTENT_INDEXED);
        set_attributes(&carve, FILE_ATTRIBUTE_NORMAL);
    }

    /// `SetBasicInfo` on a carve-out object sets the host object's
    /// attributes and times, a read-only one included; a read-only
    /// passthrough object refuses it.
    #[test]
    fn a_carveout_objects_attributes_and_times_are_set_on_the_host() {
        let f = fixture();
        let carve = f.carveout.join("f.txt");
        set_attributes(&carve, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_ARCHIVE);
        let context = f.open(&carve, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES).expect("open");
        let mut info = FileInfo::default();
        f.host
            .set_basic_info(
                &context,
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_TEMPORARY,
                0,
                0,
                0,
                0,
                &mut info,
            )
            .expect("a carve-out object is the host's");
        assert_eq!(
            attributes(&carve),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_TEMPORARY
        );
        assert_eq!(
            info.file_attributes,
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_TEMPORARY
        );
        // `INVALID_FILE_ATTRIBUTES` leaves them; a time is set.
        const WRITE_TIME: u64 = 133_000_000_000_000_000;
        f.host
            .set_basic_info(&context, u32::MAX, 0, 0, WRITE_TIME, 0, &mut info)
            .expect("times");
        assert_eq!(
            attributes(&carve),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_TEMPORARY
        );
        assert_eq!(
            win_host_object::query(&carve).expect("host").last_write_time,
            WRITE_TIME
        );
        f.host
            .set_basic_info(&context, FILE_ATTRIBUTE_NORMAL, 0, 0, 0, 0, &mut info)
            .expect("cleared");
        assert_eq!(attributes(&carve), FILE_ATTRIBUTE_NORMAL);
        // WinFsp hands `SetFileAttributesW(FILE_ATTRIBUTE_NORMAL)` over as 0:
        // every attribute cleared, a read-only one included.
        set_attributes(&carve, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN);
        f.host.set_basic_info(&context, 0, 0, 0, 0, 0, &mut info).expect("cleared by 0");
        assert_eq!(attributes(&carve), FILE_ATTRIBUTE_NORMAL);
        f.host.close(context);

        let outside = f.outside.join("f.txt");
        let before = attributes(&outside);
        let context = f.open(&outside, FILE_READ_ATTRIBUTES).expect("open");
        assert!(matches!(
            f.host.set_basic_info(&context, FILE_ATTRIBUTE_HIDDEN, 0, 0, 0, 0, &mut info),
            Err(FspError::NTSTATUS(status)) if status == STATUS_ACCESS_DENIED
        ));
        assert_eq!(
            attributes(&outside),
            before,
            "a read-only object is untouched"
        );
        f.host.close(context);
    }

    /// A carve-out object an open creates gets the attributes it names.
    #[test]
    fn a_carveout_object_is_created_with_the_attributes_the_open_names() {
        let f = fixture();
        for (name, attributes_named, is_dir, want) in [
            (
                "new-hidden.txt",
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_NORMAL,
                false,
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE,
            ),
            (
                "new-plain.txt",
                FILE_ATTRIBUTE_NORMAL,
                false,
                FILE_ATTRIBUTE_ARCHIVE,
            ),
            (
                "new-dir",
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_DIRECTORY,
                true,
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_DIRECTORY,
            ),
        ] {
            let path = f.carveout.join(name);
            let create_options = if is_dir { 0x1 } else { 0x40 };
            let name_w = f.branch_name(&path);
            let context = with_open_file_info(|info| {
                f.host.create(
                    &name_w,
                    create_options,
                    FILE_READ_DATA | FILE_WRITE_DATA,
                    attributes_named,
                    None,
                    0,
                    None,
                    false,
                    info,
                )
            })
            .expect("create in a carve-out");
            assert_eq!(attributes(&path), want, "{name}");
            f.host.close(context);
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod overwrite_tests {
    //! WinFsp's `Overwrite` (an open of an existing file with `FILE_SUPERSEDE`,
    //! `FILE_OVERWRITE` or `FILE_OVERWRITE_IF`): the object is emptied and keeps
    //! its identity, its attributes are replaced or merged, and its § 5.2 class
    //! decides whether it may be. Until 2026-10-05 the adapter had no
    //! `Overwrite` and every such open failed `STATUS_INVALID_DEVICE_REQUEST`
    //! (issue `2026-10-05-replacing-a-file-the-winfsp-adapter-serves-fails-with-incorrect-function`, fixed in `73213bebfe`).
    use super::*;
    use agentharborfs_core::FsConfig;
    use agentharborfs_core::config::{CopyUpMode, OverlayConfig};
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_TEMPORARY, GetFileAttributesW,
        SetFileAttributesW,
    };
    use winfsp::U16CString;

    /// `DELETE`: what WinFsp grants a `FILE_SUPERSEDE` open in place of
    /// `FILE_WRITE_DATA` (`FspFileSystemOverwriteCheck`).
    const DELETE_ACCESS: FILE_ACCESS_RIGHTS = 0x0001_0000;
    const OLD: &str = "OLD-CONTENT";

    /// A workspace (the overlay's lower layer) holding `w.txt`, a writable
    /// carve-out and a read-only directory each holding `f.txt`, and a host
    /// serving a branch over them.
    pub(super) struct Fixture {
        _dir: tempfile::TempDir,
        pub(super) workspace: PathBuf,
        pub(super) carveout: PathBuf,
        pub(super) outside: PathBuf,
        pub(super) host: AgentHarborFsWinFsp,
        branch_dir: String,
    }

    pub(super) fn fixture() -> Fixture {
        // `Open` reads the share mask from WinFsp's operation context, which
        // needs the WinFsp DLL loaded.
        let _init = winfsp_init().expect("WinFsp is installed");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = resolve_reparse_target(dir.path()).unwrap_or_else(|| dir.path().to_path_buf());
        let workspace = root.join("ws");
        let carveout = root.join("carve");
        let outside = root.join("outside");
        for d in [&workspace, &carveout, &outside] {
            std::fs::create_dir_all(d).expect("fixture dir");
            std::fs::write(d.join("f.txt"), OLD).expect("seed");
        }
        std::fs::write(workspace.join("w.txt"), OLD).expect("seed");
        let core = FsCore::new(FsConfig {
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(workspace.clone()),
                copyup_mode: CopyUpMode::Lazy,
                ..OverlayConfig::default()
            },
            ..FsConfig::default()
        })
        .expect("FsCore::new");
        let policy = PathPolicyConfig {
            workspace_roots: vec![workspace.clone()],
            writable_carveouts: vec![carveout.clone()],
            ..PathPolicyConfig::default()
        };
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let prefix = agentharborfs_core::config::workspace_prefix_for_path(&workspace);
        let branch = core
            .branch_create_from_snapshot_with_policy(snapshot, None, Some(prefix), Some(policy))
            .expect("branch");
        Fixture {
            _dir: dir,
            workspace,
            carveout,
            outside,
            host: AgentHarborFsWinFsp::new(Arc::new(core)),
            branch_dir: format!(r"\branches\{:016x}", branch.0),
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    pub(super) fn attributes(path: &Path) -> u32 {
        // SAFETY: NUL-terminated and live for the call.
        unsafe { GetFileAttributesW(wide(path).as_ptr()) }
    }

    pub(super) fn set_attributes(path: &Path, attributes: u32) {
        // SAFETY: NUL-terminated and live for the call.
        let ok = unsafe { SetFileAttributesW(wide(path).as_ptr(), attributes) };
        assert_ne!(ok, 0, "SetFileAttributesW {}", path.display());
    }

    /// Call `op` with an `OpenFileInfo` as WinFsp hands one to `Open` and
    /// `Create`.
    pub(super) fn with_open_file_info<R>(op: impl FnOnce(&mut OpenFileInfo) -> R) -> R {
        /// `OpenFileInfo`'s layout (`#[repr(C)]` in the `winfsp` crate),
        /// which has no public constructor.
        #[repr(C)]
        struct RawOpenFileInfo {
            file_info: FileInfo,
            normalized_name: *mut u16,
            normalized_name_len: u16,
        }
        let mut name_buffer = vec![0u16; 4096];
        let raw = RawOpenFileInfo {
            file_info: FileInfo::default(),
            normalized_name: name_buffer.as_mut_ptr(),
            normalized_name_len: (name_buffer.len() * 2) as u16,
        };
        // SAFETY: the same `#[repr(C)]` layout; the name buffer outlives
        // the call that writes to it.
        let mut info: OpenFileInfo = unsafe { std::mem::transmute(raw) };
        let result = op(&mut info);
        drop(name_buffer);
        result
    }

    impl Fixture {
        /// The name WinFsp hands the adapter for the host path `host`.
        pub(super) fn branch_name(&self, host: &Path) -> U16CString {
            let s = host.to_string_lossy();
            let (_, rest) = s.split_once(':').expect("drive-letter path");
            U16CString::from_str(format!("{}{rest}", self.branch_dir)).expect("no NUL")
        }

        /// `Open` of the host path `host` with `access`, as WinFsp hands it
        /// to the adapter: the handle and the `FileInfo` the open reported.
        pub(super) fn open(
            &self,
            host: &Path,
            access: FILE_ACCESS_RIGHTS,
        ) -> WinFspResult<FileContext> {
            let name = self.branch_name(host);
            with_open_file_info(|info| self.host.open(&name, 0, access, info))
        }

        /// `Create` of the file `host`, as WinFsp hands it to the adapter.
        fn create(&self, host: &Path) -> WinFspResult<FileContext> {
            let name = self.branch_name(host);
            with_open_file_info(|info| {
                self.host.create(
                    &name,
                    0,
                    FILE_READ_DATA | FILE_WRITE_DATA,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                    0,
                    None,
                    false,
                    info,
                )
            })
        }

        fn overwrite(
            &self,
            context: &FileContext,
            attributes: u32,
            replace: bool,
        ) -> WinFspResult<FileInfo> {
            let mut info = FileInfo::default();
            self.host
                .overwrite(context, attributes, replace, 0, None, &mut info)
                .map(|()| info)
        }
    }

    fn denied(result: WinFspResult<FileInfo>) -> bool {
        matches!(result, Err(FspError::NTSTATUS(status)) if status == STATUS_ACCESS_DENIED)
    }

    #[test]
    fn an_overwrite_keeps_or_replaces_attributes_and_hidden_or_system_ones_must_be_named() {
        let (archive, hidden, system) = (
            FILE_ATTRIBUTE_ARCHIVE,
            FILE_ATTRIBUTE_HIDDEN,
            FILE_ATTRIBUTE_SYSTEM,
        );
        let (nci, temporary) = (FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_TEMPORARY);
        // FILE_OVERWRITE{,_IF} merge, FILE_SUPERSEDE replaces; archive always.
        assert_eq!(
            overwritten_attributes(nci | archive, temporary, false),
            nci | temporary | archive
        );
        assert_eq!(
            overwritten_attributes(nci | archive, temporary, true),
            temporary | archive
        );
        // NORMAL is only valid alone, and storage bits are never taken.
        assert_eq!(
            overwritten_attributes(0, FILE_ATTRIBUTE_NORMAL, true),
            archive
        );
        assert_eq!(
            overwritten_attributes(
                FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT,
                0,
                false
            ),
            archive
        );
        // A hidden or system file is replaced only by an open naming that.
        assert!(overwrite_hides_attributes(
            hidden | archive,
            FILE_ATTRIBUTE_NORMAL
        ));
        assert!(overwrite_hides_attributes(system, hidden));
        assert!(!overwrite_hides_attributes(
            hidden | system,
            hidden | system
        ));
        assert!(!overwrite_hides_attributes(nci | archive, 0));
    }

    /// WinFsp dispatches an exclusive create (`FILE_CREATE`, `CreateFileW`'s
    /// `CREATE_NEW`) to `Create` whether or not the file exists, and `Create`
    /// must then answer `STATUS_OBJECT_NAME_COLLISION`, as NTFS does
    /// (<https://winfsp.dev/apiref/struct_f_s_p___f_i_l_e___s_y_s_t_e_m___i_n_t_e_r_f_a_c_e/>).
    /// Until 2026-10-06 a carve-out file was opened truncated instead: the
    /// exclusive create succeeded and reported `FILE_CREATED` (measured by
    /// `e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host`).
    #[test]
    fn an_exclusive_create_of_an_existing_carveout_file_collides_and_leaves_it() {
        let f = fixture();
        let existing = f.carveout.join("f.txt");
        match f.create(&existing) {
            Err(FspError::NTSTATUS(status)) => assert_eq!(status, STATUS_OBJECT_NAME_COLLISION),
            Err(other) => panic!("expected STATUS_OBJECT_NAME_COLLISION, got {other:?}"),
            Ok(_) => panic!("an exclusive create of an existing file must fail"),
        }
        assert_eq!(std::fs::read_to_string(&existing).expect("read"), OLD);

        let new = f.carveout.join("new.txt");
        f.create(&new).expect("create a new carve-out file");
        assert_eq!(std::fs::read_to_string(&new).expect("read"), "");
    }

    #[test]
    fn a_carveout_file_is_emptied_in_place_with_its_attributes_merged_or_replaced() {
        let f = fixture();
        let file = f.carveout.join("f.txt");
        let index = win_host_object::query(&file).expect("host").file_index;
        for (replace, want) in [
            (
                false,
                FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
                    | FILE_ATTRIBUTE_TEMPORARY
                    | FILE_ATTRIBUTE_ARCHIVE,
            ),
            (true, FILE_ATTRIBUTE_TEMPORARY | FILE_ATTRIBUTE_ARCHIVE),
        ] {
            std::fs::write(&file, OLD).expect("reseed");
            set_attributes(
                &file,
                FILE_ATTRIBUTE_NOT_CONTENT_INDEXED | FILE_ATTRIBUTE_ARCHIVE,
            );
            // `FILE_OVERWRITE{,_IF}` is granted `FILE_WRITE_DATA`,
            // `FILE_SUPERSEDE` `DELETE` only.
            let access = if replace {
                DELETE_ACCESS
            } else {
                FILE_READ_DATA | FILE_WRITE_DATA
            };
            let context = f.open(&file, access).expect("open");
            let info = f
                .overwrite(&context, FILE_ATTRIBUTE_TEMPORARY, replace)
                .expect("a carve-out file is the host's to overwrite");
            assert_eq!(info.file_size, 0, "replace={replace}");
            assert_eq!(info.index_number, index, "the same file, emptied");
            assert_eq!(std::fs::read_to_string(&file).expect("read"), "");
            assert_eq!(attributes(&file), want, "replace={replace}");
            assert_eq!(
                win_host_object::query(&file).expect("host").file_index,
                index
            );
        }
    }

    #[test]
    fn a_hidden_carveout_file_is_overwritten_only_by_an_open_that_names_it_hidden() {
        let f = fixture();
        let file = f.carveout.join("f.txt");
        set_attributes(&file, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE);
        let context = f.open(&file, FILE_READ_DATA | FILE_WRITE_DATA).expect("open");
        assert!(denied(f.overwrite(&context, FILE_ATTRIBUTE_NORMAL, false)));
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            OLD,
            "refused untouched"
        );
        f.overwrite(&context, FILE_ATTRIBUTE_HIDDEN, false).expect("named hidden");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "");
        assert_eq!(
            attributes(&file),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE
        );
    }

    #[test]
    fn a_read_only_passthrough_file_cannot_be_overwritten() {
        let f = fixture();
        let file = f.outside.join("f.txt");
        // An overwriting open granted `FILE_WRITE_DATA` is refused at `Open`;
        // a superseding one, granted `DELETE`, reaches `Overwrite`.
        assert!(matches!(
            f.open(&file, FILE_READ_DATA | FILE_WRITE_DATA),
            Err(FspError::NTSTATUS(status)) if status == STATUS_ACCESS_DENIED
        ));
        let context = f.open(&file, DELETE_ACCESS).expect("open");
        assert!(denied(f.overwrite(&context, 0, true)));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), OLD);
    }

    #[test]
    fn a_branch_file_is_emptied_in_the_branch_and_keeps_its_identity() {
        let f = fixture();
        let lower = f.workspace.join("w.txt");
        let lower_index = win_host_object::query(&lower).expect("host").file_index;
        for (access, replace) in [
            (FILE_READ_DATA | FILE_WRITE_DATA, false),
            (DELETE_ACCESS, true),
        ] {
            let context = f.open(&lower, access).expect("open");
            let info = f
                .overwrite(&context, FILE_ATTRIBUTE_TEMPORARY, replace)
                .expect("a workspace file is the branch's to overwrite");
            assert_eq!(info.file_size, 0);
            assert_eq!(
                info.index_number, lower_index,
                "the open copied it up, keeping it"
            );
            assert_eq!(
                info.file_attributes, FILE_ATTRIBUTE_ARCHIVE,
                "no stored attributes"
            );
            let mut again = FileInfo::default();
            f.host.get_file_info(&context, &mut again).expect("GetFileInfo");
            assert_eq!((again.file_size, again.index_number), (0, lower_index));
            assert_eq!(
                std::fs::read_to_string(&lower).expect("read"),
                OLD,
                "the host workspace is the lower layer, never written"
            );
            f.host.close(context);
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod delete_disposition_tests {
    //! `SetDelete` on a directory (`FileDispositionInformation{,Ex}`): NTFS
    //! refuses the disposition of a directory that is not empty at that call
    //! with `STATUS_DIRECTORY_NOT_EMPTY`
    //! (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>),
    //! and the removal `Cleanup` makes later cannot report a failure. Until
    //! 2026-10-06 `SetDelete` did not look: a non-empty workspace directory's
    //! disposition succeeded, and the close then kept it
    //! (issue `2026-10-06-a-delete-disposition-on-a-non-empty-workspace-directory-is-accepted`, fixed in `63da55ebab`).
    //!
    //! The check answers as the removal `Cleanup` makes would: for a branch
    //! path that is `rmdir_in_branch`, which since 2026-10-09 also removes a
    //! directory only the lower layer has (it gives the branch a node for it
    //! first).
    use super::overwrite_tests::{Fixture, fixture, with_open_file_info};
    use super::*;

    const DELETE_ACCESS: FILE_ACCESS_RIGHTS = 0x0001_0000;

    fn not_empty(result: WinFspResult<()>) -> bool {
        matches!(result, Err(FspError::NTSTATUS(status)) if status == STATUS_DIRECTORY_NOT_EMPTY)
    }

    /// `Create` of `host` as WinFsp hands it to the adapter: a directory when
    /// `directory`, a file otherwise.
    fn create(f: &Fixture, host: &Path, directory: bool) -> FileContext {
        let name = f.branch_name(host);
        let attributes = if directory {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        with_open_file_info(|info| {
            f.host.create(
                &name,
                0,
                FILE_READ_DATA | FILE_WRITE_DATA | DELETE_ACCESS,
                attributes,
                None,
                0,
                None,
                false,
                info,
            )
        })
        .unwrap_or_else(|e| panic!("create {}: {e:?}", host.display()))
    }

    /// Set the disposition on `context` and close it as the last handle.
    fn delete_and_close(f: &Fixture, context: FileContext, host: &Path) -> WinFspResult<()> {
        let result = f.host.set_delete(&context, &f.branch_name(host), true);
        let flags = if result.is_ok() {
            FspCleanupFlags::FspCleanupDelete as u32
        } else {
            0
        };
        f.host.cleanup(&context, None, flags);
        f.host.close(context);
        result
    }

    /// A branch directory (made in the session, so the branch-explicit
    /// `rmdir_in_branch` the adapter's close uses can remove it).
    #[test]
    fn a_branch_directory_delete_disposition_is_refused_while_it_has_an_entry() {
        let f = fixture();
        let dir = f.workspace.join("made");
        let file = dir.join("x.txt");
        let context = create(&f, &dir, true);
        f.host.cleanup(&context, None, 0);
        f.host.close(context);
        let context = create(&f, &file, false);
        f.host.cleanup(&context, None, 0);
        f.host.close(context);

        let context = f.open(&dir, DELETE_ACCESS).expect("open the directory");
        let name = f.branch_name(&dir);
        assert!(
            not_empty(f.host.set_delete(&context, &name, true)),
            "the disposition of a directory with an entry must be refused"
        );
        // Clearing a disposition is always allowed.
        f.host.set_delete(&context, &name, false).expect("clear");
        f.host.cleanup(&context, None, 0);
        f.host.close(context);
        f.open(&file, FILE_READ_DATA).expect("x.txt is still there");

        // Once its file is gone the directory may go, and goes at the close.
        let context = f.open(&file, DELETE_ACCESS).expect("open x.txt");
        delete_and_close(&f, context, &file).expect("delete x.txt");
        let context = f.open(&dir, DELETE_ACCESS).expect("open the directory");
        delete_and_close(&f, context, &dir).expect("an empty directory's disposition");
        assert!(
            matches!(f.open(&dir, DELETE_ACCESS), Err(FspError::NTSTATUS(s)) if s == STATUS_OBJECT_NAME_NOT_FOUND),
            "the directory is gone from the branch after the close"
        );
        // Nothing reached the host.
        assert!(!dir.exists());
    }

    #[test]
    fn a_carveout_directory_delete_disposition_is_refused_while_it_has_entries() {
        let f = fixture();
        let full = f.carveout.join("sub");
        let empty = f.carveout.join("esub");
        std::fs::create_dir_all(&full).expect("carve-out dir");
        std::fs::write(full.join("x.txt"), "X").expect("seed");
        std::fs::create_dir_all(&empty).expect("carve-out dir");

        let context = f.open(&full, DELETE_ACCESS).expect("open");
        assert!(not_empty(delete_and_close(&f, context, &full)));
        assert!(full.join("x.txt").is_file());

        let context = f.open(&empty, DELETE_ACCESS).expect("open");
        delete_and_close(&f, context, &empty).expect("empty carve-out dir");
        assert!(
            !empty.exists(),
            "the empty carve-out directory is removed on the host"
        );
    }

    // ── A delete belongs to the object, not to the open (2026-10-08) ─────
    //
    // NTFS keeps a delete with the object: marked through one open and that
    // open closed while another holds the object, the object stays,
    // delete-pending, until the last handle of any open is closed
    // (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
    // WinFsp keeps it with its file node and reports it at the object's last
    // cleanup (`FspCleanupDelete`). Until 2026-10-08 the adapter marked the
    // open that set it and made the delete at that open's close — a carve-out
    // object went from the host while another open held it — (agent-harbor-pm
    // `issues/2026-10-08-a-delete-in-a-carve-out-is-made-at-the-marking-opens-close.md`).
    // These drive the callbacks as WinFsp sends them: `SetDelete` on one
    // open, `Cleanup` without the flag and `Close` of it, then the other
    // open's `Cleanup` with `FspCleanupDelete`.

    use agentharborfs_core::win_host_object::{DeleteState, delete_state};

    /// `Open` of `host` with `create_options` (`FILE_DELETE_ON_CLOSE`).
    fn open_with(
        f: &Fixture,
        host: &Path,
        create_options: u32,
        access: FILE_ACCESS_RIGHTS,
    ) -> WinFspResult<FileContext> {
        let name = f.branch_name(host);
        with_open_file_info(|info| f.host.open(&name, create_options, access, info))
    }

    fn release(f: &Fixture, context: FileContext, flags: u32) {
        f.host.cleanup(&context, None, flags);
        f.host.close(context);
    }

    fn delete_pending(result: WinFspResult<FileContext>) -> bool {
        matches!(result, Err(FspError::NTSTATUS(s)) if s == STATUS_DELETE_PENDING)
    }

    /// A carve-out file and empty directory marked through one open, that
    /// open closed while another holds the object: the host object is
    /// delete-pending — an open of the name through the adapter fails
    /// `STATUS_DELETE_PENDING`, the holding open still reads it — and goes at
    /// the holding open's cleanup.
    #[test]
    fn a_carveout_delete_waits_for_every_open_of_the_object() {
        let f = fixture();
        let file = f.carveout.join("held.txt");
        let dir = f.carveout.join("held-dir");
        std::fs::write(&file, "HELD").expect("seed");
        std::fs::create_dir(&dir).expect("seed");
        for object in [&file, &dir] {
            let keeper = f.open(object, FILE_READ_DATA).expect("the other open");
            let marker = f.open(object, DELETE_ACCESS).expect("the marking open");
            f.host
                .set_delete(&marker, &f.branch_name(object), true)
                .expect("the disposition");
            release(&f, marker, 0);
            assert_eq!(
                delete_state(object),
                DeleteState::Pending,
                "{}: the marking open's close must leave the object delete-pending on the host",
                object.display()
            );
            assert!(
                delete_pending(f.open(object, FILE_READ_DATA)),
                "{}: an open of a delete-pending name fails STATUS_DELETE_PENDING",
                object.display()
            );
            let mut info = FileInfo::default();
            f.host
                .get_file_info(&keeper, &mut info)
                .expect("the holding open still reads its object");
            f.host.cleanup(&keeper, None, FspCleanupFlags::FspCleanupDelete as u32);
            assert_eq!(
                delete_state(object),
                DeleteState::Gone,
                "{}: the name goes at the last cleanup",
                object.display()
            );
            f.host.close(keeper);
        }
    }

    /// A carve-out delete cancelled through another open leaves an ordinary
    /// object, which stays when every open is closed.
    #[test]
    fn a_carveout_delete_cancelled_through_another_open_keeps_the_object() {
        let f = fixture();
        let file = f.carveout.join("kept.txt");
        std::fs::write(&file, "KEPT").expect("seed");
        let keeper = f.open(&file, DELETE_ACCESS).expect("the other open");
        let marker = f.open(&file, DELETE_ACCESS).expect("the marking open");
        let name = f.branch_name(&file);
        f.host.set_delete(&marker, &name, true).expect("the disposition");
        release(&f, marker, 0);
        assert_eq!(delete_state(&file), DeleteState::Pending);
        f.host.set_delete(&keeper, &name, false).expect("the cancel");
        assert_eq!(delete_state(&file), DeleteState::Present);
        release(&f, keeper, 0);
        assert_eq!(std::fs::read_to_string(&file).expect("still there"), "KEPT");
    }

    /// A carve-out object opened `FILE_DELETE_ON_CLOSE` is an ordinary object
    /// while that open is held, delete-pending once it is closed while
    /// another open holds the object, and gone at the other's cleanup.
    #[test]
    fn a_carveout_delete_on_close_marks_the_object_at_its_cleanup() {
        let f = fixture();
        let file = f.carveout.join("doc.txt");
        std::fs::write(&file, "DOC").expect("seed");
        let keeper = f.open(&file, FILE_READ_DATA).expect("the other open");
        let doc = open_with(&f, &file, FILE_DELETE_ON_CLOSE, DELETE_ACCESS).expect("doc open");
        assert_eq!(delete_state(&file), DeleteState::Present);
        release(&f, doc, 0);
        assert_eq!(delete_state(&file), DeleteState::Pending);
        release(&f, keeper, FspCleanupFlags::FspCleanupDelete as u32);
        assert_eq!(delete_state(&file), DeleteState::Gone);
    }

    /// A branch object's delete set through one open is not made at that
    /// open's close: the object stays until the cleanup WinFsp reports the
    /// delete with.
    #[test]
    fn a_branch_delete_set_through_one_open_waits_for_the_last_cleanup() {
        let f = fixture();
        let file = f.workspace.join("made.txt");
        let context = create(&f, &file, false);
        release(&f, context, 0);
        let keeper = f.open(&file, FILE_READ_DATA).expect("the other open");
        let marker = f.open(&file, DELETE_ACCESS).expect("the marking open");
        f.host
            .set_delete(&marker, &f.branch_name(&file), true)
            .expect("the disposition");
        release(&f, marker, 0);
        f.open(&file, FILE_READ_DATA)
            .map(|c| release(&f, c, 0))
            .expect("the object stays in the branch while another open holds it");
        release(&f, keeper, FspCleanupFlags::FspCleanupDelete as u32);
        assert!(
            matches!(f.open(&file, FILE_READ_DATA), Err(FspError::NTSTATUS(s)) if s == STATUS_OBJECT_NAME_NOT_FOUND),
            "the object is gone from the branch after the last close"
        );
    }

    /// Create the branch file `host` holding `content`, and release it.
    fn made_with(f: &Fixture, host: &Path, content: &[u8]) {
        let context = create(f, host, false);
        f.host
            .write(&context, content, 0, false, false, &mut FileInfo::default())
            .expect("write");
        release(f, context, 0);
    }

    /// The size `GetFileInfo` reports through `context`.
    fn size_through(f: &Fixture, context: &FileContext) -> u64 {
        let mut info = FileInfo::default();
        f.host
            .get_file_info(context, &mut info)
            .unwrap_or_else(|e| panic!("GetFileInfo through the open: {e:?}"));
        info.file_size
    }

    /// An open keeps its object once another open takes the name with
    /// POSIX semantics, which WinFsp reports with `FspCleanupDelete` at the
    /// deleting open's own cleanup: the name goes there — before that open's
    /// `Close` — and the surviving open still queries, writes and times its
    /// object (`Local-Sandboxing-on-Windows.md` § 5.8). Until 2026-10-09 the
    /// name went at the deleting open's `Close`, and the surviving open's
    /// queries looked the name up and failed `STATUS_OBJECT_NAME_NOT_FOUND`.
    #[test]
    fn an_open_keeps_its_object_once_a_posix_delete_takes_its_name() {
        let f = fixture();
        let file = f.workspace.join("survivor.txt");
        made_with(&f, &file, b"SURVIVOR");
        let survivor = f.open(&file, FILE_READ_DATA | FILE_WRITE_DATA).expect("the surviving open");
        let marker = f.open(&file, DELETE_ACCESS).expect("the deleting open");
        f.host
            .set_delete(&marker, &f.branch_name(&file), true)
            .expect("the disposition");
        f.host.cleanup(
            &marker,
            Some(&f.branch_name(&file)),
            FspCleanupFlags::FspCleanupDelete as u32,
        );
        assert!(
            matches!(f.open(&file, FILE_READ_DATA), Err(FspError::NTSTATUS(s)) if s == STATUS_OBJECT_NAME_NOT_FOUND),
            "the name is gone at the deleting open's cleanup"
        );
        assert_eq!(
            size_through(&f, &survivor),
            8,
            "the surviving open queries its object"
        );
        let mut info = FileInfo::default();
        f.host
            .write(&survivor, b"+w", 8, false, false, &mut info)
            .expect("the surviving open writes its object");
        assert_eq!(info.file_size, 10);
        f.host
            .set_basic_info(&survivor, 0, 0, 0, 132_539_328_000_000_000, 0, &mut info)
            .expect("the surviving open sets its object's times");
        assert_eq!(info.last_write_time, 132_539_328_000_000_000);
        f.host.close(marker);
        release(&f, survivor, 0);
        assert!(
            matches!(f.open(&file, FILE_READ_DATA), Err(FspError::NTSTATUS(s)) if s == STATUS_OBJECT_NAME_NOT_FOUND),
            "still gone once every open is closed"
        );
    }

    /// An open whose object another open renamed queries it at its new
    /// name; one whose object another file replaced queries its own object,
    /// not the replacement, and a rename through it is refused as NTFS
    /// refuses it, leaving the replacement its name. Until 2026-10-09 the
    /// first failed `STATUS_OBJECT_NAME_NOT_FOUND`, the second answered for
    /// the replacement and renamed it.
    #[test]
    fn an_open_follows_its_object_through_a_rename_or_a_replace() {
        let f = fixture();
        let moved = f.workspace.join("moved.txt");
        made_with(&f, &moved, b"MOVED");
        let follower = f.open(&moved, FILE_READ_DATA).expect("the open of the moved file");
        let mover = f.open(&moved, DELETE_ACCESS).expect("the renaming open");
        let elsewhere = f.workspace.join("elsewhere.txt");
        f.host
            .rename(
                &mover,
                &f.branch_name(&moved),
                &f.branch_name(&elsewhere),
                false,
            )
            .expect("rename");
        release(&f, mover, 0);
        assert_eq!(size_through(&f, &follower), 5, "queried at its new name");
        release(&f, follower, 0);

        let old = f.workspace.join("old.txt");
        let other = f.workspace.join("other.txt");
        made_with(&f, &old, b"OLD");
        made_with(&f, &other, b"REPLACEMENT");
        let survivor = f.open(&old, FILE_READ_DATA | DELETE_ACCESS).expect("the surviving open");
        let replacer = f.open(&other, DELETE_ACCESS).expect("the replacing open");
        f.host
            .rename(
                &replacer,
                &f.branch_name(&other),
                &f.branch_name(&old),
                true,
            )
            .expect("replace");
        release(&f, replacer, 0);
        assert_eq!(size_through(&f, &survivor), 3, "the open's own object");
        let renamed = f.workspace.join("renamed.txt");
        assert!(
            matches!(
                f.host.rename(&survivor, &f.branch_name(&old), &f.branch_name(&renamed), false),
                Err(FspError::NTSTATUS(s)) if s == STATUS_DELETE_PENDING
            ),
            "a rename through an open whose object has no name is refused"
        );
        let replacement = f.open(&old, FILE_READ_DATA).expect("the replacement keeps the name");
        assert_eq!(size_through(&f, &replacement), 11);
        release(&f, replacement, 0);
        release(&f, survivor, 0);
    }
}

#[cfg(all(test, target_os = "windows"))]
mod handle_query_tests {
    //! [`handle_query::HANDLE_QUERY_IOCTL`]: a query of a stat class the
    //! WinFsp driver does not implement, asked through a program's open, is
    //! answered for the object that open holds from the adapter's host handle
    //! on it — whatever has become of its name — and refused as a query
    //! through the volume would be (`Local-Sandboxing-on-Windows.md` § 1.2,
    //! "The same classes on a handle"). Until 2026-10-13 nothing answered a
    //! handle whose object had lost its name: the interpose shim asked the
    //! daemon by the name, which names nothing then, or another object.
    use super::overwrite_tests::{Fixture, fixture};
    use super::*;

    const FILE_READ_ATTRIBUTES_ACCESS: FILE_ACCESS_RIGHTS = 0x0080;
    const FILE_READ_EA_ACCESS: FILE_ACCESS_RIGHTS = 0x0008;
    const STAT: u32 = handle_query::FILE_STAT_INFORMATION;
    const STAT_SIZE: usize = 72;

    /// The device control on `context`: the reply, or the status.
    fn ask(f: &Fixture, context: &FileContext, input: &[u8], size: usize) -> Result<Vec<u8>, i32> {
        let mut out = vec![0u8; size];
        match f.host.control(context, handle_query::HANDLE_QUERY_IOCTL, input, &mut out) {
            Ok(returned) => Ok(out[..returned as usize].to_vec()),
            Err(FspError::NTSTATUS(status)) => Err(status),
            Err(other) => panic!("not an NTSTATUS: {other:?}"),
        }
    }

    fn stat(f: &Fixture, context: &FileContext) -> Result<Vec<u8>, i32> {
        ask(f, context, &handle_query::request(STAT), STAT_SIZE)
    }

    /// What the host answers for `path` by name.
    fn by_name(path: &Path) -> Vec<u8> {
        win_host_object::query_by_name(path, STAT, STAT_SIZE).expect("query by name")
    }

    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
    }

    fn links(b: &[u8]) -> u32 {
        u32::from_le_bytes(b[64..68].try_into().expect("4 bytes"))
    }

    /// A carve-out file's open answers as the host does for the object, by
    /// name while it has its name, and after a delete with POSIX semantics
    /// took the name: the same object, with no link left.
    #[test]
    fn a_carveout_open_answers_for_its_object_after_its_name_is_deleted() {
        let f = fixture();
        let path = f.carveout.join("f.txt");
        let open = f.open(&path, FILE_READ_ATTRIBUTES_ACCESS).expect("open");
        let named = stat(&f, &open).expect("query");
        assert_eq!(named, by_name(&path), "the host's answer");
        assert_eq!(links(&named), 1);
        // `DeleteFileW` (which `remove_file` is) takes the name with POSIX
        // semantics; the adapter's handle shares delete, so it goes now.
        std::fs::remove_file(&path).expect("delete on the host");
        assert!(win_host_object::query_by_name(&path, STAT, STAT_SIZE).is_err());
        let nameless = stat(&f, &open).expect("query once the name is gone");
        assert_eq!(u64_at(&nameless, 0), u64_at(&named, 0), "the same object");
        assert_eq!(u64_at(&nameless, 48), u64_at(&named, 48), "its data");
        assert_eq!(links(&nameless), 0, "no link left, as on the host");
        f.host.close(open);
    }

    /// A read-only file's and directory's open answers for its object after
    /// the host renamed it and made another object at the name — not for the
    /// other object — and `GetFileInfo` through it reports that object too.
    #[test]
    fn a_read_only_open_answers_for_its_object_after_a_rename_on_the_host() {
        let f = fixture();
        let dir = f.outside.join("d");
        std::fs::create_dir(&dir).expect("a read-only directory");
        for (path, is_dir) in [(f.outside.join("f.txt"), false), (dir, true)] {
            let open = f.open(&path, FILE_READ_ATTRIBUTES_ACCESS).expect("open");
            let named = stat(&f, &open).expect("query");
            assert_eq!(named, by_name(&path), "{}", path.display());
            let mut moved = path.clone().into_os_string();
            moved.push(".moved");
            std::fs::rename(&path, &moved).expect("rename on the host");
            if is_dir {
                std::fs::create_dir(&path).expect("another object at the name");
            } else {
                std::fs::write(&path, b"ANOTHER OBJECT").expect("another object at the name");
            }
            // Every field the object's; only its change time may move (ReFS
            // moves it at a rename).
            let after = stat(&f, &open).expect("query");
            assert_eq!(after[..32], named[..32], "the open's own object");
            assert_eq!(after[40..], named[40..], "the open's own object");
            assert_ne!(u64_at(&by_name(&path), 0), u64_at(&named, 0));
            let mut info = FileInfo::default();
            f.host.get_file_info(&open, &mut info).expect("GetFileInfo");
            assert_eq!(
                info.index_number,
                u64_at(&named, 0),
                "GetFileInfo: the open's object"
            );
            f.host.close(open);
        }
    }

    /// A directory's open — a carve-out's, a read-only one's — answers
    /// `FileStatLxInformation` when it was granted `FILE_READ_EA`, as the
    /// host's handle does: the adapter's own handle on a directory may read
    /// what the class reads.
    #[test]
    fn a_directory_open_answers_the_class_that_reads_extended_attributes() {
        let f = fixture();
        let lx = handle_query::request(handle_query::FILE_STAT_LX_INFORMATION);
        for dir in [f.carveout.join("cd"), f.outside.join("rd")] {
            std::fs::create_dir(&dir).expect("a directory");
            let open = f
                .open(&dir, FILE_READ_ATTRIBUTES_ACCESS | FILE_READ_EA_ACCESS)
                .expect("open for FILE_READ_EA");
            let reply = ask(&f, &open, &lx, 96).expect("FileStatLxInformation");
            let host =
                win_host_object::query_by_name(&dir, handle_query::FILE_STAT_LX_INFORMATION, 96)
                    .expect("by name");
            assert_eq!(u64_at(&reply, 0), u64_at(&host, 0), "{}", dir.display());
            f.host.close(open);
        }
    }

    /// Refused as the volume's own query would be: `FileStatLxInformation`
    /// through an open without `FILE_READ_EA`; a class not answered this way
    /// and a request of another shape; and where the adapter holds no host
    /// handle — an object of the branch — the request is not one it takes.
    #[test]
    fn a_query_is_refused_as_the_volume_would_refuse_it() {
        let f = fixture();
        let path = f.carveout.join("f.txt");
        let lx = handle_query::request(handle_query::FILE_STAT_LX_INFORMATION);
        let plain = f.open(&path, FILE_READ_ATTRIBUTES_ACCESS).expect("open");
        assert_eq!(ask(&f, &plain, &lx, 96), Err(STATUS_ACCESS_DENIED));
        let with_ea = f
            .open(&path, FILE_READ_ATTRIBUTES_ACCESS | FILE_READ_EA_ACCESS)
            .expect("open for FILE_READ_EA");
        assert_eq!(ask(&f, &with_ea, &lx, 96).map(|r| r.len()), Ok(96));
        // FileIdInformation, FileBasicInformation: the volume's own.
        for class in [59u32, 4] {
            assert_eq!(
                ask(&f, &plain, &handle_query::request(class), 64),
                Err(STATUS_INVALID_PARAMETER),
                "class {class}"
            );
        }
        assert_eq!(
            ask(&f, &plain, &[68, 0], STAT_SIZE),
            Err(STATUS_INVALID_PARAMETER)
        );
        f.host.close(plain);
        f.host.close(with_ea);

        let workspace =
            f.open(&f.workspace.join("w.txt"), FILE_READ_ATTRIBUTES_ACCESS).expect("open");
        assert_eq!(stat(&f, &workspace), Err(STATUS_INVALID_DEVICE_REQUEST));
        f.host.close(workspace);
    }
}
