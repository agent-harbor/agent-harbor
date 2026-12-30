<!-- cspell:ignore ntduplicateobject RMODE -->

# Local Sandboxing on Windows

## Implementation Status

- Status: Implemented (`✓`)
- Dual-mode architecture (interpose Detours hooks & AppContainer): `✓` ([`crates/ah-sandbox-windows`](../../crates/ah-sandbox-windows))
- WinFsp Filesystem Provider: `✓` ([`crates/agentharborfs-winfsp-host`](../../crates/agentharborfs-winfsp-host))
- Job Object Resource Governance: `✓` ([`crates/ah-sandbox-windows/src/job_object.rs`](../../crates/ah-sandbox-windows/src/job_object.rs))
- Path Policy & Blacklisting: `✓` ([`crates/ah-sandbox-windows/src/cache_paths.rs`](../../crates/ah-sandbox-windows/src/cache_paths.rs), [`crates/ah-sandbox/src/path_policy_builder.rs`](../../crates/ah-sandbox/src/path_policy_builder.rs))
- CLI Interface (`ah sandbox`): `✓` ([`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs), [`specs/CLI/sandbox.md`](../CLI/sandbox.md))

---

## 1) Scope & goals (Windows-specific)

- Provide a **developer-illusion** environment on Windows: familiar drive letters, paths, tools, and configs should appear in their usual locations, while host caches remain immediately readable at the same paths.

- **Isolate the branch from the host, and stay transparent to the software inside it** (§ 1.2).
  The session never changes host state outside the carve-outs it declared, and the software
  running in it should not be able to tell: an operation that would reach past that boundary is
  carried out inside the branch or the session's private namespaces instead of being refused.

- Maintain a **hardened posture** with **no publicly known escape path in the intended threat model** by layering a real Windows security boundary with brokered filesystem access, network filtering, and strict resource governance.

- Default to a **dynamic read allow-list** for filesystem access (block-until-approved); provide a **static RO/overlay** mode for trusted or non-interactive sessions.

- Keep **debugging enabled by default** for in-sandbox processes only; allow it to be disabled per session.

- Keep **internet egress enabled in the default `local` profile** ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still has it off) and off in stricter profiles; no inbound unless explicitly configured.

- Prefer a **no-elevation startup path** for the common case. Any privileged work must be pushed into a minimal helper/service that never runs the workload itself.

- Ensure **deterministic teardown**: processes terminated, filters removed, temporary profiles cleaned up, mounts gone, and no residual write access left behind.

- Meet the cross-platform sandbox goals in [Agent-Harbor-Sandboxing-Strategies.md](Agent-Harbor-Sandboxing-Strategies.md) while aligning with [AgentHarborFS.md](../AgentHarborFS/AgentHarborFS.md), [Windows-FS-Hooks.md](../AgentHarborFS/Windows-FS-Hooks.md), and [AgentHarborFS-WinFsp-Adapter.md](../AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md).

- **Important cache design point:** to satisfy the global sandbox strategy, package-manager caches are **overlay-backed and discarded at session end by default**. Existing host cache contents are still readable under the same path, but new writes go to session-local upper storage unless the user explicitly opts into a persistent daemon-mediated carve-out.

### 1.1 Two orthogonal axes: sandbox mode vs. filesystem transport

**Read this before reading any other use of the word "interpose" in the Agent Harbor specs.** The word names two independent things, and conflating them has already produced one wrong architectural conclusion (recorded in `docs/AgentHarborFS-Overhead-Research-Log.md`).

| Axis                                                                             | Flag             | Values                                                                                           | What it selects                                                                                                                |
| -------------------------------------------------------------------------------- | ---------------- | ------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------ |
| **Sandbox isolation mode** — the subject of § 1's "Dual-mode architecture" below | `--sandbox-mode` | `interpose` (default) \| `appcontainer`                                                          | Where the **security boundary** sits: user-mode Detours hooks + Job Objects, or a kernel-enforced AppContainer on top of them. |
| **AgentHarborFS filesystem transport**                                           | `--fs-snapshots` | `agentharborfs` / `agentharborfs-winfsp` (the Windows default) \| `agentharborfs-interpose` \| … | How **filesystem** calls are mediated: a WinFsp kernel mount, or user-mode hooks plus FD forwarding to a per-session daemon.   |

The two combine freely. In particular **the default Windows session is `--sandbox-mode interpose` _with the WinFsp filesystem transport_** — so a statement that "interpose mode is the default" is true of the sandbox axis and says nothing about the filesystem axis.

On the filesystem axis, for the avoidance of doubt:

- **WinFsp is the Windows transport intended for end users.** It is scored highest for `--fs-snapshots auto` on Windows (`CLI-FS-Snapshot-Provider-Selection.md` § "Provider scoring"), it is the transport the installer requires (`Windows.Release.status.md`), and it is what `--fs-snapshots agentharborfs` resolves to on Windows. **It is therefore the transport whose per-operation cost matters commercially.**
- **The interpose transport is not a second product path.** Its value is that the kernel serves file I/O on a forwarded handle, so it isolates `FsCore`'s cost from a transport's cost — which is the only way to know whether the WinFsp transport's overhead is an adapter problem or a core problem. It is also the parity/development vehicle tracked by `AgentHarborFS/Windows-Interpose-Parity.milestones.org`. It is _not_ recommended for production: the CLI's own help text says it "has materially higher per-syscall cost than WinFSP — prefer `agentharborfs-winfsp` on Windows" (`crates/ah-cli/src/tui.rs`).
- **Neither is a fallback for the other.** The interpose transport never uses a mounted volume, not even for one file.

> Implementation status: until [WA3d](../../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org), the Windows interpose launcher still mounts
> a WinFsp volume as the § 5.8 device-map target and the T8 fallback. WA3d also
> removes the T8 decline on Windows: a read-only open of a lower-only file is
> forwarded a read-only handle to the lower file, and an open that may write is
> copied up in the daemon with no size limit.

### 1.2 Isolation without refusal (the transparency principle)

Two requirements hold together, and neither may be traded for the other:

1. **Isolation.** Nothing a sandboxed process does changes host state outside the carve-outs the
   session declared (§ 5.2), and nothing it can name reaches a host object the policy denies.
2. **Transparency.** Within that boundary the software sees an ordinary, working Windows system:
   operations succeed with the semantics they have outside the sandbox, and the APIs that report
   on them answer as they would there. This is the developer illusion of § 1 applied to every
   operation, not only to paths and drive letters.

The rule that follows: **when an operation would reach past the boundary, the sandbox virtualizes
it — performs it against the branch or the session's private namespaces — rather than refusing
it.**

| Operation inside the session                                         | Virtualized as                                                                                                                                                                                   |
| -------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Create, write, rename or delete a file or directory in the workspace | A change in the branch (overlay), never in the host workspace.                                                                                                                                   |
| Create a symbolic link, junction or mount point in the workspace     | A link stored in the branch. Following it resolves through the session's own view, and the resolved target is classified (§ 5.2) like any other path.                                            |
| Follow a link that was in the workspace before the session           | The same as one created in it: followed through the session's own view, the resolved target classified (§ 5.2), so the link's path and its target's path name one object of the branch (§ 5.11). |
| Define a drive-letter alias (`subst`, `DefineDosDevice`)             | An entry in the session's private device map (§ 5.8), owned by the session for its lifetime and visible only to the sandboxed process tree. Paths through it are resolved before classification. |
| Create a link inside a writable host carve-out                       | Created on the host — the carve-out is host state by declaration — with every access through it classified by its resolved target.                                                               |

A change in the branch keeps the host's rules, judged against the session's own view. Removing a
workspace directory that is not empty there — lower-layer entries the session has not deleted, or
entries it created — fails `ERROR_DIR_NOT_EMPTY` (145) as on the host, and one the session has
emptied is removed ([AgentHarborFS.md § Copy-up Triggers & Whiteouts](../AgentHarborFS/AgentHarborFS.md#copy-up-triggers--whiteouts)).
The refusal comes where the host gives it. Removing a directory through its handle — setting a
delete disposition with `SetFileInformationByHandle(FileDispositionInfo{,Ex})` or
`NtSetInformationFile(FileDispositionInformation{,Ex})`, as the MSYS2 runtime's `rmdir` and `rm -r`
do — is refused at that call, `ERROR_DIR_NOT_EMPTY` / `STATUS_DIRECTORY_NOT_EMPTY`, and the directory
stays; the removal itself happens when the last handle closes
([`FILE_DISPOSITION_INFORMATION_EX`](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex)).
A directory opened `FILE_DELETE_ON_CLOSE` is judged at the close: the open succeeds, and the
directory goes if it is empty then and silently stays otherwise, as on NTFS. The object behind a
workspace directory handle is not the merged directory the program sees, so the session's rule
(`FsCore::check_rmdir`) is asked before the disposition is set: by the interpose shim, which serves a
sandboxed process's workspace handles on both transports (`Request::RmdirCheck`), and by the WinFsp
adapter's `SetDelete` for an open of the mounted volume itself.

What the session removed stays removed, for every call, while the host workspace keeps it. A file
it deleted or a directory it removed is not found by an open (`CreateFileW`, `NtCreateFile`,
`NtOpenFile`, `NtQueryAttributesFile`, `GetFileInformationByName`), a lookup, a listing of it or of its parent, a second removal,
a rename from it, or a create below it (a missing path, § "A name that is not there" below); and an
exclusive create of the name (`CREATE_NEW`, `FILE_CREATE`, `CreateDirectoryW`) makes it again as a
new object — an empty directory, a file without the host's content. The removal is the branch's
whiteout of the lower object, and every route that looks for a lower object by name honours it
(`FsCore::lower_stat_in_branch`; [AgentHarborFS.md § Copy-up Triggers & Whiteouts](../AgentHarborFS/AgentHarborFS.md#copy-up-triggers--whiteouts)).

A name the session took from the workspace names a new object when it is made again. A directory
made where the session removed a host link, or renamed a workspace directory away, is new and empty
as on the host — nothing the host still has at or below that name (a junction target's entries, the
renamed directory's) shows through it, and it is removed once the session empties it. A rename moves
the object: `MoveFileExW` / `rename(2)` of a workspace directory leaves nothing at the old name, and
the new name holds everything the directory held, the host's entries included; a renamed workspace
file is read at its new name only. The branch makes such a directory opaque and copies a renamed
directory's host entries up before it moves (cost: the subtree's bytes, once, on a backstore that
cannot clone). Until 2026-10-07 a directory made over a removed host junction listed the junction
target's entries and could not be removed, and a rename left the object at its old name and an empty
directory (or an unreadable file) at its new one
(`e2e_windows_sandbox_a_name_taken_from_the_workspace_is_a_new_object`, both transports: 33 of the
cells it compares differed from the host on edbb6283a, on each; [AgentHarborFS.md § Copy-up Triggers & Whiteouts](../AgentHarborFS/AgentHarborFS.md#copy-up-triggers--whiteouts)).

**A rename replaces only when asked (2026-10-08).** A rename of a workspace object onto an existing
name replaces it only when the caller asks — `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`
([MoveFileExW](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw)),
`ReplaceIfExists` / `FILE_RENAME_REPLACE_IF_EXISTS`
([FILE_RENAME_INFORMATION](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information))
— and then by NTFS's rules, as measured on the host (`rename_probe`, every rename API and flag combination
onto every kind of existing name): without replace any existing object collides
(`ERROR_ALREADY_EXISTS` / `STATUS_OBJECT_NAME_COLLISION`) — a directory, a read-only, open or
delete-pending file alike, and `MoveFileW` and the C runtimes' `rename` never replace; with replace a file
or a directory replaces a file, but not a directory, a read-only file (unless
`FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`), a delete-pending one or an open one (`ERROR_ACCESS_DENIED`);
with POSIX semantics an open file is replaced and its opens keep reading the replaced one, a directory
replaces only an empty directory (`STATUS_NOT_A_DIRECTORY`, `STATUS_DIRECTORY_NOT_EMPTY`) and a file no
directory (`STATUS_FILE_IS_A_DIRECTORY`); and a case-only rename of an object replaces nothing and keeps
it. NTFS and ReFS differ in two places, and the session answers as the workspace's volume does
(`FsCore::lower_volume_is_refs`, both measured): a case-only rename with POSIX semantics and without
replace collides with the object itself on NTFS and is made on ReFS; and a rename onto a delete-pending
name is `STATUS_DELETE_PENDING` on NTFS for every caller that may replace or has POSIX semantics, where
ReFS answers `STATUS_ACCESS_DENIED` (replace) and `STATUS_DELETE_PENDING` / `STATUS_NOT_A_DIRECTORY`
(POSIX semantics, a file / a directory) — without either, both collide. Every rename hook carries the caller's choice to the daemon (`WindowsRename`, appended to
`RenameRequest`), the WinFsp adapter passes its `ReplaceIfExists` on, and `FsCore::rename_with` /
`rename_in_branch_with` judge it (`RenameReplace`); a POSIX `rename(2)` still replaces. Whether a file is
open is its backstore copy's (`win_host_object::open_state`), which the copy is then renamed over in one
call with POSIX semantics, so a held handle keeps the replaced data as on the host; and a carve-out rename
reaches the host with the caller's `ReplaceIfExists` (`win_host_object::rename_as_host`). Until 2026-10-08
every rename replaced as `rename(2)` does: 469 of the 1152 cells `rename_probe` compares differed from the
host in a workspace directory on e8fa7e428, on each transport — a rename that may not replace replaced a
file, a directory replaced an empty directory, a replacing rename replaced a read-only and an open file,
and a case-only rename left a file unreadable (its backstore copy was removed as the "existing" name)
(`e2e_windows_sandbox_a_rename_replaces_only_as_on_the_host`;
issue `2026-10-07-a-rename-that-may-not-replace-replaces-an-existing-workspace-object`, fixed in `aab5cb9cc3`, closed by this
change). Not covered, each recorded in agent-harbor-pm: an open that does not share delete does not stop
a POSIX-semantics replace, as the backstore copy is opened sharing everything
(`issues/2026-10-08-a-workspace-open-that-does-not-share-delete-does-not-stop-a-posix-rename-replacing-it.md`);
in a carve-out the WinFsp volume refuses a rename onto an open or delete-pending name before the host is
asked, and a replacing one onto a read-only file is `STATUS_CANNOT_DELETE` — `FileRenameInformationEx` reaches
the host with its flags since the volume takes POSIX semantics (2026-10-08, the carve-out delete below), where
it was `STATUS_INVALID_PARAMETER`
(`issues/2026-10-08-a-rename-in-a-carve-out-is-judged-by-the-winfsp-volume-not-by-the-host.md`); and a
move between the workspace and a carve-out is refused
(`issues/2026-10-08-a-move-between-the-workspace-and-a-carve-out-is-refused.md`). Found by the same
runs: an empty directory outside the workspace listed as not found (every listing lacked `.` and `..`;
fixed 2026-10-10, § 5.8 "Directory listings: `.` and `..`"), `FindFirstFileW` of
a workspace name spelled in another case reports that spelling on NTFS
(`issues/2026-10-08-findfirstfilew-of-a-workspace-name-spelled-in-another-case-reports-that-spelling.md`),
and a delete-pending directory renamed through its own handle is refused `ERROR_ACCESS_DENIED` where NTFS
says `ERROR_FILE_NOT_FOUND`
(`issues/2026-10-08-a-delete-pending-directory-renamed-through-its-handle-is-refused-where-ntfs-says-not-found.md`).

A name that is not there is reported as on the host, judged against the same view. Windows tells a
missing **name** — the last component: `ERROR_FILE_NOT_FOUND` (2) / `STATUS_OBJECT_NAME_NOT_FOUND`
— from a missing **path** — a component before it that is missing or is a file:
`ERROR_PATH_NOT_FOUND` (3) / `STATUS_OBJECT_PATH_NOT_FOUND`
([NtCreateFile](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile)),
and `mkdir -p`, build scripts and runtimes branch on the difference. Every path-based call answers so
in the workspace — `FindFirstFileW` (whose pattern's directory is never its last component, so a
missing one is a missing path), `GetFileAttributes{,Ex}W`, `CreateFileW`, `NtCreateFile` /
`NtOpenFile`, `NtQueryAttributesFile`, `RemoveDirectoryW`, `DeleteFileW`, `MoveFileExW` (a new name
below a file is `ERROR_INVALID_PARAMETER`, as on NTFS), `CreateDirectoryW` — and so do host paths the
WinFsp adapter passes through. A create below a missing directory fails, and makes nothing.
POSIX has one `ENOENT` for both, so the core decides which component is missing in the session's
view (`FsCore::missing_component`) and the Windows daemon sends the second as
`agentharborfs_proto::PATH_NOT_FOUND_ERRNO`. Until 2026-10-06 every such name was a missing name, a
listing of a file failed `ERROR_IO_DEVICE`, and a create below a missing directory inside one the
session made succeeded (`e2e_windows_sandbox_a_missing_path_is_told_from_a_missing_name`, both
transports: 114 of the cells it compares differed from the host on ec3e088bb, on each).

A query by name reports what a query of a handle on the object reports. `GetFileInformationByName`
(Windows 11 24H2 / Server 2025, [docs](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-getfileinformationbyname))
is `NtQueryInformationByName`
([docs](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryinformationbyname)):
kernelbase maps `FileStatByNameInfo`, `FileStatLxByNameInfo`, `FileCaseSensitiveByNameInfo` and
`FileStatBasicByNameInfo` to `FileStatInformation`, `FileStatLxInformation`,
`FileCaseSensitiveInformation` and `FileStatBasicInformation` and makes that one call (disassembled on
Windows 11 26200), so the shim hooks the ntdll entry point and covers both, each query once. CPython ≥ 3.12
asks it first in `os.stat` / `os.lstat`, so it is what `pathlib`, `os.path.exists`, `shutil` and Python
build tools see. In the workspace — and for a host object on a drive the § 5.8 map redirects, unless
read-only passthrough is respelled past the map (§ 5.10) — the daemon looks the name up as a path query
does (`Request::StatByName`), so a removed name, a missing directory on the way and a delete pending fail as
on the host, and answers with the host's reply to the same query of the host object that holds the
object's metadata: the lower layer's object for one the session has not changed (every field is then the
host's), its copy in the backstore for one it has — what a handle on it is served on (a directory made in
the branch gets its empty backstore directory at the query, as at an open). Into that reply go the
object's identity (§ 5.8 "File identity": `FileId`, and `FileId128` as the index zero-extended), its
attributes and, for a link, the link's attributes and reparse tag; no directory is case-sensitive, as no
lookup in the session is. A class the call does not take fails `STATUS_INVALID_PARAMETER` and a buffer too
short for its class `STATUS_INFO_LENGTH_MISMATCH`, before the lookup, as on the host. Nothing is opened, so
nothing is copied up. Until 2026-10-08 no hook served it: the kernel looked the path up through the
device map on the AgentHarborFS volume, which does not implement these classes. Every existing object — a
workspace file, directory, hard link, junction or read-only file, one the session wrote, removed or marked
for deletion, a carve-out's and a read-only directory's on the workspace's drive — answered
`STATUS_INVALID_PARAMETER` (CPython then falls back to opening it, so its `os.stat` of them succeeded), and
every object the session made — a file, a directory, a junction — "not found", so Python's `os.stat` of a
file the session created raised `FileNotFoundError`: 80 of the 130 by-name cells compared differed from the
host on each transport (`e2e_windows_sandbox_a_query_by_name_reports_what_the_host_does`).

The same classes on a **handle** report what the host's handle does, wherever the handle is served. On the host a
handle's `FileStatInformation`, `FileStatLxInformation`, `FileCaseSensitiveInformation` and
`FileStatBasicInformation` reply is the query by name's, byte for byte — `EffectiveAccess` is the caller's
access to the object, not the handle's granted access (measured on Windows 11 26200) — and `FileIdInformation`
([`FILE_ID_INFORMATION`](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_id_information))
is the volume serial number and `FileId128` of `FileStatBasicInformation`. A workspace handle is a forwarded
handle on the object's backstore copy and answers them itself, with the overlay's identity patched in (§ 5.8
"File identity"). A handle on a host object the session passes through on a redirected drive — a carve-out's,
a read-only directory's — is on the AgentHarborFS volume behind the § 5.8 map, whose WinFsp driver implements
none of these five classes and answers `STATUS_INVALID_PARAMETER`. The shim's `NtQueryInformationFile` hook
then asks the WinFsp adapter, through the program's own handle, for the host's answer about the object that
handle is open on (`agentharborfs_proto::handle_query`: a WinFsp device control, which reaches the adapter's
`Control` with that open's context). The adapter holds a host handle of its own on every carve-out and
read-only object a program opens through the volume — a file's for its data, a directory's for its attributes
and extended-attribute information — sharing everything, opened with the program's open and closed with it,
so it asks the host the same query of the very object (`win_host_object::query_handle_class`), whatever has
become of the object's name since: a delete pending on it, a delete with POSIX semantics that took the name,
a rename on the host past the volume, another object made at the name. The host's reply is the answer, with
the attributes and reparse tag the volume reports for the handle put into it and no directory case-sensitive,
as for a query by name (`by_name::fill_handle_reply`); `FileIdInformation` is read from
`FileStatBasicInformation` (`by_name::handle_class_by_name`). Only for an open the adapter holds no host handle
for (an object of the branch, whose opens the shim forwards) is the object named from the handle's NT name (its
path under the letter's branch view, `volume_info::branch_view_path_of_handle`) and answered with the query by
name of it above, which the daemon asks of the host. The I/O manager's own checks come first and stand, as on
the host: `FileStatLxInformation` on a handle without `FILE_READ_EA` is `STATUS_ACCESS_DENIED`, a buffer shorter
than the class `STATUS_INFO_LENGTH_MISMATCH`; the adapter refuses the device control as the volume's own query
would be refused (`FileStatLxInformation` through an open not granted `FILE_READ_EA`; measured on NTFS and ReFS,
the other classes need no access of a handle). On the host a handle on an object whose delete is pending, or
whose name a POSIX delete took, reports `NumberOfLinks` 0 and every other field unchanged, and a rename changes
none (measured on Windows 11 26200, NTFS and ReFS). Until 2026-10-08 every such handle failed the five classes
`STATUS_INVALID_PARAMETER` where the host answers: 20 of the 28 handle cells the e2e compares for a carve-out's
and a read-only directory's file and directory differed from the host on each transport (agent-harbor-pm
`issues/2026-10-08-a-handle-on-a-carve-out-file-fails-the-stat-information-classes.md`). Until 2026-10-13 the
answer was always the query by name of the handle's name, which named nothing once the object had lost it: a
handle on an object with a delete pending answered with fields that were not the object's (`FileId` 0), one
whose name a POSIX delete took or the host renamed `STATUS_INVALID_PARAMETER`, and one whose name the host gave
another object answered for that object — 52 of the 112 nameless-handle cells the e2e compares differed from
the host on each transport, on NTFS and ReFS (agent-harbor-pm
`issues/2026-10-13-a-handle-whose-carve-out-object-lost-its-name-fails-the-stat-classes.md`). Not covered: a
workspace handle opened without `FILE_READ_EA` answers `FileStatLxInformation`, which the host refuses — the
forwarded handle carries the daemon's access, not the program's (agent-harbor-pm
`issues/2026-10-13-a-workspace-handle-answers-what-its-granted-access-does-not-allow.md`).

A directory is listed when a handle on it is read, not when it is opened. On the host an open of a
directory lists nothing — the file system enumerates it when the program asks — and an enumeration is an
access, which NTFS records in the directory's last-access time when last-access updates are on
(`fsutil behavior query disablelastaccess` 0 or 2, the default on a system volume;
[file times](https://learn.microsoft.com/windows/win32/sysinfo/file-times),
[fsutil behavior](https://learn.microsoft.com/windows-server/administration/windows-commands/fsutil-behavior));
a create in it moves the time on NTFS and ReFS alike. So the sandbox reads a directory's layers — its
backstore copy, the lower directory, a host directory outside the workspace — at the first
`NtQueryDirectoryFile` / WinFsp `ReadDirectory` / `readdir` of a handle on it (`FsCore`'s `DirListing`),
and that listing is the handle's from then on: an open only to read a directory's attributes, which every
`stat` makes, reads none of its entries and moves none of its times, and a listing holds what was made
between the open and the first read, as the host's does. The open still refuses, without listing, what
the listing would: a name that is not there, an object that is not a directory (`ERROR_DIRECTORY`).
Until 2026-10-08 every open of a directory — the interpose daemon's `windows_fd_open`, the WinFsp
adapter's `open` — listed it whole: on NTFS a directory the session made then reported a later
last-access time by handle than by name a moment before (`e2e_windows_sandbox_a_query_by_name_reports_what_the_host_does`
failed on every run whose temp root was on NTFS, the `NEWDIR` cells on both transports; on the ReFS Dev
Drive it passed), and on any volume a listing missed what was made after the open
(`e2e_windows_sandbox_a_directory_is_listed_when_read_not_when_opened`, both transports, compared with
the host's own answers for a directory on the same volume).

A directory the session has not changed reports the host directory's times by name and by handle, and
the session's own changes move them from there. On the interpose transport an open of a workspace
directory is served on its copy in the backstore — the forwarded handle must be on an object the session
owns: a handle on the host directory would let a relative `NtCreateFile` the shim does not see reach the
host workspace, and would go on reporting the host directory after the session changed it — so the copy
is made as a copy-up makes one, with the host directory's record (§ 5.8 "File size and times"). Opening
it, opening or making something below it, or querying it moves none of its times, as on the host; a
create in it moves its write and change times (and, on NTFS, its access time) from the host's; a listing
moves its access time where the host's volume would. Until 2026-10-09 three things broke that, on both
transports (agent-harbor-pm
`issues/2026-10-09-an-unchanged-workspace-directory-reports-times-the-host-directory-does-not-have.md`):
the workspace root's copy is the backstore root, made with the session, so an open of the root reported
the times of the session's start while its query by name reported the host root's, and a create in the
root moved only the former; every open of a directory and every create asked the file system to create
the copies above it again (`std::fs::create_dir_all` tries the create first), and on NTFS an attempt to
create a name a directory already holds moves that directory's last-access time (measured on the host:
`mkdir` of an existing `a\b` moves `a`'s), so a directory above the one the session worked in reported a
last access the host never recorded; and a create in a directory the session had not opened made the
directory's copy anew and gave it the host directory's times only after the new object was in it, so the
directory reported the host's times as if nothing had been made in it. Measured on cdbe7e8e2 with the
extended `e2e_windows_sandbox_a_directory_is_listed_when_read_not_when_opened` (an unchanged `kept`, a
nested `deep\inner` and `deep` above it, and the workspace root, each step's four times against the host's
own sequence for a directory of the same shape on the same volume): 10 violations with the temp root on
NTFS (`C:`), 8 on the ReFS Dev Drive (`D:`); 0 since. The first open of a directory below the root
already reported the host's times (the copy-up keeps them since f1cd59f83).

**Refusal is the exception.** It is allowed only where virtualization is not possible, and then:

- it fails closed, with the error the operating system itself returns for a denied operation;
- it is recorded in § 2.1 as a known limitation, naming the mechanism that would lift it;
- the work to lift it is tracked.

Today's refusals that meet this bar: children the shim cannot load into (the architecture gate of
§ 5.8, lifted by a shim for that architecture), processes started on the session's behalf by an
out-of-process broker (§ 2.1, where AppContainer mode is the boundary), and a drive-letter alias in
the interpose transport, which has no private device map to hold one (§ 2.1).

### Dual-mode architecture

The Windows local sandbox supports two operational modes **of the sandbox-isolation axis defined in § 1.1** — every "interpose" in this subsection means `--sandbox-mode interpose`, never `--fs-snapshots agentharborfs-interpose`. Both share the same interpose shim, Job Object lifecycle, and AgentHarborFS overlay; they differ in where the **security boundary** sits.

#### Mode A — Interpose mode (default)

The Detours-based interpose DLL is the **primary isolation mechanism** for filesystem, network, and process APIs. Job Objects provide process containment, resource limits, and deterministic teardown. Drive substitution (`DefineDosDevice`) maps a virtual drive letter to the AgentHarborFS overlay branch, and the shim rewrites all covered path operations to that overlay drive. Network hooks enforce connection policy; process hooks filter enumeration and block cross-session signals.

This mode offers the **best compatibility** with development tools, debuggers, profilers, and native Windows workflows. It does not require AppContainer support and works without elevation. A restricted token with lowered privileges and a low-integrity label can optionally be applied for additional defense-in-depth.

The trade-off is that a sufficiently determined adversary could bypass user-mode hooks by issuing direct `Nt*` syscalls from hand-crafted code. In the intended threat model — containing AI-agent-driven development workflows and their transitive tool dependencies — this is an acceptable posture because the agent orchestrator controls what code is executed and the interpose DLL is injected before the target process runs.

#### Mode B — AppContainer mode (opt-in, hardened)

Adds a per-session **AppContainer** as a kernel-enforced security boundary, a **restricted token** at **low integrity**, **process object DACLs** scoped to the session, and **WFP network rules** keyed to the AppContainer SID. In this mode the interpose shim still provides the developer illusion and dynamic policy UX, but the kernel enforces the security boundary as a backstop: even if hooks are bypassed, the AppContainer token lacks access to real host resources.

This mode is recommended for **high-risk sessions**, CI runners, or environments where the executed code is not fully trusted. It may have compatibility issues with some development tools that expect full-trust desktop tokens (e.g., certain debugger integrations, elevated installers, tools that probe for AppContainer restrictions).

#### Mode selection

- `--sandbox-mode interpose` (default): interpose-only isolation
- `--sandbox-mode appcontainer`: full AppContainer + interpose isolation
- Configuration files can set the default per user, project, or organization

Both modes are valid implementations of the cross-platform sandbox strategy. The project will ship interpose **sandbox** mode first (i.e. `--sandbox-mode interpose`, per § 1.1 — this is not a statement about `--fs-snapshots`) and add AppContainer mode as a hardening layer.

-- Windows mechanisms --

- **Security boundary (interpose mode):** **Job Objects** + **interpose DLL** hooks + optional restricted token. The shim enforces filesystem, network, and process policy at the Win32/NT API level.

- **Security boundary (AppContainer mode):** per-session **AppContainer** for legacy/unpackaged apps, launched with `SECURITY_CAPABILITIES`; optional stricter mode when compatibility allows. The kernel enforces the boundary; hooks provide UX.

- **Filesystem illusion and copy-on-write:** **AgentHarborFS**. Which AgentHarborFS _transport_ a session uses is a separate axis from this document's sandbox mode — see [§ 1.1](#11-two-orthogonal-axes-sandbox-mode-vs-filesystem-transport). On Windows the transport intended for end users is **WinFsp** (`--fs-snapshots agentharborfs` / `agentharborfs-winfsp`), where the kernel routes all filesystem calls through the AgentHarborFS adapter. The **interpose** transport (`--fs-snapshots agentharborfs-interpose`) uses the Windows hook set from `Windows-FS-Hooks.md` and FD forwarding; within _that_ transport, and only there, an individual open whose forwarding is declined falls back to a hidden WinFsp mount for that one file (see § 5.4 and `AgentHarborFS-Core-Testing.md` T8). That per-file fallback is not a ranking of the two transports.

- **Process cohorting and teardown:** **Job objects** for lifetime management, limits, and whole-session termination.

- **Dynamic filesystem policy:** supervisor-mediated approvals via the interpose shim and AgentHarborFS control plane.

- **Network isolation (interpose mode):** interpose hooks on `connect`, `bind`, `WSAConnect`, `sendto`, and DNS APIs enforce connection policy directly.

- **Network isolation (AppContainer mode):** **Windows Filtering Platform (WFP)** keyed to the per-session AppContainer SID, combined with hook-based bind/connect rewriting for localhost semantics.

---

## 2) Security & threat model

- Threat: potentially hostile tooling/code (from an AI agent or dependencies) attempting to read secrets, write to the host, tamper with other sessions, inspect host processes, or use the network unexpectedly.

- Objective: prevent writes outside approved locations; prevent reads of sensitive data without explicit approval; prevent process and network visibility/collision with the host; contain resource abuse.

- Security boundary:
  - **Interpose mode:** the interpose DLL hooks all covered Win32 and NT APIs before the target process executes. Combined with a Job Object, optional restricted token, and optional low-integrity label, this provides practical isolation for the intended threat model (AI-agent-driven dev workflows).
  - **AppContainer mode:** the sandboxed workload runs in a **unique per-session AppContainer** using a **restricted token** at **low integrity**. The AppContainer receives access only to session objects, explicit overlay/mount paths, and broker-approved handles. If a process bypasses hooks and issues direct `Nt*` calls, it still fails to reach real host resources because the AppContainer token has not been granted direct access.

- In AppContainer mode, the sandbox must avoid broad grants such as `ALL APPLICATION PACKAGES`, wide-open named pipes, global loopback exemptions, or persistent ACL edits to user directories. Access should be granted narrowly to the **session AppContainer SID** and only for the lifetime of the session.

### 2.1) Interpose-mode confinement boundary: what a child must satisfy, and the known gaps

Interpose mode confines a process only if the shim DLL can be **loaded into it** — that is what installs both the API hooks and the § 5.8 per-process device map. Two properties therefore bound what interpose mode can enforce; the sandbox is built to **fail closed** on the first and documents the second as a residual gap.

- **Architecture (enforced, fail-closed).** Windows refuses to load a DLL of a different machine into a process — a 64-bit shim into a WOW64 (x86) process, or an x64 shim into a native ARM64 / ARM64EC one. Such a child would run with neither the hooks nor the device map and could write to the host workspace (a measured escape via `SysWOW64\cmd.exe`; § 5.8). The sandbox **refuses to run any process it cannot inject into**: every creation path it controls creates the child suspended, checks its machine with `IsWow64Process2`, and terminates + fails (`ERROR_NOT_SUPPORTED`) anything that is not the shim's own machine. See § 5.8, "The architecture gate closes that escape by failing closed".

- **Same-architecture processes the shim never loads into (residual gap, in reach only of a different mechanism).** The architecture gate cannot help a process that is the _right_ machine but still starts without the DLL:
  - **Cygwin/MSYS2 `fork()`** copies the parent's address space and resumes at the fork-restore point, bypassing Detours' entry-point injection stub, so a forked-but-not-`exec`'d 64-bit child can run unhooked (`crates/agentharborfs-interpose-shim/src/windows/resume_hook.rs`; the `NtResumeThread`-coordinated fix is written but still dead code). Most workloads `fork`+`exec`, and the `exec` goes through the hooked `CreateProcessW` (where the architecture gate also applies); a child that `fork`s and then does real work without `exec` is the uncovered case.
  - **Creation paths that never reach a hooked API in an already-escaped (unhooked) process** — e.g. a process that itself lost the shim then spawns children — cannot be gated in-process, because there is no hook to run. The launcher's job object bounds such trees but does not inject.
  - **Out-of-process activation** (COM local/proxy servers, WMI `Win32_Process.Create`, the Task Scheduler, the service control manager, `ShellExecute` verbs brokered through explorer) asks a broker service to create the process, so the new process is a child of a _different_ parent (`svchost.exe`/`rpcss`, `WmiPrvSE.exe`, the Task Scheduler host, `services.exe`) the shim is not loaded into — it runs unconfined. Unlike the two rows above, the **request originates in the shimmed process** through a small set of client-side APIs, so the sandbox now **fails closed at that chokepoint** rather than treating the whole class as out of scope (measured 2026-09-30: every COM broker below activated for the operator's token, and WMI `Win32_Process.Create` was reachable — `bench/route-probe.ps1`). The gate lives in `crates/agentharborfs-interpose-shim/src/windows/activation_hooks.rs`, with the policy (a broker-CLSID denylist and the broker-CLI basenames) in `ah_win_image::activation_policy`; both are shared and unit-tested:
    - `ole32!CoCreateInstance` / `CoCreateInstanceEx` / `CoGetClassObject` are refused (`E_ACCESSDENIED`) for the WMI locator (`WbemLocator`/`SWbemLocator`), the Task Scheduler (`Schedule.Service`, legacy `CTaskScheduler`), `ShellWindows`, `ShellBrowserWindow`, `Shell.Application`, `MMC20.Application` and `WSMan.Automation` — **independent of `CLSCTX`**, because the WMI/Task-Scheduler/`Shell.Application` proxies are created in-process and only then broker the out-of-process call, so a local-server-bit test would miss them.
    - `ole32!CoGetObject` is refused for the `winmgmts:` and `new:` monikers WSH/PowerShell use to reach the same brokers without an explicit `CoCreateInstance`.
    - `advapi32!CreateServiceW/A` and `StartServiceW/A` are refused outright (installing/starting a service reaches `services.exe`); and the hooked `CreateProcess*` refuses launching the pure broker CLIs `wmic.exe`/`schtasks.exe`/`sc.exe`/`at.exe` as defense-in-depth.

    This is toolchain-safe: MSYS2, git, gcc, cargo and node never create these classes or services, and only these specific classes/executables are touched (all other COM, in-proc or out, passes through). **There is no opt-out.** The refusals are unconditional and read no environment variable or other in-process setting (see "Shim policy comes from the launcher" below). Pinned by `e2e_windows_sandbox_interpose_broker_policy_cannot_be_disabled_from_inside`, which sets `AGENTHARBORFS_INTERPOSE_BROKER_POLICY=0` for the sandbox, for the process itself and for its child and requires every activation to be refused.

    **What the client-side gate cannot close (residual, in reach only of a different mechanism):** it is a user-mode hook, so anything that reaches a broker _without_ calling the hooked client API defeats it — a hand-rolled DCOM/`ALPC`/RPC request straight to `rpcss`/`WmiPrvSE`/the SCM, a WMI/`Invoke-CimMethod` path that goes through the MI (`mi.dll`) client over WSMan/DCOM rather than `WbemLocator`, or any activation issued from a process that already lost the shim (the two rows above). `PROC_THREAD_ATTRIBUTE_PARENT_PROCESS` re-parenting is a related case: the hooked `CreateProcess*` still runs in the caller so the architecture gate fires, but injection into a child re-parented onto an unshimmed process is not guaranteed. **Recommended mitigation for the residual is a kernel boundary, not more hooks:**
    - **AppContainer mode** (§ 2, § 4.1, § 18) is the primary answer: the workload's token is a per-session AppContainer SID with no grant to the host workspace, so a process a broker creates on its behalf inherits no write access to protected paths even though it is unshimmed. This covers the COM/WMI/scheduler/SCM residual for a hostile-code posture. (SCM service _creation_ additionally requires privileges the unelevated default token — § 10 — does not hold; the probe confirmed `SC_MANAGER_CREATE_SERVICE` is denied to a standard token, so that specific route is already unavailable without elevation.)
    - A **restricted / lowered-integrity token** (§ 4.2) on the interpose-mode workload narrows what any brokered child can touch even without AppContainer.
    - A **job object with `JOB_OBJECT_UILIMIT_HANDLES`** (and the other `UILIMIT_*` restrictions) blocks the USER-handle/shatter and clipboard vectors that some `ShellWindows`/DDE brokering relies on; note that a job object bounds process _lifetime_ for the session cohort (§ 4.3) but does **not** by itself confine a process the broker parents outside the job.

  The first two rows' gaps are the direct-`Nt*`/unhooked-code residue already acknowledged in § 1 and § 2's boundary statement; the kernel-enforced answer to all three is AppContainer mode (§ 2, § 18), not the interpose hooks.

- **Shim policy comes from the launcher (enforced, fail-closed).** Every environment variable is controlled by the sandboxed process itself: it can set one for itself, or for any child it spawns, so a policy read from the environment is a one-line escape. Every setting that bounds a shimmed process, the blacklist, the writable carve-outs, the overlay list, the device-map directory and the broker policy, therefore reaches each shim from the launcher's trusted configuration for the session, written at injection time where sandboxed code cannot rewrite it. A child's shim reads that session configuration, never its parent's environment, so a process cannot weaken the policy of its children. A shim that finds no configuration for its session refuses to run the process. A debugging opt-out, if ever needed, is part of that configuration too.

- **Drive-letter aliases without the § 5.8 device map (refused, a limitation of that posture).** A `subst`, `DefineDosDevice` or drive-letter `NtCreateSymbolicLinkObject` inside the sandbox is virtualized as a session-owned entry in the private device map (§ 5.8, "Drive-letter aliases defined in the session"). The interpose transport has **no** private device map, so there is nowhere private to put one: unhooked, `DefineDosDevice` is serviced by CSRSS in the caller's logon-session map — the host's. There the shim refuses the request with `ERROR_ACCESS_DENIED` / `STATUS_ACCESS_DENIED`, as it does for a drive-letter link in any host DOS-device directory (`\GLOBAL??`, a logon session's) in every posture, and for the letters the session itself depends on (its workspace and backstore drives and every drive § 5.8 redirects). Pinned by `e2e_windows_sandbox_drive_aliases_are_refused_without_the_device_map`.

- **A path through an alias is classified by what the alias names when the path is classified (residual race).** The shim resolves an alias before it classifies a path (§ 5.11) and passes the caller's own spelling to the real call, which the kernel resolves again. A process that redefines the letter between the two — a race between two sandboxed processes, under their own control — makes the open reach the new target under the old class. Under the § 5.8 map the open still resolves through the session's map, so the workspace stays the branch and a redirected drive stays served by the adapter, which enforces the blacklist itself; what the race can reach is an un-redirected drive, as an unhooked access can (§ 1, § 2's boundary statement). The same window exists for a link swapped below a carve-out (§ 5.11, "Links in a writable carve-out"). The kernel-enforced answer is AppContainer mode.

---

## 3) Windows prerequisites

- A **currently supported and patched** Windows client or server release. Windows 11 is the primary target for local developer workflows.

- **AppContainer** support available for desktop apps, including `CreateAppContainerProfile`, `DeriveAppContainerSidFromAppContainerName`, `UpdateProcThreadAttribute`, and `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`.

- **WinFsp** installed and usable for the AgentHarborFS Windows adapter. The DIY developer environment and the Windows CI runner both install WinFsp from the upstream MSI, pinned to `DIY_WINFSP_VERSION` in `scripts/windows-devenv/toolchain-versions.env` (currently `2.1.25156`) with SHA256 verification (`WINFSP_SHA256_MSI`). The CI runner additionally starts an `agentharborfs-winfsp-host` mount on drive `Z:` before the Rust test job via `scripts/start-agentharborfs-winfsp-host-ci.ps1`, so the `windows_sandbox_agentharborfs_interpose_*` integration tests exercise the live mount on every run.

- The **AgentHarborFS Windows interpose shim** and **WinFsp adapter** available on the machine.

- **WFP** available for per-session network policy. For the common case, rule installation may be delegated to a minimal Windows service running with appropriate rights.

- Optional privileged helper/service available for:
  - WFP rule installation/removal
  - loopback alias provisioning or loopback exemption setup when enabled
  - hidden mount setup that needs elevated filesystem plumbing
  - optional container/VM support

- Optional support components for advanced modes:
  - ConPTY for interactive terminals
  - QEMU or equivalent for VM mode
  - WSL2 / Windows Containers / Hyper-V broker only when explicitly enabled

---

## 4) Isolation requirements (process view)

Windows has no PID namespaces, mount namespaces, or general-purpose unprivileged syscall filter equivalent to Linux seccomp. Process isolation is therefore composed from several layers.

### 4.1 Per-session AppContainer (kernel security boundary — AppContainer mode only)

- In AppContainer mode, every sandbox session creates or reuses a **unique AppContainer profile** named with the session ID. In interpose mode, this section does not apply; isolation is provided by the interpose DLL and Job Object.

- The launcher derives the AppContainer SID and starts the workload with `SECURITY_CAPABILITIES` attached through `STARTUPINFOEX` / `UpdateProcThreadAttribute`.

- The default capability set is minimal:
  - no network capability unless `--allow-network` is set
  - no broad filesystem grants
  - no access to host process objects except what is explicitly ACL'd for the session

- The AppContainer is **ephemeral** at the sandbox level:
  - profile created on launch
  - associated storage and ACLs used only for the session
  - best-effort deletion at teardown, with retry if handles remain open

- Compatibility mode uses **standard AppContainer**. A stricter mode may be added later for CI or high-risk sessions, but the baseline design should not depend on packaging every tool as MSIX.

### 4.2 Restricted token and integrity level

- The launcher can create a **restricted token** (mandatory in AppContainer mode, optional but recommended in interpose mode):
  - remove unnecessary privileges
  - remove elevation/admin SIDs
  - force a **low integrity** label

- The workload must not have `SeDebugPrivilege`, `SeLoadDriverPrivilege`, or similar dangerous rights.

- Any helper/service with elevated rights stays outside the sandbox and never hosts the workload.

### 4.3 Job object as the session cohort and teardown anchor

- All sandbox processes are placed in a **dedicated Job object**.

- The Job object is responsible for:
  - `KILL_ON_JOB_CLOSE` style deterministic teardown
  - active-process limits
  - memory and CPU limits
  - optional I/O and network rate controls where supported
  - session-wide accounting and observability

- The Job object becomes the authoritative list of sandbox processes for teardown and for same-session policy checks.

- **Teardown drains the job before anything is cleaned up.** When the top-level command exits, the launcher terminates the job and waits until every member process has fully exited before it returns and before any session resource (in particular the session backstore, [§ 10.3](#103-session-backstore-lifecycle)) is removed. Closing a kill-on-close job only _starts_ termination, and a process leaves the job's active-process count before its handle table is run down, so neither is a sufficient wait: the launcher pins every member by process handle (checked with `IsProcessInJob`, so a recycled PID is never mistaken for a member) before `TerminateJobObject` and waits on those handles (`JobObjectContainer::terminate_and_wait_empty`, `crates/ah-sandbox-windows/src/job_object.rs`; regression `crates/ah-sandbox-windows/tests/job_drain.rs`).

### 4.4 Interpose library for process APIs (developer illusion)

The Windows shim provides the Linux-like UX where process tools appear to operate only on the current session.

Hooked API families include:

- **Enumeration:** `CreateToolhelp32Snapshot`, `Process32FirstW`, `Process32NextW`, PSAPI enumeration, and `NtQuerySystemInformation(SystemProcessInformation)`.

- **Process open/manipulation:** `OpenProcess`, `NtOpenProcess`, `TerminateProcess`, `DebugActiveProcess`, and related inspection helpers.

- **Optional diagnostics:** functions that surface command lines, image paths, and process names.

Behavior:

- Results are filtered to processes in the same Job/AppContainer session cohort.

- Cross-boundary `OpenProcess`, `TerminateProcess`, `DebugActiveProcess`, and similar operations fail with `ERROR_ACCESS_DENIED` or `ERROR_INVALID_PARAMETER` / `ESRCH`-style behavior chosen for the API.

- If cohort state is unavailable, the shim **fails closed** rather than returning unfiltered host results.

#### The child's `PATH` is the host's (§ 1.2)

In interpose mode the sandboxed command gets `ah`'s own environment plus the session's control
variables, and its `PATH` is the host's with one change: the directory holding `ah` is put first, so
scripts in the sandbox can run `ah` subcommands. Environment variable names are case-insensitive on
Windows ([Environment Variables](https://learn.microsoft.com/en-us/windows/win32/procthread/environment-variables)),
so the variable is updated under the parent's own spelling (`Path` when `ah` was started from
Explorer, `cmd.exe` or PowerShell). If `ah`'s directory is already on `PATH`, that entry is moved to
the front rather than a second copy added, so the child's `PATH` is never longer than the host's.
Until 2026-10-13 only a variable spelled `PATH` was recognised: a parent with `Path` gave the child
two variables, `Path=<host PATH>` and `PATH=<ah's directory>`, and which one a program read depended on
how it searched its environment block. Pinned by the `sandbox::tests::*path_prepend*` unit tests
(`crates/ah-cli/src/sandbox.rs`).

`cmd.exe` resolves **no** bare command name — not even `ping` in System32 — once `PATH` is longer
than 8191 characters ([Command prompt line string limitation](https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/command-line-string-limitation);
measured: 8191 resolves, 8192 does not). That is host behaviour, which the sandbox passes through
unchanged: it never truncates `PATH`, and it logs a warning when the child's `PATH` is past the
limit. The test harness keeps its own `PATH` under the limit (`scripts/run-test-suite.sh`, via
`scripts/lib/windows-search-path.sh`, which drops duplicate entries and entries naming no
directory); `sandboxed_cmd_resolves_a_system32_tool_by_bare_name` in
`crates/ah-cli/tests/sandbox_backstore_lifecycle_windows.rs` pins that a sandboxed `cmd.exe`
resolves `ping`.

### 4.5 Process object DACLs as the enforcement backstop

- Every sandbox process object is created with a DACL that grants debug/terminate/query rights to:
  - the launching user (as needed)
  - **AppContainer mode:** the **session AppContainer SID**
  - **Interpose mode:** the session's Job Object identity (processes outside the Job cannot open session processes due to DACL restrictions)
  - the sandbox supervisor/service if required for teardown

- In AppContainer mode, each session uses a **different AppContainer SID**, so same-session debugging is allowed while cross-session access is denied by the kernel even if a caller bypasses the shim. In interpose mode, process DACLs provide defense-in-depth alongside the hook-based filtering.

---

## 5) Filesystem policy requirements

### 5.1 Baseline

- Present the host filesystem at its usual drive letters and paths to preserve developer muscle memory.

- The Windows sandbox uses **AgentHarborFS as the authoritative filesystem policy engine**. In interpose mode, the overlay root conceptually spans all relevant drive letters rather than a single Unix root.

- **Workspace roots** receive full copy-on-write overlay semantics.

- **Package-manager caches** and similar high-value warm directories are exposed at the same paths but are **overlay-backed by default**:
  - existing host cache contents are readable immediately
  - new writes go to the session upper layer
  - changes are discarded at teardown
  - **an open behaves as on the host (§ 1.2, implemented 2026-10-06).** The cache is an overlay of two layers — the session's copy of an object, when it has one, shadows the host cache's — and every disposition is honoured against that view: an open that may change a file only the host cache has (write access, `OPEN_ALWAYS` / `FILE_OPEN_IF`, an overwriting disposition) is served on a session copy that holds the host content, which is then truncated if, and only if, the disposition says so; an exclusive create (`CREATE_NEW`, `FILE_CREATE`) of a file either layer has fails `ERROR_FILE_EXISTS` / `STATUS_OBJECT_NAME_COLLISION`, and of a missing one makes it in the session; an open of a missing file without a creating disposition fails `ERROR_FILE_NOT_FOUND` / `STATUS_OBJECT_NAME_NOT_FOUND`; the open reports whether it found or made the file as the host does ([CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew), [NtCreateFile](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile)). No overlay-cache open reaches the host cache with a disposition that could create or change something there. The copy-up is made whatever the file's size: `interpose-max-copy-bytes` does not apply, because the per-file mounted-volume fallback below never serves an overlay-cache write (the adapter denies it, `passthrough_write_allowed`). Before this, a write-capable open of a host-only file was served on an empty session copy or failed with an I/O error, and an exclusive create was opened `OPEN_EXISTING` (`docs/AgentHarborFS-Overhead-Research-Log.md`, 2026-10-06). Implementation: `FsCore::fd_open_windows_overlay_cache` (`crates/agentharborfs-core/src/vfs.rs`); regression coverage: `e2e_windows_sandbox_an_overlay_cache_open_behaves_as_on_the_host` (every `CreateFileW` and `NtCreateFile` disposition on a host-cache file, a session-written one and a missing one, both transports, the file's content after each open, and the host cache unchanged after the session) and `agentharborfs-core`'s `windows_overlay_cache_open` tests.

- **The session's temporary directory** is a directory of the branch, never of the host. Every AgentHarborFS session points `TMP`, `TEMP` and `TMPDIR` at `<workspace>\.ah-tmp-<pid>` (`<pid>` is the `ah` process's), so that what tools spool into `%TEMP%` (gcc's assembler intermediates, for one) is written in the workspace, where the session may write, rather than refused by the outside-workspace write-deny of § 5.2. The interpose daemon makes the directory in the branch before any sandboxed process connects (`agentharborfs-daemon --branch-dir`, `AgentHarborFsDaemon::create_branch_directories`), and on the WinFsp transport `ah` also makes it in the mounted branch the § 5.8 map resolves the workspace's drive to, so a call that reaches the volume finds it too. The host workspace never holds it: no host process sees the entry, and the host workspace root's `LastWriteTime` and `ChangeTime` do not move. It goes with the branch — with the session's backstore, which the next session's sweep reclaims if the session was killed (§ 10.3) — so nothing is left behind to clean up. The workspace root in the branch reports the host root's times as before (the directory is there before the branch takes the root's record from the host). Until 2026-10-09 `ah` made the directory in the host workspace before launching the child and removed it after: the entry was visible to every host process (editors, file watchers, `git status`) for the session's life, a killed session left it behind, and every session moved the host workspace root's times (agent-harbor-pm `issues/2026-10-09-a-session-makes-its-temporary-directory-in-the-host-workspace.md`). Regression coverage: `e2e_windows_sandbox_session_leaves_the_host_workspace_root_untouched` (an idle session and one that writes in the root, on the interpose transport with the § 5.8 map on and off and on the WinFsp transport; the root's entries and times read on the host while the session runs and after it ends) and `agentharborfs-daemon`'s `test_daemon_windows_branch_dir_is_made_in_the_branch_not_on_the_host`.

- **Persistent writable carve-outs** are allowed only as an explicit opt-in for safe daemon-mediated stores or other narrowly justified cases.

- When `fd_open` declines forwarding for one file (T8), the open fails closed (`ERROR_NOT_SUPPORTED` / `STATUS_NOT_SUPPORTED`, naming `interpose-max-copy-bytes`), as on Linux and macOS. There is no mount to fall back to. When the session's transport _is_ WinFsp — the Windows default and the transport intended for end users — the mount is the data path. See [§ 1.1](#11-two-orthogonal-axes-sandbox-mode-vs-filesystem-transport).

- The sandbox must never expose the real backstore or hidden fallback mounts in user-visible path reporting.

### 5.2 Path classes

The Windows local sandbox tightens the generic AgentHarborFS capabilities into four practical classes:

| Category                          | Default semantics in Windows local sandbox                                                           |
| --------------------------------- | ---------------------------------------------------------------------------------------------------- |
| **Workspace**                     | Full overlay, writable, session-local upper, discarded at teardown                                   |
| **Overlay-backed cache**          | Read existing host data at same path; writes copy-up into session upper; discarded at teardown       |
| **Read-only passthrough**         | Read-only host access after policy approval; returns duplicated read handles, not direct path grants |
| **Persistent carve-out (opt-in)** | Explicit direct host read/write for daemon-mediated or otherwise approved safe stores                |
| **Blacklisted**                   | Always denied                                                                                        |

### 5.3 Secrets & sensitive paths

- Default-deny access to known sensitive locations such as:
  - `%USERPROFILE%\.ssh`
  - `%USERPROFILE%\.gnupg`
  - cloud credential directories
  - browser profile secrets
  - DPAPI-protected secret stores unless explicitly brokered

- Sensitive directories remain blocked even when the user selects a more relaxed static model.
- Agent Harbor's own sensitive state is hidden in every profile and cannot be un-hidden: the daemon and CLI databases (`daemon.sqlite`, `state.db` and their `-wal`/`-shm`/`-journal` files), the key files (`chat-history.master.key`, `sandbox-capability.key`), `recordings/`, the credential `vault/`, the connector proposal directory `connector-proposals/` (the approver credential), the credential registry's `credentials/keys/` and its login acquisition directory `credentials/temp/` (the throw-away HOMEs in which `ah credentials add` and `reauth` run an agent's login; an interrupted login leaves its token there), and the key store `keys/` (the remote-server API keys `ah server add` writes as `keys/<name>.apikey`) beside every user configuration file — in `$XDG_CONFIG_HOME/agent-harbor` (default `~/.config/agent-harbor`), the platform user configuration directory, `$AH_HOME` and the directory of the file `AH_USER_CONFIG_LOCATION` names ([Sensitive-Data-Sources.md § Session availability](../Sensitive-Data-Sources.md#session-availability-three-conditions-all-required); the path set is [`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)). The set names entries, not Agent Harbor's directories, so the daemon socket under `$AH_HOME` stays reachable, and so do the user `config.toml` and the registry's `accounts.toml`. No sandboxed workload needs a stored key: the daemon, which reads the server keys, and the launcher, which reads the registry and projects an account into the agent's environment or an AH-owned projection directory ([Credentials-Management.md](../Credentials-Management.md)), both run outside the sandbox, as do the login flows. A nested `ah` inside a session cannot use the user's stored server keys or registry accounts; the key of a remote launch travels with that launch. Not covered: the key store beside a user configuration file that only the system file's `user-config-location` key moves, and a credentials directory that only the `credentials.storage-path` setting moves (the set is resolved from the environment; internal issue record). The user `config.toml` must stay readable, so an `api_key` written inline into it would be readable too; Agent Harbor never writes one, and moves one it finds into `keys/` when a command loads the server catalog ([Remote-Mode.md](../Remote-Mode.md) RMODE-REQ1). An inline key in a configuration Agent Harbor may not rewrite (a dotfiles link into the Nix store) stays readable until the user removes it from the file's source, as the command's warning asks. A read-write carve-out nested strictly inside a hidden path (the session's own `recordings/<session>/artifacts`) stays reachable. On Windows the set is part of the AgentHarborFS branch policy's blacklist (`PathPolicyBuilder`, `platform_default_sensitive_paths`), and the classifier lets a writable carve-out strictly inside a blacklisted path win (`FsCore::blacklist_covers`); that policy governs only the paths the branch serves. For `ah agent start`, the kernel enforces the set on the host's own paths, as § 5.3.1 describes.
- The local stores of the mail and chat clients (the Slack, Discord, Telegram Desktop, Signal and WhatsApp desktop apps, Apple Messages and Apple Mail, Outlook, Thunderbird, Evolution and the other clients [`ah_domain_types::client_stores`](../../crates/ah-domain-types/src/client_stores.rs) lists) belong to the same set since SDS9 and are hidden the same way, so the history those clients hold reaches a session only through the daemon's history adapters ([Sensitive-Data-Sources.md § History adapters as implemented (SDS9)](../Sensitive-Data-Sources.md#history-adapters-as-implemented-sds9)).

### 5.3.1 Agent Harbor's state on the host is hidden by the kernel

A Windows sandbox launch hides Agent Harbor's sensitive state on the host from its workload with Windows access control, not only the interpose shim. The shim is a user-mode layer a process can leave (§ 2.1); access control is decided by the kernel on every file the workload opens, whatever API it calls and whether or not the shim is loaded into it. Status: implemented for `ah agent start`'s Job Object launch (audit SEC-699). ☐ Target: `ah sandbox`'s AgentHarborFS launches (§ 5.8) apply it too.

**What is hidden** is the set every platform hides, from one definition ([`ah_domain_types::windows_state_hiding`](../../crates/ah-domain-types/src/windows_state_hiding.rs), consuming [`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)):

- each Agent Harbor state root **whole**: `%LOCALAPPDATA%\agent-harbor`, `%APPDATA%\agent-harbor`, `$AH_HOME`, and the XDG state directories `%XDG_STATE_HOME%\agent-harbor` and `<home>\.local\state\agent-harbor` (for `HOME` and `USERPROFILE`). Hidden whole, a root hides what Agent Harbor keeps there without naming it in the entry list: voice captures, database backups, the LLM proxy's device token, the remote-server keys, the sessions' secret directories (`session-secrets\<id>\`, where launches create them), and any store added later;
- every entry of the shared sensitive set on Windows (`agent_harbor_sensitive_paths_on_host`, § 5.3), which adds the paths outside the roots: the credential vault, key and temp directories and the server key store in `~\.config\agent-harbor`, the paths the `AH_*` overrides name, and the mail, chat and browser stores.

A root is kept entry by entry instead of whole, with a warning, when hiding it whole would hide more than Agent Harbor's state: a drive or share root, the user's home or an ancestor of it, the workload's home, or a root the launch itself grants read-write (the rule of [Local-Sandboxing-on-Linux.md](Local-Sandboxing-on-Linux.md) § 5.4.1).

**What stays reachable inside a hidden path:** the user configuration files there (`%APPDATA%\agent-harbor\config.toml`, `$AH_HOME\config.toml`, an `AH_USER_CONFIG_LOCATION` target), read-only; and each path the launch hands its workload read-write (its working directory, its agent's home, its read-write grants such as the session's artifact directory, and the session's secret directory when the launch hands one), for that launch only. A session therefore reaches its own secret directory and no other session's. Every directory below a hidden path keeps its attributes readable and can be passed through, so a carve-out is reachable by its path; nothing in a hidden directory can be listed, read, written, deleted or have its permissions changed.

**Mechanism.**

- **Token.** The workload is created under a **restricted token** (`CreateRestrictedToken` with `DISABLE_MAX_PRIVILEGE`, so it holds no privilege but bypass-traverse). Its restricting SIDs are the launcher's user, its enabled groups and `RESTRICTED`, so the workload reaches what the user reaches; plus the **sandbox SID**, a **session SID** of its own, and one **carve-out SID** per carve-out of the launch. These SIDs are derived (`S-1-9-…`, SHA-256 of a label; a carve-out's label names its path and access) and belong to no account. Every process the workload creates inherits the token.
- **Hidden paths.** Each hidden path holds an explicit **deny** of the sandbox SID, inherited by everything below it (on directories, everything but attributes and traversal; on files, everything), so a file Agent Harbor creates there while a session runs is hidden as well. A hidden path that is a junction or link carries the entries on its target. The workload runs as the owner of the files it must not reach, and an owner may always rewrite an object's permissions: each hidden path therefore also holds an `OWNER RIGHTS` (S-1-3-4) entry granting the owner `READ_CONTROL` and `WRITE_DAC`, which replaces the owner's implicit rights, so the sandbox deny before it applies to them.
- **Links.** A hidden entry that is a link (a junction or a symbolic link) is hidden on its target; the link itself denies the sandbox SID deleting, rewriting and changing it (set on the link, opened without following it, propagating nothing), and the directories above the target are guarded as a hidden entry's are (its parent always, up to the user's profile for a target inside it).
- **Override places.** `AH_RECORDINGS_DIR` is created when missing and hidden whole. The directory of an override file (`AH_DAEMON_DB_PATH` and its companions, `AH_CHAT_HISTORY_KEY_FILE`) outside every hidden root is created when missing with its protection in the create call itself, every missing directory above it refusing the workload new entries, and is hidden whole, so what Agent Harbor writes there later is hidden from its creation. The directory holding the outermost level a launch created (the place's parent when nothing above it was created) is guarded, so neither the place nor a created level above it can be moved away and replaced. Each directory a launch creates there is recorded by its file ID in a state root hidden whole, out of every workload's reach. An existing one is Agent Harbor's only when that record names it with the identity it has now, and is then hidden whole again; any other one, whatever it is called or carries, is left as it is and named in a warning on every launch (SEC-855).
- **Directories above them.** The parent of every hidden path, and for a path in the user's profile every directory up to the profile, denies the sandbox SID deleting or renaming itself, deleting or renaming a child through it, and changing its permissions or owner (with the same `OWNER RIGHTS` entry), without being hidden: a hidden path cannot be moved away and replaced by one the workload controls. Agent Harbor's own directories among them (an `agent-harbor` configuration directory and its `credentials`; never the user's or the workload's home) also deny creating files and directories in them, and Agent Harbor's own entry directories outside the roots (the credential `vault`, `keys` and `temp`, the server key store `keys`) are created, empty, before the hiding, so the workload cannot create one first. A directory with no access control at all (a NULL DACL) is refused rather than given only these entries.
- **Carve-outs.** Each carve-out holds an explicit **allow** of its own carve-out SID, which the access check reads before the inherited deny. A read-write carve-out allows everything but taking ownership.
- **Processes.** The token's default DACL lets the session's own SID in first, then denies the sandbox SID, then grants `OWNER RIGHTS` only `READ_CONTROL`, then lets the user and SYSTEM in: a workload reaches its own processes and threads and no other session's. The `OWNER RIGHTS` entry matters because every workload runs as the owner of these objects, and an owner otherwise keeps the right to rewrite an object's permissions whatever its entries deny. The launcher (before it starts a workload) and the daemon (at start-up) deny the sandbox SID, on their own process object, on their token, and on each of their threads running at that moment, every right that reaches memory, threads, handles, tokens or permissions (terminating, creating threads or processes, `PROCESS_VM_*`, duplicating handles, querying or setting information, which includes opening the token, suspending, getting or setting a thread's context, impersonation, every token right, changing permissions or owner), with the same `OWNER RIGHTS` entry; waiting on them stays allowed. Each also sets its own token's default DACL to deny the sandbox SID everything first (then `OWNER RIGHTS` `READ_CONTROL`, the user, SYSTEM), so a thread or a helper process it creates afterwards is denied to a workload from the moment it exists; the named pipes a workload talks to (the interpose supervisor, the drive alias broker, the daemon's) carry explicit descriptors (the user and SYSTEM) instead of the default DACL; a workload process created with its restricted token takes that token's default DACL, not the launcher's, and so does its own token (the process runs on its own copy of the restricted token, whose permissions come from that default DACL). This covers threads and helper processes created after the protection without a descriptor of their own (and what such a helper creates the same way, which a workload is then refused too). Either refuses to go on when it cannot protect itself: the launcher refuses the launch, the daemon refuses to start.
- **Durable and idempotent.** The entries name SIDs no unsandboxed process holds, and a launch adds only those still missing. Inheritable entries are carried to a directory's existing contents when first added (over a large browser profile, the first time can take minutes); a marker entry is added only after that propagation finished, and a directory without it is propagated again, so an interrupted first launch is completed by the next one. Preparations in one logon session are serialized by a named mutex that denies the sandbox SID (with the same `OWNER RIGHTS` entry); a launch that waits more than 10 minutes for it is refused rather than left hanging. The entries stay after the launch; Explorer shows the derived SIDs as unknown accounts.
- **Fail closed.** Before the workload starts, the launcher checks the plan against the real token with `AccessCheck`: each existing hidden path, and each direct child of a hidden directory, must deny reading or listing, writing, deleting, and changing its permissions or owner; a child found reachable (a file moved in with permissions of its own) is hidden on the spot and checked again. Each guarded parent must deny deleting a child, and each carve-out must grant what it allows. A hidden path on a network volume is refused: the file server checks access with the user's network identity, never with the restricted token. A failure to create a root or entry directory, to change the permissions of one of Agent Harbor's paths or of a hidden path's parent, or to build the token, or a failed check, refuses the launch.
- **Other programs' stores.** The mail, chat and browser stores are hidden the same way where the launcher can change their permissions. Where it cannot (a folder whose permissions the user may not change), the launch goes ahead and names the store in a warning.

**☐ Planned: the daemon recognizes a sandboxed client by its token** (milestone M9p of the status-row plan). For each connection to one of its pipes the daemon reads the client's token by impersonating the client, never by looking up the client's process ID, which could name a later process. The launch's token carries a mark that says it is sandboxed and one that names its session (today the sandbox SID and the session SID; the design that meets the first ☐ Target below decides what they are then), so a launcher's claim is matched to it. A token of the user that carries no such mark, and is neither restricted nor an AppContainer's, is unsandboxed. Any other, and one the client does not let the daemon read, is unknown and is refused what a sandboxed client is refused. The first ☐ Target below is met before this is switched on (milestone M9n). _Design decision, reversible:_ the token and not the job object is the mark, because the pipe itself hands the daemon the client's token, while a job is found only through a process ID.

**Not covered (residual).** The hiding is a file-access boundary inside the user's own account, not a separate identity:

- **☐ Target: the hiding holds against code that manipulates its own token (SEC-738).** Until SEC-738 is closed, every Windows sandboxed launch warns on standard error (and in the log) that this target is not yet met. Meeting the target needs a different design (an allow-list token, integrity labels, or AppContainer mode), recorded with its options in the internal issue record.
- **☐ Target: the hiding is complete for Agent Harbor's own state (SEC-855).**
  - A hidden entry that is a link is guarded on the link and the target's parent too (SEC-855).
  - The directories an override names (`AH_RECORDINGS_DIR`, and the directories of `AH_DAEMON_DB_PATH` and `AH_CHAT_HISTORY_KEY_FILE`) are created and guarded before a workload runs (SEC-855).
  - Renaming an ancestor of a hidden path outside the user's profile does not expose a hidden entry (SEC-855).
  - Files deeper than a hidden directory's direct children are hidden too, including one with protected permissions of its own and one moved in (SEC-855).
  - The read-only carve-out of `config.toml` survives an atomic rewrite (SEC-855).
  - Agent Harbor's helper processes (the session-file writer helpers, the LLM proxy), and the threads the launcher and the daemon create after protecting themselves, get the restricted permissions, not the defaults (SEC-855).
- Accepted: the user's other unsandboxed processes (a shell, the desktop shell, a browser, an IDE) and same-user brokers (an out-of-process COM server, the Task Scheduler) are outside this boundary. The boundary against them is AppContainer mode (§ 2, § 4.1) or a separate account (internal issue record), SEC-738.
- Accepted: volume shadow copies and restore points taken before the first hidden launch keep the earlier permissions of what they hold. Operator guidance: rotate keys that existed then.

Compatibility: a restricted token is refused by a few services that reject restricted callers (some credential stores and COM servers); a workload that needs them runs unsandboxed. A hidden path on a network volume (an `AppData` redirected to a server share) refuses every launch, and so does a hidden entry that is a link whose target is missing, until it is removed.

Implemented by `ah_sandbox_windows::state_hiding` (and `ah-cli`'s `agent::windows_state_hiding` for `ah agent start`); verified on a real Windows host, one test per hidden class plus the guards, process access, privileges, junctions, moved-in files and a launch with the interpose shim injected, by `crates/ah-sandbox-windows-e2e-tests/tests/state_hiding_tests.rs` (workflow `windows-sandbox-state-hiding.yml`).

### 5.4 Dynamic read allow-list (default mode)

- The default mode is **block until approved**.

- Path-based operations are intercepted by the Windows hook set described in `Windows-FS-Hooks.md`, including at minimum:
  - `CreateFileW`, `CreateFile2`, `NtCreateFile`, `NtOpenFile`
  - attribute and enumeration APIs
  - rename/delete/metadata APIs
  - path reporting APIs such as `GetFinalPathNameByHandleW` (and the wider name surface those rewrites must cover — see § 5.11)

- On first access to a non-allowed path:
  1. the calling thread blocks in the shim
  2. the shim sends a request to the supervisor/AgentHarborFS server
  3. the supervisor consults merged policy and prompts the human if needed
  4. approval updates session policy immediately, without restarting the process

- **Approve:**
  - for workspace or overlay-backed cache paths, AgentHarborFS opens/materializes the correct upper object and duplicates the resulting handle into the sandbox process
  - for approved read-only passthrough paths, the broker duplicates a read handle rather than granting broad directory ACLs
  - if FD forwarding is declined **for that individual file** (the bounded `AgentHarborFS-Core-Testing.md` T8 case), the open fails closed (`ERROR_NOT_SUPPORTED` / `STATUS_NOT_SUPPORTED`, naming `interpose-max-copy-bytes`), as on Linux and macOS, never the real host syscall path. There is no mount to fall back to.

- **Deny:** return `ERROR_ACCESS_DENIED` / `STATUS_ACCESS_DENIED`.

- **Critical invariant:** the shim must never fall back to real unhooked syscalls for covered operations. If the AgentHarborFS server is unavailable, the operation fails.

### 5.5 Static RO/overlay mode (opt-in)

- Provide a read-only view with a configurable blacklist of sensitive directories and a configurable set of overlay-backed writable paths.

- No interactive gating.

- Intended for trusted or non-interactive workloads.

### 5.6 Windows-specific path correctness requirements

Windows path handling must normalize and preserve semantics for:

- drive-letter paths (`C:\...`)
- drive-relative paths (`C:foo`)
- UNC paths
- `\\?\` long paths and device paths
- junctions and reparse points
- case-preserving but case-insensitive lookup
- 8.3 short names where enabled
- alternate data streams (`path:stream`)
- reserved DOS device names (`NUL`, `CON`, `CONIN$`, `CONOUT$`, `COM1`, …)

The shim and AgentHarborFS server must canonicalize these consistently before policy lookup and auditing.

**8.3 short names (implemented 2026-09-24; the rule lives in `crates/ah-win-short-names`, the in-sandbox oracle in `crates/agentharborfs-interpose-shim/src/windows/short_names.rs`).** Every root the shim classifies against — workspace, backstore, overlay caches, blacklist, carve-outs — is compared in its long spelling, and a path component is resolved only where it could make a difference: the preceding components already name a root's first components, the component differs from the root's, and it is shaped like an 8.3 name. The question asked is "what is this root component's DOS alias?", asked of the **host** volume (a redirected drive is respelled to its pre-redirect volume-GUID name, never resolved through the § 5.8 device map) and cached per process. That covers auto-generated aliases (every NTFS/FAT-generated one contains `~`) and administrator-assigned custom ones alike; a root component that did not exist when first asked about is asked again for a `~` spelling, and one whose parent cannot be listed is compared by file identity. The blacklist, carve-out and overlay tests apply to that spelling as well as to the caller's raw one — before this they compared the raw spelling only, and a native Win32 reader printed a blacklisted file through its short spelling (`e2e_windows_sandbox_interpose_short_name_spellings_classify_like_long_ones`). Junctions, symbolic links, hard links and trailing-dot/space stripping are other aliasing mechanisms and are not resolved by this rule.

The WinFsp adapter applies the **same rule, from the same crate,** before its own § 5.2 enforcement (`deny_if_blacklisted`, `deny_if_readonly_write`, the writable-carve-out test): every classification goes through `AgentHarborFsWinFsp::classify_for_branch`, which resolves the host path against the branch's policy roots with a direct host oracle (the adapter runs outside the sandbox, so its drive letters are the host's) and only then calls the lexical `FsCore` classifier. The shim is the first line; the adapter is defence in depth for whatever reaches the volume without it — the kernel's image loads, loader activity before the shim is attached, processes it cannot be injected into, a future hook gap. Before this the adapter compared the lexical path, so a short spelling of a blacklisted file was `ReadOnlyPassthrough` there and was re-opened on the host for any such caller. Only the classification uses the resolved spelling; the path an open is performed on is never rewritten. Pinned without any shim in the path by `short_spellings_of_blacklisted_paths_are_denied_without_the_shim` (`crates/agentharborfs-winfsp-host/src/main.rs`).

**Reserved DOS device names (2026-09-24).** A name the Win32 layer opens as a device must be passed to the real API, and a name it opens as a file must be mediated; both directions matter, because passing a file through is a write the sandbox does not see. The shim decides by asking the OS's own DOS-path parser, `RtlIsDosDeviceName_U` — the function `RtlDosPathNameToNtPathName_U` consults when `CreateFileW` converts a path — rather than by matching the documented name list ([Naming Files, Paths, and Namespaces](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#naming-conventions): `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, `COM`/`LPT` + `¹²³`; plus the console names `CONIN$`/`CONOUT$` from [`CreateFileW`](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew#consoles)). The list is not a fixed function of the name: on Windows 11 (measured on 26200) `nul.txt`, `con.txt` and `com1.log` are ordinary files, `CON`/`COM1` are devices only as a bare name, `NUL` is one in every directory, `COM0`/`LPT0` are not devices, and trailing dots, spaces and a trailing `:` are ignored. The shim used to follow the documented "`NUL.txt` is equivalent to `NUL`" rule and did not know `CONIN$`/`CONOUT$`, so with the § 5.8 net off a workspace `nul.txt` was written to the host, and MSYS2 `git`'s `CONOUT$` became a failed daemon open of `<cwd>\CONOUT$`. `\\?\` and `\??\` paths bypass Win32 parsing, so under them only a single component (`\??\nul`, `\\.\CONOUT$`) names the device. Pinned by the shim's reserved-name unit tests — which check each name against what `CreateFileW` actually does on the running system — and by `e2e_windows_sandbox_interpose_reserved_stem_files_stay_in_the_overlay`.

**Paths past `MAX_PATH` (2026-11-19).** `std::fs` adds the `\\?\` extended-length prefix to a path automatically once it is long enough to need it; a raw Win32 call (`CreateFileW`, `GetFileAttributesW`, `SetFileAttributesW`, …) does not, and without it Win32 enforces the classic 260-UTF-16-unit `MAX_PATH` ceiling regardless of what the underlying volume supports. `agentharborfs-daemon`'s `windows_fd_open` makes exactly such a raw call — it needs the real `HANDLE` to `DuplicateHandle` into the sandboxed process, which `std::fs` cannot hand out — against the session's **backstore** path, which for an overlay-backed cache object (§ 5.2 row 2) nests the object's entire original absolute path a second time under the backstore root (`FsCore::overlay_cache_upper_path`). That doubling can push an otherwise unremarkable host path past the ceiling on a sufficiently deep or long-named temp root: the unprefixed `CreateFileW` then failed `ERROR_PATH_NOT_FOUND`, surfaced to the sandboxed process as `STATUS_OBJECT_NAME_NOT_FOUND` — indistinguishable from "this file genuinely doesn't exist," even though the path is valid and NTFS/ReFS serve it fine once asked the right way. Not a drive-letter-specific defect: purely a function of the resulting path's length (agent-harbor-pm `issues/2026-10-14-overlay-cache-creates-fail-object-name-not-found-when-the-session-is-on-c.md` — the `C:` repro merely happened to use a temp root long enough to cross the ceiling; the `D:` one it was compared against happened to be short enough not to). Fixed by `agentharborfs_core::win_host_object::long_path_wide`, which every raw Win32 file-API call in that module (and `windows_fd_open`'s `CreateFileW`) now builds its wide string through: it adds the `\\?\` prefix once the path is long enough to need it, and leaves shorter paths — the overwhelming majority — unprefixed, so a trailing dot or space in the final component keeps behaving as it does everywhere else in this codebase (a verbatim path takes such a component literally instead of stripping it). Regression coverage: `agentharborfs-daemon`'s `test_daemon_windows_fd_open_overlay_cache_create_survives_a_long_backstore_path`.

### 5.7 Regression detection

The canonical end-to-end regression detector for filesystem-isolation breakage on Windows is:

- **Test:** `windows_sandbox_agentharborfs_interpose_does_not_leak_writes`
- **File:** `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`
- **Assertion shape:** Invokes the real `ah sandbox --fs-snapshots agentharborfs-interpose -- bash -c 'touch <marker>'` via `env!("CARGO_BIN_EXE_ah")`, then asserts `<marker>` does NOT exist on the host workspace after the sandbox exits.

This test exists because the entire Windows-sandbox e2e suite at `crates/ah-sandbox-windows-e2e-tests/tests/*.rs` exercises Detours-based DLL injection via the test-only `inject::launch_with_dll()` helper, which bypasses the real CLI path. Prior to 2026-05, a regression shipped in which the CLI's Windows branch called `run_in_job_object()` (no DLL injection) instead of a DLL-injecting variant, so every interpose-mode sandbox spawned an un-hooked child that wrote straight to host NTFS. Every helper-based test passed because the helper injected the DLL itself; nothing tested the real CLI path. The test above closes that gap.

**Any future change to the Windows sandbox path — including but not limited to**:

- the `ah-cli` Windows branch in `crates/ah-cli/src/sandbox.rs`
- `ah-sandbox-windows`'s `run_in_job_object_with_dlls` entry point
- the AgentHarborFS interpose shim DLL (`crates/agentharborfs-interpose-shim/src/windows/`)
- the AgentHarborFS daemon's Windows `FdOpen` handler
- the WinFsp adapter's mount/teardown sequence
- the AgentHarborFS control-path discovery used by the `ah-cli` test suite

— **must keep this test passing**. A failure of this test in CI is the canonical "isolation broke" signal: do not mark the test `#[ignore]`, do not weaken the assertion, do not raise the threshold. Investigate the regression instead.

A lint-style meta-test
`e2e_cli_level_coverage_exists_for_each_inject_helper_test`
(also in `sandbox_workspace_agentharborfs_windows.rs`) scans the helper-based e2e tests for new `inject::launch_with_dll` callers and verifies a CLI-level counterpart exists for each filesystem-isolation property. New helper-based tests must either get a CLI counterpart added to the same file or be listed as explicitly non-filesystem (process enumeration, network policy, etc.).

The same regression-detection shape exists on Linux (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_linux.rs::linux_sandbox_agentharborfs_interpose_does_not_leak_writes`) and macOS (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_macos.rs::macos_sandbox_agentharborfs_interpose_does_not_leak_writes`); cross-platform consistency between them protects the FD-forwarding / shim-hook coverage across the three target platforms.

### 5.8 M4 safety-net subst (defense in depth)

> Implementation status: until [WA3d](../../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org), the Windows interpose launcher still mounts
> a WinFsp volume as the § 5.8 device-map target and the T8 fallback. WA3d also
> removes the T8 decline on Windows: a read-only open of a lower-only file is
> forwarded a read-only handle to the lower file, and an open that may write is
> copied up in the daemon with no size limit.

**`subst` is NOT the primary isolation mechanism in `agentharborfs-interpose` mode — the shim's hook coverage is.** Every path-level Win32/NT call in the sandboxed child is intercepted and forwarded to the AgentHarborFS daemon (see `AgentHarborFS.md`:127-134 and `Windows-FS-Hooks.md`). If `subst` were the primary mechanism, we would be in **WinFsp mode** (`--fs-snapshots agentharborfs` on Windows), where the WinFsp adapter is the kernel-enforced mount and the substituted drive letter is the actual data path.

The interpose transport installs no device map and mounts no volume. The shim's hooks are its only mechanism, as on Linux and macOS. The per-process device map below belongs to the WinFsp transport, where it is the data path.

The target used to be an unreachable NT device (`\Device\AgentHarborFsSafetyNet_<session-id>`), chosen so an unhooked resolution would fail outright. That is incompatible with a whole-drive redirect: the workspace's drive also carries every other path the child legitimately needs, so once the map became live (`4746bd2ce` fixed its handle lifetime) the unreachable target took `bash.exe`, its MSYS runtime DLLs and the injected shim DLL down with it and every session died at image load with `STATUS_DLL_NOT_FOUND`. It also contradicted M4's "`ReadOnlyPassthrough` READS still succeed" and M5's "must not break `rustc.exe` self-exec or `link.exe` system-lib access". The branch root satisfies both because it presents the drive-shaped layout (`AgentHarborFS-Per-process-FS-mounts.md` § "Drive-Shaped Branch Layout"), so non-workspace paths on that drive pass through to the host volume while the workspace subtree stays CoW-isolated. See the decision record of 2026-07-30 in `Windows-Sandbox-Path-Class-Enforcement.milestones.org`. The unreachable-target mechanism is retained and still pinned by `e2e_windows_sandbox_interpose_safety_net_catches_hook_gap` against an unused drive letter, where a whole-drive redirect has no legitimate paths to sever.

- **The mount the launcher waits for is the mount it started.** Whoever starts an `agentharborfs-winfsp-host` — the provider for the shared per-user mount, or a test for a dedicated drive letter — reports it ready only when the host at the mount point identifies itself with the pid and the 128-bit instance nonce it was started with, never on the mere presence of `<mount>\.agentharborfs\control`; a host that cannot have its mount point exits at once with code 17. A dedicated mount whose letter turns out to be another host's fails as `MountPointInUse` (the free-letter helper then tries the next letter) instead of carrying the session's workload through a mount another process owns; the shared mount, a rendezvous by design, reuses whichever host won. Contract and verdict table: [AgentHarborFS-WinFsp-Adapter.md](../AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md) § "Host Startup and Readiness".
- **Every redirected drive is served as itself.** The map covers multi-drive scope: besides the workspace's drive it redirects every drive a session's `--mount-rw`, `--overlay` or `--blacklist` roots are on, so their classes are enforced by the AgentHarborFS adapter for every process the map binds, hooked or not (the WinFsp transport has no other enforcement). The workspace's drive points at the branch root, `<mount>\branches\<id>`, which is shaped like that drive (`AgentHarborFS-Per-process-FS-mounts.md` § "Drive-Shaped Branch Layout"). Every other drive `<L>:` points at the branch's **view of that drive**, `<mount>\branches\<id>@<L>`: each path under it is the host path on `<L>:` itself, classified by the session's policy like any passthrough — a carve-out is written on the host, a blacklisted root is denied, everything else is read-only passthrough (§ 5.2), the operating system's image directories included (§ 5.9). There is no overlay on such a drive; the workspace is not on it. The view of the workspace's own drive through `@<L>` resolves to nothing, because it would serve the host workspace past the overlay; so does the view of a branch that does not exist. Until 2026-10-03 every drive pointed at the branch root, whose passthrough goes to the **workspace's** drive: with the workspace on `D:` and a carve-out on `C:`, `C:\Windows\System32\…` resolved to `D:\Windows\System32\…`, and no process could start in such a session (`STATUS_DLL_NOT_FOUND`). Implementation: `build_winfsp_overlay_device_map` (`crates/ah-cli/src/sandbox.rs`), `agentharborfs_core::config::other_drive_view_name`, and `PassthroughDrive` in `crates/agentharborfs-winfsp-host`. Regression coverage: `e2e_windows_sandbox_roots_on_two_drives_run_like_one` (both transports, the workspace on either drive, a `cmd.exe` top-level program) and `e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system_across_two_drives`; unit tests `every_redirected_drive_is_pointed_at_a_view_of_itself`, `a_second_drive_is_passed_through_to_itself_under_the_branch_policy`, `other_drive_view_is_passthrough_on_that_drive`.
- **The interpose transport has one line of defence: hook coverage.** A process the shim does not load into is refused, not run (the architecture gate; a Cygwin-forked child the parent's `CreateProcess*` hook cannot inject, whose `fork` then fails with `EAGAIN`, WA3d). A coverage gap is therefore a defect in the transport, not something a WinFsp mount absorbs. `AGENTHARBORFS_INTERPOSE_SAFETY_NET` and `InterposeConfig::safety_net_subst` are retired.
- **Lifecycle:** the device map is per-process. It's installed via `NtSetInformationProcess(ProcessDeviceMap)` on the suspended child handle before `ResumeThread`, and dies with the child — no explicit teardown is required.
- **Drive-letter aliases defined in the session (Windows-Sandbox-Transparency M5, § 1.2).** A `subst`, a `DefineDosDevice` or a drive-letter `NtCreateSymbolicLinkObject` inside the sandbox becomes an entry in this private directory, owned by the **session**: it stays usable after the process that defined it exits, as a `subst` drive does on a normal system, it is visible to every process of the session (they all bind this directory) and to nothing else, it never reaches the host's device map, and it is removed at teardown.
  - **Who owns it.** A symbolic link in an object directory is a temporary object (a permanent one needs `SeCreatePermanentPrivilege`), named for as long as some handle to it is open — the rule `DeviceMapHandles` documents for the launcher's own entries. So the launcher owns aliases the same way: `run_in_job_object_with_dlls_and_device_map` starts a small **alias broker** (`crates/ah-sandbox-windows/src/drive_alias_broker.rs`) beside the private directory and keeps it, like `_device_map_guards`, until the job has drained. The broker creates each alias with the primitive the launcher uses for its own entries and holds the handle until the alias is removed or the session ends, when dropping it unlinks every alias. A sandboxed process asks it over a named pipe published in `AGENTHARBORFS_DEVICE_MAP_ALIAS_PIPE` (propagated like the directory, below); the broker serves only processes in the session's job object (`GetNamedPipeClientProcessId` + `IsProcessInJob`). The request and its encoding are `ah_win_device_map::alias`.
  - **Semantics.** As `DefineDosDevice` documents (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-definedosdevicew>): a definition is pushed on the letter's earlier ones; `DDD_REMOVE_DEFINITION` removes the newest, or the newest one matching the target — by prefix, or exactly with `DDD_EXACT_MATCH_ON_REMOVE`; a DOS target is made absolute against the caller's current directory (in the caller, as `DefineDosDevice` does) and stored as its NT path, `C:\work` → `\??\C:\work`. Stacked definitions are stored as CSRSS stores them — the link target's `Length` covers the active one and its `MaximumLength` all of them, NUL-separated — so `QueryDosDevice` lists them all, newest first. A drive-letter `NtCreateSymbolicLinkObject` of `\??\X:` (or `X:` under a handle to this directory) is an exclusive raw definition (`STATUS_OBJECT_NAME_COLLISION` on a defined letter) and returns a handle opened on the session's link. `DDD_LUID_BROADCAST_DRIVE` has nobody to notify inside the session and does nothing.
  - **Where it deliberately differs, for isolation.** The letters the session depends on — the workspace and backstore drives and every drive this map redirects — cannot be redefined or removed (`ERROR_ACCESS_DENIED`): an alias there would take the redirect away from the whole session, or make a workspace spelling name something the classifier does not think it names. A **raw** target is kept only in a form that resolves through this map: `\??\X:\…` or `\??\UNC\…`. A device or volume spelling (`\Device\HarddiskVolume3\work`, `\??\Volume{…}\work`, `\GLOBAL??\C:\work`) is rewritten to the drive letter that volume has on the host (`\??\C:\work`, which is what `QueryDosDevice` then reports), and one with no drive letter (a shadow copy, a volume mounted only on a folder, a non-volume device) is refused with `ERROR_ACCESS_DENIED`: a device spelling reaches the volume past this map's redirect of its drive letter, and the classifier could not name what is behind it. An `NtCreateSymbolicLinkObject` alias belongs to the session like any other — closing the caller's handle does not remove it, as it would outside the sandbox; `DefineDosDevice`'s removal does.
  - **Classification.** A path through an alias is classified by where the alias leads (§ 5.11, "A second drive letter aliasing the workspace volume"). The shim caches what each letter resolves to per process, and the broker bumps a generation counter after every change, in a section named by `AGENTHARBORFS_DEVICE_MAP_ALIAS_GENERATION`; a cached answer is valid for one generation, so a process that looked at a letter before another process defined it sees the alias. With no broker (no private map) nothing in the session can change a letter and the cache never expires.
  - **Without a private map** (the interpose transport) there is no broker, and the shim refuses the request — § 2.1.
  - Regression coverage: `e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system` (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, probe `drive_alias_probe`) on the interpose transport and the WinFsp transport — and `…_across_two_drives` with the blacklist, carve-out and read-only roots on a second drive, so the aliases to them end on a redirected letter that is not the workspace's ("Every redirected drive is served as itself", above) — `subst` and `DefineDosDevice` work and outlive their processes; reads, writes, mkdir, rename, delete, listing, a relative read with the alias as the current directory and a handle's final path give the same results through the alias as through the real path, in the branch; a blacklisted file stays denied, a carve-out is written on the host and a read-only passthrough directory is not writable through an alias, exactly as through the real path; a process that looked first sees a later alias; stacking, `subst /D`; and, observed from outside the session, the host's device map unchanged during and after the session, the aliases in the private directory while it runs and gone after teardown — proven to fail on the pre-M5 shim. `e2e_windows_sandbox_drive_aliases_are_refused_without_the_device_map` pins § 2.1. Unit tests: `crates/ah-sandbox-windows/tests/drive_alias_broker.rs` (ownership, stacking, reserved letters, the job check, teardown, against real NT objects), the broker's and `ah_win_device_map::alias`'s own, and the shim's (`dealias_*`, `drive_letter_links_are_placed_by_the_directory_they_name`, `alias_broker::tests`).
- **What a redirected drive letter reports (2026-10-04, § 1.2).** The map changes where a letter leads, not what the letter is: inside the session every API that reports which device or volume a redirected letter names answers as it does on the host, while every path through the letter still resolves into the branch. The letter's link in the private directory names the branch (`\Device\HarddiskVolumeN\…\agentharborfs\branches\<id>`, or its `@<L>` view), and until this change that is what a sandboxed process was told: `QueryDosDevice("C:")` answered the branch where the host answers `\Device\HarddiskVolumeN`, `GetVolumeNameForVolumeMountPointW("C:\")` failed `ERROR_INVALID_FUNCTION` (the device behind the letter is a WinFsp directory, no volume root), and `GetVolumePathNameW("C:\Users\…")` answered `C:\Users\` instead of `C:\`. The shim now answers from the host's own records:
  - `NtQuerySymbolicLinkObject` on one of the launcher's redirect links — identified by its object name, a drive letter in this session's private directory for which the launcher published an identity — returns that letter's pre-redirect NT device name, the `nt_form` of `AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES` (what the host's `QueryDosDeviceW` returned to the launcher, outside the redirect), with the object manager's length rules (stored with a terminating NUL, `ReturnedLength` = `Length` + 2, `STATUS_BUFFER_TOO_SMALL` for a short buffer). That is the layer under `QueryDosDeviceW` and `QueryDosDeviceA`, MSYS2/Cygwin drive mappings and any direct `Nt*` caller. The kernel is asked first, so a bad handle or a handle without query access keeps the kernel's error. A session alias (above) is a link on a letter the launcher never redirects and keeps its own answer, stacked definitions included; a link anywhere else (`\GLOBAL??\C:`, the logon session's map) is the host's and is untouched.
  - `GetVolumeNameForVolumeMountPointW` of a redirected drive root (`C:\`, `\\?\C:\`) returns the letter's published volume GUID path, `\\?\Volume{…}\`; `GetVolumePathNameW` of an absolute path on a redirected letter returns the longest folder the mount manager lists for the whole system (`FindFirstVolumeW` / `GetVolumePathNamesForVolumeNameW`, which do not go through the device map) that the path is at or below, else the drive root. Both fail `ERROR_FILENAME_EXCED_RANGE` for a short buffer, as on the host. A mounted folder below a redirected root, and every path on a letter the sandbox did not redirect, go to the real calls.
  - **The shim's own reads still see the map.** The classifier's alias resolution, its volume mappings, the T8 fallback gate below (which must observe the redirect target to prove the map is live) and the `GetFinalPathNameByHandleW` volume forms read a letter through one helper, `live_query_dos_device`, under a hook guard, so they reach the unhooked function.
  - Unchanged and matching the host already: the letter's entries in the `QueryDosDevice(NULL)` listing (listed once), `GetLogicalDrives` and `GetDriveTypeW`.
  - **Volume information (2026-10-05).** What a volume says about itself — `GetVolumeInformationW`, `GetVolumeInformationByHandleW`, `GetDiskFreeSpaceW`, `GetDiskFreeSpaceExW`, `GetDiskSpaceInformationW`, the volume serial number of `GetFileInformationByHandle`, `GetFileInformationByHandleEx(FileStorageInfo)` and MSYS2/Cygwin's file-system detection, all of which are `NtQueryVolumeInformationFile` underneath — is the **host volume's** for every path on a redirected letter: its file-system name, label, serial number, creation time, maximum component length, device characteristics, sector geometry and total size, short-buffer failures included. Until this change a path the WinFsp volume served answered as that volume (`AgentHarborFS`, one serial `0xa11f5001` for every drive, a fixed 1 GiB disk, 4096-byte sectors) and a workspace object, forwarded to a handle on the backstore, answered as the backstore's volume with every one of its flags — one drive, two answers, neither describing what works on it (research log, 2026-10-05). WinFsp asks its file system for volume information per volume, never per path, and one WinFsp volume serves every redirected drive of every session, so the answer is the shim's: its `NtQueryVolumeInformationFile` hook finds the redirected letter a handle serves — the drive of a forwarded handle's workspace path, else the letter whose branch view the handle's object name passes through (`\branches\<id>[@<L>]`, the last components of the letter's live link target, read from the object manager so no file system is asked) or whose host volume (the published `nt_form`) it is at or below — and answers from the host volume's root, opened by that NT device name. The kernel is asked first: an invalid handle, a buffer the I/O manager rejects or a class it does not know keeps the kernel's error; a class the serving volume declines (`STATUS_INVALID_DEVICE_REQUEST` and the like, e.g. `FileFsFullSizeInformationEx` on WinFsp) is still answered as the host answers it. Classes answered: volume, size, device, attribute, full size, sector size and extended full size; the others (quota control, object ID, metadata size, volume flags, and the volume GUID, whose answer depends on the caller's handle access) keep the serving volume's own. Two parts of the answer are the sandbox's own:
    - **Feature flags** are the host volume's restricted to the features the AgentHarborFS stack implements on **both** transports, for the branch's own objects and for the host objects it passes through (`agentharborfs_proto::volume_features::SUPPORTED_FILE_SYSTEM_ATTRIBUTES`): `FILE_CASE_PRESERVED_NAMES`, `FILE_UNICODE_ON_DISK` and `FILE_SUPPORTS_REPARSE_POINTS`, and each only where the host volume has it. A program that reads a flag goes on to use the feature, so a flag is reported only when the feature works end to end; `FileFsVolumeInformation`'s `SupportsObjects` follows `FILE_SUPPORTS_OBJECT_IDS` and is `FALSE`. The decision for every flag `GetVolumeInformationW` documents (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumeinformationw>), with the evidence of `drive_alias_probe features` run in the workspace (forwarded handles on the backstore) and in a carve-out (WinFsp passthrough) — both transports answer identically:

      | Flag                                                                                                                                                                                                                                                                                                  | Reported | Evidence and reason                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
      | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
      | `FILE_CASE_PRESERVED_NAMES`                                                                                                                                                                                                                                                                           | yes      | Works in the workspace and the carve-out.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
      | `FILE_UNICODE_ON_DISK`                                                                                                                                                                                                                                                                                | yes      | Works in the workspace and the carve-out.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
      | `FILE_SUPPORTS_REPARSE_POINTS`                                                                                                                                                                                                                                                                        | yes      | Links are virtualized on both transports (§ 5.11, M2–M4). The probe found one gap, fixed with this change: a junction set on a workspace handle could not be read back through the same handle (`ERROR_NOT_A_REPARSE_POINT`), because the handle kept the "not a link" state it was opened with; the shim now records the link on the handle, as NTFS does.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
      | `FILE_CASE_SENSITIVE_SEARCH`                                                                                                                                                                                                                                                                          | no       | Name lookup is case-insensitive on both transports (the WinFsp volume is mounted with `CaseSensitiveSearch` off; the shim and the daemon classify case-insensitively), so a `FILE_FLAG_POSIX_SEMANTICS` lookup does not distinguish case.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
      | `FILE_PERSISTENT_ACLS`                                                                                                                                                                                                                                                                                | no       | The adapter's `SetSecurity` returns `STATUS_NOT_SUPPORTED` (carve-out: `ERROR_NOT_SUPPORTED`), and branch objects the adapter serves have no descriptor of their own. A forwarded workspace handle keeps an ACL on its backstore copy — one transport path only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
      | `FILE_NAMED_STREAMS`                                                                                                                                                                                                                                                                                  | no       | The adapter has no stream support (no `GetStreamInfo`; every open is of the default stream), so `file:stream` fails in a carve-out with `ERROR_INVALID_FUNCTION`; a forwarded workspace handle writes the stream on its backstore copy. The WinFsp volume used to advertise it. Completing it is adapter work for passthrough and branch objects alike.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
      | `FILE_SUPPORTS_HARD_LINKS`                                                                                                                                                                                                                                                                            | no       | WinFsp does not implement hard links (`FSP_FSCTL_VOLUME_PARAMS::HardLinks`: "unimplemented; set to 0"); carve-out `ERROR_NOT_SUPPORTED`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
      | `FILE_SUPPORTS_EXTENDED_ATTRIBUTES`                                                                                                                                                                                                                                                                   | no       | The volume is mounted without `ExtendedAttributes` and the adapter has no `GetEa`/`SetEa`; carve-out `STATUS_INVALID_DEVICE_REQUEST`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
      | `FILE_SUPPORTS_POSIX_UNLINK_RENAME`                                                                                                                                                                                                                                                                   | no       | The volume takes POSIX semantics (`SupportsPosixUnlinkRename`, 2026-10-08), and a POSIX-semantics delete takes the name at the deleting open's cleanup while other opens hold the object — in a carve-out on the host (§ 5.8 "A delete belongs to the object"), in the workspace through the shim, and for a branch object the adapter serves on the open's core handle (§ 5.8 "An open keeps its object"); `DeleteFileW` asks for it first. Not reported because a POSIX-semantics rename in a carve-out is still refused by the WinFsp volume onto an open or delete-pending name before the host is asked (agent-harbor-pm `issues/2026-10-08-a-rename-in-a-carve-out-is-judged-by-the-winfsp-volume-not-by-the-host.md`). Until 2026-10-08 the volume answered both `Ex` classes `ERROR_INVALID_PARAMETER` and a program fell back to a classic delete-on-close. |
      | `FILE_SUPPORTS_OPEN_BY_FILE_ID`                                                                                                                                                                                                                                                                       | no       | WinFsp does not open by file ID (its driver answers `FileIdInformation` `STATUS_INVALID_PARAMETER` too, which the shim answers from the host since 2026-10-08, § 1.2); workspace `ERROR_FILE_NOT_FOUND`, carve-out `ERROR_INVALID_PARAMETER`. The file indexes are right since 2026-10-05 ("File identity", below); the open is what is missing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
      | `FILE_SUPPORTS_SPARSE_FILES`                                                                                                                                                                                                                                                                          | no       | No `FSCTL_SET_SPARSE` on WinFsp (carve-out `ERROR_INVALID_FUNCTION`); in the workspace the call succeeds on the backstore copy, which then reports `FILE_ATTRIBUTE_SPARSE_FILE` (its attributes are the object's, "File attributes" below), though the volume does not advertise the feature.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
      | `FILE_SUPPORTS_OBJECT_IDS`, `FILE_FILE_COMPRESSION`, `FILE_SUPPORTS_ENCRYPTION`, `FILE_SUPPORTS_BLOCK_REFCOUNTING`, `FILE_SUPPORTS_INTEGRITY_STREAMS`, `FILE_SUPPORTS_SPARSE_VDL`, `FILE_SUPPORTS_USN_JOURNAL`, `FILE_SUPPORTS_TRANSACTIONS`, `FILE_VOLUME_QUOTAS`                                    | no       | No adapter implementation of the controls behind them (`FSCTL_CREATE_OR_GET_OBJECT_ID`, `FSCTL_SET_COMPRESSION`, EFS, `FSCTL_DUPLICATE_EXTENTS_TO_FILE`, integrity streams, the USN journal, TxF, quotas); object IDs and compression fail `ERROR_INVALID_FUNCTION` in a carve-out. Encryption is not exercised by the probe: `EncryptFileW` would create an EFS certificate in the user's profile. The backstore's own block cloning is used internally for copy-up and is not offered to programs.                                                                                                                                                                                                                                                                                                                                                                 |
      | `FILE_SUPPORTS_REMOTE_STORAGE`, `FILE_RETURNS_CLEANUP_RESULT_INFO`, `FILE_SUPPORTS_BYPASS_IO`, `FILE_SUPPORTS_STREAM_SNAPSHOTS`, `FILE_SUPPORTS_CASE_SENSITIVE_DIRS`, `FILE_VOLUME_IS_COMPRESSED`, `FILE_READ_ONLY_VOLUME`, `FILE_SEQUENTIAL_WRITE_ONCE`, `FILE_DAX_VOLUME`, `FILE_SUPPORTS_GHOSTING` | no       | Not implemented by WinFsp or the adapter, or (read-only, write-once, compressed or DAX volume) not a property of a writable overlay.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |

    - **Free space** is the smaller of the host volume's and the overlay store's. A write through a redirected letter lands either on that volume (a writable carve-out) or in the session's overlay store (everything the branch captures), and a program asking how much it can write cannot say which; reporting the drive's own free space would let a build or a download run into a full store that the answer said had room. The store's space is exactly what the serving volume answers for the handle — the WinFsp adapter reports its backstore's volume (`GetVolumeInfo`; until this change a fixed 1 GiB), and a forwarded handle is on the backstore — so the shim bounds every available-unit count of the size classes (the caller's and the volume-wide, in the host's allocation units, rounded down) by that answer; totals and geometry stay the host's. When the store is on the drive's own volume — the default placement on a block-cloning volume, and the per-user fallback for a workspace on the system volume (`agentharborfs_core::config::backstore_placement_for_workspace`) — the answer is exactly the host's. Measured with the store on `D:`: `D:` reports its own free space, `C:` reports `D:`'s.
    - Cost: one `NtQueryObject` per volume query on a handle the shim did not forward, and only for a handle on a disk volume — the device type comes from `FileFsDeviceInformation`, which the I/O manager answers itself, so a pipe or console handle (every `GetFileType` asks that class) is never named, and a synchronous pipe with a read pending on another thread cannot block the query. The identity classes come from a per-process cache of the host's complete answer (MSYS2's runtime asks for `FileFsVolumeInformation` to identify the file system of the paths it resolves), the size classes from a live query of the host root and, when the caller's own answer does not carry it, of the serving volume. Not benchmarked.
    - **File identity (2026-10-05).** With the volume serial number the host's, the pair programs compare to decide whether two paths are the same file — (`dwVolumeSerialNumber`, `nFileIndexHigh`/`Low`) of `GetFileInformationByHandle`, `FileInternalInformation`, the `FileId` of a `FileIdBothDirectoryInformation` listing (MSYS2/Cygwin's `st_ino` and `d_ino`, Rust's `same-file`) — is decided by the file index. Until this change the WinFsp adapter reported index 0 for every object, so every file in a carve-out or a read-only directory was the same file as every other (measured on both transports: issue `2026-10-05-the-winfsp-adapter-reports-file-index-0-for-every-object`, fixed in `9f1dbaff95`, closed by this change). The rule now:
      - A **host object passed through** (carve-out, read-only passthrough, the directories above the workspace) reports the host's own index, in an open, a later query and its directory's listing alike, read from one handle per object and one per listing (`agentharborfs_core::win_host_object`); its four times are the host's too (they were its modification time four times).
      - A **workspace object** is, on both transports, opened through the shim on a forwarded handle on its copy in the backstore (every open copies up), and reports the identity the overlay gives it — `FsCore::object_identity_in_branch`, the rule the next bullet states for the adapter — not the copy's own (2026-10-05). The daemon returns it with the open (`FdOpenWindowsResponse::file_index`, from `WindowsOpenTarget::file_index`) and the shim writes it into every reply on the handle that carries a file identity: `GetFileInformationByHandle`, `FileInternalInformation`, `FileAllInformation`, `FileIdInformation` / `FileIdInfo`, `FileStatInformation` and `FileStatLxInformation` (`agentharborfs-interpose-shim` `windows/file_identity.rs`). A listing of a workspace directory reports for each entry the identity an open of it reports (`FsCore::readdir_all_with_identities`, `DirEntry::file_index`, asked for with `Request::dir_read_with_identities`), in `FileIdBothDirectoryInformation`, `FileIdFullDirectoryInformation` and the extended `FileIdExtdDirectoryInformation` / `FileIdExtdBothDirectoryInformation`, which the shim lists since this change (they failed `STATUS_INVALID_INFO_CLASS` before; their reparse tag is in `ReparsePointTag`). So an unmodified workspace file or directory reports its host object's index, and keeps it through the copy-up an open makes and through writes — the interposed copy-up pins it on the node as the adapter's does (`FsCore::register_lower_copyup_node`) — a file created in the branch reports its node's, and a name of a host hard link reports its node's from the first open on (every interposed open copies, and the copy of a hard-linked name is a new file), while a listing taken before that open reports the host object both names still share. A junction the session made reaches its target's identity. The 128-bit forms (`FILE_ID_128`) are the 64-bit index zero-extended, NTFS's own form; on a ReFS host, whose 128-bit identifiers are not a zero-extended index, a workspace object's 128-bit identity is not the host's (the overlay keeps the host's 64-bit index only), but it names the same object as every other class in the sandbox. Measured before the change (`e2e_windows_sandbox_file_identity_is_the_objects`, both transports): every listed `FileId` 0, and an open reporting its backstore copy's index (on 9f1dbaff9, `WS_A_ONE_LISTED`: host `6000000002b617fc`, sandbox `0`; `WS_A_ONE_INFO`: host `…:6000000002b617fc`, sandbox `…:6000000003b6180a`, the backstore copy; issue `2026-10-05-a-workspace-directory-listing-reports-file-id-0-for-every-entry`, fixed in `aab70be626`, closed by this change). Cost: a listing through `NtQueryDirectoryFile` adds one enumeration of the lower directory (`LowerFs::identities_in`) when an entry is not yet in the branch; a `FindFirstFileW` listing, which reports no identity, does not ask for identities. Not benchmarked. A workspace handle another process is handed — inherited (`CreateProcessW(bInheritHandles=TRUE)`) or duplicated into it (`DuplicateHandle`, `NtDuplicateObject`) — reports in the receiver the identity its owner reads, in every one of these classes (2026-10-06). The owner announces each passed handle to the daemon with the object's identity (`Request::AnnounceCrossProcessHandle`, `PassedHandleIdentity`): a cross-process duplication announces the duplicate, and the `CreateProcess*` hooks announce every inheritable workspace handle for the child while it is still suspended (an inherited handle keeps its value). The receiver adopts the announcements when it connects and, for a handle it meets later, through `Request::ResolveUnknownHandle` from the identity hooks as well as the close hooks; an announcement also carries the kernel identity of the passed handle's own object (its backstore copy's volume serial and index), and the receiver adopts it only for a handle whose kernel identity is that one, so a value the child did not inherit (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`) or has since reused is not given a workspace path. A process already running when a handle is duplicated into it learns of it from a session-wide counter in a named section, which the owner increments after the daemon records the announcement — before the duplication call returns the value the receiver must be told — and which the receiver compares on the next handle it does not know (`agentharborfs-interpose-shim` `windows/passed_handles.rs`). An open that asks for an inheritable handle (`SECURITY_ATTRIBUTES::bInheritHandle`, `OBJ_INHERIT`, a CRT open without `_O_NOINHERIT`) now gets one: the daemon forwards every handle without the inherit flag, so until this change such a handle was never inherited and the child found nothing — or another object of its own — at its value. Measured before the change (`e2e_windows_sandbox_a_passed_handle_reports_its_owners_identity`, probe `drive_alias_probe handoff`, both transports, an unmodified and a created file, inherited two ways and duplicated into a suspended and into a running child): 48 violations, e.g. owner `…:6000000002b77d4a` (the host file), the child of an inheritable open `ERR:6`, every other child `…:6000000005b77d55` (the backstore copy); issue `2026-10-06-a-handle-passed-to-another-process-reports-its-backstore-copys-identity`, fixed in `435b25d276`, closed by this change. Cost: one daemon round-trip per inheritable workspace handle at each child creation, and none per unknown handle unless the counter has moved. A handle a process gives up leaves nothing at its value (2026-10-06): `DuplicateHandle(DUPLICATE_CLOSE_SOURCE)` closes the source inside the call, "regardless of any error status returned" (<https://learn.microsoft.com/windows/win32/api/handleapi/nf-handleapi-duplicatehandle>) and without a close hook seeing it, so the duplication hook drops the source's entry itself (`account_for_duplicate`) — after reading what to announce, unless the move gave the duplicate the source's own value back or the source is still open (`HANDLE_FLAG_PROTECT_FROM_CLOSE`) — and completes a delete-on-close the entry carried only when no duplicate holds the object (the call failed, or named no target process and only closed the source). And every file open gets a handle-map key of its own (`synthesize_file_fd_id`, a per-process counter), not one made from its handle value, which the state outlives while a duplicate holds it. Until then the next object the kernel gave the value was taken for the workspace handle: measured before the change (`drive_alias_probe handoff-move`, both transports), `C:\Windows\win.ini` opened at the value of a workspace handle moved into a child reported the workspace file's identity and final path, a rename through it (a read-only handle; the host refuses it, `ERR:5`) renamed the workspace file, closing it sent the moved handle's deferred unlink, and a workspace file opened at the value of a closed duplicate's first handle took the duplicate's path, so its rename moved the other file (issue `2026-10-06-a-handle-moved-away-with-duplicate-close-source-stays-in-the-shims-handle-map`, fixed in `2873ec5119`, closed by this change). The hook is on `ntdll!NtDuplicateObject` (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwduplicateobject>), which every duplication reaches, and on nothing above it (2026-10-07): `kernelbase!DuplicateHandle` is a wrapper whose only call is `NtDuplicateObject` (disassembled on Windows 11 26200 — it maps the `STD_*_HANDLE` pseudo-handles to the process parameters' standard handles and passes `bInheritHandle` as `OBJ_INHERIT`), and a program that skips kernel32 calls `NtDuplicateObject` itself. A hook on both would account for every kernel32 duplication twice, since the real `DuplicateHandle` runs outside the hooks' re-entrancy guard and its `NtDuplicateObject` call is hooked too (measured: with both hooks attached a `DuplicateHandle` call is accounted for twice, `a_duplication_is_accounted_for_once_whichever_api_makes_it`). Until then the hook was on `DuplicateHandle` alone, and a duplication through `NtDuplicateObject` kept none of this: measured on 9d939c3f7 (`drive_alias_probe handoff-move`, the `NT*` cases, both transports), 24 violations — `win.ini` at the value of a workspace handle moved into a child reported the workspace file's identity and final path and a rename through it renamed the workspace file, the child read the backstore copy's identity (no announcement), and a copy made within the process read the backstore copy's identity once the first handle was closed (no mirror) (issue `2026-10-06-a-handle-moved-away-with-ntduplicateobject-stays-in-the-shims-handle-map`, fixed in `a755c24c41`, closed by this change). Not covered: a handle pulled out of a process by another with `DUPLICATE_CLOSE_SOURCE` was not reproduced in the sandbox, where a process cannot open another for `PROCESS_DUP_HANDLE`. A delete pending on a passed handle travels with it (2026-10-07). NTFS keeps one delete per file, not per process: an object marked for deletion — a delete disposition (<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_disposition_info>) or a `FILE_FLAG_DELETE_ON_CLOSE` open (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew>) — goes when its last handle anywhere is closed, and a cancel (`DeleteFile = FALSE`) through any of its handles cancels it; the shim's pending delete (`FdState::pending_delete`) counted only its own process's handles. So an open whose handle is passed on becomes a **shared open** in the daemon (`agentharborfs-daemon` `shared_opens`): the announcement carries the open's delete state and the passing process's hold (`PassedHandleShare`, appended to `AnnounceCrossProcessHandleRequest`), the daemon adds a hold for the receiver — which holds the handle from that moment, whether or not its shim has met it — and returns the shared open's id, which both processes record (`FdState::share`; the receiver adopts it, with the announcement's kernel-identity check, keyed by the value it was passed). From then on a disposition set or cancelled through any of its handles in any process is the shared open's (`Request::SetSharedDelete`; the disposition hooks first resolve a passed handle they have not met, as the close hooks do), each process's last close of the open ends only its own hold (`Request::ReleaseSharedOpen`; a `DUPLICATE_CLOSE_SOURCE` move ends the mover's hold after the receiver's is recorded), and the daemon completes the delete — once, under its lock — when the last hold ends, removing the path as `Request::Remove` does (a directory only when empty then). A holder that exits without closing its handles (the kernel closes them and no hook runs) ends its holds when the daemon sees it exit: the daemon watches each holder's process object and, before serving any request while a shared delete is pending, ends the holds of holders that have exited — a process object is signalled only after the kernel has closed the process's handles, so a process that waited for the holder and then looks at the object finds it gone, as on the host; a holder whose connection drops ends its holds then only when it has exited or could not be watched. A hold is ended only by its own process (the daemon takes the pid from the pipe). Measured before the change (`drive_alias_probe handoff-delete`, both transports alike: a workspace file and an empty directory, marked by disposition and by `FILE_FLAG_DELETE_ON_CLOSE`, inherited — the child closing it or exiting holding it — duplicated and moved with `DuplicateHandle` and `NtDuplicateObject`, with the owner's handle closed last, and cancelled in the child): the object survived whenever the receiver held the last handle, a `FILE_FLAG_DELETE_ON_CLOSE` object went at the owner's close while the receiver still held it, and a cancel in the receiver did not stop the owner's close from deleting it — 30 violations per transport, plus `MOVE_MD_AFTER` / `MOVE_NTMD_AFTER` of `handoff-move` (issue `2026-10-06-a-delete-on-close-set-before-a-handle-is-passed-to-another-process-is-lost`, fixed in `918608689a`, closed by this change). Cost: one daemon round trip per pass (as before, now answered with the open's id), one per last close of a shared open and per disposition set through one, and one atomic load per request while no shared delete is pending. **A delete pending reads as one by name (2026-10-07).** Until its last handle is closed, an object whose delete disposition is set stays in its directory — `FindFirstFileW` of its name and both listings of its directory report it — but nothing can open it: on NTFS an open of it, a query of its attributes, a create, a removal, a rename from it or (replacing) onto it, and every open of a name inside a delete-pending directory fail `STATUS_DELETE_PENDING`, which Win32 reports as `ERROR_ACCESS_DENIED` (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>), in the process that set it and every other, and so does a rename through the very handle that holds the delete; a `FILE_FLAG_DELETE_ON_CLOSE` open alone does not make it delete-pending — NTFS marks the object at that open's own last close, when it goes — and a cancel makes the name an ordinary one again (all measured on the host, `drive_alias_probe delete-pending`). The overlay knows nothing of a delete the shim holds, so every workspace open whose delete disposition is set becomes a shared open at that call, even one no other process holds (`Request::ShareOpen`, appended; the open's hold keyed as a first pass keys it, so a later pass joins it), and the daemon answers every request a program makes by name — `FdOpen`, `Lstat` / `Stat`, `Mkdir`, `Unlink`, `Rmdir`, `Rename` and `Link` (either name), a `DirOpen` by name — that names a shared open with a disposition set, or a name inside one, with `agentharborfs_proto::DELETE_PENDING_ERRNO`, which the shim reports as `STATUS_DELETE_PENDING` / `ERROR_ACCESS_DENIED`, before the session looks the name up (`AgentHarborFsDaemon::delete_pending_reply`, `SharedOpens::delete_pending_at`; names compared case-insensitively, within the view of the session the open was made in). What a handle asks by its path is not refused: a listing restarted through a directory handle the caller holds (`DirOpenRequest::through_handle`, appended), the removal a last close makes, the emptiness check of a disposition. A delete-on-close state (a passed `FILE_FLAG_DELETE_ON_CLOSE` open, `FILE_DISPOSITION_FLAG_ON_CLOSE`; `SetSharedDeleteRequest::on_close`, appended) completes at the last close without reading as pending. Since the delete is the daemon's from the disposition on, a process that sets one and exits holding the handle has its delete completed at its exit, as the kernel's close of the handle completes it on the host (`test_a_process_that_exits_holding_a_disposition_completes_its_delete`). Measured before the change on 918608689 (`e2e_windows_sandbox_a_delete_pending_workspace_object_reads_as_on_the_host`, probe `drive_alias_probe delete-pending`, both transports alike): 144 of 290 results differed from the host's, 82 of them this defect and the rest the two gaps under "Not covered" — every attribute query reported the object present, `CREATE_NEW` reported `ERROR_FILE_EXISTS` / `ERROR_ALREADY_EXISTS`, a replacing rename onto it and a rename from it or through its holding handle moved it, `NtOpenFile` failed `STATUS_ACCESS_DENIED`, a delete-pending directory's open and removal failed `ERROR_IO_DEVICE` and a listing of it and a create inside it succeeded or failed otherwise; plus the 16 `_HELD` reads of `handoff-delete` and `MOVE_MD_HELD` / `MOVE_NTMD_HELD` of `handoff-move`, which are compared since (issue `2026-10-07-a-delete-pending-workspace-object-reads-as-present`, fixed in `e8fa7e4284`, closed by this change). Cost: one daemon round trip per delete disposition set on an open no other process holds (MSYS2's `rm` and `git` delete through dispositions), its last close one round trip as before, and while a delete is pending a scan of the pending opens per by-name request. **A delete belongs to the object, not to the open (2026-10-08).** A program may open an object twice — in one process or two, neither handle passed — mark it through one open and close that open while the other still holds the object. On NTFS the object then stays, delete-pending (every open of its name fails `STATUS_DELETE_PENDING`, a listing still names it), until the last handle of any open of it is closed, and goes then; a `FILE_FLAG_DELETE_ON_CLOSE` open makes it so at its own last close; a disposition with POSIX semantics (`FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`) takes the name at the marking open's close; and a cancel through the other open (`DeleteFile = FALSE`) leaves an ordinary object (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>; all measured on the host, `drive_alias_probe delete-pending`). The daemon counts the holds of one open, not the opens of an object, but every open of a workspace object is an open of one host object — its copy in the backstore — whose handles the kernel counts across every open and process (`FsCore::host_object_of`). So when an open's delete is due — the last hold of a shared open, or the `Request::Remove` of an open no other process held — the daemon marks that object for deletion as NTFS marks it at a delete-on-close open's cleanup: a non-POSIX `FileDispositionInfo` through a `DELETE` open made for it and closed at once (`win_host_object::mark_for_delete`; a disposition the open set has reached the object already, and a directory is marked only when the session may remove it, `FsCore::check_rmdir`). Gone at once, no other handle held it, and the object is removed from the session as before; still there, delete-pending, and the delete is deferred (`AgentHarborFsDaemon::delete_at_last_close`, `shared_opens::DeferredDelete`): the name reads as delete-pending to every process of the session (`SharedOpens::delete_pending_at`), and before serving any request while one is deferred the daemon asks the kernel about its object (`win_host_object::delete_state`, one `NtQueryAttributesFile`, which tells `STATUS_DELETE_PENDING` from a missing name where Win32 flattens both) — gone, the session's delete completes; ordinary again, a handle cancelled it and nothing is deleted. Measured before the change on 0429f1e5b (`e2e_windows_sandbox_a_delete_pending_workspace_object_reads_as_on_the_host`, the probe extended with the other open held by a child, the object marked in a child, the marking handle passed to a child that closes it, the other open passed to a child that alone holds it — each by delete-on-close and by disposition — a POSIX-semantics disposition and a cancel through the other open, on a workspace file and an empty workspace directory; both transports alike): 235 of 651 results differed from the host's, all in the 20 cases another open holds — a delete-on-close object's name went at the marking open's close (an attribute query `ERROR_FILE_NOT_FOUND`, `OPEN_ALWAYS` made a new object), and a disposition's removal failed on the delete-pending backstore copy and was lost (the name read as present, `DeleteFileW` failed `ERROR_IO_DEVICE`, and the name stayed once every handle was closed) (issue `2026-10-07-a-delete-marked-through-one-open-completes-while-another-open-holds-the-object`, fixed in `fd8c6ddce3`, closed by this change). Cost: per delete due at a last close, one `DELETE` open and `NtQueryAttributesFile` of the backstore copy (two failing opens when the kernel deleted it already); while a delete is deferred, one `NtQueryAttributesFile` per deferred delete per request. In a writable carve-out the delete is the host's (2026-10-08): a carve-out object is the host's, reached on both transports through the WinFsp volume, and the adapter passes a delete to the host object rather than making it itself. Every open of a carve-out object through the volume holds a host handle of its own, which asks for `DELETE` (a directory's too), so the kernel counts the object's opens as it counts a workspace object's backstore copy; a disposition is set on — or cancelled through — the open's own host handle (`win_host_object::set_delete_disposition`), and a `FILE_FLAG_DELETE_ON_CLOSE` open sets it at its own cleanup. The host then judges the delete (a read-only file, a directory with entries) and keeps it with the object: every open of the name fails `STATUS_DELETE_PENDING` (the adapter reports that status where Win32 flattens it into `ERROR_ACCESS_DENIED`, `win_host_object::delete_state`), a create of the name and a lookup or create below a delete-pending directory are refused, a rename through the open that holds the delete is refused (it is made through that open's host handle, `win_host_object::rename_handle_as_host`), and a query through any open still reads the object (`GetFileInfo` reads the open's host handle). WinFsp reports the object's last cleanup with `FspCleanupDelete`, and there the adapter deletes it with POSIX semantics on that open's host handle and closes the handle, so the name is gone when the program's `CloseHandle` returns although opens whose `Close` has not reached the adapter yet still hold the object (`win_host_object::unlink_at_close`). The volume takes POSIX semantics (`SupportsPosixUnlinkRename`): a POSIX-semantics delete takes the name at the marking open's cleanup while another open holds the object, as on NTFS — and so does `DeleteFileW`, which asks for POSIX semantics first ([`FILE_DISPOSITION_INFORMATION_EX`](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex)). Measured before the change on fd8c6ddce (`e2e_windows_sandbox_a_delete_pending_carveout_object_reads_as_on_the_host`, the probe above in a `--mount-rw` carve-out, both transports alike): 198 of 651 results differed from the host's — the open that set a disposition made the delete at its own close with `std::fs::remove_file` / `remove_dir` while another open held the object (98: the name read as gone, a create took it, a cancel through the other open was lost, a directory stayed once every handle was closed), the host was never told of a delete only WinFsp's file node held (36: a create of the name collided, a lookup and a create below a delete-pending directory went through), a rename through the handle that held the delete succeeded (4), and the volume refused POSIX semantics `STATUS_INVALID_PARAMETER` (24) (agent-harbor-pm `issues/2026-10-08-a-delete-in-a-carve-out-is-made-at-the-marking-opens-close.md`, closed by this change). Not covered there: `MoveFileExW` without replace onto any existing name (`issues/2026-10-08-a-rename-in-a-carve-out-is-judged-by-the-winfsp-volume-not-by-the-host.md`) and the listing of an empty directory (`issues/2026-10-08-an-empty-directory-outside-the-workspace-lists-as-not-found.md`). Cost: one host handle per directory open in a writable carve-out (a file open held one already), and one `NtQueryAttributesFile` when an open of a carve-out name is refused access. **An open keeps its object once its name is taken (2026-10-09).** With POSIX semantics a name can go while other opens hold the object, and NTFS keeps every such open working on that object until it is closed: after a POSIX-semantics delete through another open, `DeleteFileW` / `RemoveDirectoryW` (which ask for POSIX semantics first), a rename through another open, or another file renamed onto the name with POSIX semantics, the open still reads, writes, resizes, flushes, sets the times of and queries its object by handle (`GetFileInformationByHandle`, `FileStandardInfo` — which reads the object delete-pending when it has lost its name —, `FileBasicInfo`), and lists it — a removed directory, empty, lists nothing —, while a rename through an open whose object has no name is refused `ERROR_ACCESS_DENIED` (all measured on NTFS and ReFS, `drive_alias_probe surviving-handle`; <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>). In the workspace a forwarded handle is a kernel handle on the object's copy in the backstore, which the kernel keeps for it. A carve-out's or a read-only object the WinFsp adapter serves is held by the adapter's own host handle on it, opened with the program's open and sharing everything — a read-only directory's too since 2026-10-13, which until then was looked up again by name — so a query through the open answers for its object after a rename or a delete on the host (§ 1.2, "The same classes on a handle"). A branch object the WinFsp adapter serves — what a process the shim does not hook reaches (§ 2.1) — is held by the core handle its open was made with, and every callback that acts on the open's object rather than on a name resolves the object by that handle, not by the name the open was made by: `GetFileInfo` (and the `Write`, `SetFileSize` and `Flush` that end in it) and `SetBasicInfo` (`FsCore::getattr_by_handle`, `set_times_by_handle`), `ReadDirectory` (a directory handle lists its own node wherever it is named now), and the source of a `Rename` (`FsCore::handle_path_in_branch`; refused `STATUS_DELETE_PENDING` when the object has no name). The core keeps a removed object's node — a directory's as a file's — for the handles that hold it, and the adapter makes a delete at the cleanup WinFsp reports it with (`FspCleanupDelete`), by the name WinFsp reports then, so with POSIX semantics the name is gone when the deleting `CloseHandle` returns (it was made at the deleting open's `Close`, by the name it was opened by). The branch-explicit removes and renames the adapter makes also act on what only the lower layer has: a removed lower-layer file stays removed (a whiteout), and a lower-layer directory the branch has no node for gets one first, which the handles already open on it take. Measured before the change on 5ab835fd6 (`e2e_windows_winfsp_an_open_keeps_its_object_once_its_name_is_taken_as_on_the_host`, the probe without the shim on a branch of a dedicated WinFsp host, against NTFS): 154 of 242 results differed — every query, write, resize, time change, flush and listing through the open of a removed or renamed object failed `ERROR_FILE_NOT_FOUND`, an open whose object another file replaced answered for the replacement and a rename through it renamed the replacement, a removed lower-layer file came back, and a lower-layer directory could not be removed or renamed (agent-harbor-pm `issues/2026-10-09-an-open-of-a-branch-object-on-the-winfsp-volume-fails-once-its-name-is-taken.md` and agent-harbor issue `2026-10-06-the-branch-explicit-entry-points-cannot-delete-a-host-only-file-or-directory`, fixed in `51246f6dee`, closed by this change). Not covered, as WinFsp's driver answers them without asking the adapter: such an object's link count (1 where NTFS reports 0; and no pending delete for one another file replaced), its `FileNameInformation` (its old name where NTFS reports `\$Extend\$Deleted\…`), and a create relative to a removed directory (`STATUS_OBJECT_PATH_NOT_FOUND` where NTFS answers `STATUS_DELETE_PENDING`) (agent-harbor-pm `issues/2026-10-09-winfsps-driver-answers-for-an-object-that-lost-its-name-as-if-it-had-it.md`); and the listing of a removed directory fails `ERROR_FILE_NOT_FOUND` as every empty listing the adapter serves does (`issues/2026-10-08-an-empty-directory-outside-the-workspace-lists-as-not-found.md`). Cost: none while the open's name still names its object (one lookup per `ReadDirectory` and `Rename` of a branch directory or object, a handle lookup in place of a path walk for the others); a walk of the branch's tree when it does not. A rename onto a delete-pending name is judged as the workspace's file system judges it (2026-10-08, § 1.2 "A rename replaces only when asked"): one that neither replaces nor has POSIX semantics collides (`ERROR_ALREADY_EXISTS`), and every other is `STATUS_DELETE_PENDING` on NTFS, `STATUS_ACCESS_DENIED` (replace) or `STATUS_DELETE_PENDING` / `STATUS_NOT_A_DIRECTORY` (POSIX semantics) on ReFS (`AgentHarborFsDaemon::rename_onto_delete_pending_errno`). A link opened as itself is the link in every process its handle is passed to (2026-10-07). On the host a handle is a handle on one object wherever it is held: a junction opened with `FILE_FLAG_OPEN_REPARSE_POINT` reports `FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY` and `IO_REPARSE_TAG_MOUNT_POINT` in its opener, in a child that inherited it and in one it was duplicated into alike. In the session such a handle is on the empty placeholder the link is served on (§ 5.11, "Reporting"), and the shim reports it as the link from what its open recorded — which the receiver of a passed handle did not have: the announcement carried the object's identity alone. Everything a workspace handle reports of its object rather than what the kernel says of the object it is on — the identity the overlay gives it and the reparse tag of a link opened as itself — is now one record per open (`agentharborfs_proto::OpenedObject`, the shim's `FdState::object`): the open fills it from the daemon's reply (`record_forwarded_open`, for every API that opens), the announcement carries it whole (`PassedHandleIdentity::object`) and the receiver adopts it whole (`adopt_passed_handle`), so a field added to it reaches every holder of the handle with no further wiring. A receiver also resolves a passed handle it has not met before answering any reply that carries such state — the attribute classes (`FileBasicInformation`, `FileAllInformation`, `FileNetworkOpenInformation`, `FileAttributeTagInformation`, `FileStatInformation`, `FileStatLxInformation`; `GetFileInformationByHandleEx` `FileBasicInfo` and `FileAttributeTagInfo`), `FSCTL_GET_REPARSE_POINT` and `FSCTL_DELETE_REPARSE_POINT`, besides the identity classes — so the first query a receiver makes through it already answers as the owner's does. Measured before the change (`drive_alias_probe handoff-link`, both transports alike: a junction, a directory symbolic link and a file symbolic link made before the session and a junction made in it, each passed inherited and with `DuplicateHandle` and `NtDuplicateObject`, as a copy and as a move, into a child created suspended and into one already running): every receiver read the placeholder — `FileAttributeTagInfo` `10:0` (the file link `20:0`) where the owner and the host read `410:a0000003` (`420:a000000c`), `GetFileInformationByHandle` and `FileBasicInfo` attributes without `FILE_ATTRIBUTE_REPARSE_POINT`, and `FSCTL_GET_REPARSE_POINT` failing `ERROR_NOT_A_REPARSE_POINT` — 112 violations per transport, while the identity, the final path and a listing through the handle already matched the owner's (issue `2026-10-06-a-link-opened-as-itself-is-reported-as-a-plain-object-once-passed-to-another-process`, fixed in `2ad4c076a5`, closed by this change). Cost: four bytes more per announcement; no round trip, and none per query beyond the resolution the identity classes already made. Not covered (inferred from the code, not measured): a reparse point set on or removed from a workspace object through one of its handles after the handle was passed (`FSCTL_SET_REPARSE_POINT` / `FSCTL_DELETE_REPARSE_POINT`) changes what that process's handles report, not what another holder's do.
      - A **branch object the adapter serves** (what reaches the WinFsp volume past the shim: § 5.8 above) reports `FsCore::object_identity_in_branch`: an unchanged lower-layer object's host index, kept by the node its copy-up makes — so an identity survives the copy-up an open makes — unless the object has other names, whose copy is a new file (two names of one host object stop sharing an identity once the overlay has made them two files); otherwise the node id, in a range no host object has (bit 47 set, top 16 bits zero: an NTFS index's top 16 bits are a sequence number that is never 0 for a record in use, a ReFS index carries a non-zero tag there — measured `0x6000…`, `0x3000…`), so no branch object shares an identity with a host object on the drive. `ObjectIdentity` in `crates/agentharborfs-core/src/types.rs`.
      - `FileIdInfo` (`FILE_ID_INFO`, the 128-bit form) on an object the WinFsp volume serves is the host object's serial and 128-bit id — WinFsp does not implement `FileIdInformation`, and the shim answers it from the host's `FileStatBasicInformation` of the object the handle is open on, which the adapter asks of its own host handle on it (§ 1.2, "The same classes on a handle"; until 2026-10-08 it failed `ERROR_INVALID_PARAMETER`) — and on a workspace handle is the object's index zero-extended (above), with the backstore volume's 64-bit serial (the host's when the backstore is on the workspace's volume, the default placement). Open by file ID is not offered (flag table above).
      - Regression coverage: `e2e_windows_sandbox_file_identity_is_the_objects` (probe `drive_alias_probe identity`), interpose with the map on and WinFsp, a workspace, a carve-out and a read-only directory on the workspace's drive and a carve-out on a second drive: every passthrough identity is the host's, two files are two files, two names of one host file one file; in the workspace distinct objects are distinct, a junction made in the branch reaches its target's identity, identities survive writes and none is a passthrough object's, and every class — the `FileIdBothDirectoryInformation` and `FileIdExtdDirectoryInformation` listings, `GetFileInformationByHandle`, `FileIdInfo`, `FileInternalInformation` — reports the overlay's identity: the host object's for an unmodified and a written file and for a directory, a branch node's for a file the session created and for an opened hard-link name, the listing what the open then reports (a hard-link name's first listing the host object the names share). Proven to fail on the pre-fix adapter (252 violations) and on the pre-fix shim and daemon (workspace listings and opens; see the workspace bullet). Unit tests: the adapter's `file_identity_tests`, `FsCore`'s `tests/windows_identity.rs` (each fails with copy-up pinning removed, and the hard-link one with pinning made unconditional; `an_interposed_open_and_listing_report_the_objects_identity` with the interposed copy-up's pinning removed or a listing without identities), `win_host_object::tests`, the shim's `file_identity::tests` and `write_dir_entries_to_buffer_reports_the_file_id_of_each_entry`, and the daemon's `test_daemon_windows_open_and_listing_report_each_objects_identity`. A passed handle: `e2e_windows_sandbox_a_passed_handle_reports_its_owners_identity` (above; 48 violations before the change), and the unit tests `passed_handles::tests` (only the announced handle is adopted, under the receiver's own key, with the object's identity; the counter section is shared per session), `init_with_the_announcement_counter_adopts_only_the_passed_handles`, `an_open_asks_for_an_inheritable_handle_as_its_parameters_say`, `a_forwarded_handle_is_inheritable_when_its_open_asked`, `an_nt_open_asks_for_an_inheritable_handle_with_obj_inherit`, the daemon's `test_a_passed_handles_identities_are_returned_to_its_receiver` and `test_a_value_announced_again_names_the_handle_passed_last`, and the proto round-trips. A handle given up: `e2e_windows_sandbox_a_handle_given_up_leaves_nothing_at_its_value` (probe `drive_alias_probe handoff-move`, interpose and WinFsp, against a host run): the object opened at the value of a handle moved into a child reports its own identity and final path and a rename through it does what the host does, a move within the process keeps the owner's identity, and a file opened at a closed duplicate's value is renamed as itself; and the unit tests `a_handle_moved_away_with_close_source_leaves_no_entry`, `a_handle_moved_within_the_process_keeps_its_entry`, `a_closed_sources_entry_goes_and_completes_a_delete_only_when_nothing_holds_it` and `a_file_opened_at_a_closed_duplicates_value_is_its_own_file`. A delete pending on a passed handle: `e2e_windows_sandbox_a_delete_pending_on_a_passed_handle_completes_at_its_last_close` (probe `drive_alias_probe handoff-delete`, interpose and WinFsp, against a host run: every way of passing above, for a file and an empty directory, marked both ways; what every call answers and which names exist while held and afterwards, except a delete-pending read) and the `MD` / `NTMD` names afterwards in `e2e_windows_sandbox_a_handle_given_up_leaves_nothing_at_its_value`; the daemon's `shared_opens::tests` and `cross_process_handles` `test_a_shared_delete_*`, `test_a_holder_that_exits_without_closing_ends_its_hold` and `test_an_unwatched_holder_ends_its_holds_when_its_connection_drops`, the shim's `a_passed_handle_carries_its_opens_delete_and_hold`, and the proto round-trips. A link opened as itself: `e2e_windows_sandbox_a_link_opened_as_itself_is_the_link_in_every_process_it_is_passed_to` (probe `drive_alias_probe handoff-link`, interpose and WinFsp, against a host run of the probe on the same links: the attributes `FileAttributeTagInfo`, `GetFileInformationByHandle` and `FileBasicInfo` report, `FSCTL_GET_REPARSE_POINT`, the identity, the final path and a listing through the handle, in the owner and in each receiver, every way of passing above reading another class first; 224 violations before the change, and with the fix but without the attribute classes in the resolution of a passed handle, or without the `FSCTL_GET_REPARSE_POINT` one, the running receiver whose first query is that one fails), the shim's `a_link_opened_as_itself_is_passed_on_and_adopted_as_the_link`, `every_reply_that_reports_the_object_resolves_a_passed_handle_first` and `handles_lists_every_registered_handle_and_record_object_records_what_it_reports`, the daemon's `test_a_passed_handles_identities_are_returned_to_its_receiver` and the proto round-trips, which now carry a reparse tag.
    - **Replacing a file (2026-10-05).** An open that replaces an existing file — `CreateFileW(CREATE_ALWAYS)` (what `cmd`'s `>` uses), `TRUNCATE_EXISTING`, `NtCreateFile(FILE_SUPERSEDE)` — replaces it as on the host, in every class that may be written: the file keeps its identity, a writable carve-out's host file ends with the attributes the host would give it (`FILE_SUPERSEDE` replaces them, `FILE_OVERWRITE{,_IF}` merges), and a hidden or system file is replaced only by an open that names those attributes. Read-only passthrough and blacklisted files are denied (`ERROR_ACCESS_DENIED`, `STATUS_ACCESS_DENIED`) and left untouched. Until this change every such open of a file the WinFsp adapter served failed `ERROR_INVALID_FUNCTION` ("Incorrect function.") — the adapter had no `Overwrite` ([AgentHarborFS-WinFsp-Adapter.md](../AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md)) — on both transports; the workspace, whose objects the shim opens on forwarded handles, was not affected. A replacement also reports what the host's does — `ERROR_ALREADY_EXISTS`, `FILE_SUPERSEDED` — in the workspace too since 2026-10-06 (next bullet). Since 2026-10-06 the attributes a replaced file is left with are the host's in every class too, and a hidden workspace file is refused to an open that does not name it hidden ("File attributes", below). Regression coverage: `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host` (probe `drive_alias_probe replace`), interpose with the map on and WinFsp, which compares the attributes too since 2026-10-06.
    - **What an open reports it did (2026-10-06).** Every open says, as on the host, whether it found the file or made it: a successful `CreateFileW` (`CreateFileA`, `CreateFile2`) leaves `ERROR_ALREADY_EXISTS` (183) as the last-error value when a `CREATE_ALWAYS` or `OPEN_ALWAYS` open found the file and 0 otherwise ([CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)); a successful `NtCreateFile` / `NtOpenFile` reports in `IoStatusBlock.Information` `FILE_CREATED` for a file it made, and otherwise `FILE_SUPERSEDED` (`FILE_SUPERSEDE`), `FILE_OVERWRITTEN` (`FILE_OVERWRITE{,_IF}`) or `FILE_OPENED` ([NtCreateFile](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile)); an exclusive create of an existing file fails `ERROR_FILE_EXISTS` (80) / `STATUS_OBJECT_NAME_COLLISION` and leaves the file as it was. A workspace object is opened through the shim on a forwarded handle on its backstore copy, which the resolver has made before the daemon opens it, so only the overlay knows whether the object existed: `FsCore::fd_open_windows_resolve_target` says so (`WindowsOpenTarget::created` — the branch has a node for it, the session upper an unhooked entry, or the lower layer the object), the daemon returns it with the open (`FdOpenWindowsResponse::created`; for an object it opens itself, from its own `CREATE_ALWAYS` / `OPEN_ALWAYS` open's last error), and the shim reports it (`win32_open_last_error`, `nt_open_information`). Measured before the change on `origin/agents` b079d924c, both transports alike (a carve-out file otherwise matched the host):

      | Call                                                                                  | Host                           | Workspace before                                                                                                                                                                             |
      | ------------------------------------------------------------------------------------- | ------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
      | `CreateFileW(CREATE_ALWAYS)`, `OPEN_ALWAYS` on an existing file                       | succeeds, last error 183       | succeeds, last error 0 (the shim set none)                                                                                                                                                   |
      | `CreateFileW(CREATE_NEW)` on an existing file                                         | fails 80 (`ERROR_FILE_EXISTS`) | fails 183                                                                                                                                                                                    |
      | `NtCreateFile(FILE_SUPERSEDE)` on an existing / a missing file                        | `Information` 0 / 2            | 1 / 1                                                                                                                                                                                        |
      | `NtCreateFile(FILE_OVERWRITE{,_IF})` on an existing file                              | 3                              | 1                                                                                                                                                                                            |
      | `NtCreateFile(FILE_CREATE, FILE_OPEN_IF, FILE_OVERWRITE_IF)` on a missing file        | 2                              | 1                                                                                                                                                                                            |
      | carve-out `CreateFileW(CREATE_NEW)` / `NtCreateFile(FILE_CREATE)` on an existing file | fails 80 / `0xc0000035`        | succeeded (0 / `FILE_CREATED`) — the WinFsp adapter's `Create` opened the existing host file truncated ([AgentHarborFS-WinFsp-Adapter.md](../AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md)) |

      Regression coverage: `e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host` (probe `drive_alias_probe open`): every `CreateFileW` and `NtCreateFile` disposition on a file of the host, one the sandboxed program wrote and a missing one, in the workspace and a carve-out, interpose with the map on and WinFsp, against the same calls on the host.

    - **File attributes (2026-10-06).** A sandboxed program reads an object's `FILE_ATTRIBUTE_*` bits — read-only, hidden, system, archive, temporary, not-content-indexed, … — as the host reports them and sets them as on the host (§ 1.2): through its path (`GetFileAttributes{,Ex}W`, `NtQuery{,Full}AttributesFile`), its directory's listing (`FindFirstFileW`, every `NtQueryDirectoryFile` class) and a handle (`GetFileInformationByHandle`, `FileBasicInformation` and the other classes that carry them), and sets them with `SetFileAttributesW` or `FILE_BASIC_INFORMATION`. Until this change each class reported a fixed set — a host object the WinFsp adapter passed through `FILE_ATTRIBUTE_ARCHIVE` for every file, a workspace object `FILE_ATTRIBUTE_NORMAL` on every path query and listing — whatever the object's were; `SetBasicInfo` on a carve-out object did nothing; a workspace copy-up dropped the object's attributes, `SetFileAttributesW` on a workspace object changed only a POSIX mode no Windows query reports; and a workspace read-only file could be deleted (measured on b079d924c, both transports: issue `2026-10-05-sandboxed-files-report-synthetic-attributes`, fixed in `9c0e2bd2d1`, closed by this change). The rule now:
      - A **host object passed through** (carve-out, read-only passthrough, a second drive's view) reports the host object's own attributes, in an open, a later query and its directory's listing (`host_object_attributes` in `crates/agentharborfs-winfsp-host`; the adapter decides only the kind bits — `FILE_ATTRIBUTE_DIRECTORY` as it serves the object, `FILE_ATTRIBUTE_REPARSE_POINT` only for a link it reports as one). `GetSecurityByName` reports them too, so WinFsp's own access check refuses a write open of a read-only file and the replacement of a hidden or system one as NTFS does — but a directory's `FILE_ATTRIBUTE_READONLY`, which NTFS does not honour and WinFsp would. A carve-out object's attributes and times are set on the host object, a read-only file's included (one `FILE_BASIC_INFO` on a handle opened for `FILE_WRITE_ATTRIBUTES`), and one the session creates is created with the attributes its open names; a read-only passthrough object refuses a set (`ERROR_ACCESS_DENIED`).
      - A **workspace object** keeps its attributes where it keeps its data and times: on its copy in the session backstore, which the forwarded handle is on ([AgentHarborFS-Core.md](../AgentHarborFS/AgentHarborFS-Core.md) "Interpose / FD forwarding control-plane"). The copy-up an open makes gives the copy the host object's attributes — and a parent directory it materializes on the way its own (`FsCore::copy_lower_attributes_to_upper`); an object an open creates gets the ones the open names (`FsCore::fd_open_windows_resolve_target_with_attributes`; a read-only file's once its creating open has it, so that open may still write it); `SetFileAttributesW` and `FILE_BASIC_INFORMATION` set them on the copy (the shim's `SetFileAttributesW` hook opens the object for `FILE_WRITE_ATTRIBUTES` and sets them there, where it used to send a POSIX `chmod`). A path query and a listing report the copy's, or the host object's while nothing has copied it up — the attributes of the one record they report the object's size and times from ("File size and times", below; `FsCore::interposed_file_attributes`, `FsCore::listing_file_attributes`; `LstatResponse::file_attributes`, `DirEntry::attributes`), and a handle reports the copy's own; the host workspace object keeps its own. The file system then enforces them as it does on the host, because the daemon opens the copy with what the caller asked `NtCreateFile` for (`FdOpenRequest::windows`): an open that writes data is refused on a read-only file while one for its attributes, EAs, security or deletion only is not (so a read-only attribute can be cleared); an overwrite merges the attributes it names, and a hidden or system file is replaced only by an open that names those (`FILE_SUPERSEDE` replaces them instead); a refused open is `ERROR_ACCESS_DENIED`, where every refusal used to be `EIO`. A delete of a read-only file is refused: `DeleteFileW` asks the object's attributes first, and a delete-on-close the copy refuses (`STATUS_CANNOT_DELETE`) is no longer carried out by the last close regardless.
      - A **branch object the adapter serves** (what reaches the WinFsp volume past the shim, § 2.1) reports `FILE_ATTRIBUTE_ARCHIVE` (a directory `FILE_ATTRIBUTE_DIRECTORY`) as before, and its `SetBasicInfo` sets only times: the adapter's `FsCore` keeps no Windows attributes for its own nodes. Known difference.
      - **`CreateFile2` and attributes at creation (2026-10-07).** A `CreateFile2` names the daemon what the same `CreateFileW` names: its `CREATEFILE2_EXTENDED_PARAMETERS`' `dwFileAttributes`, `dwFileFlags` and `dwSecurityQosFlags` are `CreateFileW`'s `dwFlagsAndAttributes`, and its `lpSecurityAttributes` the inheritance (`create_file2_parameters`, handed to `fd_open_via_daemon` like every `CreateFile*` open); a `dwSize` smaller than the structure fails `ERROR_INVALID_PARAMETER`, as `CreateFile2` fails it ([CreateFile2](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfile2), [CREATEFILE2_EXTENDED_PARAMETERS](https://learn.microsoft.com/windows/win32/api/fileapi/ns-fileapi-createfile2_extended_parameters)). `hTemplateFile` is not carried, for either API: a new file takes no attributes from a template (measured on the host). An object an open creates gets the settable attributes it names but `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED`, which NTFS does not give at creation (measured on the host for `CreateFileW` and `NtCreateFile`, files and directories; `FsCore::give_new_object_attributes`). Until this change the `CreateFile2` hook passed only `dwFileFlags`, so a file it created was none of read-only, hidden, system or temporary, a hidden file could not be replaced by a `CreateFile2` naming it hidden (`ERROR_ACCESS_DENIED`), an overwrite merged no attributes, and a short `dwSize` was accepted; and a new file named not-content-indexed through either API was given it. Measured before the change on 360e09a67 (code as 02611dea4), both transports alike, 12 cells each (issue `2026-10-07-a-workspace-file-created-through-createfile2-loses-its-attributes`, fixed in `a484de5629`, closed by this change). Regression coverage: `e2e_windows_sandbox_a_createfile2_open_does_what_its_parameters_ask` (probe `drive_alias_probe create2`: new files read-only, hidden and system, temporary and not-content-indexed; a hidden file replaced without and with naming it; an overwrite merging; delete-on-close; a directory without and with backup semantics; inheritance; a template; `dwSize` 0, 12 and larger; every case through `CreateFileW` and `CreateFile2`, against the host's); unit tests `a_createfile2_open_names_what_the_same_createfilew_open_names` (shim) and `an_interposed_create_gives_the_new_object_the_attributes_it_names` (`FsCore`).
      - Regression coverage: `e2e_windows_sandbox_files_report_and_keep_their_attributes` (probes `drive_alias_probe attrs`, `setattrs`, `semantics`), interpose with the map on and WinFsp, a workspace, a carve-out and a read-only directory against the same calls on the host: every read route before and after a set, sets through `SetFileAttributesW` and `FILE_BASIC_INFO` (and a clear), a write open, a delete-on-close and a delete of a read-only file, a write open of and a file added to a read-only directory; afterwards the carve-out is as the host's own directory and the workspace and the read-only directory untouched; and `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host`, which compares the attributes a replaced file is left with. Unit tests: `FsCore`'s `tests/windows_attributes.rs`, the daemon's `test_daemon_windows_paths_listings_and_opens_report_and_keep_attributes`, the adapter's `passthrough_attribute_tests`, the shim's `links::tests` (`an_object_reports_its_own_attributes_with_the_kind_the_daemon_decides`, `listings_report_links_as_ntfs_does`), and the proto's wire pins.
    - **File size and times (2026-10-08).** Every listing and by-name query of a workspace object reports what an open of it reports — its size (`EndOfFile`), allocation size and four times — as on the host (§ 1.2): the finds (`FindFirstFileW`, `FindFirstFileExW` at both levels and with `FIND_FIRST_EX_LARGE_FETCH`, the narrow `FindFirstFileA`), every `NtQueryDirectoryFile{,Ex}` class that carries them, `GetFileAttributesExW`, `NtQuery{,Full}AttributesFile` and every query answered from the daemon's `lstat`; `NtQueryInformationByName` (§ 1.2 "A query by name") reads the same object — the lower layer's until the session copies it up, the copy afterwards (`FsCore::queried_by_name`). One record per object, kept where the object keeps its data: a lower-layer object nothing in the session has copied up reports the host object's (`LowerFs::metadata`, `LowerFs::metadata_in`); an object of the branch reports its copy's in the session backstore, which the forwarded handle is on, so a write, truncation, extension or overwrite the session makes through that handle — which the overlay's node never sees — is what the next listing and query report (`FsCore::object_metadata_in_branch`, `FsCore::interposed_object_metadata`, `FsCore::listing_object_metadata`, `agentharborfs_core::ObjectMetadata`; on the wire `LstatResponse::windows` and `DirEntry::windows`, `WindowsMetadata`; in the shim `windows/object_metadata.rs`, which every reply that carries them is filled from). The attributes ("File attributes", above) are the same record's. A listing is the file system's own answer for the directory — the copy's directory, or the host's — so a file still being written reports what its directory entry last recorded, as on the host. The session reads the copy's directory without opening its entries: NTFS brings a file's directory entry — its size and allocation size — up to date when any handle on the file closes, not only the writer's (measured 2026-10-09: a 4-byte file created and still open lists 0 / 0 while an open reports 4 / 8, and 4 / 8 once a second handle on it has been opened and closed; ReFS lists the allocation at once and lags only the size), so a listing that opened each entry would itself bring every file still being written up to date. Until 2026-10-09 it did: the merge of the backstore directory's children into a listing (`FsCore::merge_backstore_dir_entries`) took each child's metadata with a `std::fs::symlink_metadata` of its path, which on Windows opens the child and closes it again, and so a file the session was still writing listed as its open reports where the host's listing reported 0 / 0 (`e2e_windows_sandbox_listings_report_what_an_open_reports` with the temp root on NTFS, 16 cells, both transports); it now takes the metadata the listing itself returns (`DirEntry::metadata`, from the find data on Windows), which also saves an open and a close per backstore entry and listing (agent-harbor-pm `issues/2026-10-09-on-ntfs-a-copied-workspace-directory-is-listed-with-its-open-s-allocation-size.md`, closed by this change; unit test `FsCore`'s `a_file_still_being_written_is_listed_as_its_copys_entry_records_it`). A file a program creates in the workspace is made by the open the program holds: the resolver leaves a new file to the daemon's own open of its copy (`FsCore::fd_open_windows_resolve_target_for_open`, `WindowsOpenTarget::create_pending`), which makes it — `CREATE_NEW`, or `CREATE_ALWAYS` / `OPEN_ALWAYS`, with the attributes the open names — and hands that handle to the program, so the file system lays the file out as the host's. It matters on ReFS, which allocates a small file written through its creating handle differently from one created, closed and opened again (measured 2026-10-10: 4 bytes report 1024, listed at once, against 4, listed 0 until a handle closes; NTFS 8 either way). Until 2026-10-10 the resolver made every new file and closed it, so a file a program created on ReFS reported 4 / 4 where the host reports 4 / 1024, which the session's listings had hidden by bringing every entry up to date (agent-harbor-pm `issues/2026-10-10-a-file-the-session-creates-is-made-by-an-open-the-program-does-not-hold.md`, closed by this change; daemon test `test_daemon_windows_a_created_file_is_made_by_the_forwarded_open`, `FsCore`'s `a_file_the_daemons_open_creates_is_left_to_that_open`). A directory is still made by the resolver. The probe writes the file it keeps open a clock tick after creating it, so its times too show whether a listing reports its entry as last recorded; written in the same tick, the comparison measured whether the write happened to cross one. A link node reports its own times (a host link's four, copied up with it — the change time included — or those of the link the session made) and no size, and the placeholder an open of the link itself is served on is given them at every such open, so the handle reports them too. The copy-up an open makes keeps the object's times as it keeps its attributes (`FsCore::copy_lower_attributes_to_upper`), and leaves the times of the directory it copies the object into as they were (`FsCore::keeping_parent_times`): an object the session only read reports the host's times before and after it is opened. A directory's copy — made by an open of it, by the copy-up of something in it, and before a create in it — is made the same way, with the host directory's record and without asking the file system to create a directory that is already there (`FsCore::copy_up_directory_chain`, `make_dir_all`), so a create moves the directory's times from the host's and nothing moves those of the directories above it; the workspace root's copy, the backstore root, is given the host root's record when the session's first process registers (`FsCore::copy_up_root`), and is the root's record from then on (§ 1.2, the paragraph after "A directory is listed when a handle on it is read"; since 2026-10-09). An open that may only append (`FILE_APPEND_DATA` without `FILE_WRITE_DATA`) opens the copy append-only, so its writes land at the end of the file. Until this change a listing took the size from the overlay's node — 0 for a file the session created or wrote, the lower file's size for one it truncated, extended or overwrote — and reported every time 0 and the allocation size equal to the size; a by-name query reported the lower file's size for a file the session changed, a 4 KiB-rounded allocation and times from the overlay's node; the copy-up an open made gave the object the time of the copy-up; and an append-only open overwrote the start of the file. Measured before the change on `agents` d3e7c9e99, both transports alike (`drive_alias_probe meta`: an untouched file, files truncated, extended past a cluster, appended to, overwritten, created and closed, created and still open, a directory and a junction; every class above, before and after each object is opened, against an identical directory on the host): 2392 violations, e.g. a file the session appended 4 bytes to and closed listed `0` where the host lists `9` (`FindFirstFileW`, every `NtQueryDirectoryFile` class), a file truncated to 2 bytes `9` by `GetFileAttributesExW` and `NtQueryFullAttributesFile`, every listed time `0` (agent-harbor-pm `issues/2026-10-07-a-workspace-directory-listing-reports-a-file-the-session-wrote-as-empty.md`, closed by this change; msvcrt.dll's `stat` of a file the session wrote reported 0 for the same reason). Known difference: the allocation size of a copy is the backstore's — a block clone allocates whole clusters — so an object's allocation size can change when an open first copies it up; a listing taken before reports the host object's. On ReFS the clone also rounds the host file's own allocation size up to whole clusters (measured: 8 → 4096 for a 5-byte file), the one thing a copy-up changes about the host file. Regression coverage: `e2e_windows_sandbox_listings_report_what_an_open_reports` (interpose with the map on and WinFsp: sizes exactly, allocation sizes and times by whether they agree with the open's as they do on the host); unit tests `FsCore`'s `tests/windows_metadata.rs`, the shim's `object_metadata::tests` and `write_dir_entries_to_buffer_reports_what_an_open_reports`, the daemon's `append_only_tests`, the proto's `test_lstat_and_dir_entries_carry_windows_metadata`.
    - **A find that matches nothing (2026-10-08).** A find of a name a workspace directory does not hold fails `ERROR_FILE_NOT_FOUND` through every entry, wide and narrow: the `NtQueryDirectoryFile{,Ex}` that starts a scan answers `STATUS_NO_SUCH_FILE` when its search pattern matches nothing and only a later one `STATUS_NO_MORE_FILES` ([NtQueryDirectoryFile](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntquerydirectoryfile), "Return value"; the shim's `empty_query_status`, the scan's start kept per directory stream — `HandleMap::begin_dir_query`, reset by a restarted scan). Every listing holds `.` and `..` where the host's does ("Directory listings" below), so a first query that finds nothing found nothing on the host either (until 2026-10-10 the shim listed neither and answered a first query whose pattern matched them `STATUS_NO_MORE_FILES`). And a find whose pattern ends in a separator (`<dir>\`) has no name to match: `FindFirstFileW` fails `ERROR_FILE_NOT_FOUND` for an existing directory and `ERROR_PATH_NOT_FOUND` for a missing one, as on the host ([FindFirstFileW](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-findfirstfilew): the name must not end in a separator). Until this change the narrow finds (`FindFirstFileA`, `FindFirstFileExA`), which reach the directory query rather than the shim's wide find hooks, failed `ERROR_NO_MORE_FILES` (18) for a missing name, and so did msvcrt.dll's whole `stat` family's last error; and `FindFirstFileW` of `<dir>\` listed the directory, `.` first (measured on d3e7c9e99, both transports: `drive_alias_probe meta`, cells `*_NONE_*` and `*_SLASH_*`; agent-harbor-pm `issues/2026-10-07-a-narrow-find-of-a-missing-workspace-name-reports-no-more-files.md` and `issues/2026-10-07-findfirstfilew-of-a-workspace-directory-with-a-trailing-separator-lists-it.md`, closed by this change). msvcrt.dll's wide `stat` of `<dir>\` now succeeds as on the host: once its find fails as the host's does, the runtime asks `GetFileInformationByName` ("A query by name"). Regression coverage: the same e2e test, `e2e_windows_sandbox_a_crt_open_is_the_open_it_makes_on_the_host` (its `stat` cells no longer known gaps), and the shim's `an_empty_query_that_starts_a_scan_is_no_such_file`, `a_find_pattern_ending_in_a_separator_has_no_name` and `the_first_directory_query_of_a_scan_is_told_from_the_later_ones`.
    - **Directory listings: `.` and `..` (2026-10-10).** NTFS and ReFS list `.` and then `..` ahead of every other entry (one named `!b.txt`, which sorts before `.`, included) in every directory but a volume's root — so a wildcard find of an empty directory succeeds, and programs tell an empty directory from a missing one by it (Git for Windows' "is the clone destination empty") — and so does every listing in the sandbox, on both transports, through every route: `FindFirstFile{,Ex}{W,A}`, every `NtQueryDirectoryFile{,Ex}` class, a scan filling the buffer and one returning one entry per call, an empty directory, one the session made, one removed through another open and listed through an open made before, the workspace root; a drive's root lists neither. Measured on the host (Windows 11, NTFS `C:` and ReFS `D:`), and the rule in `agentharborfs_proto::dot_entries`, which the WinFsp adapter and the interpose daemon and shim follow:
      - `.` reports what an open of the directory reports: its attributes, times, size 0 and file id. `..` reports what an open of the parent reports on NTFS — on ReFS the directory's own record again, with file id 0 (`DotDotRecord`, decided by the host volume's file system name: `win_host_object::dot_dot_record`). A scan lists both exactly when its pattern matches `.` (`?` lists `..` too), and a pattern that is exactly `.` or `..` is refused `STATUS_OBJECT_NAME_INVALID`.
      - **The WinFsp adapter** (carve-outs, read-only directories and the directories above the workspace on both transports, and a branch directory a process the shim does not hook lists) emits them ahead of the listing's other entries (`emit_dir_entries_after`): `.` with the record `GetFileInfo` reports through the listing's open (`object_file_info`), `..` with the record a query of the parent by name reports (`named_object_file_info`), a marker naming `.` resuming at `..` and one naming `..` at the first other entry, as WinFsp's `memfs` does ([memfs.cpp](https://github.com/winfsp/winfsp/blob/master/tst/memfs/memfs.cpp), `ReadDirectory`). A branch-prefix ghost directory reports the host directory it passes through — its times, attributes and identity — where it reported no times (1601-01-01) until this change. A writable carve-out directory is listed through the adapter's own handle on it (opened with `FILE_LIST_DIRECTORY`), so one another open removed lists through the open as on the host.
      - **The interpose daemon** leads a listing with them when the shim asks (`DirReadRequest::with_dot_entries`, the stream's first read only; `FsCore::listing_dot_entries`), each with the identity, attributes and record the other entries carry; the shim asks only for a scan whose pattern matches `.`, and filters the pair by that rule (`dot_entries_listed`, `find_mask_includes_dot_entries`). Until this change the shim made up `.` and `..` for `FindFirstFileW` alone, with no times, attributes or identity, and its directory queries (which `FindFirstFileA` and every `NtQueryDirectoryFile` caller reach) listed neither.
      - Known differences: NTFS reports the `..` of a directory removed while open as `\$Extend\$Deleted` (attributes `0x16`, its own id and times), where it moved the object; no other volume has one, and the sandbox reports the parent the directory was removed from. WinFsp's driver matches a scan's pattern against each entry itself, so outside the workspace `?` lists `.` alone, `.` and `..` are listed rather than refused, and a scan that matched nothing answers its second query `STATUS_NO_SUCH_FILE` again (agent-harbor-pm `issues/2026-10-10-winfsps-driver-matches-a-directory-query-pattern-entry-by-entry.md`); and a workspace directory removed while open is not listed through the open on the shim (agent-harbor-pm `issues/2026-10-10-a-workspace-directory-removed-while-open-cannot-be-listed-through-the-open-on-the-interpose-shim.md`).
      - Before this change (measured on 32d8c78c5, both transports, NTFS and ReFS; agent-harbor-pm `issues/2026-10-08-an-empty-directory-outside-the-workspace-lists-as-not-found.md`, closed by it): a wildcard find of an empty directory outside the workspace failed `ERROR_FILE_NOT_FOUND`, and of a workspace one succeeded with timeless entries; `FindFirstFileA` of an empty workspace directory failed `ERROR_NO_MORE_FILES`. Regression coverage: `e2e_windows_sandbox_listings_report_what_an_open_reports` (probe `drive_alias_probe dots`, every class compared with the host's), `e2e_windows_winfsp_an_open_keeps_its_object_once_its_name_is_taken_as_on_the_host` and the delete-pending carve-out and rename e2e tests (their empty-listing gaps removed); the adapter's `a_listing_leads_with_the_dot_entries_as_the_host_lists_them`, `a_listing_resumes_past_the_dot_entries`, `a_root_lists_no_dot_entries`, `a_removed_carveout_directory_lists_through_its_open` and `a_ghost_directory_reports_the_host_directory_it_passes_through`; the daemon's `test_daemon_windows_listing_leads_with_dot_entries`; the shim's `find_filters_the_dot_entries_as_a_pair` and `a_scan_lists_the_dot_entries_when_its_pattern_matches_dot`.
    - **C runtime opens (2026-10-07).** A workspace object opened through a C runtime — msvcrt.dll's or the UCRT's `_open`, `_wopen`, `_sopen`, `_wsopen`, `_sopen_s`, `_wsopen_s`, `fopen`, `_wfopen` — is the open the runtime makes on the host: the identity of its handle (§ 5.8 "File identity"), whether it is inheritable (`_O_NOINHERIT`, `fopen`'s `N`), the last-error value a success leaves (`ERROR_ALREADY_EXISTS` for an `OPEN_ALWAYS` open that found the file), a failure's `errno`, `_doserrno` and last-error value, and what is left of a file it makes once it is closed — read-only for a `pmode` without `_S_IWRITE`, removed for `_O_TEMPORARY` (`D`), `FILE_ATTRIBUTE_TEMPORARY` for `_O_SHORT_LIVED` (`T`). Every runtime open ends in the one `CreateFileW` the runtime builds from its flags (the UCRT's `lowio/open.cpp` in the Windows SDK sources: `decode_options`, `create_file`), which reaches the shim's `CreateFile*` hooks, and the shim records every forwarded open — `CreateFile*` and `NtCreateFile` / `NtOpenFile` alike — through one helper (`record_forwarded_open`: the handle map entry, the reply's reparse tag and identity, delete-on-close, inheritance), so what an open reports does not depend on the API that made it. Until this change msvcrt.dll's `_open` and `_wopen` were hooked themselves and sent to the daemon by a route of their own, which reported the backstore copy's identity, named no attributes and no delete-on-close, and reported failures with the daemon's errno unmapped. And a `CreateFileW` without `FILE_FLAG_BACKUP_SEMANTICS`, or an `NtCreateFile` / `NtOpenFile` with `FILE_NON_DIRECTORY_FILE` — what every CRT open is — of a workspace directory now fails `ERROR_ACCESS_DENIED` / `STATUS_FILE_IS_A_DIRECTORY` as on the host (`opens_a_directory_as_a_file`); the daemon opens a directory for the shim whatever the caller asked, and the open succeeded. Measured before the change on 63da55eba, both transports alike (`drive_alias_probe crt`, 32 violations each):

      | Open of a workspace object                                                                    | Host                                      | Workspace before                                           |
      | --------------------------------------------------------------------------------------------- | ----------------------------------------- | ---------------------------------------------------------- |
      | msvcrt `_open` / `_wopen` of an unmodified file: handle identity                              | the host file's (`…:6000000002b98ea8`)    | the backstore copy's (`…6000000002b98eae`)                 |
      | msvcrt `_open` / `_wopen`, `_O_CREAT` on an existing file: last error                         | 183                                       | 0                                                          |
      | msvcrt `_open` / `_wopen`, `_O_CREAT \| _O_EXCL` on an existing file                          | `errno` 17, `_doserrno` 80, last error 80 | 17, 0, 0                                                   |
      | msvcrt `_open` / `_wopen` under a missing directory                                           | `errno` 2, `_doserrno` 3, last error 3    | `errno` 65538 (the wire-only `PATH_NOT_FOUND_ERRNO`), 0, 0 |
      | msvcrt `_open` / `_wopen` creating with `pmode` `_S_IREAD`: attributes after                  | `0x21`                                    | `0x20`                                                     |
      | msvcrt `_open` / `_wopen` with `_O_TEMPORARY`: after the close                                | gone                                      | `0x20`, kept                                               |
      | msvcrt `_open` / `_wopen` with `_O_SHORT_LIVED`: attributes after                             | `0x120`                                   | `0x20`                                                     |
      | every CRT entry of both runtimes on a directory                                               | `errno` 13, `_doserrno` 5, last error 5   | succeeds                                                   |
      | `CreateFileW` without backup semantics / `NtOpenFile(FILE_NON_DIRECTORY_FILE)` of a directory | `ERR:5` / `0xc00000ba`                    | succeeds                                                   |

      The other entries (msvcrt.dll's `_sopen`, `_wsopen`, `_sopen_s`, `_wsopen_s`, `fopen`, `_wfopen`, and every UCRT entry) already reached `CreateFileW` and matched the host but for the directory open. Regression coverage: `e2e_windows_sandbox_a_crt_open_is_the_open_it_makes_on_the_host` (probe `drive_alias_probe crt`, msvcrt.dll loaded before the shim initializes, as in a MinGW program): every entry of both runtimes against the host, each handle's identity against the `CreateFileW` handle's and the host file's, and nothing the session creates on the host; unit tests `a_forwarded_open_records_everything_its_reply_says` and `a_directory_is_not_opened_as_a_file` (issue `2026-10-06-a-workspace-file-opened-through-msvcrt-reports-its-backstore-copys-identity`, fixed in `02611dea4f`, closed by this change).

    - **C runtime file management (2026-10-07).** No C runtime entry is hooked: a workspace directory or file made, removed, renamed, changed or examined through msvcrt.dll's or the UCRT's `_mkdir`, `_rmdir`, `_unlink`, `remove`, `rename`, `_chmod`, `_access` or the `stat` family (narrow and wide) is the Win32 / NT call the runtime makes from its arguments (`CreateDirectoryW` / `CreateDirectoryA`, `RemoveDirectoryW`, `DeleteFileW`, `MoveFileExW`, `SetFileAttributesW`, `GetFileAttributesExW`, `FindFirstFile*`, `CreateFileW`, and the `NtCreateFile` they become), which the shim's Win32 and NT hooks serve, and the runtime sets `errno` and `_doserrno` from that call's Win32 error itself ([errno, \_doserrno](https://learn.microsoft.com/cpp/c-runtime-library/errno-doserrno-sys-errlist-and-sys-nerr)). Until this change msvcrt.dll's `_mkdir` and `_wmkdir` were hooked and sent to the daemon by a route of their own (added for `git clone` creating `.git/refs`, which `CreateDirectory*` and `NtCreateFile` now keep in the overlay), which reported a missing parent as `errno` 65538 (the wire-only `PATH_NOT_FOUND_ERRNO`) and left `_doserrno` and the last-error value 0 where the host has 2 / 3 / 3, and a taken name as 17 / 0 / 0 where the host has 17 / 183 / 183. Measured before the change on 360e09a67 (code as 02611dea4), both transports alike (`drive_alias_probe crt`, `crt_manage`: every entry of both runtimes on a fresh directory of files, a read-only file, an empty and a non-empty directory; issue `2026-10-07-a-workspace-directory-made-through-msvcrt-mkdir-reports-a-wire-only-errno`, fixed in `a484de5629`, closed by this change). Every other entry and case matched the host but cells that defects in the Win32 / NT hooks the runtimes reach change, each an open issue and listed by the test (`crt_known_gap`) — none since 2026-10-08. msvcrt.dll's `stat` family, which answers from a find of the path, reported a file the session wrote as empty, left last error 18 for a missing name and failed its wide entries `ENOENT` for a directory spelled with a trailing separator until 2026-10-08 ("File size and times" and "A find that matches nothing", below; for `<dir>\` the runtime asks `GetFileInformationByName` once its find has failed, which § 1.2 "A query by name" answers). A runtime's `rename` onto an existing name — `MoveFileExW` with `MOVEFILE_COPY_ALLOWED` — fails `errno` 17 / `_doserrno` 183 as on the host since 2026-10-08 (§ 1.2 "A rename replaces only when asked"); until then it replaced the name. Regression coverage: `e2e_windows_sandbox_a_crt_open_is_the_open_it_makes_on_the_host`, whose probe runs the management entries after the opens.

    - **Outside the hook.** The adapter's own answer — what a process outside the sandbox sees at the mount point, and what code that reaches the kernel without the shim sees (§ 2.1) — stays the AgentHarborFS volume's (`AgentHarborFS`, `0xa11f5001`, its `VolumeParams` flags), now with the size of the store's volume. Its flags still include `FILE_NAMED_STREAMS`: the adapter keeps WinFsp's `NamedStreams` on, because turning it off changes which names WinFsp accepts (`file:stream`, `file::$DATA`) — a behaviour change this fix does not make. With the safety net off (measurement only) no letter is redirected and a forwarded handle reports the backstore volume as it is.

  - Implementation: `crates/agentharborfs-interpose-shim/src/windows/nt_hooks.rs` (`NtQuerySymbolicLinkObject`, `redirect_identity_of_link`, `symbolic_link_reply`), `hooks.rs` (`GetVolumeNameForVolumeMountPointW`, `GetVolumePathNameW`, `redirected_root_volume_name`, `volume_path_of`) and `volume_info.rs` (`NtQueryVolumeInformationFile`, `letter_of_object_name`), with the flag set and the buffer rules in `crates/agentharborfs-proto/src/volume_features.rs` and the store's size in the WinFsp adapter's `store_volume_space`. Regression coverage: `e2e_windows_sandbox_redirected_drives_report_their_host_volume` (probe `drive_alias_probe volume`) runs every one of these APIs on the host and inside the sandbox — interpose with the map on and WinFsp, the workspace's drive and a second redirected drive, and for the volume information on a workspace, a carve-out and a read-only directory — and requires the host's answers (flags restricted to the supported set, free space no more than the host's), buffer-too-small failures included; then every feature the sandbox advertises must work in the workspace and the carve-out (`drive_alias_probe features`). Proven to fail on the pre-fix shim and adapter (24 violations for the naming APIs on 2026-10-04; 180 for the volume information, including two advertised features that failed, on 2026-10-05). Unit tests: `only_the_launchers_redirect_links_report_the_host_volume`, `a_redirect_link_answers_as_a_volume_link_the_system_created`, `a_redirected_drive_root_names_its_host_volume`, `a_path_on_a_redirected_drive_is_under_its_longest_host_mount_point`, the shim's `volume_info::tests`, `agentharborfs_proto::volume_features::tests` and the adapter's `volume_space_tests`.

- **Process-tree coverage — this is the part that is easy to get wrong.** `NtSetInformationProcess(ProcessDeviceMap)` binds the map to **exactly one process and is not inherited by its children**: _"This is only used when the lookup is occurring within the same process, no other process on the system see the new DosDevices map"_ ([Project Zero, "Windows Drivers are True'ly Tricky"](https://projectzero.google/2015/10/windows-drivers-are-truely-tricky.html); reproduced on Windows 11 26200). A sandboxed workload is a process _tree_ — a shell that runs compilers, linkers and git — so binding only the launched child covers the shell and **nothing the shell runs**. Coverage is therefore obtained by having each process bind the map to itself: the launcher publishes the private directory's absolute NT object path in `AGENTHARBORFS_DEVICE_MAP_DIRECTORY`, and the interpose shim — which Detours propagates into every descendant — binds it from its DLL entry point, before any of the new process's own code runs. Re-binding from outside (e.g. on a job-object new-process notification) is not an option: by the time an external watcher learns a process exists, it has already resolved paths. The primitive lives in `crates/ah-win-device-map`, whose module docs carry the measurements; regression coverage is `per_process_device_map_does_not_reach_descendants_without_a_rebind`, `descendants_see_the_redirected_drive_after_rebinding` and `interpose_shim_binds_the_device_map_in_its_dll_entry_point` in `crates/ah-sandbox-windows/tests/device_map_lifetime.rs`.
- **No shadow directory.** The private directory is created with plain `NtCreateDirectoryObject`. It needs no shadow: the object manager already falls back to `\GLOBAL??` when a name misses a process device map (XP and later), so a child whose map holds a single drive letter still resolves `C:` and launches images out of `C:\Windows\System32`. It also _cannot_ have one — a directory created by `NtCreateDirectoryObjectEx` with a shadow is rejected by `NtSetInformationProcess(ProcessDeviceMap)` with `STATUS_INVALID_PARAMETER`. That global fallback is what makes drive-symlink _deletion_ dangerous (an open of `<private dir>\D:` that misses returns the host's `\GLOBAL??\D:`), which is why the launcher creates before deleting and proves an object's own name with `NtQueryObject` before destroying it.
- **Scope:** drive-letter level only, and **that is wider than the hook gap it exists for.** An open the shim forwards goes through the AgentHarborFS daemon and uses a real NTFS handle on the backstore returned via `DuplicateHandle`, so the _data_ path for forwarded handles is unaffected — `read`/`write`/`mmap` on such a handle never reach the adapter, which is the property [AgentHarborFS-Core-Testing.md](../AgentHarborFS/AgentHarborFS-Core-Testing.md) **T4** pins. But a DOS device map redirects a drive letter and never a subtree, so the redirect is _not_ limited to resolutions that bypass every hook: it also catches (a) paths the shim deliberately hands back to the real syscall after classifying them § 5.2 row 3 read-only passthrough, (b) the kernel's own image opens, section creations and page-ins inside `NtCreateUserProcess`, which are not path APIs any shim can hook, and (c) — until 2026-09-24 — **the shim's own classifier I/O**: `canonicalize_for_daemon` called `GetLongPathNameW` on every path it classified, which opens and enumerates the parents of the path's components — through the map, and unlogged, because it runs under the hooks' re-entrancy guard. All three land on `agentharborfs-winfsp-host` as `BranchPassthrough`. The escape census (`AGENTHARBORFS_WINFSP_OP_CENSUS` joined with the shim's hook logs by `bench/escape_census.py`; research log, 2026-09-23) measured the split: gating the classifier's `GetLongPathNameW` removed **~90 %** of a `gcc` compile's adapter operations and **~95 %** of a whole Nim bootstrap's, while class (b) is 1.8–4.2 %. Class (c) is now gone: the classifier resolves 8.3 names only where they can alias a classification root, against the host volume rather than through the map (§ 5.6), and a whole Nim bootstrap serves 1.73 M adapter operations instead of 32.1 M (research log, 2026-09-24). What remains from the sandbox tree is loader-mapped images, processes' startup-directory opens and, on the Nim bootstrap, ~0.03 % of operations in which sandboxed `git`/`cc1` named paths inside the interpose backstore; no other unhooked access to an ordinary file or directory was observed. An earlier revision of this bullet said (b) was "the overwhelming majority"; that was an inference from hook logs that could not see (c), and the census refutes it. Per-class counts **and per-callback latencies** are available via `AGENTHARBORFS_WINFSP_OP_COUNTERS` (`crates/agentharborfs-winfsp-host/src/op_counters.rs`), which is the § 21 "forwarded-handle vs hidden-mount fallback rates" metric.

  There is a diagnostic consequence worth stating explicitly, because it is easy to get wrong when reading performance numbers taken in interpose mode. Interpose mode's purpose is not to be a second product transport; it is that the kernel serves file I/O on a forwarded handle, which separates `FsCore`'s cost from the transport's. Nothing in an interpose session transits `agentharborfs-winfsp-host`, so an interpose session measures `FsCore` without a transport. `e2e_windows_sandbox_interpose_safety_net_off_bypasses_the_adapter_entirely` asserts exactly zero adapter operations for it.

- **The directory name must survive every spawn path.** MSYS2 builds a Cygwin child's environment block itself and drops variables it does not know, so `AGENTHARBORFS_DEVICE_MAP_DIRECTORY` is re-injected by the shim's `CreateProcess*` hooks along with the rest of `process_hooks::PROPAGATED_ENV_VARS`. Until 2026-09-23 it was not on that list, and every MSYS2 program run by a shell in the sandbox (700 of 6 034 shim instances in a Nim bootstrap) started with no directory to bind and was outside the net. Each shim now logs `device-map status pid=… status=bound|failed|not-configured`; `e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified` asserts every shimmed process reports `bound`.
- **Residual limit, stated plainly:** because the per-process bind is performed by the shim, safety-net coverage equals shim-_injection_ coverage, not shim-_hook_ coverage. That is still the property the safety net is for — it fails closed for a process whose DLL loaded but whose syscall was not hooked — but a process the shim never loads into is covered by neither mechanism. **That includes every process of a different architecture from the shim**, because Windows cannot load a DLL of one machine into a process of another: an x64 shim cannot inject into a WOW64 (x86) process, nor into a native ARM64 / ARM64EC one. Every x64 Windows ships 32-bit `cmd.exe`, `powershell.exe` and friends in `SysWOW64`, so this was a one-command escape: measured 2026-09-24, `SysWOW64\cmd.exe /c "echo x> leak32.txt"` run from the sandboxed shell wrote `leak32.txt` to the **host** workspace with the net on and off alike (`docs/AgentHarborFS-Overhead-Research-Log.md`, 2026-09-24 (later), § 4). Windows offers no unelevated way to _confine_ such a process: the only device map a whole process tree inherits is the per-logon-session DosDevices directory, which would require a new logon session (`SeTcbPrivilege` / credentials, unavailable per section 10) or mutating the operator's own session directory and thereby their machine's drive letters.
- **The architecture gate closes that escape by failing closed (2026-09-25).** Because a process the shim cannot be injected into cannot be confined, it is **not allowed to run**. Every process-creation path the sandbox controls creates the child **suspended**, determines the machine it will actually execute as with `IsWow64Process2` (authoritative for WOW64 and ARM64 x64-emulation alike), and — unless that machine is the shim's own — terminates the suspended child before it runs and fails the creation with `ERROR_NOT_SUPPORTED` plus a log line naming the image and the machine. The predicate is machine-exact (an ARM64 image is refused by an x64 build even though both are 64-bit) and fails closed on an undetermined query; it is the platform-neutral `ah_win_image::pe_arch::running_process_confinability`, shared by both enforcers and unit-tested there.
  - **In the shim** (`crates/agentharborfs-interpose-shim/src/windows/process_hooks.rs`, `process_arch.rs`): the `CreateProcessW/A` and `CreateProcessAsUserW/A` hooks force `CREATE_SUSPENDED` (preserving the caller's own intent so a legitimately-suspended launch is left suspended), gate the created child, and resume it only if confinable. This covers every descendant spawn that reaches a Win32 `CreateProcess*` — including the MSYS2/Cygwin `exec` path, through which the measured `SysWOW64\cmd.exe` escape ran (confirmed in the shim's own `CreateProcessW` log).
  - **In the launcher** (`crates/ah-sandbox-windows/src/child_arch.rs`, applied in `run_in_job_object_with_dlls_and_device_map` and `launcher.rs`): the first sandboxed process is gated the same way after its suspended creation and before `ResumeThread`. `ah-cli` additionally resolves 32-bit launcher stubs to their 64-bit target and refuses a foreign top-level program up front (`resolve_unhookable_launcher_stub`, `sandbox_shim_injection_blocker`).
  - Regression tests: `e2e_windows_sandbox_interpose_wow64_child_is_refused_not_leaked` (net ON and OFF — proven to leak with the pre-fix shim, refused with the fix); the unit tests in `ah_win_image::pe_arch` and the shim's `process_arch`.
  - **Known gaps that remain (in reach only of a different mechanism):** see the threat-model note in § 2.1 below. The proper _confinement_ of a foreign-architecture child — a 32-bit shim build with cross-bitness injection — is assessed in the research log (2026-09-25) and not implemented; fail-closed refusal is the shipped behaviour.

**Out-of-process activation brokers are gated at the client chokepoint (2026-09-30).** The architecture gate above covers children the sandboxed process creates directly; it does nothing for a process a **broker** creates on the caller's behalf (COM local/proxy servers, WMI `Win32_Process.Create`, the Task Scheduler, the SCM, explorer-brokered `ShellExecute`), because that process is parented by `svchost`/`WmiPrvSE`/`services` — never shimmed, never device-map-bound, so it writes straight to the host. The request originates in the shimmed process through a small set of client-side APIs, so the shim now **refuses it there**: `CoCreateInstance`/`CoCreateInstanceEx`/`CoGetClassObject` for a denylisted broker CLSID (WMI locator, Task Scheduler, `ShellWindows`/`ShellBrowserWindow`/`Shell.Application`/`MMC20.Application`/`WSMan.Automation`) return `E_ACCESSDENIED`; `CoGetObject` refuses `winmgmts:`/`new:` monikers; `CreateServiceW/A` and `StartServiceW/A` are refused; and `CreateProcess*` of `wmic.exe`/`schtasks.exe`/`sc.exe`/`at.exe` is refused as defense-in-depth. The verdict is `CLSCTX`-independent (the WMI/Task-Scheduler/`Shell.Application` proxies activate in-process, so a local-server-bit test would miss them) and only these specific classes/executables are touched, so real toolchains (MSYS2, git, gcc, cargo, node) are unaffected. Implementation: `crates/agentharborfs-interpose-shim/src/windows/activation_hooks.rs` and `process_hooks.rs`, policy in `ah_win_image::activation_policy` (shared, unit-tested). It is unconditional — no environment variable or other state the sandboxed code controls can disable it (see § 2.1). What a user-mode hook cannot close — a hand-rolled DCOM/RPC request to a broker, the MI/WSMan WMI path, or an activation from an already-unshimmed process — is documented in § 2.1 with the AppContainer / restricted-token / job-object-`UILIMIT` mitigations. Regression tests: `e2e_windows_sandbox_interpose_wmi_process_create_is_refused_not_leaked` (host-write escape, proven to leak with the pre-fix shim), `e2e_windows_sandbox_interpose_com_broker_activation_is_refused`, `e2e_windows_sandbox_interpose_broker_launcher_process_is_refused` and `e2e_windows_sandbox_interpose_broker_policy_cannot_be_disabled_from_inside` in `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, plus the `ah_win_image::activation_policy` unit tests.

The M4 verification tests live alongside the M3 leak tests:

- `e2e_windows_sandbox_interpose_no_safety_net_still_isolates` — proves the shim's hook coverage alone is sufficient (the safety net does not mask hook regressions when disabled).
- `e2e_windows_sandbox_interpose_safety_net_catches_hook_gap` — proves the device-map primitive returns path-not-found when an unhooked child reaches for the substituted drive.
- `e2e_windows_sandbox_interpose_safety_net_off_bypasses_the_adapter_entirely` — proves the mount follows the map: zero adapter operations with the net off, pass-through-dominated traffic with it on, both measured in one run against one dedicated host.

**T8: a declined forward fails closed.** When `fd_open` declines forwarding for one file (T8), the open fails closed (`ERROR_NOT_SUPPORTED` / `STATUS_NOT_SUPPORTED`, naming `interpose-max-copy-bytes`), as on Linux and macOS. There is no mount to fall back to. (Until WA3d, see the status line at the top of this section: the shim opens the file through the WinFsp mount, gated on an in-child `QueryDosDeviceW` check, `crates/agentharborfs-interpose-shim/src/windows/kbp_fallback.rs`, pinned by `e2e_windows_sandbox_interpose_t8_declined_forwarding_falls_back_to_the_mount`.)

Both live in `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`. See `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org` §M4 for the full design and rationale.

### 5.9 Operating-system image directories are never redirected

The shim's path rewriter must hand the operating system's own image
directories to the real syscall unchanged, and must never gate them on a
supervisor approval. Concretely, these subdirectories of `%SystemRoot%`:

- `System32` — the native system directory
- `SysWOW64` and `SysArm32` — the WOW64 system directories
- `WinSxS` — the side-by-side assembly store
- `Globalization` — on-demand ICU/NLS data

`%SystemRoot%` is read from the OS (`GetSystemWindowsDirectoryW`), not from the
environment, so a sandboxed process cannot move the carve-out by editing
`SystemRoot`, and a Windows installation on a drive other than `C:` is handled.
The carve-out is per-directory, not per-tree: the rest of `%SystemRoot%` —
including `%SystemRoot%\Temp` — stays fully mediated, and matching is on whole
path components so `C:\WindowsApps` and `C:\Windows\System32Extra` are
unaffected.

This is a hard OS constraint, not a policy preference. The NT image loader
resolves DLLs lazily, at arbitrary points in a process's life rather than only
at startup. The clearest case is Winsock: `ws2_32!socket()` walks the Winsock2
provider catalog and loads `%SystemRoot%\System32\mswsock.dll` the first time a
process creates a socket. COM activation, media codecs, `.mui` resource lookups
and side-by-side activation contexts behave the same way for other components.
Redirecting those opens into the session overlay — which holds a workspace, not
a copy of Windows — makes the load fail, and the failure surfaces as an opaque
subsystem error rather than a path error: `socket()` reports
`WSAEPROVIDERFAILEDINIT` (`10106`). In that state none of the networking
requirements in section 7 are implementable, because no socket can be created
at all.

The carve-out costs nothing against the threat model in section 2. Per section
10 the sandbox launches unelevated, so the OS image directories are not
writable from inside it; they hold none of the sensitive locations enumerated
in section 5.3; and their contents are already readable by every process on the
host. In the vocabulary of section 5.2 they are **read-only passthrough**.

Regression coverage:

- `e2e_windows_overlay_drive_does_not_break_winsock_provider_init` in
  `crates/ah-sandbox-windows-e2e-tests/tests/network_tests.rs` asserts a
  sandboxed process can still create a socket while the overlay drive is
  active.
- The four port-window tests in the same file assert the same property on the
  path that first exposed the defect. They must never be allowed to skip on a
  provider-init failure: a shim that breaks Winsock makes every network
  assertion in that file vacuous.
- Unit tests in `crates/ah-sandbox-interpose-shim/src/path_rewrite.rs` pin both
  directions — the OS image directories pass through, and nothing else does.

### 5.10 Read-only passthrough is respelled past the device map

A DOS device map redirects a whole **drive letter**, never a subtree. §5.8's
safety net therefore re-points every path on the workspace's drive, including
the ones the shim has just classified as §5.2 **read-only passthrough** and
handed back to the real syscall. The kernel resolves those through the redirect
into the AgentHarborFS branch, `agentharborfs-winfsp-host` serves them as
`BranchPassthrough` by re-opening the real host file, and one NTFS open becomes
a user-mode filesystem round-trip.

None of that is the price of isolation. Read-only passthrough is by definition
traffic the sandbox has decided **not** to mediate, and in interpose mode the
safety net is defense in depth, not the mechanism (§5.8, first paragraph). And
the total cost is large: a Nim `csources_v3` build spawns on the order of a
thousand compiler / assembler / linker processes, each loading its image, its
DLLs and its headers from a toolchain directory that happens to live on the
workspace's drive. Measured on Windows 11 26200 with `just bench-nim`, same
workload, same binaries, warm caches, one variable each:

| configuration                                                    | build phase |
| ---------------------------------------------------------------- | ----------- |
| device map ON, toolchain on the redirected drive                 | 620 s       |
| `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` (no map), toolchain there | 230 s       |
| device map ON, toolchain moved to a **non**-redirected drive     | 190 s       |

The third row is the decisive one: full speed with the map still installed.

#### Where the cost actually is (measured 2026-09-16)

The natural hypothesis — that the taxed traffic is the read-only-passthrough
class, which the shim already classifies and hands back — is **wrong**, and the
numbers below are what refute it. All were taken with
`e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises`
(a real `csources_v3` fetch plus MinGW build inside the sandbox) and with an
in-sandbox micro-benchmark, on one host, back to back, with no other Cargo
consumer running.

| whole-build configuration                               | wall  |
| ------------------------------------------------------- | ----- |
| device map ON, pass-through respelling ON               | 522 s |
| device map ON, respelling OFF (ablation)                | 555 s |
| device map OFF (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`) | 185 s |

So the whole-drive redirect costs ~370 s (3.0x) and the respelling recovers
~33 s of it — 9 % of the tax, and inside the run-to-run spread (the same
configuration measured 496 s and 584 s on other runs the same morning).

The micro-benchmark narrows it down. Same workspace, same binaries, one variable:

| operation (in-sandbox)                              | map OFF          | map ON, respell OFF | map ON, respell ON |
| --------------------------------------------------- | ---------------- | ------------------- | ------------------ |
| 50 × `gcc --version` (process spawn)                | 3359 ms (67 ms)  | 15254 ms (305 ms)   | 14950 ms (299 ms)  |
| 2000 × bash `test -f <out-of-workspace file on D:>` | 809 ms (0.40 ms) | 35643 ms (17.8 ms)  | 36905 ms (18.5 ms) |

With the map installed a metadata probe costs ~45x more and a process spawn
~4.5x more — and the respelling moves neither. The shim's own hook log explains
why: one `gcc.exe` process issues 26 path-hook calls in total, of which 11 are
respelled (every `NtQueryAttributesFile` on the toolchain directory — the
mechanism engages exactly where designed), while the ~200 WinFsp operations that
process actually costs happen in paths no path hook sees:

- the image open, section creation and page-ins the kernel performs inside
  `NtCreateUserProcess`, which is not a path API the shim can hook, and whose
  child image therefore cannot be respelled without changing what the child
  reports as its own image path;
- Cygwin's stat path, which issues many NT calls per `test -f` and does not set
  `FILE_NON_DIRECTORY_FILE`, so the containment guard below correctly declines
  to respell it.

A second experiment bounds the WinFsp adapter's share: setting
`file_info_timeout(1000)` and `flush_and_purge_on_cleanup(false)` in
`agentharborfs-winfsp-host` (both deliberately disabled today, as a documented
workaround for a Cygwin fork / VM-layout collision) recovers 22-33 %
(stats 36905 → 24748 ms, spawns 14950 → 11727 ms) and still leaves the
redirected path ~30x slower than the un-redirected one. That change was
**measured and reverted**, not shipped: it guards a correctness failure.

The conclusion for anyone picking this up: the 3x is not paid by the class the
shim mediates or the class it classifies and releases. It is paid by routing an
entire drive letter through a user-mode filesystem, and the majority of the
resulting operations are ones no path hook can see. Recovering it requires changing the
redirect's **scope or target** — a DOS device map cannot express a subtree, so
defense-in-depth for the workspace subtree currently costs a 3x tax on the whole
drive — or making the branch's `BranchPassthrough` per-operation cost an order
of magnitude cheaper. Respelling the subset the shim can rewrite is correct, but
it is not that fix.

#### Correction (measured 2026-09-23): most of those operations are the shim's own

The two bullets above and the conclusion's "ones no path hook can see" were
inferred from the shim's hook log, and the hook log cannot see the one thing
that dominates: the shim's **own** classifier I/O. `canonicalize_for_daemon`
calls `GetLongPathNameW` (twice: a size query, then the fill) on every path it
classifies, workspace or not; `GetLongPathNameW` probes the path and opens and
enumerates the parent of every component that could be an 8.3 name; and those
nested opens run under the hooks' re-entrancy guard, so they are never logged.
On the redirected drive every one of them is an adapter operation.

The escape census (`AGENTHARBORFS_WINFSP_OP_CENSUS`, joined with the shim's hook
logs by `bench/escape_census.py`; `docs/AgentHarborFS-Overhead-Research-Log.md`,
2026-09-23) measured it directly:

- one `gcc` compile + link: 33 766 adapter operations with the shipping shim,
  **3 434** with the classifier's `GetLongPathNameW` gated to paths containing
  `~` — about **90 %** of the adapter's work is the classifier. Data reads were
  unchanged; every directory enumeration the adapter served came from it;
- a whole Nim bootstrap: 32 108 657 adapter operations as shipped, **1 695 280**
  with the same gate — **−94.7 %**, every phase still succeeding and the
  workspace still clean; `read_directory` fell from 4 917 529 to 104;
- the kernel's image open and page-ins inside `NtCreateUserProcess` — the
  first bullet above — are real but small: 1.8–4.2 % of adapter operations.

This is also why the respelling below did not help: it rewrites the final call,
after the classifier has already walked the path's ancestors through the map.
The conclusion therefore changes: most of the whole-drive tax is removable in
the shim, without changing the redirect's scope or target.

The same shim is injected into WinFsp-transport sessions, and the walk
dominates there too: the same `gcc` compile under `agentharborfs-winfsp` issued
33 768 adapter operations with the shipping shim and 3 435 with the gate
(−89.8 %). This is why the two transports measured identical adapter loads.

#### Resolved (2026-09-24): the classifier no longer walks paths through the map

`canonicalize_for_daemon` no longer calls `GetLongPathNameW`. 8.3 names are
resolved only where they can alias a classification root, against the host
volume (§ 5.6). Measured (`docs/AgentHarborFS-Overhead-Research-Log.md`,
2026-09-24): a whole Nim bootstrap serves **1 732 660** adapter operations on
the interpose transport and **1 729 109** on the WinFsp transport, against
32 108 657 before; `read_directory` 4 917 529 → 132; one `gcc` compile issues
no directory enumerations at all. Pinned by
`e2e_windows_sandbox_classifier_does_not_walk_paths_through_the_adapter`. What
the net still carries from the sandbox tree is now dominated by hook-classified
hand-back (82 %) and the kernel's image traffic (~15 %).

For the share it _can_ reach, the shim **respells** a pass-through path into
the pre-redirect volume-GUID name of its drive — `\??\Volume{…}\<rest>` —
before handing it to the real syscall. `\??\Volume{…}` misses the session's private device-map
directory, so the object manager falls back to `\GLOBAL??` (the same fallback
§5.8 relies on to keep `C:` resolving), and the open reaches NTFS directly.
The launcher publishes each redirected drive's pre-redirect identity in
`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`, because it is the only party that can
still read it: a redirected letter no longer names a volume root.

Requirements:

- The respelling is **opt-in**, not on by default:
  `AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL` must be explicitly set to a
  non-off value in the launching environment. The measurements above are the
  reason — the effect on a real build is inside the run-to-run spread, so
  enabling it by default would be shipping on a hypothesis. The mechanism is
  retained, gated and tested because it is the semantically correct treatment of
  the class, because its classification half (next bullet but one) is a security
  fix that is _not_ optional, and because it becomes worth switching on once the
  dominant cost above is addressed. That cost was addressed on 2026-09-24 ("Resolved
  (2026-09-24)" above); the respelling has not been re-measured since, so it
  stays opt-in until it is.
- It applies **only** to the `agentharborfs-interpose` transport. The same shim
  DLL is injected into WinFsp-transport sessions, where the device map _is_ the
  data path
  (`AgentHarborFS-Per-process-FS-mounts.md` § "The device map must be bound per
  process, not per sandbox"), so the permission is carried by the explicit
  launcher-published variable and the shim treats an absent variable as **off**.
- It must be applied strictly **after** the classification of the original
  path — skip-list, blacklist deny, workspace check, overlay-cache reroute and
  the §5.2 read-only-passthrough write-deny — so it can never turn a denied
  write into an allowed one.
- A respelled spelling that re-enters a hook must be **classified, not
  skipped**: `\??\Volume{…}\…`, `\Device\HarddiskVolumeN\…`, their Win32
  (`\\?\…`, `\\.\…`) forms, and any of those wrapped in the object-manager
  root symlinks (`\\?\GLOBALROOT\Device\HarddiskVolumeN\…`,
  `\??\GLOBALROOT\GLOBAL??\Volume{…}\…`) naming a redirected drive must
  translate back to that drive letter and take the ordinary §5.2 path. The
  translation is centralised in `nt_device_path_to_dos_path`, which peels every
  such wrapper (`peel_nt_volume_wrappers`) to the canonical `Device\…` /
  `Volume{…}` core before matching the drive's published or in-process-resolved
  identity — see § 5.11, "Volume-namespace spellings of a workspace path".
  (Before this was required, the shim's skip-list passed the whole NT volume
  namespace through unconditionally, so a sandboxed process could read _and
  write_ any workspace file by naming it
  `\??\Volume{<workspace volume>}\<workspace-relative path>`; the `GLOBALROOT`
  wrappers were a still-open remainder of the same class until 2026-09-25.)
  This requirement is **unconditional** — it is not gated on the respelling
  being enabled, because the hole it closes predates the respelling and is open
  whenever a drive is redirected at all.
- A respelled handle must never be able to anchor a `RootDirectory`-relative
  open, because the anchor fallback deliberately refuses an out-of-workspace
  anchor and would pass the relative open through to the host. Only directory
  handles can anchor one, so only opens that provably cannot return a directory
  handle (`FILE_NON_DIRECTORY_FILE` set, `FILE_DIRECTORY_FILE` clear) may be
  respelled. Directory opens keep the un-respelled, device-map-resolved path.
- The mechanism must be inert rather than wrong whenever anything is unusual —
  an un-redirected drive, a missing or non-volume published identity, a
  drive-relative `X:rel` path, a handle-relative `OBJECT_ATTRIBUTES`. Every
  such case hands the real syscall the original path, which is the behaviour
  that predates the mechanism.

It also strengthens §5.9. An OS image directory on a drive that a policy path
happened to put under the device map (every drive named by `--mount-rw`,
`--overlay` or `--blacklist` is redirected) is served out of the branch today;
respelled, it reaches the real host volume, which is what §5.9 requires.

Regression coverage: unit tests in
`crates/agentharborfs-interpose-shim/src/windows/mod.rs` and
`.../nt_hooks.rs` pin all five requirements above; the end-to-end cost is
pinned by
`e2e_windows_sandbox_interpose_write_to_parent_relative_path_materialises` in
`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, which runs a
real `csources_v3` fetch and MinGW build inside the sandbox against a fixed
budget in `.config/nextest.toml`.

### 5.11 The backstore path is never exposed to a sandboxed process

In `agentharborfs-interpose` mode a workspace open is served on a real kernel
handle to the session's **backstore** copy of the file (a read clones or
copies the lower file up first, so even an unmodified file is a backstore
object, with the lower file's attributes — § 5.8 "File attributes"). The backstore — its on-disk layout, its location, and the fact that
every session's backstore is a sibling under one `interpose-sessions\`
directory — is an implementation detail (§ 5.1: "the sandbox must never expose
the real backstore or hidden fallback mounts in user-visible path reporting").
A sandboxed process must only ever see the virtual workspace.

The kernel names a handle by the object it actually opened, so **every** API
that reports a handle's or a mapped section's name answers with the backstore
path unless the shim rewrites it. `GetFinalPathNameByHandleW` was rewritten in
2026-05-27 (M3.6); the handle-based and object-manager APIs were not, and
measured (research log, 2026-09-25) returning
`\AgentHarbor\agentharborfs-backstores\interpose-sessions\…\<rel>` (or its
`\Device\…` form) from inside the sandbox. The shim
(`crates/agentharborfs-interpose-shim/src/windows/backstore_names.rs`) now
rewrites every such answer back to the host object the backstore file stands
for — a workspace object (`<backstore>\rel` → `<workspace>\rel`) or an
`--overlay` cache object (`<backstore>\cache\rel` → `X:\cache\rel`, the
daemon's own layout) — across the full name surface:

- `GetFinalPathNameByHandleW` (all volume/name forms) — the original M3.6
  rewrite;
- `NtQueryInformationFile` `FileNameInformation`,
  `FileNormalizedNameInformation` and the `NameInformation` member of
  `FileAllInformation` — which is also the lower half of
  `GetFileInformationByHandleEx` `FileNameInfo` / `FileNormalizedNameInfo`;
- `NtQueryObject` `ObjectNameInformation`;
- `NtQueryVirtualMemory` `MemoryMappedFilenameInformation` — the API under
  `GetMappedFileNameW` — so a mapped section's name is covered too.

A kernel answer truncated by a small caller buffer is re-queried in full before
it is judged, so a short buffer cannot hide a backstore name; a translated name
that no longer fits its `UNICODE_STRING` fails closed rather than returning the
backstore name. The drive→device resolution for the `\Device\…` forms uses the
launcher-published § 5.10 volume identity (the kernel cannot answer it from
inside the redirected device map).

A process's **current directory** is the same concern: a child whose logical
working directory exists only in the overlay is started in the backstore copy
of that directory when — and only when — this process is **not** covered by the
§ 5.8 device map (net OFF, or an unbound child), because then the logical
spelling names nothing on the host. For a map-covered process the child is
started in the logical (workspace) directory, which the inherited map resolves;
starting it in the backstore was both an isolation leak (`GetCurrentDirectoryW`
and every relative open then reported a backstore path) and, through the map, a
per-spawn `ERROR_ACCESS_DENIED` cost. Where the backstore cwd is still used
(net OFF), `RtlGetCurrentDirectory_U` — under `GetCurrentDirectoryW/A` and every
CRT `getcwd` — is rewritten to report the logical path.

A sandboxed process can still _name_ the backstore through the
`AGENTHARBORFS_INTERPOSE_BACKSTORE` environment variable propagated to children.
This is safe against **writes**: `workspace_absolute` translates any backstore
spelling (DOS, `\\?\`, `\\?\GLOBALROOT\Device\…`, `\\?\Volume{…}\` or MSYS
`/d/…`) back to its workspace path via `backstore_to_workspace_path` before the
open reaches the real syscall, so a write through a backstore spelling is
**mediated** into the overlay (routed through the daemon, host workspace
unchanged), never a direct write to the physical backstore that would bypass the
overlay's accounting. A change that stops routing backstore spellings through
that translation would reopen this as a real write bypass.

Regression coverage: pure unit tests in `backstore_names.rs` (the translator
and the three reply-buffer writers) and the child-cwd predicate; end-to-end,
`e2e_windows_sandbox_interpose_backstore_paths_never_leak_to_a_process`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, probe
`backstore_name_probe`) runs every name API in the sandbox over a lower file, a
copied-up file, a new file, a directory and a relative name, and asserts no
answer names the backstore — proven to fail against a pre-fix shim.

**Volume-namespace spellings of a workspace path (closed 2026-09-25).** A write
to a **workspace** path spelled through its NT **device** or **volume-GUID**
name — `\\?\GLOBALROOT\Device\HarddiskVolumeN\…`, `\??\Volume{…}\…`,
`\\.\Volume{…}\…`, and the root-less NT `\Device\HarddiskVolumeN\…` an
`NtCreateFile` `OBJECT_ATTRIBUTES` can carry — reaches the volume _without_ the
drive letter the § 5.8 map redirects, so before this change it bypassed the
overlay and hit the **host** workspace — and the same spellings of a
**blacklisted** file skipped the blacklist deny, so it could be read and
overwritten on the host (measured: `GLOBALROOT`-wrapped device names with the
net ON; those and every volume-GUID form with the net OFF). The volume GUID and
device names are obtainable from `GetFinalPathNameByHandleW`, so the escape was
reachable. It is
closed the same way the § 5.10 "re-entry is classified" requirement is: at the
classifier's single high-fan-in entry, `nt_device_path_to_dos_path` (the shim's
`windows/mod.rs`) now **peels** every Win32/NT namespace wrapper —
`\\?\` / `\??\` / `\\.\`, then any run of the object-manager root symlinks
`GLOBALROOT\` / `GLOBAL??\` / `??\` — with `peel_nt_volume_wrappers`, reducing
each spelling to the canonical `Device\…` / `Volume{…}` core that
`map_nt_device_path_with_mappings` already recognised (commit 47f7a9df3). Every
downstream test — workspace routing, blacklist deny, the M4 write-deny, the
skip-list refusal — then classifies the spelling exactly like its drive-letter
form. Under the shipping (net ON) posture the launcher-published volume identity
(`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`) supplies both the GUID and device
forms; under the net-OFF posture — where the classifier alone is the isolation
mechanism (§ 5.8, first paragraph) and no identity is published — the shim
resolves the workspace/backstore drive's volume GUID and device in-process
(`query_volume_guid_form` / `query_dos_device`, valid because the drive is not
redirected there). Regression coverage: unit tests in `windows/mod.rs`
(`peel_nt_volume_wrappers_reduces_every_spelling_to_the_object_core`, the
GLOBALROOT/`\\.\` cases in `respelled_spellings_classify_back_to_their_drive_letter`)
and end-to-end
`e2e_windows_sandbox_interpose_volume_device_spellings_do_not_escape`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, probe
`volume_spelling_escape_probe`), which writes a workspace and a blacklisted file
through every spelling under both § 5.8 postures and asserts nothing reached the
host — proven to fail against a pre-fix shim.

The classifier recognises a **volume** by the launcher-published or
in-process-resolved identity of a drive it knows about. Two further mechanisms
can alias the same volume — a second drive letter, and a link — and both are
**virtualized** (§ 1.2) rather than refused: the alias or link is created where
§ 1.2 puts it, and the classifier resolves it, so every path through it is
classified by its real target.

**A second drive letter aliasing the workspace volume.** A sandboxed process can
create a _second_ drive letter that aliases the workspace volume —
`subst X: D:\ws`, `DefineDosDeviceW("X:", …)`, or a direct
`NtCreateSymbolicLinkObject` under its own device-map directory — and then reach
the workspace as `X:\<ws-relative>\file`. `X:` names no root the launcher
published, so a classifier that took the spelling at face value would label
`X:\<ws>\x` an out-of-workspace drive (before 2026-09-30 a write through it
escaped to the **host** workspace under the net-OFF posture, and a blacklisted
file spelled through it skipped the blacklist deny). The shim
(`crates/agentharborfs-interpose-shim/src/windows/`) handles it in two places:

- **Creation — a session-owned entry in the private device map.** The
  `DefineDosDeviceW` / `DefineDosDeviceA` hooks (which also cover `subst.exe`,
  a same-architecture child the shim injects into) and the
  `NtCreateSymbolicLinkObject` hook for a drive-letter object name have the
  launcher's alias broker define the alias in the session's private device
  map, owned by the session (§ 5.8, "Drive-letter aliases defined in the
  session"). They refuse — with `ERROR_ACCESS_DENIED` / `STATUS_ACCESS_DENIED`
  — only where the alias cannot be virtualized or would break isolation: when
  there is no private map (the interpose transport, § 2.1), for the letters the
  session depends on, for a raw target that cannot be expressed through the
  map, and for a drive-letter link in a host DOS-device directory
  (`\GLOBAL??\X:`, `\Sessions\<n>\DosDevices\<luid>\X:`, or `\??\X:` in a
  process the shim could not bind) in every posture.
- **Resolve at classification.** `canonicalize_for_daemon` keys on the
  resolved **(volume identity, volume-relative path)** of every drive letter. An
  unknown letter is resolved through the process's **live** device map with
  `QueryDosDeviceW` (`dealias_drive_letter_path`) — which reads the map and never
  opens a file, so unlike `CreateFile` / `GetFinalPathNameByHandle` it is safe on
  the hot path. A chain of aliases is followed to the letter it ends on — the
  sandbox's own workspace/backstore letters and the § 5.8-redirected letters end
  a chain and are never resolved themselves, since the live map (which the
  shim reads past its own § 5.8 reporting hook) would answer with the
  redirect target — and the path is classified there, on any
  volume: `subst Y: C:\tools` classifies `Y:\x` as `C:\tools\x`, so a
  carve-out is writable and a blacklisted directory denied through an alias on
  any drive. Results are cached per letter for one generation of the session's
  alias broker (§ 5.8): a letter another process defines or removes is seen by
  the next classification after the change. Only the classification uses the
  resolved spelling; the real call names the alias, which the kernel resolves
  the same way (the window between the two is the residual race of § 2.1).

**Mount points / directory junctions / directory symlinks onto the workspace
volume.** A reparse point whose target is inside the workspace or a blacklisted
directory is followed by the kernel, not the lexical classifier (§ 5.6 lists
junctions and symlinks as an aliasing mechanism the short-name rule does not
resolve). A sandboxed process can create one in a writable carve-out with
`FSCTL_SET_REPARSE_POINT` (junction / mount point, the `mklink /J` primitive)
or `CreateSymbolicLinkW` (directory symlink, `mklink /D`) — § 1.2 creates such a
link on the host — and name the workspace or a blacklisted file through it.
Every access through it is classified by the resolved target, per § 5.6's
precedent (commit `0b86e605f`) in both the shim and the adapter:

- **Shim, first line.** The `CreateSymbolicLinkW` hook and the
  `NtFsControlFile` hook (`FSCTL_SET_REPARSE_POINT`, the code
  `kernel32!DeviceIoControl` and `mklink /J` lower to) let a link in a
  writable carve-out be created on the host, and the classifier follows the
  host links below a carve-out before it decides a path's class (see "Links in
  a writable carve-out" below), so a path through the link reaches the branch,
  the blacklist deny or read-only passthrough as its target does. A link
  created **inside** the workspace — by `CreateSymbolicLinkW` or by
  `FSCTL_SET_REPARSE_POINT` — is not this vector: it is a link node in the
  branch and never a reparse point on the backstore (see "Links created in the
  workspace" below).
- **Daemon + adapter, defence in depth.** `FsCore::classify_path`
  canonicalises a symlink target for the blacklist in interpose mode and
  reclassifies a resolved target that lands in the **workspace** (routing the
  access through the overlay instead of the host). The WinFsp adapter's
  `classify_for_branch` resolves reparse points (`resolve_reparse_target`,
  `std::fs::canonicalize`) before its own § 5.2 enforcement, for the
  lexically-outside classes that could hide one — the same
  first-line-shim / defence-in-depth-adapter split the 8.3 short-name rule
  uses. This covers a host-placed reparse point and any future hook gap. It
  resolves the links in a path's **parent** and classifies a link at the final
  component where the link is: every operation that reaches the adapter on a
  final link is an operation on the link itself, because an access that
  follows it is handed back to WinFsp and returns under the target's name (see
  "Links on the WinFsp volume" below).

The daemon's realpath check strips the `\\?\` verbatim prefix
`std::fs::canonicalize` returns before comparing against plain-spelled policy
roots (until 2026-09-30 it never matched on Windows). With the net ON a
`--mount-rw` drive is itself redirected into the WinFsp branch, whose adapter
implements reparse points (see "Links on the WinFsp volume" below), so a link
can be created in a carve-out in both § 5.8 postures and the resolution above
(shim) and below (adapter) applies in both.

Regression coverage: unit tests in the shim's `windows/mod.rs`
(`dealias_*`, `link_target_absolute`, `reparse_substitute_name`) and
`ah_win_device_map::alias::drive_letter_of_device_name`; defence-in-depth unit tests with real `mklink /J`
junctions,
`junctions_into_blacklist_or_workspace_are_reclassified_without_the_shim`
(adapter) and
`interpose_junction_is_classified_by_its_resolved_target_on_windows`
(`FsCore`), each proven to fail with its half of the fix disabled; and
end-to-end
`e2e_windows_sandbox_interpose_drive_alias_and_junction_cannot_escape`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, probe
`drive_alias_escape_probe`), which — under both § 5.8 postures — creates each
alias and link from inside the sandbox (a drive-letter alias is refused with the
map off, § 2.1) and writes / reads through it, asserting nothing
reached the host workspace and the blacklist stayed denied; proven to fail
against a pre-fix shim.

**Links created in the workspace are link nodes in the branch (2026-10-03,
[Windows-Sandbox-Transparency.milestones.org](../../milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org)
M2).** § 1.2 virtualizes a symbolic link, junction or mount point created in
the workspace as "a link stored in the branch". Until this change a junction
was not: `mklink /J` lowers to `CreateDirectoryW` and then
`FSCTL_SET_REPARSE_POINT` on the opened directory, the handle named the
backstore copy, and the shim passed the control code to NTFS — so the
backstore held a real mount point, the daemon's own `CreateFileW` on paths
below it was followed by the kernel, and writes through it landed on the
**host** target (a workspace directory, or a read-only passthrough one) on
every configuration. Symbolic links were link nodes already, but could not be
followed (`ERROR_IO_DEVICE`), refused absolute targets, and reported as plain
entries. Now:

- **Creation.** `CreateSymbolicLinkW` sends `Request::LinkCreate` with the
  link's kind (`SYMBOLIC_LINK_FLAG_DIRECTORY`) and its target spelled as NTFS
  stores it (an absolute target as its `\??\` NT path). The
  `NtFsControlFile` hook routes `FSCTL_SET_REPARSE_POINT` on any workspace
  object — identified by the handle's object name, translated back from its
  backstore spelling — to `Request::LinkCreate` as well, turning the existing
  (empty) directory or file node into a junction or symbolic-link node
  (`FsCore::create_link`, with NTFS's rules: a directory must be empty, a
  junction cannot be set on a file). The call never reaches NTFS, so nothing is
  ever materialized as a reparse point in the backstore. Another
  name-surrogate tag on a workspace object (one the kernel would follow) is
  refused with `STATUS_ACCESS_DENIED`; a tag that names no other object passes
  through. Absolute Windows targets are accepted.
- **Resolution.** `FsCore` follows the branch's link nodes anywhere in a path
  (`expand_branch_links`: a target replaces the path up to the link; a relative
  one is joined to the link's directory with `..` collapsed lexically, as
  Windows does; `\??\` / `\\?\` / `UNC` spellings become host paths; at most
  63 links per path, the Windows limit, then a too-many-links error). It runs
  before classification in every daemon entry point a path can cross a link through
  (`fd_open_windows_resolve_target`, `stat`, `lstat`, `opendir`, `readlink`,
  `mkdir`, `rmdir`, `unlink`, `rename`, link creation), so the § 5.2 class is
  the **target's**: a workspace target is served from the branch, a
  blacklisted one is denied, a read-only passthrough one is read from the host
  and a write to it is denied with `ERROR_ACCESS_DENIED` — what a direct write
  gets. It stops where the path leaves the workspace; the host resolves its
  own links there, and the existing `canonicalize` step of `classify_path`
  sees the result. Where the path leaves the branch's own tree it goes on in
  the lower layer, whose links are followed the same way (see "Links already
  in the workspace" below).
- **Reporting.** An open with `FILE_FLAG_OPEN_REPARSE_POINT` /
  `FILE_OPEN_REPARSE_POINT` (sent as `O_NOFOLLOW`) of a link is served on an
  empty placeholder of the link's type in the backstore, and the daemon returns
  the link's reparse tag with the handle (`FdOpenWindowsResponse::reparse_tag`).
  The shim answers `FSCTL_GET_REPARSE_POINT` on such a handle from the node
  (`Request::LinkQuery`, in the reparse-buffer layouts of
  <https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/>), and adds
  `FILE_ATTRIBUTE_REPARSE_POINT` and the tag to the handle-attribute queries
  (`NtQueryInformationFile` basic / all / network-open / attribute-tag / stat
  classes, `GetFileInformationByHandle{,Ex}`) — in the process that opened
  it and in every process the handle is passed to (§ 5.8, "File identity":
  the announcement carries the tag with the identity). The path-attribute queries
  (`GetFileAttributes{,Ex}W`, `NtQuery{,Full}AttributesFile`) now describe the
  link itself (`lstat`), as NTFS does: `0x410` for a directory link, `0x420` for
  a file symbolic link. `RemoveDirectoryW` removes a directory link, not its
  target.

What M2 left — listings, `FSCTL_DELETE_REPARSE_POINT`, 8.3 spellings of a
target, the link kind in an archive — is covered by M3 below.

Regression coverage: `FsCore` unit tests in
`crates/agentharborfs-core/src/tests/windows_links.rs` (creation, mid-path and
final-component resolution, relative and absolute targets, junction vs.
symbolic-link rules, target classification for workspace / read-only
passthrough / blacklisted targets, the placeholder and its reparse tag, link
cycles), the shim's `windows/links.rs` unit tests (reparse buffers, attribute
patching, `FSCTL_SET_REPARSE_POINT` routing), and end-to-end
`e2e_windows_sandbox_links_in_the_workspace_never_reach_the_host` and
`e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, probe
`workspace_link_probe`), which compare every link cell with the host on the
interpose transport (§ 5.8 map on and off) and the WinFsp transport — all
proven to fail on the pre-M2 code.

**Links: listings, reparse-data removal, short-name targets, archives
(2026-10-03,
[Windows-Sandbox-Transparency.milestones.org](../../milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org)
M3).** The rest of what § 1.2 asks of a link in the workspace:

- **Listings.** `FindFirstFileW` and `NtQueryDirectoryFile` list a link as NTFS
  does: `FILE_ATTRIBUTE_REPARSE_POINT` (with `FILE_ATTRIBUTE_DIRECTORY` for a
  directory link), size 0, and the reparse tag in
  `WIN32_FIND_DATAW::dwReserved0` / the `EaSize` member of every
  `FILE_*_DIR_INFORMATION` class that has one
  (<https://learn.microsoft.com/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw>).
  The daemon's `DirEntry` carries the link's kind (`link_kind`, appended to the
  wire struct), and the shim formats it (`links::listing_attributes`). A
  directory opened with `CreateFileW(FILE_FLAG_BACKUP_SEMANTICS)` — no
  `FILE_DIRECTORY_FILE` — is now registered as a directory handle whenever the
  daemon opened a directory stream for it; before, `NtQueryDirectoryFile` on it
  (the route of `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`) went
  to the kernel and listed the backstore copy: no lower-layer entries, links as
  their empty placeholders.
- **`FSCTL_DELETE_REPARSE_POINT`** on a handle that names a link node
  (`FILE_FLAG_OPEN_REPARSE_POINT`) is checked as NTFS checks it — the input is
  exactly a reparse-buffer header with `ReparseDataLength` 0 and the link's own
  tag, else `STATUS_IO_REPARSE_DATA_INVALID` / `STATUS_IO_REPARSE_TAG_MISMATCH`
  (<https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point>)
  — and then `Request::LinkDelete` turns the node into an empty directory (a
  directory link) or an empty file (a file symbolic link); the handle stops
  reporting a reparse point. Any other handle goes to the file system, which
  answers `STATUS_NOT_A_REPARSE_POINT` for a placeholder as for any plain object.
- **8.3 spellings of a target.** `FsCore::expand_branch_links` respells a link's
  target with the shared short-name resolver (`ah-win-short-names`, the rule of
  § 5.6) against the session's roots before it decides whether the target is in
  the branch, so a target spelled `C:\Users\LONGUS~1\…\ws\x` reaches the branch
  (including a directory that exists only there) and one that names a
  blacklisted directory through its short spelling stays denied.
- **The daemon knows the session's blacklist and carve-outs.** The launcher
  passes `--blacklist-path` / `--carveout-path` to `agentharborfs-daemon` as it
  already passed `--overlay-path`. The shim classified every path it saw
  against them, but the target of a link in the branch is resolved by the
  daemon alone, which did not have them: a link in the workspace to a
  blacklisted file was **read from the host** (measured on all three
  configurations), and a link to a carve-out was read-only.
- **Archives.** `export_branch_archive` writes a POSIX `pax` extended header
  before each link entry with `AGENTHARBORFS.linkkind` (`symlink`,
  `directory-symlink`, `junction`) and `AGENTHARBORFS.linktarget` (the target as
  stored, which tar's `/`-separated link name cannot hold); import restores the
  kind and the exact target. A reader that does not know the keywords sees a
  symbolic link.

**Links in a writable carve-out (2026-10-03, M3).** § 1.2: "Create a link
inside a writable host carve-out — created on the host … with every access
through it classified by its resolved target". The shim lets such a link be
created on the host, and the classifier follows the **host** links below a carve-out
root before it decides a path's class (`resolve_carveout_links`, in the shim's
`windows/mod.rs`): each component below the root is asked about on the host
(`GetFileAttributesW`, then `FSCTL_GET_REPARSE_POINT` on the link itself, under
a hook guard); at a junction or symbolic link the target replaces the path
walked so far, and the walk goes on while the result is still in a carve-out
(at most 63 links). Links in the middle of a path are followed for every
operation (`canonicalize_for_daemon`); the final component only for an open that
follows links — `NtCreateFile` / `NtOpenFile` without `FILE_OPEN_REPARSE_POINT`
and the directory a `FindFirstFileW` lists — so deleting, renaming or inspecting
the link acts on the link. A path that leads out of the carve-out takes the
class of where it leads: the workspace is served from the branch (a write
through a junction from a carve-out into the workspace lands in the overlay,
never in the host workspace), a blacklisted target is denied, a read-only
passthrough target is readable and its writes are denied. The queries use the
path's host spelling: a drive the § 5.8 map redirects is read through its
pre-redirect volume-GUID name (§ 5.10), so a link the WinFsp adapter left on the
host is followed too. Cost: nothing for a path outside every carve-out (a
lexical test); one attribute query per component below the carve-out root for a
path inside one.

With the § 5.8 map on, the carve-out's drive is served by the WinFsp adapter,
which creates, reports and follows the link itself: see "Links on the WinFsp
volume" below.

Regression coverage: `FsCore` tests in `tests/windows_links.rs` (listing kinds,
`delete_link`, short-name targets into the workspace and the blacklist) and
`archive.rs` (`test_archive_round_trip_keeps_each_link_kind`); shim unit tests
(`listing_attributes`, `check_delete_reparse`, the directory formatters,
`kind_for_daemon_open`, `resolve_carveout_links_with` over a fake namespace);
end-to-end, the `workspace_link_probe` matrix in
`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`:
`e2e_windows_sandbox_links_in_the_workspace_behave_as_on_the_host` (now with
listings, reparse-data removal, blacklisted and carve-out targets),
`e2e_windows_sandbox_links_with_short_name_targets_behave_as_on_the_host`
(fixtures on a volume that generates 8.3 names),
`e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host_without_the_device_map`
and `e2e_windows_sandbox_links_in_the_workspace_never_reach_the_host` — each
proven to fail on the pre-M3 tree. The carve-out cells with the map on are in
`e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host` (M4, below).

**Links on the WinFsp volume (2026-10-03,
[Windows-Sandbox-Transparency.milestones.org](../../milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org)
M4).** With the § 5.8 map on, every path on a redirected drive that is not the
workspace — a `--mount-rw` carve-out, read-only passthrough — is served by
`agentharborfs-winfsp-host`, and so is anything the shim does not mediate
(image loads, processes it cannot inject into, future hook gaps). The adapter
mounts its volume with `FSP_FSCTL_VOLUME_PARAMS::ReparsePoints` and implements
WinFsp's reparse-point callbacks (`GetReparsePointByName`, `GetReparsePoint`,
`SetReparsePoint`, `DeleteReparsePoint`; `ResolveReparsePoints` is WinFsp's own
`FspFileSystemResolveReparsePoints`; <https://winfsp.dev/doc/>,
`crates/agentharborfs-winfsp-host/src/reparse.rs`):

- **Creating a link in a carve-out** — `FSCTL_SET_REPARSE_POINT`, which
  `mklink /J` issues and `CreateSymbolicLinkW` issues after creating the empty
  object — is passed to the host object, so the link is created on the host
  (§ 1.2) with NTFS's own rules; `FSCTL_DELETE_REPARSE_POINT` likewise. On a
  read-only passthrough object either is a write and is denied
  (`ERROR_ACCESS_DENIED`); in the branch (a workspace path the adapter serves)
  it sets or clears a link node, the M2 representation
  (`FsCore::set_link_in_branch` / `delete_link_in_branch`). A name surrogate
  other than a symbolic link or mount point is refused in both, as the shim
  refuses it in the workspace.
- **Reporting.** A host symbolic link or mount point, and a link node, report
  `FILE_ATTRIBUTE_REPARSE_POINT` with their tag — `0x410` for a directory link,
  `0x420` for a file symbolic link, as NTFS and the shim report them — in the
  attribute queries and in directory listings (the tag in `dwReserved0` /
  `EaSize`; a junction used to be listed as a plain file), and
  `FSCTL_GET_REPARSE_POINT` returns the host link's own buffer or the one the
  shim builds for a node (the layouts are shared in
  `agentharborfs_proto::reparse`). A host reparse point with any other tag (WOF
  compression, cloud files, dedup, app-exec links) is not reported: the I/O
  manager cannot follow it without the file-system filter that sits on the host
  volume, so such objects keep being read through the host, as before.
- **Following.** `GetSecurityByName` answers `STATUS_REPARSE` for a path that
  passes _through_ a link, and reports a link at the final component as one, so
  WinFsp resolves it: a relative symbolic link inside the volume, an absolute
  one and every junction by handing the target back to the I/O manager, which
  re-parses it **through the caller's device map** — a target on a redirected
  drive returns to the adapter under its own name. Every access through a link
  is therefore classified by its resolved target exactly as a direct access to
  the target is: a write into the workspace through a carve-out junction reaches
  the branch, a blacklisted target is denied, a read-only passthrough target is
  read-only. The link itself — its attributes, its reparse data, deleting or
  renaming it — is classified where the link is (a carve-out junction into the
  blacklist can be inspected and deleted, as on the host), and an open of a
  link that reaches `Open` (with `FILE_OPEN_REPARSE_POINT`, or a kernel-mode
  open, which WinFsp does not resolve) opens the link itself, never its host
  target. Cost: one `canonicalize` of the parent per passthrough lookup proves
  the common case — no link on the way — and only a mismatch pays for a walk of
  attribute queries.

The interpose shim already followed host links below a carve-out root itself
(M3, `resolve_carveout_links`), so a shimmed process's accesses through a
carve-out link never reach the adapter; M4 makes the links visible and creatable
there and makes the adapter's answers agree with the host's for everything else.

Regression coverage: adapter unit tests (`reparse_point_tests` in
`crates/agentharborfs-winfsp-host/src/main.rs` — a junction set in a carve-out
is created on the host and reported, read back, listed and removed; none can be
set on a read-only passthrough directory; a link is classified where it is and a
path through it is handed to WinFsp; a link node is set, reported and removed
with NTFS's rules; a link is listed with its attributes and tag — and
`src/reparse.rs`), `FsCore` tests for the branch-explicit link calls
(`tests/windows_links.rs`), `agentharborfs_proto::reparse` tests; end-to-end,
`e2e_windows_sandbox_links_in_a_carveout_behave_as_on_the_host` (no longer
ignored: every `CARVE_*` cell matches the host under interpose with the map on
and off and under WinFsp) and the tightened
`e2e_windows_sandbox_interpose_drive_alias_and_junction_cannot_escape` (the
control junction must now be created in both postures) — each proven to fail on
the pre-M4 adapter.

**Links already in the workspace (2026-10-05).** A junction or symbolic link
that is in the host workspace before the session is in the branch's lower
layer, not a link node, and § 1.2 asks the same of it: following it resolves
through the session's own view and the target is classified there. Until this
change `expand_branch_links` walked only the branch's nodes and left the rest of
a path to the host: with `linked` a host junction to `sub`, a read of
`linked\three.txt` was served from the host's `sub\three.txt`, the copy-up a
write makes put a second copy under `linked\three.txt`, and a write through
either path was invisible through the other — on both transports, since
workspace opens go through the shim and the daemon on both. The junction itself
was reported as a plain object, and a listing through it failed
`ERROR_IO_DEVICE`. Now:

- **Resolution.** Where the walk leaves the branch's tree — a name the branch
  has no node for, under a directory node — it goes on in the lower layer
  (`FsCore::lower_link_at`): each remaining component is asked what it is on the
  host (`LowerFs::lookup`: one `GetFileAttributesW`, and only a reparse point
  pays for `FSCTL_GET_REPARSE_POINT`), a symbolic link or mount point is
  followed exactly as a link node is, and a name the branch took from the
  lower layer — whited out (deleted, renamed away) or below one, or at or below
  an opaque directory — a non-directory or a missing name ends the walk
  (`FsCore::lower_visible_in_branch`). A node of the branch shadows the lower
  layer, so a link the session deleted, or replaced with a directory, is no
  longer followed; a directory made where the session removed a link is new and
  empty, never a view of the link's target (§ 1.2). Every entry point that follows link nodes
  follows these (the list under "Links created in the workspace" above). Cost:
  a plain lower directory is remembered for the session (`lower_plain_dirs`,
  bounded at 64 Ki entries), so after the first walk through it a path costs no
  host query; the final component of a path that follows links costs one
  attribute query while it is not in the branch. Trade-off: a directory the
  host replaces with a link while the session runs is seen as a directory
  until the session ends — the lower layer is the host workspace, which the
  session itself never changes. Windows only (`lower_links_followed`): the
  Linux and macOS interpose daemons still let the host resolve lower-layer
  links, which their specs do not decide.
- **Reporting.** A lower link is reported as the host stores it: `LinkQuery`
  (`FSCTL_GET_REPARSE_POINT`) returns its SubstituteName and kind read from the
  reparse data (`win_host_object::link`) — a junction as a junction, its target
  as `\??\C:\…`, not `std::fs::read_link`'s directory symbolic link with a
  `\\?\` respelling — and a listing reports the same kind. Opened itself
  (`O_NOFOLLOW`), it is copied up as a link node with that target and kind
  (`copy_up_from_lower`, which until then copied a link as a file) and served on
  a placeholder as a link node is. `RemoveDirectoryW` removes a lower directory
  link itself, never its target.
- **WinFsp adapter.** `link_query_in_branch` and `branch_path_crosses_link`
  consult the lower layer the same way, so a lower link the adapter serves is
  reported with `FILE_ATTRIBUTE_REPARSE_POINT` and its tag, its reparse data is
  the host's, and a path through it is handed to WinFsp to resolve — the gap M4
  left. Its `host_link_reparse_data` now shares the core's query.

Regression coverage: `FsCore` tests in `tests/windows_links.rs`
(`lower_layer_links`: one file through a lower junction and through its
target's path; the junction opened itself, queried, `lstat`ed and listed as a
junction; relative directory and file symbolic links; targets outside the
workspace and in the blacklist classified where they lead; a removed lower
junction; the branch-explicit entry points), `win_host_object` tests, the
adapter's `a_link_in_the_lower_layer_of_a_branch_is_reported_and_crossed_as_a_link`;
end-to-end, `e2e_windows_sandbox_a_link_already_in_the_workspace_is_followed_in_the_branch`
(a host junction and, where the host allows them, host symbolic links in the
workspace: each reported as the host reports it, a write through one path read
through every other, one file identity) and
`e2e_windows_sandbox_file_identity_is_the_objects`, whose workspace fixture has
its host junction back — each proven to fail before this change.

---

## 6) Process & debugging requirements

- Debugging is **enabled by default** but must be confined to **same-session processes only**.

- Same-session debugging is enabled by the combination of:
  - shared session AppContainer SID
  - process object DACLs that grant debug rights to that SID
  - hook-layer filtering so tools like debuggers and `tasklist`-style tools only see the session cohort

- Cross-boundary debugging and signaling must fail, both at the shim layer and at the kernel security boundary.

- `--no-debug` disables same-session debug rights by tightening process DACLs and denying relevant shim-mediated operations.

- The supervisor, helper service, and AgentHarborFS daemon remain outside the sandbox and must not be debug-attachable from inside it.

---

## 7) Networking requirements and localhost strategies

### 7.1 Baseline networking policy

- **Default (`local` profile):** egress, no inbound ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still has no egress).

- **Without the network:** no egress, no inbound. The per-session AppContainer receives **no network capability**.

- WFP installs per-session rules keyed to the session AppContainer SID at least at:
  - `ALE_RESOURCE_ASSIGNMENT` (bind/resource allocation)
  - `ALE_AUTH_LISTEN`
  - `ALE_AUTH_CONNECT`
  - `ALE_AUTH_RECV_ACCEPT`

- `--allow-network` enables outbound networking, still subject to policy and auditing.

- Inbound remains off unless explicitly configured.

- **Necessary services.** A session's upstream LLM and the Agent Harbor REST server are necessary services of the session, as on Linux ([Local-Sandboxing-on-Linux.md](Local-Sandboxing-on-Linux.md) §7, "Necessary services"): whatever network a session is denied, the sandbox itself keeps these reachable, with no per-launch opt-in, each as exactly that service. The upstream LLM is the agent's own LLM endpoint and, for a captured launch, the capture wrapper's route upstreams and custom backends. The REST server is reachable only as the daemon's token-only session listener, which admits nothing but the session's capability token or an SDK token, so every call is authenticated as the session; the main REST port is never opened, and no loopback exemption beyond these ports is granted. Where these are loopback services, the per-session WFP rules permit exactly their ports for the session AppContainer SID. Not delivered yet: no Windows launch arranges these permits, so a session whose network the sandbox denies does not reach them.

  approval: pending (operator decision 2026-12-04, relayed by fm-mgr: the upstream LLM and the REST server are necessary services of a sandboxed session)

### 7.2 Localhost isolation strategies

Because Windows has no network namespace for ordinary desktop processes, localhost semantics need an explicit per-session strategy.

- **Strategy A — Fail with error (default):**
  - each sandbox session receives a listening port window
  - the launcher exposes `LISTENING_BASE_PORT` and optionally `LISTENING_PORT_COUNT`
  - binds outside the window are denied with a clear error
  - no rewrite occurs

- **Strategy B — Rewrite to alternative port window:**
  - the network hook library interposes `bind`, `connect`, Winsock equivalents, and relevant extension APIs
  - attempts to use localhost are rewritten into a per-session mapped port range
  - the port map is maintained by the supervisor and shared with the shim via a protected shared-memory object or named pipe
  - WFP still enforces the resulting port window as a backstop

- **Strategy C — Rewrite to per-session loopback alias (advanced):**
  - a privileged helper pre-allocates a loopback alias for the session
  - the hook layer rewrites localhost binds/connects to that alias
  - WFP constrains use of the alias and associated port window
  - use this only when device-level separation is specifically desired and the operational overhead is acceptable

Notes:

- Strategies B and C are mutually exclusive with A.

- AppContainer loopback should remain **disabled by default**. If a strategy requires loopback, grant exemption only to the **session AppContainer** and remove it at teardown.

- For non-localhost egress, the supervisor may later add domain/IP approval caching similar to macOS and Linux.

---

## 8) Package manager integration

- The default rule is: **warm reads from the host, disposable writes in the session**.

- For common developer caches (Cargo, npm, pip, NuGet, Gradle, etc.), use overlay-backed directories so that:
  - the host cache contents are visible immediately
  - writes stay session-local and are discarded

- Persistent write access is reserved for explicit brokered cases such as daemon-mediated stores.

- System-wide installers and package managers that require elevation or broad host mutation are denied by default. Examples include:
  - machine-scope MSI installs
  - admin-scoped `winget` flows
  - Chocolatey or similar tools when they would escape the sandbox boundary

- If support is added later, it should be via a **brokered installer service** with explicit approval and strict policy, not by giving the sandbox broad admin access.

---

## 9) Nested virtualization (optional capability)

- **Containers inside the sandbox** are enabled by default and can be disabled per session, but must not expose the host Docker/Containerd named pipes or host control sockets.

- Preferred model for advanced support:
  - a brokered per-session runtime (for example, a dedicated WSL2 distro or Windows container environment)
  - a session-scoped named pipe or control channel, not the host daemon endpoint

- **VMs inside the sandbox** are enabled by default and can be disabled per session:
  - default to user-mode networking where possible
  - keep VM images under session-approved storage
  - Hyper-V acceleration is opt-in and should be surfaced as an increased trust/attack-surface decision

- None of these advanced modes may weaken the base guarantees for the default local sandbox profile.

---

## 10) Privilege model & hardening

### 10.0 No-elevation default path and helper boundary

- The normal launch path should work **without elevation** for:
  - per-session AppContainer profile creation
  - restricted token setup
  - Job object creation and assignment
  - ConPTY setup
  - AgentHarborFS interpose launch and control-plane communication

- A **minimal Windows service** (or an extension of the existing privileged daemon model) is used only when necessary for:
  - WFP rule installation/removal
  - loopback alias setup or teardown
  - session-specific loopback exemptions
  - hidden mount plumbing that cannot be done unprivileged
  - advanced container/VM features

- The privileged helper/service must never run the target workload. It performs setup, returns handles/IDs, and remains outside the sandbox.

### 10.1 Token and object hardening

- Use `CreateRestrictedToken` (or equivalent token-hardening flow) before launch.

- Launch at **low integrity** inside the AppContainer.

- Create all named pipes, shared memory objects, events, hidden mounts, and temp roots with DACLs scoped to:
  - the user SID as needed
  - the session AppContainer SID
  - the supervisor/service as needed

- Do not grant `Everyone`, `Authenticated Users`, or `ALL APPLICATION PACKAGES` broader access than necessary.

### 10.2 Filesystem/backstore hardening

- The sandboxed AppContainer must not be granted blanket access to the real host filesystem.

- It may be granted access only to:
  - session temp/state roots
  - explicit persistent carve-outs when configured
  - session control endpoints

- The real host paths remain inaccessible unless a broker duplicates an approved handle or the path is an explicit carve-out.

### 10.3 Session backstore lifecycle

Every AgentHarborFS session on Windows writes its upper layer into a HostFs **session backstore** under the backstore base chosen by `backstore_placement_for_workspace` (`<workspace-volume>\AgentHarbor\agentharborfs-backstores` when that volume can clone, else the per-user cache directory; `AH_AGENTHARBORFS_BACKSTORE_BASE` overrides):

| Owner                                                                      | Location                                                              |
| -------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `ah sandbox` (the interpose daemon of every Windows AgentHarborFS session) | `<base>\interpose-sessions\agentharborfs-interpose-backstore-<token>` |
| `agentharborfs-winfsp-host` without `--backstore-root`                     | `<base>\<workspace-leaf>-<hash>.host-<token>`                         |

A backstore is **process-scoped state**: its content blobs are named from an in-memory counter and all of its metadata lives in the owning `FsCore`, so nothing can use it after its processes are gone. Its lifecycle is therefore tied to theirs by a lease, specified in [AgentHarborFS-Backing-Storage-Lifecycle.md § 7](../AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md#7-session-backstore-lifecycle):

- `ah` creates the backstore with a `<name>.lease` file beside it and holds a shared lock on the lease; the `agentharborfs-daemon` it spawns attaches to the same lease (`--backstore-lease`) and refuses to start if it cannot.
- The daemon runs in a kill-on-close Job object owned by `ah`, so it dies with `ah` however `ah` dies (Windows has no SIGTERM-style cleanup: a harness timeout, `TerminateProcess` or `Ctrl+C` runs no destructor).
- On session end — success or error — `ah` kills and waits for the daemon (the sandbox job has already been drained, [§ 4.3](#43-job-object-as-the-session-cohort-and-teardown-anchor)) and removes the backstore, but only after taking the lease exclusively, i.e. only when no process is attached any more.
- Every session start, every WinFsp host start, and every drop of a private `WinFspHost` sweeps the base: a backstore whose lease no live process holds is removed; a held one is never touched. A killed session's backstore is therefore reclaimed by the next start.
- Whatever teardown cannot remove stays leased-but-unlocked for the next sweep. Directories without a lease (from builds that predate leases) are never swept.

Regression coverage: `crates/agentharborfs-core/src/session_backstore/tests.rs` (killed owner reclaimed, live owner and attached daemon never swept, straggler handles outlasted), `crates/ah-cli/tests/sandbox_backstore_lifecycle_windows.rs` (completed, killed and concurrent `ah sandbox` sessions), `crates/ah-fs-snapshots/tests/winfsp_host_backstore_lifecycle.rs` (private host leaves nothing behind).

---

## 11) Resource governance & quotas

- Place all sandbox processes in a dedicated **Job object** with limits for:
  - active process count
  - memory
  - CPU rate or weight
  - optional I/O rate control where supported
  - optional network rate control where supported

- The launcher/supervisor should surface live usage metrics to the UI and logs.

- Fork-bomb style behavior must be contained by the job’s active-process limits and deterministic kill-on-close behavior.

---

## 12) Policy, supervisor & audit

- The supervisor remains outside the sandbox and is responsible for:
  - interactive approval prompts
  - merged policy evaluation (org -> project -> user -> session)
  - LRU caches / TTLs to reduce prompt noise
  - append-only audit logs for decisions and significant actions

- Non-interactive sessions default to deny.

- The audit log should include session ID, AppContainer SID, process ID, executable, operation, normalized path or network tuple, decision, latency, and persistence scope.

---

## 13) CLI & configuration defaults (Windows)

- **Defaults:**
  - Mode = **Secure-Dynamic**
  - Debugging = **enabled** (same-session only)
  - Internet egress = **enabled** in the `local` profile (☐ the code still has it disabled)
  - Containers/VMs = **enabled**
  - Localhost strategy = **fail with error**
  - AppContainer mode = **standard AppContainer**

- **Representative toggles:**
  - `--sandbox-mode <interpose|appcontainer>` (default: interpose)
  - `--mode <dynamic|static>`
  - `--no-debug`
  - `--allow-network`
  - `--network-strategy <fail|rewire-port|rewire-loopback>`
  - `--listening-base-port <port>`
  - `--listening-port-count <n>`
  - `--listening-loopback <ip>`
  - `--rw <PATH>` for explicit persistent carve-outs
  - `--overlay <PATH>` for discardable writable overlays
  - `--blacklist <PATH>`
  - `--allow-containers <yes|no>`
  - `--allow-vms <yes|no>`
  - `--allow-hyperv <yes|no>`
  - `--appcontainer-mode <standard|strict>` (only relevant in AppContainer mode)

- Config files remain layered at user, project, and organization scope.

---

## 14) Acceptance criteria (Windows)

- Filesystem policy verified:
  - writes outside approved overlay/carve-out areas fail
  - sensitive paths are unreadable without approval
  - dynamic approvals block/unblock correctly
  - static mode honors blacklists and overlays
  - cache paths preserve host warm reads while discarding sandbox writes at teardown

- Process isolation verified:
  - host and other-session processes are hidden or inaccessible
  - same-session signals/debugging work when enabled
  - cross-session and host process manipulation fails even if direct `Nt*` APIs are used

- Networking isolation verified:
  - without the network, no egress/no inbound
  - `--allow-network` enables outbound only under policy
  - localhost strategies behave as configured and avoid port collisions

- Resource governance verified:
  - process, memory, and CPU limits are enforced
  - teardown kills the whole job tree

- CLI end-to-end verified:
  - launch, approve, deny, persist, attach, and teardown leave no residue (filters, profiles, mounts, handles, temp dirs)

---

## 15) Design & mechanics — architecture

### Components

- **CLI / launcher (Rust, user process):** parses config, creates session ID, prepares ConPTY or stdio plumbing, creates AppContainer profile, launches the sandboxed process, and talks to the supervisor.

- **AgentHarborFS server and WinFsp adapter:** provide overlay semantics, branch management, handle brokering, and path-policy enforcement — and, when the session's transport is WinFsp (the Windows default, see [§ 1.1](#11-two-orthogonal-axes-sandbox-mode-vs-filesystem-transport)), the data path itself. The per-file hidden fallback mount is an interpose-transport-only concern.

- **Windows interpose shim:** hooks filesystem, process, and optionally networking APIs in the sandboxed process tree.

- **Supervisor:** manages prompts, policy stores, audit logs, and session state.

- **Privileged Windows service (minimal):** installs/removes WFP rules, manages advanced loopback or mount plumbing, and optionally brokers advanced container/VM features.

### High-level flow

1. CLI resolves config (defaults + user/project/org policy) and determines workspace roots, overlay-backed cache roots, and optional persistent carve-outs.

2. CLI asks AgentHarborFS to create a session branch.

3. CLI creates a **unique AppContainer profile** for the session and derives the AppContainer SID.

4. CLI creates the Job object, session state objects (shared memory / named pipes / events), and ConPTY or stdio handles.

5. If needed, the privileged service installs per-session WFP rules and optional loopback alias/exemption configuration keyed to the AppContainer SID.

6. CLI launches the target process suspended with:
   - `SECURITY_CAPABILITIES`
   - the restricted token / low-integrity policy
   - shim injection configuration
   - environment variables for session state and localhost strategy

7. CLI assigns the process to the Job object, finalizes ACLs for process objects and session objects, then resumes execution.

8. The shim intercepts filesystem/process/network APIs and consults AgentHarborFS and the supervisor as needed.

9. On teardown, the launcher drains the Job object ([§ 4.3](#43-job-object-as-the-session-cohort-and-teardown-anchor)), stops the AgentHarborFS daemon and removes the session backstore ([§ 10.3](#103-session-backstore-lifecycle)), removes WFP rules, tears down loopback configuration, deletes the AppContainer profile, removes hidden mounts, and clears session state.

---

## 16) AgentHarborFS + AppContainer integration

- The Windows sandbox uses **AgentHarborFS for semantics** and **AppContainer for the security boundary**.

- Full-filesystem overlay means the shim must mediate all covered path operations for all relevant drive letters.

- AgentHarborFS returns real handles using `DuplicateHandle`:
  - upper handles for workspace/overlay-backed paths
  - host read-only handles for approved passthrough reads
  - host read-write handles only for explicit persistent carve-outs

- If forwarding is declined for a particular file (T8), the open fails closed (`ERROR_NOT_SUPPORTED` / `STATUS_NOT_SUPPORTED`, naming `interpose-max-copy-bytes`), as on Linux and macOS. There is no mount to fall back to. (Interpose transport only — see [§ 1.1](#11-two-orthogonal-axes-sandbox-mode-vs-filesystem-transport).)

- `GetFinalPathNameByHandleW` and related reporting APIs must map handles back to the **overlay path**, never the hidden mount or backstore path. "Related" is the full name surface, not just this one call: `NtQueryInformationFile` (`FileNameInformation` / `FileNormalizedNameInformation` / `FileAllInformation`), `GetFileInformationByHandleEx` (`FileNameInfo` / `FileNormalizedNameInfo`), `NtQueryObject` (`ObjectNameInformation`), `NtQueryVirtualMemory` (`MemoryMappedFilenameInformation`, under `GetMappedFileNameW`), and the current-directory reporters (`RtlGetCurrentDirectory_U` / `GetCurrentDirectoryW`). See § 5.11.

---

## 17) Dynamic read allow-list — implementation (Windows)

- The shim intercepts the path/metadata families described in `Windows-FS-Hooks.md`.

- For each request, the shim constructs a canonical path representation and sends `{session_id, pid, exe, cwd, op, path, flags}` to the AgentHarborFS/supervisor control plane.

- The calling thread waits synchronously.

- On approval:
  - AgentHarborFS decides whether the path is workspace, overlay-backed cache, passthrough, persistent carve-out, or blacklisted
  - AgentHarborFS/broker opens the correct object and duplicates the handle into the sandbox process
  - metadata and directory enumeration APIs are answered consistently with overlay state

- On denial:
  - return the Windows-native error for the API family (`ERROR_ACCESS_DENIED`, `STATUS_ACCESS_DENIED`, etc.)

- Prompt coalescing should occur at directory granularity when appropriate.

- Policy persistence takes effect immediately and without process restart.

---

## 18) Networking mechanics — WFP + rewrite library

- WFP is the enforcement backstop and audit surface.

- The rewrite library is the developer-illusion layer for localhost semantics.

- Behavior without the network:
  - no network capability in AppContainer
  - WFP denies outbound and inbound

- Allow-network behavior:
  - grant the minimal network capability needed
  - install WFP rules keyed to the AppContainer SID
  - optionally consult supervisor policy for outbound endpoints in future milestones

- Localhost strategies B and C use the hook library to rewrite APIs such as `bind`, `connect`, Winsock variants, and relevant extension APIs. WFP still verifies the rewritten tuple.

---

## 19) Port management

- The supervisor allocates a non-overlapping port window per session.

- For port-rewrite mode, the session maintains a protected map `{requested_port -> effective_port}`.

- Conflicts with host daemons and other sessions are prevented by allocation from a reserved high-port pool.

- Audit entries record both the requested tuple and the effective tuple.

---

## 20) Supervisor protocol (events relevant to Windows)

Transport may be a named pipe, AF_UNIX socket, or another authenticated local IPC mechanism. Messages are newline-delimited JSON.

Representative additions:

- `event.fs_request { id, session_id, pid, exe, cwd, op, path, flags }`
- `event.proc_request { id, session_id, pid, op, target_pid }`
- `event.net_request { id, session_id, pid, exe, op: "connect|bind|listen|accept", addr, port, is_loopback }`
- `cmd.approve { id, scope: "once|project|user|org", persist: bool }`
- `cmd.deny { id }`
- `event.audit { id, decision, scope, ts }`
- `event.net_rewrite { pid, from: {addr,port}, to: {addr,port} }`

Timeouts default to deny.

---

## 21) Logging & telemetry

- Structured logs (JSON) for the launcher, AgentHarborFS server, shim, WFP helper/service, and supervisor.

- Metrics:
  - approval latency and cache hit rate
  - job object CPU/memory/process counters
  - adapter operation counts (WinFsp transport; an interpose session has none). Implemented by `AGENTHARBORFS_WINFSP_OP_COUNTERS` in `crates/agentharborfs-winfsp-host/src/op_counters.rs`, which also reports per-callback latency so a workload figure can be decomposed into calls x cost
  - WFP decision counts
  - teardown cleanup success/failure counts

- Logs and metrics must be keyed by session ID and AppContainer SID for debugging and audits.

---

## 22) Test harness (mechanics-focused)

- **Bootstrap:** AppContainer profile lifecycle, restricted-token launch, Job-object kill-on-close, ConPTY plumbing.

- **Filesystem:** hook coverage, no real-syscall fallback, a declined forward failing closed (the `AgentHarborFS-Core-Testing.md` T8 case, interpose transport only), interpose zero-overhead (T4), ADS/share/delete semantics, path-leak prevention.

- **Dynamic policy:** block/unblock/deny, persistence precedence, prompt coalescing, non-interactive default-deny.

- **Process:** enumeration filtering, same-session debug only, host-process access denial, direct `NtOpenProcess` denial.

- **Network:** WFP enforcement, localhost fail mode, port rewrite mode, optional loopback alias mode, inbound default-deny.

- **Resources/teardown:** memory/CPU/process limits, orphan cleanup, AppContainer profile deletion, filter removal.

- **Advanced modes:** overlay-backed cache discard semantics, brokered package installs, containers/VMs enabled by default but still policy constrained.

- **Evidence a stopped test leaves:**
  - **A killed run leaves its output.** The e2e binaries run every `ah sandbox` invocation and host run through `crates/ah-cli/tests/common/bounded_command.rs`. Its per-run bound (600 s) is longer than the 360 s nextest gives a whole test in `sandbox_workspace_agentharborfs_windows`, so a slow test is killed by nextest before that bound stops it, and the capture a test writes after a run returns is never written. Each run therefore streams its stdout and stderr, as they arrive, to two live files. It names them on the test's stderr before the child starts. A completed run removes them; a run killed by nextest or by its own bound leaves them ("Live output" there).
  - **A capture's last shim line is not where a process stopped.** With no `AGENTHARBORFS_INTERPOSE_LOG_DIR`, the shim writes its per-hook log to each process's own stderr. A process that redirects its stderr (`cmd >/dev/null 2>&1`) logs nothing after the redirect, and neither do its children. The live output and `ah`'s `Command execution finished` line say whether a run finished; `AGENTHARBORFS_INTERPOSE_LOG_DIR` gives each process a log file of its own.
  - **Measured (2026-10-07/08).** `e2e_windows_sandbox_a_removed_workspace_object_stays_removed` and `…_a_name_taken_from_the_workspace_is_a_new_object` start about 300 processes each: every probe call is an MSYS fork plus an exec, in the host run and on both transports. On a loaded host, starting a process took 1–5 s, inside and outside the sandbox alike (an unsandboxed host run took about 150 s), and they ran out of nextest's budget. The only captures left were of completed runs whose last step redirected stderr, and they were read as a hang (agent-harbor-pm `issues/2026-10-08-a-bash-child-that-inherits-a-workspace-directory-handle-hangs-at-startup.md`).
  - **A test makes its single-operation probe calls in one process (2026-10-09).** `drive_alias_probe batch` runs `;`-separated calls in turn in one process and prints what each would print as its own invocation; the e2e helper `probe_batch_command` builds one. Only calls that keep nothing for a later call belong in a batch: the single-operation subcommands close every handle they open before they return, and the shim keeps no per-path state between calls (its per-process tables are the handles and find handles it serves, dropped at close, and caches of drive letters, volumes and its classification roots). What is about crossing a process boundary stays in its own process: the MSYS2 tools, and, in `…_a_removed_workspace_object_stays_removed`, the removals, which one process makes and the calls on the removed names, which another makes. Shimmed processes per sandboxed run (the host run runs the same script): 115 → 27 for `…_a_removed_workspace_object_stays_removed`, 108 → 17 for `…_a_name_taken_from_the_workspace_is_a_new_object` (counted from the shim's per-process logs); measured wall time on the host of 2026-10-09, three runs each, 90–102 s → 20–27 s and 75–94 s → 20–26 s. The listings in their MSYS2 parts are `$(ls -A <dir>)` unquoted, which the shell joins with spaces as `| tr '\n' ' '` did, without a process of its own.

---

## Implementation

- [`crates/ah-sandbox`](../../crates/ah-sandbox): Cross-platform path classification, policy builder, and provider traits.
- [`crates/ah-sandbox-windows`](../../crates/ah-sandbox-windows): Windows AppContainer, Job Object, security tokens, and Detours hooks.
- [`crates/agentharborfs-winfsp-host`](../../crates/agentharborfs-winfsp-host): WinFSP filesystem host implementation for Windows.
- [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs): CLI entry point for `ah sandbox` on Windows.

## Key Integration Tests

- [`crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs`](../../crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs): Exercises core Windows sandbox creation, process launching, and exit status propagation.
- [`crates/ah-sandbox-windows-e2e-tests/tests/token_tests.rs`](../../crates/ah-sandbox-windows-e2e-tests/tests/token_tests.rs): Verifies token restrictions and AppContainer security boundaries.
- [`crates/ah-sandbox-windows-e2e-tests/tests/resource_tests.rs`](../../crates/ah-sandbox-windows-e2e-tests/tests/resource_tests.rs): Verifies Job Object CPU, memory, and process count enforcement.
- [`crates/ah-sandbox-windows-e2e-tests/tests/network_tests.rs`](../../crates/ah-sandbox-windows-e2e-tests/tests/network_tests.rs): Verifies network egress blocking and localhost isolation on Windows.
- [`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`](../../crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs): Comprehensive E2E test exercising `ah sandbox` with WinFsp and Interpose.
