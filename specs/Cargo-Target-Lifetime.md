# Cargo Target Lifetime

How long Cargo's build output lives on a development or CI host, and what
removes it. It covers the shared target root that the dev shell sets up
(`nix/devshell.nix`):

```
${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>
```

`<workspace-id>` is the first 16 hex digits of the sha256 of the checkout path.
Directories with other names appear beside it when a session sets
`CARGO_TARGET_DIR` itself (`<workspace-id>-g17`, `uxh-rev23-prek`).

The measurements and the operating procedure are in
[docs/contributors/Cargo-Target-Disk-Policy.md](../docs/contributors/Cargo-Target-Disk-Policy.md).
This spec states the requirements that procedure and the scripts implement.
The plan is in
[milestones/Cargo-Target-Lifetime.milestones.org](../milestones/Cargo-Target-Lifetime.milestones.org).

## Why this exists

Nothing removed this output, so it grew until hosts failed:

- 2026-11-05, nixos-ci-bare-002: the root reached 2.5 TB of a 2.9 TB `/home`,
  in 74 per-workspace directories. `/home` fell to 73 GB free, losing about
  70 GB every 20 minutes.
- 2026-11-05, gpu-server-001: one directory, `fdf1f40a97e16149`, grew from
  142 GB (01:20) to 243 GB (09:00) to 296 GB (13:28), and twice left the host
  with 12–16 GB free. Four sessions shared it, each running
  `scripts/run-test-suite.sh` at its own revision. `debug/deps` kept one set
  of test binaries per revision (`ah_rest_server` 62 times, `mock_server` 41
  times). Pruning `deps` and `incremental` by hand to 161 GB did not stop it
  regrowing.

The first case is the root growing by directories. The second is one
directory growing by revisions. Each needs its own rule.

## Requirements

### CTL-AREQ1: The shared root is bounded

The root as a whole stays within a size cap and keeps a free-space floor on
its volume. Whole directories are evicted, least recently built first, until
both hold. The defaults are 40 % of the volume and 100 GiB free; the
reasoning is in Cargo-Target-Disk-Policy.md § 6. A directory younger than the
minimum idle age (6 h) stays above the floor, but not below it.

_Rationale:_ every new worktree or reviewer variant adds 20–80 GB, so nothing
short of a bound on the whole root stops it growing.
_Observed by:_ `lru_dirs_go_first_until_the_cap_holds`,
`young_dir_stays_above_the_floor` and `young_dir_goes_below_the_floor` in
`tests/sweep-cargo-target-lru-test`. Implemented in
`scripts/sweep-cargo-target-lru.sh` (CTL-M1).

### CTL-AREQ2: One directory shared across revisions is bounded

A directory several sessions build into at different revisions stays within a
per-profile cap. The cap covers the profile's `deps/`, `build/`,
`.fingerprint/` and `incremental/`. Artifacts are pruned least recently used
first, where "used" means read or written by a build or test run. They are not
pruned by creation age: concurrent sessions rebuild every revision within the
same day, so an age cutoff never removes anything. That is the finding of
issues/2026-10-20-neither-cargo-target-sweep-reclaims-the-space-the-fleet-loses.org.

Pruning runs from `scripts/run-test-suite.sh` before and after each suite, and
from the dev-shell sweep. Each run is rate-limited and holds a lock per
directory. The artifacts of the revision being built or tested are never
pruned while its suite runs.

_Rationale:_ the per-revision copies of the workspace's own crates and test
binaries are what grows. The shared dependency crates are built once and
reused by every revision.
_Observed by:_ `a_target_shared_by_two_revisions_stays_within_its_cap`,
`the_current_revisions_artifacts_survive_pruning` and
`the_current_revisions_artifacts_survive_a_feature_switch` (CTL-M2).

### CTL-AREQ3: Pruning never removes anything a live build, test or session uses

Neither sweep removes:

- a file or directory a live process holds through its cwd, executable, an
  open file or a mapping;
- a directory named by a live process's `CARGO_TARGET_DIR` or
  `CARGO_BUILD_TARGET_DIR`;
- a directory whose `.cargo-lock` is held.

The pruning inside one target dir (CTL-AREQ2) applies this to the files of a
unit: a held file keeps its whole unit, and a held path at or above a profile
dir (a nested target dir a live `CARGO_TARGET_DIR` names) keeps that profile.
`CARGO_TARGET_DIR` naming the pruned target dir itself does not stop the
pruning, since every session on the checkout carries it; the units of a suite
that is running are kept instead, through the use-stamp
`scripts/run-test-suite.sh` writes, and a held `.cargo-lock` defers the
profile.

Each sweep checks again immediately before deleting, and a directory taken
over in the meantime is restored. A process whose `/proc` entry cannot be read
counts as holding everything its command line names. A sweep running outside
the host's PID namespace does nothing, because it cannot see the processes
that hold files.

_Rationale:_ deleting a test binary while its test runs, or the target of a
build in progress, breaks that session silently. Disk pressure does not
justify that.
_Observed by:_ `held_dirs_stay_below_the_floor_at_any_age`,
`second_held_check_at_deletion_time` and `dir_held_during_the_rename_is_restored`
(CTL-M1), and `pruning_never_removes_a_target_another_live_session_uses` and
`pruning_never_removes_an_artifact_a_live_process_holds` (CTL-M2).

### CTL-AREQ4: Sessions share one target per checkout; they do not get one each

Concurrent sessions on one checkout keep sharing its `<workspace-id>`
directory, and CTL-AREQ2 bounds it. The rejected alternative was a separate
target per session, cleaned up when the session closes.

_Rationale:_ on bare-002 a single worktree's own target is 188 GB. Four
sessions with a target each would hold about 600–750 GB, against the 296 GB
the shared directory reached. Every one of them would also rebuild the
dependency crates the shared directory builds once. The "cleaned up when the
session closes" half would add a lifetime hook to every session kind, and it
would fail exactly when a session is killed, which is the case that leaks.
_Observed by:_ the CTL-AREQ2 test, which runs two revisions in one directory.

### CTL-AREQ5: Pruning stays inside the target root and does not chase snapshot-pinned space

A sweep removes only paths under the configured root. It refuses a root that
is not named `cargo-target`. It does not follow symlinks or mounts out of the
root (`rm --one-file-system`; a directory with a mount below it counts as
held). It never touches a git object store or reprobuild's clones cache: those
are shared by every workspace on the host, and AGENTS.md forbids pruning them.

On a volume where deleting frees nothing, because snapshots still pin the
blocks, a sweep stops chasing the free-space floor. It keeps only the size cap
until free space comes back, and does not delete everything not held every few
minutes for no gain.

_Rationale:_ the fleet hosts are ZFS. `/home` is excluded from auto-snapshots
(infra's ZFS-Snapshot-Hygiene runbook), but Agent Harbor's own snapshots or a
host's policy can still pin it.
_Observed by:_ `a_root_not_named_cargo_target_is_refused` and
`below_floor_eviction_stops_when_it_frees_nothing` (CTL-M1), and
`pruning_stays_inside_the_target_root` (CTL-M2).

## Out of scope

- The Nix store, which has its own budget (infra `mcl.nixStoreBudgetGc`).
- `target/` inside a worktree, which the dev shell no longer uses.
- Hosts without `/proc`. macOS evicts nothing, because "held" cannot be
  established there; CTL-AREQ3 wins over CTL-AREQ1. Asked to sweep or prune
  there anyway, the LRU sweep and the unit pruner refuse with a non-zero
  status and name the sweeps that do work there, rather than report a run
  that removed nothing.
