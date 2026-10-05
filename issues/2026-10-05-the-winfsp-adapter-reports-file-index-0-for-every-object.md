# The WinFsp adapter reports file index 0 for every object it serves

|             |                                                                                                                   |
| ----------- | ----------------------------------------------------------------------------------------------------------------- |
| Status      | in-progress (branch `fileidx`)                                                                                    |
| Recorded    | 2026-10-05                                                                                                        |
| Observed in | agent-harbor @ 838b6c5ef (`agents`)                                                                               |
| Area        | `crates/agentharborfs-winfsp-host/src/main.rs` (`convert_file_info`, `passthrough_file_info`, `branch_file_info`) |

## Observed

Every `FileInfo` the adapter builds leaves `IndexNumber` at 0: branch objects
(`convert_file_info` sets `index_number: 0`), host objects it passes
through (`passthrough_file_info` starts from a zeroed `FileInfo` and never
sets it) and every directory entry it lists (`emit_dir_entries_after` sets
no index). Inside the sandbox, a file on a redirected drive that the WinFsp
volume serves — a carve-out, a read-only directory, any non-workspace path on
the drive — therefore reports file index 0 in `GetFileInformationByHandle`
(`nFileIndexHigh`/`nFileIndexLow`), `FileInternalInformation` and the
`FileId` of its parent's `FileIdBothDirectoryInformation` listing, where the
host reports the object's own file reference.

Since the redirected drive now reports its host volume's serial number, two
different files in a carve-out share the pair (volume serial, file index) =
(host serial, 0) that programs use to decide whether two paths are the same
file (Rust's `same-file` crate, `std::fs` hard-link checks, MSYS2/Cygwin
`st_ino` and `readdir`'s `d_ino`). Before the 2026-10-05 change they shared
(`0xa11f5001`, 0) instead — the same collision under another serial.

Measured with `drive_alias_probe identity` (2026-10-05, this commit's tree),
on both transports — interpose with the § 5.8 map on, and WinFsp — with the
same answers on each. Two different files, `one.txt` and `two.txt`, in a
`--mount-rw` carve-out on `D:` (ReFS):

```
CARVE_A_ONE_INFO:     host=OK:8e1fb368:6000000002b5690b sandbox=OK:8e1fb368:0000000000000000
CARVE_A_TWO_INFO:     host=OK:8e1fb368:6000000003b5690b sandbox=OK:8e1fb368:0000000000000000
CARVE_A_ONE_INTERNAL: host=OK:6000000002b5690b          sandbox=OK:0000000000000000
CARVE_A_ONE_LISTED:   host=OK:6000000002b5690b          sandbox=OK:0000000000000000
CARVE_A_ONE_ID128:    host=OK:108e1fd68e1fb368:0000000000b5690b0000000000000002 sandbox=ERR:87
```

— the sandbox says they are the same file. The same for every object of a
read-only (undeclared) directory on `D:` and of a carve-out on a second drive
(`C:`, NTFS: host `8411eda7:003c00000032ca9e`, sandbox `8411eda7:0000000000000000`):
84 wrong answers per transport across `GetFileInformationByHandle`,
`FileInternalInformation` and the listing, for files, a host hard-link pair,
a file through a host junction and a directory.

`GetFileInformationByHandleEx(FileIdInfo)` fails `ERROR_INVALID_PARAMETER`
(87) for every object the WinFsp volume serves, and so does the mount seen
from the host, outside any sandbox (`drive_alias_probe identity` on
`<mount>\.agentharborfs\control`: `ID128=ERR:87`): the adapter has no
callback for that class, so it is WinFsp's own answer. It is
the reason `FILE_SUPPORTS_OPEN_BY_FILE_ID` is not reported for a redirected
drive (`Local-Sandboxing-on-Windows.md` § 5.8 "What a redirected drive letter
reports", flag table: carve-out `ERROR_INVALID_PARAMETER`).

The **workspace** is not affected on either transport: its objects are
opened through the interpose shim, which forwards them to handles on the
backstore, and their identities are the backstore copies' — distinct for
distinct files, kept across a write, the same through a junction the session
made, with the host volume's serial (`WS_A_ONE_INFO: sandbox=OK:8e1fb368:6000000002b56953`,
`WS_A_TWO_INFO: …6000000003b56953`). The adapter's branch objects are
reached only by what no hook sees (§ 5.8: image loads, unshimmed processes,
the T8 fallback); for those, index 0 is read from the code, not measured.

`passthrough_file_info` also reports the host object's modification time as
its creation, access and change times.

## Expected

`Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the APIs that
report on an object answer as they would on the host. A passthrough object's
file index is the host's (`GetFileInformationByHandle` on the host handle the
adapter already holds); a branch object needs an index unique on the volume
and stable for the object's life (the core's inode number).

## Evidence

`e2e_windows_sandbox_file_identity_is_the_objects`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`, with the
`identity` subcommand of `crates/ah-cli/src/bin/drive_alias_probe.rs`) on
838b6c5ef: 252 violations, every one a passthrough object reporting 0 (or
`FileIdInfo` failing). Capture logs under the run's `AH_TEMP_DIR`
(`ah-cli-agentharborfs-file_identity_is_the_objects-*.log`).

## Related

- `Local-Sandboxing-on-Windows.md` § 5.8 (flag table, `FILE_SUPPORTS_OPEN_BY_FILE_ID`).
- WinFsp `FSP_FSCTL_FILE_INFO::IndexNumber`:
  <https://github.com/winfsp/winfsp/blob/master/inc/winfsp/fsctl.h>.
- Found while measuring this one:
  `2026-10-05-a-workspace-directory-listing-reports-file-id-0-for-every-entry.md`,
  `2026-10-05-a-link-already-in-the-workspace-is-not-followed-in-the-branch.md`,
  `2026-10-05-replacing-a-file-the-winfsp-adapter-serves-fails-with-incorrect-function.md`.
