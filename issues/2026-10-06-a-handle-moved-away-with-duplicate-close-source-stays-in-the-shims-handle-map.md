# A workspace handle moved to another process with `DUPLICATE_CLOSE_SOURCE` stays in the source process's handle map

|             |                                                                                                                                                       |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | in-progress (`fix/closesrc`, landing on `agents`)                                                                                                     |
| Recorded    | 2026-10-06                                                                                                                                            |
| Observed in | agent-harbor @ ec3e088bb (`agents`); confirmed on a37b03691 (the shim and daemon are unchanged since 11907cb11); the hook's shape predates 435b25d27 |
| Area        | `agentharborfs-interpose-shim` (`windows/hooks.rs`, the `DuplicateHandle` hook; `windows/handle_map.rs`, `HandleMap::register`)                      |

## Observed

A sandboxed process opens the workspace file `one.txt` (handle value 480),
moves the handle into a suspended child with
`DuplicateHandle(…, DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE)`, then
opens `C:\Windows\win.ini` — outside the workspace, on another volume —
until an open returns the freed value (the first one did). That handle
reports the workspace file's identity:

| `win.ini` at the reused value    | Host                                                | Interpose (map on)                                      | WinFsp                                                  |
| -------------------------------- | --------------------------------------------------- | ------------------------------------------------------- | ------------------------------------------------------- |
| `GetFileInformationByHandle`     | `8411eda7:0004000000061f99`                         | **`8e1fb368:6000000002b8a306`**                         | **`8e1fb368:6000000002b8a3ec`**                         |
| `FileIdInfo` (serial:128-bit id) | `ca8411fe8411eda7:00000000000000000004000000061f99` | **`ca8411fe8411eda7:00000000000000006000000002b8a306`** | **`ca8411fe8411eda7:00000000000000006000000002b8a3ec`** |

`8e1fb368:6000000002b8a306` is `one.txt` (the workspace volume and file);
`win.ini` opened at any other value in the same runs reports its own
identity, `8411eda7:0004000000061f99`. The 128-bit answer mixes the two:
`win.ini`'s volume serial with `one.txt`'s index.

Moving a handle within one process with `DUPLICATE_CLOSE_SOURCE` returned the
same value (`480->480`), so that case left nothing stale here.

### Not only identity: operations through the reused value are misrouted (2026-10-06, a37b03691)

`drive_alias_probe handoff-move` (below) repeats the move and then uses the
handle at the reused value. Every file in the workspace holds its own name.
Host, and both transports (interpose with the map on, WinFsp):

| Case / result                                                                                                        | Host                       | Interpose                                                   | WinFsp                                                   |
| -------------------------------------------------------------------------------------------------------------------- | -------------------------- | ----------------------------------------------------------- | -------------------------------------------------------- |
| `MV` `win.ini` at the value moved away: `GetFinalPathNameByHandleW`                                                   | `\\?\C:\Windows\win.ini`   | **`\\?\D:\…\ws-interpose\move.txt`**                        | **`\\?\D:\…\ws-winfsp\move.txt`**                        |
| `MV` `SetFileInformationByHandle(FileRenameInfo, <ws>\moved-away.txt)` on it (opened for read only)                  | `ERR:5`                    | **`OK`** — sent to the daemon as a rename of `move.txt`     | **`OK`**                                                 |
| `MV` afterwards: `move.txt`, `moved-away.txt`                                                                         | present, `ERR:2`           | present, **present**                                        | present, **present**                                     |
| `RU` `reuse1.txt` duplicated within the process, its first handle closed, `reuse2.txt` opened at the value and renamed to `reuse-renamed.txt`: what `reuse-renamed.txt` holds | `reuse2.txt`               | **`reuse1.txt`**                                            | **`reuse1.txt`**                                         |

So a rename through an unrelated handle renamed a workspace file, and the
`RU` case misroutes with no `DUPLICATE_CLOSE_SOURCE` at all: `HandleMap::register`
keyed a file's state by its handle value (`synthesize_file_fd_id(handle)`),
a key the state outlives while a duplicate holds it, so the next workspace
open at that value joined the duplicate's state and took its path. (`move.txt`
and `reuse1.txt` are still listed after the daemon renamed them: the copied-up
source comes back from the lower layer — the same family as
`issues/2026-10-06-the-branch-explicit-entry-points-cannot-delete-a-host-only-file-or-directory.md`.)

A delete is misrouted too. `MD`: `movedel.txt` opened for `DELETE`, marked
delete-on-close, moved into a suspended child; closing `win.ini` at the
reused value sends the moved handle's deferred unlink (shim log,
`AGENTHARBORFS_INTERPOSE_LOG=1`):

