// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS Protocol — Control plane types and validation
//!
//! This crate defines the SSZ schemas and request/response types
//! for the AgentHarborFS control plane, used by CLI tools and adapters.

pub mod dot_entries;
pub mod framing;
pub mod fuse_preflight;
pub mod handle_query;
pub mod host_identity;
pub mod messages;
pub mod open_handles;
pub mod reparse;
pub mod validation;
pub mod volume_features;

/// Wire errno that carries a **`FORWARDING_UNAVAILABLE`** decline from
/// `fd_open` back to the interpose shim.
///
/// Specified by `specs/AgentHarborFS/AgentHarborFS-Core.md`
/// § "Interpose / FD forwarding control-plane" as the last rung of the
/// copy-up ladder (clone → bounded copy → decline) and by
/// `specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`:34 as
/// the decline-and-fall-back-to-KBP handshake.
///
/// It lives in the protocol crate because it is a **contract between two
/// processes**: `agentharborfs-daemon` emits it, the shim recognises it.
/// A per-crate copy of the number is exactly how the two ends drift.
///
/// ## Why this value
///
/// The interpose control plane uses POSIX errno numbers on all platforms
/// (the daemon's `posix_errno` module hard-codes the POSIX values on
/// Windows for this reason). The decline needs a number **no other**
/// `FsError` arm claims, because the shim's whole decision — "fall back
/// to the mount for this file" versus "fail the call" — keys on it, and
/// misreading an unrelated error as a decline would silently route an
/// open through a different path.
///
/// `ENOTSUP`/`EOPNOTSUPP` (95) is the obvious semantic fit but is
/// **already taken**: `agentharborfs-daemon`'s `fs_error_to_errno` maps
/// `FsError::Unsupported` to 95. So this uses `EREMOTE` (66, "object is
/// remote"), which is unclaimed and reads correctly for what is being
/// said: *this file is reachable, but through the mounted volume rather
/// than through a forwarded handle.*
///
/// `agentharborfs-daemon`'s `forwarding_unavailable_errno_is_unique`
/// test pins the uniqueness so a future `FsError` arm cannot quietly
/// collide with it.
///
/// ## Why it is not `EIO`
///
/// A decline is a negotiation outcome, not a failure. Reporting it as
/// `EIO` (which is what `FsError::Unsupported` maps to in the Windows
/// `fd_open` translation table) turns a recoverable per-file fallback
/// into a hard application error — that was the shipped Windows
/// behaviour for any first open of a file over
/// `interpose.max_copy_bytes`, and it is why
/// `AgentHarborFS-Core-Testing.md` T8 could not be implemented there.
pub const FORWARDING_UNAVAILABLE_ERRNO: u32 = 66;

/// Wire errno for a path that names nothing because a component **before
/// the last** is missing or is not a directory — what Windows reports as
/// `ERROR_PATH_NOT_FOUND` (3) / `STATUS_OBJECT_PATH_NOT_FOUND`, as opposed
/// to a missing last component, `ERROR_FILE_NOT_FOUND` (2) /
/// `STATUS_OBJECT_NAME_NOT_FOUND`
/// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>,
/// "Return value").
///
/// POSIX has no such errno — `ENOENT` covers both, `ENOTDIR` a file on the
/// way — so the Windows interpose daemon sends this in its place when
/// `FsCore::missing_component` says the lookup stopped before the last
/// component, and the Windows shim reports it as the host would
/// (`Local-Sandboxing-on-Windows.md` § 1.2). Programs branch on the
/// difference: `mkdir -p` creates the parents on `ERROR_PATH_NOT_FOUND`,
/// build scripts tell "no such directory" from "no such file".
///
/// ## Why this value
///
/// It must not be an errno the daemon sends for anything else, and no
/// POSIX errno means "path, not name". `ENOENT` (2) with bit 16 set reads
/// as what it is — a refined `ENOENT` — and lies outside every platform's
/// errno range, so it cannot collide with a real one. Only the Windows
/// daemon emits it; the Unix daemons keep POSIX's answer.
/// `agentharborfs-daemon`'s `wire_errnos_are_unique` test pins the
/// uniqueness.
pub const PATH_NOT_FOUND_ERRNO: u32 = 0x0001_0002;

