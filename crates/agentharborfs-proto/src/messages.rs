// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Control plane message types for AgentHarborFS

// Note: Using u32 for serialization instead of c_int to work with SSZ
use ssz_derive::{Decode, Encode};

/// The `version` of a `branch.list` / `snapshot.list` request that asks for
/// the genesis facts (WA3b D1). Every other request, and these two at
/// version `1`, keep their version-1 replies
/// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Versioning).
pub const LIST_WITH_GENESIS_VERSION: &[u8] = b"2";

// SSZ Union-based request/response types for type-safe communication
// Using Vec<u8> for strings as SSZ supports variable-length byte vectors

/// Request union - each variant contains version and operation-specific data
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Request {
    SnapshotCreate((Vec<u8>, SnapshotCreateRequest)), // (version, request)
    SnapshotList(Vec<u8>),                            // version
    SnapshotExport((Vec<u8>, SnapshotExportRequest)), // (version, request)
    SnapshotExportRelease((Vec<u8>, SnapshotExportReleaseRequest)), // (version, request)
    BranchCreate((Vec<u8>, BranchCreateRequest)),     // (version, request)
    BranchList(Vec<u8>),                              // version
    BranchBind((Vec<u8>, BranchBindRequest)),         // (version, request) - Interpose mode only
    BranchUnbind((Vec<u8>, BranchUnbindRequest)),     // (version, request)
    BranchDelete((Vec<u8>, BranchDeleteRequest)),     // (version, request)
    FdOpen((Vec<u8>, FdOpenRequest)),                 // (version, request)
    FdDup((Vec<u8>, FdDupRequest)),                   // (version, request)
    DirOpen((Vec<u8>, DirOpenRequest)),               // (version, request)
    DirRead((Vec<u8>, DirReadRequest)),               // (version, request)
    DirClose((Vec<u8>, DirCloseRequest)),             // (version, request)
    Readlink((Vec<u8>, ReadlinkRequest)),             // (version, request)
    Stat((Vec<u8>, StatRequest)),                     // (version, request)
    Lstat((Vec<u8>, LstatRequest)),                   // (version, request)
    Fstat((Vec<u8>, FstatRequest)),                   // (version, request)
    Fstatat((Vec<u8>, FstatatRequest)),               // (version, request)
    Chmod((Vec<u8>, ChmodRequest)),                   // (version, request)
    Fchmod((Vec<u8>, FchmodRequest)),                 // (version, request)
    Fchmodat((Vec<u8>, FchmodatRequest)),             // (version, request)
    Chown((Vec<u8>, ChownRequest)),                   // (version, request)
    Lchown((Vec<u8>, LchownRequest)),                 // (version, request)
    Fchown((Vec<u8>, FchownRequest)),                 // (version, request)
    Fchownat((Vec<u8>, FchownatRequest)),             // (version, request)
    Utimes((Vec<u8>, UtimesRequest)),                 // (version, request)
    Futimes((Vec<u8>, FutimesRequest)),               // (version, request)
    Utimensat((Vec<u8>, UtimensatRequest)),           // (version, request)
    Futimens((Vec<u8>, FutimensRequest)),             // (version, request)
    Truncate((Vec<u8>, TruncateRequest)),             // (version, request)
    Ftruncate((Vec<u8>, FtruncateRequest)),           // (version, request)
    Statfs((Vec<u8>, StatfsRequest)),                 // (version, request)
    Fstatfs((Vec<u8>, FstatfsRequest)),               // (version, request)
    Rename((Vec<u8>, RenameRequest)),                 // (version, request)
    Renameat((Vec<u8>, RenameatRequest)),             // (version, request)
    RenameatxNp((Vec<u8>, RenameatxNpRequest)),       // (version, request)
    Link((Vec<u8>, LinkRequest)),                     // (version, request)
    Linkat((Vec<u8>, LinkatRequest)),                 // (version, request)
    Symlink((Vec<u8>, SymlinkRequest)),               // (version, request)
    Symlinkat((Vec<u8>, SymlinkatRequest)),           // (version, request)
    Unlink((Vec<u8>, UnlinkRequest)),                 // (version, request)
    Unlinkat((Vec<u8>, UnlinkatRequest)),             // (version, request)
    Remove((Vec<u8>, RemoveRequest)),                 // (version, request)
    Mkdir((Vec<u8>, MkdirRequest)),                   // (version, request)
    Mkdirat((Vec<u8>, MkdiratRequest)),               // (version, request)
    Getxattr((Vec<u8>, GetxattrRequest)),             // (version, request)
    Lgetxattr((Vec<u8>, LgetxattrRequest)),           // (version, request)
    Fgetxattr((Vec<u8>, FgetxattrRequest)),           // (version, request)
    Setxattr((Vec<u8>, SetxattrRequest)),             // (version, request)
    Lsetxattr((Vec<u8>, LsetxattrRequest)),           // (version, request)
    Fsetxattr((Vec<u8>, FsetxattrRequest)),           // (version, request)
    Listxattr((Vec<u8>, ListxattrRequest)),           // (version, request)
    Llistxattr((Vec<u8>, LlistxattrRequest)),         // (version, request)
    Flistxattr((Vec<u8>, FlistxattrRequest)),         // (version, request)
    Removexattr((Vec<u8>, RemovexattrRequest)),       // (version, request)
    Lremovexattr((Vec<u8>, LremovexattrRequest)),     // (version, request)
    Fremovexattr((Vec<u8>, FremovexattrRequest)),     // (version, request)
    AclGetFile((Vec<u8>, AclGetFileRequest)),         // (version, request)
    AclSetFile((Vec<u8>, AclSetFileRequest)),         // (version, request)
    AclGetFd((Vec<u8>, AclGetFdRequest)),             // (version, request)
    AclSetFd((Vec<u8>, AclSetFdRequest)),             // (version, request)
    AclDeleteDefFile((Vec<u8>, AclDeleteDefFileRequest)), // (version, request)
    Chflags((Vec<u8>, ChflagsRequest)),               // (version, request)
    Lchflags((Vec<u8>, LchflagsRequest)),             // (version, request)
    Fchflags((Vec<u8>, FchflagsRequest)),             // (version, request)
    Getattrlist((Vec<u8>, GetattrlistRequest)),       // (version, request)
    Setattrlist((Vec<u8>, SetattrlistRequest)),       // (version, request)
    Getattrlistbulk((Vec<u8>, GetattrlistbulkRequest)), // (version, request)
    Copyfile((Vec<u8>, CopyfileRequest)),             // (version, request)
    Fcopyfile((Vec<u8>, FcopyfileRequest)),           // (version, request)
    Clonefile((Vec<u8>, ClonefileRequest)),           // (version, request)
    Fclonefileat((Vec<u8>, FclonefileatRequest)),     // (version, request)
    PathOp((Vec<u8>, PathOpRequest)),                 // (version, request)
    InterposeSetGet((Vec<u8>, InterposeSetGetRequest)), // (version, request)
    DirfdOpenDir((Vec<u8>, DirfdOpenDirRequest)),     // (version, request) - register directory fd
    DirfdCloseFd((Vec<u8>, DirfdCloseFdRequest)),     // (version, request) - close fd mapping
    DirfdDupFd((Vec<u8>, DirfdDupFdRequest)),         // (version, request) - duplicate fd mapping
    DirfdSetCwd((Vec<u8>, DirfdSetCwdRequest)), // (version, request) - set current working directory
    DirfdResolvePath((Vec<u8>, DirfdResolvePathRequest)), // (version, request) - resolve dirfd to path
    FSEventsTranslatePaths((Vec<u8>, FSEventsTranslatePathsRequest)), // (version, request) - translate overlay paths to backstore
    WatchRegisterKqueue((Vec<u8>, WatchRegisterKqueueRequest)), // (version, request) - register kqueue watch
    WatchRegisterFSEvents((Vec<u8>, WatchRegisterFSEventsRequest)), // (version, request) - register FSEvents watch
    WatchRegisterFSEventsPort((Vec<u8>, WatchRegisterFSEventsPortRequest)), // (version, request) - register FSEvents CFMessagePort
    WatchUnregister((Vec<u8>, WatchUnregisterRequest)), // (version, request) - unregister watch
    WatchUnregisterFd((Vec<u8>, WatchUnregisterFdRequest)), // (version, request) - unregister watch by fd
    WatchUnregisterKqueue((Vec<u8>, WatchUnregisterKqueueRequest)), // (version, request) - unregister kqueue and all its watches
    WatchDoorbell((Vec<u8>, WatchDoorbellRequest)), // (version, request) - doorbell setup for kqueue
    UpdateDoorbellIdent((Vec<u8>, UpdateDoorbellIdentRequest)), // (version, request) - doorbell ident collision update
    QueryDoorbellIdent((Vec<u8>, QueryDoorbellIdentRequest)), // (version, request) - query current doorbell ident
    FsEventBroadcast((Vec<u8>, FsEventBroadcastRequest)), // (version, request) - FsCore event broadcast
    WatchDrainEvents((Vec<u8>, WatchDrainEventsRequest)), // (version, request) - drain pending events for kqueue
    DaemonStateProcesses(DaemonStateProcessesRequest),    // version - for testing
    DaemonStateStats(DaemonStateStatsRequest),            // version - for testing
    DaemonStateFilesystem(DaemonStateFilesystemRequest),  // dummy data - for testing
    DaemonStateBackstore(DaemonStateBackstoreRequest),    // version - for testing
    Rmdir((Vec<u8>, RmdirRequest)),                       // (version, request)
    Mkfifo((Vec<u8>, MkfifoRequest)),                     // (version, request)
    Mkfifoat((Vec<u8>, MkfifoatRequest)),                 // (version, request)
    /// Windows cross-process `DuplicateHandle` announcement (M3.10).
    ///
    /// Sent by process A immediately after a successful cross-process
    /// `DuplicateHandle` call that targets a DIFFERENT process B.
    /// The daemon records `(target_pid, target_handle) → fd_id` so
    /// process B's shim — which never saw the open call and therefore
    /// has no local HandleMap entry — can resolve the unknown HANDLE
    /// via `ResolveUnknownHandle` when it encounters it in a delete-on-
    /// close-relevant hook (CloseHandle / NtClose / Set...DispositionInfo).
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    AnnounceCrossProcessHandle((Vec<u8>, AnnounceCrossProcessHandleRequest)),
    /// Resolution query for an unknown HANDLE (M3.10).  Sent by the
    /// shim's close-site / set-disposition hooks when they encounter
    /// a HANDLE that is not in the local HandleMap.  The daemon
    /// looks up `(client_pid, handle)` (where client_pid is the
    /// kernel-attested PID from `GetNamedPipeClientProcessId`) in its
    /// `cross_proc_handles` map and answers with either
    /// `Response::CrossProcessHandleMetadata` (HIT) or
    /// `Response::UnknownHandle` (MISS — caller passes through).
    ResolveUnknownHandle((Vec<u8>, ResolveUnknownHandleRequest)),
    /// Bulk list query for the requesting process's tracked
    /// cross-process HANDLEs (Fix-2, 2026-05-27).  Sent by the
    /// shim at init time, immediately after the daemon handshake
    /// completes.  Returns every `(handle, fd_id, original_path,
    /// kind)` tuple currently registered for the caller's PID
    /// (kernel-attested via `GetNamedPipeClientProcessId`).  The
    /// shim uses the response to (a) pre-populate its local
    /// HandleMap with entries inherited from any earlier
    /// cross-process duplication, and (b) decide whether the
    /// per-close `ResolveUnknownHandle` round-trip is required at
    /// all — if the list is empty, the shim sets a process-wide
    /// `KNOWN_CROSS_PROCESS_HANDLES_EXIST` flag to `false` and
    /// skips the round-trip on every unknown HANDLE close,
    /// eliminating the hundreds-per-process daemon hops that
    /// previously fired for non-workspace HANDLEs (console,
    /// sockets, sync objects, system DLL handles).
    ///
    /// Added at the END of the union so existing variant selectors
    /// are byte-stable.  Empty payload (no fields) — the caller PID
    /// comes from the kernel-attested pipe.
    ListCrossProcessHandlesForPid(Vec<u8>),
    /// Close-session RPC (Milestone 1 — Stage-A close-session,
    /// 2026-06-01).  Sent by the sandbox launcher (typically the
    /// `ah-fs-snapshots` `AgentHarborFsProvider::cleanup` path for an
    /// interpose session) to tell the daemon "this session is done
    /// — drop its branch and any per-session resources" BEFORE the
    /// launcher unmounts the workspace.
    ///
    /// Wire format: `(Vec<u8> version, CloseSessionRequest)`.  The
    /// `cleanup_token` field of `CloseSessionRequest` is the daemon-
    /// recognized opaque session identifier returned by branch
    /// creation. The daemon uses it to drop the per-session branch
    /// via `FsCore::branch_delete(.., true)`.
    ///
    /// Idempotency: the handler returns success whether or not the
    /// daemon has any state for the provided token.  This makes the
    /// teardown survive daemon restarts and partial-failure retries
    /// from the launcher side.
    ///
    /// Lifecycle hook for Milestone 2 (`MetadataOnlyFd` + cached
    /// passthrough fds): the daemon-side handler factors per-session
    /// cleanup through a method on the daemon state struct that
    /// walks every node owned by the session's branch and processes
    /// it through a per-node hook.  Stage A's hook is a no-op; M2
    /// will plug cached-fd eviction into it so workspace teardown
    /// no longer EBUSYs on cached `MetadataOnlyFd` handles.
    ///
    /// Added at the END of the union so existing variant selectors
    /// are byte-stable across already-deployed daemons + shims.
    CloseSession((Vec<u8>, CloseSessionRequest)),
    /// Snapshot byte-cost query (Milestone 3 — AgentHarborFS-FUSE
    /// per-snapshot byte counter, 2026-06-01).  Returns the
    /// disk-cost figures the bench renderer uses to attribute
    /// per-snapshot storage cost per backend.
    ///
    /// Wire format: `(Vec<u8> version, SnapshotInfoRequest)`.
    /// The `id` field of `SnapshotInfoRequest` is the target
    /// snapshot's `SnapshotId` encoded as its 32-character hex
    /// representation (the same encoding `Request::SnapshotExport`
    /// uses for its `snapshot` field — see `SnapshotId::Display`/
    /// `FromStr` in `agentharborfs-core`).
    ///
    /// Response: `Response::SnapshotInfo(SnapshotInfoResponse {
    /// used_bytes, referenced_bytes })`.  See the response
    /// doc-comment for the precise definition of each counter
    /// (delta-vs-other-references vs total content reachable from
    /// the snapshot root).
    ///
    /// Interpose-mode AgentHarborFS sessions write content to the host
    /// fs outside the daemon's view, so snapshots taken in that
    /// mode are metadata-only — the ah-fs-snapshots layer reports
    /// `captures_content=false` for them WITHOUT calling this RPC.
    /// Only FUSE-backed sessions (whose content lives in the
    /// daemon's content store) call SnapshotInfo.
    ///
    /// Added at the END of the union so existing variant selectors
    /// are byte-stable across already-deployed daemons + shims.
    SnapshotInfo((Vec<u8>, SnapshotInfoRequest)),
    /// FD-less filesystem RPC carrier (SSH-Remote-Sessions M2,
    /// 2026-06-25).  Wraps the handle-based [`FsRequest`] union so the
    /// FD-less *remote* interpose path can travel over the same
    /// length-prefixed `Request`/`Response` framing the local interpose
    /// path already uses — SCM_RIGHTS fd-passing cannot cross an SSH
    /// stream-forward, so remote mode never uses `FdOpen`.
    ///
    /// Wire format: `(Vec<u8> version, FsRequest)`.  The daemon's
    /// interpose loop dispatches the inner verb against its `FsCore`
    /// and replies with [`Response::Fs`].  See
    /// `specs/SSH-Remote-Sessions.md` §4.4 / §5.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable across already-deployed daemons + shims.
    Fs((Vec<u8>, FsRequest)),
    /// Store a Windows link — a symbolic link, directory symbolic link or
    /// junction / mount point — as a link node in the session's branch
    /// (Windows-Sandbox-Transparency M2; `Local-Sandboxing-on-Windows.md`
    /// § 1.2).  Sent by the Windows shim for `CreateSymbolicLinkW` and for
    /// `FSCTL_SET_REPARSE_POINT` on a workspace handle, so the link is never
    /// materialised as a reparse point in the backstore.  See
    /// [`LinkCreateRequest`].
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    LinkCreate((Vec<u8>, LinkCreateRequest)),
    /// Describe the link node at a path without following it (what
    /// `FSCTL_GET_REPARSE_POINT` and the reparse-point attribute report).
    /// Replies [`Response::LinkQuery`], or `Response::Error` with `EINVAL`
    /// when the path exists but is not a link.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    LinkQuery((Vec<u8>, LinkQueryRequest)),
    /// Remove the reparse data of the link node at a path, which is not
    /// followed: the node stays behind as an empty directory (a directory
    /// symbolic link or junction) or an empty file (a file symbolic link) —
    /// what `FSCTL_DELETE_REPARSE_POINT` does on NTFS
    /// (Windows-Sandbox-Transparency M3).  Replies [`Response::LinkDelete`],
    /// or `Response::Error` with `EINVAL` when the path is not a link.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    LinkDelete((Vec<u8>, LinkDeleteRequest)),
    /// May the directory at a path be removed now? Answered by the same rule
    /// `Rmdir` applies (`FsCore::check_rmdir`), without removing anything:
    /// [`Response::RmdirCheck`] when it may, or `Response::Error` with the
    /// errno `Rmdir` would fail with (`ENOTEMPTY` for a directory that is not
    /// empty in the session's view).
    ///
    /// Sent by the Windows shim when a delete disposition is set on a
    /// workspace directory handle (`NtSetInformationFile` /
    /// `SetFileInformationByHandle` with `FileDispositionInformation{,Ex}`):
    /// NTFS refuses the disposition of a non-empty directory at that call
    /// (`STATUS_DIRECTORY_NOT_EMPTY`), while the removal itself runs only at
    /// the last close (`Request::Remove`), which cannot report a failure
    /// (`Local-Sandboxing-on-Windows.md` § 1.2).
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    RmdirCheck((Vec<u8>, RmdirCheckRequest)),
    /// A process closed its last handle of a workspace open other
    /// processes share (`Local-Sandboxing-on-Windows.md` § 5.8 "passed
    /// handles"): its hold on the open ends. When it was the open's last
    /// hold and a delete is pending on it, the daemon completes the delete
    /// (removes the path from the session), as NTFS deletes a file marked
    /// for deletion when its last handle anywhere is closed.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    ReleaseSharedOpen((Vec<u8>, ReleaseSharedOpenRequest)),
    /// A delete disposition was set or cancelled through a handle of a
    /// workspace open other processes share: the open's delete state, which
    /// every process holding it shares, follows.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    SetSharedDelete((Vec<u8>, SetSharedDeleteRequest)),
    /// A delete disposition was set through a handle of a workspace open no
    /// other process shares yet: the open becomes a shared open the calling
    /// process holds alone, so the daemon knows of its delete. Until its
    /// last handle is closed the object reads as delete-pending by name, to
    /// every process (`Local-Sandboxing-on-Windows.md` § 5.8 "A delete
    /// pending"), as NTFS fails every open of it with
    /// `STATUS_DELETE_PENDING`.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    ShareOpen((Vec<u8>, ShareOpenRequest)),
    /// A query of a workspace object **by name** — `NtQueryInformationByName`,
    /// under `GetFileInformationByName` and CPython ≥ 3.12's `os.stat`
    /// (`Local-Sandboxing-on-Windows.md` § 1.2): the object as a path query
    /// finds it, and the host's answer to the same query of the host object
    /// that holds its metadata ([`StatByNameResponse`]). Nothing is opened
    /// or copied up.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    StatByName((Vec<u8>, StatByNameRequest)),
    /// Which host process serves this mount: its process id and the
    /// instance nonce its launcher gave it ([`HostIdentityResponse`]).
    ///
    /// A launcher that starts a host for a mount point asks this before it
    /// reports the mount ready, because the presence of
    /// `<mount>\.agentharborfs\control` proves only that *some* host serves
    /// the mount point — another host that already owned the drive letter
    /// answers there just as well while the launcher's own host exits with
    /// `STATUS_OBJECT_NAME_COLLISION` (`crate::host_identity`). Payload: the
    /// version alone.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    HostIdentity(Vec<u8>),
    /// `branch.endpoint { branch } -> { path }`: open a **scoped endpoint**
    /// for `branch`, a socket on which every connection is bound to that
    /// branch's scope whatever process connects
    /// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Bound
    /// control channels). A launcher that binds a hosted (`enforced`)
    /// session asks for it over its own unbound connection and hands the
    /// path to the session as its only daemon endpoint. The endpoint lives
    /// as long as the branch. Asking again for the same branch answers the
    /// same path.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable.
    BranchEndpoint((Vec<u8>, BranchEndpointRequest)),
    /// `snapshot.delete { snapshot } -> { snapshot, bytes_reclaimed }`:
    /// delete a snapshot and reclaim what only it held
    /// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
    /// § Operations). Refused with `EBUSY` while a live branch was made from
    /// the snapshot; an orphan snapshot (its source branch deleted) is
    /// deleted the same way once its last dependent is gone. Deleting a
    /// snapshot the server does not hold succeeds and reclaims nothing.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable (§ Versioning): an older server answers it as an unknown
    /// request, never as another operation.
    SnapshotDelete((Vec<u8>, SnapshotDeleteRequest)),
    /// `handles.list { path_prefix }`: the server core's open file handles
    /// that lie under a path
    /// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
    /// § Operations; [`crate::open_handles`]). A daemon-scoped caller gets
    /// [`Response::HandlesList`], the detail; every other caller gets
    /// [`Response::HandlesCount`], counts only. A test uses it to check that
    /// every open of a file it made was closed.
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable (§ Versioning): an older server answers it as an unknown
    /// request.
    HandlesList((Vec<u8>, crate::open_handles::HandlesListRequest)),
}

