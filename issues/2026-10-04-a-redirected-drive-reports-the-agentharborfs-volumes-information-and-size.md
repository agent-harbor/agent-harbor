# A redirected drive reports the AgentHarborFS volume's information and size inside the sandbox

|             |                                                                                        |
| ----------- | -------------------------------------------------------------------------------------- |
| Status      | open                                                                                   |
| Recorded    | 2026-10-04                                                                             |
| Observed in | agent-harbor @ c4deeab04 (`agents`)                                                    |
| Area        | `crates/agentharborfs-winfsp-host/src/main.rs` (`get_volume_info`, the `VolumeParams`) |

## Observed

Inside `ah sandbox` with the § 5.8 map on (interpose transport) and on the
WinFsp transport, `GetVolumeInformationW` and `GetDiskFreeSpaceExW` on the
root of every drive the map redirects describe the AgentHarborFS WinFsp
volume, not the drive:

| API                                | Host                                                        | Sandbox                                                                   |
| ---------------------------------- | ----------------------------------------------------------- | ------------------------------------------------------------------------- |
| `GetVolumeInformationW("C:\")`     | `fs=NTFS serial=0x8411eda7 flags=0x03e72eff label=`         | `fs=AgentHarborFS serial=0xa11f5001 flags=0x00040086 label=AgentHarborFS` |
| `GetVolumeInformationW("D:\")`     | `fs=ReFS serial=0x8e1fb368 flags=0x5fc636cf label=DevDrive` | `fs=AgentHarborFS serial=0xa11f5001 flags=0x00040086 label=AgentHarborFS` |
| `GetDiskFreeSpaceExW("C:\")` total | 2 047 344 885 760 bytes                                     | 1 073 741 824 bytes (1 GiB)                                               |
| `GetDiskFreeSpaceExW("D:\")` total | 2 048 363 855 872 bytes                                     | 1 073 741 824 bytes (1 GiB)                                               |

Every redirected drive reports the same serial, so two drives look like one
volume, and the size is the adapter's fixed 1 GiB
(`get_volume_info`: `total_size = 1024 * 1024 * 1024`), so a tool that checks
free space before a large build or download sees a 1 GiB disk.

## Expected

