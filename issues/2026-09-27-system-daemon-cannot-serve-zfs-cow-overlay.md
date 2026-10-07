# The packaged filesystem-snapshots system service can never serve ZFS cow-overlay: systemd denies it system mounts

|             |                                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------- |
| Status      | resolved                                                                                                    |
| Recorded    | 2026-09-27                                                                                              |
| Observed in | agent-harbor @ 0a30802e73                                                                               |
| Area        | `ah-fs-snapshots-daemon` packaging (systemd unit); `crates/ah-fs-snapshots/src/zfs.rs` mount validation |

## Observed

`ah review --working-copy cow-overlay --fs-snapshots zfs` against a repository on an
allowed dataset fails at workspace preparation:

```
Provider 'zfs' failed to prepare cow-overlay working-copy mode: Provider error:
Privileged ZFS daemon returned mountpoint '/tmp/ah-zfs-clones/rpool_AH_test_zfs_test_dataset-ah_branch_branch-9504022f-…'
for clone 'rpool/AH_test_zfs/test_dataset-ah_branch_branch-9504022f-…', but the clone
is not present in the authoritative mounted-dataset list.
```

The daemon's own journal shows it did the work and then rolled it back cleanly:
`ValidateZfsOwnedProtocol` → `SnapshotZfsOwned` → `CloneZfsOwned` → (client rejects)
→ `UnmountZfsExact` → `DeleteZfsExact` (clone) → `DeleteZfsExact` (snapshot). No
resources were stranded.

So the clone is created and the daemon returns the mountpoint the client expects — it
passes the `returned != expected` check — and then the client cannot see the mount.

## Expected

A cow-overlay workspace is mounted and usable.
`specs/FS-Snapshots/FS-Snapshots-Overview.md` opens with the goal it serves —
_"Isolated per‑agent workspaces: each agent runs against an independent working copy"_
— and its § "Workflow Overview" names the mode:
_"Cow‑overlay: mount/bind so the agent sees the workspace at the original repo path
with CoW isolation"_, and elsewhere that _"on Linux we use ZFS/Btrfs for CoW and
namespaces/binds for path preservation"_. Nothing in it says the mode is unavailable
when the daemon is installed as a service.

(Those two statements are body text, not headings; I cite them by their words because
an earlier revision of this issue invented section names for them, which is precisely
the failure the "cite symbols, not line numbers" rule is meant to prevent.)

As packaged the mode is not merely unavailable — it cannot be made to work through
that service at all, while `ah agent fs status` continues to advertise it.

**The specification is incomplete here**, and the gap is the reason a packaging change
could silently remove a documented capability: the overview specifies the provider's
behaviour but says nothing about what the privileged daemon must be _able to do_ for
that provider to work — that mounts it creates must be observable by its clients. That
requirement exists only as an assertion in the client (`get_mounted_dataset_mountpoint`)
and as an unstated assumption in the unit file. **Proposed**: the daemon's contract
states that it installs mounts in the caller-visible mount namespace, and the packaged
unit is conformance-tested against it.

## Evidence

The service is denied system mounts by systemd, which says so itself:

```sh
$ systemd-analyze security ah-fs-snapshots-daemon.service | grep PrivateMounts
✓ PrivateMounts=    Service cannot install system mounts
```

The unit sets `PrivateMounts=no` explicitly, but also `ProtectSystem=strict` and
`ProtectHome=read-only`, and those require a mount namespace — so the effective state
is a namespaced service whose mounts do not propagate to callers. The daemon mounts
the clone inside that namespace; the client validates with bare `zfs mount`
(`get_mounted_dataset_mountpoint`) in its own namespace and correctly finds nothing.

The client's refusal is right and should not be relaxed: trusting a mountpoint it
cannot observe is exactly the confusion this check exists to prevent.

Running the daemon as an unprivileged user is not an alternative — ZFS on Linux
refuses the mount regardless of delegation:

```sh
$ zfs clone -o mountpoint=/tmp/ah-mountprobe $D@mountprobe $D/mountprobe
filesystem successfully created, but it may only be mounted by root
$ zfs get -H -o value mounted $D/mountprobe
no
```

(Delegation held `clone,create,destroy,mount,mountpoint,snapshot,userprop`.)

So ZFS cow-overlay requires a daemon that is **both** root **and** in the host mount
namespace. Today only `just start-ah-fs-snapshots-daemon` under sudo satisfies both;
the shipped service satisfies neither requirement simultaneously.

A second consequence worth noting: the error text tells the operator to "Start the
privileged filesystem snapshots daemon with `just start-ah-fs-snapshots-daemon` or
install and enable the ah-fs-snapshots-daemon system service". The second half of
that advice cannot fix this failure, and following it reproduces it.

## Suggested direction (optional)

The unit needs to be able to install mounts visible to clients. Options, with costs:

1. Give the clone root shared mount propagation for the unit (e.g. a `BindPaths=`
   entry for `/tmp/ah-zfs-clones` with shared propagation, or dropping the
   namespace-inducing hardening for that path only). Keeps the service model; needs
   care not to widen the sandbox generally.
2. Have the daemon mount in the initial mount namespace explicitly (`setns` into
   PID 1's mount namespace before mounting). Keeps the hardening; adds a privileged
   namespace transition that itself needs review.
3. Declare the service unsupported for cow-overlay and make provider selection say so
   — `ah agent fs status` currently scores ZFS 90 with `supports_cow_overlay: true`
   on a host where it cannot work, so the capability probe is reporting a capability
   the deployment does not have.

Whichever is chosen, (3)'s detection gap is worth fixing regardless: the probe should
establish that a daemon-made mount is _observable_, not just that ZFS exists. A test
that prepares a cow-overlay workspace through the installed service and asserts the
mount is visible would have caught this at packaging time.

## Related

- `specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Isolated per-agent workspaces", § "Cow-overlay"
- `crates/ah-fs-snapshots/src/zfs.rs` — `get_mounted_dataset_mountpoint`, `validate_daemon_clone_mountpoint_in`
- `crates/ah-fs-snapshots-daemon/src/operations.rs` — `validate_zfs_mount_root`

## Resolution

The service no longer runs in a private mount namespace. Option 1 of the suggested
direction was taken, after measuring the alternatives on systemd 257 (2026-10-07): every
filesystem-namespacing directive hides mounts from the host, `MountFlags=shared` included,
while non-namespacing hardening does not. `3ae3bbcda` ships units with only the latter
(guarded by `scripts/check-snapshot-daemon-units.sh`), and the NixOS module in the
`agent-harbor/nixpkgs` fork does the same (`6d0ed3755c41`), with a VM test asserting that a
mount made by the daemon is visible on the host. `specs/FS-Snapshots/FS-Snapshots-Overview.md`
§ "Mount Visibility" now states the requirement this issue found missing. Verified on
gpu-server-001: a cow-overlay ZFS clone made by the system service was mounted, used by a
sandboxed agent, and reaped by `ah branch rm`.
