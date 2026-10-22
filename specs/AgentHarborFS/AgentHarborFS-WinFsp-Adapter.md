## AgentHarborFS — WinFsp Adapter

### Purpose

Implement a thin Windows adapter that maps WinFsp’s `FSP_FILE_SYSTEM_INTERFACE` operations to AgentHarborFS Core (`FsCore`) calls. This enables mounting an AgentHarborFS volume on Windows as a WinFsp user‑mode filesystem, honoring NT semantics (share modes, delete‑on‑close, security descriptors, reparse points, ADS). Control plane delivery and message schemas are detailed in [AgentHarborFS-Control-Messages](AgentHarborFS-Control-Messages.md).

### References

- Header: `reference_projects/winfsp/inc/winfsp/winfsp.h`
- Interface: `typedef struct _FSP_FILE_SYSTEM_INTERFACE { ... } FSP_FILE_SYSTEM_INTERFACE;`
- Example: `reference_projects/winfsp/tst/memfs/memfs.cpp`

### Initialization

- Create `FSP_FILE_SYSTEM_INTERFACE` and fill function pointers.
- Provide `FSP_FSCTL_VOLUME_PARAMS` (sector size, allocation unit, case sensitivity, features like `SupportsPosixUnlinkRename`).
- Create `FSP_FILE_SYSTEM` via `FspFileSystemCreate`, then `FspFileSystemStartDispatcher`.
- Maintain a mapping between WinFsp `FileContext` (`void*`) and AgentHarborFS `HandleId`/node context.

### Host Startup and Readiness

The adapter runs as `agentharborfs-winfsp-host <mount-point> [options]`, started by a launcher (`ah_fs_snapshots::winfsp_host`) that must not hand the mount to anyone until it knows the host **it** started serves it. The contract is `agentharborfs_proto::host_identity`:

- **Readiness is identity, not presence.** The launcher passes a fresh 128-bit nonce (`BCryptGenRandom`, 32 hex digits) as `--instance-nonce <nonce>`. The host answers the `HostIdentity` control request (see [AgentHarborFS-Control-Messages](AgentHarborFS-Control-Messages.md), `host.identity`) with its process id and that nonce. The launcher reports the mount ready only when `<mount>\.agentharborfs\control` answers with both. A control file that merely exists proves only that _some_ host serves the mount point: when two launchers pick the same free drive letter, the loser's host fails to mount and exits, and the winner's control file answers the loser's readiness poll. Before 2026-10-09 the launcher accepted that answer and reported its dead host ready, and the caller drove a workload through another process's mount (agent-harbor-pm `issues/2026-10-08-a-dedicated-winfsp-host-reports-ready-when-another-host-owns-its-drive-letter.md`).
- **A host that cannot have its mount point exits at once.** When `FspFileSystemSetMountPoint` fails with `STATUS_OBJECT_NAME_COLLISION` (the drive letter or directory is already taken), the host prints the error to its stderr log and exits with code **17** (`EXIT_MOUNT_POINT_IN_USE`); any other startup failure exits with 1 (clap: 2). It never lingers.
- **The launcher's verdict** (`judge_readiness`), on each bounded probe of the mount point: an answer with this host's pid and nonce while the host runs → ready; an answer with any other identity → the mount point is someone else's (`MountPointInUse`, naming the owner's pid), decided at once even while this host is still starting; no identity (no control file, a stalled probe, or a host from before this contract answering with an error) → keep polling, unless this host exited: code 17 → `MountPointInUse`, anything else → "exited before it answered". On failure the launcher terminates its host through the process handle it kept from `CreateProcessW` (never by a possibly reused pid) and attaches the host's stderr tail.
- **Who does what with `MountPointInUse`.** A **dedicated** mount never accepts another host's mount. `WinFspHost::start_on_free_drive_letter` (what the dedicated-host e2e tests use) moves on to the next free letter, `Z:` down to `D:`, when the one it tried was taken — up front (the letter already exists) or in the race above. The **shared** per-user mount (`%LOCALAPPDATA%\AgentHarbor\agentharborfs`) is a rendezvous that any `ah` reuses once its control file appears, so a launcher that loses a race for it reuses the winner, exactly as its pre-spawn probe would have a moment earlier.
- Regression coverage: `a_second_host_on_a_taken_drive_letter_is_never_reported_ready` (two real hosts on one letter) and the `readiness_tests` unit tests in `crates/ah-fs-snapshots/src/winfsp_host.rs`; `agentharborfs_proto::host_identity` tests.

