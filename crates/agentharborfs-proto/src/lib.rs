// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS Protocol — Control plane types and validation
//!
//! This crate defines the SSZ schemas and request/response types
//! for the AgentHarborFS control plane, used by CLI tools and adapters.

pub mod fuse_preflight;
pub mod messages;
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

// Re-export key types
pub use messages::{
    BackstoreStatus,
    BranchBindRequest,
    BranchBindResponse,
    BranchCreateRequest,
    BranchCreateResponse,
    BranchDeleteRequest,
    BranchDeleteResponse,
    BranchInfo,
    BranchListResponse,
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
    PassedHandleIdentity,
    ProcessInfo,
    Request,
    Response,
    SnapshotCreateRequest,
    SnapshotCreateResponse,
    SnapshotExportReleaseRequest,
    SnapshotExportReleaseResponse,
    SnapshotExportRequest,
    SnapshotExportResponse,
    SnapshotInfo,
    SnapshotInfoRequest,
    SnapshotInfoResponse,
    SnapshotListRequest,
    SnapshotListResponse,
};
pub use validation::*;
