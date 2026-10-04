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
