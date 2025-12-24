<!-- cspell:ignore lockfix directio targetinodes logicalused syncfs -->

### M1. WorkspaceBench Runner — IN PROGRESS

- **Deliverables**
  - Benchmark spec + plan docs
  - `workspace_bench` runner binary (Rust)
  - Background-run helper script under `bench/workspacebench/`
  - Prime-only mode to split priming from measured runs
  - Git-provider dry run producing `run.json` + per-instance logs
  - Base priming phase (`--prime-base`) + “before cleanup” disk accounting
  - Deterministic git identity for tests that create commits

- **Verification**
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --help`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy git-worktree --instances 2 -- cargo test -p ah-fs-snapshots-traits -j 1 --no-run`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy ah --fs-snapshots git --working-copy worktree --instances 2 -- cargo test -p ah-fs-snapshots-traits -j 1 --no-run`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy git-worktree --instances 2 --prime-base --prime-fraction 0.05 -- cargo test -p ah-fs-snapshots-traits -j 1 --no-run`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy git-worktree --instances 2 --prime-base -- cargo test -j 1` (artifacts: `test-runs/workspacebench/20251219-052740/`)
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy ah --fs-snapshots git --working-copy worktree --instances 2 --prime-base -- cargo test -j 1` (artifacts: `test-runs/workspacebench/20251219-051137/`)
  - [x] Stable workload chosen (Linux): `CI=1 cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1`
  - [x] Git identity injection for tests that create snapshot commits:
    - Implemented in runner (sets `GIT_AUTHOR_*` / `GIT_COMMITTER_*` if missing)
  - [x] Git-worktree baseline run (CI=1, primed, instances=2, stable subset):
    - Artifacts: `test-runs/workspacebench/stable-subset-git-worktree-ci1-prime0.5-i2-20251220-103730/`
  - [x] Git-worktree baseline run (CI=1, primed, instances=5, stable subset):
    - Artifacts: `test-runs/workspacebench/stable-subset-git-worktree-ci1-prime0.5-i5-20251220-104440/`
  - [x] ZFS provider matrix smoke run (instances=1): `WSBENCH_INSTANCES=1 bench/workspacebench/repro_zfs_provider_matrix.sh`
    - Artifacts: `/tmp/wsbench-matrix-20251224-083922/`

- **Implementation Status**
  - Completed: spec/plan/status docs scaffold; runner compiles; `--prime-only` mode added to split priming from measured runs (summary includes `prime_only`); prime selection always includes packages from the benchmark command’s `-p/--package` flags; Git dry-runs produced `run.json` + per-instance logs under `test-runs/workspacebench/`; fixed Git snapshot provider worktree cleanup token mismatch (was leaving worktrees behind under `~/.cache/ah/git-worktrees`); prime now builds the command packages in a dedicated cargo invocation to avoid feature-unified artifacts (extra packages are primed separately, appended to prime log); Linux/ZFS: flush primed artifacts with `syncfs()` before snapshot/clone workspace provisioning (avoids corrupted binaries / `Exec format error` in clones).
  - Pending: run provider matrix on a host with Btrfs; add provider-native disk accounting for Btrfs; produce final results table for README/demo

  - **ZFS provider matrix (instances=1, `--prime-fraction 0.001`)** (artifacts: `/tmp/wsbench-matrix-20251224-083922/`)
    - `ah-agentfs-cow`: `zfs_used_delta=21,587,968` bytes; `first_test_ms_median=1,959`
    - `ah-auto-on-agentfs`: `zfs_used_delta=21,626,880` bytes; `first_test_ms_median=1,916` (auto → `AgentFs`)
    - `ah-zfs-cow`: `zfs_used_delta=8,335,360` bytes; `first_test_ms_median=627`
    - `ah-auto-on-hostfs`: `zfs_used_delta=8,370,688` bytes; `first_test_ms_median=600` (auto → `Zfs`)
    - `ah-git-worktree`: `zfs_used_delta=1,302,394,880` bytes; `first_test_ms_median=163,692`
    - `manual-git-worktree`: `zfs_used_delta=1,211,723,776` bytes; `first_test_ms_median=163,978`

### M2. AgentFS (cow-overlay) — Linux Smoke Run — IN PROGRESS

- **Deliverables**
  - AgentFS daemon start recipe for this host (NixOS)
  - AgentFS + `cow-overlay` run artifacts + failure analysis
  - Document limitations impacting multi-instance results

