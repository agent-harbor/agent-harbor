# Cargo target disk policy

The dev shell relocates Cargo's build output out of every worktree into one
shared root:

```
${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>
```

`<workspace-id>` is the first 16 hex of the sha256 of the canonical checkout
path (`nix/devshell.nix`). Sharing is the point — it is what makes a new
worktree cheap — and it is also why this root has no natural size and why a
single checkout can fill a host that no individual worktree looks large on.

This file states what bounds it, what does not, and who is allowed to delete
what. It exists because "there is a disk pre-flight, so this is handled" is an
easy and wrong conclusion: the pre-flight refuses to _start_ a run on a full
disk, which is not the same as anything preventing the disk from filling.

## Measured, 2026-09-23

Numbers matter here more than the prose, because every rule below is a
judgement about a ratio.

| quantity                                           | value                             |
| -------------------------------------------------- | --------------------------------- |
| worktrees sharing the root (`git worktree list`)   | 50                                |
| hash directories under the root                    | 2                                 |
| `du -sh` whole root                                | 324 GB                            |
| `du -sh` this checkout's hash (`f29b3676d3d00311`) | 289 GB                            |
| — of which `debug/deps`                            | 239 GB (83%)                      |
| — of which `debug/incremental`                     | 47 GB (16%)                       |
| — of which `debug/build` + `debug/examples`        | 1.5 GB                            |
| `du -sh` the other hash (`35074382290185b5`)       | 35 GB                             |
| `df -h /`                                          | 1.9 T, ~130 G available, 93% used |

Growth, same day: the root went from roughly 127 GB to 324 GB in the course of
a single campaign afternoon. That rate — order 100 GB/day under agent-driven
load — is what any ceiling has to be chosen against.

**`deps/` is the problem, `incremental/` is the famous one.** The incident
everyone remembers was 117 GB of `debug/incremental` and 122 MB free. Today
`incremental/` is 16% of this checkout's hash and `deps/` is 83%. A sweep aimed
only at `incremental/` reclaims a sixth of the space.

## The policy

### 1. The root is bounded by free space, not by its own size

What breaks a build is free space on the volume, and `du` over a root this
size costs minutes — which is the worst thing to spend when the disk is already
full. `df` is instant and measures the thing that actually matters.

This section originally ruled out any GB ceiling on the root. The 2026-11-05
incident (§ 6) showed that a floor alone is reached too late on a fast-growing
host, so the root now also has a size cap, enforced by the LRU sweep in § 6.
The floor stays the primary signal: below it, the sweep stops honouring idle
age.

Three thresholds, in the order you meet them:

| free space    | what happens                                                                                                                                  |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| below 100 GiB | **sweep.** Roughly a day's headroom at the observed growth rate. This is routine maintenance, not an emergency.                               |
| below 20 GiB  | `scripts/run-test-suite.sh` refuses to start, `exit 78`. Overridable with `AH_TEST_MIN_FREE_DISK_GB`, but the override does not create space. |
| below ~0      | builds fail with truncated object files and opaque linker errors, not with a disk error.                                                      |

The 100 GiB line is wired in, not just written down:

```bash
just sweep-cargo-target --free-floor-gb=100          # escalates only if needed
just sweep-cargo-deps --days=14 --dry-run            # then --apply
```

`--free-floor-gb` is a no-op above the floor, so it is safe to run from a habit
or a pre-run hook.

### 2. Per-hash directories are retained until their checkout is gone AND they are cold

`sweep-cargo-target.sh --orphans` removes a `<workspace-id>` directory when it
belongs to no checkout the script can see **and** nothing in it has been
written for `--orphan-age-days` (default 14).

**Read this before using `--orphans`.** The ownership test enumerates
`git worktree list` for the repository you are standing in. A checkout of the
same project that is a _separate clone_ is invisible to it and is classified as
unowned. That is not hypothetical here:

- `35074382290185b5` is `/Users/zahary/ah/dev/agent-harbor` — a live checkout,
  35 GB, **not** a worktree of this repository.
- Run from this checkout, `--orphans` classifies it as having no reachable
  owner. The only thing standing between it and deletion is the 14-day idle
  test, which it currently passes (it was written within the last fortnight).

So: `--orphans` is safe as long as the age test holds, and the age test is
load-bearing rather than belt-and-braces. Do not lower `--orphan-age-days` on a
host with sibling clones, and do not run `--orphans` at all if you cannot say
which checkouts on the host own which hashes. Check first:

```bash
# Which checkout does a hash belong to?
printf '%s' /path/to/checkout | shasum -a 256 | cut -c1-16
```

As of this writing **both** hash directories are owned by live checkouts, so
there is nothing for `--orphans` to reclaim. The rule exists for when that
stops being true; it is not a way to free space today.

### 3. Unbounded growth is NOT accepted, and hand-sweeping is NOT the plan

Two blind spots made "just run the sweeper" untrue in exactly the situations
that matter. Both are now closed in `scripts/sweep-cargo-target.sh`; see that
script's header for the mechanism.

**The 24-hour blind spot.** The default prunes incremental sessions older than
24h, which spares precisely the sessions a just-finished run wrote. Measured:
`--orphans --dry-run` reported 0 GB reclaimable against a 289 GB root, because
everything in it had been written that day. `--free-floor-gb=N` now drops the
age gate to zero automatically when free space is below the floor — the one
moment when giving up a warm cache is obviously the right trade.

**Abandoned `-working` sessions.** A crate directory containing an
`s-*-working` session is skipped entirely, because rustc is writing it. But
only the rustc that created a `-working` session ever removes it, so a killed
build leaves one behind permanently, and it then shields that crate's finalized
sessions from _every future sweep_. Measured: three such sessions, 6.5 hours
old, with no rustc process alive anywhere on the host. Under the
`--free-floor-gb` escalation these are now collected once they are older than
`--working-age-hours` (default 12).

### 4. Stray test binaries are part of the disk story

A test binary that outlives its run pins the `deps/` artifact it was exec'd
from and can hold a `-working` session open, so a sweep silently reclaims less
than it reports as available. Because the root is shared, a straggler from any
one of the 50 worktrees is a straggler for all of them. Observed: two
`ah_proc_contain` fixture processes with an elapsed time of 1 day 22:58.

```bash
just reap-orphan-test-binaries          # report (default; never kills)
just reap-orphan-test-binaries --kill   # terminate, after reading the report
```

The reaper decides from the parent chain, not from elapsed time — see
`scripts/reap-orphan-test-binaries.sh`. That matters because a full
`cargo nextest run --workspace` here has been observed running 75+ minutes, and
any elapsed-time threshold low enough to catch a stray promptly is also low
enough to kill a healthy suite.

### 5. `debug/incremental` is kept — as a cache that is reclaimed under pressure

Measured 2026-09-23 on `ah-core` (55,611 lines of source, 12 workspace
dependencies), rebuilding after a single-function edit in the real shared
target dir. Steady state, three consecutive measured builds per arm, the first
build after each toggle discarded:

| build                                  | `CARGO_INCREMENTAL=0` | `CARGO_INCREMENTAL=1` |
| -------------------------------------- | --------------------- | --------------------- |
| `cargo build -p ah-core --lib`         | 6s, 7s, 6s            | 3s, 2s, 2s            |
| `cargo build -p ah-core --all-targets` | 9s, 9s, 9s            | 4s, 4s, 4s            |

Roughly a 2x speedup on the edit-rebuild loop, for 47 GB. **Decision: keep
it.** Turning it off reclaims 16% of this checkout's hash while giving up the
iteration loop entirely, and the same 16% is now reclaimable on demand via
`--free-floor-gb` without giving up anything permanently. The 83% in `deps/` is
where the disk actually goes, and `sweep-cargo-deps` is the tool for it.

Two measurements complicate that, and are recorded rather than smoothed over:

- **The cache does not travel between worktrees.** `ah-core` alone owns **10**
  separate incremental crate directories in this one root, 2.3 GB in total.
  Each build unit hashes to its own directory, so 50 worktrees do not share one
  cache; they accumulate parallel copies of it.
- **Most sessions are never reused.** 627 of 840 crate directories (75%) hold
  exactly one finalized session — compiled once, cache written, never read
  again. Only 211 (25%) show evidence of a second compilation. This is a proxy,
  not a proof (rustc garbage-collects its own old sessions), but it points the
  same way as the figure above.

Both say the same thing: incremental compilation earns its keep for an agent or
a human iterating inside **one** worktree, and is close to pure cost for the
campaign workload that builds fifty worktrees once each.