/// Response union - operation-specific success responses or errors
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum Response {
    SnapshotCreate(SnapshotCreateResponse),
    SnapshotList(SnapshotListResponse),
    SnapshotExport(SnapshotExportResponse),
    SnapshotExportRelease(SnapshotExportReleaseResponse),
    BranchCreate(BranchCreateResponse),
    BranchList(BranchListResponse),
    BranchBind(BranchBindResponse), // Interpose mode only
    BranchUnbind(BranchUnbindResponse),
    BranchDelete(BranchDeleteResponse),
    FdOpen(FdOpenResponse),
    FdDup(FdDupResponse),
    DirOpen(DirOpenResponse),
    DirRead(DirReadResponse),
    DirClose(DirCloseResponse),
    Readlink(ReadlinkResponse),
    Stat(StatResponse),
    Lstat(LstatResponse),
    Fstat(FstatResponse),
    Fstatat(FstatatResponse),
    Chmod(ChmodResponse),
    Fchmod(FchmodResponse),
    Fchmodat(FchmodatResponse),
    Chown(ChownResponse),
    Lchown(LchownResponse),
    Fchown(FchownResponse),
    Fchownat(FchownatResponse),
    Utimes(UtimesResponse),
    Futimes(FutimesResponse),
    Utimensat(UtimensatResponse),
    Futimens(FutimensResponse),
    Truncate(TruncateResponse),
    Ftruncate(FtruncateResponse),
    Statfs(StatfsResponse),
    Fstatfs(FstatfsResponse),
    Rename(RenameResponse),
    Renameat(RenameatResponse),
    RenameatxNp(RenameatxNpResponse),
    Link(LinkResponse),
    Linkat(LinkatResponse),
    Symlink(SymlinkResponse),
    Symlinkat(SymlinkatResponse),
    Unlink(UnlinkResponse),
    Unlinkat(UnlinkatResponse),
    Remove(RemoveResponse),
    Mkdir(MkdirResponse),
    Mkdirat(MkdiratResponse),
    Getxattr(GetxattrResponse),
    Lgetxattr(LgetxattrResponse),
    Fgetxattr(FgetxattrResponse),
    Setxattr(SetxattrResponse),
    Lsetxattr(LsetxattrResponse),
    Fsetxattr(FsetxattrResponse),
    Listxattr(ListxattrResponse),
    Llistxattr(LlistxattrResponse),
    Flistxattr(FlistxattrResponse),
    Removexattr(RemovexattrResponse),
    Lremovexattr(LremovexattrResponse),
    Fremovexattr(FremovexattrResponse),
    AclGetFile(AclGetFileResponse),
    AclSetFile(AclSetFileResponse),
    AclGetFd(AclGetFdResponse),
    AclSetFd(AclSetFdResponse),
    AclDeleteDefFile(AclDeleteDefFileResponse),
    Chflags(ChflagsResponse),
    Lchflags(LchflagsResponse),
    Fchflags(FchflagsResponse),
    Getattrlist(GetattrlistResponse),
    Setattrlist(SetattrlistResponse),
    Getattrlistbulk(GetattrlistbulkResponse),
    Copyfile(CopyfileResponse),
    Fcopyfile(FcopyfileResponse),
    Clonefile(ClonefileResponse),
    Fclonefileat(FclonefileatResponse),
    PathOp(PathOpResponse),
    InterposeSetGet(InterposeSetGetResponse),
    DirfdOpenDir(DirfdOpenDirResponse),
    DirfdCloseFd(DirfdCloseFdResponse),
    DirfdDupFd(DirfdDupFdResponse),
    DirfdSetCwd(DirfdSetCwdResponse),
    DirfdResolvePath(DirfdResolvePathResponse),
    FSEventsTranslatePaths(FSEventsTranslatePathsResponse),
    WatchRegisterKqueue(WatchRegisterKqueueResponse),
    WatchRegisterFSEvents(WatchRegisterFSEventsResponse),
    WatchRegisterFSEventsPort(WatchRegisterFSEventsPortResponse),
    WatchUnregister(WatchUnregisterResponse),
    WatchUnregisterFd(WatchUnregisterFdResponse),
    WatchUnregisterKqueue(WatchUnregisterKqueueResponse),
    WatchDoorbell(WatchDoorbellResponse),
    UpdateDoorbellIdent(UpdateDoorbellIdentResponse),
    QueryDoorbellIdent(QueryDoorbellIdentResponse),
    FsEventBroadcast(FsEventBroadcastResponse),
    WatchDrainEvents(WatchDrainEventsResponse),
    DaemonState(DaemonStateResponseWrapper),
    Error(ErrorResponse),
    Rmdir(RmdirResponse),
    Mkfifo(MkfifoResponse),
    Mkfifoat(MkfifoatResponse),
    /// Windows-specific FD-open response carrying a duplicated NTFS HANDLE.
    ///
    /// Unlike the Unix flow — where `FdOpen` is paired with an out-of-band fd
    /// sent via `SCM_RIGHTS` — Windows cannot send a HANDLE out-of-band over a
    /// named pipe.  Instead the daemon uses `DuplicateHandle` to push the
    /// HANDLE into the requesting process's handle table; the in-band response
    /// carries the resulting raw HANDLE value (a 64-bit integer that the
    /// receiving process casts to `HANDLE` directly).  This variant is appended
    /// at the end of the `Response` union so existing variant discriminators
    /// are byte-identical to pre-M2 (Windows-Interpose-Parity) builds — the
    /// SSZ union encoding uses the leading byte as the selector, and new
    /// variants only consume previously-unused selector values.
    FdOpenWindows(FdOpenWindowsResponse),
    /// Windows cross-process HANDLE resolution HIT (M3.10).  Returned
    /// by the daemon in response to `Request::ResolveUnknownHandle`
    /// when the `(client_pid, handle)` tuple matches an entry in
    /// `cross_proc_handles`.  Carries the source fd_id, the original
    /// workspace path, and the HandleKind discriminator so the
    /// requesting shim can populate its local HandleMap and proceed
    /// with the same deferred-delete-on-close semantics it uses for
    /// locally-opened HANDLEs.
    ///
    /// Added at the END of the union so existing variant selectors
    /// are byte-stable for already-deployed Unix daemons + shims.
    CrossProcessHandleMetadata(CrossProcessHandleMetadataResponse),
    /// Windows cross-process HANDLE resolution MISS (M3.10).  Returned
    /// by the daemon in response to `Request::ResolveUnknownHandle`
    /// when the `(client_pid, handle)` tuple does NOT match any
    /// entry in `cross_proc_handles`.  The shim should treat the
    /// HANDLE as a non-workspace handle and pass through to the
    /// kernel without further bookkeeping.
    UnknownHandle(UnknownHandleResponse),
    /// Acknowledgement for [`Request::AnnounceCrossProcessHandle`]
    /// (M3.10).  Empty payload — the daemon-side bookkeeping is
    /// fire-and-forget from the source process's POV.  Errors are
    /// signaled via `Response::Error` as usual.
    AnnounceCrossProcessHandleAck(AnnounceCrossProcessHandleResponse),
    /// Reply to [`Request::ListCrossProcessHandlesForPid`] (Fix-2,
    /// 2026-05-27).  Carries the list of cross-process HANDLE
    /// entries currently registered for the requesting PID.  An
    /// empty list signals "no cross-process HANDLEs for this PID";
    /// the shim sets the per-process opt-in flag accordingly to
    /// skip the per-close daemon round-trip.
    ///
    /// Added at the END of the union so existing variant selectors
    /// are byte-stable.
    CrossProcessHandleList(CrossProcessHandleListResponse),
    /// Reply to [`Request::CloseSession`] (Milestone 1 — Stage-A
    /// close-session, 2026-06-01).  Carries the same `cleanup_token`
    /// the caller sent so a client that pipelines multiple
    /// close_session calls can correlate responses unambiguously.
    /// Idempotent success is signaled by an identical
    /// `Response::CloseSession(CloseSessionResponse { cleanup_token })`
    /// regardless of whether the daemon had any state for the
    /// token — see the request-side doc for details.
    ///
    /// Added at the END of the union so existing variant selectors
    /// are byte-stable.
    CloseSession(CloseSessionResponse),
    /// Reply to [`Request::SnapshotInfo`] (Milestone 3 — AgentHarborFS-FUSE
    /// per-snapshot byte counter, 2026-06-01).  Carries two
    /// counters:
    ///
    /// * `used_bytes`: bytes that would be reclaimed if this
    ///   snapshot were destroyed.  Computed by walking the
    ///   snapshot's node tree (every File node reachable from
    ///   `Snapshot::root_id`), summing `StreamState::size` for
    ///   `ContentId`s whose store-wide refcount across the union
    ///   of all branches and all snapshots is exactly 1 — i.e.,
    ///   this snapshot is the SOLE referrer.  A `ContentId` shared
    ///   with another snapshot or any live branch contributes
    ///   nothing to `used_bytes` because dropping THIS snapshot
    ///   wouldn't free its backing storage.
    ///
    /// * `referenced_bytes`: total content visible through the
    ///   snapshot's root node.  Sum of every `StreamState::size`
    ///   reachable from `Snapshot::root_id`, with no refcount
    ///   filtering.  Always >= `used_bytes`; the remainder is the
    ///   slice shared with parents/siblings.
    ///
    /// Added at the END of the union so existing variant selectors
    /// are byte-stable.
    SnapshotInfo(SnapshotInfoResponse),
    /// FD-less filesystem RPC reply (SSH-Remote-Sessions M2,
    /// 2026-06-25).  Wraps the handle-based [`FsResponse`] union and is
    /// returned by the daemon's interpose loop in answer to a
    /// [`Request::Fs`].  Carries either a handle id
    /// ([`FsResponse::Handle`]), read bytes ([`FsResponse::Data`]), a
    /// written count ([`FsResponse::Written`]), attributes, directory
    /// entries, an `Ok`, or a typed errno via [`FsResponse::Error`].
    ///
    /// Added at the END of the union so existing variant selectors are
    /// byte-stable across already-deployed daemons + shims.
    Fs(FsResponse),
    /// Reply to [`Request::LinkCreate`] (empty on success).
    LinkCreate(LinkCreateResponse),
    /// Reply to [`Request::LinkQuery`].
    LinkQuery(LinkQueryResponse),
    /// Reply to [`Request::LinkDelete`] (empty on success).
    LinkDelete(LinkDeleteResponse),
    /// Reply to [`Request::RmdirCheck`] when the directory may be removed
    /// (empty).
    RmdirCheck(RmdirCheckResponse),
    /// Reply to [`Request::ReleaseSharedOpen`].
    ReleaseSharedOpen(ReleaseSharedOpenResponse),
    /// Reply to [`Request::SetSharedDelete`].
    SetSharedDelete(SetSharedDeleteResponse),
    /// Reply to [`Request::ShareOpen`].
    ShareOpen(ShareOpenResponse),
    /// Reply to [`Request::StatByName`]. Behind an `Arc` (SSZ encodes it
    /// as the payload itself) so it does not grow every `Response`: it
    /// carries a whole `StatData` and the host's reply.
    StatByName(std::sync::Arc<StatByNameResponse>),
    /// Reply to [`Request::HostIdentity`].
    HostIdentity(HostIdentityResponse),
    /// Reply to [`Request::BranchEndpoint`].
    BranchEndpoint(BranchEndpointResponse),
    /// Reply to a version-2 [`Request::BranchList`]: the branches with
    /// their genesis parents. Appended, so older clients never receive it
    /// (they send version 1) and no selector of theirs changes.
    BranchListWithGenesis(BranchListWithGenesisResponse),
    /// Reply to a version-2 [`Request::SnapshotList`]: the snapshots with
    /// their source branch and orphan flag. Appended like the above.
    SnapshotListWithGenesis(SnapshotListWithGenesisResponse),
    /// Reply to [`Request::SnapshotDelete`]. Appended like the above.
    SnapshotDelete(SnapshotDeleteResponse),
    /// Reply to [`Request::HandlesList`] for a daemon-scoped caller: each
    /// handle's id, owner, modes and path. Appended like the above.
    HandlesList(crate::open_handles::HandlesListResponse),
    /// Reply to [`Request::HandlesList`] for any other caller: counts only,
    /// naming no file, handle or process. Appended like the above.
    HandlesCount(crate::open_handles::HandlesCountResponse),
}

/// Error response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ErrorResponse {
    pub error: Vec<u8>,
    pub code: Option<u32>,
}

/// Snapshot creation request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotCreateRequest {
    pub name: Option<Vec<u8>>,
    /// Optional branch ID to snapshot. When set, the snapshot captures the
    /// state of the specified branch instead of the caller's default branch.
    /// The value is the hex-encoded BranchId (e.g. "d4b8378500000000").
    pub branch_id: Option<Vec<u8>>,
}

/// Snapshot creation response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotCreateResponse {
    pub snapshot: SnapshotInfo,
}

/// Snapshot list request payload (empty)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotListRequest {}

/// Snapshot list response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotListResponse {
    pub snapshots: Vec<SnapshotInfo>,
}

/// Snapshot export request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotExportRequest {
    pub snapshot: Vec<u8>,
    /// Optional subtree path to export (empty = export entire snapshot).
    /// When specified, only the contents under this path are exported,
    /// with the export root being the specified path itself.
    pub export_path: Vec<u8>,
}

/// Snapshot export response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotExportResponse {
    pub path: Vec<u8>,
    pub cleanup_token: Vec<u8>,
}

/// Snapshot export release request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotExportReleaseRequest {
    pub cleanup_token: Vec<u8>,
}

/// Snapshot export release response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotExportReleaseResponse {
    pub cleanup_token: Vec<u8>,
}

/// Snapshot information
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotInfo {
    pub id: Vec<u8>,
    pub name: Option<Vec<u8>>,
}

/// Branch creation request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchCreateRequest {
    pub from: Vec<u8>,
    pub name: Option<Vec<u8>>,
    /// Workspace's drive-relative POSIX prefix, used by the AgentHarborFS
    /// WinFsp host to lay out this branch with the workspace files at
    /// the prefix path (e.g. `/ah/dev/agent-harbor/foo.txt` inside the
    /// branch).  The Windows sandbox needs the workspace exposed at its
    /// original drive-shaped path so the per-process device map can
    /// redirect the drive letter to the branch root and the child sees
    /// its CWD at the original host path.  `None` preserves the legacy
    /// "workspace at branch root" behavior (used by non-Windows hosts
    /// and by tests that don't go through the sandbox).  See
    /// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`.
    pub workspace_prefix: Option<Vec<u8>>,
    /// Optional per-branch path-policy payload, JSON-encoded.  When
    /// present, this is `serde_json::to_vec(&agentharborfs_core::PathPolicyConfig)`
    /// — the policy tree that classifies every path access against the
    /// six spec classes (workspace / overlay-backed cache / read-only
    /// passthrough / persistent carve-out / blacklisted / default-deny).
    /// `None` preserves the per-host policy (legacy behaviour for
    /// non-sandbox use); the sandbox CLI always supplies one.
    ///
    /// Why JSON-as-bytes: PathPolicyConfig lives in `agentharborfs-core` and
    /// keeping `agentharborfs-proto` free of an `agentharborfs-core` dependency
    /// preserves the layering.  The daemon and host both ship in lock-
    /// step with the proto, so wire-format brittleness is bounded.
    pub path_policy_json: Option<Vec<u8>>,
}

/// Branch creation response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchCreateResponse {
    pub branch: BranchInfo,
    /// Daemon-issued opaque cleanup token for the created branch session.
    ///
    /// Branch ids are listable, so they must not double as teardown
    /// capabilities.
    pub cleanup_token: Option<Vec<u8>>,
}

