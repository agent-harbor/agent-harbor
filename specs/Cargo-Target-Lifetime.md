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

Those two rules bound the root by size, and only where a build or a suite runs
them. On 2026-11-12/13 (issue #692) that was not enough:

- gpu-server-002 fell to 18 GB free, with two directories of 124 GB and
  78 GB; gpu-server-001 to 16 GB free, with one dead directory of 125 GB,
  untouched for more than 6 hours. Both volumes were under the 40 % cap, so
  the LRU sweep evicted nothing.
- m1 (macOS) kept 35 GB in the directory of a checkout last built on Nov 10.
  That held it under the pre-push disk floor (42 GiB) and blocked every push
  from it: both deleting sweeps refused macOS, because "held" was read from
  `/proc`.
- nixos-ci-bare-004 ran out of memory twice under concurrent builds the same
  day; the targets were the disk side of that picture.

All four were cleared by hand: directories nothing had written in 6 hours and
nothing held open, and `debug/deps` and `debug/build` entries older than
2 days in the live ones. CTL-AREQ6 to CTL-AREQ9 make that the tooling's job.

## Requirements

### CTL-AREQ1: The shared root is bounded

The root as a whole stays within a size cap and keeps a free-space floor on
its volume. Whole directories are evicted, least recently built first, until
both hold, and no further. The cap defaults to 40 % of the volume. The floor
defaults to 5 % of the volume, at most 100 GiB, but never less than the disk
guard's floor (`scripts/hooks/cargo_disk_guard.py`: 42 GiB on macOS, 15 GiB on
Linux, or `AH_HOOK_MIN_FREE_DISK_GB`) plus 10 GiB; `--free-floor-gb` or
`AH_CARGO_TARGET_FREE_FLOOR_GB` sets it. The reasoning is in
Cargo-Target-Disk-Policy.md § 6. A directory written within the minimum idle
age stays: 6 h above the floor, 1 h below it.

_Rationale:_ every new worktree or reviewer variant adds 20–80 GB, so nothing
short of a bound on the whole root stops it growing. The floor protects the
next build and push, which fail at the disk guard's floor; a fixed 100 GiB put
every smaller host permanently below it. m1's dry run (#692, 39.4 GiB free)
switched the idle gate off and would have evicted unheld directories of any
age, an active session's 9-hour-old 15.5 GiB target among them. Below the floor the idle gate shortens
instead of switching off, so the eviction takes the oldest directories it
needs and never one built within the hour.
_Observed by:_ `lru_dirs_go_first_until_the_cap_holds`,
`young_dir_stays_above_the_floor`, `young_dir_goes_below_the_floor`,
`below_the_floor_only_the_oldest_needed_go`,
`below_the_floor_a_dir_written_within_the_hour_stays`,
`default_floor_follows_the_volume_and_the_disk_guard` and
`floor_is_configurable_and_defaults_to_the_computed_one` in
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
- a directory whose `.cargo-lock` is held;
- a whole target directory whose checkout is in use (CTL-AREQ10).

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
that hold files. On macOS the same rules are read through lsof and ps
(CTL-AREQ8).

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
With one of its test hooks set (an `AH_CARGO_TARGET_*TEST_*` variable, shell
code the LRU sweep runs mid-sweep), or a knob that blinds it
(`AH_CARGO_TARGET_LRU_PROBES`, `AH_PROCESS_START_IDENTITY`), the LRU sweep and
the unit pruner refuse any root that is not
under `$TMPDIR` or that lies in the account's own `~/.cache` (the passwd
entry's home, not `$HOME`): a hook means an experiment, and an experiment run
against the real root deletes the live directories of every session on the
host.

On a volume where deleting frees nothing, because snapshots still pin the
blocks, a sweep stops chasing the free-space floor. It keeps only the size cap
until free space comes back, and does not delete everything not held every few
minutes for no gain.

