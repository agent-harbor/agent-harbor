# How to Debug the FUSE Passthrough Cross-Process EIO Race

This guide is for contributors investigating a cross-process `EIO` on the
AgentHarborFS-FUSE HostFs backstore with kernel passthrough enabled.

## Background: which backends does the bench actually exercise?

`just bench-ah-ci` (sandbox mode) runs three projects — `lua`,
`synthetic-write`, `synthetic-read` — across the snapshot backends.
Status on Linux:

| `--fs-snapshots`                                  | Status | Notes                                                                                                                                                                                                |
| ------------------------------------------------- | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-git`                                          | ✅     | Plain git worktree, no daemon.                                                                                                                                                                       |
| `ah-zfs`                                          | ✅     | Daemon snapshot of a ZFS dataset.                                                                                                                                                                    |
| `ah-btrfs`                                        | ✅     | Daemon `btrfs subvolume snapshot`; the daemon then runs `chown` on the clone to the requesting peer's uid (read via `SO_PEERCRED`) so the sandbox's user-namespace UID mapping sees the right owner. |
| `ah-agentharborfs-fuse`                           | ✅     | InMemory-backstore FUSE mount via the daemon.                                                                                                                                                        |
| `ah-agentharborfs-interpose`                      | ✅     | LD_PRELOAD shim talking to a per-session `agentharborfs-daemon`.                                                                                                                                     |
| `ah-agentharborfs-fuse` with HostFs + passthrough | ✅     | Default-on as of commit `087411533`. Per-inode `Arc<BackingId>` sharing fixes the cross-process EIO race.                                                                                            |

The HostFs + passthrough configuration routes every read/write
straight through the kernel's `FUSE_PASSTHROUGH` to the backing file,
bypassing the userspace daemon on the hot path — a meaningful
performance win for parallel build workloads.

**Status:** as of commit `087411533` this is on by default
(`default_enable_passthrough = true`). This guide remains as the
reference for _how_ the race was tracked down, so the same
diagnostic chain can be reused for any future passthrough regression.

## Quick reproducer outside the cargo test harness

`scripts/ah-fuse-passthrough-repro.sh` runs the same 32×50 stress
workload as the cargo test but as plain bash, with each `cat`
wrapped in `strace`. The strace log of any failing iter is kept
under `/tmp/ah-fuse-repro-strace-FAIL_*.log` — invaluable when
debugging because the EIO surfaces at the `openat(2)` syscall, not
at `read(2)`.

```bash
# Start the checkout's daemon (passthrough is on by default); run as yourself
just restart-ah-fs-snapshots-daemon

# Mount HostFs at a known location
daemonctl fuse mount --backstore hostfs --hostfs-root /tmp/repro-backing \
    --mount-point /tmp/repro-mount --allow-other

# Reproduce
scripts/ah-fuse-passthrough-repro.sh
```

## How to reproduce the race

The integration test `crates/agentharborfs-fuse-host/tests/daemon_passthrough_tests.rs`
is the canonical reproducer. It stresses a daemon-mediated HostFs mount
with 32 subprocesses × 50 iterations of write → self-read → sibling-read.

1. Make sure the AgentHarborFS snapshots daemon is running:

   ```bash
   just clean-restart-ah-fs-snapshots-daemon
   ```

2. Passthrough is on by default. To compare against a run without it,
   restart the daemon with the kill switch, which the start script forwards
   through `systemd-run --setenv`:

   ```bash
   AGENTHARBORFS_FUSE_PASSTHROUGH=0 just restart-ah-fs-snapshots-daemon
   ```

   Confirm passthrough is on by grepping
   `/run/user/$UID/agentharborfsd/fuse-runtime/agentharborfs-fuse-host.log`
   for `enable_passthrough: true` and `Passthrough capability
negotiated with kernel`.

3. Run the stress, opting into the integration tier (it reconfigures
   the _running_ daemon's mount, so it's gated behind a flag and not
   picked up by the default `just test-rust`):

   ```bash
   AH_DAEMON_PASSTHROUGH_INTEGRATION=1 \
       AH_TEST_RESOURCE_GUARD=1 \
       cargo test --release -p agentharborfs-fuse-host --features fuse \
                  --test daemon_passthrough_tests -- --nocapture
   ```

   `dev-bin/cargo` admits this `cargo test` and selects the checkout's test
   snapshots daemon (`AH_DEV_MODE=1`), the one step 1 started. The start
   script computes that socket before it escalates, so run it as yourself
   (`just restart-ah-fs-snapshots-daemon`) rather than under `sudo`: as root,
   git may refuse the worktree and the daemon would bind the un-suffixed socket
   (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode").

4. If you set the kill switch, restore the daemon to the default state when
   done:

   ```bash
   just restart-ah-fs-snapshots-daemon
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

## Fixes that landed (race is fixed)