/// Branch information
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchInfo {
    pub id: Vec<u8>,
    pub name: Option<Vec<u8>>,
    pub parent: Vec<u8>,
}

/// Branch list response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchListResponse {
    pub branches: Vec<BranchInfo>,
}

/// A listed branch with its genesis facts: the reply to a version-2
/// `branch.list` ([`Request::branch_list_with_genesis`]).
///
/// [`BranchInfo`] keeps its version-1 layout: SSZ containers have no room
/// for an unknown field, so adding one to it would break every daemon/client
/// pair of different builds
/// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Versioning).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchGenesisInfo {
    pub id: Vec<u8>,
    pub name: Option<Vec<u8>>,
    pub parent: Vec<u8>,
    /// The branch's genesis parent, the branch its snapshot was taken of
    /// (16 hex characters), or empty for a root. It is recorded once and may
    /// name a branch that no longer exists
    /// (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`, `branch.list`
    /// "with `parent`").
    pub parent_branch: Vec<u8>,
}

impl BranchGenesisInfo {
    /// The version-1 [`BranchInfo`] of this branch, for a version-1 request.
    pub fn into_v1(self) -> BranchInfo {
        BranchInfo {
            id: self.id,
            name: self.name,
            parent: self.parent,
        }
    }
}

/// Version-2 branch list response payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchListWithGenesisResponse {
    pub branches: Vec<BranchGenesisInfo>,
}

/// A listed snapshot with its genesis facts: the reply to a version-2
/// `snapshot.list` ([`Request::snapshot_list_with_genesis`]).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotGenesisInfo {
    pub id: Vec<u8>,
    pub name: Option<Vec<u8>>,
    /// The branch the snapshot was taken of (16 hex characters), or empty
    /// for a snapshot of the lower layer.
    pub source_branch: Vec<u8>,
    /// The source branch was deleted: the snapshot is an orphan, kept for
    /// the branches made from it or until `snapshot.delete` removes it
    /// (`specs/AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md`,
    /// Branch Identification).
    pub orphaned: bool,
}

impl SnapshotGenesisInfo {
    /// The version-1 [`SnapshotInfo`] of this snapshot, for a version-1
    /// request.
    pub fn into_v1(self) -> SnapshotInfo {
        SnapshotInfo {
            id: self.id,
            name: self.name,
        }
    }
}

/// Version-2 snapshot list response payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotListWithGenesisResponse {
    pub snapshots: Vec<SnapshotGenesisInfo>,
}

/// Branch bind request payload - Interpose mode only
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchBindRequest {
    pub branch: Vec<u8>,
    pub pid: Option<u32>,
}

/// Branch bind response payload - Interpose mode only
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchBindResponse {
    pub branch: Vec<u8>,
    pub pid: u32,
}

/// Branch unbind request payload - unbind a process from its current branch
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchUnbindRequest {
    /// Process ID to unbind (None = current process)
    pub pid: Option<u32>,
}

/// Branch unbind response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchUnbindResponse {
    /// PID that was unbound
    pub pid: u32,
    /// Branch ID the process was previously bound to (empty if wasn't bound)
    pub previous_branch: Vec<u8>,
}

/// Branch delete request payload - delete a branch and reclaim its storage
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchDeleteRequest {
    /// Branch ID to delete
    pub branch: Vec<u8>,
    /// Force deletion even if processes are still bound to it
    pub force: bool,
}

/// Branch delete response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchDeleteResponse {
    /// Branch ID that was deleted
    pub branch: Vec<u8>,
    /// Number of bytes reclaimed
    pub bytes_reclaimed: u64,
}

/// `snapshot.delete` request payload: the snapshot to delete.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotDeleteRequest {
    /// Snapshot id, as `snapshot.create` and `snapshot.list` report it.
    pub snapshot: Vec<u8>,
}

/// `snapshot.delete` response payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotDeleteResponse {
    /// The snapshot id the request named.
    pub snapshot: Vec<u8>,
    /// Bytes of content reclaimed (0 for a snapshot the server did not hold,
    /// or whose content another snapshot or branch still references).
    pub bytes_reclaimed: u64,
}

/// Close-session request payload (Milestone 1 — Stage-A
/// close-session, 2026-06-01).
///
/// Sent by the sandbox launcher to drop a session's daemon-side
/// resources before the workspace is unmounted.  The
/// `cleanup_token` is the daemon-recognized opaque session
/// identifier returned by branch creation; the daemon maps it to the
/// session branch and drops that branch via
/// `FsCore::branch_delete(.., force = true)`.
///
/// The handler is idempotent: an unknown token (no current branch
/// matches the parsed id, or the bytes don't parse as a `BranchId`
/// at all) returns success.  This makes the teardown survive
/// daemon restarts and partial-failure retries from the launcher
/// side.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CloseSessionRequest {
    /// Daemon-recognized opaque session identifier.
    pub cleanup_token: Vec<u8>,
}

/// Close-session response payload (Milestone 1 — Stage-A
/// close-session, 2026-06-01).
///
/// Echoes back the `cleanup_token` so a client that pipelines
/// multiple close_session calls can correlate responses
/// unambiguously.  Returned regardless of whether the daemon had
/// any state for the token (idempotent success).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CloseSessionResponse {
    /// Echoed cleanup_token from the request.
    pub cleanup_token: Vec<u8>,
}

/// Snapshot byte-cost query payload (Milestone 3 — AgentHarborFS-FUSE
/// per-snapshot byte counter, 2026-06-01).
///
/// Sent by `ah-fs-snapshots::AgentHarborFsProvider::snapshot_usage` for
/// FUSE-backed sessions whose snapshots are content-bearing.  The
/// `id` is the target snapshot's `SnapshotId` encoded as its
/// 32-character hex form (see `SnapshotId::Display`/`FromStr` in
/// `agentharborfs-core`).
///
/// Interpose-mode sessions never issue this RPC — their snapshots
/// are metadata-only (content lives on the workspace lower_dir
/// outside the daemon's view), so the provider returns
/// `captures_content=false` without consulting the daemon.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotInfoRequest {
    /// Hex-encoded `SnapshotId` (32 ASCII characters) — the
    /// snapshot whose disk-cost figures the caller wants.
    pub id: Vec<u8>,
}

/// Snapshot byte-cost response payload (Milestone 3 — AgentHarborFS-FUSE
/// per-snapshot byte counter, 2026-06-01).
///
/// `used_bytes` is the unique-to-this-snapshot delta (what would
/// be reclaimed if this snapshot were destroyed).  `referenced_
/// bytes` is the total content reachable through the snapshot
/// root.  See the doc-comment on `Response::SnapshotInfo` for the
/// precise computation.
///
/// Both counters are reported in bytes.  An empty snapshot reports
/// `0/0`.  A snapshot whose content is entirely shared with a
/// parent (e.g., a freshly-taken snapshot before any branch
/// writes) reports `0` used + the parent's total referenced.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SnapshotInfoResponse {
    /// Bytes uniquely held by the snapshot — what would actually
    /// be freed on destroy.  Computed from the content store's
    /// per-`ContentId` reference count across the union of all
    /// branches and all snapshots.
    pub used_bytes: u64,
    /// Total content bytes reachable from the snapshot's root.
    /// Always `>= used_bytes`; the remainder is shared with
    /// parents or sibling snapshots.
    pub referenced_bytes: u64,
}

/// FdOpen request payload for interpose forwarding
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FdOpenRequest {
    pub path: Vec<u8>,
    pub flags: u32,
    pub mode: u32,
    /// The Windows open this request carries out, when it is one
    /// ([`WindowsOpen`]): what the caller asked `NtCreateFile` for, which
    /// `flags` (POSIX) cannot say. `None` for a POSIX open. Appended at the
    /// END so the earlier fields keep their wire offsets.
    pub windows: Option<WindowsOpen>,
}

/// What a Windows caller asked `NtCreateFile` / `NtOpenFile` for, beyond
/// the POSIX access mode and creation flags of [`FdOpenRequest::flags`]:
/// the daemon opens the object's copy with them, so the file system decides
/// what it decides on the host — a write open of a read-only file is
/// refused while an open for its attributes only is not, a hidden or system
/// file is replaced only by an open that names those attributes, and a new
/// object gets the attributes the open names
/// (`Local-Sandboxing-on-Windows.md` § 1.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct WindowsOpen {
    /// `DesiredAccess` (`ACCESS_MASK`).
    pub desired_access: u32,
    /// `FileAttributes`: the `FILE_ATTRIBUTE_*` bits the open names (0 for
    /// none, and for `NtOpenFile`).
    pub file_attributes: u32,
    /// `CreateDisposition` (`FILE_SUPERSEDE` = 0 … `FILE_OVERWRITE_IF` = 5;
    /// `FILE_OPEN` for `NtOpenFile`).
    pub create_disposition: u32,
}

/// FdOpen response payload with file descriptor
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FdOpenResponse {
    pub fd: u32,
}

/// Windows-specific FdOpen response payload carrying a duplicated raw HANDLE.
///
/// `handle` is the raw NTFS HANDLE value as it exists in the requesting
/// process's handle table after `DuplicateHandle`.  It is serialized as a
/// `u64` (the widest possible HANDLE width across Win32 ABI variants); the
/// receiving shim casts it to `HANDLE` directly.  The Unix-side flow uses
/// `FdOpenResponse` paired with an out-of-band fd over SCM_RIGHTS; the
/// Windows-side flow uses *this* variant with the HANDLE carried in-band.
///
/// M3.7 (NtQueryDirectoryFile whiteout fix) appended `fd_id` at the END of
/// this container so existing wire bytes for the leading `handle` field are
/// preserved (the SSZ container encoding lays fixed-size fields out in
/// declaration order; appending another fixed-size field only extends the
/// payload).  For File handles the daemon returns `fd_id = 0` (the shim
/// only consults `fd_id` for `HandleKind::Directory` lookups, where it's
/// the daemon's directory-stream HandleId that the shim will pass to
/// `Request::DirRead`).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FdOpenWindowsResponse {
    /// Raw HANDLE value duplicated into the requesting process.  Receiver
    /// must own this handle (close via `CloseHandle` when done).
    pub handle: u64,
    /// Daemon-side directory-stream identifier for directory opens.  Set
    /// to the daemon's `HandleId` (the same id the daemon's
    /// `Request::DirRead` consumes) when the open is for a directory;
    /// set to `0` for regular-file opens.  See M3.7 in
    /// `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`.
    pub fd_id: u64,
    /// Non-zero when the open named a **link node** of the branch itself
    /// (`FILE_FLAG_OPEN_REPARSE_POINT` / `FILE_OPEN_REPARSE_POINT`, sent as
    /// `O_NOFOLLOW`): the reparse tag the link reports
    /// ([`IO_REPARSE_TAG_SYMLINK`] or [`IO_REPARSE_TAG_MOUNT_POINT`]).  The
    /// HANDLE then names an empty placeholder in the backstore — a link is
    /// never a reparse point there — and the shim uses this tag to report
    /// the handle as the link it stands for.  Zero for every other open.
    /// Appended at the END (Windows-Sandbox-Transparency M2) for the same
    /// byte-stability reason as `fd_id`.
    pub reparse_tag: u32,
    /// The file index the opened object reports, when it is not the
    /// HANDLE's own: for a workspace object the HANDLE is on the object's
    /// copy in the session backstore, and the object's identity is the one
    /// the overlay gives it (`FsCore::object_identity_in_branch` — the host
    /// object's index for an object the branch has not made a new file of,
    /// a branch node's otherwise; `Local-Sandboxing-on-Windows.md` § 5.8
    /// "File identity").  The shim reports it in every reply that carries a
    /// file identity.  `0` when the HANDLE's own identity is the object's (a
    /// carve-out or read-only passthrough opens the host object itself).
    /// Appended at the END for the same byte-stability reason as `fd_id`.
    pub file_index: u64,
    /// `true` when the open made the object: it did not exist, in the view
    /// of the opening process, before this open.  The shim reports it as
    /// the host would — `CreateFileW`'s last-error value (`ERROR_ALREADY_EXISTS`
    /// for a `CREATE_ALWAYS` / `OPEN_ALWAYS` open of an object that existed,
    /// 0 otherwise) and `NtCreateFile`'s `IoStatusBlock.Information`
    /// (`FILE_CREATED` versus `FILE_OPENED` / `FILE_OVERWRITTEN` /
    /// `FILE_SUPERSEDED`) — which it cannot tell from the HANDLE: for a
    /// workspace object that is the object's copy in the backstore, which
    /// the daemon has already materialised by the time it opens it
    /// (`Local-Sandboxing-on-Windows.md` § 1.2).  Appended at the END for
    /// the same byte-stability reason as `fd_id`.
    pub created: bool,
}

/// Wire code of a link node's kind (see [`LinkCreateRequest::kind`]): a
/// symbolic link to a file.  A POSIX `symlink(2)` creates this kind.
pub const LINK_KIND_SYMLINK: u8 = 1;
/// A Windows directory symbolic link (`SYMBOLIC_LINK_FLAG_DIRECTORY`,
/// `mklink /D`).
pub const LINK_KIND_DIRECTORY_SYMLINK: u8 = 2;
/// A Windows junction / mount point (`IO_REPARSE_TAG_MOUNT_POINT`,
/// `mklink /J`).
pub const LINK_KIND_JUNCTION: u8 = 3;

/// `IO_REPARSE_TAG_SYMLINK`, the reparse tag of a Windows symbolic link
/// (MS-FSCC 2.1.2.1,
/// <https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/c8e77b37-3909-4fe6-a4ea-2b9d423b1ee4>).
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
/// `IO_REPARSE_TAG_MOUNT_POINT`, the reparse tag of a junction / mount point
/// (same reference).
pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

/// The reparse tag a link node of wire kind `kind` reports (`0` for a code
/// that names no link kind).
pub fn reparse_tag_for_link_kind(kind: u8) -> u32 {
    match kind {
        LINK_KIND_SYMLINK | LINK_KIND_DIRECTORY_SYMLINK => IO_REPARSE_TAG_SYMLINK,
        LINK_KIND_JUNCTION => IO_REPARSE_TAG_MOUNT_POINT,
        _ => 0,
    }
}

/// [`Request::LinkCreate`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkCreateRequest {
    /// The link's own (absolute, workspace) path.
    pub path: Vec<u8>,
    /// The target as the link stores it: the reparse buffer's
    /// *SubstituteName* — a relative path, or an absolute NT path such as
    /// `\??\C:\dir` (MS-FSCC 2.1.2.4 / 2.1.2.5).
    pub target: Vec<u8>,
    /// One of the `LINK_KIND_*` codes.
    pub kind: u8,
    /// `true` when the link is set on an object that already exists (an
    /// empty directory or a file — the `FSCTL_SET_REPARSE_POINT` route that
    /// `mklink /J` takes); `false` to create a new link
    /// (`CreateSymbolicLinkW`).
    pub on_existing: bool,
}

/// [`Response::LinkCreate`] payload (empty on success).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkCreateResponse {}

/// [`Request::LinkQuery`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkQueryRequest {
    pub path: Vec<u8>,
}

/// [`Response::LinkQuery`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkQueryResponse {
    /// The stored target (SubstituteName), as given at creation.
    pub target: Vec<u8>,
    /// One of the `LINK_KIND_*` codes.
    pub kind: u8,
}

/// [`Request::LinkDelete`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkDeleteRequest {
    pub path: Vec<u8>,
}

/// [`Response::LinkDelete`] payload (empty on success).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkDeleteResponse {}

/// [`Request::RmdirCheck`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RmdirCheckRequest {
    pub path: Vec<u8>,
}

/// [`Response::RmdirCheck`] payload (empty: the directory may be removed).
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RmdirCheckResponse {}

/// What a workspace HANDLE reports of the object it names that the object
/// it is actually open on — the object's copy in the session backstore, or
/// the empty placeholder a link opened as itself is served on — does not
/// report: what the daemon said of the object when the HANDLE was opened
/// ([`FdOpenWindowsResponse::reparse_tag`],
/// [`FdOpenWindowsResponse::file_index`]).  The shim keeps it per open and
/// reports it on every query through any HANDLE of the open, in the
/// process that opened it and — carried by [`PassedHandleIdentity::object`]
/// — in every process a HANDLE of it is passed to
/// (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity", § 5.11 links).
/// A field added here travels with a passed HANDLE without further wiring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct OpenedObject {
    /// The identity the object reports
    /// ([`FdOpenWindowsResponse::file_index`]): for a workspace object the
    /// one the overlay gives it, not its backstore copy's.  `0` when the
    /// HANDLE's own identity is the object's.
    pub file_index: u64,
    /// Non-zero when the HANDLE names a link node itself
    /// ([`FdOpenWindowsResponse::reparse_tag`]): the reparse tag the link
    /// reports.
    pub reparse_tag: u32,
}

/// What the process that passes a workspace HANDLE to another process knows
/// about it beyond its value — carried by an announcement
/// ([`AnnounceCrossProcessHandleRequest`]) and returned with it
/// ([`CrossProcessHandleMetadataResponse`], [`CrossProcessHandleEntry`]).
/// `Local-Sandboxing-on-Windows.md` § 5.8 "File identity".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct PassedHandleIdentity {
    /// What the passed HANDLE reports of its object (its identity, and the
    /// reparse tag of a link opened as itself), which the receiver adopts
    /// whole.
    pub object: OpenedObject,
    /// The volume serial number the kernel reports for the HANDLE itself
    /// (for a workspace object, its backstore copy's volume).  With
    /// [`Self::handle_file_index`] it lets the receiving process check that
    /// the HANDLE it holds at the announced value is the one that was
    /// passed: an announcement can name a value the receiver did not
    /// inherit, or has since reused for another object.  Both `0` means
    /// unknown, and nothing is adopted on the strength of it.
    pub handle_volume_serial: u32,
    /// The file index the kernel reports for the HANDLE itself (see
    /// [`Self::handle_volume_serial`]).
    pub handle_file_index: u64,
}