### Operation Mapping (selected highlights)

Below is the WinFsp entry‑point list (from winfsp.h) and the corresponding AgentHarborFS Core mapping. Only operations present in `FSP_FILE_SYSTEM_INTERFACE` are listed.

- GetVolumeInfo(FileSystem, VolumeInfo)
  - Total and free space are those of the host volume holding the overlay store (`BackstoreMode::HostFs`'s root, `GetDiskFreeSpaceExW`; free is the space available to the host's user), where every write the branch captures lands; an in-memory store keeps a fixed 1 GiB budget less what it holds (`store_volume_space`). Label `AgentHarborFS`, serial `0xA11F5001`, file-system name `AgentHarborFS`.
  - WinFsp asks for volume information per volume, never per path, and one volume serves every redirected drive of every session, so this is **not** what a sandboxed program sees for a redirected drive: the interpose shim answers `NtQueryVolumeInformationFile` there from the drive's host volume, with the feature flags restricted to what this stack implements and the available space bounded by this answer ([Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 5.8 "What a redirected drive letter reports", which holds the per-flag table). The adapter's own answer is what a process sees at the mount point outside the sandbox, or without the shim.
  - The `VolumeParams` feature bits are case-preserved names, Unicode names, reparse points and named streams. Named streams are mounted on although the adapter does not implement streams (no `GetStreamInfo`; `OpenOptions.stream` is always `None`), because the bit also decides which names WinFsp accepts; the sandbox does not advertise them (§ 5.8).

- SetVolumeLabel(FileSystem, VolumeLabel, VolumeInfo)
  - Store in adapter state; core does not persist labels. Update `VolumeInfo`.

- GetSecurityByName(FileSystem, FileName, PFileAttributes/ReparseIdx, SecurityDescriptor, PSecurityDescriptorSize)
  - Use `FsCore::getattr(path)` to fill attributes. For security descriptor: map simplified ACL from core config (owner SID, DACL based on POSIX bits) or return minimal descriptor.
  - Reparse points (implemented, Windows-Sandbox-Transparency M4): a path that passes through a link — a link node of the branch or a host symbolic link / mount point under passthrough — returns `STATUS_REPARSE` with the index from WinFsp's `FspFileSystemFindReparsePoint`; a link at the final component reports `FILE_ATTRIBUTE_REPARSE_POINT`.
  - A host object passed through reports the host object's own attributes (2026-10-06, `host_object_access_attributes`), so WinFsp's access check (`FspAccessCheckEx`) refuses a write open of a read-only file and the replacement of a hidden or system one as NTFS does — except a directory's `FILE_ATTRIBUTE_READONLY`, which NTFS does not honour and WinFsp would, so it is left out of this answer (and only of this one).

