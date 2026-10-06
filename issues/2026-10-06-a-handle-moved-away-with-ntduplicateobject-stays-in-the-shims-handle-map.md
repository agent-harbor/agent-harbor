<!-- cspell:ignore ntmove -->

# A workspace handle moved to another process with `NtDuplicateObject` stays in the shim's handle map

|             |                                                                                          |
| ----------- | ---------------------------------------------------------------------------------------- |
| Status      | open                                                                                     |
| Recorded    | 2026-10-06                                                                               |
| Observed in | agent-harbor @ a37b03691 (`agents`), with the `DuplicateHandle` close-source fix applied |
| Area        | `agentharborfs-interpose-shim` (`windows/hooks.rs`; no `NtDuplicateObject` hook)         |

## Observed

A sandboxed process opens the workspace file `ntmove.txt`, moves the handle
into a suspended child with
`ntdll!NtDuplicateObject(…, DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE)` —
as a program that skips kernel32 does — and opens `C:\Windows\win.ini` until
an open lands on the freed value (the first did). Host, and both transports
(interpose with the map on, WinFsp):

| `win.ini` at the reused value                                                           | Host                        | Interpose                                      | WinFsp                              |
| --------------------------------------------------------------------------------------- | --------------------------- | ---------------------------------------------- | ----------------------------------- |
| `GetFileInformationByHandle`                                                            | `8411eda7:0004000000061f99` | **`8e1fb368:6000000003b907c1`** (`ntmove.txt`) | **`8e1fb368:6000000003b907e7`**     |
| `GetFinalPathNameByHandleW`                                                             | `\\?\C:\Windows\win.ini`    | **`\\?\D:\…\ws-interpose\ntmove.txt`**         | **`\\?\D:\…\ws-winfsp\ntmove.txt`** |
| `SetFileInformationByHandle(FileRenameInfo, <ws>\nt-moved-away.txt)` (read-only handle) | `ERR:5`                     | **`OK`**                                       | **`OK`**                            |
| afterwards: `ntmove.txt`, `nt-moved-away.txt`                                           | present, `ERR:2`            | present, **present**                           | present, **present**                |

The same move made with `kernel32!DuplicateHandle` (`MV` in the same runs)
leaves nothing behind since that fix.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 (the APIs answer as they would
outside) and § 5.8 "File identity": `DUPLICATE_CLOSE_SOURCE` closes the
source handle
(<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwduplicateobject>),
and the object an open later receives at that value is only what that open
opened — whichever API made the move.

## Evidence

`drive_alias_probe handoff-move MOVE <dir> C:\Windows\win.ini`, case `NT`
(keys `MOVE_NT_*`), on the host and under `ah sandbox --fs-snapshots
agentharborfs-interpose` (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and
`agentharborfs-winfsp`, on a fresh git workspace on `D:`.

Cause (from the code): the shim hooks `DuplicateHandle`, which keeps its
`HandleMap` in step with the kernel (mirroring a duplicate, announcing a
cross-process one, dropping a closed source), but not `NtDuplicateObject`,
which `DuplicateHandle` lowers to. A direct caller skips all of it: the
moved handle's entry stays at its value, and a duplicate made within the
process is not mirrored either (inferred, not measured).

## Suggested direction

Hook `NtDuplicateObject` and move the bookkeeping there
(`account_for_duplicate` and the cross-process announcement), keeping the
`DuplicateHandle` hook from doing it twice — `NtClose` and `CloseHandle`
already share their work this way. Trade-off: one more ntdll hook on a
frequently called function.

## Related

- `issues/2026-10-06-a-handle-moved-away-with-duplicate-close-source-stays-in-the-shims-handle-map.md` — the `DuplicateHandle` half.