```
hook=CloseHandle raw=- resolved=D:\ah-temp\closesrc-meas\ws-interpose\movedel.txt req=FileDispositionInfo[deferred-unlink] outcome=error:1117
```

It failed here only because the child still held the file open; closed
after the child exits, it deletes the workspace file through an unrelated
handle's close.

Not reproduced in the sandbox: a process **pulling** a handle out of another
with `DuplicateHandle(<other process>, …, DUPLICATE_CLOSE_SOURCE)` (`PL`) —
the sandboxed child cannot open its parent for `PROCESS_DUP_HANDLE`
(`OpenProcess` → `ERR:5`). Reproduced, filed separately: the same move made
with `ntdll!NtDuplicateObject` (`NT`), which the shim does not hook
(`issues/2026-10-06-a-handle-moved-away-with-ntduplicateobject-stays-in-the-shims-handle-map.md`).

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the APIs "answer
as they would there". `DUPLICATE_CLOSE_SOURCE` "closes the source handle …
regardless of any error status returned"
(<https://learn.microsoft.com/en-us/windows/win32/api/handleapi/nf-handleapi-duplicatehandle>);
afterwards the value names nothing, and a later open that receives it names
only what that open opened. § 5.8 "File identity": a host object reports the
host's own identity — `C:\Windows\win.ini` must report its own index, not a
workspace file's.

## Evidence

A ~250-line C probe (MinGW-w64 UCRT gcc 16.1), run on the host and with
`ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and `--fs-snapshots agentharborfs-winfsp`
under `cmd.exe /c`, on a fresh git workspace on `D:`, every binary built from
ec3e088bb. `probe dupclose DC <ws>\one.txt C:\Windows\win.ini`:

```c
HANDLE h = CreateFileW(ws, GENERIC_READ | FILE_READ_ATTRIBUTES, share_all, &sa,
                       OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, NULL);
CreateProcessW(self, L"probe noop", …, CREATE_SUSPENDED, …, &pi);
DuplicateHandle(GetCurrentProcess(), h, pi.hProcess, &moved, 0, FALSE,
                DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE);
HANDLE reused = /* CreateFileW(win.ini) until the value == h */;
GetFileInformationByHandle(reused, &bi);   /* reports one.txt */
```

Interpose run: `DC_CROSS_VALUES=480->20`, `DC_CROSS_REUSED=yes`,
`DC_CROSS_INFO=8e1fb368:6000000002b8a306`,
`DC_OTHER_INFO=8411eda7:0004000000061f99`.

The misrouting table: `drive_alias_probe handoff-move MOVE <dir> C:\Windows\win.ini`
(`crates/ah-cli/src/bin/drive_alias_probe.rs`), on the host and under
`ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) and `agentharborfs-winfsp` on a fresh
git workspace on `D:` holding `move.txt`, `ntmove.txt`, `pull.txt`,
`movedel.txt`, `same.txt`, `reuse1.txt`, `reuse2.txt`, every binary built
from 11907cb11 (the shim and daemon are identical on a37b03691). Keys:
`MOVE_MV_REUSED_PATH`, `MOVE_MV_RENAME`, `MOVE_MV_AFTER`, `MOVE_RU_RENAMED`,
`MOVE_PL_CHILD_DUP=ERR:open:5`.

Cause (from the code): the `DuplicateHandle` hook reads what to announce
before the call (435b25d27 added that, so the announcement survives
`DUPLICATE_CLOSE_SOURCE`), but after the call it never removes the source
handle from `HandleMap` when `dwOptions` has `DUPLICATE_CLOSE_SOURCE` and the
source is in this process. The kernel closed it without a `CloseHandle`, so
no close hook ran: the entry — path, `fd_id` refcount, `file_index`,
`reparse_tag`, `pending_delete` — stays keyed by a value the kernel hands out
again. Every handle-based hook then treats the next object opened at that
value as the moved workspace handle.

## Suggested direction

When `dwOptions & DUPLICATE_CLOSE_SOURCE` and the source is in this process,
unregister the source exactly as the `CloseHandle` hook does — after the
announcement has been read, and whether or not the call succeeded (the
source is closed either way). Give every file open a synthetic key of its
own rather than one made from its handle value. A delete-on-close pending on
the moved handle does not travel with the announcement today — that is
`issues/2026-10-06-a-delete-on-close-set-before-a-handle-is-passed-to-another-process-is-lost.md`.

## Related

- 435b25d27 (passed handles report their owner's identity), which noted this.
