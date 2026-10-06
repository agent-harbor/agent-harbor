<!-- cspell:ignore movedel -->

# A delete-on-close set before a workspace handle is passed to another process is lost

|             |                                                                                                                                                    |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                               |
| Recorded    | 2026-10-06                                                                                                                                         |
| Observed in | agent-harbor @ 11907cb11 and a37b03691 (`agents`; shim and daemon unchanged between them), before and after the `DuplicateHandle` close-source fix |
| Area        | `agentharborfs-interpose-shim` (`windows/passed_handles.rs`, the announcement; the close hooks' deferred unlink)                                   |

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

Cause (from the code; inferred, not traced): the shim keeps a pending delete
in the owner's `HandleMap` (`FdState::pending_delete`) and completes it from
the close hook of the object's last handle **in that process**
(`deferred_unlink_via_daemon`). The announcement a passed handle carries
(`PassedHandle`: `fd_id`, path, kind, identity) has no pending-delete state,
so the receiver adopts the handle with none and its close removes nothing
from the overlay, while the kernel's delete-on-close removes only the
backstore copy. The "while held" row is a separate question — the overlay
reports a delete-pending file as present — not established here.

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
