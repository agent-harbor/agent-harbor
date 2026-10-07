# A workspace file created through `CreateFile2` does not get the attributes the call names

|             |                                                                         |
| ----------- | ----------------------------------------------------------------------- |
| Status      | open                                                                    |
| Recorded    | 2026-10-07                                                              |
| Observed in | agent-harbor @ 63da55eba (`agents`)                                     |
| Area        | `agentharborfs-interpose-shim` (`windows/hooks.rs`, `CreateFile2` hook) |

## Observed

Not measured; from the code. The `CreateFile2` hook passes
`fd_open_via_daemon` only `CREATEFILE2_EXTENDED_PARAMETERS.dwFileFlags`
(offset 8) as `flags_and_attributes`. `win32_windows_open` takes the
`FILE_ATTRIBUTE_*` bits from the low 16 bits of that value, where
`dwFileFlags` has none: `dwFileAttributes` (offset 4) is never read. So the
daemon's open names no attributes, and a `CreateFile2` that creates a
workspace file read-only, hidden, system or temporary — or overwrites a
hidden / system one, which NTFS refuses unless the open names those bits —
behaves as a `CreateFileW` with `FILE_ATTRIBUTE_NORMAL`.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2 "File attributes (2026-10-06)": an
open names its attributes to the file system as on the host
(`FdOpenRequest::windows`). `CreateFile2` takes them in
`dwFileAttributes`
(<https://learn.microsoft.com/windows/win32/api/fileapi/ns-fileapi-createfile2_extended_parameters>).

## Evidence

`crates/agentharborfs-interpose-shim/src/windows/hooks.rs`, the
`CreateFile2` hook: `let file_flags = … (pCreateExParams as *const u32).add(2)`
is the only field read before `fd_open_via_daemon`. Noticed while moving the
C runtime opens onto the `CreateFileW` path (the CRT does not call
`CreateFile2` on the desktop).

## Suggested direction

Pass `dwFileAttributes | dwFileFlags` (both `u32`, at offsets 4 and 8 when
`dwSize` covers them), and extend
`e2e_windows_sandbox_files_report_and_keep_their_attributes` with a
`CreateFile2` create and overwrite.
