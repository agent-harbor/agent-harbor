# The WinFsp adapter reports file index 0 for every object it serves

|             |                                                                                                                   |
| ----------- | ----------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                              |
| Recorded    | 2026-10-05                                                                                                        |
| Observed in | agent-harbor @ 7d347a313 (`agents`)                                                                               |
| Area        | `crates/agentharborfs-winfsp-host/src/main.rs` (`convert_file_info`, `passthrough_file_info`, `branch_file_info`) |

## Observed

Every `FileInfo` the adapter builds leaves `IndexNumber` at 0: branch objects
(`convert_file_info` sets `index_number: 0`) and host objects it passes
through (`passthrough_file_info` starts from a zeroed `FileInfo` and never
sets it). Inside the sandbox, a file on a redirected drive that the WinFsp
volume serves — a carve-out, a read-only directory, any non-workspace path on
the drive — therefore reports file index 0 in `GetFileInformationByHandle`
(`nFileIndexHigh`/`nFileIndexLow`), `FileInternalInformation` and
`FILE_ID_INFO`, where the host reports the object's own file reference.

`drive_alias_probe features` (2026-10-05) found the visible consequence:
`OpenFileById` fails in a carve-out (`ERROR_INVALID_PARAMETER`), which is why
`FILE_SUPPORTS_OPEN_BY_FILE_ID` is not reported for a redirected drive
(`Local-Sandboxing-on-Windows.md` § 5.8 "What a redirected drive letter
reports", flag table).

The less visible one: since the redirected drive now reports its host
volume's serial number, two different files in a carve-out share the pair
(volume serial, file index) = (host serial, 0) that programs use to decide
whether two paths are the same file (Rust's `same-file` crate, `std::fs`
hard-link checks, MSYS2/Cygwin `st_ino`). Before the 2026-10-05 change they
shared (`0xa11f5001`, 0) instead — the same collision under another serial.

`passthrough_file_info` also reports the host object's modification time as
its creation, access and change times.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the APIs that
report on an object answer as they would on the host. A passthrough object's
file index is the host's (`GetFileInformationByHandle` on the host handle the
adapter already holds); a branch object needs an index unique on the volume
and stable for the object's life (the core's inode number).

## Related

- `Local-Sandboxing-on-Windows.md` § 5.8 (flag table, `FILE_SUPPORTS_OPEN_BY_FILE_ID`).
- WinFsp `FSP_FSCTL_FILE_INFO::IndexNumber`:
  <https://github.com/winfsp/winfsp/blob/master/inc/winfsp/fsctl.h>.
