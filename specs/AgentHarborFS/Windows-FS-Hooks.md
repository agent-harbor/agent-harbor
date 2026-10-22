# Windows Filesystem Hooks for Interpose Mode

This document specifies the filesystem API hooks required for AgentHarborFS Interpose/FD-forwarding mode on Windows. These hooks enable zero-overhead data I/O while maintaining overlay and branch semantics. They belong to the **interpose filesystem transport** (`--fs-snapshots agentharborfs-interpose`), which is a measurement instrument and parity vehicle rather than the Windows product path; the transport intended for end users is WinFsp. See [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1.

## Strategy

Hook **Win32 wide-char** entry points in `kernel32/KernelBase` and **NT Native** calls in `ntdll` to catch libraries that bypass Win32. Add **CRT hooks** as a belt-and-suspenders for statically linked code. Mediate _path_ and _metadata_ ops; allow heavy I/O to proceed on the forwarded NTFS handle. Where Windows collapsed operations into `SetFileInformationByHandle`, hook that single choke point.

**Full-filesystem overlay:** When interpose mode is used, the AgentHarborFS core **must be instantiated with the overlay root encompassing all relevant drive letters**. The interposed process sees a unified namespace where every path is governed by AgentHarborFS policy—no paths escape mediation. This matches the semantics of other AgentHarborFS adapters.

**Performance:** Interpose mode achieves near-native throughput **for bulk data I/O** because read/write/mmap operations go directly to the kernel on the forwarded handle—the daemon is completely out of the data path. That is the property [AgentHarborFS-Core-Testing.md](AgentHarborFS-Core-Testing.md) **T4** pins.

It does **not** make interpose the faster Windows transport overall: every _path-level_ operation in the hook tables below is a daemon IPC round-trip, so metadata-heavy workloads are materially slower than under the WinFsp adapter (the CLI's own help text steers Windows users to `agentharborfs-winfsp` for exactly this reason). That asymmetry is what makes interpose valuable as a **measurement instrument** — it prices `FsCore` with no transport in the data path — and unsuitable as the Windows product path. See [AgentHarborFS.md: I/O Mode Deep Dive](AgentHarborFS.md#io-mode-deep-dive) and [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1.

## A. Open / Create / Directory-handle (**Must-hook**)

- `CreateFileW`, `CreateFile2` (and optionally `CreateFileA`)
- **NT:** `NtCreateFile`, `NtOpenFile`

## B. Directory Enumeration & Attributes (**Must-hook**)

- `FindFirstFileExW`, `FindFirstFileW`, `FindNextFileW`, `FindClose`
- `GetFileAttributesExW`, `GetFileAttributesW`, `SetFileAttributesW`
- **NT:** `NtQueryDirectoryFile`, `NtQueryAttributesFile`, `NtQueryFullAttributesFile`,
  `NtQueryInformationByName` (under `GetFileInformationByName` and CPython ≥ 3.12's `os.stat`;
  `Local-Sandboxing-on-Windows.md` § 1.2 "A query by name")

> Needed to present the **overlay view (upper + lower − whiteouts)** for listings and attribute probes.

## C. Rename / Link / Delete / Mkdir / Rmdir (**Must-hook**)

- `MoveFileExW`, `MoveFileW`, `MoveFileWithProgressW`, `ReplaceFileW`
- `CreateHardLinkW`, `CreateSymbolicLinkW`
- `DeleteFileW`, `RemoveDirectoryW`, `CreateDirectoryW`
- **FD-based mutations:** `SetFileInformationByHandle` for:
  - `FileRenameInfo` / `FileRenameInfoEx`
  - `FileLinkInfo` / `FileLinkInfoEx`
  - `FileDispositionInfo` / `FileDispositionInfoEx` (delete / delete-on-close) — on a workspace
    directory, refused at the set call when the session may not remove it (`Request::RmdirCheck`),
    as NTFS refuses a non-empty directory; the removal itself runs at the last close
  - `FileEndOfFileInfo`, `FileAllocationInfo`, `FileValidDataLengthInfo`

- **NT:** `NtSetInformationFile` (covers the same info classes)
- **Delete-on-close opens:** `CreateFileW` with `FILE_FLAG_DELETE_ON_CLOSE` and `NtCreateFile` /
  `NtOpenFile` with `FILE_DELETE_ON_CLOSE` mark the handle as a disposition does; the last close
  removes the object from the session (a directory only when empty then)

> This is the core of enforcing **copy-up, whiteouts, and branch semantics** even when the app already holds a real NTFS handle.

## D. Metadata & Times (**Must-hook** path + fd variants)

- `GetFileInformationByHandle`, `GetFileInformationByHandleEx`
- `SetFileInformationByHandle` for `FileBasicInfo` (timestamps), `FilePositionInfo` (optional)
- `SetFileTime`, `GetFileTime`
- **NT:** `NtQueryInformationFile`, `NtSetInformationFile` (for the same classes) — a stat class or
  `FileIdInformation` that the AgentHarborFS volume declines on a handle it serves (a carve-out's object)
  is answered from the host for the object the handle is open on, which the WinFsp adapter asks of its own
  host handle on it through a device control on the program's handle (`agentharborfs_proto::handle_query`),
  and by name only for an open the adapter holds no host handle for (`Local-Sandboxing-on-Windows.md` § 1.2,
  "The same classes on a handle")

## E. Security / ACLs (**Recommended** in enterprise/dev tool scenarios)

- `GetFileSecurityW`, `SetFileSecurityW` (kernel32 → advapi32)
- `GetNamedSecurityInfoW`, `SetNamedSecurityInfoW` (advapi32)
- **NT:** `NtQuerySecurityObject`, `NtSetSecurityObject` (rarely called directly by apps)

## F. Change Notifications (Watchers) (**Recommended**)

- `ReadDirectoryChangesW`, `ReadDirectoryChangesExW`
- `FindFirstChangeNotificationW`, `FindNextChangeNotification`, `FindCloseChangeNotification`
- **NT:** `NtNotifyChangeDirectoryFile` / `…Ex`

> If an app registers **by path** (not by handle), translate overlay paths → backstore paths so it still sees change events when I/O bypasses the mount.

## G. Reporting / Path Exposure (**Must-hook** to avoid leaking backstore paths)

- `GetFinalPathNameByHandleW` (map the returned path back into the overlay namespace)
- (Optional) `GetLongPathNameW`, `GetShortPathNameW` (if your overlay policy cares)

## H. File Mapping & I/O (no hooks needed for zero-copy)

- `CreateFileMappingW`, `MapViewOfFile(Ex)`, `UnmapViewOfFile`
- `ReadFile`, `WriteFile`, `ReadFileEx`, `WriteFileEx`, `ReadFileScatter`, `WriteFileGather`

> With a **forwarded NTFS handle**, these go straight to the kernel. You don't need to hook them.

## I. Extended Attributes (EAs) & Streams (**Optional**; niche)

- **NT:** `NtQueryEaFile`, `NtSetEaFile` (rare)
- Alternate Data Streams are covered via the existing open path if you preserve `path:stream` syntax.

## J. Block Cloning (ReFS) (**Future enhancement for snapshots**)

- **ReFS block cloning**: `FSCTL_DUPLICATE_EXTENTS_TO_FILE` / `FSCTL_DUPLICATE_EXTENTS_TO_FILE_EX` for copy-on-write file cloning
- **Constraints**: Same ReFS volume, cluster-aligned ranges, ≤4GB per clone operation
- **Integration**: As of Windows 11 24H2, supported copy operations automatically use block cloning on ReFS volumes
- **Snapshot materialization**: Similar to APFS clonefile, can be used to create persistent overlay snapshots by cloning upper layer files

## L. CRT Belt-and-suspenders (**Recommended** for static/UCRT callers)

Hook Unicode and narrow forms (wide is primary in modern apps):

- Opens/creation: `_wopen`, `_open`, `_sopen`, `_sopen_s`; `fopen`, `_wfopen`, `freopen` — **not hooked by the interpose shim** (2026-10-07). Every C runtime open, static or dynamic, msvcrt.dll or UCRT, ends in the one `CreateFileW` the runtime builds from its flags (access, disposition, `FILE_ATTRIBUTE_READONLY` for a `pmode` without `_S_IWRITE`, `FILE_FLAG_DELETE_ON_CLOSE` for `_O_TEMPORARY`, inheritance), and does its own bookkeeping around it (`errno` / `_doserrno` from the Win32 error, text modes); the `CreateFileW` hook (section A) already serves it. A hook at this level has to reproduce all of that and record everything the daemon's reply carries; the msvcrt.dll `_open` / `_wopen` hooks the shim had did not, and were removed (`Local-Sandboxing-on-Windows.md` § 1.2, "C runtime opens").
- Path ops: `_wrename`, `_rename`; `_wunlink`, `_unlink`; `_wmkdir`, `_mkdir`; `_wrmdir`, `_rmdir` — **not hooked by the interpose shim** (2026-10-07), nor are the stat, attribute and mode entries below. Each ends in the Win32 call the runtime makes (`CreateDirectoryW` / `CreateDirectoryA`, `RemoveDirectoryW`, `DeleteFileW`, `MoveFileExW`, `SetFileAttributesW`, `GetFileAttributesExW`, `FindFirstFile*`, `CreateFileW`, and the `NtCreateFile` they become), which sections A–D serve, and the runtime maps that call's Win32 error to `errno` / `_doserrno` itself. The msvcrt.dll `_mkdir` / `_wmkdir` hooks the shim had reported the daemon's errno unmapped (a missing parent as the wire-only 65538) and no `_doserrno`, and were removed (`Local-Sandboxing-on-Windows.md` § 1.2, "C runtime file management").
- Stat & attrs: `_wstat`, `_stat`, `_wstat64`, `_stat64`, `_wstat64i32`, `_stat64i32`, `_fstat`, `_fstat64`
- Mode/time: `_wchmod`, `_chmod`; `_wutime64`, `_utime64` (and 32-bit variants)
- Enumeration shortcuts sometimes used by CRT internals call Win32/NT you already hooked, but covering these closes gaps with static links.

## Cross-cutting Guidance

### 0) No Fallback to Real Syscalls (Critical Invariant)

The interpose shim **must never fall back to real (unhooked) syscalls** for operations within its hook scope. If the AgentHarborFS server is unreachable or returns an error, the shim must **fail the operation** with an appropriate error code (e.g., `ERROR_GEN_FAILURE`, `ERROR_ACCESS_DENIED`), not silently bypass to the real filesystem.

**Why this matters:** Falling back to real syscalls would break the Agent Harbor sandbox semantics by allowing:

- Reads from blacklisted paths (e.g., `%USERPROFILE%\.ssh`, credential stores)
- Writes directly to the host filesystem instead of the overlay
- Access to paths that should require interactive approval

The **only acceptable fallback** is to the mounted AgentHarborFS volume (KBP) when FD-forwarding is declined for a specific file. This still routes through AgentHarborFS and maintains sandbox semantics.

See [AgentHarborFS.md: Interpose Mode Critical Requirements](AgentHarborFS.md#interpose-mode-critical-requirements) for the complete specification.

### 1) Priority & Unhooked Operations

- **Absolute minimum for correctness:** A-D + G on both platforms.
- For **developer-tool fidelity** (IDEs, Explorer integration, installers), add E + F + Windows ACLs/EAs.

### 2) Reentrancy & Bypass Guards

- Maintain an **allowlist/guard** so hooks **don't re-enter** on backstore paths (and lower-only reads, where you choose to bypass).
- Keep a fast per-thread "in shim" flag to avoid recursion on functions like `CopyFile` that call back into opens/stats.

### 3) Namespace Translation

- Centralize **overlay⇄backstore path mapping** and **handle→overlay metadata shims** (for `fstat`, `F_GETPATH`, `GetFinalPathNameByHandleW`).
- When a path op implies copy-up (e.g., `SetFileAttributesW` on a lower-only file), the hook should request the AgentHarborFS server to **materialize upper** first, then apply the mutation.

### 4) Locking & Sharing

- Don't hook `LockFile(Ex)`—the kernel enforces them on the forwarded handle.
- **Windows share modes & delete-on-close:** ensure your `CreateFileW` hook **propagates requested share flags** to the backstore open and mirrors `FILE_DISPOSITION_INFO(Ex)` in overlay state.

### 5) Events/Watchers

- If the app watches **by handle** (`ReadDirectoryChangesW` with a dir handle), forwarding the open is enough.
- If it watches **by path** (`FindFirstChangeNotificationW`), **translate** to backstore paths at registration.

## Testing Matrix (Sanity)

1. **Zero-copy guarantee:** Large read/write/mmap on forwarded handles → no adapter data callbacks observed.
2. **Overlay semantics preserved:** `MoveFile`, `DeleteFile`, `SetFileAttributes`, `SetFileSecurity` on lower-only files trigger copy-up + metadata seeding, whiteouts applied, directory listings reflect overlay.
3. **No path leaks:** `GetFinalPathNameByHandleW` returns overlay paths.
4. **Watchers:** `FindFirstChangeNotificationW` on overlay path receive events when the app writes via forwarded handles.
5. **ACLs/attributes/security:** Round-trip set/get behaves as if working on the overlay.
6. **Share/locking semantics:** Windows share modes, delete-on-close, file locks behave identically to native.