/// Wire errno for a path that names an object with a delete pending — a
/// file or directory whose delete disposition is set, held open until its
/// last handle is closed: Windows fails every open of it, a query of its
/// attributes and every name operation that would open it with
/// `STATUS_DELETE_PENDING`, which Win32 reports as `ERROR_ACCESS_DENIED`
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>;
/// `Local-Sandboxing-on-Windows.md` § 5.8 "A delete pending").
///
/// POSIX has no such state — an unlinked file loses its name at once — so
/// the Windows interpose daemon sends this when a request names an object
/// a shared open holds with a delete disposition set, and the Windows shim
/// reports `STATUS_DELETE_PENDING` from the NT API and
/// `ERROR_ACCESS_DENIED` from Win32, as the host does.
///
/// ## Why this value
///
/// As [`PATH_NOT_FOUND_ERRNO`]: a refined `EACCES` (13) with bit 16 set,
/// outside every platform's errno range, so it collides with no errno the
/// daemon sends for anything else (`agentharborfs-daemon`'s
/// `path_not_found_errno_is_unique` pins it). Only the Windows daemon
/// emits it.
pub const DELETE_PENDING_ERRNO: u32 = 0x0001_000D;

// Re-export key types
pub use messages::{
    BackstoreStatus,
    BranchBindRequest,
    BranchBindResponse,
    BranchCreateRequest,
    BranchCreateResponse,
    BranchDeleteRequest,
    BranchDeleteResponse,
    BranchEndpointRequest,
    BranchEndpointResponse,
    BranchGenesisInfo,
    BranchInfo,
    BranchListResponse,
    BranchListWithGenesisResponse,
    BranchUnbindRequest,
    BranchUnbindResponse,
    CloseSessionRequest,
    CloseSessionResponse,
    CrossProcessHandleEntry,
    CrossProcessHandleListResponse,
    DaemonStateBackstoreRequest,
    // Daemon state types
    DaemonStateQuery,
    DaemonStateRequest,
    DaemonStateResponse,
    DaemonStateResponseWrapper,
    EmptyQuery,
    ErrorResponse,
    FileKind,
    FilesystemEntry,
    FilesystemQuery,
    FilesystemState,
    FsAttrsResponse,
    FsCloseRequest,
    FsCreateRequest,
    FsDataResponse,
    FsDirEntry,
    FsEntriesResponse,
    FsErrorResponse,
    FsGetAttrRequest,
    FsHandleResponse,
    FsMkdirRequest,
    FsOkResponse,
    FsOpenRequest,
    FsReadDirRequest,
    FsReadRequest,
    // Filesystem operation types
    FsRequest,
    FsResponse,
    FsStats,
    FsUnlinkRequest,
    FsWriteRequest,
    FsWrittenResponse,
    HostIdentityResponse,
    LIST_WITH_GENESIS_VERSION,
    OpenedObject,
    PassedHandleIdentity,
    PassedHandleShare,
    ProcessInfo,
    Request,
    Response,
    SnapshotCreateRequest,
    SnapshotCreateResponse,
    SnapshotDeleteRequest,
    SnapshotDeleteResponse,
    SnapshotExportReleaseRequest,
    SnapshotExportReleaseResponse,
    SnapshotExportRequest,
    SnapshotExportResponse,
    SnapshotGenesisInfo,
    SnapshotInfo,
    SnapshotInfoRequest,
    SnapshotInfoResponse,
    SnapshotListRequest,
    SnapshotListResponse,
    SnapshotListWithGenesisResponse,
};
pub use open_handles::{
    HANDLES_LIST_MAX_PREFIX_BYTES, HANDLES_LIST_REPLY_BUDGET, HandlesCountResponse,
    HandlesListRequest, HandlesListResponse, OpenFileHandleEntry,
};
pub use validation::*;
