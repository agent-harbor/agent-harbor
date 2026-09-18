<!--
Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# AgentHarborFS — FSKit Resource Management (macOS)

## Summary

Mounting an AgentHarborFS filesystem through Apple's FSKit allocates several
macOS-level resources per mount. Because FSKit routes user-space filesystems
through a **shared, SIP-protected system daemon (`fskitd`)**, an _unclean_
teardown of one mount does not merely leak that mount's resources — it can wedge
FSKit for **every** filesystem on the machine. This document is the concrete
macOS-FSKit realization of the abstract model in
[../Task-Resource-Management.md](../Task-Resource-Management.md): it enumerates
the FSKit resources, the precise ways they leak, and the defense-in-depth that
prevents, detects, and recovers from those leaks without a reboot.

The findings below were established empirically on macOS 26.5.1 (Tahoe) with the
AgentHarborFS FSKit extension.

## Assumptions

These are the observed macOS/FSKit behaviors the design depends on. They are
version-sensitive; re-validate on major macOS updates.

- **A1 — Resources per mount.** One AgentHarborFS FSKit mount allocates: (a) a raw
  `hdiutil` **disk-image attachment** exposing a `/dev/diskN` (+`/dev/rdiskN`)
  block device; (b) a **FileProvider-backed FSKit volume** served by an
  `AgentHarborFSKitExtension` process, recorded as a **mount registration** in
  `livefsd`'s settings file (`/Library/Application Support/livefsd/settings.plist`,
  a `mounts[]` entry keyed by `mountedOn` path, with a FileProvider domain
  UUID); (c) the **backing image file**; (d) the **mount-point directory**.
- **A2 — `fskitd` is shared, in-memory-authoritative, and SIP-protected.** It is
  launch-on-demand (it is not resident when idle), it holds the live mount
  registry **in memory** (and rewrites `settings.plist` from memory — editing
  the file while it runs is overwritten), and it **pins one descriptor per
  attached image**. It cannot be restarted with
  `launchctl kickstart -k system/com.apple.filesystems.fskitd` (SIP:
  "Operation not permitted"). It **death-monitors** extension processes.
- **A3 — Extension crash is handled; force-unmount is not.** If the
  `AgentHarborFSKitExtension` process is killed, `fskitd` detects the death and
  cleanly removes the registration (verified: kill → registration gone → remount
  succeeds). By contrast, a **forced unmount** of a _live_ FSKit mount
  (`umount -f` or `diskutil unmountDisk force`) reports success but does **not**
  tear the FileProvider volume down — it leaves a **zombie**: the mount stays in
  the registry and in `mount(8)`, and the device stays pinned.
- **A4 — Clean `umount` is the only correct teardown.** A plain
  `umount <mountpoint>` on a live mount removes the `livefsd` registration and
  releases the device — and it even **recovers a zombie** left by a prior forced
  unmount.
- **A5 — `killall` is the reboot-free reset.** `sudo killall fskitd` is **not**
  SIP-blocked (unlike `kickstart -k`). Because `fskitd` is launch-on-demand,
  after `killall` it stays down until the next FSKit operation; while it is down,
  edits to `settings.plist` **stick** (nothing rewrites them), and a fresh
  `fskitd` re-reads a clean registry and starts with zero pinned descriptors.
- **A6 — Boot reconciliation.** `livefsd` stamps its settings with the boot
  session UUID (`kern.bootsessionuuid`) and discards prior-session mounts on a
  new boot — so a genuine reboot also clears phantom registrations. (A logout or
  a shell restart is **not** a reboot; `fskitd`'s PID and `kern.boottime` are the
  authoritative check.)
- **A7 — Known fragility.** Third-party FSKit is fragile: a _hung_ volume
  operation can leave readers unkillable, and some macOS releases have shipped
  bugs affecting third-party FSKit extensions. `recover()` (killing `fskitd`) is
  therefore a **gated escalation**, not a routine step.

## 1. Resources and their ownership (mapping to R1–R3)

| Resource                              | Substrate identity (R3)                                                                                     | Created by                      | Freed by                              |
| ------------------------------------- | ----------------------------------------------------------------------------------------------------------- | ------------------------------- | ------------------------------------- |
| Backing image file                    | Path under the AH cache dir; per-mount ephemeral images use the `agentharborfs-fskit-<rand>` tempdir prefix | `hdiutil create` / provisioning | file delete (after detach)            |
| Disk-image attachment (`/dev/diskN`)  | Its `image-path` (under the AH cache dir) as reported by `hdiutil info -plist`                              | `hdiutil attach -nomount`       | `hdiutil detach` (after clean umount) |
| FSKit volume + `livefsd` registration | `mounts[]` entry keyed by `mountedOn` path; FileProvider domain UUID                                        | `mount -F -t AgentHarborFS`     | clean `umount <mountedOn>`            |
| Mount-point directory                 | Path under the AH cache dir                                                                                 | provisioning                    | `rmdir` after unmount                 |

