# A workspace handle moved to another process with `DUPLICATE_CLOSE_SOURCE` stays in the source process's handle map

|             |                                                                                 |
| ----------- | ------------------------------------------------------------------------------- |
| Status      | open                                                                            |
| Recorded    | 2026-10-06                                                                      |
| Observed in | agent-harbor @ ec3e088bb (`agents`); the hook's shape predates 435b25d27        |
| Area        | `agentharborfs-interpose-shim` (`windows/hooks.rs`, the `DuplicateHandle` hook) |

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

Cause (from the code): the `DuplicateHandle` hook reads what to announce
before the call (435b25d27 added that, so the announcement survives
`DUPLICATE_CLOSE_SOURCE`), but after the call it never removes the source
handle from `HandleMap` when `dwOptions` has `DUPLICATE_CLOSE_SOURCE` and the
source is in this process. The kernel closed it without a `CloseHandle`, so
no close hook ran: the entry — path, `fd_id` refcount, `file_index`,
`reparse_tag`, `pending_delete` — stays keyed by a value the kernel hands out
again. Every handle-based hook then treats the next object opened at that
value as the moved workspace handle (its identity above; inferred, not
measured: its final path, and a deferred unlink if the moved handle had a
delete disposition set, which would run when the unrelated handle closes).

## Suggested direction

When `dwOptions & DUPLICATE_CLOSE_SOURCE` and the source is in this process,
unregister the source exactly as the `CloseHandle` hook does — after the
announcement has been read, and whether or not the call succeeded (the
source is closed either way). A delete disposition pending on the moved
handle then belongs to the receiver's copy, which the announcement already
carries.

## Related

- 435b25d27 (passed handles report their owner's identity), which noted this.
