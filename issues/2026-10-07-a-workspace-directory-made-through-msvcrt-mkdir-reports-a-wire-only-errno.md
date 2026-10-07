# A workspace `_mkdir` through msvcrt.dll reports a wire-only `errno` and no `_doserrno`

|             |                                                                             |
| ----------- | --------------------------------------------------------------------------- |
| Status      | open                                                                        |
| Recorded    | 2026-10-07                                                                  |
| Observed in | agent-harbor @ 63da55eba (`agents`)                                         |
| Area        | `agentharborfs-interpose-shim` (`windows/hooks.rs`, `crt_mkdir_via_daemon`) |

## Observed

msvcrt.dll's `_mkdir` called through Python `ctypes` (msvcrt.dll loaded at
the shim's initialization, so its `_mkdir` / `_wmkdir` hooks are attached),
on the host and in `ah sandbox --fs-snapshots agentharborfs-interpose`
(`AGENTHARBORFS_INTERPOSE_SAFETY_NET=1`) on a fresh git workspace on `D:`
holding a directory `sub`; `errno` and `_doserrno` read through the same
runtime right after each call:

| `_mkdir` of                | Host                              | Workspace                              |
| -------------------------- | --------------------------------- | -------------------------------------- |
| `missing\x` (no `missing`) | `-1`, `errno` 2, `_doserrno` 3    | `-1`, `errno` **65538**, `_doserrno` 0 |
| `sub` (exists)             | `-1`, `errno` 17, `_doserrno` 183 | `-1`, `errno` 17, `_doserrno` **0**    |
| `newdir`                   | `0`                               | `0`                                    |

65538 (`0x10002`) is `agentharborfs_proto::PATH_NOT_FOUND_ERRNO`, the daemon's
wire-only errno for a missing directory on the way, which only the Win32 and
NT error maps understand; no C runtime defines it, so a program testing
`errno == ENOENT` (`mkdir -p` loops in MinGW programs, Git for Windows'
`safe_create_leading_directories`) takes the failure for something else.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: the APIs that report on an operation
"answer as they would there". On the host `_mkdir` sets `errno` from the
`CreateDirectoryW` error through the CRT's own map (`ERROR_PATH_NOT_FOUND` →
`ENOENT`, `ERROR_ALREADY_EXISTS` → `EEXIST`) and `_doserrno` to the Win32 code
(the UCRT's `misc/errno.cpp`, `__acrt_errno_map_os_error`;
<https://learn.microsoft.com/cpp/c-runtime-library/errno-doserrno-sys-errlist-and-sys-nerr>).

## Evidence

Measured with the binaries built from 63da55eba plus the CRT-open fix of the
same day (which does not touch `_mkdir`); the probe is a ten-line `ctypes`
script calling `msvcrt._mkdir`, `msvcrt._errno` and `msvcrt.__doserrno`.

Cause (from the code): the msvcrt.dll `_mkdir` / `_wmkdir` hooks
(`attach_msvcrt_hooks`) send `Request::mkdir` and, on an error, set `errno`
to the daemon's POSIX errno as is (`daemon_error_to_errno` →
`set_crt_errno`), never `_doserrno`, and never map the wire-only
`PATH_NOT_FOUND_ERRNO`.

## Suggested direction

The same as the CRT opens (2026-10-07): msvcrt.dll's `_mkdir` ends in
`CreateDirectoryW`, which the shim hooks; check whether that hook already
keeps the directory in the overlay (the reason the `_mkdir` hooks were added:
`git clone` creating `.git/refs`) and, if it does, drop the CRT-level hooks
so the runtime maps the error itself. Otherwise map the error as the runtime
would (Win32 code from `posix_errno_to_win32`, then the CRT's table) and set
`_doserrno`.

## Related

- `issues/2026-10-06-a-workspace-file-opened-through-msvcrt-reports-its-backstore-copys-identity.md`
  (the opens; closed by removing msvcrt.dll's `_open` / `_wopen` hooks).
