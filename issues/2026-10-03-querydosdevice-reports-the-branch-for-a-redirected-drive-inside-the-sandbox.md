# QueryDosDevice reports the AgentHarborFS branch for a redirected drive inside the sandbox

|             |                                                                                                                |
| ----------- | -------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                           |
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
