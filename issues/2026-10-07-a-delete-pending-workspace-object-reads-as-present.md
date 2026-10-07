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
