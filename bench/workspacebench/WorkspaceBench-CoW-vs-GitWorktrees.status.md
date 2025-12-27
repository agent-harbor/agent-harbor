### M1. WorkspaceBench Runner — IN PROGRESS

- **Deliverables**
  - Benchmark spec + plan docs
  - `workspace_bench` runner binary (Rust)
  - Git-provider dry run producing `run.json` + per-instance logs
  - Base priming phase (`--prime-base`) + “before cleanup” disk accounting

- **Verification**
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --help`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy git-worktree --instances 2 -- cargo test -p ah-fs-snapshots-traits -j 1 --no-run`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy ah --fs-snapshots git --working-copy worktree --instances 2 -- cargo test -p ah-fs-snapshots-traits -j 1 --no-run`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy git-worktree --instances 2 --prime-base --prime-fraction 0.05 -- cargo test -p ah-fs-snapshots-traits -j 1 --no-run`
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy git-worktree --instances 2 --prime-base -- cargo test -j 1` (artifacts: `test-runs/workspacebench/20251219-052740/`)
  - [x] `cargo run -p ah-cli --bin workspace_bench -- --strategy ah --fs-snapshots git --working-copy worktree --instances 2 --prime-base -- cargo test -j 1` (artifacts: `test-runs/workspacebench/20251219-051137/`)

- **Implementation Status**
  - Completed: spec/plan/status docs scaffold; runner compiles; Git dry-runs produced `run.json` + per-instance logs under `test-runs/workspacebench/`; fixed Git snapshot provider worktree cleanup token mismatch (was leaving worktrees behind under `~/.cache/ah/git-worktrees`); harness now drains stdout/stderr briefly after child exit and kills the child process group to avoid hangs from spawned daemons; tokio child wait now handled via background channel to avoid `async fn resumed after completion` panic; Mac 5-instance HostFs no-du Git rerun is ok=yes (`/tmp/workspacebench/git-5-warm-hostfs-nodu-20251225-012924/summary.txt`); macOS AgentFS HostFs no-du reruns are ok=yes (`/tmp/workspacebench/agentfs-1-warm-hostfs-nodu-20251226-071755/summary.txt`, `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-20251226-075757/summary.txt`); added `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1` to disable AgentFS per-branch `wsbench-target` redirect for warm-base comparability; backported SIP path rewriting for macOS auto-propagation (`AH_SANDBOX_TOOLS_DIR`) to avoid DYLD stripping by SIP-protected binaries.
  - In progress: rerun AgentFS with `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1` (1-instance then 5-instance) to recheck build-cache reuse:
    - 1-instance (HostFs, `--no-du`, `cargo test -p ah-cli -j 1 -- --test-threads=1`) is green: `/tmp/workspacebench/agentfs-1-warm-hostfs-nodu-inws-ahcli-debug-20251227-105821/summary.txt` (`ok=yes`, `exit_ms` ~130s, `fs_used_bytes_delta_after_cleanup` ~2.3 GiB).
    - 5-instance attempt (same command) is not stable yet: `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-inws-ahcli-20251227-110756/instances/instance-1.log` (`Cargo.lock` parse error) + other instances show build-dir lock contention; likely needs per-instance backstores and/or per-instance target dirs (clonefile-seeded from primed base).
  - Pending: rerun disk-usage passes (`--du-backstore`) for Git + AgentFS now that HostFs no-du is ok=yes; run provider matrix on a host with AgentFS/ZFS/Btrfs; add provider-native disk accounting (ZFS/Btrfs); produce final results table for README/demo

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
  - [x] Ran: `workspace_bench` AgentFS+CoW, 2 instances, primed base (`selected=45/90`):
    - Artifacts: `/run/user/1018/agentfs/agent-harbor-base/test-runs/workspacebench/20251219-080720/`

- **Findings (Linux host)**
  - AgentFS run failures were dominated by `agent-browser-profiles` test flakiness when Rust tests run with multiple threads (fix for benchmarking: run `cargo test ... -- --test-threads=1` or set `RUST_TEST_THREADS=1`).
  - Multi-instance AgentFS run showed build-directory contention (`Blocking waiting for file lock on build directory`), consistent with branch selection being bound to the harness process (not per spawned instance process).
  - `statvfs()` disk deltas on the AgentFS mount reported `0` on this host; disk accounting should also measure the underlying HostFS root for meaningful numbers.

- **Key Source Files**
  - `crates/ah-cli/src/bin/workspace_bench.rs`
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`
  - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.status.md`
  - `crates/agentfs-fuse-host/src/adapter.rs`
  - `crates/ah-fs-snapshots-daemon/src/fuse_manager.rs`
  - `crates/ah-fs-snapshots/src/git.rs`