- **Drop `FOPEN_DIRECT_IO` from the passthrough open reply**
  (`5c9cc595e`). The combination triggered the kernel's
  alignment-required direct-IO path inside
  `fuse_passthrough_read_iter`, which returns `EIO` for any read
  whose offset/size aren't multiples of
  `FUSE_PASSTHROUGH_DIRECT_IO_SIZE` (512 on Linux 6.12).
- **Drop async `notify_inval_inode` after passthrough RELEASE**
  (`c15ff6989`). The burst of inval messages correlated with the
  failing window.
- **Share one `Arc<BackingId>` per inode across concurrent opens**
  (`087411533`). _This was the root cause._ A kretprobe on
  `fuse_inode_uncached_io_start` showed it returning `-EBUSY`
  (-16) on the failing opens — the kernel refuses to register a
  _second_ `struct fuse_backing` on an inode that already has a
  different one, because passthrough state is per-inode, not
  per-handle. The adapter now keeps a
  `HashMap<u64 /*ino*/, Arc<BackingId>>`; the first passthrough
  open allocates the backing via `FUSE_DEV_IOC_BACKING_OPEN` and
  inserts the Arc, subsequent opens of the same inode clone it.
  On each `RELEASE`, once the map holds the only remaining reference
  (`Arc::strong_count == 1`), the entry is removed, which drops the
  `BackingId` and closes the kernel backing via
  `FUSE_DEV_IOC_BACKING_CLOSE`.

## Diagnostic recipe that pinned down the root cause

The same chain of probes works for any future passthrough
regression. Assuming `just enable-bpf-debug-on-daemon` is active (it
installs a root-owned copy of `scripts/ah-tracefs-kprobe.sh` and prints its
path; the passwordless rule names that copy, never the checkout's file):

```bash
KPROBE=/usr/local/libexec/agent-harbor/bpf-debug-<workspace-id>/ah-tracefs-kprobe
sudo "$KPROBE" install fio  'r:fio fuse_file_io_open $retval'
sudo "$KPROBE" install fus  'r:fus fuse_inode_uncached_io_start $retval'
sudo "$KPROBE" install fcio 'r:fcio fuse_file_cached_io_open $retval'
sudo "$KPROBE" enable fio
sudo "$KPROBE" enable fus
sudo "$KPROBE" enable fcio

sudo "$KPROBE" pipe > /tmp/kprobe.log &
PIPE=$!
scripts/ah-fuse-passthrough-repro.sh 2>/tmp/repro.log
kill $PIPE

# Errors surface as negative `$retval`s.  Filter:
grep -E "fio:.*arg1=-" /tmp/kprobe.log
grep -E "fus:.*arg1=-" /tmp/kprobe.log
```

When the bug was active, every `fus = -16 (EBUSY)` lined up
one-to-one with `fio = -5 (EIO)` and with a SELF/SIB record in the
repro's failure log.

The `enable-bpf-debug-on-daemon` grant reads no memory, but it is a
debugging grant: remove it with `just disable-bpf-debug-on-daemon` when
the investigation ends. Until then every process running as you can use
it to

- read kernel addresses: an integer fetch of a pointer argument or
  return value (`$arg1:x64`, or `$retval` of a function that returns a
  pointer) prints a kernel address, which defeats KASLR;
- watch other users: `pipe` reads the system-wide
  `/sys/kernel/tracing/trace_pipe`, every event enabled there (by any
  tracing session, not only these probes) with the name and PID of the
  task that hit it, other users' processes included. The read consumes
  the events, so any other reader of the buffer loses them;
- see and change other kprobes: `list` prints every kprobe on the host,
  and `enable`, `disable` and `remove` act on any kprobe of the shared
  `kprobes` group by name;
- read the whole kernel log: `dmesg` runs as root, so
  `kernel.dmesg_restrict` does not apply.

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

These commands require root and BPF privileges, and they stay behind an
interactive `sudo`: with open arguments `bpftrace`, `perf`, `bpftool` and
`trace-cmd` run commands or read any file as root (`perf record -- /bin/sh`,
bpftrace's `cat()`), so a passwordless rule for them is a passwordless root
shell for every process running as the developer. `just
enable-bpf-debug-on-daemon` grants only the kprobe helper above (allowlisted
FUSE functions, no memory reads, with the disclosures listed above) and
`dmesg` without arguments. When an
investigation needs these tools, a human runs them, or the operator grants
the session broader rights for its duration — without them, the agent
debugging this will burn time guessing at code-level fixes that don't
address the underlying kernel-side issue.

## Lessons that apply to new daemon-backed backends

The fixes we shipped for `ah-agentharborfs-interpose` — `/dev` carveout,
runtime dir under `$XDG_RUNTIME_DIR`, `ProcessConfig::
agentharborfs_interpose_runtime_dir` so sandbox-core preserves the socket
dir across the `/run` tmpfs shadow, and a PID-aware shim reconnect
after `fork(2)` — are likely to be needed by any future daemon-backed
snapshot mode that exposes a per-session unix socket on Linux. When
adding such a mode, replicate the same coordination pattern with
sandbox-core's tmpfs shadows or you'll hit the same EIO-on-handshake
failure.