- Create(FileSystem, FileName, CreateOptions, GrantedAccess, FileAttributes, SecurityDescriptor, AllocationSize, PFileContext, FileInfo)
  - Translate CreateOptions (FILE_DIRECTORY_FILE → mkdir path; else create file).
  - Map GrantedAccess to share modes and open flags; build `OpenOptions` accordingly.
  - For directories: `FsCore::mkdir(path, mode)`, then open dir handle if needed.
  - For files: `FsCore::create(path, &OpenOptions)` → `HandleId`; store `FileContext` with `HandleId` and branch binding.
  - WinFsp dispatches an exclusive create (`FILE_CREATE`, `CreateFileW`'s `CREATE_NEW`) here whether or not the file exists, and the other creating dispositions after `Open` found nothing; `Create` never opens an existing file and answers `STATUS_OBJECT_NAME_COLLISION` for one, as NTFS does. A writable carve-out file is created on the host with `create_new` (until 2026-10-06 it was opened truncated: an exclusive create of an existing carve-out file succeeded, reported `FILE_CREATED`, and truncated it; coverage: `overwrite_tests::an_exclusive_create_of_an_existing_carveout_file_collides_and_leaves_it`, `e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host`).
  - Writable carve-out: the object is created on the host with the settable `FileAttributes` (read-only, hidden, system, archive, temporary, offline, not-content-indexed), as the host creates it (2026-10-06).
  - Fill `FileInfo` from `FsCore::getattr(path)`.

- Open(FileSystem, FileName, CreateOptions, GrantedAccess, PFileContext, FileInfo)
  - `FsCore::open(path, &OpenOptions)` → `HandleId`; store in `FileContext`.
  - Fill `FileInfo` via `FsCore::getattr(path)`.

- Overwrite(FileSystem, FileContext, FileAttributes, ReplaceFileAttributes, AllocationSize, FileInfo) (implemented 2026-10-05)
  - WinFsp serves an open of an **existing** file with an overwriting disposition — `FILE_SUPERSEDE`, `FILE_OVERWRITE`, `FILE_OVERWRITE_IF` (`CreateFileW`'s `CREATE_ALWAYS`, `cmd`'s `>`) — as `Open` followed by `Overwrite`; `Create` sees an existing file only for an exclusive create, which it refuses (above). The `winfsp` crate registers `OverwriteEx`, whose default answers `STATUS_INVALID_DEVICE_REQUEST`, so until it was implemented every such open failed `ERROR_INVALID_FUNCTION` ("Incorrect function.") on every file the adapter served.
  - The object is emptied and keeps its identity (`IndexNumber`); it is refused (`STATUS_ACCESS_DENIED`) wherever a write is: read-only passthrough and blacklisted objects ([Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 5.2). An overwriting open is normally refused in `Open` already, being granted `FILE_WRITE_DATA`; a `FILE_SUPERSEDE` open is granted `DELETE` instead (`FspFileSystemOverwriteCheck`) and is refused here.
  - Writable carve-out: the host file, through a handle reopened with write access (the open asked the host only for what the caller was granted). A hidden or system file is refused unless the open names those attributes too, as NTFS refuses it (WinFsp's own check sees the attributes `GetSecurityByName` reports, the host object's since 2026-10-06; the adapter checks the host file's own as well). The file is truncated and its attributes become `FileAttributes` (`ReplaceFileAttributes`, i.e. `FILE_SUPERSEDE`) or the existing ones or-ed with them (`FILE_OVERWRITE{,_IF}`), restricted to the settable bits, plus `FILE_ATTRIBUTE_ARCHIVE`.
  - Branch object: `FsCore::truncate_in_branch(path, 0)` (the open has already copied it up). A branch object stores no Windows attributes — it reports `FILE_ATTRIBUTE_ARCHIVE`, as `Create` and `SetBasicInfo` treat it — so there is nothing to replace or merge. A link node opened as itself has no data and is left as it is.
  - `AllocationSize` is advisory and not applied; EAs (`OverwriteEx`'s buffer) are not supported, as in `Create`. Fill `FileInfo` post‑operation (`GetFileInfo`).
  - Coverage: the adapter's `overwrite_tests`; `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host` (both transports, workspace / carve-out / read-only, against the same calls on the host).

- Cleanup(FileSystem, FileContext, FileName, Flags)
  - `FspCleanupDelete` arrives with the **object's** last cleanup, whichever open that is: WinFsp keeps a delete with its file node, as NTFS keeps it with the object, so the open that set it (`SetDelete`, or a `FILE_DELETE_ON_CLOSE` open's own cleanup) may have closed long before ([winfsp.h](https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h), `Cleanup`) — or, with POSIX semantics, the deleting open's own cleanup while other opens hold the object. A branch or workspace object is removed there, by the name WinFsp passes `Cleanup` — the object's current one, which another open may have renamed it to — (a directory with `rmdir_in_branch`, whose emptiness `SetDelete` judged), so with POSIX semantics the name is gone when the deleting `CloseHandle` returns; the opens that still hold the object keep it (`GetFileInfo` below). Until 2026-10-09 it was removed at that open's `Close`, which WinFsp sends once the last reference to the file object goes, by the name the open was made by.
  - A writable carve-out object's delete is the host's (2026-10-08). Every open of one holds a host handle of its own that asks for `DELETE` (a directory's too), so the host counts the object's opens. A `FILE_DELETE_ON_CLOSE` open sets a delete disposition on its host handle at its cleanup, so the object is delete-pending while another open holds it, as on NTFS (a directory with entries is kept silently). The object's last cleanup deletes it with a POSIX-semantics disposition on that open's host handle and closes the handle there (`win_host_object::unlink_at_close`), so the name is gone when the cleanup returns, though handles of opens whose `Close` has not come yet still hold the object; on a file system without POSIX semantics a classic disposition, and the object goes with the last handle.
  - Update times/attributes when `FspCleanupSet*` flags present.

- Close(FileSystem, FileContext)
  - `FsCore::close(HandleId)` and free adapter context (a carve-out open's host handles close with it). Nothing is deleted here (`Cleanup` above).

- Read(FileSystem, FileContext, Buffer, Offset, Length, PBytesTransferred)
  - `FsCore::read(h, offset, buf)`.

- Write(FileSystem, FileContext, Buffer, Offset, Length, WriteToEndOfFile, ConstrainedIo, PBytesTransferred, FileInfo)
  - Compute target offset (EOF if requested), honor ConstrainedIo (no growth). `FsCore::write(h, off, data)`; update `FileInfo`.

- Flush(FileSystem, FileContext, FileInfo)
  - `FsCore::flush(h)`; `FileInfo` via getattr.

- GetFileInfo(FileSystem, FileContext, FileInfo)
  - A branch object: `FsCore::getattr_by_handle` — the object the open's core handle holds, wherever it is named now and whether or not it still has a name — not the name the open was made by (2026-10-09). With POSIX semantics another open can take the name while this one holds the object — a POSIX-semantics delete, `DeleteFileW` / `RemoveDirectoryW` (which ask for it first), a rename, another file renamed onto the name — and NTFS keeps every such open working on its object until it is closed; the core keeps a removed object's node, a directory's as a file's, for the handles that hold it. `Write`, `SetFileSize` and `Flush`, which end here, follow. Until 2026-10-09 the open's name was looked up again, and failed `STATUS_OBJECT_NAME_NOT_FOUND` for an object that had lost its name or answered for whatever had taken it ([Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 5.8 "An open keeps its object").
  - Other objects: `FsCore::getattr(path)`; fill `FSP_FSCTL_FILE_INFO`.
  - File attributes (implemented 2026-10-06, [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 5.8 "File attributes"). A host object passed through reports the host object's own `FILE_ATTRIBUTE_*` bits — read-only, hidden, system, not-content-indexed, temporary, … — in an open, `GetFileInfo` and its directory's listing (`host_object_attributes`: the kind bits are the adapter's — `FILE_ATTRIBUTE_DIRECTORY` as it serves the object, `FILE_ATTRIBUTE_REPARSE_POINT` only for a link it reports as one). Until then every passthrough file reported `FILE_ATTRIBUTE_ARCHIVE`. A branch object reports `FILE_ATTRIBUTE_ARCHIVE` (a directory `FILE_ATTRIBUTE_DIRECTORY`): the adapter's `FsCore` keeps no Windows attributes for its own nodes. Workspace objects reach the adapter only past the shim; the shim's own are kept on their backstore copies (§ 5.8 "File attributes").
  - File identity (`IndexNumber`; implemented 2026-10-05, [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 5.8 "File identity"). WinFsp answers `FileInternalInformation` and the `FileId` of the `FILE_ID_*_DIR_INFORMATION` listing classes from `IndexNumber`, and the redirected drive reports its host volume's serial number, so the index is half of the identity programs compare. A passthrough object reports the host object's own index — and its own four times — read from one handle (`agentharborfs_core::win_host_object::query`), its directory's listing each entry's (`win_host_object::list_dir`, `FileIdBothDirectoryInformation`). A branch object reports `FsCore::object_identity_in_branch`: an unchanged lower-layer object's host index, kept by the node a copy-up makes from it unless the object has other names (`ObjectIdentity::Host`), else the node id in a range no NTFS or ReFS index uses (`ObjectIdentity::Node`, bit 47 set, top 16 bits zero). `Open`/`Create` take it after the open's copy-up and keep it on the handle; a branch listing takes its entries' from `FsCore::child_identities_in_branch`, one host listing per directory. The adapter's own virtual objects (the mount root, `branches`, the control directory) report 0. `FileIdInformation` is WinFsp's and fails `STATUS_INVALID_PARAMETER`, as do the stat classes (`FileStat{,Lx,Basic}Information`, `FileCaseSensitiveInformation`); the interpose shim answers them for a sandboxed process from the host ([Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.2, "The same classes on a handle"). Open by file ID is not supported.

- SetBasicInfo(FileSystem, FileContext, FileAttributes, CreationTime, LastAccessTime, LastWriteTime, ChangeTime, FileInfo)
  - Build `FileTimes` and apply via `FsCore::set_times(...)`. Map attributes to core mode flags where meaningful. A branch object's current and new times are its open's object's (`FsCore::getattr_by_handle`, `set_times_by_handle`; `GetFileInfo` above).
  - Writable carve-out (2026-10-06): the times and attributes are set on the host object — one `SetFileInformationByHandle(FileBasicInfo)` on a handle opened for `FILE_WRITE_ATTRIBUTES` only, which a read-only file grants (`set_host_basic_info`); `INVALID_FILE_ATTRIBUTES` and zero times leave what they name unchanged, attributes of 0 (how WinFsp hands over a caller's `FILE_ATTRIBUTE_NORMAL`) clear them, and NTFS's refusal is the caller's. Until then `SetBasicInfo` on a carve-out object succeeded and changed nothing. A read-only passthrough object refuses it (`STATUS_ACCESS_DENIED`). A branch object's attributes are not stored (`GetFileInfo` above).

- SetFileSize(FileSystem, FileContext, NewSize, SetAllocationSize, FileInfo)
  - `FsCore::truncate(h, NewSize)`; update `FileInfo`.

- CanDelete(FileSystem, FileContext, FileName)
  - Not implemented: `SetDelete` takes precedence and makes the same check.

- Rename(FileSystem, FileContext, FileName, NewFileName, ReplaceIfExists)
  - `FsCore::rename(from, to, replace)`.
  - A branch object: the rename is the open's, of the object it holds — renamed from the name it has now (`FsCore::handle_path_in_branch`), and refused `STATUS_DELETE_PENDING` when it has none (removed with POSIX semantics, or replaced by another file renamed onto its name), as NTFS refuses it (`ERROR_ACCESS_DENIED`). Until 2026-10-09 the name WinFsp passed was renamed, which by then named the replacement.

- GetSecurity / SetSecurity(FileSystem, FileContext, ...)
  - Map to simplified ACL storage in adapter (optional). If not storing full ACLs, synthesize descriptors based on POSIX bits; accept SetSecurity and persist opaque blob or return unsupported if policy forbids.

- ReadDirectory(FileSystem, FileContext, Pattern, Marker, Buffer, Length, PBytesTransferred)
  - Use `FsCore::readdir(path)` or handle with iterator. Serialize entries with `FspFileSystemAddDirInfo` layout into Buffer; honor Marker for continuation.
  - A branch directory's handle lists its own directory node, wherever it is named now, and a removed one lists nothing (2026-10-09); its entries' identities are asked for where it is named now (`FsCore::handle_path_in_branch`).
  - `.` and `..` (2026-10-10): every listing but the mount's root and a branch root (a redirected drive's root) leads with them, as NTFS, ReFS and WinFsp's `memfs` list them ([memfs.cpp](https://github.com/winfsp/winfsp/blob/master/tst/memfs/memfs.cpp), `ReadDirectory`) — `.` with the record `GetFileInfo` reports through the listing's open, `..` with the record a query of the parent by name reports, or on a ReFS volume the directory's own record with file id 0 (`agentharborfs_proto::dot_entries`). A marker naming `.` resumes at `..`, one naming `..` at the first other entry (which may sort before `.`). The pattern stays WinFsp's driver's to match (`PassQueryDirectoryPattern` is off), entry by entry. A writable carve-out directory is listed through the adapter's own handle on it, so one another open removed is still listed. `Local-Sandboxing-on-Windows.md` § 5.8 "Directory listings: `.` and `..`".

- ResolveReparsePoints / GetReparsePoint / SetReparsePoint / DeleteReparsePoint (implemented, Windows-Sandbox-Transparency M4; `crates/agentharborfs-winfsp-host/src/reparse.rs`)
  - The volume is mounted with `ReparsePoints`; `ResolveReparsePoints` is WinFsp's `FspFileSystemResolveReparsePoints` over `GetReparsePointByName`, so a relative symbolic link is followed inside the volume and an absolute one or a junction is handed back to the I/O manager, which re-parses it through the caller's device map — every access through a link is classified by its target.
  - Branch objects: link nodes (`FsCore::link_query_in_branch` / `set_link_in_branch` / `delete_link_in_branch`), reparse buffers in the documented layouts, shared with the interpose shim (`agentharborfs_proto::reparse`).
  - Passthrough objects: the host object's own reparse data; set / delete only in a writable carve-out (the link is created on the host), denied on read-only passthrough. Only `IO_REPARSE_TAG_SYMLINK` and `IO_REPARSE_TAG_MOUNT_POINT` are reported; other host tags need a host file-system filter and stay plain.
  - See `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.11, "Links on the WinFsp volume".

- GetStreamInfo(FileSystem, FileContext, Buffer, Length, PBytesTransferred)
  - `FsCore::streams_list(path)`; serialize as `FILE_STREAM_INFORMATION` records.

- GetDirInfoByName(FileSystem, FileContext, FileName, DirInfo)
  - Lookup single child and fill `FSP_FSCTL_DIR_INFO` via `getattr`.

- Control(FileSystem, FileContext, ControlCode, ...)
  - Provide FSCTL for AgentHarborFS‑specific controls (snapshot/branch management). See [AgentHarborFS-Control-Messages.md](AgentHarborFS-Control-Messages.md).
  - `agentharborfs_proto::handle_query::HANDLE_QUERY_IOCTL` on any open (2026-10-13): the host's reply to a query of a stat class the WinFsp driver does not implement (`FileStatInformation`, `FileStatLxInformation`, `FileCaseSensitiveInformation`, `FileStatBasicInformation`), asked of the adapter's own host handle on the object that open holds — so it answers for that object whatever has become of its name. A carve-out's and a read-only object's open holds such a handle (a directory's opened for `FILE_READ_ATTRIBUTES | FILE_READ_EA`); refused `STATUS_ACCESS_DENIED` for a class the open was not granted the access for, `STATUS_INVALID_PARAMETER` for another class, `STATUS_INVALID_DEVICE_REQUEST` for an open without a host handle. The interpose shim sends it on the program's handle ([Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.2, "The same classes on a handle").
  - Note: `branch.bind` does not exist in WinFsp mode; branch resolution is path-based.

- SetDelete(FileSystem, FileContext, FileName, DeleteFile)
  - Judges the delete and marks nothing on the open: the delete is made at the cleanup WinFsp reports it with (`Cleanup` above; winfsp.h: "This function should NEVER delete the file or directory in question. Deletion should happen during Cleanup with the FspCleanupDelete flag set"). Until 2026-10-08 the open that set it was marked and made the delete at its own `Close`, while another open could still hold the object (agent-harbor-pm `issues/2026-10-08-a-delete-in-a-carve-out-is-made-at-the-marking-opens-close.md`).
  - Setting it on a branch or workspace directory first asks whether the removal `Cleanup` will make may happen — `FsCore::check_rmdir` or `check_rmdir_in_branch` — and refuses a directory that is not empty in the branch's merged view with `STATUS_DIRECTORY_NOT_EMPTY`, at that call, as NTFS does ([`FILE_DISPOSITION_INFORMATION_EX`](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex); [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.2). WinFsp does not call `SetDelete` for a `FILE_DELETE_ON_CLOSE` open; that directory is judged at `Close` alone, which keeps a non-empty one, as NTFS does.
  - A writable carve-out object: the disposition is set on — or cleared from — the host object through the open's own host handle (`win_host_object::set_delete_disposition`), and the host judges it (`STATUS_CANNOT_DELETE`, `STATUS_DIRECTORY_NOT_EMPTY`) and keeps it with the object: from then the host answers every open of the name `STATUS_DELETE_PENDING` (which the adapter reports as such, not as Win32's flattened `ERROR_ACCESS_DENIED`), refuses a create of the name and a lookup below it, takes a cancel through any open, and refuses a rename through the open that holds the delete, which the adapter makes through that open's host handle (`win_host_object::rename_handle_as_host`). `GetFileInfo` of a carve-out open reads its host handle, which answers while the name cannot be opened.

- CreateEx / OverwriteEx / GetEa / SetEa
  - If EA supported: map to xattr via `xattr_*` on core. Otherwise return `STATUS_NOT_IMPLEMENTED`. Ensure CreateEx precedence over Create when present.

### Share Modes and Locks

- At `Create/Open`, enforce Windows share modes by consulting existing open handles tracked in adapter; deny when conflicting (FsCore maintains POSIX locks separately).
- Map `lock` operations via core byte‑range locks by offset/length.

### ADS (Alternate Data Streams)

- For path `name:stream`, populate `OpenOptions.stream` and forward to core. Enumerate via `GetStreamInfo`.

### Branch Directory Model

The WinFsp adapter implements the branch directory architecture (see [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md)):

**Mount Layout:**

```
X:\
├── branches\
│   ├── 0000000000000000\     # Default branch (BranchId as 16 hex chars)
│   │   └── <overlaid content>
│   └── <branch-id>\
│       └── <overlaid content>
└── .agentharborfs\
    └── control               # Control plane via DeviceIoControl
```

**Path Resolution:**

1. All operations receive paths like `\branches\<branch-id>\path\to\file`
2. Adapter parses the path prefix to extract `BranchId`
3. Calls `FsCore::*_in_branch(branch_id, stripped_path, ...)` variants
4. Synthesizes directory entries for root and `\branches\` container

**Process Identity (for permissions only):**

- Extract caller identity from request context for permission checks
- **Branch resolution is NOT PID-based**; it comes from the path prefix

**Windows-Specific Isolation:**

- Mount each branch as a separate drive letter (e.g., `S:`, `T:`) for strong isolation
- Or use junction points / symbolic links to redirect paths to branch directories
- See [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md) for Windows platform integration details