Ownership follows [../Task-Resource-Management.md](../Task-Resource-Management.md):
each resource belongs to a branch/session; teardown is **children before
parents** — clean `umount` (registration) **before** `hdiutil detach` (device)
**before** deleting the backing file.

Discovery (R3) uses substrate-native inventory, not the DB: `hdiutil info -plist`
enumerates attachments by backing `image-path`; `mount(8)` and
`plutil -p …/livefsd/settings.plist` enumerate live mounts and registrations.
Because these are authoritative on their own, AH can reconstruct and reap FSKit
resources even with no database record.

## 2. Failure modes

- **F1 — Zombie registration → LiveFS 516.** A forced unmount (A3) leaves a
  `mounts[]` entry for a volume that is no longer really mounted. The next mount
  at that `mountedOn` path fails inside `fskitd` with
  `ReallyMountVolume … Failed to store the mount point in settings file!:
NSCocoaErrorDomain Code=516` ("file exists"). The fixed reusable test mount
  points (`fskit_mount`, `fskit_bump_mount`) are the usual victims.
- **F2 — Descriptor exhaustion → sandbox-init SIGTRAP.** Every leaked attachment
  keeps a `/dev/rdiskN` pinned in `fskitd` (A2). Once `fskitd` nears its
  `RLIMIT_NOFILE` (256 by default), it can no longer set up sandbox containers
  for the FS-module extensions it launches, and **every** FSKit mount — ours and
  Apple's own exfat/msdos probes — traps during sandbox init
  (`EXC_BREAKPOINT`/`SIGTRAP` in `_libsecinit_appsandbox`), while `fskitd` logs
  "Too many open files".
- **F3 — Phantom (fully-orphaned) registration.** A `mounts[]` entry whose
  `mountedOn` is not present in `mount(8)` at all (F1 followed by a detach, or a
  leaked attachment that was force-unmounted then removed). A clean `umount`
  cannot help ("not currently mounted"), and editing the file is overwritten
  (A2) — so only a reset (A5) or reboot (A6) clears it.
- **Not a failure mode: extension crash.** Per A3 this is handled by `fskitd`;
  it is explicitly _not_ a leak source.

## 3. Defense in depth

### 3.1 Prevention (never create a zombie)

The only sanctioned teardown is a **clean `umount <mountpoint>`** followed by
`hdiutil detach`. Forced unmounts are removed from every AgentHarborFS teardown path:

- `crates/agentharborfs/src/modes/fskit.rs` — the `FSKitMode` teardown retry loop is
  clean-`umount`-only and **refuses to force-unmount**; on exhaustion it returns
  an error so the caller can escalate to a reset (§3.4) rather than silently
  zombifying the mount point. The best-effort `Drop` guard uses clean `umount`.
- `crates/ah-cli/src/system.rs` — `ah system unmount-fskit` is clean-only.
- `scripts/detach-cache-image-attachments.sh` and
  `scripts/cleanup-leaked-fskit-attachments.sh` — the cleanup sweeps clean-`umount`
  before detach (never `umount -f` / `diskutil unmountDisk force`).

A killed process cannot run teardown at all; §3.4 covers that residue.

### 3.2 Association & discovery (R3)

Ephemeral per-mount images live in `agentharborfs-fskit-<rand>` tempdirs; reusable test
images live at known paths under the AH cache dir. The sweeps enumerate leaked
attachments by matching `image-path` under the cache dir via `hdiutil info
-plist` — catching attachments that are _attached but not mounted_ and hence
invisible to `mount(8)`.

**Collision note.** The `livefsd` registry is keyed by the `mountedOn` _path_, so
a phantom (F3) at a **fixed** path blocks future mounts there. Production
`FSKitMode` mounts already use **unique** per-mount tempdir paths, which
side-steps collision entirely; only the fixed reusable **test/dev** mount points
were exposed to F1/F3. Unique paths do **not**, however, address F2 (exhaustion)
— leaked attachments still accumulate — so they are a complement to, not a
replacement for, §3.4.

**Dynamic-path resolution (the fix).** The reusable test/dev mounts no longer live
at fixed paths. Each provisioning allocates a **unique per-mount path** under a
base dir (`~/.cache/agent-harbor/fskit_mounts/mount-<discriminator>` for the
InMemory mount, `…/fskit_bump_mounts/…` for BumpAllocator) so a phantom left at a
prior path can never sit on the path a fresh mount is allocated — the fixed-path
collision class is eliminated by construction. Because the path is now dynamic,
consumers discover the **current** mount through a small **"current mount pointer"
file** (`~/.cache/agent-harbor/fskit_mount.current`,
`…/fskit_bump_mount.current`) that `create-test-filesystems.sh` writes after each
mount, rather than a hard-coded path. Resolution order is: the pointer target if
it still exists → the legacy fixed path if a pre-M6 mount is present → nothing.
A stale (target vanished) or missing pointer is handled by that fallback, so
existing consumers that read `FSKIT_MOUNT_POINT` / the well-known
`~/.cache/agent-harbor/fskit_mount` path keep working unchanged.