/// Windows cross-process HANDLE announcement payload (M3.10).
///
/// Sent by the source process's shim immediately after a successful
/// `DuplicateHandle` whose target is a DIFFERENT process, and for each
/// inheritable workspace HANDLE when it creates a child that inherits
/// handles (the HANDLE has the same value in the child).  Records the
/// `(target_pid, target_handle) → source_fd_id` mapping daemon-side
/// so the target process's shim can later resolve the unknown HANDLE.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AnnounceCrossProcessHandleRequest {
    /// The daemon-side fd_id of the source HANDLE (the one process A
    /// already had registered in its HandleMap).
    pub source_fd_id: u64,
    /// The target process's PID — the process that received the
    /// duplicated HANDLE in its handle table.
    pub target_pid: u32,
    /// The numeric HANDLE value valid in the TARGET process's handle
    /// table (the value `DuplicateHandle` wrote into `*lpTargetHandle`).
    /// Cast to u64 so the wire format is platform-neutral.
    pub target_handle: u64,
    /// Fix-3 (2026-05-31): the original_path the source process's
    /// shim has stored locally for the source HANDLE.  Sent across so
    /// the daemon's cross_proc_fd_id_paths cache is populated even
    /// when this is the FIRST announce for the fd_id.  Without this,
    /// the daemon falls back to an empty path, the target process's
    /// `Request::Unlink` at last-close goes to "" (no-op), and the
    /// deferred-delete-on-close invariant breaks — the
    /// `e2e_windows_sandbox_interpose_cross_process_duplicate_handle_defers_unlink`
    /// test fails at the post-close file-existence check.
    pub original_path: Vec<u8>,
    /// Fix-3 (2026-05-31): the HandleKind byte (0 = File, 1 = Directory)
    /// the source process's shim has stored locally.  Paired with
    /// `original_path` so the daemon's cache always has both fields.
    pub kind: u8,
    /// The object's identity and the HANDLE's own (§ 5.8 "File
    /// identity"), returned to the target with the rest.  Appended at the
    /// END for the same byte-stability reason as the fields above.
    pub identity: PassedHandleIdentity,
    /// The open the HANDLE belongs to, as the processes holding it share it
    /// — its delete state above all (§ 5.8 "passed handles").  Appended at
    /// the END.
    pub share: PassedHandleShare,
}

/// The shared state of a workspace open whose HANDLE is passed to another
/// process, carried by its announcement
/// ([`AnnounceCrossProcessHandleRequest::share`]).  A delete belongs to the
/// file, not to a process: an object marked for deletion goes when its last
/// HANDLE anywhere is closed
/// (<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_disposition_info>),
/// so the daemon keeps one delete state per shared open and the holds of
/// every process that may hold one of its HANDLEs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct PassedHandleShare {
    /// The open's id when the announcing process already shares it (it was
    /// passed before, or passed to this process), `0` for its first pass:
    /// the daemon then creates the shared open with the announcing
    /// process's hold and the delete state below, and returns its id
    /// ([`AnnounceCrossProcessHandleResponse::share_id`]).
    pub share_id: u64,
    /// The key the announcing process names its own hold by.
    pub source_hold: u64,
    /// Whether a delete is pending on the open in the announcing process (a
    /// delete disposition, or a delete-on-close open), for its first pass.
    pub delete_pending: bool,
}

/// Acknowledgement response for [`AnnounceCrossProcessHandleRequest`] (M3.10).
/// Empty on success — the daemon-side bookkeeping is fire-and-forget
/// from the source process's POV.  Errors are reported via
/// `Response::Error`.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AnnounceCrossProcessHandleResponse {
    /// The shared open the HANDLE belongs to
    /// ([`PassedHandleShare::share_id`]); the announcing process names it
    /// from now on.
    pub share_id: u64,
}

/// [`Request::ReleaseSharedOpen`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ReleaseSharedOpenRequest {
    /// The shared open ([`PassedHandleShare::share_id`]).
    pub share_id: u64,
    /// The key the releasing process named its hold by: its
    /// [`PassedHandleShare::source_hold`], or the value the HANDLE was
    /// passed to it at ([`AnnounceCrossProcessHandleRequest::target_handle`]).
    pub hold: u64,
    /// The workspace path the releasing process knows the object by (it may
    /// have been renamed through a HANDLE); empty when unknown.
    pub path: Vec<u8>,
}

/// [`Response::ReleaseSharedOpen`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ReleaseSharedOpenResponse {
    /// Whether this release completed the open's pending delete.
    pub deleted: bool,
}

/// [`Request::SetSharedDelete`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SetSharedDeleteRequest {
    /// The shared open ([`PassedHandleShare::share_id`]).
    pub share_id: u64,
    /// `true` to mark it for deletion, `false` to cancel.
    pub delete: bool,
    /// The delete is a delete-on-close state
    /// (`FILE_DISPOSITION_FLAG_ON_CLOSE`), not a delete disposition: it
    /// does not make the object read as delete-pending by name. Appended at
    /// the END.
    pub on_close: bool,
}

/// [`Response::SetSharedDelete`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SetSharedDeleteResponse {
    /// Whether the daemon knows the open (it is still shared).
    pub known: bool,
}

/// [`Request::ShareOpen`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ShareOpenRequest {
    /// The workspace path the open names.
    pub path: Vec<u8>,
    /// `0` for a file, `1` for a directory.
    pub kind: u8,
    /// The key the calling process names its hold by
    /// ([`PassedHandleShare::source_hold`] when it passes a handle on).
    pub hold: u64,
    /// Whether a delete disposition is set (it is, when the shim asks).
    pub delete: bool,
}

/// [`Response::ShareOpen`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ShareOpenResponse {
    /// The shared open's id ([`PassedHandleShare::share_id`]).
    pub share_id: u64,
}

/// [`Response::HostIdentity`] payload: who serves the mount the request
/// reached.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct HostIdentityResponse {
    /// The serving host's process id.
    pub pid: u32,
    /// The instance nonce the host was started with
    /// (`crate::host_identity::INSTANCE_NONCE_ARG`), byte for byte; empty
    /// when it was started without one.
    pub instance_nonce: Vec<u8>,
}

/// [`Request::BranchEndpoint`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchEndpointRequest {
    /// The branch the endpoint binds its connections to, as its
    /// 16-character hex id.
    pub branch: Vec<u8>,
}

/// [`Response::BranchEndpoint`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BranchEndpointResponse {
    /// The branch the endpoint is bound to, echoed.
    pub branch: Vec<u8>,
    /// The endpoint's socket path (a named pipe name on Windows).
    pub path: Vec<u8>,
}

/// [`Request::StatByName`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatByNameRequest {
    /// The workspace path queried (a final link is not followed).
    pub path: Vec<u8>,
    /// The `FILE_INFORMATION_CLASS` asked: `FileStatInformation` (68),
    /// `FileStatLxInformation` (70), `FileCaseSensitiveInformation` (71) or
    /// `FileStatBasicInformation` (77).
    pub class: u32,
    /// The size of that class's reply, in bytes.
    pub length: u32,
}

/// [`Response::StatByName`] payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatByNameResponse {
    /// The object as a path query reports it ([`LstatResponse::stat`]).
    pub stat: StatData,
    /// Its attributes as a path query reports them
    /// ([`LstatResponse::file_attributes`]).
    pub file_attributes: u32,
    /// Its `LINK_KIND_*` wire code when it is a link, else 0.
    pub link_kind: u8,
    /// Its identity as the overlay gives it — the file index an open of it
    /// reports ([`FdOpenWindowsResponse::file_index`]); 0 for none.
    pub file_index: u64,
    /// The host's reply to the request's query of the host object that
    /// holds the object's metadata (the lower layer's object, or its copy in
    /// the backstore) — or, when [`Self::host_reply_is_object`] is false, of
    /// an object on the volume the branch is stored on, for the fields that
    /// describe a volume. Empty when the host answered neither.
    pub host_reply: Vec<u8>,
    /// Whether [`Self::host_reply`] describes the object itself.
    pub host_reply_is_object: bool,
}

/// Windows unknown-HANDLE resolution query payload (M3.10).
///
/// Sent by the target process's shim when its close-site / set-
/// disposition hook encounters a HANDLE that is not in the local
/// HandleMap.  The daemon looks up `(client_pid, handle)` where
/// `client_pid` is the kernel-attested PID from
/// `GetNamedPipeClientProcessId` on the named pipe carrying the
/// request — NEVER a shim-provided value, since the shim runs in
/// the untrusted process.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ResolveUnknownHandleRequest {
    /// The numeric HANDLE value in the requesting process's handle
    /// table.  Cast to u64 so the wire format is platform-neutral.
    pub handle: u64,
}

/// Successful HANDLE-resolution response (M3.10).  Carries the
/// daemon-side `fd_id`, the original workspace path, and the kind
/// of HANDLE so the requesting shim can populate its local
/// HandleMap with the same metadata it would have if it had opened
/// the HANDLE itself.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CrossProcessHandleMetadataResponse {
    /// Daemon-side fd_id the requesting shim should register the
    /// HANDLE against.  Already refcount-tracked by the daemon — the
    /// shim's `register_existing` will increment the local-map
    /// refcount; daemon-side eviction happens on pipe disconnect.
    pub fd_id: u64,
    /// Original workspace path that was passed to the open call in
    /// the source process.  UTF-8 bytes.
    pub original_path: Vec<u8>,
    /// HandleKind discriminator: 0 = File, 1 = Directory.  Find-handle
    /// entries are not duplicable cross-process (they're synthetic
    /// shim pointers) and never appear here.
    pub kind: u8,
    /// What the announcement said of the object's and the HANDLE's
    /// identities ([`AnnounceCrossProcessHandleRequest::identity`]).
    /// Appended at the END.
    pub identity: PassedHandleIdentity,
    /// The shared open the HANDLE belongs to
    /// ([`PassedHandleShare::share_id`]); `0` when the announcing process
    /// did not share it.  The receiver names its hold by the HANDLE's value.
    /// Appended at the END.
    pub share_id: u64,
}

/// Unknown-HANDLE response (M3.10).  Indicates the
/// `(client_pid, handle)` tuple did not match any tracked
/// cross-process HANDLE.  The shim should treat the HANDLE as
/// non-workspace and pass through.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UnknownHandleResponse {}

/// Per-entry payload of [`CrossProcessHandleListResponse`] (Fix-2,
/// 2026-05-27).  Mirrors the daemon-side `CrossProcMeta` plus the
/// `(target_pid, target_handle)` key the daemon stores in
/// `cross_proc_handles` — the shim already knows its own PID, so
/// only the HANDLE value is wire-relevant.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CrossProcessHandleEntry {
    /// Numeric HANDLE value in the requesting process's handle
    /// table.  Cast to u64 so the wire format is platform-neutral.
    pub handle: u64,
    /// Daemon-side fd_id the shim should register the HANDLE
    /// against.  Same semantics as
    /// [`CrossProcessHandleMetadataResponse::fd_id`].
    pub fd_id: u64,
    /// Original workspace path that was passed to the open call in
    /// the source process.  UTF-8 bytes.
    pub original_path: Vec<u8>,
    /// HandleKind discriminator: 0 = File, 1 = Directory.
    pub kind: u8,
    /// What the announcement said of the object's and the HANDLE's
    /// identities ([`AnnounceCrossProcessHandleRequest::identity`]).
    /// Appended at the END.
    pub identity: PassedHandleIdentity,
    /// The shared open the HANDLE belongs to
    /// ([`PassedHandleShare::share_id`]); `0` when the announcing process
    /// did not share it.  The receiver names its hold by the HANDLE's value.
    /// Appended at the END.
    pub share_id: u64,
}

/// Bulk list response (Fix-2, 2026-05-27).  Carries every
/// cross-process HANDLE entry currently tracked for the requesting
/// PID.  Empty list ⇒ no cross-process HANDLEs tracked ⇒ the shim
/// is free to short-circuit the per-close `ResolveUnknownHandle`
/// round-trip via the
/// `KNOWN_CROSS_PROCESS_HANDLES_EXIST = false` fast path.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CrossProcessHandleListResponse {
    pub entries: Vec<CrossProcessHandleEntry>,
}

/// FdDup request payload for duplicating file descriptors
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FdDupRequest {
    pub fd: u32,
}

/// FdDup response payload with duplicated file descriptor
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FdDupResponse {
    pub fd: u32,
}

/// DirOpen request payload for directory operations
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirOpenRequest {
    pub path: Vec<u8>,
    /// The listing restarts through a directory handle the caller already
    /// holds (`NtQueryDirectoryFile` with `RestartScan`), rather than
    /// opening the directory by name (`FindFirstFileW`): on Windows a
    /// delete-pending directory refuses an open by name
    /// (`STATUS_DELETE_PENDING`) but still lists through a handle opened
    /// before (`Local-Sandboxing-on-Windows.md` § 5.8 "A delete pending").
    /// Appended at the END.
    pub through_handle: bool,
}

/// DirOpen response payload with directory handle
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirOpenResponse {
    pub handle: u64,
}

/// DirRead request payload for reading directory entries
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirReadRequest {
    pub handle: u64,
    /// Whether each entry should carry the identity of the object it names
    /// ([`DirEntry::file_index`]) — what a Windows listing of an
    /// identity-bearing class (`FileIdBothDirectoryInformation` and the
    /// like) reports as the entry's `FileId`.  Finding it costs a listing of
    /// the lower directory, so a caller that reports no identities (POSIX
    /// `readdir`, `FindFirstFileW`) leaves it off.  Appended at the END so
    /// `handle` keeps its wire offset.
    pub with_identities: bool,
    /// Whether the stream's first read leads with the `.` and `..` entries
    /// a Windows listing of the directory holds
    /// ([`crate::dot_entries`]; `FsCore::listing_dot_entries`), each with
    /// its identity, attributes and record as the other entries carry them.
    /// A POSIX `readdir` caller leaves it off. Appended at the END.
    pub with_dot_entries: bool,
}

/// DirRead response payload with directory entries
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirReadResponse {
    pub entries: Vec<DirEntry>,
}

/// DirClose request payload for closing directory handles
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirCloseRequest {
    pub handle: u64,
}

/// DirClose response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirCloseResponse {}

/// Readlink request payload for reading symbolic links
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ReadlinkRequest {
    pub path: Vec<u8>,
}

/// Readlink response payload with link target
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ReadlinkResponse {
    pub target: Vec<u8>,
}

/// Stat structure representing file attributes (similar to libc::stat)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatData {
    pub st_dev: u64,        // Device ID
    pub st_ino: u64,        // Inode number
    pub st_mode: u32,       // File mode
    pub st_nlink: u32,      // Number of hard links
    pub st_uid: u32,        // User ID
    pub st_gid: u32,        // Group ID
    pub st_rdev: u64,       // Device ID (special files)
    pub st_size: u64,       // File size (using u64, handle negative as needed)
    pub st_blksize: u32,    // Block size
    pub st_blocks: u64,     // Number of blocks
    pub st_atime: u64,      // Access time (seconds)
    pub st_atime_nsec: u32, // Access time (nanoseconds)
    pub st_mtime: u64,      // Modification time (seconds)
    pub st_mtime_nsec: u32, // Modification time (nanoseconds)
    pub st_ctime: u64,      // Change time (seconds)
    pub st_ctime_nsec: u32, // Change time (nanoseconds)
}

/// Timespec structure for nanosecond-precision timestamps
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct TimespecData {
    pub tv_sec: u64,  // Seconds (using u64, handle negative as needed)
    pub tv_nsec: u32, // Nanoseconds
}

/// Statfs structure representing filesystem statistics (similar to libc::statfs)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatfsData {
    pub f_bsize: u32,   // Block size
    pub f_frsize: u32,  // Fragment size
    pub f_blocks: u64,  // Total blocks
    pub f_bfree: u64,   // Free blocks
    pub f_bavail: u64,  // Available blocks
    pub f_files: u64,   // Total inodes
    pub f_ffree: u64,   // Free inodes
    pub f_favail: u64,  // Available inodes
    pub f_fsid: u32,    // Filesystem ID
    pub f_flag: u64,    // Mount flags
    pub f_namemax: u32, // Maximum filename length
}

/// Stat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatRequest {
    pub path: Vec<u8>,
}

/// Stat response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatResponse {
    pub stat: StatData,
}

/// Lstat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LstatRequest {
    pub path: Vec<u8>,
}

/// Lstat response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LstatResponse {
    pub stat: StatData,
    /// The object's Windows `FILE_ATTRIBUTE_*` bits, as its path queries
    /// report them (`GetFileAttributesW`; `FsCore::interposed_file_attributes`):
    /// the host object's for one the session has not changed, its copy's in
    /// the branch otherwise (`Local-Sandboxing-on-Windows.md` § 1.2). `0`
    /// where the platform has none (everywhere but Windows) or the daemon
    /// does not know them; the caller then reports what `stat`'s file type
    /// implies. Appended at the END so `stat` keeps its wire offset.
    pub file_attributes: u32,
    /// The object's size, allocation size and four times as a Windows open
    /// of it reports them ([`WindowsMetadata`]; `FsCore::interposed_object_metadata`),
    /// which `stat`'s POSIX times cannot carry (it has no creation time) and
    /// its size does not track for an object the session writes through a
    /// forwarded handle. `None` where the platform has none or the daemon
    /// does not know them. Appended at the END.
    pub windows: Option<WindowsMetadata>,
}

/// What a Windows open of an object reports of its size and times
/// (`FileStandardInformation`, `FileBasicInformation`) — and so what every
/// listing and by-name query of it must report
/// (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 "File size and times"):
/// `FILE_NETWORK_OPEN_INFORMATION` without the attributes, which travel in
/// a field of their own ([`LstatResponse::file_attributes`],
/// [`DirEntry::attributes`]). Times are `FILETIME`s (100 ns since
/// 1601-01-01 UTC), as the file system keeps them.
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/ns-wdm-_file_network_open_information>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct WindowsMetadata {
    /// `EndOfFile`.
    pub size: u64,
    /// `AllocationSize`.
    pub allocation_size: u64,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
}

/// Fstat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FstatRequest {
    pub fd: u32,
}

/// Fstat response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FstatResponse {
    pub stat: StatData,
}

/// Fstatat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FstatatRequest {
    pub path: Vec<u8>,
    pub flags: u32,
}

/// Fstatat response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FstatatResponse {
    pub stat: StatData,
}

/// Chmod request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ChmodRequest {
    pub path: Vec<u8>,
    pub mode: u32,
}

/// Chmod response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ChmodResponse {}

/// Fchmod request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchmodRequest {
    pub fd: u32,
    pub mode: u32,
}

/// Fchmod response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchmodResponse {}

/// Fchmodat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchmodatRequest {
    pub path: Vec<u8>,
    pub mode: u32,
    pub flags: u32,
}

/// Fchmodat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchmodatResponse {}

/// Chown request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ChownRequest {
    pub path: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
}

/// Chown response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ChownResponse {}

/// Lchown request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LchownRequest {
    pub path: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
}

/// Lchown response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LchownResponse {}

/// Fchown request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchownRequest {
    pub fd: u32,
    pub uid: u32,
    pub gid: u32,
}

/// Fchown response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchownResponse {}

/// Fchownat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchownatRequest {
    pub path: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    pub flags: u32,
}

/// Fchownat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchownatResponse {}

/// Utimes request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UtimesRequest {
    pub path: Vec<u8>,
    pub times: Option<(TimespecData, TimespecData)>, // (atime, mtime), None for current time
}

/// Utimes response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UtimesResponse {}

/// Futimes request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FutimesRequest {
    pub fd: u32,
    pub times: Option<(TimespecData, TimespecData)>, // (atime, mtime), None for current time
}

/// Futimes response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FutimesResponse {}

/// Utimensat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UtimensatRequest {
    pub path: Vec<u8>,
    pub times: Option<(TimespecData, TimespecData)>, // (atime, mtime), None for current time
    pub flags: u32,
}