There is already precedent for the narrow form of this. The `clippy`
pre-commit hook in `.pre-commit-config.yaml` exports `CARGO_INCREMENTAL=0`
itself, with the note that the cache "filled the disk and turned clippy and
cspell into `os error 112: there is not enough space` rather than into anything
about the code. Turning it off costs a lint run nothing." That is the same
argument applied to a workload that never reuses the cache — and it is the
argument that would extend to the test-suite runner, if it were measured.

**Left open:** whether `scripts/run-test-suite.sh` should export
`CARGO_INCREMENTAL=0` for full-suite runs specifically, the way the clippy hook
already does for lint runs. A cold full-workspace
run has nothing to reuse, so incremental there is plausibly a pure loss — both
slower and 47 GB more expensive. Deciding it honestly needs a before/after on
one full `just test-rust` wall clock, which is two full suite runs; the host was
at 93% used when this was written and could not afford them. The measurement to
run, when it can be afforded:

```bash
# from a clean-ish target dir, same worktree, same hour, nothing else building
time just test-rust                        # baseline
CARGO_INCREMENTAL=0 time just test-rust    # candidate
```

Do not adopt or reject that change without those two numbers. The figures in
the table above are for a _single crate's_ edit-rebuild loop and do not
generalise to a cold full-workspace run.

### 6. The root is capped, by an automatic LRU sweep of whole target dirs

**Decision (operator, 2026-11-05).** An automatic, size-capped LRU sweep of
whole per-workspace directories under the shared root. It skips any directory
held by a running cargo, rustc or test process, and runs at dev-shell entry.
Implemented by `scripts/sweep-cargo-target-lru.sh` (`just
sweep-cargo-target-lru`), tested by `tests/sweep-cargo-target-lru-test` (part
of `just test-sweep-cargo-target`).

**Why.** On nixos-ci-bare-002 on 2026-11-05 the root held 2.5 TB of the
2.9 TB `/home`, in 74 directories: 16-hex workspace ids plus free-form ones
that agent sessions create by setting `CARGO_TARGET_DIR` by hand
(`c9bdec4388f1b650-g17`, `-g2`, `-push`, `-rev15-clippy`,
`uxh-rev23-prek`). Free space was 73 GB and falling ~70 GB in 20 minutes when
an operator deleted the 58 directories nothing had written to in 12 h. Every
new checkout path or reviewer variant adds 20–80 GB, and before this nothing
ever removed one: the existing sweeps evict by age (§ 3, and
`issues/2026-10-20-…`), and `--orphans` can only see `git worktree list`,
which misses every `repro` sibling workspace (`issues/2026-10-21-…`).

**The rule.**

1. The unit is a whole directory directly under the root, suffixed or not.
2. A directory is never evicted while it is **held**, or when it is the
   current dev shell's (`CARGO_TARGET_DIR`, the id of `AH_DEV_SHELL_ROOT`, or
   `--keep`).