`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2: within the boundary
"the APIs that report on [operations] answer as they would there". § 5.8
("What a redirected drive letter reports") makes every other API that reports
what a redirected letter is answer as on the host, and lists these two as not
covered.

## Evidence

`drive_alias_probe volume VOL_C C: <path>` (`crates/ah-cli/src/bin/drive_alias_probe.rs`),
run on the host and inside the sandbox by
`e2e_windows_sandbox_redirected_drives_report_their_host_volume`
(`crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`), which
prints the `VOLUME_INFO` and `DISK_TOTAL` keys for both but does not compare
them. Workspace on `D:`, carve-out and blacklist roots on `C:`.

## Confirmed 2026-10-05 on `agents` @ 7d347a313

Measured with the extended `drive_alias_probe volume` battery (every value of
`GetVolumeInformationW`, `GetVolumeInformationByHandleW`, `GetDiskFreeSpaceW`,
`GetDiskFreeSpaceExW` and `NtQueryVolumeInformationFile`'s volume, size,
device, attribute, full-size, sector-size and extended full-size classes, on
the drive root and on a directory, plus the volume and attribute classes with
the smallest buffer the I/O manager accepts), run on the host and inside
`ah sandbox` by `e2e_windows_sandbox_redirected_drives_report_their_host_volume`:
workspace on `D:` (ReFS Dev Drive), carve-out, read-only and blacklist roots on
`C:` (NTFS). The interpose transport (§ 5.8 map on) and the WinFsp transport
answer identically, so one column covers both.

| Query                                                | Host `C:` / `D:`                                   | Sandbox, both transports                              |
| ---------------------------------------------------- | -------------------------------------------------- | ----------------------------------------------------- |
| `GetVolumeInformationW` file system                  | `NTFS` / `ReFS`                                    | `AgentHarborFS`                                       |
| … label                                              | (empty) / `DevDrive`                               | `AgentHarborFS`                                       |
| … serial                                             | `0x8411eda7` / `0x8e1fb368`                        | `0xa11f5001` (both)                                   |
| … flags                                              | `0x03e72eff` / `0x5fc636cf`                        | `0x00040086`                                          |
| … with a 3-character file-system name buffer         | `ERROR_BAD_LENGTH` (24)                            | `ERROR_MORE_DATA` (234)                               |
| `GetDiskFreeSpaceW`                                  | 8 × 512-byte sectors, 499 840 060 / 500 088 832    | 1 × 4096, 262 144 clusters                            |
| `GetDiskFreeSpaceExW` total                          | 2 047 344 885 760 / 2 048 363 855 872              | 1 073 741 824                                         |
| … free                                               | 271 GB / 215 GB                                    | 1 073 741 824                                         |
| `FileFsVolumeInformation`                            | created 2025 / 2026, `SupportsObjects` 1           | created 0, `SupportsObjects` 0, label `AgentHarborFS` |
| … 24-byte buffer                                     | `C:` success (empty label); `D:` `BUFFER_OVERFLOW` | `BUFFER_OVERFLOW`, label length 26                    |
| `FileFsAttributeInformation` 16-byte buffer          | name length 4                                      | name length 26                                        |
| `FileFsDeviceInformation` characteristics            | `0x20020`                                          | `0x20`                                                |
| `FileFsSectorSizeInformation`                        | `512,4096,4096,4096,15,0,0`                        | `4096,4096,4096,4096,7,0,0`                           |
| `FileFsFullSizeInformationEx`                        | `C:` answered; `D:` `STATUS_INVALID_PARAMETER`     | `STATUS_INVALID_PARAMETER`                            |
| Any of the above on a **workspace** directory handle | —                                                  | the host `D:` (ReFS) answer **with all its flags**    |

Every path the WinFsp volume serves — the drive roots, the carve-out and the
read-only directory — answers as the AgentHarborFS volume. A workspace object
is different: the shim forwards it on both transports, to a handle on the
session's backstore (`D:\AgentHarbor\agentharborfs-backstores\…`), so a handle
on it reports the backstore volume verbatim — `ReFS`, its serial, and every
flag ReFS has (`FILE_SUPPORTS_BLOCK_REFCOUNTING`, `FILE_SUPPORTS_INTEGRITY_STREAMS`,
…). One drive therefore answers two ways depending on the path asked about,
and neither answer's flags describe what works on it.

What works, from the probe's new `features` battery (one attempt per flag) in
the workspace and in the carve-out, identical on both transports:

| Feature (flag)                | Workspace (forwarded handle on the backstore)                       | Carve-out (WinFsp passthrough)  |
| ----------------------------- | ------------------------------------------------------------------- | ------------------------------- |
| case-preserved names, Unicode | works                                                               | works                           |
| reparse points (junction)     | set works; get on the same handle fails `ERROR_NOT_A_REPARSE_POINT` | works                           |
| named streams                 | works                                                               | `ERROR_INVALID_FUNCTION`        |
| persistent ACLs               | works                                                               | `ERROR_NOT_SUPPORTED`           |
| hard links                    | works                                                               | `ERROR_NOT_SUPPORTED`           |
| extended attributes           | works                                                               | `STATUS_INVALID_DEVICE_REQUEST` |
| POSIX unlink                  | works                                                               | `ERROR_INVALID_PARAMETER`       |
| open by file ID               | `ERROR_FILE_NOT_FOUND`                                              | `ERROR_INVALID_PARAMETER`       |
| sparse files                  | set succeeds, attribute not reported                                | `ERROR_INVALID_FUNCTION`        |
| object IDs, compression       | fail (ReFS backstore has neither)                                   | `ERROR_INVALID_FUNCTION`        |

So the WinFsp volume advertises `FILE_NAMED_STREAMS`, which fails in a
carve-out, and a workspace handle advertises everything ReFS supports.

## Suggested direction

The answers come from the WinFsp adapter: one `VolumeParams` for the whole
mount (`filesystem_name("AgentHarborFS")`, `volume_serial_number(0xA11F_5001)`)
and `get_volume_info`. WinFsp asks `GetVolumeInfo` per volume, not per path,
so a per-drive answer needs either the shim to answer
`GetVolumeInformationW` / `GetDiskFreeSpaceExW` /
`NtQueryVolumeInformationFile` for a path on a redirected letter from the
host volume (as it now does for `GetVolumeNameForVolumeMountPointW`), or one
WinFsp mount per redirected drive. Reporting the host's file-system name and
flags is a trade-off, not a free fix: a program that sees `NTFS` or `ReFS`
flags may use a feature the adapter does not implement (block cloning,
`FSCTL_GET_NTFS_VOLUME_DATA`, object IDs), so the flags would have to be the
intersection of the host's and the adapter's.

## Related

- The 2026-10-03 issue about `QueryDosDevice` naming the branch for a
  redirected drive, closed with this filing: the letter's own definition
  (§ 5.8 "What a redirected drive letter reports").
- `Local-Sandboxing-on-Windows.md` § 1.2, § 5.8.
