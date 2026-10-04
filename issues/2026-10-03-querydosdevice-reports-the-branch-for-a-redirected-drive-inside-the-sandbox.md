# QueryDosDevice reports the AgentHarborFS branch for a redirected drive inside the sandbox

|             |                                                                                                                |
| ----------- | -------------------------------------------------------------------------------------------------------------- |
| Status      | in-progress (branch `qdd-querydosdevice`, landing on `agents`)                                                 |
| Recorded    | 2026-10-03                                                                                                     |
| Observed in | agent-harbor @ 8fc2cbcb1 (`agents`)                                                                            |
| Area        | `crates/agentharborfs-interpose-shim/src/windows/` (no `QueryDosDeviceW` hook); `ah-sandbox-windows` § 5.8 map |

## Observed

Inside `ah agent sandbox --fs-snapshots agentharborfs-interpose` (§ 5.8 map
on), with the workspace on `C:`, `QueryDosDeviceW("C:")` answers with the
session's branch:

```text
QC=OK:\Device\HarddiskVolume5\Users\zahary\AppData\Local\AgentHarbor\agentharborfs\branches\024a588600000000
```

On the host the same call answers `\Device\HarddiskVolumeN` — the volume.
Every drive the § 5.8 map redirects answers this way (inferred from the
mechanism; measured for the one drive), so any tool that asks which device a
drive letter names is told the branch's location.

### Confirmed on `agents` @ `c4deeab04` (2026-10-04)

Measured with `drive_alias_probe volume` (new: every API that reports what a
drive letter names), run on the host and from a `bash` inside `ah sandbox`
with the workspace on `D:` and a carve-out and a blacklist root on `C:` (so
both letters are redirected), on the interpose transport (§ 5.8 map on) and
the WinFsp transport — the same answers on both:

| API (letter `C:`; `D:` alike)                     | Host                        | Sandbox                                                                                                                    |
| ------------------------------------------------- | --------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `QueryDosDeviceW` / `QueryDosDeviceA`             | `\Device\HarddiskVolume5`   | `\Device\HarddiskVolume5\Users\zahary\AppData\Local\AgentHarbor\agentharborfs-wt-qdd-f3895baf\branches\0576e6b700000002@C` |
| `NtQuerySymbolicLinkObject(\??\C:)` lengths       | `length=46 returned=48`     | `length=240 returned=242`                                                                                                  |
| `GetVolumeNameForVolumeMountPointW("C:\")`        | `\\?\Volume{ef25a17e-…}\`   | `ERR:1` (`ERROR_INVALID_FUNCTION`); with a 10-character buffer `ERR:1`, where the host has `ERR:206`                       |
| `GetVolumePathNameW("C:\Users\…\ah-two-drive-…")` | `C:\`                       | `C:\Users\` (`D:\ah-temp\` for a path under `D:\ah-temp\`)                                                                 |
| `GetVolumeInformationW("C:\")`                    | `fs=NTFS serial=0x8411eda7` | `fs=AgentHarborFS serial=0xa11f5001 label=AgentHarborFS`                                                                   |
| the letter in `QueryDosDeviceW(NULL)`             | listed once                 | listed once                                                                                                                |
| `GetLogicalDrives`, `GetDriveTypeW`               | bit set, `3`                | bit set, `3`                                                                                                               |
| `QueryDosDeviceW` with a 4-character buffer       | `ERR:122`                   | `ERR:122`                                                                                                                  |

The first four rows share this issue's cause — the letter's link names a
directory on the WinFsp volume — and are fixed together.
`GetVolumeInformationW` is answered by the WinFsp adapter itself, a different
defect, filed as
`issues/2026-10-04-a-redirected-drive-reports-the-agentharborfs-volumes-information-and-size.md`.

## Expected

`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2: within the boundary
"the APIs that report on [operations] answer as they would there", and § 5.1:
the sandbox "must never expose the real backstore or hidden fallback mounts in
user-visible path reporting". The launcher already publishes each redirected
drive's pre-redirect identity (`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`, whose
`nt_form` is exactly the host's answer), and § 5.10 / § 5.11 use it for the
same reason for `GetFinalPathNameByHandleW`.

## Evidence

`drive_alias_probe query QC C:` (`crates/ah-cli/src/bin/drive_alias_probe.rs`)
run from a `bash` inside `ah agent sandbox --fs-snapshots
agentharborfs-interpose` with a workspace under
`C:\Users\zahary\AppData\Local\Temp`, binaries built from `8fc2cbcb1`. Found
while confirming the drive-alias gap for Windows-Sandbox-Transparency M5; not
fixed there.

## Suggested direction

Hook `QueryDosDeviceW` / `QueryDosDeviceA` in the shim to answer a redirected
letter with its published `nt_form` — while the shim's own classifier, which
must see the live map, keeps calling the unhooked function. A `QueryDosDevice`
of `NULL` (the list of every name) would need the same care.

## Related

- `Local-Sandboxing-on-Windows.md` § 1.2, § 5.1, § 5.8, § 5.10.
- `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org` (M6
  gates regressions of the transparency principle).