3. Directories are ranked by their last build, read from the paths Cargo
   writes on every build (`target_dir_is_idle`'s set, § 2), not by their own
   mtime.
4. Least recently built goes first, until the root is within the **cap** and
   the volume has the **floor** free; then the sweep stops. Above the floor, a
   directory written within the **minimum idle age** is kept too. Below the
   floor, only "held" protects.
5. Each directory is checked for holders again immediately before deletion,
   then renamed out of the namespace (`.evicting-<id>-<pid>`), checked once
   more under the new name, and removed. A process that took hold of it while
   it was being renamed shows the new name in its cwd, fds or maps, and the
   directory is put back. Removal never leaves the directory's filesystem
   (`rm --one-file-system`), and a directory with a mount point below it is
   held (`/proc/self/mountinfo`): a leftover FUSE or bind mount from a test
   would otherwise have its contents deleted. An interrupted removal leaves a
   `.evicting-*` directory, which the next run removes once nothing holds it.

Ownership plays no part. A directory whose checkout is gone is just a
directory nothing holds and nobody has built lately, so the 10-21 visibility
problem does not arise; `--orphans` and `--owned-only` remain for the
incremental sweep.

**Held** means a live process other than the sweep has its cwd, executable, an
open fd, or a mapped file inside the directory; or names it in
`CARGO_TARGET_DIR` / `CARGO_BUILD_TARGET_DIR` or in its argv; or a
`.cargo-lock` in it is flock-held (probed with a non-blocking flock that is
released at once).

The rule fails toward keeping, with one refinement chosen from measurements.
Of 992 processes on nixos-ci-bare-002, 809 had a `/proc` this user cannot read:
those of root and other users, plus 9 of the user's own that are non-dumpable
(`sshd-session`, `systemd --user`, a keyring daemon, and an
`agentharborfs-fuse-host` with a file capability, run _from_ this root). If
every unreadable process counted as holding everything, the sweep could never
evict anything on a multi-user host. So an unreadable process is judged by its
argv, which `/proc` keeps world-readable and which names the binary it runs.
That is what catches the fuse host. Only an unreadable process whose argv is
also empty, which is not a zombie or a kernel thread, and which is still in
that state half a second later, holds everything. There were none on that
host. The second look is needed because a process that is exiting or
exec'ing shows an empty argv for an instant. Two such processes stopped a
test run before the second look was added. Without `/proc` (macOS) nothing can be proved
not held, so the sweep evicts nothing. The same holds inside a PID namespace (a
container, `unshare -p`, a sandbox): its `/proc` lists none of the host's
processes, so the sweep refuses to run anywhere but the initial PID namespace.

What "held" does not see, and what protects those cases instead:

- an interactive dev shell between commands. `nix develop` and direnv export
  `CARGO_TARGET_DIR` after the shell has started, so it is not in that shell's
  `/proc/<pid>/environ`; only the commands it starts carry it. The idle gate
  (above the floor) and the LRU order protect such a directory, and the
  shell's own entry `--keep`s it;
- a process of another user, or of a container uid, that uses the directory
  under a path its argv does not name (for example through a bind mount into a
  container). Its `/proc` is closed to this user, so only its argv is read;
- a build that opens the directory between the last scan and the rename is
  caught by the check after the rename; one that opens the old name after the
  rename gets a fresh directory.

**Defaults, and the numbers behind them.**

| knob                     | default                                  | why                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------------ | ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `--free-floor-gb`        | 100                                      | § 1's sweep line, unchanged.                                                                                                                                                                                                                                                                                                                                                                                             |
| `--cap-percent`          | 40 % of the volume                       | 1.17 TiB on the 2.9 TB `/home` here, which holds the 1.07 TiB the root had after the hand cleanup (18 directories, measured below) with ~100 GiB to spare, and keeps the 2.5 TB of the incident to under half. On the smaller hosts of 2026-10-17 it is 279 GB (gpu-server-001, 698 G), 381 GB (arch, 953 G) and 743 GB (m3, 1858 G), each above the largest single live directory measured there (109, 255 and 133 GB). |
| `--min-idle-hours`       | 6                                        | The 2026-10-17 hand cleanup used 6 h for incremental sessions and the operator 12 h for whole directories. Running processes are already covered by "held"; this covers the gaps between an agent's builds. The longest full suite observed ran 75+ min.                                                                                                                                                                 |
| `--min-interval-minutes` | 60 from the dev shell, 5 below the floor | At ~100 GB/day (§ 1) hourly is ample; at the ~70 GB per 20 min seen on 2026-11-05, a 100 GiB floor lasts about 30 min, so below it the interval drops to 5 min.                                                                                                                                                                                                                                                          |

**Cost.** Free and used space come from `df`. If the whole volume's used space
is under the cap and free space is above the floor, the root cannot be over the
cap, and the sweep stops before running `du`. Otherwise it reads per-directory
sizes from `du`, cached in `<root>/.lru-sweep/sizes`. A cached size is reused
until the directory's last write changes or the entry is a day old. Measured
cold on the 1.07 TiB, 18-directory root: 56 s for all sizes, and 13 s for a
second pass with the metadata warm. The dev-shell launch runs detached, under
`setsid`, `nice -n 19` and `ionice -c 3`, and behind a lock
(`<root>/.lru-sweep/lock`), so only one sweep runs per root. It logs to
`<root>/.lru-sweep/sweep.log`. `GITHUB_ACTIONS` set, or
`AH_CARGO_TARGET_LRU=0`, skips the launch: CI runners sweep from their
workflows (§ 1). The gate cannot be `CI`, because a package setup hook in the
dev shell (hypothesis's) exports `CI=1` into every dev shell on every host.
Note also that `ionice -c 3` has no effect on ZFS, so the `du` a run over the
cap performs competes with builds at normal I/O priority.

**Trigger.** Dev-shell entry, from `nix/devshell.nix`. A host-level timer
(next to `mcl.agentHarbor.reapExpiredZfsResources`) would also cover hosts
where nobody enters a shell for hours. It belongs in the infra repo, because
this repo cannot install one. It would run
`sweep-cargo-target-lru.sh --min-interval-minutes=60`.

**Below the floor, when deleting frees nothing.** On a ZFS dataset under
retained snapshots, an eviction frees nothing until the covering snapshots are
reaped (`issues/2026-10-17-…`, "On ZFS, deleting freed nothing"). The cap is
measured with `du` and drops at once; free space does not. Pursuing the floor
there would evict every directory not held, idle gate off, 5 minutes apart,
without gaining space. So a below-floor run records what it evicted and the
free space it started from (`<root>/.lru-sweep/floor-eviction`). If the next
run finds that less than a quarter of that came back, it logs it, enforces
only the cap and the idle gate at the normal interval, and tries the floor
again an hour after the last attempt: at most one unproductive batch per hour
instead of one every 5 minutes. The cap keeps the root bounded meanwhile.
Keeping the cache on a dataset that is not snapshotted is still the fix.

**First dry run against the real root, 2026-11-05 08:56 (nixos-ci-bare-002,
after the hand cleanup).**

```
root holds 1070.6GiB in 18 dir(s); free 1461.9GiB; cap 1167.7GiB
would evict 0 dir(s); kept 18 (held 4, current 1, not needed 13)
```

Four directories were held. Three were held through the environment of live
agent shells (`.ah-wrapped`, `bash`). The fourth, `959fa8e115d0dd28`, was held
through the argv of `ah-fs-snapshots`, the Claude hook that runs a binary from
the target dir (`issues/2026-10-17-…`). With `--cap=500G` the same root would
lose 4 directories, 249.3 GiB, oldest first (16 h, 12 h, 9 h and 8 h since
their last build). The 9 directories built within 6 h and the 4 held ones stay.
With free space injected at 50 GiB, one directory (84.4 GiB, 16 h) would go,
just enough to clear the floor.

## The first sweep under this policy, 2026-09-23

Recorded because the point of the policy is the numbers, and because the
before/after is the only way to tell a sweep that worked from one that reported
that it worked.

```
just sweep-cargo-target --owned-only --free-floor-gb=200 --working-age-hours=4
```

`--owned-only` because a sibling clone owns the other hash directory (§2).
`--working-age-hours=4` rather than the default 12 because no `rustc` process
existed anywhere on the host at the time, which makes every `-working` session
abandoned by definition; the override is recorded rather than left implicit.

|                           | before             | after              |
| ------------------------- | ------------------ | ------------------ |
| whole root                | 327 G              | 282 G              |
| this checkout's hash      | 292 G              | 247 G              |
| — `debug/incremental`     | 49 G               | 0                  |
| — `debug/deps`            | 240 G              | 240 G              |
| the other checkout's hash | 35 G               | 35 G               |
| `df -h /` available       | 127 GiB (94% used) | 172 GiB (91% used) |

843 paths, 48 GiB, in 21 seconds. Three of those paths were abandoned
`-working` sessions totalling ~1 GB, each of which had been shielding its
crate directory from every sweep since the build that died at 10:10 that
morning.

The two numbers worth keeping are the ones from the same sweep run twice:

- at the 24-hour default: **0 GiB reclaimable**, against a 292 GB target dir;
- with the escalation: **47 GiB reclaimable**.

That gap is the blind spot, measured rather than argued.

`deps/` is unchanged, which is the disjoint-blast-radius property working as
designed — and a reminder that the 240 GB still sitting there is
`sweep-cargo-deps`'s job, not this one's.

## Quick reference

```bash
# Where is it, how big, who owns what
echo "$CARGO_TARGET_DIR"
du -sh ~/.cache/ah/cargo-target/*

# Routine, safe while builds are running
just sweep-cargo-target --dry-run
just sweep-cargo-target --free-floor-gb=100

# Whole target dirs, LRU, under the cap (the dev shell runs this hourly)
just sweep-cargo-target-lru --dry-run
cat ~/.cache/ah/cargo-target/.lru-sweep/sweep.log

# The bulk of the space (83%); reports only unless --apply
just sweep-cargo-deps --dry-run
just sweep-cargo-deps --apply

# Strays that make a sweep reclaim less than it says
just reap-orphan-test-binaries

# Nuclear, this checkout only, costs a full rebuild
just free-disk-space
```

Anything older than an hour still running from the target root, in the raw form
that needs no scripts:

```bash
ps -eo pid,etime,command | grep "$CARGO_TARGET_DIR"
```