/// Utimensat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UtimensatResponse {}

/// Futimens request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FutimensRequest {
    pub fd: u32,
    pub times: Option<(TimespecData, TimespecData)>, // (atime, mtime), None for current time
}

/// Futimens response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FutimensResponse {}

/// Truncate request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct TruncateRequest {
    pub path: Vec<u8>,
    pub length: u64,
}

/// Truncate response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct TruncateResponse {}

/// Ftruncate request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FtruncateRequest {
    pub fd: u32,
    pub length: u64,
}

/// Ftruncate response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FtruncateResponse {}

/// Statfs request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatfsRequest {
    pub path: Vec<u8>,
}

/// Statfs response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct StatfsResponse {
    pub statfs: StatfsData,
}

/// Fstatfs request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FstatfsRequest {
    pub fd: u32,
}

/// Fstatfs response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FstatfsResponse {
    pub statfs: StatfsData,
}

/// Rename request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RenameRequest {
    pub old_path: Vec<u8>,
    pub new_path: Vec<u8>,
    /// The Windows rename this request carries out, when it is one
    /// ([`WindowsRename`]): whether the caller let it replace an existing
    /// name, which a POSIX `rename(2)` always does. `None` for a POSIX
    /// rename. Appended at the END so the earlier fields keep their wire
    /// offsets.
    pub windows: Option<WindowsRename>,
}

/// What a Windows caller asked a rename for (`Local-Sandboxing-on-Windows.md`
/// § 1.2): the `FILE_RENAME_INFORMATION_EX` flags it amounts to
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
/// `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING` and
/// `FILE_RENAME_INFORMATION::ReplaceIfExists` are
/// [`WindowsRename::REPLACE_IF_EXISTS`]; `MoveFileW`, `MoveFileExW` without
/// it, and a `ReplaceIfExists` of `FALSE` are no flags at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Encode, Decode)]
pub struct WindowsRename {
    /// `FILE_RENAME_*` flags.
    pub flags: u32,
}

impl WindowsRename {
    /// `FILE_RENAME_REPLACE_IF_EXISTS`: replace an existing file.
    pub const REPLACE_IF_EXISTS: u32 = 0x1;
    /// `FILE_RENAME_POSIX_SEMANTICS`: replace a file that is open.
    pub const POSIX_SEMANTICS: u32 = 0x2;
    /// `FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`: replace a read-only file.
    pub const IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;

    /// A rename with `flags`.
    pub const fn with_flags(flags: u32) -> Self {
        Self { flags }
    }

    /// Whether it may replace an existing name.
    pub const fn replace_if_exists(self) -> bool {
        self.flags & Self::REPLACE_IF_EXISTS != 0
    }

    /// Whether it may replace an open file.
    pub const fn posix_semantics(self) -> bool {
        self.flags & Self::POSIX_SEMANTICS != 0
    }

    /// Whether it may replace a read-only file.
    pub const fn ignore_readonly_attribute(self) -> bool {
        self.flags & Self::IGNORE_READONLY_ATTRIBUTE != 0
    }
}

/// Rename response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RenameResponse {}

/// Renameat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RenameatRequest {
    pub old_path: Vec<u8>,
    pub new_path: Vec<u8>,
}

/// Renameat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RenameatResponse {}

/// RenameatxNp request payload (macOS-specific)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RenameatxNpRequest {
    pub old_dirfd: u32,
    pub old_path: Vec<u8>,
    pub new_dirfd: u32,
    pub new_path: Vec<u8>,
    pub flags: u32,
}

/// RenameatxNp response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RenameatxNpResponse {}

/// Link request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkRequest {
    pub old_path: Vec<u8>,
    pub new_path: Vec<u8>,
}

/// Link response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkResponse {}

/// Linkat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkatRequest {
    pub old_path: Vec<u8>,
    pub new_path: Vec<u8>,
    pub flags: u32,
}

/// Linkat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LinkatResponse {}

/// Symlink request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SymlinkRequest {
    pub target: Vec<u8>,
    pub linkpath: Vec<u8>,
}

/// Symlink response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SymlinkResponse {}

/// Symlinkat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SymlinkatRequest {
    pub target: Vec<u8>,
    pub linkpath: Vec<u8>,
}

/// Symlinkat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SymlinkatResponse {}

/// Unlink request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UnlinkRequest {
    pub path: Vec<u8>,
}

/// Unlink response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UnlinkResponse {}

/// Unlinkat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UnlinkatRequest {
    pub path: Vec<u8>,
    pub flags: u32,
}

/// Unlinkat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UnlinkatResponse {}

/// Remove request payload (alias for unlink)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RemoveRequest {
    pub path: Vec<u8>,
}

/// Remove response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RemoveResponse {}

/// Rmdir request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RmdirRequest {
    pub path: Vec<u8>,
}

/// Rmdir response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RmdirResponse {}

/// Mkfifo request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkfifoRequest {
    pub path: Vec<u8>,
    pub mode: u32,
}

/// Mkfifo response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkfifoResponse {}

/// Mkfifoat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkfifoatRequest {
    pub path: Vec<u8>,
    pub mode: u32,
}

/// Mkfifoat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkfifoatResponse {}

/// Mkdir request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkdirRequest {
    pub path: Vec<u8>,
    pub mode: u32,
}

/// Mkdir response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkdirResponse {}

/// Mkdirat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkdiratRequest {
    pub path: Vec<u8>,
    pub mode: u32,
}

/// Mkdirat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct MkdiratResponse {}

/// Getxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct GetxattrRequest {
    pub path: Vec<u8>,
    pub name: Vec<u8>,
}

/// Getxattr response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct GetxattrResponse {
    pub value: Vec<u8>,
}

/// Lgetxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LgetxattrRequest {
    pub path: Vec<u8>,
    pub name: Vec<u8>,
}

/// Lgetxattr response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LgetxattrResponse {
    pub value: Vec<u8>,
}

/// Fgetxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FgetxattrRequest {
    pub handle_id: u64,
    pub name: Vec<u8>,
}

/// Fgetxattr response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FgetxattrResponse {
    pub value: Vec<u8>,
}

/// Setxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SetxattrRequest {
    pub path: Vec<u8>,
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    pub flags: u32,
}

/// Setxattr response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SetxattrResponse {}

/// Lsetxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LsetxattrRequest {
    pub path: Vec<u8>,
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    pub flags: u32,
}

/// Lsetxattr response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LsetxattrResponse {}

/// Fsetxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsetxattrRequest {
    pub handle_id: u64,
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    pub flags: u32,
}

/// Fsetxattr response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsetxattrResponse {}

/// Listxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ListxattrRequest {
    pub path: Vec<u8>,
}

/// Listxattr response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ListxattrResponse {
    pub names: Vec<Vec<u8>>, // List of attribute names
}

/// Llistxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LlistxattrRequest {
    pub path: Vec<u8>,
}

/// Llistxattr response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LlistxattrResponse {
    pub names: Vec<Vec<u8>>, // List of attribute names
}

/// Flistxattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FlistxattrRequest {
    pub handle_id: u64,
}

/// Flistxattr response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FlistxattrResponse {
    pub names: Vec<Vec<u8>>, // List of attribute names
}

/// Removexattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RemovexattrRequest {
    pub path: Vec<u8>,
    pub name: Vec<u8>,
}

/// Removexattr response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct RemovexattrResponse {}

/// Lremovexattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LremovexattrRequest {
    pub path: Vec<u8>,
    pub name: Vec<u8>,
}

/// Lremovexattr response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LremovexattrResponse {}

/// Fremovexattr request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FremovexattrRequest {
    pub handle_id: u64,
    pub name: Vec<u8>,
}

/// Fremovexattr response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FremovexattrResponse {}

/// AclGetFile request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclGetFileRequest {
    pub path: Vec<u8>,
    pub acl_type: u32, // ACL_TYPE_EXTENDED, etc.
}

/// AclGetFile response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclGetFileResponse {
    pub acl_data: Vec<u8>, // Serialized ACL data
}

/// AclSetFile request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclSetFileRequest {
    pub path: Vec<u8>,
    pub acl_type: u32,     // ACL_TYPE_EXTENDED, etc.
    pub acl_data: Vec<u8>, // Serialized ACL data
}

/// AclSetFile response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclSetFileResponse {}

/// AclGetFd request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclGetFdRequest {
    pub handle_id: u64,
    pub acl_type: u32, // ACL_TYPE_EXTENDED, etc.
}

/// AclGetFd response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclGetFdResponse {
    pub acl_data: Vec<u8>, // Serialized ACL data
}

/// AclSetFd request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclSetFdRequest {
    pub handle_id: u64,
    pub acl_type: u32,     // ACL_TYPE_EXTENDED, etc.
    pub acl_data: Vec<u8>, // Serialized ACL data
}

/// AclSetFd response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclSetFdResponse {}

/// AclDeleteDefFile request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclDeleteDefFileRequest {
    pub path: Vec<u8>,
}

/// AclDeleteDefFile response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct AclDeleteDefFileResponse {}

/// Chflags request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ChflagsRequest {
    pub path: Vec<u8>,
    pub flags: u32, // BSD flags (UF_*)
}

/// Chflags response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ChflagsResponse {}

/// Lchflags request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LchflagsRequest {
    pub path: Vec<u8>,
    pub flags: u32, // BSD flags (UF_*)
}

/// Lchflags response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct LchflagsResponse {}

/// Fchflags request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchflagsRequest {
    pub handle_id: u64,
    pub flags: u32, // BSD flags (UF_*)
}

/// Fchflags response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FchflagsResponse {}

/// Getattrlist request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct GetattrlistRequest {
    pub path: Vec<u8>,
    pub attr_list: Vec<u8>, // Serialized attribute list structure
    pub options: u32,       // FSOPT_* flags
}

/// Getattrlist response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct GetattrlistResponse {
    pub attr_data: Vec<u8>, // Serialized attribute data
}

/// Setattrlist request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SetattrlistRequest {
    pub path: Vec<u8>,
    pub attr_list: Vec<u8>, // Serialized attribute list structure
    pub attr_data: Vec<u8>, // Serialized attribute data to set
    pub options: u32,       // FSOPT_* flags
}

/// Setattrlist response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SetattrlistResponse {}

/// Getattrlistbulk request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct GetattrlistbulkRequest {
    pub fd: u32,
    pub attr_list: Vec<u8>, // Serialized attribute list structure
    pub options: u32,       // FSOPT_* flags
}

/// Getattrlistbulk response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct GetattrlistbulkResponse {
    pub entries: Vec<Vec<u8>>, // List of serialized attribute data entries
}

/// Copyfile request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CopyfileRequest {
    pub src_path: Vec<u8>,
    pub dst_path: Vec<u8>,
    pub state: Vec<u8>, // Serialized copyfile_state_t
    pub flags: u32,     // COPYFILE_* flags
}

/// Copyfile response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct CopyfileResponse {}

/// Fcopyfile request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FcopyfileRequest {
    pub src_fd: u32,
    pub dst_fd: u32,
    pub state: Vec<u8>, // Serialized copyfile_state_t
    pub flags: u32,     // COPYFILE_* flags
}

/// Fcopyfile response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FcopyfileResponse {}

/// Clonefile request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ClonefileRequest {
    pub src_path: Vec<u8>,
    pub dst_path: Vec<u8>,
    pub flags: u32, // CLONE_* flags
}

/// Clonefile response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ClonefileResponse {}

/// Fclonefileat request payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FclonefileatRequest {
    pub src_dirfd: u32,
    pub src_path: Vec<u8>,
    pub dst_dirfd: u32,
    pub dst_path: Vec<u8>,
    pub flags: u32, // CLONE_* flags
}

/// Fclonefileat response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FclonefileatResponse {}

/// Directory entry information
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub kind: u8, // 0=file, 1=directory, 2=symlink
    pub len: u64,
    /// For a link (`kind == 2`), which link it is — one of the
    /// `LINK_KIND_*` codes — so a Windows directory listing can report the
    /// entry as NTFS does: a directory or not, with
    /// `FILE_ATTRIBUTE_REPARSE_POINT` and the link's reparse tag
    /// (Windows-Sandbox-Transparency M3).  `0` for every other entry, and for
    /// a link whose kind is unknown.  Appended at the END so the earlier
    /// fields keep their wire offsets.
    pub link_kind: u8,
    /// The file index of the object the entry names, as an open of it
    /// reports it ([`FdOpenWindowsResponse::file_index`]), when the request
    /// asked for identities ([`DirReadRequest::with_identities`]); `0`
    /// otherwise, and for an entry with no identity.  Appended at the END.
    pub file_index: u64,
    /// The Windows `FILE_ATTRIBUTE_*` bits of the object the entry names, as
    /// a path query of it reports them ([`LstatResponse::file_attributes`]);
    /// `0` where the platform has none or the daemon does not know them —
    /// the caller then lists what `kind` and `link_kind` imply.  Appended at
    /// the END.
    pub attributes: u32,
    /// The size, allocation size and times of the object the entry names,
    /// as an open of it reports them ([`WindowsMetadata`];
    /// `FsCore::listing_object_metadata`) — what every Windows listing class
    /// reports for the entry. `None` where the platform has none or the
    /// daemon does not know them; `len` is then the size. Appended at the
    /// END.
    pub windows: Option<WindowsMetadata>,
}

/// Empty struct for queries without parameters
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct EmptyQuery {
    pub dummy: u8,
}

/// Wrapper for daemon state processes request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DaemonStateProcessesRequest {
    pub data: Vec<u8>,
}

/// Wrapper for daemon state stats request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DaemonStateStatsRequest {
    pub data: Vec<u8>,
}

/// Wrapper for daemon state filesystem request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DaemonStateFilesystemRequest {
    pub query: FilesystemQuery,
}

/// Daemon state request for backstore status (query backstore configuration and status)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DaemonStateBackstoreRequest {
    pub data: Vec<u8>, // version
}

/// Daemon state query types - using struct with discriminant
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DaemonStateQuery {
    pub discriminant: u32, // 0=Processes, 1=Stats, 2=FilesystemState, 3=BackstoreStatus
    pub filesystem_params: Option<FilesystemQuery>,
}

/// Filesystem state query parameters
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FilesystemQuery {
    pub max_depth: u32,
    pub include_overlay: u32, // 0 = false, 1 = true
    pub max_file_size: u32,   // max bytes to include in content
}

/// Daemon state response types - using enum for SSZ union
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum DaemonStateResponse {
    Processes(Vec<ProcessInfo>),
    Stats(FsStats),
    FilesystemState(FilesystemState),
    BackstoreStatus(BackstoreStatus),
}

/// Process information for daemon state
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct ProcessInfo {
    pub os_pid: u32,
    pub registered_pid: Vec<u8>, // String representation
}

/// Filesystem statistics
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsStats {
    pub branches: u32,
    pub snapshots: u32,
    pub open_handles: u32,
    pub memory_usage: u64, // bytes_in_memory
}

/// Complete filesystem state as sorted flattened list
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FilesystemState {
    pub entries: Vec<FilesystemEntry>, // sorted by path for binary search
}

/// Backstore status information
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct BackstoreStatus {
    pub mode: Vec<u8>,                // "InMemory", "HostFs", "RamDisk" as UTF-8 bytes
    pub root_path: Option<Vec<u8>>,   // Root path for HostFs mode
    pub size_mb: Option<u32>,         // RAM disk size for RamDisk mode
    pub mount_point: Option<Vec<u8>>, // Actual mount point (for RamDisk)
    pub supports_native_snapshots: Option<u32>, // 0=false, 1=true for HostFs
}

/// Individual filesystem entry in flattened list
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FilesystemEntry {
    pub path: Vec<u8>, // full path as UTF-8 bytes
    pub kind: FileKind,
    pub size: u64,                // file size, 0 for directories/symlinks
    pub content: Option<Vec<u8>>, // file content if small enough
    pub target: Option<Vec<u8>>,  // symlink target as UTF-8 bytes
}

/// File type enumeration - using discriminant
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FileKind {
    pub discriminant: u32, // 0=File, 1=Directory, 2=Symlink
}

/// Daemon state request for testing (query daemon internal state)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DaemonStateRequest {
    pub query: DaemonStateQuery,
}

/// Daemon state response with internal daemon information
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DaemonStateResponseWrapper {
    pub response: DaemonStateResponse,
}

/// PathOp request payload for path-based operations
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct PathOpRequest {
    pub path: Vec<u8>,
    pub operation: Vec<u8>,    // "stat", "lstat", "chmod", etc.
    pub args: Option<Vec<u8>>, // operation-specific arguments
}

/// PathOp response payload
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct PathOpResponse {
    pub result: Option<Vec<u8>>, // operation-specific result
}

/// InterposeSetGet request payload for configuration management
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct InterposeSetGetRequest {
    pub key: Vec<u8>,           // "max_copy_bytes", "require_reflink", etc.
    pub value: Option<Vec<u8>>, // None for get, Some(value) for set
}

/// InterposeSetGet response payload with configuration value
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct InterposeSetGetResponse {
    pub value: Vec<u8>, // current/updated configuration value
}

/// DirfdOpenDir request payload - register a directory file descriptor
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdOpenDirRequest {
    pub pid: u32,      // Process ID
    pub path: Vec<u8>, // Directory path that was opened
    pub fd: u64,       // File descriptor number
}

/// DirfdOpenDir response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdOpenDirResponse {}

/// DirfdCloseFd request payload - close a file descriptor mapping
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdCloseFdRequest {
    pub pid: u32, // Process ID
    pub fd: u64,  // File descriptor number
}

/// DirfdCloseFd response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdCloseFdResponse {}

/// DirfdDupFd request payload - duplicate a file descriptor mapping
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdDupFdRequest {
    pub pid: u32,    // Process ID
    pub old_fd: u64, // Old file descriptor number
    pub new_fd: u64, // New file descriptor number
}

/// DirfdDupFd response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdDupFdResponse {}

/// DirfdSetCwd request payload - set current working directory
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdSetCwdRequest {
    pub pid: u32,     // Process ID
    pub cwd: Vec<u8>, // New current working directory path
}

/// DirfdSetCwd response payload (empty on success)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdSetCwdResponse {}

/// DirfdResolvePath request payload - resolve dirfd + relative path
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdResolvePathRequest {
    pub pid: u32,               // Process ID
    pub dirfd: u64,             // Directory file descriptor
    pub relative_path: Vec<u8>, // Relative path to resolve
}

/// DirfdResolvePath response payload with resolved absolute path
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct DirfdResolvePathResponse {
    pub resolved_path: Vec<u8>, // Absolute resolved path
}

