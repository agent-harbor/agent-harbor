# How to Debug the FUSE Passthrough Cross-Process EIO Race

This guide is for contributors investigating why the AgentFS-FUSE
HostFs backstore reverts to `enable_passthrough = false` by default
and what it takes to flip it back on safely.

## Background: which backends does the bench actually exercise?

`just bench-ah-ci` (sandbox mode) runs three projects — `lua`,
`synthetic-write`, `synthetic-read` — across the snapshot backends.
Status on Linux:

| `--fs-snapshots`                            | Status | Notes                                                                                                                                                                                                |
| ------------------------------------------- | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-git`                                    | ✅     | Plain git worktree, no daemon.                                                                                                                                                                       |
| `ah-zfs`                                    | ✅     | Daemon snapshot of a ZFS dataset.                                                                                                                                                                    |
| `ah-btrfs`                                  | ✅     | Daemon `btrfs subvolume snapshot`; the daemon then runs `chown` on the clone to the requesting peer's uid (read via `SO_PEERCRED`) so the sandbox's user-namespace UID mapping sees the right owner. |
| `ah-agentfs-fuse`                           | ✅     | InMemory-backstore FUSE mount via the daemon.                                                                                                                                                        |
| `ah-agentfs-interpose`                      | ✅     | LD_PRELOAD shim talking to a per-session `agentfs-daemon`.                                                                                                                                           |
| `ah-agentfs-fuse` with HostFs + passthrough | ❌     | Cross-process EIO race under concurrency.                                                                                                                                                            |

The HostFs + passthrough configuration would route every read/write
straight through the kernel's `FUSE_PASSTHROUGH` to the backing file,
bypassing the userspace daemon on the hot path — a meaningful
performance win for parallel build workloads. It is wired end-to-end
but disabled by default in `agentfs-core/src/config.rs::default_enable_passthrough`
pending the fix described below.

## Quick reproducer outside the cargo test harness

`scripts/ah-fuse-passthrough-repro.sh` runs the same 32×50 stress
workload as the cargo test but as plain bash, with each `cat`
wrapped in `strace`. The strace log of any failing iter is kept
under `/tmp/ah-fuse-repro-strace-FAIL_*.log` — invaluable when
debugging because the EIO surfaces at the `openat(2)` syscall, not
at `read(2)`.

```bash
# Opt the daemon into passthrough
touch /tmp/ah-fuse-enable-passthrough
sudo scripts/stop-ah-fs-snapshots-daemon.sh
sudo scripts/start-ah-fs-snapshots-daemon.sh

# Mount HostFs at a known location
daemonctl fuse mount --backstore hostfs --hostfs-root /tmp/repro-backing \
    --mount-point /tmp/repro-mount --allow-other

# Reproduce
scripts/ah-fuse-passthrough-repro.sh
```

## How to reproduce the race

The integration test `crates/agentfs-fuse-host/tests/daemon_passthrough_tests.rs`
is the canonical reproducer. It stresses a daemon-mediated HostFs mount
with 32 subprocesses × 50 iterations of write → self-read → sibling-read.

1. Make sure the AgentFS snapshots daemon is running:

   ```bash
   just clean-restart-ah-fs-snapshots-daemon
   ```

2. Opt the running daemon into passthrough. The daemon scrubs most
   environment variables under `sudo`, so the start script reads a
   sentinel file on disk and forwards it through `systemd-run
--setenv`:

   ```bash
   touch /tmp/ah-fuse-enable-passthrough
   sudo /path/to/repo/scripts/stop-ah-fs-snapshots-daemon.sh
   sudo /path/to/repo/scripts/start-ah-fs-snapshots-daemon.sh
   ```

   Confirm passthrough is on by grepping
   `/run/user/$UID/agentfsd/fuse-runtime/agentfs-fuse-host.log`
   for `enable_passthrough: true` and `Passthrough capability
negotiated with kernel`.

3. Run the stress, opting into the integration tier (it reconfigures
   the _running_ daemon's mount, so it's gated behind a flag and not
   picked up by the default `just test-rust`):

   ```bash
   env -u AH_DEV_MODE \
       AH_DAEMON_PASSTHROUGH_INTEGRATION=1 \
       AH_TEST_RESOURCE_GUARD=1 \
       cargo test --release -p agentfs-fuse-host --features fuse \
                  --test daemon_passthrough_tests -- --nocapture
   ```

4. Restore the daemon to the default state when done:

   ```bash
   rm /tmp/ah-fuse-enable-passthrough
   sudo /path/to/repo/scripts/stop-ah-fs-snapshots-daemon.sh
   sudo /path/to/repo/scripts/start-ah-fs-snapshots-daemon.sh
   ```

## What the failure looks like

A failing run prints something like:

```
subprocess 28 exited with code 13; stderr:
cat: /tmp/.../subproc_deps/p29_i11.dat: Input/output error
sibling read p28 i12: got '' want p29i11