The path-allocation + discovery logic is factored as a pure, deterministically
testable resolver in `crates/ah-fs-snapshots/src/fskit_mount_paths.rs`
(`allocate_unique_mount_path`, `write_pointer`/`read_pointer`,
`resolve_current_mount_point`) — proven without a live FSKit mount — and mirrored
in `scripts/test-filesystems-config.sh` (`allocate_fskit_mount_point`,
`write_fskit_mount_pointer`, `resolve_fskit_mount_point`). The Rust FSKit
provider's `discover_existing_fskit_mount` consults the pointer before the legacy
fixed path.

### 3.3 Detection

`scripts/reset-fskitd.sh --check` reports whether a reset is warranted:

- **Phantom count** — `settings.plist` `mountedOn` entries whose path is not in
  `mount(8)`.
- **Descriptor pressure** — `fskitd`'s open-descriptor count vs. a threshold
  approaching `RLIMIT_NOFILE`.

### 3.4 Recovery — the reboot-free reset (`recover()`)

When detection confirms a wedge, `scripts/reset-fskitd.sh` performs the validated
reset (A5), **self-gated** so it is safe to call unconditionally:

1. Refuse if any **live** AgentHarborFS mount is present (unmount those cleanly
   first — killing `fskitd` under a live mount risks a stuck mount, A7).
2. `sudo killall fskitd` (permitted under SIP; `fskitd` is launch-on-demand).
3. While it is down, clear the now-stale `livefsd` registry (the edit sticks).
4. Reclaim the now-unpinned attachments via the detach sweep.
5. The next FSKit mount respawns a fresh `fskitd` against a clean registry, with
   zero pinned descriptors — curing both F1/F3 and F2.

`cleanup-test-filesystems.sh` escalates to this instead of instructing a reboot;
`just reset-fskitd` exposes it directly.

### 3.5 Privileged-daemon integration (planned)

`recover()` belongs in the local privileged daemon (`ah-fs-snapshots-daemon`,
per [../Task-Resource-Management.md](../Task-Resource-Management.md) §7), which
already runs as root. A gated `ResetFskit` operation (appended to the SSZ
`Request` union to preserve byte-stable selectors) reimplements §3.4 in Rust
(detect → refuse-if-live → `killall fskitd` → clear registry → reclaim), invoked
by the FSKit teardown-failure path and surfaced as `ah system reset-fskitd`. It
is confirmed-exhaustion-gated by default, with a `--force` operator override, and
logs every reset.

## 4. Operator surface

- `just reset-fskitd [--check|--force]` → `scripts/reset-fskitd.sh`.
- `just cleanup-leaked-fskit-attachments`, `just cleanup-test-filesystems`
  (which escalates to the reset when warranted).
- Diagnostics: `hdiutil info -plist`; `plutil -p
"/Library/Application Support/livefsd/settings.plist"`;
  `log show --predicate 'process == "fskitd"'` (look for `ReallyMountVolume` /
  `Code=516` / "Too many open files"); `pgrep fskitd` + `sysctl kern.boottime`
  to confirm whether a _real_ reboot happened.

## Rationale

- **Clean-`umount`-only, refuse to force.** Forcing was empirically shown to
  _create_ the zombie it appears to clean (A3); a silent zombie poisons the mount
  point (F1) and pins a descriptor (F2), which is strictly worse than a returned
  error that triggers a proper reset. So the teardown prefers a loud failure over
  a quiet corruption.
- **`killall`, not `kickstart`.** SIP blocks the "clean" restart but not the
  kill; the kill is the only in-session lever that clears `fskitd`'s in-memory
  registry (editing the file cannot, A2). It resolves F1/F3 _and_ F2 in one step.
- **Gate the reset on confirmation and on no-live-mounts.** `killall fskitd` is
  disruptive (it drops every FSKit mount) and, against a _hung_ mount, risky
  (A7). Acting only on confirmed exhaustion/phantoms, and never over a live
  mount, keeps a recovery tool from becoming a footgun.
- **Unique paths are a complement, not the cure.** They remove the F1/F3
  collision but not the F2 exhaustion — the reason the abstract model asks for a
  provider `recover()` in addition to good naming.
- **Discovery via `hdiutil info` / the registry, not the DB.** These substrate
  inventories are authoritative on their own (R3), so FSKit resources are
  reclaimable even with no database record — the property the parent spec
  requires of every provider.

## Cross-links

- [../Task-Resource-Management.md](../Task-Resource-Management.md) — the abstract
  resource-lifecycle model this spec instantiates (R1–R3, reaper, `recover()`).
- [AgentHarborFS-FsKit-Adapter.md](AgentHarborFS-FsKit-Adapter.md) — the FSKit adapter
  operations and volume mapping.
- [AgentHarborFS-Backing-Storage-Lifecycle.md](AgentHarborFS-Backing-Storage-Lifecycle.md)
  — backing storage, resource pooling, and the mount-lifecycle overview.
- [Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md) —
  the cloud instantiation of the same invariants.
