<!-- cspell:ignore ntmove ntmovedel ntcopy -->

# A workspace handle moved to another process with `NtDuplicateObject` stays in the shim's handle map

|             |                                                                                                          |
| ----------- | -------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                     |
| Recorded    | 2026-10-06                                                                                               |
| Observed in | agent-harbor @ a37b03691 (`agents`) with the `DuplicateHandle` close-source fix applied, and @ 9d939c3f7 |
| Area        | `agentharborfs-interpose-shim` (`windows/hooks.rs`; no `NtDuplicateObject` hook)                         |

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

Re-measured on 9d939c3f7 (`agents`, 2026-10-07), with the probe extended by
an `NtDuplicateObject` variant of each `DuplicateHandle` case — `NT` (moved
into a suspended child), `NTMD` (moved with a delete pending), `NTSM` (moved
within the process) and `NTCP` (copied within the process, no
`DUPLICATE_CLOSE_SOURCE`, the first handle then closed) — and
`e2e_windows_sandbox_a_handle_given_up_leaves_nothing_at_its_value` extended
to check them as it checks their `DuplicateHandle` twins: **24 violations,
12 per transport**, none in a `DuplicateHandle` case.

| Case, interpose (map on)                                              | Owner / expected               | Sandbox                                                     |
| --------------------------------------------------------------------- | ------------------------------ | ----------------------------------------------------------- |
| `NT`: the child's `GetFileInformationByHandle` of the moved handle    | `8e1fb368:6000000003b966e5`    | **`8e1fb368:6000000005b966f3`** (the backstore copy's)      |
| `NT`: `win.ini` at the freed value                                    | `8411eda7:0004000000061f99`    | **`8e1fb368:6000000003b966e5`** (`ntmove.txt`)              |
| `NT`: its final path                                                  | `\\?\C:\Windows\win.ini`       | **`\\?\D:\…\ntmove.txt`**                                   |
| `NT`: rename through it; afterwards `ntmove.txt`, `nt-moved-away.txt` | host `ERR:5`; present, `ERR:2` | **`OK`**; present, **present**                              |
| `NTCP`: the copy's identity after the first handle is closed          | `8e1fb368:600000000ab966e5`    | **`8e1fb368:600000000eb966f3`** (the backstore copy's)      |
| `NTSM`: the moved handle's identity (`VALUES=544->544`)               | `8e1fb368:6000000008b966e5`    | `8e1fb368:6000000008b966e5`                                 |
| `NTMD`: the move; `ntmovedel.txt` while the child holds it, after     | `OK`; not compared             | `OK`; present, present (as `MD`, the delete-on-close issue) |

The `ID128` and `INTERNAL` classes differ the same way, and WinFsp the same
(e.g. `NT` child `…6000000005b96701` against owner `…6000000003b966f6`;
`NTCP` copy `…600000000eb96701` against `…600000000ab966f6`). So a duplicate
made within the process is not mirrored either (measured now: `NTCP`), and a
handle moved into another process is not announced, so the child reads the
backstore copy's identity; the `NTSM` move passes only because the kernel
gave the duplicate the source's own value back. `kernelbase!DuplicateHandle`
is a wrapper over `ntdll!NtDuplicateObject` (disassembled on Windows 11
26200: it maps the `STD_*_HANDLE` pseudo-handles to the process parameters'
standard handles and calls `KERNELBASE!_imp_NtDuplicateObject`, its only
call), so a hook on `NtDuplicateObject` sees both routes.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 (the APIs answer as they would
outside) and § 5.8 "File identity": `DUPLICATE_CLOSE_SOURCE` closes the
source handle
(<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwduplicateobject>),
and the object an open later receives at that value is only what that open
opened — whichever API made the move.

## Evidence

`drive_alias_probe handoff-move MOVE <dir> C:\Windows\win.ini`, cases `NT`,
`NTMD`, `NTSM` and `NTCP` (keys `MOVE_NT_*`, `MOVE_NTMD_*`, `MOVE_NTSM_*`,
`MOVE_NTCP_*`), on the host and under `ah sandbox --fs-snapshots
agentharborfs-interpose` (`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and
`agentharborfs-winfsp`, on a fresh git workspace on `D:`.

Cause (from the code): the shim hooks `DuplicateHandle`, which keeps its
`HandleMap` in step with the kernel (mirroring a duplicate, announcing a
cross-process one, dropping a closed source), but not `NtDuplicateObject`,
which `DuplicateHandle` lowers to. A direct caller skips all of it: the
moved handle's entry stays at its value, a duplicate made within the
process is not mirrored either (measured on 9d939c3f7, `NTCP`), and a
duplicate made into another process is not announced (`NT`'s child).

## Suggested direction

Hook `NtDuplicateObject` and move the bookkeeping there
(`account_for_duplicate` and the cross-process announcement), keeping the
`DuplicateHandle` hook from doing it twice — `NtClose` and `CloseHandle`
already share their work this way. Trade-off: one more ntdll hook on a
frequently called function.

## Related

- `issues/2026-10-06-a-handle-moved-away-with-duplicate-close-source-stays-in-the-shims-handle-map.md` — the `DuplicateHandle` half.
