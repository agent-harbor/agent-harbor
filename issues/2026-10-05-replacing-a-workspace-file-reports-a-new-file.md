# Replacing a workspace file reports that no file was replaced

|             |                                                                                           |
| ----------- | ----------------------------------------------------------------------------------------- |
| Status      | open                                                                                      |
| Recorded    | 2026-10-05                                                                                |
| Observed in | agent-harbor @ 9f1dbaff9 (`agents`)                                                       |
| Area        | `crates/agentharborfs-interpose-shim/src/windows/` (workspace opens on forwarded handles) |

## Observed

In the sandbox workspace, an open that replaces an existing file succeeds and
replaces it, but reports what an open of a file it did not replace reports.
Measured by `e2e_windows_sandbox_replacing_a_file_behaves_as_on_the_host`
(probe `drive_alias_probe replace`), interpose (§ 5.8 map on) and WinFsp
transports alike, against the same call on an identical host directory:

| Call                           | Host                                                      | Workspace                         |
| ------------------------------ | --------------------------------------------------------- | --------------------------------- |
| `CreateFileW(CREATE_ALWAYS)`   | succeeds, `GetLastError()` = 183 (`ERROR_ALREADY_EXISTS`) | succeeds, `GetLastError()` = 0    |
| `NtCreateFile(FILE_SUPERSEDE)` | `IoStatusBlock.Information` = 0 (`FILE_SUPERSEDED`)       | `Information` = 1 (`FILE_OPENED`) |

The content left is right in both (`NEW`), and the file keeps its identity.
A carve-out file (served by the WinFsp adapter) reports what the host
reports.

## Expected

`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2: a program sees what
it sees on the host. `CreateFileW` documents `ERROR_ALREADY_EXISTS` for
`CREATE_ALWAYS` on an existing file
(<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>),
and programs use it to tell "created" from "replaced"; `NtCreateFile`
documents `FILE_SUPERSEDED` / `FILE_OVERWRITTEN` in `Information`
(<https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntcreatefile>).

## Evidence

The `WS_CA`, `WS_MERGE`, `WS_HIDDEN_NAMED` (`OK:0` vs the host's `OK:183`)
and `WS_SS`, `WS_REPLACE` (`OK:1` vs `OK:0`) lines of the test's diagnostic
dump. The cause has not been traced. The test compares only success or
failure of these opens, citing this file.

## Related

- `issues/2026-10-05-sandboxed-files-report-synthetic-attributes.md`
