# Bench Follow-up Bugs (2026-06-02)

Four issues surfaced when running the full bench-nim matrix with
warmup + multiple runs on the post-Milestone-5 codebase. Investigated
sequentially with the same pattern as the 2026-06-01 milestone work:
impl agent (no commits) → review agent (verifies + commits).

## Issue 1 — Interpose snap=taken regression in multi-cell matrix

**Status:** INCONCLUSIVE (could not reproduce on healthy disk)

**Symptom.** `sandbox-agentharborfs-interpose / snap=taken` failed at 569ms
in the full matrix (csources-clone phase elapsed=4ms = ghost-state
pattern) but passed solo at 255s OK on a freshly-restarted daemon.
Initial hypothesis was that run order matters — back-to-back cells
on the same daemon trigger the failure.

**Re-test (2026-06-02).** After destroying the 1 TB host-home ZFS
snapshot that had filled the disk and restarting the daemon on the
healthy disk, re-ran the matrix:

```
sandbox-zfs                  snap=none       262637ms (OK)
sandbox-agentharborfs-fuse         snap=none       375386ms (OK)
sandbox-agentharborfs-interpose    snap=none       412383ms (OK)
sandbox-zfs                  snap=taken      749961ms (OK)
sandbox-agentharborfs-fuse         snap=taken      325742ms (OK)
sandbox-agentharborfs-interpose    snap=taken      350762ms (OK)
```

Interpose snap=taken passed at 350s. No ghost-state pattern.

**Conclusion.** The earlier failure correlated with disk pressure
(host fs at 100% from the 1 TB rogue snapshot). The bench can't
reliably distinguish "real state leak" from "I/O errors masked as
ghost state" when the underlying fs is full. Closing without a
specific code fix; the daemon-state-leak hypothesis remains
plausible but unverified.

**Follow-up signals to watch.**

- If the multi-cell failure recurs without disk pressure, re-open
  with daemon log capture of the failing csources-clone phase.
- The matrix as run today excluded btrfs (the test loopback is
  currently mounted RO at `~/.cache/agent-harbor/btrfs_mount` —
  separate cleanup task, unrelated to interpose).

**Commits:** none (no code change required)

## Issue 2 — AgentHarborFS-FUSE snapshot-usage marker missing from bench

**Status:** OPEN (the FUSE `snap=taken` cell does not yet report integer
`used` and `referenced`)

**Symptom.** Bench JSON for `sandbox-agentharborfs-fuse / snap=taken` has
`phase_snap_usage_keys=[]` even though Milestone 3
(commit `12ecb5c44`) wired `snapshot_usage` via the new SnapshotInfo
RPC. Other backends (btrfs, ZFS, interpose) emit 5 phase markers
(all currently with `used=None` for separate reasons); FUSE emits
zero. That means `ah agent fs snapshot` succeeds for FUSE but
doesn't print the `snapshot-usage:` line at all.

**Hypothesis.**

- `ah agent fs snapshot`'s SnapshotResult.usage path may fail
  silently for FUSE — `take_snapshot` calls `provider.snapshot_now`
  then `provider.snapshot_usage`, and the latter has a panic-or-
  early-return path that prevents the print.
- OR the `snapshot-usage:` print line itself is gated on something
  FUSE doesn't satisfy.

**Acceptance criteria.**

- Manual repro inside a FUSE sandbox: `ah agent fs snapshot --label
X` should print BOTH `snapshot:<id>` and `snapshot-usage:id=<id>
used=<bytes|-> referenced=<bytes|-> captures_content=1`.
- Unit test in `crates/ah-fs-snapshots/src/agentharborfs.rs` that mocks
  the SnapshotInfo RPC response and asserts the FUSE
  `snapshot_usage` returns non-None bytes when the RPC returns
  non-zero counts.
- bench-nim FUSE snap=taken cell's JSON shows non-empty
  `phase_snap_usage` with `used: <int>, referenced: <int>,
captures_content: true`.

**Commits:** _populated after commit_

**Root cause (2026-06-02).** Same class as the M1 interpose env-fallback:
`ah agent fs snapshot` runs in a fresh process whose `AgentHarborFsProvider`
session table is empty. For interpose mode commit `0139f6092` added
`try_snapshot_via_interpose_env`; FUSE had no equivalent fallback, so
`provider.snapshot_now` failed with "Unknown AgentHarborFS workspace cleanup
token: ...", the CLI returned non-zero, and the bench's `ah_snapshot`
helper logged a (invisible) `fail rc=1` without ever printing the
`snapshot-usage:` line.

**Fix.** Add `try_snapshot_via_fuse_env(exec_path, label)` next to the
interpose fallback. Walks up from `exec_path` looking for
`.agentharborfs/control`; on hit, builds a `fuse::ControlClient`, calls
`snapshot_create(label, AGENTHARBORFS_BRANCH_ID)`, and returns a
SnapshotRef populated with `META_MOUNT_ROOT` so the downstream
`snapshot_usage` probe (M3) can find the control endpoint. Wired
into the same Err branch as the interpose fallback.

**Verified.** Manual smoke test from inside a FUSE sandbox:

