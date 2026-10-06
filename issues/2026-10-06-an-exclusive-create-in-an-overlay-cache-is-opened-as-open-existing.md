# An exclusive create in an overlay cache is opened `OPEN_EXISTING`: a new file cannot be made and an existing one does not collide

|             |                                                                                               |
| ----------- | --------------------------------------------------------------------------------------------- |
| Status      | open                                                                                          |
| Recorded    | 2026-10-06                                                                                    |
| Observed in | agent-harbor @ ec3e088bb (`agents`)                                                           |
| Area        | `FsCore::fd_open_windows_resolve_target` (overlay-backed cache arm), daemon `windows_fd_open` |

## Observed

An exclusive create (`CreateFileW(CREATE_NEW)`, `NtCreateFile(FILE_CREATE)`,
i.e. `O_CREAT | O_EXCL`) of a file of an `--overlay` cache, both transports
(interpose with the § 5.8 map on, and WinFsp) alike, `drive_alias_probe open`:

| File                                  | Host                                              | Sandbox                           |
| ------------------------------------- | ------------------------------------------------- | --------------------------------- |
| missing, `CREATE_NEW`                 | `OK:0` (made)                                     | `ERR:1359`, nothing made          |
| missing, `FILE_CREATE`                | `OK:2` (`FILE_CREATED`)                           | `ERR:0xc00000e5`                  |
| written in the session, `CREATE_NEW`  | `ERR:80` (`ERROR_FILE_EXISTS`)                    | `OK:0` — opened the existing file |
| written in the session, `FILE_CREATE` | `ERR:0xc0000035` (`STATUS_OBJECT_NAME_COLLISION`) | `OK:1`                            |
| of the host cache, `CREATE_NEW`       | `ERR:80`                                          | `ERR:1359`                        |
| of the host cache, `FILE_CREATE`      | `ERR:0xc0000035`                                  | `ERR:0xc00000e5`                  |

So an exclusive create can never make a new cache file — the lock-file /
temp-file idiom package managers use (`O_CREAT|O_EXCL`, then rename) fails
outright — and against a file the session already wrote it succeeds instead
of colliding, which defeats the mutual exclusion the call exists for.

Cause, from reading the code: the overlay-backed cache arm of the resolver
neither checks whether the file exists in either layer nor makes it; it returns
the session path with `created: None`. The daemon's `windows_fd_open` maps
`O_CREAT | O_EXCL` to `OPEN_EXISTING` unconditionally, on the premise ("The
path resolver already created the file in the backstore for O_CREAT|O_EXCL")
that only the workspace arm keeps. Its `CreateFileW` then fails on a missing
session path (reported as `EIO`) and opens an existing one.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 "What an open reports it did": "an
exclusive create of an existing file fails `ERROR_FILE_EXISTS` (80) /
`STATUS_OBJECT_NAME_COLLISION` and leaves the file as it was", and an
exclusive create of a missing file makes it
(<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>,
<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>).
§ 5.2 row 2: in an overlay-backed cache, "writes copy-up into session upper" —
the file is made in the session, and an existing file is one the session or
the host cache has.

## Evidence

`e2e_windows_sandbox_an_overlay_cache_open_behaves_as_on_the_host`, run on
ec3e088bb with the test added (the `CREATE_NEW_*` and `FILE_CREATE_*` cells; 58
violations in all, with those of
`issues/2026-10-06-a-write-open-of-an-overlay-cache-file-loses-its-host-content.md`).

## Related

- `issues/2026-10-06-a-write-open-of-an-overlay-cache-file-loses-its-host-content.md`
