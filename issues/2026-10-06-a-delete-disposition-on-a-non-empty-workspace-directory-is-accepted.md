# A delete disposition on a non-empty workspace directory is accepted: the caller is told the directory will go, and it stays

|             |                                                                                                  |
| ----------- | ------------------------------------------------------------------------------------------------ |
| Status      | in-progress (fixed by the next commit on `agents`)                                               |
| Recorded    | 2026-10-06                                                                                       |
| Observed in | agent-harbor @ b079d924c (`agents`), and with the `FsCore::rmdir` emptiness fix (Related) on top |
| Area        | `agentharborfs-interpose-shim` (`NtSetInformationFile`, `FileDispositionInformation{,Ex}` arm)   |

## Observed

A program that removes a directory through its handle — opens it for
`DELETE`, sets `FileDispositionInfo` (`DeleteFile = TRUE`) and closes it, as
the MSYS2/Cygwin runtime's `rmdir` and `rm -r` do — is told the delete is
pending even when the directory is not empty. The host refuses the
disposition with `ERROR_DIR_NOT_EMPTY` (145) at that call.

`drive_alias_probe rmdir-disposition` on a workspace directory `rd\full`
holding `a.txt` (lower layer only), interpose (§ 5.8 map on) and WinFsp alike:

| Build                               | Host `SET` | Sandbox `SET` | Directory after the close    |
| ----------------------------------- | ---------- | ------------- | ---------------------------- |
| b079d924c                           | `ERR:145`  | `OK`          | gone (`ERR:2`), tree with it |
| b079d924c + the `FsCore::rmdir` fix | `ERR:145`  | `OK`          | still there (`OK:0x10`)      |

With the fix the branch keeps the directory — the deferred delete at the last
close (`deferred_unlink_via_daemon` → daemon `Remove` → `FsCore::rmdir`) is
now refused `DirectoryNotEmpty` — but that refusal is only logged, because a
close cannot fail, so the caller never learns the delete did not happen.

Cause (from the code, not instrumented): the
`FILE_DISPOSITION_INFORMATION{,_EX}` arm of the shim's `NtSetInformationFile`
hook marks the handle `pending_delete` and passes the call to the kernel on
the object behind the handle. For a directory only the lower layer has, that
object is not the merged directory the program sees, and the kernel accepts
the disposition; nothing asks whether the directory is empty in the branch.

### Confirmed on `agents` @ ec3e088bb, every handle-based API (2026-10-06)

`e2e_windows_sandbox_a_workspace_directory_is_removed_only_when_empty`,
extended with one row per API (`drive_alias_probe rmdir-disposition <key>
<path> info|info-ex|nt|nt-ex|on-close`), on the non-empty lower-only `full`
and on `hd\<api>`, a lower-only directory whose one file is deleted first.
Both transports (`interpose/net-on` and `winfsp`; in both the sandboxed
process's workspace handles are the interpose shim's) answered alike:

| Row                                                  | Host             | Sandbox (both)              |
| ---------------------------------------------------- | ---------------- | --------------------------- |
| `SetFileInformationByHandle(FileDispositionInfo)`    | `ERR:145`        | `OK`                        |
| `SetFileInformationByHandle(FileDispositionInfoEx)`  | `ERR:145`        | `OK`                        |
| `NtSetInformationFile(FileDispositionInformation)`   | `ERR:0xc0000101` | `OK`                        |
| `NtSetInformationFile(FileDispositionInformationEx)` | `ERR:0xc0000101` | `OK`                        |
| `full` after each of the four, and after `on-close`  | `OK:0x10`        | `OK:0x10`                   |
| `FILE_DELETE_ON_CLOSE` open of `full`                | `OK`             | `OK`                        |
| `hd\<api>` emptied, set by each of the four          | `OK`, then gone  | `OK`, then gone             |
| `FILE_DELETE_ON_CLOSE` open of emptied `hd\on-close` | `OK`, then gone  | `OK`, **stays** (`OK:0x10`) |

12 violations, 6 per transport (capture
`run-3271018/…-interpose-net-on-…log`, `…-winfsp-…log`). On NTFS a
`FILE_DELETE_ON_CLOSE` open of a non-empty directory succeeds and the
directory silently survives the close; an empty one goes. The last row is a
second gap: the daemon opens the workspace object for the shim and its open
carries no delete-on-close, so the shim never removes the object at the close
(files too: `CreateFileW(FILE_FLAG_DELETE_ON_CLOSE)` of a workspace file
removes nothing from the session).

MSYS2 (Git for Windows' `usr\bin`) run by a shell script in a
session on each transport, on a lower-only tree: `rmdir full` (non-empty,
lower-only) exits 0 and `full` keeps `a.txt,sub`, where the host's `rmdir`
exits 1 (`Directory not empty`). `rmdir` of an emptied lower directory and
`rm -r` of a lower tree exit 0 on both, as on the host; the names leave their
parent's listing, but stay reachable by name to MSYS2 (`[ -e two ]`,
`ls -la two` succeed) — a separate defect, added to
`issues/2026-10-06-opening-a-removed-workspace-directory-brings-it-back.md`.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: operations "succeed with the semantics
they have outside the sandbox", and the APIs that report on them answer as
they would there. Setting a delete disposition on a non-empty directory fails
`STATUS_DIRECTORY_NOT_EMPTY` (`ERROR_DIR_NOT_EMPTY`) on NTFS at the
`NtSetInformationFile` call
(<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>;
<https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_disposition_info>).

## Evidence

- `e2e_windows_sandbox_a_workspace_directory_is_removed_only_when_empty`
  (`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`): cell
  `RMD_FULL_SET` (host `ERR:145`, sandbox `OK` on both transports); the test
  holds `RMD_FULL_AFTER` to the host's answer and skips `RMD_FULL_SET`,
  naming this issue.
- A one-off `ah sandbox --fs-snapshots agentharborfs-interpose` run of
  `drive_alias_probe rmdir-disposition RMD <ws>\rd\full` with the fix:
  `RMD_SET=OK`, `RMD_AFTER=OK:0x10`.

## Suggested direction

When a delete disposition is set on a handle whose object is a directory, ask
the branch whether the directory is empty in its merged view (a daemon
directory read, or a dedicated "may this be removed" request answered by the
same `FsCore` check `rmdir` uses) and fail the call
`STATUS_DIRECTORY_NOT_EMPTY` without marking the handle, as NTFS does. A
dedicated request avoids listing a large directory to learn that it has one
entry.

## Related

- `issues/2026-10-06-removing-a-workspace-directory-does-not-check-that-it-is-empty.md`
  (the branch-side rule this relies on).
