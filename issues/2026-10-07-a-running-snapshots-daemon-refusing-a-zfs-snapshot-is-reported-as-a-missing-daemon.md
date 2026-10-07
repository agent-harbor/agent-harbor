# A ZFS refusal from a running snapshots daemon is reported as a missing daemon, and "out of space" is unexplained

|             |                                                                                             |
| ----------- | ------------------------------------------------------------------------------------------- |
| Status      | resolved                                                                                    |
| Recorded    | 2026-10-07                                                                                  |
| Observed in | agent-harbor @ be6257c0a against the installed 0.6.0 `ah-fs-snapshots-daemon` system service |
| Area        | `crates/ah-cli/src/agent/workspace.rs` — `workspace_prepare_provider_error`; `crates/ah-fs-snapshots/src/zfs.rs` |

## Observed

`ah branch create --working-copy cow-overlay` on gpu-server-001, with the system service
running and serving the request (its journal shows `SnapshotZfsOwned` arriving):

```
Error: Failed to prepare branch workspace
Caused by:
    Provider 'zfs' failed to prepare cow-overlay working-copy mode: ... Failed to create
    ZFS snapshot zfs_root/root/home@ah_snapshot_branch-74e9a40a-…: cannot create snapshot
    '…': out of space. Start the privileged filesystem snapshots daemon with
    `just start-ah-fs-snapshots-daemon` or install and enable the ah-fs-snapshots-daemon
    system service; …
```

Two confusions in one message. The daemon it says to start had just answered. And the
pool had 158 GiB available: ZFS refused because the dataset carried
`refreservation=200G`, which must be guaranteed again in full once a snapshot exists.
Nothing in the output points there; a plain `sudo zfs snapshot` fails identically.

## Expected

`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Operational Notes":

> Providers should emit human‑actionable errors (missing tools, insufficient privileges) and hints.

Advice to start a daemon is actionable only when no daemon answered; an unexplained
"out of space" with free space on the pool is not actionable at all.

## Resolution

The start/enable-the-daemon advice is given only for a daemon connection failure
(`ah_fs_snapshots_daemon::client::CONNECTION_ERROR_PREFIX`). A ZFS "out of space" snapshot
failure on a dataset whose `refreservation` exceeds the available space now names both
values and the in-place conversion to a plain `reservation`. Tests:
`explicit_zfs_refusal_by_a_running_daemon_does_not_say_start_the_daemon`,
`a_refreservation_larger_than_available_space_explains_out_of_space`.