subprocess 0 exited with code 12; stderr:
sibling read p0 i40: /tmp/.../subproc_deps/p1_i39.dat never appeared
...
```

The pattern is: **one** process hits a literal `EIO` on a passthrough
read of a sibling-written file; that process exits, its sibling
producer falls behind, and the other 31 then time out polling for
files that never appear. Userspace FUSE-host logs are clean during
the failing run (no `WARN`/`ERROR`), which is the strongest evidence
that the `EIO` originates in the kernel rather than the adapter.

## Fixes already landed

- **Drop `FOPEN_DIRECT_IO` from the passthrough open reply**
  (`5c9cc595e`). The combination triggered the kernel's
  alignment-required direct-IO path inside
  `fuse_passthrough_read_iter`, which returns `EIO` for any read
  whose offset/size aren't multiples of
  `FUSE_PASSTHROUGH_DIRECT_IO_SIZE` (512 on Linux 6.12).
- **Drop async `notify_inval_inode` after passthrough RELEASE**
  (`c15ff6989`). strace showed the EIO surfacing at `openat(2)`
  during the open dispatch, and the only correlating signal was
  the burst of `notify_inval_inode` traffic from this hook.
  Removing it took the failure rate from ~100 % at low iterations
  down to a fresh-mount-only flake at higher iterations.
- **Fresh `fs::metadata` in `getattr_in_branch`** for HostFs-backed
  nodes (`refresh_node_backing_size_if_passthrough`). Covers
  cross-process size visibility without depending on async inval.

## What still doesn't work

The 32-process stress still fails on **fresh mounts** specifically:

- 10 consecutive fresh-mount runs → 0/10 pass; 1–4 real
  `openat(2) = -1 EIO` per run, the remaining failures cascade
  from those.
- 15 consecutive runs on the **same warm mount** (reusing the
  existing FUSE-host process) → 15/15 pass.
- 1- and 2-process variants pass cleanly even on fresh mounts.

So the residual race is concurrency × mount-cold-state. We've
ruled out:

- The earlier `fuse_make_bad`/`inode_wrong_type` hypothesis (no
  `make_bad_inode` events in `function_graph` traces).
- Backing-filesystem-same-as-FUSE-mount (race persists even when
  backing is on ZFS and FUSE mount on tmpfs — different superblocks).
- Userspace `try_passthrough_open` failures (debug logs show every
  open successfully reaches `passthrough enabled`).
- The async inval being responsible (already removed — the residual
  flake is independent of it).

## Next investigation step: BPF probes

The recommended next step is kernel-side tracing. Run the
reproducer with these probes attached:

```bash
# Identify whether — and how — the kernel marks FUSE inodes bad.
sudo bpftrace -e 'kprobe:fuse_make_bad { @[ustack] = count(); }'

# Catch the exact failure return inside the passthrough read path.
sudo bpftrace -e '
    kretprobe:fuse_passthrough_read_iter
    /retval < 0/
    { printf("EIO from PT read: %d\n", retval); }
'

# Confirm every passthrough open succeeds (some silent ioctl failure
# would silently disable passthrough on a per-handle basis).
sudo perf probe --add 'fuse_backing_open%return ret'
sudo perf record -e probe:fuse_backing_open__return -aR -- sleep 30
```

These commands require root and BPF privileges; on this project we
gate them behind a narrow sudoers drop-in similar to the one created
by `just enable-agent-iteration-on-daemon`. Land that drop-in (with
NOPASSWD entries for the specific `bpftrace`, `perf`, `bcc` paths)
before resuming this work — without it, the agent debugging this
will burn time guessing at code-level fixes that don't address the
underlying kernel-side issue.

## Lessons that apply to new daemon-backed backends

The fixes we shipped for `ah-agentfs-interpose` — `/dev` carveout,
runtime dir under `$XDG_RUNTIME_DIR`, `ProcessConfig::
agentfs_interpose_runtime_dir` so sandbox-core preserves the socket
dir across the `/run` tmpfs shadow, and a PID-aware shim reconnect
after `fork(2)` — are likely to be needed by any future daemon-backed
snapshot mode that exposes a per-session unix socket on Linux. When
adding such a mode, replicate the same coordination pattern with
sandbox-core's tmpfs shadows or you'll hit the same EIO-on-handshake
failure.
