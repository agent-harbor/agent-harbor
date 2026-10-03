# A sandbox whose roots span two drives cannot start any process

|             |                                                                                                                                |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------ |
| Status      | in-progress (root cause found; the fix is landing on `agents`)                                                                 |
| Recorded    | 2026-10-03                                                                                                                     |
| Observed in | agent-harbor @ 8fc2cbcb1 (`agents`); confirmed @ b74688ae9 (`agents`)                                                          |
| Area        | `crates/ah-cli/src/sandbox.rs` (`build_winfsp_overlay_device_map`), `crates/agentharborfs-winfsp-host` (`resolve_winfsp_path`) |

## Observed

With the § 5.8 device map on, a session whose workspace is on one drive and
whose `--mount-rw` carve-out or `--blacklist` root is on another cannot start
even `cmd.exe`:

```text
$ cd D:\ah-temp\m5alias-scratch\wsd          # a git workspace on D:
$ ah sandbox --fs-snapshots agentharborfs-interpose \
    --mount-rw C:\Users\zahary\AppData\Local\Temp\m5carve.XXXX -- \
    C:/Windows/System32/cmd.exe /c echo HELLO
Error: Sandboxed command exited with code -1073741515
```

`-1073741515` is `0xC0000135`, `STATUS_DLL_NOT_FOUND`: the first process dies
in the loader. Measured with:

| Workspace | Second root                 | Transport                 | Program    | Result                 |
| --------- | --------------------------- | ------------------------- | ---------- | ---------------------- |
| `D:`      | `--mount-rw` on `C:`        | `agentharborfs-interpose` | `bash.exe` | `STATUS_DLL_NOT_FOUND` |
| `D:`      | `--mount-rw` on `C:`        | `agentharborfs-interpose` | `cmd.exe`  | `STATUS_DLL_NOT_FOUND` |
| `D:`      | `--mount-rw` on `C:`        | `agentharborfs-winfsp`    | `cmd.exe`  | `STATUS_DLL_NOT_FOUND` |
| `D:`      | `--blacklist` on `C:`       | `agentharborfs-interpose` | `bash.exe` | `STATUS_DLL_NOT_FOUND` |
| `C:`      | `--mount-rw` on `D:`        | `agentharborfs-interpose` | `bash.exe` | `STATUS_DLL_NOT_FOUND` |
| `C:`      | none (single-drive session) | `agentharborfs-interpose` | `bash.exe` | runs                   |

## Expected

`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8: the device map covers
"multi-drive scope (paths under `--mount-rw`, `--overlay`, or `--blacklist`
that live on other drives)", and every redirected drive is served by the
drive-shaped branch layout, which passes non-workspace paths through to the
host volume (`AgentHarborFS-Per-process-FS-mounts.md` § "Drive-Shaped Branch
Layout"); § 5.9: operating-system image directories are never redirected. A
session with roots on two drives should run like a single-drive one.

## Evidence

The commands above, run with the binaries built from `8fc2cbcb1` (the
`ah.exe` of that build with its `agentharborfs-winfsp-host`,
`agentharborfs-daemon` and shims beside it, `CARGO_TARGET_DIR` pointing at
them). Found while writing the Windows-Sandbox-Transparency M5 e2e test, whose
fixtures had to stay on one drive for that reason.

Confirmed on `agents` @ b74688ae9 (2026-10-03), same binaries built from that
commit, a private WinFsp mount (`AGENTHARBORFS_FUSE_MOUNT_POINT`), the
second-drive roots under `%LOCALAPPDATA%\Temp` on `C:`; every row of the table
above reproduces exactly — each two-drive row exits `-1073741515`, the
single-drive row exits 0.

## Root cause

The launcher's log line for the first row names the cause (`<mount>` abbreviates
the private mount's path on `C:`):

```text
Installing AgentHarborFS WinFsp overlay device map (drive letters → branch root) drives=[
  "D:→\Device\HarddiskVolume5\<mount>\branches\02d82b4200000000",
  "C:→\Device\HarddiskVolume5\<mount>\branches\02d82b4200000000"]
```

`build_winfsp_overlay_device_map` points **every** drive it redirects — the
workspace's and each extra drive a `--mount-rw` / `--overlay` / `--blacklist`
root is on — at the same branch root. The branch root is shaped like the
**workspace's** drive: the WinFsp host passes everything off the workspace
prefix through to that drive's root (`branch_drive_root`, derived from the
branch's workspace root). So with the workspace on `D:`, the child's
`C:\Windows\System32\<dll>` resolves to `D:\Windows\System32\<dll>`, which does
not exist, and the loader fails an import from `C:` with
`STATUS_DLL_NOT_FOUND` (which DLL fails first was not traced; the mapping is
read off the code and the log line above). With the workspace on `C:` and a
root on `D:`, the images on `D:` — the injected shim among them — resolve to
`C:\…` instead. A branch has one drive shape; the map needs a target per
drive.

## Related

- `Local-Sandboxing-on-Windows.md` § 5.8, § 5.9.
- `e2e_windows_sandbox_drive_aliases_behave_as_on_a_normal_system` keeps its
  fixtures on one drive because of this.