_Rationale:_ the fleet hosts are ZFS. `/home` is excluded from auto-snapshots
(infra's ZFS-Snapshot-Hygiene runbook), but Agent Harbor's own snapshots or a
host's policy can still pin it.
_Observed by:_ `a_root_not_named_cargo_target_is_refused`,
`test_hooks_refuse_a_root_that_is_not_a_throwaway`,
`the_guard_covers_the_knobs_that_blind_the_sweep` and
`below_floor_eviction_stops_when_it_frees_nothing` (CTL-M1), and
`pruning_stays_inside_the_target_root` (CTL-M2).

### CTL-AREQ6: A directory nobody builds goes after N days

A directory whose last build is N or more days old is removed whole, whether
or not the root is over its cap or the volume under its floor, unless it is
held (CTL-AREQ3) or it is the current dev shell's. N is configurable
(`--max-idle-days`) and defaults to 3. "Last build" is the LRU ranking of
CTL-AREQ1: the newest mtime among the paths Cargo writes on every build, never
the directory's own, including those a `--target <triple>` build writes one
level deeper (`<triple>/<profile>/deps`). The pruning of CTL-AREQ2 and CTL-AREQ7 does not count as
a build: it puts back the mtimes it changes, and its own lock, run stamp and
log are not read. The suite records `scripts/run-test-suite.sh` keeps beside
them (a running suite's stamp, a finished suite's use record) are, since a
checkout whose suites run daily without rebuilding is not idle.

The dev shell's detached launch applies the same rule with the same default,
not only the scheduled run (CTL-AREQ9). It is the same decision taken more
often: the launch is hourly at most, and a dir idle for 3 days is just as dead
when a shell opens as when a timer fires. A host without the timer still loses
its dead directories whenever anyone opens a shell there.

_Rationale:_ the cap and the floor are relative to the volume, so on a large
volume a dead directory never reaches them: gpu-server-001's 125 GB directory
stayed for days on a volume under its cap. A checkout that has not built in
3 days costs at most one rebuild when it comes back; one held open is never
touched.
_Observed by:_ `a_dir_idle_past_max_idle_days_goes_under_the_cap`,
`a_triple_build_counts_as_a_build`,
`a_suite_record_counts_as_use_and_the_pruners_files_do_not` and
`argv_and_env_holders_during_the_rename_restore_the_dir` in
`tests/sweep-cargo-target-lru-test`, and
`only_the_unheld_stale_dir_goes_and_live_dirs_are_trimmed` in
`tests/prune-cargo-target-root-test`. Implemented in
`scripts/sweep-cargo-target-lru.sh` (`--max-idle-days`) and `nix/devshell.nix`
(CTL-M3).

### CTL-AREQ7: Units nobody uses go after M days

Inside a directory that stays, a Cargo unit whose last use is M or more days
old is pruned, whether or not its profile is over its cap, in the manner of
cargo-sweep. M is configurable (`--max-unused-days`) and defaults to 3. "Last
use" is CTL-AREQ2's: the newest mtime of the unit's files, the last suite that
recorded it, and the last use of every unit that depends on it, so the
dependency crates every revision links stay as long as anything that links them
is used. That is the last build, or the last suite run through
`scripts/run-test-suite.sh`: running a binary writes nothing. So while a live
cargo (a process named `cargo` or `cargo-*`, such as `cargo-nextest`) builds
into the directory, through its `CARGO_TARGET_DIR` or `CARGO_BUILD_TARGET_DIR`
or a cwd in the checkout the directory belongs to, the age rule waits for the
next run (asked again for each profile once its `.cargo-lock` is held; nixpkgs'
`.cargo-wrapped` counts as a cargo, and so does a `--target-dir` naming the
directory; a `build.target-dir` set only in a config file is not seen): a
`cargo nextest run` that rebuilt nothing would otherwise lose the
binaries it has not reached yet, none of which is held between two tests. An
idle shell carrying `CARGO_TARGET_DIR` does not defer it. Every protection of
CTL-AREQ2 and CTL-AREQ3 applies: a unit used within the hour, a unit of a
running suite, a unit with a held file, and every unit of a profile whose
`.cargo-lock` is held stay.

This is age of last use, not of creation. CTL-AREQ2's finding that "an age
cutoff never removes anything" was about artifacts every revision rebuilds
within the day; the ones this removes are those no build has touched in days,
which the cap alone left in place while it was not reached.

_Rationale:_ the live directories of #692 held `debug/deps` and `debug/build`
entries nothing had used in days, under a cap they never reached.
_Observed by:_ `units_unused_past_max_unused_days_are_pruned_under_the_cap` in
`tests/prune-cargo-target-units-test` (a real two-revision fixture, with the
shared dependency kept by its dependency edge),
`a_live_cargo_defers_age_pruning_of_its_target` there, and
`only_the_unheld_stale_dir_goes_and_live_dirs_are_trimmed` in
`tests/prune-cargo-target-root-test`. Implemented in
`scripts/prune-cargo-target-units.sh` (`--max-unused-days`) (CTL-M3).

### CTL-AREQ8: macOS is covered, through lsof and ps

On macOS "held" is read from lsof and ps instead of `/proc`, with the same
rules: cwd, executable, open files and mappings from one `lsof -F pfn` over all
processes; `CARGO_TARGET_DIR` and `CARGO_BUILD_TARGET_DIR` from the environment
ps prints; argv from ps; the caller's own process tree from `ps -o ppid=`;
mount points from `mount`. Both deleting sweeps run there, and a use-stamp's
owner is identified by its `lstart`, as `scripts/run-test-suite.sh` already
records it on macOS. A listing that cannot be trusted holds everything: lsof or
ps exiting with any status but 0 or timing out, a listing without the caller's
own process, an environment listing that shows no environment even for the
caller. A parent ps cannot name does not make a process the caller's own. The
run then keeps everything and exits 75 (CTL-AREQ9). Not yet run on a real Mac:
should its lsof exit 1 as an ordinary user, the scheduled run reports 75 there
rather than delete. `AH_CARGO_TARGET_HOLDERS=lsof` selects this
backend on Linux, so its tests run on every Linux host with the real lsof.

_Rationale:_ m1's 35 GB directory blocked every push from it while both sweeps
refused macOS. lsof and ps are part of the base system there.
_Observed by:_ `on_macos_the_sweep_evicts_through_lsof`,
`lsof_backend_keeps_every_held_dir`, `lsof_sweep_refuses_inside_a_pid_namespace`,
`lsof_backend_keeps_everything_when_it_cannot_see`,
`a_process_without_a_readable_parent_is_not_ours`
and `mount_output_is_parsed_on_both_systems` in
`tests/sweep-cargo-target-lru-test`;
`on_macos_the_pruner_stamps_and_prunes_through_lsof` in
`tests/prune-cargo-target-units-test`;
`through_lsof_only_the_unheld_stale_dir_goes_and_live_dirs_are_trimmed` in
`tests/prune-cargo-target-root-test`. Implemented in
`scripts/lib/cargo-target-holders.sh` (CTL-M3).

### CTL-AREQ9: It runs on a schedule, without a build

One entry point, `scripts/prune-cargo-target-root.sh` (`just
prune-cargo-target-root`), applies CTL-AREQ6 and then CTL-AREQ7 to every
remaining directory of the root, in the foreground, and prints what it removed
(or, with `--dry-run`, would remove) per directory, with the bytes freed and
the total. The flake package `cargo-target-prune` wraps it as
`ah-cargo-target-prune` with every tool it needs pinned, so a systemd user
timer or a launchd agent can run it on any host with no checkout and no dev
shell. It exits 0 when it ran, including when there was nothing to do; 78 on a
host with no holder backend; 75 when it kept everything because it could not
see the holders this time (a listing it cannot trust, `/proc` unreadable or
namespaced, no `flock`), so a timer tells "could not look" from "nothing to
do"; and another non-zero status when a step failed, among them the LRU
sweep's and the pruner's 124 (cut off by the run bound) and 75 (a lock held
past its holder's bound), CTL-AREQ11.

_Rationale:_ the existing sweeps ran only on dev-shell entry and around test
suites, so a host where nobody built kept everything. Agent Harbor's dev
tooling owns the cache convention; the timer that calls it belongs to the
hosts' configuration (dotfiles), which only needs the package.
_Observed by:_ `dry_run_lists_what_would_go_and_removes_nothing`,
`a_missing_root_is_nothing_to_do`,
`a_run_that_could_not_look_exits_non_zero` and
`the_flake_package_runs_without_the_dev_shell` in
`tests/prune-cargo-target-root-test`. Implemented in
`scripts/prune-cargo-target-root.sh` and `nix/packages.nix` (CTL-M3).

### CTL-AREQ10: A target whose checkout is in use is held

The LRU sweep holds every directory named after a checkout's workspace id
(`<id>` and the `<id>-*` siblings agents make by hand) while:

- a live process, of any kind but the sweep's own, has its cwd in the
  checkout (as far as this user can read their working directories; other users' processes are
  judged by CTL-AREQ3 alone), and the directory was written within
  `--active-checkout-hours`; or
- the checkout's git index, `HEAD` or `HEAD` reflog changed within
  `--active-checkout-hours` (72 h, the age rule's 3 days). The sweep finds the
  checkout through the `.ah-checkout` file the dev shell writes into its target
  directory, and trusts it only when the path hashes to the directory's id.

_Rationale:_ an agent session that is alive but between builds has nothing
open in its target directory. m1's dry run (#692) would have evicted
ux-hunt9's 9-hour-old target for that reason. The agent process itself, or the
shell it runs commands from, sits in the checkout; a session between commands
still commits, checks out and stages. The time limit on the process rule is
there because processes outlive their sessions: on nixos-ci-bare-001 on
2026-11-13, 15 leaked `podman pause` processes, 19 to 22 days old, sat in one
checkout, and without the limit they would hold its target past the age rule
(CTL-AREQ6) for good.
_Observed by:_ `a_live_process_in_the_checkout_holds_its_targets`,
`a_live_process_in_the_checkout_holds_its_targets_via_lsof` and
`recent_git_activity_in_the_checkout_holds_its_target` and
`a_failed_lsof_cwd_listing_holds_everything` in
`tests/sweep-cargo-target-lru-test`. Implemented in
`scripts/sweep-cargo-target-lru.sh`, `scripts/lib/cargo-target-root.sh`,
`scripts/lib/cargo-target-holders.sh` (`ah_process_cwds`) and
`nix/devshell.nix` (CTL-M3).

### CTL-AREQ11: A sweep or prune never holds its locks for ever

Both deleting scripts run one at a time behind an flock, and a run that finds
it taken skips: the LRU sweep per root (`<root>/.lru-sweep/lock`), the unit
pruner per target directory (`<target>/.unit-prune/lock`). The pruner also
holds each profile's `.cargo-lock` while it prunes that profile (CTL-AREQ2),
and every build into the target waits for that lock. So a run that hangs must
not keep any of them:

- **A bound on the run.** The run proper is the script again under
  `timeout(1)`, which after `--max-run-seconds` sends SIGTERM, then SIGKILL
  30 s later, to the run's whole process group. The default is 7200 for the
  sweep and 3600 for the pruner (the longest run measured, a dry run over a
  root with a 945 GiB directory, took about 11 minutes); 0 turns the bound
  off. A lock taken with flock is held by an open file description that every
  subshell and child inherits, so stopping the script alone would not free
  it. The run then exits 124 and says that it was
  cut off and whether its lock is free. Stopping either at any point is safe:
  the sweep renames a directory out of the namespace before deleting it, and
  the next sweep removes what a stopped one left (`.evicting-*`); the pruner
  removes a unit's fingerprint before the rest of it, so Cargo trusts nothing
  a stopped prune half-removed. The pruner's use-stamp and record
  (`--suite-start`, `--suite-end`) are written before the bounded run starts,
  by the process the suite called, so the stamp's owner is never the
  `timeout`. Without `timeout(1)` the run says it is not bounded.
- **A record of the holder.** The run that takes the run lock writes
  `lock-holder` beside it: its pid, its start identity (so a reused pid is not
  taken for it), when it took the lock, and its bound (the run bound plus the
  kill grace and 60 s; 6 h for a run that is not bounded). A run that finds
  the lock taken within that bound skips as before, naming the holder. Past
  it, it reports the lock as stale on stderr — the holder still running, or
  gone while something it started still holds the lock, with that process's
  pid — and exits 75. It never stops the holder: what a hung run needs is for
  someone to look at it. A holder that is gone has released the lock already,
  so its record is history and the next holder overwrites it. A
  `.cargo-lock` gets no record, because Cargo takes it too; the bound is what
  frees it.
- **No self-feeding input.** Neither script, nor the libraries they share,
  feeds a listing to a loop through a here-string. Bash (5.1 on) writes such a
  text of up to 64 KiB into a pipe that the same process reads only
  afterwards. When the kernel does not let that pipe hold all of it (a macOS
  pipe starts at 16 KiB and grows only while kernel pipe memory allows; a Linux
  user over `fs.pipe-user-pages-soft` gets pipes of one or two pages), the
  write blocks for ever. A loop walks the text in memory instead (`ah_split_lines`).

_Rationale:_ on m3 a sweep started on 2026-11-15 held the lock for six days,
until it was killed by hand on 2026-11-21, and every sweep in between only
logged "another sweep holds … lock; skipping" while the root grew. The stuck
process was a command substitution of the holder scan, not the sweep itself:
no children, no CPU time, both ends of a 16 KiB pipe open, and the lock fd
inherited, right after the sweep had measured its 123 GiB root — the third
point's mechanism. The pruner fed the same holder listing to itself the same
way, while holding a `.cargo-lock`.
_Observed by:_ `no_here_string_in_the_sweep_the_pruner_or_their_libraries`,
`the_splitters_parse_large_and_awkward_input_like_read`,
`a_holder_listing_larger_than_a_pipe_buffer_is_read_whole`,
`a_hung_sweep_is_stopped_within_its_bound_and_releases_the_lock`,
`the_run_after_a_stopped_one_sweeps`,
`a_lock_within_its_bound_is_an_ordinary_skip`,
`a_live_holder_past_its_bound_is_reported_and_left_alone`,
`a_lock_held_after_its_recorded_holder_exited_is_reported`,
`a_record_left_by_a_holder_that_is_gone_does_not_block`,
`a_hung_pruner_is_stopped_within_its_bound_and_releases_the_cargo_lock`,
`the_prune_after_a_stopped_one_prunes` and
`a_pruner_lock_held_past_its_bound_is_reported_and_left_alone` in
`tests/cargo-target-run-bound-test`. Implemented in
`scripts/lib/cargo-target-run-bound.sh`, `scripts/lib/cargo-target-holders.sh`,
`scripts/sweep-cargo-target-lru.sh` and `scripts/prune-cargo-target-units.sh`.

## Out of scope

- The Nix store, which has its own budget (infra `mcl.nixStoreBudgetGc`).
- `target/` inside a worktree, which the dev shell no longer uses.
- Hosts with neither `/proc` nor lsof and ps (neither Linux nor macOS, or a
  macOS host without lsof on PATH). Nothing can be proved not held there, so
  CTL-AREQ3 wins over CTL-AREQ1, CTL-AREQ6 and CTL-AREQ7. Asked to sweep or
  prune there anyway, the LRU sweep, the unit pruner and the entry point refuse
  with exit 78 and name the sweeps that do work there, rather than report a
  run that removed nothing.
- The timer itself: it is host configuration (a dotfiles systemd user timer or
  launchd agent) that runs `ah-cargo-target-prune` from the package.