- **Verification**
  - [x] `cargo test -p ah-fs-snapshots-daemon`
  - [x] `cargo test -p ah-fs-snapshots --features agentfs`
  - [x] `cargo test -p agentfs-fuse-host --features fuse`
  - [x] Started snapshots daemon with HostFS backstore outside `/run/user`:
    - `AGENTFS_FUSE_ALLOW_OTHER=0 AGENTFS_FUSE_ALLOW_ROOT=0 AGENTFS_FUSE_AUTO_UNMOUNT=0 AGENTFS_FUSE_BACKSTORE=hostfs AGENTFS_FUSE_HOSTFS_ROOT="$PWD/tmp/agentfs-hostfs" just start-ah-fs-snapshots-daemon`
  - [x] Re-created base worktree inside mount after daemon restart:
    - `git -c core.symlinks=false worktree add --detach /run/user/1018/agentfs/agent-harbor-base <commit>`
  - [x] AgentFS + CoW, CI=1 stable subset (primed, instances=2):
    - Artifacts: `test-runs/workspacebench/stable-subset-agentfs-cow-ci1-prime0.5-i2-20251220-094813/`
  - [x] AgentFS + CoW, CI=1 stable subset (primed, instances=5):
    - Artifacts: `test-runs/workspacebench/stable-subset-agentfs-cow-ci1-prime0.5-i5-20251220-100208/`
  - [x] AgentFS + CoW (direct-io + lock forwarding) regression (primed, instances=2):
    - Fails 1/2 with rustc `memory map must have a non-zero length`
    - Artifacts: `test-runs/workspacebench/stable-subset-agentfs-cow-lockfix-directio-ci1-prime0.5-i2-20251221-171201/`
  - [x] AgentFS + CoW (direct-io + target inode isolation) stable subset (primed, instances=2):
    - Artifacts: `test-runs/workspacebench/stable-subset-agentfs-cow-targetinodes-directio-ci1-prime0.5-i2-20251221-180246/`
  - [x] AgentFS + CoW (direct-io + target inode isolation) stable subset (primed, instances=5):
    - Artifacts: `test-runs/workspacebench/stable-subset-agentfs-cow-targetinodes-directio-ci1-prime0.5-i5-20251221-183020/`
  - [x] Git-worktree baseline run (CI=1, primed, instances=2, stable subset):
    - Artifacts: `test-runs/workspacebench/stable-subset-git-worktree-ci1-prime0.5-i2-20251221-185723/`
  - [x] Git-worktree baseline run (CI=1, primed, instances=5, stable subset):
    - Artifacts: `test-runs/workspacebench/stable-subset-git-worktree-ci1-prime0.5-i5-20251221-190133/`
  - [x] AgentFS thread/TID branch-binding repro:
    - Fails pre-fix: `test-runs/workspacebench/agentfs-threadpid-repro-20251220-061502/instances/instance-0.log`
    - Passes post-fix: `test-runs/workspacebench/agentfs-threadpid-repro-fixed-20251220-063320/instances/instance-0.log`
  - [x] HostFS backstore disk accounting captured via `du -sh tmp/agentfs-hostfs`:
    - +2 instances: `test-runs/workspacebench/stable-subset-agentfs-cow-ci1-prime0.5-i2-20251220-094813/hostfs-du-before.txt` → `hostfs-du-after.txt`
    - +5 instances: `test-runs/workspacebench/stable-subset-agentfs-cow-ci1-prime0.5-i5-20251220-100208/hostfs-du-before.txt` → `hostfs-du-after.txt`