/// Filesystem operation request union
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum FsRequest {
    Open(FsOpenRequest),
    Create(FsCreateRequest),
    Close(FsCloseRequest),
    Read(FsReadRequest),
    Write(FsWriteRequest),
    GetAttr(FsGetAttrRequest),
    Mkdir(FsMkdirRequest),
    Unlink(FsUnlinkRequest),
    ReadDir(FsReadDirRequest),
    /// Truncate an open handle to a length (SSH-Remote-Sessions M2, Gap B).
    /// The FD-less remote `ftruncate` path: a remote placeholder fd carries no
    /// real OS file, so `ftruncate` must forward truncate-by-handle to the
    /// daemon's `FsCore` rather than hitting the empty placeholder memfd.
    /// Appended at the END of the union so existing selector bytes stay stable.
    Truncate(FsTruncateRequest),
}

/// Filesystem operation response union
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum FsResponse {
    Handle(FsHandleResponse),
    Data(FsDataResponse),
    Written(FsWrittenResponse),
    Attrs(FsAttrsResponse),
    Entries(FsEntriesResponse),
    Ok(FsOkResponse),
    Error(FsErrorResponse),
}

/// Open file request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsOpenRequest {
    pub path: Vec<u8>,
    pub read: bool,
    pub write: bool,
    /// `O_TRUNC` intent (SSH-Remote-Sessions M2): when set the daemon
    /// truncates the existing file to zero length on open.  The shim sets it
    /// from `(flags & O_TRUNC) != 0`; without it a `open(O_WRONLY|O_TRUNC)`
    /// rewrite would silently leave stale tail bytes in remote mode.
    pub truncate: bool,
}

/// Create file request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsCreateRequest {
    pub path: Vec<u8>,
    pub read: bool,
    pub write: bool,
}

/// Close file request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsCloseRequest {
    pub handle: u64,
}

/// Read file request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsReadRequest {
    pub handle: u64,
    pub offset: u64,
    pub len: usize,
}

/// Write file request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsWriteRequest {
    pub handle: u64,
    pub offset: u64,
    pub data: Vec<u8>,
}

/// Get attributes request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsGetAttrRequest {
    pub path: Vec<u8>,
}

/// Make directory request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsMkdirRequest {
    pub path: Vec<u8>,
}

/// Unlink file request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsUnlinkRequest {
    pub path: Vec<u8>,
}

/// Read directory request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsReadDirRequest {
    pub path: Vec<u8>,
}

/// Truncate-by-handle request (SSH-Remote-Sessions M2, Gap B)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsTruncateRequest {
    pub handle: u64,
    pub length: u64,
}

/// Handle response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsHandleResponse {
    pub handle: u64,
}

/// Data response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsDataResponse {
    pub data: Vec<u8>,
}

/// Written response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsWrittenResponse {
    pub len: usize,
}

/// Attributes response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsAttrsResponse {
    pub len: u64,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// Directory entry
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsDirEntry {
    pub name: Vec<u8>,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub len: u64,
}

/// Directory entries response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsEntriesResponse {
    pub entries: Vec<FsDirEntry>,
}

/// OK response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsOkResponse {}

/// Error response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsErrorResponse {
    pub error: Vec<u8>,
    pub code: Option<u32>,
}

// Constructors for SSZ union variants (convert String to Vec<u8>)
impl Request {
    pub fn snapshot_create(name: Option<String>, branch_id: Option<String>) -> Self {
        Self::SnapshotCreate((
            b"1".to_vec(),
            SnapshotCreateRequest {
                name: name.map(|s| s.into_bytes()),
                branch_id: branch_id.map(|s| s.into_bytes()),
            },
        ))
    }

    pub fn snapshot_list() -> Self {
        Self::SnapshotList(b"1".to_vec())
    }

    /// `snapshot.list` at version 2: a newer server answers
    /// [`Response::SnapshotListWithGenesis`]; a server that predates it
    /// answers the version-1 [`Response::SnapshotList`] or refuses the
    /// version, and the caller then has no genesis facts to report.
    pub fn snapshot_list_with_genesis() -> Self {
        Self::SnapshotList(LIST_WITH_GENESIS_VERSION.to_vec())
    }

    /// Create a snapshot export request.
    ///
    /// # Arguments
    /// * `snapshot` - The snapshot ID to export
    /// * `export_path` - Optional subtree path to export (None = entire snapshot)
    pub fn snapshot_export(snapshot: String, export_path: Option<String>) -> Self {
        Self::SnapshotExport((
            b"1".to_vec(),
            SnapshotExportRequest {
                snapshot: snapshot.into_bytes(),
                export_path: export_path.unwrap_or_default().into_bytes(),
            },
        ))
    }

    pub fn snapshot_export_release(cleanup_token: String) -> Self {
        Self::SnapshotExportRelease((
            b"1".to_vec(),
            SnapshotExportReleaseRequest {
                cleanup_token: cleanup_token.into_bytes(),
            },
        ))
    }

    pub fn branch_create(from: String, name: Option<String>) -> Self {
        Self::branch_create_with_prefix(from, name, None)
    }

    pub fn branch_create_with_prefix(
        from: String,
        name: Option<String>,
        workspace_prefix: Option<String>,
    ) -> Self {
        Self::branch_create_with_prefix_and_policy(from, name, workspace_prefix, None)
    }

    pub fn branch_create_with_prefix_and_policy(
        from: String,
        name: Option<String>,
        workspace_prefix: Option<String>,
        path_policy_json: Option<Vec<u8>>,
    ) -> Self {
        Self::BranchCreate((
            b"1".to_vec(),
            BranchCreateRequest {
                from: from.into_bytes(),
                name: name.map(|s| s.into_bytes()),
                workspace_prefix: workspace_prefix.map(|s| s.into_bytes()),
                path_policy_json,
            },
        ))
    }

    pub fn branch_list() -> Self {
        Self::BranchList(b"1".to_vec())
    }

    /// `branch.list` at version 2: a newer server answers
    /// [`Response::BranchListWithGenesis`]; one that predates it answers the
    /// version-1 [`Response::BranchList`] or refuses the version.
    pub fn branch_list_with_genesis() -> Self {
        Self::BranchList(LIST_WITH_GENESIS_VERSION.to_vec())
    }

    /// Whether this `branch.list` or `snapshot.list` asks for the version-2
    /// reply that carries genesis facts.
    pub fn wants_genesis(&self) -> bool {
        matches!(
            self,
            Self::BranchList(version) | Self::SnapshotList(version)
                if version.as_slice() == LIST_WITH_GENESIS_VERSION
        )
    }

    pub fn branch_bind(branch: String, pid: Option<u32>) -> Self {
        Self::BranchBind((
            b"1".to_vec(),
            BranchBindRequest {
                branch: branch.into_bytes(),
                pid,
            },
        ))
    }

    pub fn branch_unbind(pid: Option<u32>) -> Self {
        Self::BranchUnbind((b"1".to_vec(), BranchUnbindRequest { pid }))
    }

    pub fn branch_delete(branch: String, force: bool) -> Self {
        Self::BranchDelete((
            b"1".to_vec(),
            BranchDeleteRequest {
                branch: branch.into_bytes(),
                force,
            },
        ))
    }

    /// Construct a close-session request (Milestone 1 — Stage-A
    /// close-session, 2026-06-01).
    ///
    /// The `cleanup_token` is the daemon-recognized opaque session
    /// identifier returned by branch creation. The handler is
    /// idempotent — see the wire-format documentation on
    /// `Request::CloseSession`.
    pub fn close_session(cleanup_token: String) -> Self {
        Self::CloseSession((
            b"1".to_vec(),
            CloseSessionRequest {
                cleanup_token: cleanup_token.into_bytes(),
            },
        ))
    }

    /// Construct a snapshot-info request (Milestone 3 —
    /// AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01).
    ///
    /// `id` MUST be the target snapshot's `SnapshotId` encoded as
    /// 32 hex characters (see `SnapshotId::Display`/`FromStr` in
    /// `agentharborfs-core`); the daemon parses the bytes as a
    /// `SnapshotId` and walks the snapshot's node tree to compute
    /// the byte counters.
    pub fn snapshot_info(id: String) -> Self {
        Self::SnapshotInfo((
            b"1".to_vec(),
            SnapshotInfoRequest {
                id: id.into_bytes(),
            },
        ))
    }

    pub fn fd_open(path: String, flags: u32, mode: u32) -> Self {
        Self::FdOpen((
            b"1".to_vec(),
            FdOpenRequest {
                path: path.into_bytes(),
                flags,
                mode,
                windows: None,
            },
        ))
    }

    /// [`Self::fd_open`] for a Windows open, carrying what the caller asked
    /// `NtCreateFile` for ([`FdOpenRequest::windows`]).
    pub fn fd_open_windows(path: String, flags: u32, mode: u32, windows: WindowsOpen) -> Self {
        Self::FdOpen((
            b"1".to_vec(),
            FdOpenRequest {
                path: path.into_bytes(),
                flags,
                mode,
                windows: Some(windows),
            },
        ))
    }

    pub fn fd_dup(fd: u32) -> Self {
        Self::FdDup((b"1".to_vec(), FdDupRequest { fd }))
    }

    /// Wrap a handle-based [`FsRequest`] in the FD-less remote carrier
    /// variant (SSH-Remote-Sessions M2).  Used by the interpose shim's
    /// `AGENTHARBORFS_INTERPOSE_REMOTE=1` path to forward open/read/write/
    /// close/getattr/mkdir/unlink/readdir over the same framed
    /// `Request`/`Response` channel the local path uses.
    pub fn fs(request: FsRequest) -> Self {
        Self::Fs((b"1".to_vec(), request))
    }

    pub fn dir_open(path: String) -> Self {
        Self::DirOpen((
            b"1".to_vec(),
            DirOpenRequest {
                path: path.into_bytes(),
                through_handle: false,
            },
        ))
    }

    /// [`Request::DirOpen`] for a listing restarted through a directory
    /// handle the caller holds ([`DirOpenRequest::through_handle`]).
    pub fn dir_reopen(path: String) -> Self {
        Self::DirOpen((
            b"1".to_vec(),
            DirOpenRequest {
                path: path.into_bytes(),
                through_handle: true,
            },
        ))
    }

    pub fn dir_read(handle: u64) -> Self {
        Self::dir_read_windows(handle, false, false)
    }

    /// [`Self::dir_read`] whose entries carry the identities of the objects
    /// they name ([`DirReadRequest::with_identities`]).
    pub fn dir_read_with_identities(handle: u64) -> Self {
        Self::dir_read_windows(handle, true, false)
    }

    /// [`Self::dir_read`] as a Windows listing asks for it: with the
    /// entries' identities ([`DirReadRequest::with_identities`]), and with
    /// the `.` and `..` entries leading the stream
    /// ([`DirReadRequest::with_dot_entries`]).
    pub fn dir_read_windows(handle: u64, with_identities: bool, with_dot_entries: bool) -> Self {
        Self::DirRead((
            b"1".to_vec(),
            DirReadRequest {
                handle,
                with_identities,
                with_dot_entries,
            },
        ))
    }

    pub fn dir_close(handle: u64) -> Self {
        Self::DirClose((b"1".to_vec(), DirCloseRequest { handle }))
    }

