<!-- cspell:ignore movedel -->

# A workspace object with a delete pending reads as present

|             |                                                                                                                                |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------ |
| Status      | open                                                                                                                           |
| Recorded    | 2026-10-07                                                                                                                     |
| Observed in | agent-harbor @ a755c24c4 (`agents`)                                                                                            |
| Area        | `agentharborfs-interpose-shim` (the disposition hooks keep the delete in the process's `HandleMap`); the daemon's path queries |

## Observed

A sandboxed process sets a delete disposition on a workspace file or
directory (`SetFileInformationByHandle(FileDispositionInfo, TRUE)` → `OK`) and
keeps the handle open. Asked by name while it is open, the object is there:

| `GetFileAttributesW(<name>)` while the handle is open | Host                     | Interpose (map on) | WinFsp      |
| ----------------------------------------------------- | ------------------------ | ------------------ | ----------- |
| file `hd-f-disp-owner_last.txt`, the owner's handle   | `ERR:5` (delete pending) | **present**        | **present** |
| directory `hd-d-disp-owner_last`, the owner's handle  | `ERR:5`                  | **present**        | **present** |
| file `movedel.txt`, moved into a child that holds it  | `ERR:5`                  | **present**        | **present** |

The same holds for every way of passing the handle to another process
(`issues/2026-10-06-a-delete-on-close-set-before-a-handle-is-passed-to-another-process-is-lost.md`,
the `DISP` `HELD` column).

### Every by-name call, files and directories, in and across processes (2026-10-07)

`drive_alias_probe delete-pending DP <dir>` (`crates/ah-cli/src/bin/drive_alias_probe.rs`)
puts a delete on a workspace file `dp-f-<how>.txt` and an empty workspace
directory `dp-d-<how>` and makes every path-based call on the name while a
handle holds the object, then reports which names are left once every handle
is closed. `<how>`: `SELF` (a disposition set and held by the reading
process), `OTHER` (held by this process, read by a child given nothing),
`PASSED` (the handle duplicated into a suspended child and the owner's
closed, read by the owner), `PASSED_OTHER` (the same, read by a third
process), `CANCELLED` (a disposition set and cancelled), `ON_CLOSE` (a
`FILE_FLAG_DELETE_ON_CLOSE` open), `ON_CLOSE_OTHER_OPEN` / `DISP_OTHER_OPEN`
(another, ordinary open made first; the marking open closed; read while the
ordinary one holds it). Run on the host and under `ah sandbox --fs-snapshots
agentharborfs-interpose` (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and
`agentharborfs-winfsp` on 918608689 (latest `origin/agents`), on identical
objects.

The two transports answered alike, and `SELF`, `OTHER`, `PASSED` and
`PASSED_OTHER` alike on each side, so one table holds those four (a Win32
failure is `ERR:<code>`, an NT one `ERR:<NTSTATUS>`):

| Call (on the delete-pending name)                         | File: host       | File: sandbox        | Directory: host  | Directory: sandbox   |
| --------------------------------------------------------- | ---------------- | -------------------- | ---------------- | -------------------- |
| `GetFileAttributesW` (`ATTRS`)                            | `ERR:5`          | **`OK`**             | `ERR:5`          | **`OK`**             |
| `GetFileAttributesExW` (`ATTRS_EX`)                       | `ERR:5`          | **`OK`**             | `ERR:5`          | **`OK`**             |
| `NtQueryAttributesFile` (`NT_ATTRS`)                      | `ERR:0xc0000056` | **`OK`**             | `ERR:0xc0000056` | **`OK`**             |
| `CreateFileW` `OPEN_EXISTING` (`OPEN`)                    | `ERR:5`          | `ERR:5`              | `ERR:5`          | **`ERR:1117`**       |
| `NtOpenFile` (`NT_OPEN`)                                  | `ERR:0xc0000056` | **`ERR:0xc0000022`** | `ERR:0xc0000056` | **`ERR:0xc00000e5`** |
| `CreateFileW` `OPEN_ALWAYS` (`OPEN_ALWAYS`)               | `ERR:5`          | `ERR:5`              | `ERR:5`          | **`ERR:1117`**       |
| `FindFirstFileW(<name>)` (`FIND`)                         | `OK`             | `OK`                 | `OK`             | `OK`                 |
| listed by `FindFirstFileW` / `FileIdBothDirectoryInfo`    | yes / yes        | yes / yes            | yes / yes        | yes / yes            |
| `CreateFileW` `CREATE_NEW` / `CreateDirectoryW`           | `ERR:5`          | **`ERR:80`**         | `ERR:5`          | **`ERR:183`**        |
| `MoveFileExW(spare, <name>, 0)` (`MOVE_TO`)               | `ERR:183`        | **`OK`** (replaced)  | `ERR:183`        | **`ERR:5`**          |
| `MoveFileExW(…, MOVEFILE_REPLACE_EXISTING)`               | `ERR:5`          | **`OK`** (replaced)  | `ERR:5`          | `ERR:5`              |
| `MoveFileExW(<name>, <name>.moved-from, 0)` (`MOVE_FROM`) | `ERR:5`          | **`OK`**             | `ERR:5`          | **`OK`**             |
| `DeleteFileW` / `RemoveDirectoryW` (`REMOVE`)             | `ERR:5`          | **`ERR:1117`**       | `ERR:5`          | **`ERR:1117`**       |
| `FileRenameInfo` through the holding handle (`SELF` only) | `ERR:5`          | **`OK`**             | `ERR:5`          | **`OK`**             |
| `FindFirstFileW(<name>\*)` (`IN_LIST`)                    | —                | —                    | `ERR:5`          | **`OK`**             |
| `GetFileAttributesW(<name>\x.txt)` (`IN_ATTRS`)           | —                | —                    | `ERR:5`          | **`ERR:2`**          |
| `CreateFileW(<name>\x.txt, CREATE_NEW)` (`IN_CREATE`)     | —                | —                    | `ERR:5`          | **`ERR:1117`**       |
| the name once every handle is closed (`AFTER`)            | `ERR:2`          | `ERR:2`¹             | `ERR:2`          | `ERR:2`¹             |

¹ For `SELF` the sandbox left the name present, after the renames above had
succeeded (for the file, the replacing rename had put the spare file there;
the rename through the handle had moved the object itself away, and the
renamed object was deleted at the close).

The host is NTFS's answer as `FILE_DISPOSITION_INFORMATION` describes it: the
name stays listed, and everything that opens the object, or a name inside a
delete-pending directory, fails `STATUS_DELETE_PENDING`
(`ERROR_ACCESS_DENIED` from Win32) — in the process that set the disposition
and in every other — including a rename through the very handle that holds
the delete; a rename that may not replace fails `ERROR_ALREADY_EXISTS` first.
A cancelled disposition and a `FILE_FLAG_DELETE_ON_CLOSE` open alone are
ordinary objects on the host; the sandbox agreed for both, except `MOVE_TO`
(see below).

144 of the 290 results differ per transport (the
`e2e_windows_sandbox_a_delete_pending_workspace_object_reads_as_on_the_host`
comparison, added with this measurement; it fails until the fix), and the 16 `HD_*_DISP_*_HELD` reads of
`handoff-delete` and `MOVE_MD_HELD` / `MOVE_NTMD_HELD` of `handoff-move` above.

Two divergences in the table are other gaps, recorded on their own:

- `ON_CLOSE_OTHER_OPEN` / `DISP_OTHER_OPEN`: when another open holds the
  object, the session completes the delete at the marking open's last close
  instead of keeping the name delete-pending until the other open closes —
  `issues/2026-10-07-a-delete-marked-through-one-open-completes-while-another-open-holds-the-object.md`.
- `MOVE_TO` on an ordinary file (`CANCELLED`, `ON_CLOSE`: host `ERR:183`,
  sandbox `OK`) — a rename without `MOVEFILE_REPLACE_EXISTING` replaces —
  `issues/2026-10-07-a-rename-that-may-not-replace-replaces-an-existing-workspace-object.md`.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the APIs answer
as they would outside. On NTFS a file whose delete disposition is set stays
in its directory until its last handle is closed, and an open of it fails
with `STATUS_DELETE_PENDING` (`ERROR_ACCESS_DENIED` from Win32)
(<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>;
measured on the host above).

## Evidence

`drive_alias_probe handoff-delete HD <dir>`, case `OWNER_LAST` (keys
`HD_F_DISP_OWNER_LAST_HELD`, `HD_D_DISP_OWNER_LAST_HELD`: a child was given a
duplicate and closed it, so only the owner's handle is open), and
`drive_alias_probe handoff-move MOVE <dir> C:\Windows\win.ini`, key
`MOVE_MD_HELD`; on the host and under `ah sandbox --fs-snapshots
agentharborfs-interpose` (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and
`agentharborfs-winfsp`, by
`e2e_windows_sandbox_a_delete_pending_on_a_passed_handle_completes_at_its_last_close`
and `e2e_windows_sandbox_a_handle_given_up_leaves_nothing_at_its_value`, which
leave these reads out of their comparison.

Cause (from the code; inferred, not traced): the disposition is set on the
handle's backstore copy and recorded in the shim's map (or, once the handle
was passed on, the daemon's shared open); a query by name is answered from
the overlay's metadata, which knows nothing of it.

## Suggested direction

Tell the daemon of every delete disposition set on a workspace handle (as a
passed handle's shared open already does), and have the overlay answer an
open or query of a delete-pending path `STATUS_DELETE_PENDING`. Trade-off: one
more daemon round trip per delete (MSYS2 `rm` and `git` delete through
dispositions), and the pending state must be dropped when the deleting
process dies without closing.

## Related

- `issues/2026-10-06-a-delete-on-close-set-before-a-handle-is-passed-to-another-process-is-lost.md`,
  whose measurement found it.