- **Findings (Linux host)**
  - Full-workspace `cargo test` is not a stable workload on this host (there are environment-dependent tests and some historically-broken doctests), so the Linux headline runs use the stable subset documented in `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`.
  - **Latest Linux stable-subset results** (all with `CI=1`, `--prime-base --prime-fraction 0.5`):

    | Run                                                                               | Strategy              | Instances | Passed | Prime (ms) | Setup ms (min/med/max) | First test ms (min/med/max)       | Exit ms (min/med/max)             | Disk delta (physical)                       |
    | --------------------------------------------------------------------------------- | --------------------- | --------- | ------ | ---------- | ---------------------- | --------------------------------- | --------------------------------- | ------------------------------------------- |
    | `stable-subset-agentfs-cow-targetinodes-directio-ci1-prime0.5-i2-20251221-180246` | AgentFS + cow-overlay | 2         | 2/2    | 973,568    | 22 / 1,373 / 2,724     | 636,544 / 640,243 / 643,942       | 641,000 / 643,300 / 645,601       | HostFS `+1,273,750,528` bytes (runner `du`) |
    | `stable-subset-agentfs-cow-targetinodes-directio-ci1-prime0.5-i5-20251221-183020` | AgentFS + cow-overlay | 5         | 5/5    | 2,401      | 39 / 5,460 / 11,010    | 1,543,707 / 1,559,800 / 1,559,800 | 1,548,786 / 1,565,206 / 1,570,864 | HostFS `+6,408,498,176` bytes (runner `du`) |
    | `stable-subset-git-worktree-ci1-prime0.5-i2-20251221-185723`                      | git worktree          | 2         | 2/2    | 4,308      | 73 / 115 / 157         | 167,952 / 167,986 / 168,021       | 171,112 / 171,142 / 171,173       | FS `+2,864,185,344` bytes (from `statvfs`)  |
    | `stable-subset-git-worktree-ci1-prime0.5-i5-20251221-190133`                      | git worktree          | 5         | 5/5    | 363        | 72 / 238 / 402         | 181,775 / 181,937 / 183,097       | 184,854 / 185,214 / 186,230       | FS `+6,849,560,576` bytes (from `statvfs`)  |

  - **Priming interpretation (important)**:
    - Git worktrees do **not** inherit a prebuilt `target/` from the base repo (it’s untracked output), so `--prime-base` primarily warms shared `~/.cargo` downloads and does not prevent each worktree from producing its own compiled outputs.
    - Whole-run disk deltas include bytes written during priming; “warming more” inside one run usually increases the reported deltas even if the per-instance incremental work decreases. For a clearer CoW vs worktree story, we should record a post-prime baseline (or split “prime once” and “spawn N” into separate runs).

  - **AgentFS target inode isolation (fix)**:
    - With path-stable inodes under `target/`, parallel branch builds could corrupt artifacts (rustc error: `memory map must have a non-zero length`), even with `AGENTFS_FUSE_DIRECT_IO=1` and remote lock forwarding.
    - Fix: make `target/` inode mappings branch-scoped in `crates/agentfs-fuse-host/src/adapter.rs` (keyed by AgentFS branch id) to prevent the kernel from conflating inode metadata/pagecache across branches.
    - Repro (pre-fix): `test-runs/workspacebench/stable-subset-agentfs-cow-lockfix-directio-ci1-prime0.5-i2-20251221-171201/instances/instance-1.log`
    - Verified (post-fix): the `stable-subset-agentfs-cow-targetinodes-directio-*` runs pass for instances=2 and instances=5.
  - Caution: running `git checkout` in the AgentFS-mounted base repo produced a `D`-state process that could not be killed; recovery required lazy unmount + daemon restart.
  - `statvfs()` disk deltas on the AgentFS mount reported `0` on this host; disk accounting also measures the underlying HostFS root via `du` (runner uses `AGENTFS_FUSE_HOSTFS_ROOT` when set).
  - **ZFS dataset accounting (runner `zfs_*` fields, `--no-du`)** (split prime-only; commit `97fa2167`; dataset `zfs_root/root`):
    - Run root: `/tmp/wsbench-cow-vs-worktree-20251223-103235/runs3/`
    - Prime-only (AgentFS base, `--prime-fraction 0.5`): `/tmp/wsbench-cow-vs-worktree-20251223-103235/runs3/agentfs-prime0.5/`
    - Warm-base (AgentFS + cow-overlay, i=5): `/tmp/wsbench-cow-vs-worktree-20251223-103235/runs3/agentfs-i5/`
    - Baseline (git worktree, i=5): `/tmp/wsbench-cow-vs-worktree-20251223-103235/runs3/git-i5-97fa2167/`
    - Repro script check (2025-12-24): `/tmp/wsbench-cow-vs-worktree-20251224-014447/`
      - ZFS `used` deltas: `prime_only_used_delta=8653312`, `agentfs_used_delta=160768`, `git_worktree_used_delta=7076382208` (`git/agentfs_ratio=44016.11`)
      - Timing medians: AgentFS `first_test_ms=14301`, git `first_test_ms=183015` (`first_test_ms_git/agentfs_ratio=12.80`)

    | Run                       | Setup ms (min/med/max) | First test ms (min/med/max) | Exit ms (min/med/max)       | ZFS used Δ bytes (before/after cleanup) | ZFS logicalused Δ bytes (before/after cleanup) |
    | ------------------------- | ---------------------- | --------------------------- | --------------------------- | --------------------------------------- | ---------------------------------------------- |
    | AgentFS prime-only 0.5    | -                      | -                           | -                           | +6,189,737,472 / +6,189,737,472         | +15,381,707,264 / +15,381,707,264              |
    | AgentFS (cow-overlay) i=5 | 69 / 240 / 368         | 10,541 / 10,549 / 10,551    | 14,550 / 14,753 / 14,754    | +147,968 / +147,968                     | +627,200 / +627,200                            |
    | git worktree i=5          | 72 / 230 / 399         | 180,715 / 181,191 / 181,676 | 184,191 / 184,943 / 185,229 | +5,686,219,264 / +533,301,248           | +14,004,157,952 / +1,340,539,904               |

    Interpretation:
    - This is “real disk” proof: ZFS `used` is physical bytes, and with a warm base the AgentFS CoW run adds ~145 KiB while git worktrees add ~5.30 GiB for the same workload/commit.
    - Prefer the **before cleanup** delta for “N live workspaces” footprint; ZFS `used` can lag after deletes (and `zfs_root/root` includes unrelated host writes), so for publishable runs prefer a dedicated dataset for the backstore.

    Publishable (isolated dataset, multi-trial):
    - Script: `bench/workspacebench/repro_zfs_publishable_trials.sh` (creates a dedicated ZFS dataset, starts an AgentFS mount with HostFS backstore inside it, and verifies workspace temp roots are also on the dataset).
    - Run (5 trials): dataset `zfs_root/root/wsbench-20251224-052546-0846d645fbee` mounted at `/tmp/wsbench-zfs-20251224-052546/`
    - Warm base: `--prime-only --prime-fraction 0.001` (effectively primes only the command packages from `-p ...` flags).
    - Disk metric used: `zfs_used_bytes_before_cleanup - baseline_used_after_prime` (avoids negative deltas from ZFS “used” lag after deletes).
    - Results (median / p95):
      - AgentFS used Δ since prime: `101096960` / `101821440` bytes (~96.4 / 99.5 MiB)
      - git worktree used Δ since prime: `7099416064` / `7112990720` bytes (~6.61 / 6.62 GiB)
      - AgentFS first_test_ms: `9639` / `9837`
      - git worktree first_test_ms: `181731` / `181915`
      - Ratios (git / AgentFS): disk `70.22x`, first_test `18.85x`

    Publishable reruns (2025-12-24, commit `0846d645fbee`, 5 trials each; artifacts under each mountpoint):
    - Prime fraction `0.001`: dataset `zfs_root/root/wsbench-20251224-135318-0846d645fbee` mounted at `/tmp/wsbench-zfs-20251224-135318/` (`baseline_used_bytes_after_prime=1749609472`)
      - AgentFS used Δ since prime (median/p95): `22458880` / `23179264` bytes
      - git worktree used Δ since prime (median/p95): `6039021056` / `6377815040` bytes
      - first_test_ms AgentFS vs git (median/p95): `9680` / `9874` vs `180100` / `180754` (ratio `18.61x`)
      - Disk ratio (git/AgentFS): `268.89x` (total-at-peak incl. prime baseline: `4.40x`)
    - Prime fraction `0.01`: dataset `zfs_root/root/wsbench-20251224-173733-0846d645fbee` mounted at `/tmp/wsbench-zfs-20251224-173733/` (`baseline_used_bytes_after_prime=1664243200`)
      - AgentFS used Δ since prime (median/p95): `107819008` / `108550656` bytes
      - git worktree used Δ since prime (median/p95): `6123671552` / `6194722816` bytes
      - first_test_ms AgentFS vs git (median/p95): `9695` / `9915` vs `179747` / `180302` (ratio `18.54x`)
      - Disk ratio (git/AgentFS): `56.80x` (per-trial range `56.42x..57.45x`; total-at-peak incl. prime baseline: `4.40x`)
    - Prime fraction `0.1`: dataset `zfs_root/root/wsbench-20251224-142149-0846d645fbee` mounted at `/tmp/wsbench-zfs-20251224-142149/` (`baseline_used_bytes_after_prime=2098429440`)
      - AgentFS used Δ since prime (median/p95): `14348800` / `15084544` bytes
      - git worktree used Δ since prime (median/p95): `6012141056` / `6101022208` bytes
      - first_test_ms AgentFS vs git (median/p95): `9796` / `9832` vs `179952` / `180044` (ratio `18.37x`)
      - Disk ratio (git/AgentFS): `419.00x` (per-trial range `394.81x..437.65x`; total-at-peak incl. prime baseline: `3.84x`)
    - Prime fraction `0.5`: dataset `zfs_root/root/wsbench-20251224-144750-0846d645fbee` mounted at `/tmp/wsbench-zfs-20251224-144750/` (`baseline_used_bytes_after_prime=8232144896`)
      - AgentFS used Δ since prime (median/p95): `4737024` / `5478400` bytes
      - git worktree used Δ since prime (median/p95): `5945951744` / `6020894720` bytes
      - first_test_ms AgentFS vs git (median/p95): `10148` / `10411` vs `179655` / `179887` (ratio `17.70x`)
      - Disk ratio (git/AgentFS): `1255.21x` (per-trial range `1085.34x..1489.48x`; total-at-peak incl. prime baseline: `1.72x`)

    Notes:
    - The “disk ratio” above is **incremental physical bytes since the post-prime baseline**. With heavier priming, the AgentFS incremental delta gets very small (MiB), so the ratio can look enormous even though total disk at peak (including the warmed base) is only a few ×.
    - The “total-at-peak incl. warm base” ratio can _decrease_ as you prime more because it is roughly: `(baseline_used_after_prime + git_delta) / (baseline_used_after_prime + agentfs_delta)`. Priming increases `baseline_used_after_prime` (often by GiB), which compresses the total ratio toward `1.0x` even if AgentFS is saving more on the incremental `delta` (e.g., prime `0.1` → AgentFS Δ ~14 MiB vs prime `0.5` → AgentFS Δ ~5 MiB).
    - With `n=5`, reported p95 is the max (nearest-rank).

  - **Root cause for the “ENOENT build-script-build” failures** (fixed):
    - AgentFS FUSE receives request `pid` as a Linux thread ID (TID). The host previously registered/process-mapped branches by that raw `pid`, while `branch_bind` binds by the process TGID. Multithreaded processes (e.g. `cargo`, `rustc`) ended up with a mixed branch view across threads, leading to missing build artifacts and cross-instance lock contention.
    - Repro (before fix): `test-runs/workspacebench/agentfs-threadpid-repro-20251220-061502/instances/instance-0.log` shows `reader_ok False FileNotFoundError(...)` inside a single process with two threads.
    - Fix: `crates/agentfs-fuse-host/src/adapter.rs` now maps `pid` → `Tgid` from `/proc/<pid>/status` before registering the process, so all threads share one branch binding.
    - Repro (after fix): `test-runs/workspacebench/agentfs-threadpid-repro-fixed-20251220-063320/instances/instance-0.log` shows `reader_ok True`.
  - **Additional ENOENT source (hardlink creation) + fix**:
    - Cargo uses hardlinks to create stable build-script names under `target/debug/build/*` (`build_script_build-*` → `build-script-build`). When a branch view contained only one hardlink name, AgentFS's FUSE `link` implementation could resolve the source inode to a path that didn’t exist in that branch and return ENOENT.
    - Fix: `crates/agentfs-core/src/vfs.rs` adds `link_node()` and `crates/agentfs-fuse-host/src/adapter.rs` uses it so `link` operates on the inode’s node id directly.
    - Verified: new stable-subset runs on AgentFS pass for `--instances 5` (see `/tmp/wsbench-cow-vs-worktree-20251223-074912/runs2/agentfs-i5/`).
  - **Daemon mount pitfall (this host)**: `fuser` implicitly adds `allow_other` when `auto_unmount` is enabled; since `/etc/fuse.conf` does not enable `user_allow_other`, mounts must run with `AGENTFS_FUSE_AUTO_UNMOUNT=0` (documented in the spec).

- **Key Source Files**
  - `crates/ah-cli/src/bin/workspace_bench.rs`
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.status.md`
  - `crates/agentfs-fuse-host/src/adapter.rs`
  - `crates/ah-fs-snapshots-daemon/src/fuse_manager.rs`
  - `crates/ah-fs-snapshots/src/git.rs`