    pub fn readlink(path: String) -> Self {
        Self::Readlink((
            b"1".to_vec(),
            ReadlinkRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn stat(path: String) -> Self {
        Self::Stat((
            b"1".to_vec(),
            StatRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn lstat(path: String) -> Self {
        Self::Lstat((
            b"1".to_vec(),
            LstatRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn fstat(fd: u32) -> Self {
        Self::Fstat((b"1".to_vec(), FstatRequest { fd }))
    }

    pub fn fstatat(path: String, flags: u32) -> Self {
        Self::Fstatat((
            b"1".to_vec(),
            FstatatRequest {
                path: path.into_bytes(),
                flags,
            },
        ))
    }

    pub fn chmod(path: String, mode: u32) -> Self {
        Self::Chmod((
            b"1".to_vec(),
            ChmodRequest {
                path: path.into_bytes(),
                mode,
            },
        ))
    }

    pub fn fchmod(fd: u32, mode: u32) -> Self {
        Self::Fchmod((b"1".to_vec(), FchmodRequest { fd, mode }))
    }

    pub fn fchmodat(path: String, mode: u32, flags: u32) -> Self {
        Self::Fchmodat((
            b"1".to_vec(),
            FchmodatRequest {
                path: path.into_bytes(),
                mode,
                flags,
            },
        ))
    }

    pub fn chown(path: String, uid: u32, gid: u32) -> Self {
        Self::Chown((
            b"1".to_vec(),
            ChownRequest {
                path: path.into_bytes(),
                uid,
                gid,
            },
        ))
    }

    pub fn lchown(path: String, uid: u32, gid: u32) -> Self {
        Self::Lchown((
            b"1".to_vec(),
            LchownRequest {
                path: path.into_bytes(),
                uid,
                gid,
            },
        ))
    }

    pub fn fchown(fd: u32, uid: u32, gid: u32) -> Self {
        Self::Fchown((b"1".to_vec(), FchownRequest { fd, uid, gid }))
    }

    pub fn fchownat(path: String, uid: u32, gid: u32, flags: u32) -> Self {
        Self::Fchownat((
            b"1".to_vec(),
            FchownatRequest {
                path: path.into_bytes(),
                uid,
                gid,
                flags,
            },
        ))
    }

    pub fn utimes(path: String, times: Option<(TimespecData, TimespecData)>) -> Self {
        Self::Utimes((
            b"1".to_vec(),
            UtimesRequest {
                path: path.into_bytes(),
                times,
            },
        ))
    }

    pub fn futimes(fd: u32, times: Option<(TimespecData, TimespecData)>) -> Self {
        Self::Futimes((b"1".to_vec(), FutimesRequest { fd, times }))
    }

    pub fn utimensat(
        path: String,
        times: Option<(TimespecData, TimespecData)>,
        flags: u32,
    ) -> Self {
        Self::Utimensat((
            b"1".to_vec(),
            UtimensatRequest {
                path: path.into_bytes(),
                times,
                flags,
            },
        ))
    }

    pub fn futimens(fd: u32, times: Option<(TimespecData, TimespecData)>) -> Self {
        Self::Futimens((b"1".to_vec(), FutimensRequest { fd, times }))
    }

    pub fn truncate(path: String, length: u64) -> Self {
        Self::Truncate((
            b"1".to_vec(),
            TruncateRequest {
                path: path.into_bytes(),
                length,
            },
        ))
    }

    pub fn ftruncate(fd: u32, length: u64) -> Self {
        Self::Ftruncate((b"1".to_vec(), FtruncateRequest { fd, length }))
    }

    pub fn statfs(path: String) -> Self {
        Self::Statfs((
            b"1".to_vec(),
            StatfsRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn fstatfs(fd: u32) -> Self {
        Self::Fstatfs((b"1".to_vec(), FstatfsRequest { fd }))
    }

    pub fn daemon_state_processes() -> Self {
        Self::DaemonStateProcesses(DaemonStateProcessesRequest {
            data: b"1".to_vec(),
        })
    }

    pub fn daemon_state_stats() -> Self {
        Self::DaemonStateStats(DaemonStateStatsRequest {
            data: b"1".to_vec(),
        })
    }

    pub fn daemon_state_filesystem(
        max_depth: u32,
        include_overlay: bool,
        max_file_size: u32,
    ) -> Self {
        Self::DaemonStateFilesystem(DaemonStateFilesystemRequest {
            query: FilesystemQuery {
                max_depth,
                include_overlay: if include_overlay { 1 } else { 0 },
                max_file_size,
            },
        })
    }

    pub fn path_op(path: String, operation: String, args: Option<String>) -> Self {
        Self::PathOp((
            b"1".to_vec(),
            PathOpRequest {
                path: path.into_bytes(),
                operation: operation.into_bytes(),
                args: args.map(|s| s.into_bytes()),
            },
        ))
    }

    pub fn interpose_setget(key: String, value: Option<String>) -> Self {
        Self::InterposeSetGet((
            b"1".to_vec(),
            InterposeSetGetRequest {
                key: key.into_bytes(),
                value: value.map(|s| s.into_bytes()),
            },
        ))
    }

    pub fn dirfd_open_dir(pid: u32, path: String, fd: u64) -> Self {
        Self::DirfdOpenDir((
            b"1".to_vec(),
            DirfdOpenDirRequest {
                pid,
                path: path.into_bytes(),
                fd,
            },
        ))
    }

    pub fn dirfd_close_fd(pid: u32, fd: u64) -> Self {
        Self::DirfdCloseFd((b"1".to_vec(), DirfdCloseFdRequest { pid, fd }))
    }

    pub fn dirfd_dup_fd(pid: u32, old_fd: u64, new_fd: u64) -> Self {
        Self::DirfdDupFd((
            b"1".to_vec(),
            DirfdDupFdRequest {
                pid,
                old_fd,
                new_fd,
            },
        ))
    }

    pub fn dirfd_set_cwd(pid: u32, cwd: String) -> Self {
        Self::DirfdSetCwd((
            b"1".to_vec(),
            DirfdSetCwdRequest {
                pid,
                cwd: cwd.into_bytes(),
            },
        ))
    }

    pub fn dirfd_resolve_path(pid: u32, dirfd: u64, relative_path: String) -> Self {
        Self::DirfdResolvePath((
            b"1".to_vec(),
            DirfdResolvePathRequest {
                pid,
                dirfd,
                relative_path: relative_path.into_bytes(),
            },
        ))
    }

    pub fn watch_register_kqueue(
        pid: u32,
        kq_fd: u32,
        watch_id: u64,
        fd: u32,
        fflags: u32,
    ) -> Self {
        Self::WatchRegisterKqueue((
            b"1".to_vec(),
            WatchRegisterKqueueRequest {
                pid,
                kq_fd,
                watch_id,
                fd,
                fflags,
            },
        ))
    }

    pub fn watch_register_fsevents(
        pid: u32,
        stream_id: u64,
        root_paths: Vec<String>,
        flags: u32,
        latency: u64,
    ) -> Self {
        Self::WatchRegisterFSEvents((
            b"1".to_vec(),
            WatchRegisterFSEventsRequest {
                pid,
                stream_id,
                root_paths: root_paths.into_iter().map(|s| s.into_bytes()).collect(),
                flags,
                latency,
            },
        ))
    }

    pub fn watch_unregister(pid: u32, registration_id: u64) -> Self {
        Self::WatchUnregister((
            b"1".to_vec(),
            WatchUnregisterRequest {
                pid,
                registration_id,
            },
        ))
    }

    pub fn watch_unregister_fd(pid: u32, fd: u32) -> Self {
        Self::WatchUnregisterFd((b"1".to_vec(), WatchUnregisterFdRequest { pid, fd }))
    }

    pub fn watch_unregister_kqueue(pid: u32, kq_fd: u32) -> Self {
        Self::WatchUnregisterKqueue((b"1".to_vec(), WatchUnregisterKqueueRequest { pid, kq_fd }))
    }

    pub fn watch_doorbell(pid: u32, kq_fd: u32, doorbell_ident: u64) -> Self {
        Self::WatchDoorbell((
            b"1".to_vec(),
            WatchDoorbellRequest {
                pid,
                kq_fd,
                doorbell_ident,
            },
        ))
    }

    pub fn update_doorbell_ident(pid: u32, old_ident: u64, new_ident: u64) -> Self {
        Self::UpdateDoorbellIdent((
            b"1".to_vec(),
            UpdateDoorbellIdentRequest {
                pid,
                old_ident,
                new_ident,
            },
        ))
    }

    pub fn query_doorbell_ident(pid: u32) -> Self {
        Self::QueryDoorbellIdent((b"1".to_vec(), QueryDoorbellIdentRequest { pid }))
    }

    pub fn fs_event_broadcast(
        seqno: u64,
        event_kind: u32,
        path: String,
        aux_path: Option<String>,
    ) -> Self {
        Self::FsEventBroadcast((
            b"1".to_vec(),
            FsEventBroadcastRequest {
                seqno,
                event_kind,
                path: path.into_bytes(),
                aux_path: aux_path.map(|s| s.into_bytes()),
            },
        ))
    }

    pub fn rename(old_path: String, new_path: String) -> Self {
        Self::Rename((
            b"1".to_vec(),
            RenameRequest {
                old_path: old_path.into_bytes(),
                new_path: new_path.into_bytes(),
                windows: None,
            },
        ))
    }

    /// A Windows rename of `old_path` to `new_path` that replaces an
    /// existing name only as `windows` says ([`WindowsRename`]).
    pub fn rename_windows(old_path: String, new_path: String, windows: WindowsRename) -> Self {
        Self::Rename((
            b"1".to_vec(),
            RenameRequest {
                old_path: old_path.into_bytes(),
                new_path: new_path.into_bytes(),
                windows: Some(windows),
            },
        ))
    }

    pub fn renameat(old_path: String, new_path: String) -> Self {
        Self::Renameat((
            b"1".to_vec(),
            RenameatRequest {
                old_path: old_path.into_bytes(),
                new_path: new_path.into_bytes(),
            },
        ))
    }

    pub fn renameatx_np(
        old_dirfd: u32,
        old_path: String,
        new_dirfd: u32,
        new_path: String,
        flags: u32,
    ) -> Self {
        Self::RenameatxNp((
            b"1".to_vec(),
            RenameatxNpRequest {
                old_dirfd,
                old_path: old_path.into_bytes(),
                new_dirfd,
                new_path: new_path.into_bytes(),
                flags,
            },
        ))
    }

    pub fn link(old_path: String, new_path: String) -> Self {
        Self::Link((
            b"1".to_vec(),
            LinkRequest {
                old_path: old_path.into_bytes(),
                new_path: new_path.into_bytes(),
            },
        ))
    }

    pub fn linkat(old_path: String, new_path: String, flags: u32) -> Self {
        Self::Linkat((
            b"1".to_vec(),
            LinkatRequest {
                old_path: old_path.into_bytes(),
                new_path: new_path.into_bytes(),
                flags,
            },
        ))
    }

    pub fn symlink(target: String, linkpath: String) -> Self {
        Self::Symlink((
            b"1".to_vec(),
            SymlinkRequest {
                target: target.into_bytes(),
                linkpath: linkpath.into_bytes(),
            },
        ))
    }

    pub fn symlinkat(target: String, linkpath: String) -> Self {
        Self::Symlinkat((
            b"1".to_vec(),
            SymlinkatRequest {
                target: target.into_bytes(),
                linkpath: linkpath.into_bytes(),
            },
        ))
    }

    /// [`Request::LinkCreate`]: store a link node at `path`.
    pub fn link_create(path: String, target: String, kind: u8, on_existing: bool) -> Self {
        Self::LinkCreate((
            b"1".to_vec(),
            LinkCreateRequest {
                path: path.into_bytes(),
                target: target.into_bytes(),
                kind,
                on_existing,
            },
        ))
    }

    /// [`Request::LinkQuery`]: describe the link node at `path`.
    pub fn link_query(path: String) -> Self {
        Self::LinkQuery((
            b"1".to_vec(),
            LinkQueryRequest {
                path: path.into_bytes(),
            },
        ))
    }

    /// [`Request::LinkDelete`]: remove the reparse data of the link node at
    /// `path`.
    pub fn link_delete(path: String) -> Self {
        Self::LinkDelete((
            b"1".to_vec(),
            LinkDeleteRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn unlink(path: String) -> Self {
        Self::Unlink((
            b"1".to_vec(),
            UnlinkRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn unlinkat(path: String, flags: u32) -> Self {
        Self::Unlinkat((
            b"1".to_vec(),
            UnlinkatRequest {
                path: path.into_bytes(),
                flags,
            },
        ))
    }

    pub fn remove(path: String) -> Self {
        Self::Remove((
            b"1".to_vec(),
            RemoveRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn rmdir(path: String) -> Self {
        Self::Rmdir((
            b"1".to_vec(),
            RmdirRequest {
                path: path.into_bytes(),
            },
        ))
    }

    /// [`Request::RmdirCheck`]: may the directory at `path` be removed now?
    pub fn rmdir_check(path: String) -> Self {
        Self::RmdirCheck((
            b"1".to_vec(),
            RmdirCheckRequest {
                path: path.into_bytes(),
            },
        ))
    }

    pub fn mkfifo(path: String, mode: u32) -> Self {
        Self::Mkfifo((
            b"1".to_vec(),
            MkfifoRequest {
                path: path.into_bytes(),
                mode,
            },
        ))
    }

    pub fn mkfifoat(path: String, mode: u32) -> Self {
        Self::Mkfifoat((
            b"1".to_vec(),
            MkfifoatRequest {
                path: path.into_bytes(),
                mode,
            },
        ))
    }

    pub fn mkdir(path: String, mode: u32) -> Self {
        Self::Mkdir((
            b"1".to_vec(),
            MkdirRequest {
                path: path.into_bytes(),
                mode,
            },
        ))
    }

    pub fn mkdirat(path: String, mode: u32) -> Self {
        Self::Mkdirat((
            b"1".to_vec(),
            MkdiratRequest {
                path: path.into_bytes(),
                mode,
            },
        ))
    }

    pub fn watch_drain_events(pid: u32, kq_fd: u32, max_events: u32) -> Self {
        Self::WatchDrainEvents((
            b"1".to_vec(),
            WatchDrainEventsRequest {
                pid,
                kq_fd,
                max_events,
            },
        ))
    }

    /// Construct an `AnnounceCrossProcessHandle` request (M3.10).  See
    /// the request struct docs for the call-site contract.
    pub fn announce_cross_process_handle(
        source_fd_id: u64,
        target_pid: u32,
        target_handle: u64,
        original_path: Vec<u8>,
        kind: u8,
        identity: PassedHandleIdentity,
        share: PassedHandleShare,
    ) -> Self {
        Self::AnnounceCrossProcessHandle((
            b"1".to_vec(),
            AnnounceCrossProcessHandleRequest {
                source_fd_id,
                target_pid,
                target_handle,
                original_path,
                kind,
                identity,
                share,
            },
        ))
    }

    /// [`Request::ReleaseSharedOpen`]: the calling process's hold `hold` on
    /// the shared open `share_id` ends; `path` is what it knows the object
    /// by now.
    pub fn release_shared_open(share_id: u64, hold: u64, path: Vec<u8>) -> Self {
        Self::ReleaseSharedOpen((
            b"1".to_vec(),
            ReleaseSharedOpenRequest {
                share_id,
                hold,
                path,
            },
        ))
    }

    /// [`Request::SetSharedDelete`]: mark the shared open `share_id` for
    /// deletion, or cancel it; `on_close` for a delete-on-close state rather
    /// than a delete disposition.
    pub fn set_shared_delete(share_id: u64, delete: bool, on_close: bool) -> Self {
        Self::SetSharedDelete((
            b"1".to_vec(),
            SetSharedDeleteRequest {
                share_id,
                delete,
                on_close,
            },
        ))
    }

    /// [`Request::ShareOpen`]: the calling process's open of `path` (a
    /// `kind` object), which it holds as `hold`, becomes a shared open with
    /// its delete disposition set (`delete`).
    pub fn share_open(path: Vec<u8>, kind: u8, hold: u64, delete: bool) -> Self {
        Self::ShareOpen((
            b"1".to_vec(),
            ShareOpenRequest {
                path,
                kind,
                hold,
                delete,
            },
        ))
    }

    /// [`Request::HostIdentity`]: ask which host serves the mount.
    pub fn host_identity() -> Self {
        Self::HostIdentity(b"1".to_vec())
    }

    /// [`Request::BranchEndpoint`]: open (or look up) the scoped endpoint of
    /// `branch`.
    /// [`Request::SnapshotDelete`] of `snapshot`.
    pub fn snapshot_delete(snapshot: String) -> Self {
        Self::SnapshotDelete((
            b"1".to_vec(),
            SnapshotDeleteRequest {
                snapshot: snapshot.into_bytes(),
            },
        ))
    }

    /// [`Request::HandlesList`]: the open file handles under `path_prefix`.
    pub fn handles_list(path_prefix: String) -> Self {
        Self::HandlesList((
            b"1".to_vec(),
            crate::open_handles::HandlesListRequest {
                path_prefix: path_prefix.into_bytes(),
            },
        ))
    }

    pub fn branch_endpoint(branch: String) -> Self {
        Self::BranchEndpoint((
            b"1".to_vec(),
            BranchEndpointRequest {
                branch: branch.into_bytes(),
            },
        ))
    }

    /// [`Request::StatByName`]: query `path` by name in information class
    /// `class`, whose reply is `length` bytes.
    pub fn stat_by_name(path: String, class: u32, length: u32) -> Self {
        Self::StatByName((
            b"1".to_vec(),
            StatByNameRequest {
                path: path.into_bytes(),
                class,
                length,
            },
        ))
    }

    /// Construct a `ResolveUnknownHandle` request (M3.10).  See the
    /// request struct docs for the call-site contract.
    pub fn resolve_unknown_handle(handle: u64) -> Self {
        Self::ResolveUnknownHandle((b"1".to_vec(), ResolveUnknownHandleRequest { handle }))
    }

    /// Construct a `ListCrossProcessHandlesForPid` request (Fix-2,
    /// 2026-05-27).  See the request variant docs for the call-site
    /// contract.  No payload — the caller PID comes from the
    /// kernel-attested named pipe via `GetNamedPipeClientProcessId`.
    pub fn list_cross_process_handles_for_pid() -> Self {
        Self::ListCrossProcessHandlesForPid(b"1".to_vec())
    }
}

impl Response {
    pub fn snapshot_create(snapshot: SnapshotInfo) -> Self {
        Self::SnapshotCreate(SnapshotCreateResponse { snapshot })
    }

    pub fn snapshot_list(snapshots: Vec<SnapshotInfo>) -> Self {
        Self::SnapshotList(SnapshotListResponse { snapshots })
    }

    pub fn snapshot_export(path: String, cleanup_token: String) -> Self {
        Self::SnapshotExport(SnapshotExportResponse {
            path: path.into_bytes(),
            cleanup_token: cleanup_token.into_bytes(),
        })
    }

    pub fn snapshot_export_release(cleanup_token: String) -> Self {
        Self::SnapshotExportRelease(SnapshotExportReleaseResponse {
            cleanup_token: cleanup_token.into_bytes(),
        })
    }

    pub fn branch_create(branch: BranchInfo) -> Self {
        Self::BranchCreate(BranchCreateResponse {
            branch,
            cleanup_token: None,
        })
    }

    pub fn branch_create_with_cleanup_token(branch: BranchInfo, cleanup_token: Vec<u8>) -> Self {
        Self::BranchCreate(BranchCreateResponse {
            branch,
            cleanup_token: Some(cleanup_token),
        })
    }

    pub fn branch_list(branches: Vec<BranchInfo>) -> Self {
        Self::BranchList(BranchListResponse { branches })
    }

    pub fn branch_list_with_genesis(branches: Vec<BranchGenesisInfo>) -> Self {
        Self::BranchListWithGenesis(BranchListWithGenesisResponse { branches })
    }

    pub fn snapshot_list_with_genesis(snapshots: Vec<SnapshotGenesisInfo>) -> Self {
        Self::SnapshotListWithGenesis(SnapshotListWithGenesisResponse { snapshots })
    }

    /// The `branch.list` reply for a request at the version it asked for
    /// ([`Request::wants_genesis`]): version 2 with the genesis parents,
    /// version 1 in its original layout.
    pub fn branch_list_reply(with_genesis: bool, branches: Vec<BranchGenesisInfo>) -> Self {
        if with_genesis {
            Self::branch_list_with_genesis(branches)
        } else {
            Self::branch_list(branches.into_iter().map(BranchGenesisInfo::into_v1).collect())
        }
    }

    /// The `snapshot.list` reply for a request at the version it asked for.
    pub fn snapshot_list_reply(with_genesis: bool, snapshots: Vec<SnapshotGenesisInfo>) -> Self {
        if with_genesis {
            Self::snapshot_list_with_genesis(snapshots)
        } else {
            Self::snapshot_list(snapshots.into_iter().map(SnapshotGenesisInfo::into_v1).collect())
        }
    }

    pub fn branch_bind(branch: Vec<u8>, pid: u32) -> Self {
        Self::BranchBind(BranchBindResponse { branch, pid })
    }

    pub fn branch_unbind(pid: u32, previous_branch: Vec<u8>) -> Self {
        Self::BranchUnbind(BranchUnbindResponse {
            pid,
            previous_branch,
        })
    }

    pub fn branch_delete(branch: Vec<u8>, bytes_reclaimed: u64) -> Self {
        Self::BranchDelete(BranchDeleteResponse {
            branch,
            bytes_reclaimed,
        })
    }

    /// Construct a successful close-session response (Milestone 1
    /// — Stage-A close-session, 2026-06-01).
    ///
    /// The daemon echoes back the `cleanup_token` from the request
    /// so a client pipelining multiple close_session calls can
    /// correlate responses unambiguously.  Returned regardless of
    /// whether the daemon had any state for the token.
    pub fn close_session(cleanup_token: Vec<u8>) -> Self {
        Self::CloseSession(CloseSessionResponse { cleanup_token })
    }

    /// Construct a successful snapshot-info response (Milestone 3
    /// — AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01).
    ///
    /// See the doc-comment on `Response::SnapshotInfo` for the
    /// precise definition of `used_bytes` (delta unique to this
    /// snapshot) vs `referenced_bytes` (total content reachable
    /// from the snapshot root).
    pub fn snapshot_info(used_bytes: u64, referenced_bytes: u64) -> Self {
        Self::SnapshotInfo(SnapshotInfoResponse {
            used_bytes,
            referenced_bytes,
        })
    }

    pub fn fd_open(fd: u32) -> Self {
        Self::FdOpen(FdOpenResponse { fd })
    }

    /// Wrap a handle-based [`FsResponse`] in the FD-less remote carrier
    /// variant (SSH-Remote-Sessions M2).  Returned by the daemon's
    /// interpose loop in answer to a [`Request::Fs`].
    pub fn fs(response: FsResponse) -> Self {
        Self::Fs(response)
    }

    /// Build a Windows-specific FdOpen response carrying a duplicated raw
    /// HANDLE.  The HANDLE value MUST already have been duplicated into the
    /// requesting process via `DuplicateHandle`; the caller (daemon) is
    /// responsible for closing its own copy of the handle before sending this
    /// response.  The receiving shim owns the HANDLE thereafter.
    pub fn fd_open_windows(handle: u64) -> Self {
        Self::FdOpenWindows(FdOpenWindowsResponse {
            handle,
            fd_id: 0,
            reparse_tag: 0,
            file_index: 0,
            created: false,
        })
    }

    /// Build a Windows-specific FdOpen response for a directory open,
    /// carrying both the duplicated NTFS HANDLE and the daemon-side
    /// directory-stream HandleId.  See M3.7 of
    /// `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`:
    /// the shim threads `fd_id` into its HANDLE map so subsequent
    /// `NtQueryDirectoryFile` calls on the HANDLE can route through
    /// `Request::DirRead { handle: fd_id }` (which applies the daemon's
    /// upper/lower merge + whiteout filtering) instead of passing
    /// through to the kernel on the backing-store HANDLE.
    pub fn fd_open_windows_with_fd_id(handle: u64, fd_id: u64) -> Self {
        Self::fd_open_windows_link(handle, fd_id, 0)
    }

    /// [`Self::fd_open_windows_with_fd_id`] for an open that may have named a
    /// link node itself: `reparse_tag` is non-zero exactly then (see
    /// [`FdOpenWindowsResponse::reparse_tag`]).
    pub fn fd_open_windows_link(handle: u64, fd_id: u64, reparse_tag: u32) -> Self {
        Self::fd_open_windows_object(handle, fd_id, reparse_tag, 0, false)
    }

    /// [`Self::fd_open_windows_link`] for an object whose identity is not
    /// the HANDLE's own ([`FdOpenWindowsResponse::file_index`]), saying
    /// whether the open made it ([`FdOpenWindowsResponse::created`]).
    pub fn fd_open_windows_object(
        handle: u64,
        fd_id: u64,
        reparse_tag: u32,
        file_index: u64,
        created: bool,
    ) -> Self {
        Self::FdOpenWindows(FdOpenWindowsResponse {
            handle,
            fd_id,
            reparse_tag,
            file_index,
            created,
        })
    }

    pub fn link_create() -> Self {
        Self::LinkCreate(LinkCreateResponse {})
    }

    pub fn link_query(target: String, kind: u8) -> Self {
        Self::LinkQuery(LinkQueryResponse {
            target: target.into_bytes(),
            kind,
        })
    }

    pub fn link_delete() -> Self {
        Self::LinkDelete(LinkDeleteResponse {})
    }

    pub fn fd_dup(fd: u32) -> Self {
        Self::FdDup(FdDupResponse { fd })
    }

    pub fn dir_open(handle: u64) -> Self {
        Self::DirOpen(DirOpenResponse { handle })
    }

    pub fn dir_read(entries: Vec<DirEntry>) -> Self {
        Self::DirRead(DirReadResponse { entries })
    }

    pub fn dir_close() -> Self {
        Self::DirClose(DirCloseResponse {})
    }

    pub fn readlink(target: String) -> Self {
        Self::Readlink(ReadlinkResponse {
            target: target.into_bytes(),
        })
    }

    pub fn stat(stat: StatData) -> Self {
        Self::Stat(StatResponse { stat })
    }

    pub fn lstat(stat: StatData) -> Self {
        Self::lstat_with_attributes(stat, 0)
    }

    /// [`Self::lstat`] with the object's Windows attributes
    /// ([`LstatResponse::file_attributes`]).
    pub fn lstat_with_attributes(stat: StatData, file_attributes: u32) -> Self {
        Self::lstat_with_metadata(stat, file_attributes, None)
    }

    /// [`Self::lstat_with_attributes`] with what a Windows open of the
    /// object reports of its size and times ([`LstatResponse::windows`]).
    pub fn lstat_with_metadata(
        stat: StatData,
        file_attributes: u32,
        windows: Option<WindowsMetadata>,
    ) -> Self {
        Self::Lstat(LstatResponse {
            stat,
            file_attributes,
            windows,
        })
    }

    pub fn fstat(stat: StatData) -> Self {
        Self::Fstat(FstatResponse { stat })
    }

    pub fn fstatat(stat: StatData) -> Self {
        Self::Fstatat(FstatatResponse { stat })
    }

    pub fn chmod() -> Self {
        Self::Chmod(ChmodResponse {})
    }

    pub fn fchmod() -> Self {
        Self::Fchmod(FchmodResponse {})
    }

    pub fn fchmodat() -> Self {
        Self::Fchmodat(FchmodatResponse {})
    }

    pub fn chown() -> Self {
        Self::Chown(ChownResponse {})
    }

    pub fn lchown() -> Self {
        Self::Lchown(LchownResponse {})
    }

    pub fn fchown() -> Self {
        Self::Fchown(FchownResponse {})
    }

    pub fn fchownat() -> Self {
        Self::Fchownat(FchownatResponse {})
    }

    pub fn utimes() -> Self {
        Self::Utimes(UtimesResponse {})
    }

    pub fn futimes() -> Self {
        Self::Futimes(FutimesResponse {})
    }

    pub fn utimensat() -> Self {
        Self::Utimensat(UtimensatResponse {})
    }

    pub fn futimens() -> Self {
        Self::Futimens(FutimensResponse {})
    }

    pub fn truncate() -> Self {
        Self::Truncate(TruncateResponse {})
    }

    pub fn ftruncate() -> Self {
        Self::Ftruncate(FtruncateResponse {})
    }

    pub fn statfs(statfs: StatfsData) -> Self {
        Self::Statfs(StatfsResponse { statfs })
    }

    pub fn fstatfs(statfs: StatfsData) -> Self {
        Self::Fstatfs(FstatfsResponse { statfs })
    }

    pub fn daemon_state_processes(processes: Vec<ProcessInfo>) -> Self {
        Self::DaemonState(DaemonStateResponseWrapper {
            response: DaemonStateResponse::Processes(processes),
        })
    }

    pub fn daemon_state_stats(stats: FsStats) -> Self {
        Self::DaemonState(DaemonStateResponseWrapper {
            response: DaemonStateResponse::Stats(stats),
        })
    }

    pub fn daemon_state_filesystem(state: FilesystemState) -> Self {
        Self::DaemonState(DaemonStateResponseWrapper {
            response: DaemonStateResponse::FilesystemState(state),
        })
    }

    pub fn path_op(result: Option<String>) -> Self {
        Self::PathOp(PathOpResponse {
            result: result.map(|s| s.into_bytes()),
        })
    }

    pub fn interpose_setget(value: String) -> Self {
        Self::InterposeSetGet(InterposeSetGetResponse {
            value: value.into_bytes(),
        })
    }

    pub fn dirfd_open_dir() -> Self {
        Self::DirfdOpenDir(DirfdOpenDirResponse {})
    }

    pub fn dirfd_close_fd() -> Self {
        Self::DirfdCloseFd(DirfdCloseFdResponse {})
    }

    pub fn dirfd_dup_fd() -> Self {
        Self::DirfdDupFd(DirfdDupFdResponse {})
    }

    pub fn dirfd_set_cwd() -> Self {
        Self::DirfdSetCwd(DirfdSetCwdResponse {})
    }

    pub fn dirfd_resolve_path(resolved_path: String) -> Self {
        Self::DirfdResolvePath(DirfdResolvePathResponse {
            resolved_path: resolved_path.into_bytes(),
        })
    }

    pub fn watch_register_kqueue(registration_id: u64) -> Self {
        Self::WatchRegisterKqueue(WatchRegisterKqueueResponse { registration_id })
    }

    pub fn watch_register_fsevents(registration_id: u64) -> Self {
        Self::WatchRegisterFSEvents(WatchRegisterFSEventsResponse { registration_id })
    }

    pub fn watch_register_fsevents_port() -> Self {
        Self::WatchRegisterFSEventsPort(WatchRegisterFSEventsPortResponse {})
    }

    pub fn watch_unregister() -> Self {
        Self::WatchUnregister(WatchUnregisterResponse {})
    }

    pub fn watch_unregister_fd() -> Self {
        Self::WatchUnregisterFd(WatchUnregisterFdResponse {})
    }

    pub fn watch_unregister_kqueue() -> Self {
        Self::WatchUnregisterKqueue(WatchUnregisterKqueueResponse {})
    }

    pub fn watch_doorbell() -> Self {
        Self::WatchDoorbell(WatchDoorbellResponse {})
    }

    pub fn update_doorbell_ident() -> Self {
        Self::UpdateDoorbellIdent(UpdateDoorbellIdentResponse {})
    }

    pub fn query_doorbell_ident(doorbell_ident: u64) -> Self {
        Self::QueryDoorbellIdent(QueryDoorbellIdentResponse { doorbell_ident })
    }

    pub fn fs_event_broadcast() -> Self {
        Self::FsEventBroadcast(FsEventBroadcastResponse {})
    }

    pub fn watch_drain_events_response(events: Vec<SynthesizedKevent>) -> Self {
        Self::WatchDrainEvents(WatchDrainEventsResponse { events })
    }

    pub fn rename() -> Self {
        Self::Rename(RenameResponse {})
    }

    pub fn renameat() -> Self {
        Self::Renameat(RenameatResponse {})
    }

    pub fn renameatx_np() -> Self {
        Self::RenameatxNp(RenameatxNpResponse {})
    }

    pub fn link() -> Self {
        Self::Link(LinkResponse {})
    }

    pub fn linkat() -> Self {
        Self::Linkat(LinkatResponse {})
    }

    pub fn symlink() -> Self {
        Self::Symlink(SymlinkResponse {})
    }

    pub fn symlinkat() -> Self {
        Self::Symlinkat(SymlinkatResponse {})
    }

    pub fn unlink() -> Self {
        Self::Unlink(UnlinkResponse {})
    }

    pub fn unlinkat() -> Self {
        Self::Unlinkat(UnlinkatResponse {})
    }

    pub fn remove() -> Self {
        Self::Remove(RemoveResponse {})
    }

    pub fn rmdir() -> Self {
        Self::Rmdir(RmdirResponse {})
    }

    pub fn rmdir_check() -> Self {
        Self::RmdirCheck(RmdirCheckResponse {})
    }

    pub fn mkfifo() -> Self {
        Self::Mkfifo(MkfifoResponse {})
    }

    pub fn mkfifoat() -> Self {
        Self::Mkfifoat(MkfifoatResponse {})
    }

    pub fn mkdir() -> Self {
        Self::Mkdir(MkdirResponse {})
    }

    pub fn mkdirat() -> Self {
        Self::Mkdirat(MkdiratResponse {})
    }

    pub fn error(message: String, code: Option<u32>) -> Self {
        Self::Error(ErrorResponse {
            error: message.into_bytes(),
            code,
        })
    }

    /// Cross-process HANDLE resolution HIT (M3.10).  Build a
    /// `CrossProcessHandleMetadata` response carrying the original
    /// workspace path, daemon-side fd_id, and HandleKind discriminator.
    pub fn cross_process_handle_metadata(
        fd_id: u64,
        original_path: String,
        kind: u8,
        identity: PassedHandleIdentity,
        share_id: u64,
    ) -> Self {
        Self::CrossProcessHandleMetadata(CrossProcessHandleMetadataResponse {
            fd_id,
            original_path: original_path.into_bytes(),
            kind,
            identity,
            share_id,
        })
    }

    /// Cross-process HANDLE resolution MISS (M3.10).
    pub fn unknown_handle() -> Self {
        Self::UnknownHandle(UnknownHandleResponse {})
    }

    /// Acknowledge an `AnnounceCrossProcessHandle` request (M3.10) with
    /// the shared open the HANDLE belongs to. Errors are signaled via
    /// `Response::Error`.
    pub fn announce_cross_process_handle_ack(share_id: u64) -> Self {
        Self::AnnounceCrossProcessHandleAck(AnnounceCrossProcessHandleResponse { share_id })
    }

    /// Reply to [`Request::ReleaseSharedOpen`].
    pub fn release_shared_open(deleted: bool) -> Self {
        Self::ReleaseSharedOpen(ReleaseSharedOpenResponse { deleted })
    }

    /// Reply to [`Request::SetSharedDelete`].
    pub fn set_shared_delete(known: bool) -> Self {
        Self::SetSharedDelete(SetSharedDeleteResponse { known })
    }

    /// Reply to [`Request::ShareOpen`].
    pub fn share_open(share_id: u64) -> Self {
        Self::ShareOpen(ShareOpenResponse { share_id })
    }

    /// Reply to [`Request::StatByName`].
    /// [`Response::HostIdentity`]: this host's process id and instance nonce.
    pub fn host_identity(pid: u32, instance_nonce: Vec<u8>) -> Self {
        Self::HostIdentity(HostIdentityResponse {
            pid,
            instance_nonce,
        })
    }

    /// [`Response::BranchEndpoint`]: the scoped endpoint of `branch`.
    /// Successful [`Response::SnapshotDelete`].
    pub fn snapshot_delete(snapshot: Vec<u8>, bytes_reclaimed: u64) -> Self {
        Self::SnapshotDelete(SnapshotDeleteResponse {
            snapshot,
            bytes_reclaimed,
        })
    }

    pub fn branch_endpoint(branch: Vec<u8>, path: Vec<u8>) -> Self {
        Self::BranchEndpoint(BranchEndpointResponse { branch, path })
    }

    pub fn stat_by_name(response: StatByNameResponse) -> Self {
        Self::StatByName(std::sync::Arc::new(response))
    }

    /// Bulk-list reply for [`Request::ListCrossProcessHandlesForPid`]
    /// (Fix-2, 2026-05-27).  Pass an empty vec for "no cross-process
    /// HANDLEs tracked for this PID" — the shim treats that as
    /// permission to short-circuit the per-close `ResolveUnknownHandle`
    /// round-trip.
    pub fn cross_process_handle_list(entries: Vec<CrossProcessHandleEntry>) -> Self {
        Self::CrossProcessHandleList(CrossProcessHandleListResponse { entries })
    }
}

// Constructors for filesystem operation SSZ union variants
impl FsRequest {
    pub fn open(path: String, read: bool, write: bool, truncate: bool) -> Self {
        Self::Open(FsOpenRequest {
            path: path.into_bytes(),
            read,
            write,
            truncate,
        })
    }

    pub fn create(path: String, read: bool, write: bool) -> Self {
        Self::Create(FsCreateRequest {
            path: path.into_bytes(),
            read,
            write,
        })
    }

    pub fn close(handle: u64) -> Self {
        Self::Close(FsCloseRequest { handle })
    }

    pub fn read(handle: u64, offset: u64, len: usize) -> Self {
        Self::Read(FsReadRequest {
            handle,
            offset,
            len,
        })
    }

    pub fn write(handle: u64, offset: u64, data: Vec<u8>) -> Self {
        Self::Write(FsWriteRequest {
            handle,
            offset,
            data,
        })
    }

    pub fn getattr(path: String) -> Self {
        Self::GetAttr(FsGetAttrRequest {
            path: path.into_bytes(),
        })
    }

    pub fn mkdir(path: String) -> Self {
        Self::Mkdir(FsMkdirRequest {
            path: path.into_bytes(),
        })
    }

    pub fn unlink(path: String) -> Self {
        Self::Unlink(FsUnlinkRequest {
            path: path.into_bytes(),
        })
    }

    pub fn readdir(path: String) -> Self {
        Self::ReadDir(FsReadDirRequest {
            path: path.into_bytes(),
        })
    }

    pub fn truncate(handle: u64, length: u64) -> Self {
        Self::Truncate(FsTruncateRequest { handle, length })
    }
}

impl FsResponse {
    pub fn handle(handle: u64) -> Self {
        Self::Handle(FsHandleResponse { handle })
    }

    pub fn data(data: Vec<u8>) -> Self {
        Self::Data(FsDataResponse { data })
    }

    pub fn written(len: usize) -> Self {
        Self::Written(FsWrittenResponse { len })
    }

    pub fn attrs(len: u64, is_dir: bool, is_symlink: bool) -> Self {
        Self::Attrs(FsAttrsResponse {
            len,
            is_dir,
            is_symlink,
        })
    }

    pub fn entries(entries: Vec<FsDirEntry>) -> Self {
        Self::Entries(FsEntriesResponse { entries })
    }

    pub fn ok() -> Self {
        Self::Ok(FsOkResponse {})
    }

    pub fn error(message: String, code: Option<u32>) -> Self {
        Self::Error(FsErrorResponse {
            error: message.into_bytes(),
            code,
        })
    }
}

// Helper constructors for directory entries
impl FsDirEntry {
    pub fn new(name: String, is_dir: bool, is_symlink: bool, len: u64) -> Self {
        Self {
            name: name.into_bytes(),
            is_dir,
            is_symlink,
            len,
        }
    }
}

// Helper constructors for directory entries (protocol level)
impl DirEntry {
    pub fn new(name: String, kind: u8) -> Self {
        Self::with_len(name, kind, 0)
    }

    pub fn with_len(name: String, kind: u8, len: u64) -> Self {
        Self {
            name: name.into_bytes(),
            kind,
            len,
            link_kind: 0,
            file_index: 0,
            attributes: 0,
            windows: None,
        }
    }

    pub fn file(name: String) -> Self {
        Self::new(name, 0)
    }

    pub fn directory(name: String) -> Self {
        Self::new(name, 1)
    }

    pub fn symlink(name: String) -> Self {
        Self::new(name, 2)
    }
}

/// FSEvents path translation request - translate overlay paths to backstore paths
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FSEventsTranslatePathsRequest {
    /// List of overlay paths to translate
    pub paths: Vec<Vec<u8>>,
}

/// FSEvents path translation response - backstore paths for watching
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FSEventsTranslatePathsResponse {
    /// Corresponding backstore paths (same order as request)
    pub backstore_paths: Vec<Vec<u8>>,
}

/// Kqueue watch registration request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchRegisterKqueueRequest {
    /// Process ID of the watching process
    pub pid: u32,
    /// Kqueue file descriptor number
    pub kq_fd: u32,
    /// Watch identifier (unique per kqueue)
    pub watch_id: u64,
    /// Watched file descriptor
    pub fd: u32,
    /// Requested filter flags (NOTE_*)
    pub fflags: u32,
}

/// Kqueue watch registration response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchRegisterKqueueResponse {
    /// Watch registration ID
    pub registration_id: u64,
}

/// FSEvents watch registration request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchRegisterFSEventsRequest {
    /// Process ID of the watching process
    pub pid: u32,
    /// Stream identifier
    pub stream_id: u64,
    /// Root paths to watch
    pub root_paths: Vec<Vec<u8>>,
    /// Event flags
    pub flags: u32,
    /// Latency in nanoseconds
    pub latency: u64,
}

/// FSEvents watch registration response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchRegisterFSEventsResponse {
    /// Registration ID
    pub registration_id: u64,
}

/// FSEvents CFMessagePort registration request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchRegisterFSEventsPortRequest {
    /// Process ID of the process registering the port
    pub pid: u32,
    /// CFMessagePort name for FSEvents delivery
    pub port_name: Vec<u8>,
}

/// FSEvents CFMessagePort registration response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchRegisterFSEventsPortResponse {}

/// Watch unregistration request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchUnregisterRequest {
    /// Process ID
    pub pid: u32,
    /// Registration ID to unregister
    pub registration_id: u64,
}

/// Watch unregistration response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchUnregisterResponse {}

/// Watch unregistration by fd request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchUnregisterFdRequest {
    /// Process ID
    pub pid: u32,
    /// File descriptor to unregister watches for
    pub fd: u32,
}

/// Watch unregistration by fd response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchUnregisterFdResponse {}

/// Watch unregistration by kqueue request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchUnregisterKqueueRequest {
    /// Process ID
    pub pid: u32,
    /// Kqueue file descriptor to unregister
    pub kq_fd: u32,
}

/// Watch unregistration by kqueue response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchUnregisterKqueueResponse {}

/// Kqueue doorbell setup request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchDoorbellRequest {
    /// Process ID
    pub pid: u32,
    /// Kqueue file descriptor number
    pub kq_fd: u32,
    /// Doorbell identifier for EVFILT_USER
    pub doorbell_ident: u64,
}

/// Kqueue doorbell setup response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchDoorbellResponse {}

/// Kqueue doorbell ident update request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UpdateDoorbellIdentRequest {
    /// Process ID
    pub pid: u32,
    /// Old doorbell identifier that had collision
    pub old_ident: u64,
    /// New doorbell identifier to use
    pub new_ident: u64,
}

/// Kqueue doorbell ident update response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct UpdateDoorbellIdentResponse {}

/// Kqueue doorbell ident query request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct QueryDoorbellIdentRequest {
    /// Process ID
    pub pid: u32,
}

/// Kqueue doorbell ident query response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct QueryDoorbellIdentResponse {
    /// Current doorbell identifier (0 if none)
    pub doorbell_ident: u64,
}

/// FsCore event broadcast request
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsEventBroadcastRequest {
    /// Event sequence number
    pub seqno: u64,
    /// Event type (0=Created, 1=Removed, 2=Modified, 3=Renamed)
    pub event_kind: u32,
    /// Path where event occurred
    pub path: Vec<u8>,
    /// For renames: destination path
    pub aux_path: Option<Vec<u8>>,
}

/// FsCore event broadcast response
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct FsEventBroadcastResponse {}

/// Drain pending events request (shim requests pending synthesized events for a kqueue)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchDrainEventsRequest {
    /// Process ID of the requesting shim
    pub pid: u32,
    /// Kqueue file descriptor number
    pub kq_fd: u32,
    /// Maximum number of events to return
    pub max_events: u32,
}

/// Drain pending events response (daemon returns synthesized events)
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct WatchDrainEventsResponse {
    /// List of synthesized kevent structures to inject
    pub events: Vec<SynthesizedKevent>,
}

/// A synthesized kevent structure for injection into shim results
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct SynthesizedKevent {
    /// File descriptor being watched
    pub ident: u64,
    /// Filter type (should be EVFILT_VNODE)
    pub filter: u16, // Changed from i16 to u16 for SSZ compatibility
    /// Event flags (usually 0 for synthesized events)
    pub flags: u16,
    /// Filter-specific flags (NOTE_* constants)
    pub fflags: u32,
    /// Filter-specific data
    pub data: u64, // Changed from i64 to u64 for SSZ compatibility
    /// User data (usually NULL for synthesized events)
    pub udata: u64, // Changed from i64 to u64 for SSZ compatibility
}