```
$ ah agent fs snapshot --label fuse-smoke
snapshot:0000019e88d737be0000000000000002
snapshot-usage:id=0000019e88d737be0000000000000002 used=- referenced=- captures_content=1
```

Both lines now emit; `captures_content=1` confirms FUSE-path (vs
interpose's `=0`). `used=-` and `referenced=-` fail the third acceptance criterion: the
SnapshotInfo RPC does not return bytes through this discovery path.

**Remaining.** `snapshot_usage` for a snapshot taken through
`try_snapshot_via_fuse_env` returns integer `used_bytes` and
`referenced_bytes` from the SnapshotInfo RPC, and reports a failed RPC as a
failed measurement, not as an unavailable one. The bench marks the FUSE
`snap=taken` cell failed when either value is missing, and the issue closes
when that cell's JSON carries both integers.

Status: the marker emits; the byte counts are still to do.

## Issue 3 — ZFS provider in-sandbox `zfs list` returns no bytes

**Status:** DONE

**Symptom.** Bench JSON for `sandbox-zfs / snap=taken` has 5 phase
markers (correct) but all show `used: None, referenced: None`. The
same `zfs list -t snapshot ... -H -p -o used,referenced` command
returns valid numbers when run from the HOST shell. So the shell-out
fails inside the sandbox.

**Hypothesis.** ZFS requires ZFS-level user permissions or the `zfs`
CLI itself may not be on the sandbox's PATH (Nix pathing). Either
the user doesn't have zfs delegated perms in the test setup, or the
sandbox strips the zfs binary from PATH.

**Acceptance criteria.**

- Repro: `ah agent sandbox --fs-snapshots zfs ... -- which zfs && zfs
list ...` from inside a sandbox shows the failure mode.
- Fix: route `zfs list` through the privileged daemon (same pattern
  as `Request::SnapshotZfs`), via a new `Request::ZfsListSnapshot
{ snapshot_id }` + handler. Mirror the M4 `QgroupShowBtrfs` shape.
- bench-nim ZFS snap=taken cell's JSON shows real `used` +
  `referenced` byte values.

**Commits:** _populated after commit_

**Root cause confirmed (2026-06-02).** Inside the sandbox, `zfs list`
runs but reports "no datasets available" because the unprivileged
user lacks ZFS-delegated perms on the test dataset. The direct
shell-out in `ZfsProvider::snapshot_usage` returns success-with-
empty-stdout, which the parser surfaces as `used=None`.

**Fix.** Add `Request::ZfsListSnapshot { snapshot_id }` →
`Response::ZfsSnapshotUsage((used, referenced))` to the
ah-fs-snapshots daemon. Handler shells out to `zfs list -t snapshot
... -H -p -o used,referenced` as root and parses the two-int reply.
Dispatch validates the snapshot id's dataset prefix against the
same `--allowed-zfs-dataset` allowlist used by `Request::SnapshotZfs`
so this RPC doesn't widen the host-side query surface.

Provider wires the fallback: try direct shell-out first (works for
host-shell / integration-test invocations); on any failure mode
(non-zero exit, empty stdout, unparseable), route through the
daemon. Notes string carries both failure summaries on the
double-failure path for diagnosability.

**Verified.** Bench-nim ZFS snap=taken cell now reports
`referenced=557 MB` (real bytes) instead of `--`. `used=0` is
correct ZFS semantics — identical-to-dataset snapshots have zero
exclusive bytes until something changes between snapshots.

Status: PASS — proceeding to commit.

## Issue 4 — btrfs quotas sudoers (configuration, not code)

**Status:** DONE

**Symptom.** `btrfs quota enable <mount>` + `btrfs quota rescan -w
<mount>` need root, but the existing sudoers drop-in for daemon
scripts doesn't cover them. The bench's btrfs cells silently report
`used=None` because qgroups aren't enabled.

**Hypothesis.** Simplest fix is to extend the
`scripts/manage-agent-iteration-sudoers.sh` drop-in to cover
`/usr/bin/btrfs` (or wherever it is in Nix), restricted to the
`quota enable|rescan` subcommands. Or wire `btrfs quota enable`
into the daemon's start-script (which already has passwordless
sudo).

**Acceptance criteria.**

- Modified sudoers drop-in (or daemon start-script) lets the bench
  ensure qgroups are enabled without interactive sudo.
- `just clean-restart-ah-fs-snapshots-daemon` runs end-to-end
  without prompting.
- bench-nim btrfs snap=taken cell's JSON shows real bytes.

**Commits:** _populated after commit_

**Fix.** Wired `btrfs quota enable` + `btrfs quota rescan -w` into
`scripts/start-ah-fs-snapshots-daemon.sh` just after the
test-filesystems-config source. The start script already runs under
passwordless sudo (via the agent-iteration drop-in), so this piggy-
backs on existing perms — no new sudoers entry needed. Idempotent
(re-enabling on already-enabled fs is a no-op + warning, swallowed
with `|| true`).

**Verified.** After daemon restart:

```
sandbox-btrfs snap=taken 332084ms (OK) disk=-- snap_used=80.0 KB
  csources-clone: {used: 16384, referenced: 155054080, captures_content: True}
  ...
```

Status: PASS — proceeding to commit.
