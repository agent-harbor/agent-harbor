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
  - [x] Stable workload chosen: `CI=1 cargo test -j 1 -- --test-threads=1`
  - [x] Git identity injection for tests that create snapshot commits:
    - Implemented in runner (sets `GIT_AUTHOR_*` / `GIT_COMMITTER_*` if missing)
  - [x] Git-worktree baseline run (CI=1, primed, instances=2):
    - Artifacts: `test-runs/workspacebench/*20251220-042833*/`
  - [x] Git-worktree baseline run (CI=1, primed, instances=5):
    - Artifacts: `test-runs/workspacebench/*20251220-044519*/`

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
  - [x] AgentFS + CoW, CI=1 stable workload (primed, instances=2):
    - Artifacts: `test-runs/workspacebench/*20251220-053613*/`
  - [x] AgentFS + CoW, CI=1 stable workload (primed, instances=5):
    - Artifacts: `test-runs/workspacebench/*20251220-054517*/`
  - [x] AgentFS thread/TID branch-binding repro:
    - Fails pre-fix: `test-runs/workspacebench/agentfs-threadpid-repro-20251220-061502/instances/instance-0.log`
    - Passes post-fix: `test-runs/workspacebench/agentfs-threadpid-repro-fixed-20251220-063320/instances/instance-0.log`
  - [x] AgentFS + CoW, CI=1 stable workload (skip doctests, primed, instances=2):
    - Artifacts: `test-runs/workspacebench/stabletests-agentfs-cow-ci1-prime-i2-skipdoc-20251220-063601/`
    - Result: 0/2 instances succeeded (both exit=101)
      - Instance 1 fails before first test: `failed to write .../invoked.timestamp ... No such file or directory`
      - Instance 0 reaches tests, then fails building proc-macro deps: `darling_core ... required to be available in rlib format`
    - HostFS backstore (this host; `tmp/agentfs-hostfs`) after run:
      - `du -sh`: `37G`
      - `du -s --block-size=1`: `39655828992` bytes

- **Findings (Linux host)**
  - Running with `cargo test -j 1 -- --test-threads=1` eliminates the earlier `agent-browser-profiles` flakiness, but revealed additional issues:
    - Git baseline fails at doc-test compile error in `ah-command-trace-server` example (`crates/ah-command-trace-server/src/lib.rs` line 12 example is stale; `Server::run(...)` now takes two args).
    - AgentFS multi-instance still fails under the stable workload (skip doctests, primed):
      - Instance 1 fails before first test: `failed to write .../invoked.timestamp ... No such file or directory`
      - Instance 0 reaches tests, then fails building proc-macro deps: `darling_core ... required to be available in rlib format`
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
