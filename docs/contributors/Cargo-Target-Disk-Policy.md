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
2. A directory is never evicted while it is **held**, while its checkout is
   in use (a live process's cwd is in it and the directory was written within
   72 h, or its git changed within 72 h;
   CTL-AREQ10, "The floor, after m1" below), or when it is the current dev
   shell's (`CARGO_TARGET_DIR`, the id of `AH_DEV_SHELL_ROOT`, or `--keep`).
3. Directories are ranked by their last build, read from the paths Cargo
   writes on every build (`target_dir_is_idle`'s set, § 2), not by their own
   mtime.
4. Least recently built goes first, until the root is within the **cap** and
   the volume has the **floor** free; then the sweep stops. A directory
   written within the **minimum idle age** is kept too: 6 h above the floor,
   1 h below it.
5. Each directory is checked for holders again immediately before deletion,
   then renamed out of the namespace (`.evicting-<id>-<pid>`), checked once
   more under the new name, and removed. A process that took hold of it while
   it was being renamed shows the new name in its cwd, fds or maps, and the
   directory is put back. Removal never leaves the directory's filesystem
   (`rm --one-file-system`), and a directory with a mount point below it is
   held (`/proc/self/mountinfo`): a leftover FUSE or bind mount from a test
   would otherwise have its contents deleted. An interrupted removal leaves a
   `.evicting-*` directory, which the next run removes once nothing holds it.
6. **Age** (`--max-idle-days=N`, CTL-AREQ6, since #692): independently of
   the cap and the floor, every directory whose last build is N or more days
   old goes too, unless rule 2 keeps it. The dev shell's launch and the
   scheduled entry point (§ 8) pass 3; the script's own default is off.

Ownership plays no part in what may go. A directory whose checkout is gone is
just a directory nothing holds and nobody has built lately, so the 10-21
visibility problem does not arise. The checkout is consulted only to keep a
directory, never to evict one; `--orphans` and `--owned-only` remain for the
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
test run before the second look was added.

**macOS** has no `/proc`, so there the same rules are read through lsof and ps
(CTL-AREQ8, the lsof backend of `scripts/lib/cargo-target-holders.sh`): cwd,
executable, open files and mappings from one `lsof -n -P -w -F pfn` over every
process, `CARGO_TARGET_DIR` from the environment `ps -E` prints, argv from
`ps -o args=`, mount points from `mount`. There is no empty-argv verdict
(ps shows every process's argv); instead a listing it cannot trust holds
everything: lsof or ps exiting with any status but 0, a listing without the
sweep's own process, or an environment listing that shows none even for the
sweep. The run then keeps every directory and exits 75. Not yet run on a real
Mac: if lsof there exits 1 as an ordinary user, every scheduled run reports 75
instead of deleting, and the backend needs adjusting from a real listing.
`AH_CARGO_TARGET_HOLDERS=lsof` selects this backend on Linux, which is how the
tests run it. Before #692 the sweep refused macOS outright, and m1 kept a
35 GB dir of a checkout last built three days earlier. A host with neither
`/proc` nor lsof still cannot prove anything not held: the sweep refuses there
before locating the root or launching a worker, prints the reason and the
sweeps that work without either (the list in § 7), and exits 78. The dev
shell's detached launch discards its output and ignores its status, so
entering the shell is unaffected. The same holds inside a PID namespace (a
container, `unshare -p`, a sandbox): its `/proc` (and lsof, which reads it)
lists none of the host's processes, so the sweep refuses to run anywhere but
the initial PID namespace.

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

| knob                           | default                                    | why                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------ | ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `--free-floor-gb`              | 5 % of the volume, ≤ 100 GiB, ≥ guard + 10 | `AH_CARGO_TARGET_FREE_FLOOR_GB` sets it for a timer. Until #692 it was a fixed 100 GiB (§ 1’s sweep line), which put m1 (39.4 GiB free) permanently below it; see "The floor, after m1" below. The disk guard refuses builds at 42 GiB on macOS and 15 GiB on Linux; 10 GiB above that is one build.                                                                                                                     |
| `--cap-percent`                | 40 % of the volume                         | 1.17 TiB on the 2.9 TB `/home` here, which holds the 1.07 TiB the root had after the hand cleanup (18 directories, measured below) with ~100 GiB to spare, and keeps the 2.5 TB of the incident to under half. On the smaller hosts of 2026-10-17 it is 279 GB (gpu-server-001, 698 G), 381 GB (arch, 953 G) and 743 GB (m3, 1858 G), each above the largest single live directory measured there (109, 255 and 133 GB). |
| `--min-idle-hours`             | 6                                          | The 2026-10-17 hand cleanup used 6 h for incremental sessions and the operator 12 h for whole directories. Running processes are already covered by "held"; this covers the gaps between an agent's builds. The longest full suite observed ran 75+ min.                                                                                                                                                                 |
| `--min-idle-hours-below-floor` | 1                                          | Below the floor the gate shortens instead of switching off, so the sweep takes the oldest directories it needs but never one written within the hour (#692, m1).                                                                                                                                                                                                                                                         |
| `--active-checkout-hours`      | 72                                         | A checkout whose git index, `HEAD` or reflog changed this recently holds its target dirs (CTL-AREQ10); the same 3 days as the age rule.                                                                                                                                                                                                                                                                                  |
| `--min-interval-minutes`       | 60 from the dev shell, 5 below the floor   | At ~100 GB/day (§ 1) hourly is ample; at the ~70 GB per 20 min seen on 2026-11-05, a 100 GiB floor lasts about 30 min, so below it the interval drops to 5 min.                                                                                                                                                                                                                                                          |
| `--max-run-seconds`            | 7200                                       | A run past it is stopped with everything it started, which frees the lock (CTL-AREQ11). A normal run takes minutes; one that evicts dozens of dirs on a busy macOS host, with two lsof scans per dir, can take an hour. Stopping one is safe, and the next run carries on.                                                                                                                                               |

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

**The lock cannot be held for ever** (CTL-AREQ11). Every run is bounded by
`--max-run-seconds` (default 7200): the script runs itself under `timeout(1)`,
which stops the run and everything it started (SIGTERM, then SIGKILL 30 s
later, to its process group), and the run exits 124 saying so and whether the
lock is free. The holder writes `<root>/.lru-sweep/lock-holder` (`pid=`,
`start=`, `acquired=`, `bound=`). A run that finds the lock taken past that
bound prints `STALE LOCK` on stderr, names the holder (or, when the recorded
holder is gone, the pids that still have the lock file open) and exits 75; it
never stops anything. To clear one, look at the named process (`lsof -p PID`,
`sample PID` on macOS, `/proc/PID/stack` on Linux) and stop it by its pid.
The bound exists because a sweep on m3 hung from 2026-11-15 to 2026-11-21 in
a command substitution that had fed a listing to itself through a pipe
(here-strings are now banned from both deleting scripts; the mechanism is at
`ah_split_lines` in `scripts/lib/cargo-target-holders.sh`, the bound and the
record in `scripts/lib/cargo-target-run-bound.sh`). § 7's pruner works the
same way.

**Trigger.** Dev-shell entry, from `nix/devshell.nix` (with
`--max-idle-days=3` since #692), and the scheduled entry point of § 8, which a
host timer runs from the `cargo-target-prune` flake package. The timer is host
configuration, not this repo's.

**Below the floor, when deleting frees nothing.** On a ZFS dataset under
retained snapshots, an eviction frees nothing until the covering snapshots are
reaped (`issues/2026-10-17-…`, "On ZFS, deleting freed nothing"). The cap is
measured with `du` and drops at once; free space does not. Pursuing the floor
there would evict every directory not held and older than the below-floor gate, 5 minutes apart,
without gaining space. So a below-floor run records what it evicted and the
free space it started from (`<root>/.lru-sweep/floor-eviction`). If the next
run finds that less than a quarter of that came back, it logs it, enforces
only the cap and the idle gate at the normal interval, and tries the floor
again an hour after the last attempt: at most one unproductive batch per hour
instead of one every 5 minutes. The cap keeps the root bounded meanwhile.
Keeping the cache on a dataset that is not snapshotted is still the fix.

**The floor, after m1 (#692, 2026-11-13).** The first scheduled dry run on m1
(macOS) found 39.4 GiB free against the fixed 100 GiB floor. Below the floor
the idle gate was off, so it planned every unheld directory, oldest first,
until the 60 GiB deficit was met: the first was `2588b81677694939`, 15.5 GiB,
last written 9 h earlier, ux-hunt9's target, whose session was alive but had
nothing open in it at that instant. Any host with less than 100 GiB free would
have done the same daily. Three changes answer it:

- The floor follows the volume and the disk guard (CTL-AREQ1): on a 1 TB Mac
  52 GiB, the guard's 42 plus 10; on a 2 TB one 94 GiB; on a 2.9 TB `/home`
  still 100 GiB.
- A target whose checkout is in use is held (CTL-AREQ10): a live process with
  its cwd in the checkout (the agent, its shell) while the target was written
  within 72 h, or a git index, `HEAD` or reflog change there within 72 h. The
  72 h limit on the process rule keeps leaked processes (15 `podman pause`
  processes, 19 to 22 days old, in one checkout on nixos-ci-bare-001) from
  holding a dead target for good. An lsof cwd listing that fails holds
  everything, as the holder scan's does. The checkout is found by hashing each
  process cwd and its parents (`ah_workspace_id`), and, for the git rule,
  through the `.ah-checkout` file the dev shell writes into the target dir. A
  target whose dev shell has not been entered since this change has no
  `.ah-checkout` yet, so only the cwd rule covers it until then.
- Below the floor the idle gate is 1 h, not off. The plan still stops as soon
  as the floor is met, so only the oldest directories it needs go.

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

### 7. One target dir is capped per profile, by pruning LRU units inside it

**Decision (2026-11-08, CTL-M2).** A target dir that several sessions build
into at different revisions is kept within a per-profile cap by pruning whole
Cargo units inside it, least recently used first. Implemented by
`scripts/prune-cargo-target-units.sh` (`just prune-cargo-target-units`), run
by `scripts/run-test-suite.sh` before and after every suite and by the dev
shell at most hourly; tested by `tests/prune-cargo-target-units-test` (part of
`just test-sweep-cargo-target`). Requirements: CTL-AREQ2..5 in
`specs/Cargo-Target-Lifetime.md`.

**Why § 6 is not enough.** § 6 evicts whole directories, and a directory four
sessions build into all day is never idle and often held. On 2026-11-05 one directory on a
fleet host, `fdf1f40a97e16149`, grew 142 → 243 → 296 GB in 12 h
while four sessions ran `scripts/run-test-suite.sh` at their own revisions,
and twice left the host with 12–16 GB free. `debug/deps` held one set of test
binaries per revision (`ah_rest_server` 62 times, `mock_server` 41 times).
Each checkout gets its own unit hashes for the workspace members
(`scripts/rustc-workspace-wrapper.sh` is part of the hash), so every new
worktree adds a full set; the dependency crates are built once and shared.
Pruning `deps` and `incremental` by hand to 161 GB did not stop the regrowth,
and an age cutoff removes nothing, because every revision is rebuilt within
the day (`issues/2026-10-20-…`).

**The rule.**

1. A _profile_ is `<target>/<profile>` or `<target>/<triple>/<profile>` with a
   `.fingerprint/`. The cap applies to its `deps/`, `build/`,
   `.fingerprint/`, `examples/` and `incremental/` together.
2. A _unit_ is every file that carries one Cargo unit hash
   (`<name>-<16 hex>`): its `.fingerprint/` and `build/` dirs and its `deps/`
   and `examples/` files. It is removed whole, fingerprint first, so Cargo
   never trusts half of one: without its fingerprint a unit is simply rebuilt.
   An `incremental/<crate>-<id>` dir is its own entry; rustc names it by its
   stable crate id, which is not Cargo's hash, and it is only a cache.
3. A unit's _last use_ is the latest of the newest mtime of its files (Cargo
   rewrites fingerprints and dep-info whenever it rebuilds one); the last
   suite-end that recorded it; and the last use of any unit that depends on
   it, read from the dependency fingerprints in `.fingerprint/*/*.json`.
   Access times are not used: `/home` here is mounted without them, and ZFS
   `atime=off` is common. Cargo writes nothing for a fresh unit, so without the records
   and the dependency edges a revision whose suite found everything fresh, and
   the dependency crates every revision links, would look unused.
4. Least recently used first, until the profile is within the cap. Never
   pruned: a unit used within the last hour; a unit of a suite that is still
   running; a unit with a held file; a unit containing a symlink.
5. **Age** (`--max-unused-days=M`, CTL-AREQ7, since #692), cargo-sweep style:
   every unit whose last use is M or more days old goes too, within the cap or
   not, with every protection of rule 4. The scheduled entry point (§ 8)
   passes 3; the script's own default is off. "Last use" is rule 3's, so a
   dependency crate that only an old unit's mtime dates stays as long as a
   unit that depends on it is used. Running a binary writes nothing, so a
   test run that rebuilt nothing would look days unused; while a live cargo
   (`cargo`, `cargo-nextest`, ... whose `CARGO_TARGET_DIR` names the
   directory, or whose cwd is in its checkout) builds into the directory, the
   age rule waits for the next run. An idle shell carrying the variable does
   not count.

A pruning run does not make its directory look built. The LRU sweep ages whole
directories by the mtimes Cargo leaves at depth 2 (§ 6, rule 3), and removing
units rewrites `deps/`, `.fingerprint/` and the rest, so the pruner puts back
the mtimes it changed (under the profile's `.cargo-lock`, so no build writes
them meanwhile), and its own state directory `.unit-prune/` is left out of the
ranking. Otherwise the scheduled run of § 8 would keep every dead directory
alive by pruning in it.

**Use-stamps and records.** `run-test-suite.sh` writes a use-stamp
(`<target>/.unit-prune/suites/<run-id>`: owner pid, its start time, the
checkout id) before the suite. While the owner lives, every unit written since
the stamp, every unit the checkout's last record names, and everything those
depend on belong to a running suite. After the suite it records the units its
build wrote, plus the still-valid part of the checkout's previous record
(`<target>/.unit-prune/used/<checkout-id>`), and drops the stamp. An entry a
new unit of the same name and kinds supersedes (another feature set: a focused
`-p` run and a workspace run unify features differently) stays in the record
with the time of its last use, so it ages as if unused but is still kept
while a suite of the checkout runs: the next focused run goes back to it and
finds it fresh, and nothing else would say it is in use. A stamp whose owner
died is ignored and removed. Stamps and records are written even with
pruning off, so that sessions that do prune still see this one.

**Held** is CTL-M1's detector (`scripts/lib/cargo-target-holders.sh`, shared
with § 6), applied to files: a process's cwd, executable, open fd or mapping
inside a unit (also by inode, which catches a binary run through its uplifted
hard link), a path in its argv or `CARGO_TARGET_DIR`, or a mount point. A held
path at or above a profile dir, such as a nested target dir that a live
`CARGO_TARGET_DIR` names, defers that profile. `CARGO_TARGET_DIR` naming the
target dir itself does not: every dev shell and agent session on the checkout
carries it, so honouring it would mean never pruning the very directory this
exists for. The use-stamps protect those sessions' suites instead.

**Concurrency.** Each profile is pruned while holding its `.cargo-lock`, the
lock Cargo takes for a whole build, so no build starts in it meanwhile; a
build that already holds it defers the profile to the next run. The holder
scan runs after that lock is taken, just before deleting. One run per target
dir (`<target>/.unit-prune/lock`, skipped when busy). A pruner that hung
would hold a `.cargo-lock`, and every build into the target would wait for
it, so the run is bounded as § 6's sweep is (CTL-AREQ11): `--max-run-seconds`
(default 3600, about five times the longest run measured: 11 minutes for the
2026-11-13 dry run below, nearly all of it on one 945 GiB directory) stops it
and everything it started, which frees both locks, and the run exits 124. The
use-stamp and record are written before the bounded run starts. The run
lock's holder writes `<target>/.unit-prune/lock-holder`, and a run that finds
it held past its bound reports `STALE LOCK` and exits 75, never stopping it.
`scripts/run-test-suite.sh` bounds its own calls more tightly still
(`AH_CARGO_TARGET_PRUNE_TIMEOUT_SECONDS`, 120 s).

**Where holders cannot be seen.** Held is read from `/proc` on Linux and from
lsof and ps on macOS (§ 6). On a host with neither, no unit can be proved not
held and the spec puts it out of scope (CTL-AREQ3 wins over the cap). The
script does not pretend otherwise: there it refuses before it writes anything
(no stamp, record or state dir, no detached worker), prints the reason and the
alternatives below, and exits 78. `run-test-suite.sh` calls it only on Linux
and macOS, and the dev shell's detached launch discards its output and ignores
its status. On macOS a use-stamp's owner is identified by its `lstart`, the
value `run-test-suite.sh` already records there. Without either backend, free
target space with the tools that need no holder scan, in this order:
`just reap-orphan-test-binaries`, `just sweep-cargo-deps` (it reports) then
`--apply`, `just sweep-cargo-target --free-floor-gb=N`, and as a last resort
`just free-disk-space` (this checkout's target only).

**Defaults, and the numbers behind them.**

| knob                                  | default             | why                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------------------------- | ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `--cap` (`AH_CARGO_TARGET_PRUNE_CAP`) | 120 GiB per profile | One revision of this workspace's `debug` units is 20–40 GiB (below), plus 3–5 GiB of incremental sessions. 120 GiB holds the current revisions of about three sessions with the shared dependencies, and would have held the 296 GB directory of 2026-11-05 to about 130 GB. It stays under § 6's whole-root cap on the smallest fleet host measured (279 GB), so § 6 can still keep a few such dirs side by side. |
| `--min-age-minutes`                   | 60                  | A unit used within the hour belongs to a build or suite that is probably still iterating; suites that run longer are protected by their use-stamp, not by age.                                                                                                                                                                                                                                                     |
| interval (`run-test-suite.sh`)        | 10 min              | `AH_CARGO_TARGET_PRUNE_INTERVAL_MINUTES`. Before and after every suite would otherwise mean twice a minute for focused runs; the records are written on every suite regardless.                                                                                                                                                                                                                                    |
| time bound (`run-test-suite.sh`)      | 120 s               | `AH_CARGO_TARGET_PRUNE_TIMEOUT_SECONDS`. A killed run leaves units without fingerprints, which Cargo rebuilds and the next run removes.                                                                                                                                                                                                                                                                            |
| interval (dev shell)                  | 60 min              | The same cadence as § 6's launch.                                                                                                                                                                                                                                                                                                                                                                                  |

Measured read-only on a fleet dev host, 2026-11-08, grouping each `debug/`
by unit hash (never pruned, only `find`):

| dir                | units  | unit bytes | incremental | unit kinds | most copies of one kind                               | newest unit per kind |
| ------------------ | ------ | ---------- | ----------- | ---------- | ----------------------------------------------------- | -------------------- |
| `a83624ce66e3e91a` | 25,236 | 124.8 GiB  | 80.7 GiB    | 4,082      | 40 (`ah-rest-server` lib; 5,526 units, 104 GiB total) | 1.3 GiB              |
| `5a328a82d4e06f8b` | 15,563 | 109.4 GiB  | 72.3 GiB    | 4,086      | 27 (`nix` lib; `ah-rest-server` 3,138 units, 80 GiB)  | 40.1 GiB             |

About 4,100 unit kinds make up one revision, and each was present 4–6 times
on average. "Newest unit per kind" is an upper bound for one full revision
only when the newest build was a full test build (`5a328a82…`); the other
dir's newest builds were check builds. Dividing the unit bytes by the average
number of copies gives the 20–30 GiB lower figure.

**The fixture, and the cost.** The scenario test builds a two-crate workspace
on a shared path crate with a build script, in a new checkout per revision.
Without pruning, its `debug` grew 32.0 → 59.4 → 86.8 MiB over three rounds of
two revisions; with pruning, it stayed at 37.4 MiB against a 41.5 MiB cap, and
the shared crate was never rebuilt. On a synthetic profile of 25,000 units and
125,000 files, a dry run took 7.5 s and pruning 18,600 units 15 s; a profile
under its cap costs one `find` (0.5 s there).

**What is not covered.** A unit Cargo found fresh in a build that did not go
through `run-test-suite.sh` (a plain `cargo build` in a shell) is used only by
mtime and the dependency edges, so after an hour it can be pruned and is
rebuilt on the next build: a cost, not a breakage. The exception is a unit
first built outside the wrapper (`cargo build --tests`, or `cargo nextest run`
called directly) that a later suite of the same checkout finds fresh: no
record names it until a suite rebuilds it, so while that suite runs it is
protected only by its age and, once its test binary runs, by being held. A
test binary of a session whose suite runs outside the wrapper is likewise
protected only while it runs.

### 8. The whole root is cleaned on a schedule, by age

**Decision (2026-11-13, #692, CTL-M3).** One entry point,
`scripts/prune-cargo-target-root.sh` (`just prune-cargo-target-root`), runs on
a schedule on every host, Linux and macOS, whether or not anyone builds:

1. § 6's sweep in the foreground with `--max-idle-days=3`: every directory
   whose last build is 3 or more days old goes, unless it is held or current;
   the cap and the floor apply as always.
2. § 7's pruner on every directory that remains, with `--max-unused-days=3`:
   every unit whose last use is 3 or more days old goes, unless it is held,
   belongs to a running suite or was used within the hour; the per-profile cap
   applies as always.
3. A summary: per directory, what was (or would be) removed and the bytes, and
   the total.

It deletes nothing of its own; every protection of §§ 6 and 7 applies. It
exits 0 when it ran (including "nothing to do"), 78 on a host where no holder
can be seen, 75 when it kept everything because it could not see the holders
this time (a listing it cannot trust, `/proc` unreadable or namespaced, no
`flock`), and another non-zero status when a step failed. Experiments with
the sweeps' test hooks (`AH_CARGO_TARGET_*TEST_*`) run only against a root
made with `mktemp -d` under `$TMPDIR`; the LRU sweep refuses any other root
while one is set. The flake package
`cargo-target-prune` wraps it as `ah-cargo-target-prune`, with bash, GNU
coreutils, findutils, grep, sed, awk and util-linux's flock pinned (and procps
and lsof on Linux; on macOS the system's ps, lsof and mount). It needs no
checkout and no dev shell. Tested by `tests/prune-cargo-target-root-test`
(part of `just test-sweep-cargo-target`), which also runs the built package
with an empty environment.

**Why.** On 2026-11-12/13 four hosts were cleared by hand:

| host              | what happened                                                                                                                |
| ----------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| gpu-server-002    | 18 GB free; two target directories of 124 GB and 78 GB.                                                                      |
| gpu-server-001    | 16 GB free; one dead directory of 125 GB, untouched for more than 6 hours, on a volume under § 6's cap.                      |
| m1 (macOS)        | 35 GB in the directory of a checkout last built on Nov 10; held the host under the 42 GiB pre-push floor and blocked pushes. |
| nixos-ci-bare-004 | Out of memory twice under concurrent builds; the targets were the disk side of it.                                           |

The hand cleanup removed directories nothing had written in 6 hours and nothing
held open, and `debug/deps` and `debug/build` entries older than 2 days in the
live ones. The tools could not: § 6 and § 7 refused macOS; on Linux § 6 evicts
only over the cap or under the floor, which a large volume never reaches; and
both ran only on dev-shell entry or around suites.

**The defaults.** 3 days for both, the issue's request. A directory that comes
back after 3 days costs one rebuild; one held open is never touched. A unit
3 days unused is past every suite and every reviewer round seen so far (the
longest suite observed ran 75+ min, and agent sessions rebuild within the day);
the hand cleanup used 2 days. The dev shell's launch applies the directory
rule too, so hosts without the timer still lose dead directories whenever a
shell opens.

**Operating procedure.**

```bash
# What it would remove here, and how much it would free (writes nothing)
just prune-cargo-target-root --dry-run
# or through the package, outside the dev shell (what a timer runs):
nix build .#cargo-target-prune
result/bin/ah-cargo-target-prune --dry-run

# Run it
just prune-cargo-target-root
```

A timer runs `ah-cargo-target-prune` with no arguments, once a day; it is
foreground and quiet enough for a journal or a launchd log. A systemd user
timer (`OnCalendar=daily`, `Persistent=true`, `Nice=19`,
`IOSchedulingClass=idle`) or a launchd agent (`StartCalendarInterval`, a low
`ProcessType`) is enough. Daily is enough because the age rules work in days;
the cap-driven sweeps also run at each dev-shell entry, at most hourly. Run more often
only with a lower `--max-idle-days`. `AH_CARGO_TARGET_FREE_FLOOR_GB` in the
timer's environment overrides the default floor (§ 6) for that host. Each run logs to stdout; § 6's and § 7's
own logs (`.lru-sweep/sweep.log`, `<dir>/.unit-prune/prune.log`) are written
only by their detached launches.

**First dry run against a real root, 2026-11-13 03:01 (nixos-ci-bare-001,
through the package, `env -i` with an empty PATH).** The root held 1924.7 GiB
in 14 directories on a volume with 424.9 GiB free and a 1184.6 GiB cap.

```
sweep-cargo-target-lru: would evict 0 dir(s), 0.0MiB (0 idle 3d or more);
  kept 14 (held 9, current 0, written within 6h 5, not needed 0)
would prune  139ea8b9e953e59e/debug    4142 unit(s)   10.3GiB
would prune  563292f473b1fb12/debug   19316 unit(s)  311.2GiB
would prune  68d2ad0f1b613fdb/debug  136586 unit(s)  962.4GiB
would prune  7c0dbec79d126c9d/debug   73001 unit(s)    2.0GiB
would prune  fc68c2e68fc8c933/debug   13050 unit(s)  231.5GiB
  (and 1.2-2.8 GiB in the release profiles of four of them)
prune-cargo-target-root: would free 1523.8GiB (0 dir(s) evicted, 250568 unit(s) pruned)
```

No directory went whole: all five that were idle 3 days or more (5 to 11
days) were held, through a long-lived process's `CARGO_TARGET_DIR` (a tmux
server, a `podman pause`, a `python3`) or an `ah` binary run from them. Their
units nobody had used in days are what § 7's age rule reclaims; the held
binaries' units stay. One live directory was deferred because a cargo held its
`.cargo-lock`. The whole run took about 11 minutes, nearly all of it
inventorying the 945 GiB directory.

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

# Whole target dirs, LRU, under the cap (the dev shell runs this on entry, at most hourly).
# Linux and macOS; on a host with neither /proc nor lsof it exits 78 and
# names the sweeps that work there.
just sweep-cargo-target-lru --dry-run
cat ~/.cache/ah/cargo-target/.lru-sweep/sweep.log

# Units inside this shell's target dir, LRU, under the per-profile cap
# (run-test-suite.sh runs this around every suite). Same hosts as above.
just prune-cargo-target-units --dry-run
cat "$CARGO_TARGET_DIR/.unit-prune/prune.log"

# The scheduled cleanup (§ 8): dirs idle 3 days, units unused 3 days, then
# a summary of what went and how much it freed. A timer runs the package:
# ah-cargo-target-prune (nix build .#cargo-target-prune).
just prune-cargo-target-root --dry-run
just prune-cargo-target-root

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
