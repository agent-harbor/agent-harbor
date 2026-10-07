# A rename that may not replace replaces an existing workspace object

|             |                                                                                                                                      |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| Status      | open                                                                                                                                 |
| Recorded    | 2026-10-07                                                                                                                           |
| Observed in | agent-harbor @ 918608689 (`agents`)                                                                                                  |
| Area        | `agentharborfs-interpose-shim` (`rename_via_daemon`, the `MoveFile*` hooks, the `FileRenameInformation` handlers); `Request::Rename` |

## Observed

A sandboxed process renames a workspace file onto the name of another
existing workspace file or directory with `MoveFileExW(<file>, <name>, 0)` —
no `MOVEFILE_REPLACE_EXISTING`:

| `MoveFileExW(<file>, <existing name>, 0)` | Host      | Interpose (map on) | WinFsp      |
| ----------------------------------------- | --------- | ------------------ | ----------- |
| onto a file (`DP_F_CANCELLED_MOVE_TO`)    | `ERR:183` | **`OK`**           | **`OK`**    |
| onto a file (`DP_F_ON_CLOSE_MOVE_TO`)     | `ERR:183` | **`OK`**           | **`OK`**    |
| onto a directory (`DP_D_*_MOVE_TO`)       | `ERR:183` | **`ERR:5`**        | **`ERR:5`** |

The file case replaces the existing file. The shim drops the flags:
`MoveFileExW`'s hook says `let _ = dwFlags; // … daemon's rename already
replaces`, `MoveFileW` (which never replaces) and `MoveFileWithProgressW`
route the same way (`rename_via_daemon`), and the `FileRenameInformation{,Ex}`
handlers of `SetFileInformationByHandle` / `NtSetInformationFile` do not read
`ReplaceIfExists` / `FILE_RENAME_REPLACE_IF_EXISTS`; `Request::Rename` carries
no such flag, and the daemon renames as POSIX `rename(2)` does, replacing.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the APIs answer
as they would outside. `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`
fails when the new name exists — `ERROR_ALREADY_EXISTS` (183) as measured on
the host — and `MoveFileW` never replaces
(<https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw>);
`FileRenameInformation` replaces only with `ReplaceIfExists`
(<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>),
`STATUS_OBJECT_NAME_COLLISION` otherwise.

## Evidence

`drive_alias_probe delete-pending DP <dir>`, key `<…>_MOVE_TO`, on the host
and under `ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and `agentharborfs-winfsp`, as
`e2e_windows_sandbox_a_delete_pending_workspace_object_reads_as_on_the_host`
runs it (that test leaves `MOVE_TO` out of its comparison for this reason).
The cause is read from the code, not traced.

## Suggested direction

Carry the caller's replace choice on `Request::Rename` (an appended field)
from every rename entry point, and have the daemon refuse an existing target
when it is not set (`EEXIST` → `ERROR_ALREADY_EXISTS` /
`STATUS_OBJECT_NAME_COLLISION`). Trade-off: every rename hook changes;
programs that call `MoveFileW` on an existing name and today silently
replace it start failing as they would on the host.

## Related

- `issues/2026-10-07-a-delete-pending-workspace-object-reads-as-present.md`,
  whose measurement found it (onto a delete-pending name the host answers
  `ERROR_ALREADY_EXISTS` without the flag and `ERROR_ACCESS_DENIED` with it).
