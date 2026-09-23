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

There is no fixed GB ceiling on the root, deliberately. What breaks a build is
free space on the volume, and `du` over a root this size costs minutes — which
is the worst thing to spend when the disk is already full. `df` is instant and
measures the thing that actually matters.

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
