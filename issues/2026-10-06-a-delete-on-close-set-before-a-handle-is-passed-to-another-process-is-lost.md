<!-- cspell:ignore movedel ntmovedel -->

# A delete-on-close set before a workspace handle is passed to another process is lost

|             |                                                                                                                                                                                                                 |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                                                                            |
| Recorded    | 2026-10-06                                                                                                                                                                                                      |
| Observed in | agent-harbor @ 11907cb11 and a37b03691 (`agents`; shim and daemon unchanged between them), before and after the `DuplicateHandle` close-source fix; every way of passing a handle measured on a755c24c4 (below) |
| Area        | `agentharborfs-interpose-shim` (`windows/passed_handles.rs`, the announcement; the close hooks' deferred unlink)                                                                                                |

## Observed

A sandboxed process opens the workspace file `movedel.txt` for `DELETE`,
marks it delete-on-close (`SetFileInformationByHandle(FileDispositionInfo,
TRUE)` → `OK`), moves the handle into a suspended child with
`DuplicateHandle(DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE)`, and checks
the name while the child holds the handle and after the child has exited
(closing it):

| `GetFileAttributesW(movedel.txt)` | Host                     | Interpose (map on) | WinFsp      |
| --------------------------------- | ------------------------ | ------------------ | ----------- |
| while the child holds the handle  | `ERR:5` (delete pending) | **present**        | **present** |
| after the child has closed it     | `ERR:2` (deleted)        | **present**        | **present** |

The file survives the close of its last handle.

### Every way of passing a handle, files and directories (a755c24c4)

Measured on a755c24c4 (the latest `origin/agents`, after the
`NtDuplicateObject` fix) with `drive_alias_probe handoff-delete`: a seeded
workspace file (`F`) and an empty seeded workspace directory (`D`), marked for
deletion with a disposition (`DISP`: `SetFileInformationByHandle(FileDispositionInfo,
TRUE)`) or opened `FILE_FLAG_DELETE_ON_CLOSE` (`DOC`), passed to a child
created suspended each way below. `HELD` is the name while only one side
holds the object (the child, suspended; for `OWNER_LAST` and `CANCEL` the
owner, after the child closed), `AFTER` once every handle is closed. Every
open, disposition, duplication and child exit answered `OK` on all three
runs. The interpose transport (map on) and WinFsp answered identically.

| Way (`<how>`)   | How the handle is passed, and who closes last                                         | Host `HELD` / `AFTER`             | Session `HELD` / `AFTER`                              |
| --------------- | ------------------------------------------------------------------------------------- | --------------------------------- | ----------------------------------------------------- |
| `INHERIT`       | opened inheritable; the owner closes, the child closes the inherited handle           | DISP `5` / `2`; DOC present / `2` | DISP present / **present**; DOC **`2`** / `2`         |
| `INHERIT_EXIT`  | as `INHERIT`, but the child exits without closing it                                  | DISP `5` / `2`; DOC present / `2` | DISP present / **present**; DOC **`2`** / `2`         |
| `DUP`           | `DuplicateHandle` into the child; the owner closes its own, then the child            | DISP `5` / `2`; DOC present / `2` | DISP present / **present**; DOC **`2`** / `2`         |
| `DUP_MOVE`      | `DuplicateHandle(DUPLICATE_CLOSE_SOURCE)`; the child closes it                        | DISP `5` / `2`; DOC present / `2` | DISP present / **present**; DOC present / **present** |
| `DUP_MOVE_EXIT` | as `DUP_MOVE`, but the child exits without closing it                                 | DISP `5` / `2`; DOC present / `2` | DISP present / **present**; DOC present / **present** |
| `NT_DUP`        | `NtDuplicateObject` into the child; the owner closes its own, then the child          | DISP `5` / `2`; DOC present / `2` | DISP present / **present**; DOC **`2`** / `2`         |
| `NT_MOVE`       | `NtDuplicateObject(DUPLICATE_CLOSE_SOURCE)`; the child closes it                      | DISP `5` / `2`; DOC present / `2` | DISP present / **present**; DOC present / **present** |
| `OWNER_LAST`    | `DuplicateHandle`; the child closes first, the owner's handle is the last             | DISP `5` / `2`; DOC present / `2` | DISP present / `2`; DOC present / `2`                 |
| `CANCEL` (DISP) | `DuplicateHandle`; the child cancels (`DeleteFile = FALSE`), closes, the owner closes | present / present                 | present / **`2`** (deleted)                           |

(`5` = `ERROR_ACCESS_DENIED`, delete pending; `2` = `ERROR_FILE_NOT_FOUND`.)
Files and directories answer alike. Besides the case first observed, so:

- **The object survives whenever the receiver holds its last handle** (every
  `DISP` way but `OWNER_LAST`; the moves for `DOC`), whatever the API and
  whether the receiver closes the handle or exits holding it.
- **A `FILE_FLAG_DELETE_ON_CLOSE` object goes at the owner's close** while
  the receiver still holds it (`DOC` `INHERIT`, `INHERIT_EXIT`, `DUP`,
  `NT_DUP`: `HELD` `ERR:2`, host present).
- **A cancel in the receiver does not reach the owner**, whose last close
  deletes the object (`CANCEL`).
- The `DISP` `HELD` reads are a separate gap: the session reports a
  delete-pending object as present even when the process that set the
  disposition holds the only handle (`OWNER_LAST`) —
  `issues/2026-10-07-a-delete-pending-workspace-object-reads-as-present.md`.

46 violations per transport of
`e2e_windows_sandbox_a_delete_pending_on_a_passed_handle_completes_at_its_last_close`
(16 of them the delete-pending reads), and `MOVE_MD_AFTER` /
`MOVE_NTMD_AFTER` of
`e2e_windows_sandbox_a_handle_given_up_leaves_nothing_at_its_value` (present,
host `ERR:2`), on both transports.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 (the APIs answer as they would
outside) and § 5.8: a duplicated workspace handle "completes a
delete-on-close, as the source's does". A file marked delete-on-close is
deleted when its last handle is closed, whichever process holds it then
(<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_disposition_info>).

## Evidence

`drive_alias_probe handoff-move MOVE <dir> C:\Windows\win.ini`, case `MD`
(keys `MOVE_MD_SET`, `MOVE_MD_HELD`, `MOVE_MD_AFTER`), on the host and under
`ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and `agentharborfs-winfsp`, on a fresh
git workspace on `D:`.

The matrix: `drive_alias_probe handoff-delete HD <dir>` (child half
`hold-handle`), compared with a host run by
`e2e_windows_sandbox_a_delete_pending_on_a_passed_handle_completes_at_its_last_close`.

Cause (from the code; inferred, not traced): the shim keeps a pending delete
in the owner's `HandleMap` (`FdState::pending_delete`) and completes it from
the close hook of the object's last handle **in that process**
(`deferred_unlink_via_daemon`). The announcement a passed handle carries
(`PassedHandle`: `fd_id`, path, kind, identity) has no pending-delete state,
so the receiver adopts the handle with none and its close removes nothing
from the overlay, while the kernel's delete-on-close removes only the
backstore copy. A `DOC` open is marked in the owner's map when it is opened,
so the owner's last close removes it while the receiver holds it; for `DISP`
the owner's close sends the same removal, which leaves the object in place
(the `DISP` `DUP` and `INHERIT` rows; presumably the backstore copy, still
open and delete-pending, cannot be removed then — not traced). A cancel is
recorded in the receiver's map only. The "while held" row is a separate
question — the overlay reports a delete-pending file as present — recorded in
`issues/2026-10-07-a-delete-pending-workspace-object-reads-as-present.md`.

## Suggested direction

Carry the pending-delete state in the announcement (appended to
`PassedHandleIdentity` / `CrossProcMeta`, as 435b25d27 appended the
identity), adopt it into the receiver's `FdState`, and make the owner's
close of its last handle not complete a delete another process's handle
still holds open. Trade-off: two processes then share one delete decision
through the daemon; a cancel (`DeleteFile = FALSE`) in one must reach the
other.

## Related

- `issues/2026-10-06-a-handle-moved-away-with-duplicate-close-source-stays-in-the-shims-handle-map.md`, whose measurement found it.
- 435b25d27 (passed handles report their owner's identity).
