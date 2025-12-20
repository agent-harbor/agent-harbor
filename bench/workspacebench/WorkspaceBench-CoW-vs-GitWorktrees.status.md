### M1. WorkspaceBench Runner — IN PROGRESS

- **Deliverables**
  - Benchmark spec + plan docs
  - `workspace_bench` runner binary (Rust)
  - Background-run helper script under `bench/workspacebench/`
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

- **Implementation Status**
  - Completed: spec/plan/status docs scaffold; runner compiles; Git dry-runs produced `run.json` + per-instance logs under `test-runs/workspacebench/`; fixed Git snapshot provider worktree cleanup token mismatch (was leaving worktrees behind under `~/.cache/ah/git-worktrees`)
  - Pending: run provider matrix on a host with ZFS/Btrfs; add provider-native disk accounting (ZFS/Btrfs); produce final results table for README/demo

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
  - [x] AgentFS thread/TID branch-binding repro:
    - Fails pre-fix: `test-runs/workspacebench/agentfs-threadpid-repro-20251220-061502/instances/instance-0.log`
    - Passes post-fix: `test-runs/workspacebench/agentfs-threadpid-repro-fixed-20251220-063320/instances/instance-0.log`
  - [x] HostFS backstore disk accounting captured via `du -sh tmp/agentfs-hostfs`:
    - +2 instances: `test-runs/workspacebench/stable-subset-agentfs-cow-ci1-prime0.5-i2-20251220-094813/hostfs-du-before.txt` → `hostfs-du-after.txt`
    - +5 instances: `test-runs/workspacebench/stable-subset-agentfs-cow-ci1-prime0.5-i5-20251220-100208/hostfs-du-before.txt` → `hostfs-du-after.txt`

- **Findings (Linux host)**
  - Full-workspace `cargo test` is not a stable workload on this host (there are environment-dependent tests and some historically-broken doctests), so the Linux headline runs use the stable subset documented in `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`.
  - **Latest Linux stable-subset results** (all with `CI=1`, `--prime-base --prime-fraction 0.5`):

    | Run                                                          | Strategy              | Instances | Passed | Prime (ms) | Setup ms (min/med/max) | First test ms (min/med/max)     | Exit ms (min/med/max)           | Disk delta (physical)                              |
    | ------------------------------------------------------------ | --------------------- | --------- | ------ | ---------- | ---------------------- | ------------------------------- | ------------------------------- | -------------------------------------------------- |
    | `stable-subset-agentfs-cow-ci1-prime0.5-i2-20251220-094813`  | AgentFS + cow-overlay | 2         | 2/2    | 2,434      | 25 / 1,417 / 2,810     | 401,894 / 600,969 / 800,045     | 406,074 / 604,596 / 803,119     | HostFS `+2,565,942,784` bytes (`du -sh 36G → 38G`) |
    | `stable-subset-agentfs-cow-ci1-prime0.5-i5-20251220-100208`  | AgentFS + cow-overlay | 5         | 5/5    | 2,485      | 25 / 5,556 / 11,095    | 416,975 / 1,237,475 / 2,055,844 | 422,634 / 1,241,755 / 2,058,954 | HostFS `+6,406,916,096` bytes (`du -sh 38G → 44G`) |
    | `stable-subset-git-worktree-ci1-prime0.5-i2-20251220-103730` | git worktree          | 2         | 2/2    | 20,578     | 81 / 132 / 184         | 167,767 / 167,798 / 167,830     | 171,244 / 171,293 / 171,342     | FS `+2,485,518,336` bytes (from `statvfs`)         |
    | `stable-subset-git-worktree-ci1-prime0.5-i5-20251220-104440` | git worktree          | 5         | 5/5    | 419        | 75 / 261 / 429         | 181,557 / 181,655 / 182,604     | 185,115 / 185,225 / 185,703     | FS `+5,997,592,576` bytes (from `statvfs`)         |

  - **AgentFS parallelism caveat**: the AgentFS runs show `Blocking waiting for file lock on build directory` in `instances/*.log` (example: `test-runs/workspacebench/stable-subset-agentfs-cow-ci1-prime0.5-i5-20251220-100208/instances/instance-0.log`). This is consistent with cargo’s `target/.cargo-lock` living in the shared lower layer under lazy materialization, causing cross-branch lock contention and effectively serializing the 5 “parallel” builds.
  - Caution: running `git checkout` in the AgentFS-mounted base repo produced a `D`-state process that could not be killed; recovery required lazy unmount + daemon restart.
  - `statvfs()` disk deltas on the AgentFS mount reported `0` on this host; disk accounting should also measure the underlying HostFS root for meaningful numbers.
  - **Root cause for the “ENOENT build-script-build” failures** (fixed):
    - AgentFS FUSE receives request `pid` as a Linux thread ID (TID). The host previously registered/process-mapped branches by that raw `pid`, while `branch_bind` binds by the process TGID. Multithreaded processes (e.g. `cargo`, `rustc`) ended up with a mixed branch view across threads, leading to missing build artifacts and cross-instance lock contention.
    - Repro (before fix): `test-runs/workspacebench/agentfs-threadpid-repro-20251220-061502/instances/instance-0.log` shows `reader_ok False FileNotFoundError(...)` inside a single process with two threads.
    - Fix: `crates/agentfs-fuse-host/src/adapter.rs` now maps `pid` → `Tgid` from `/proc/<pid>/status` before registering the process, so all threads share one branch binding.
    - Repro (after fix): `test-runs/workspacebench/agentfs-threadpid-repro-fixed-20251220-063320/instances/instance-0.log` shows `reader_ok True`.
  - **Daemon mount pitfall (this host)**: `fuser` implicitly adds `allow_other` when `auto_unmount` is enabled; since `/etc/fuse.conf` does not enable `user_allow_other`, mounts must run with `AGENTFS_FUSE_AUTO_UNMOUNT=0` (documented in the spec).

- **Key Source Files**
  - `crates/ah-cli/src/bin/workspace_bench.rs`
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.status.md`
  - `crates/agentfs-fuse-host/src/adapter.rs`
  - `crates/ah-fs-snapshots-daemon/src/fuse_manager.rs`
  - `crates/ah-fs-snapshots/src/git.rs`
