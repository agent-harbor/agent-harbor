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
  - Completed: reran AgentFS with `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1` (1-instance then 5-instance) to recheck build-cache reuse on macOS:
    - 1-instance (HostFs, `--no-du`, `cargo test -p ah-cli -j 1 -- --test-threads=1`) is green: `/tmp/workspacebench/agentfs-1-warm-hostfs-nodu-inws-ahcli-20251227-213924/summary.txt` (`ok=yes`).
    - 5-instance (HostFs, `--no-du`, `cargo test --locked -p ah-cli -j 1 -- --test-threads=1`) is now green after adding explicit STOP→bind(PID)→CONT on macOS + lockfile mitigations: `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-inws-ahcli-locked-bypasslock-20251227-221907/summary.txt` (all instances `ok=yes`).
  - Completed: fair 5-instance Git vs AgentFS comparison for ah-cli `--lib` workload (same command; builds `llm-api-proxy` + `ah` then runs `cargo test -p ah-cli --lib`):
    - Git worktrees (ok=yes): `/tmp/workspacebench/git-5-warm-hostfs-nodu-ahcli-lib-ahbin-20251228-024806/summary.txt`
    - AgentFS in-workspace `target/` (ok=yes; requires `AH_ENABLE_AGENTFS_PROVIDER=1` + `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1`): `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-inws-ahcli-lib-ahbin-20251228-025925/summary.txt`
    - Results: ~3.2× faster (exit) and ~12.7× lower disk growth (before cleanup) than Git worktrees for this workload.
  - Completed: rebased rerun using `just wsbench-macos-cow-vs-worktree` (same workload/flags, `--no-du`, `--prime-fraction 0.5`) showed much higher timing variance and unreliable APFS `statvfs` deltas:
    - 1-instance: `/tmp/wsbench-mac-fair-i1-20251228-122407/agentfs-i1/summary.txt`, `/tmp/wsbench-mac-fair-i1-20251228-122407/git-i1/summary.txt`
      - Note: AgentFS is `ok=no` (12 failing `ah-cli --lib` tests, see instance log); Git is `ok=yes`.
    - 5-instance: `/tmp/wsbench-mac-fair-i5-20251228-130754/agentfs-i5/summary.txt`, `/tmp/wsbench-mac-fair-i5-20251228-130754/git-i5/summary.txt`
      - Note: AgentFS is `ok=no` (same 12 failing `ah-cli --lib` tests, in every instance log); Git is `ok=yes`.
      - Git median is faster but had stragglers due to cargo package-cache lock; `statvfs` delta went negative on APFS.
  - Completed: HEAD rerun of the macOS repro harness (1 instance, commit `41f089d8`) shows AgentFS still failing the same test set:
    - AgentFS (ok=no): `/tmp/wsbench-mac-head-i1-20251229-013004/agentfs-i1/summary.txt`
    - Git (ok=yes): `/tmp/wsbench-mac-head-i1-20251229-013004/git-i1/summary.txt`
  - Completed: fixed macOS AgentFS reruns (2025-12-29) by:
    - Normalizing `/tmp/...` → `/private/tmp/...` in the macOS interpose shim before forwarding (avoids Cargo `ENOENT` when paths mix the two spellings).
    - Using `BASH_ENV` for `bash -lc ...` workloads to keep CommandLineTools toolchain bins ahead of SIP-protected `/usr/bin/*` wrappers (so child processes don’t drop/ignore `DYLD_INSERT_LIBRARIES` under AgentFS).
    - Reruns (both ok=yes, `--no-du`, `--prime-base`, `--prime-fraction 0.5`, `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1`):
      - 1-instance: `/tmp/wsbench-macos-fixpath-i1-20251229-082417/agentfs-i1/summary.txt`, `/tmp/wsbench-macos-fixpath-i1-20251229-082417/git-i1/summary.txt`
      - 5-instance: `/tmp/wsbench-macos-fixpath-i5-20251229-090140/agentfs-i5/summary.txt`, `/tmp/wsbench-macos-fixpath-i5-20251229-090140/git-i5/summary.txt`
      - 5-instance result: AgentFS ~2.7× lower disk growth and ~1.5× faster (exit) than Git worktrees for this workload.
  - Completed: fair 5-instance macOS rerun (prime-base, no-du, in-workspace target) with latest fixes:
    - AgentFS: `/tmp/wsbench-macos-fair-20260102-042123/agentfs-i5/summary.txt`
    - Git: `/tmp/wsbench-macos-fair-20260102-042123/git-i5/summary.txt`
    - Results: AgentFS ~1.50x faster (exit) and ~2.90x lower `fs_used_bytes_delta_before_cleanup` than Git worktrees.
  - Completed: disk-focused run with `--du-backstore` (2 instances) finished; backstore still reports 0 bytes:
    - AgentFS: `/tmp/wsbench-macos-disk-20260102-045951/agentfs-i2/summary.txt`
    - Git: `/tmp/wsbench-macos-disk-20260102-045951/git-i2/summary.txt`
  - Completed: snapshot priming rerun still fails after env propagation:
    - `/tmp/wsbench-macos-cow-vs-worktree-20260102-071352/agentfs-i1/prime-agentfs.log` (`libsqlite3-sys` missing `out/bindgen.rs`).
  - Completed: snapshot priming with spawn+interpose logs still fails:
    - `/tmp/wsbench-macos-cow-vs-worktree-20260102-100037/agentfs-i1/prime-agentfs.log` (no `handshake ok exe=build-script-build`; `fd_open` failures on build-script outputs).
  - Completed: disk-focused rerun with `--du-backstore` still reports 0 bytes:
    - AgentFS: `/tmp/wsbench-macos-disk-20260102-085548/agentfs-i2/summary.txt`
    - Git: `/tmp/wsbench-macos-disk-20260102-085548/git-i2/summary.txt`
  - Completed: backstore smoke run still shows empty backstore root:
    - `/tmp/wsbench-macos-backstore-smoke-20260102-111014/agentfs-smoke/summary.txt` (backstore `du -sk = 0`)
  - Completed: daemon log capture run shows agentfs-daemon launched with runtime backstore root:
    - Logs: `/tmp/wsbench-agentfs-daemon-logs-20260102-111323/ah-fs-snapshots-daemon.log`, `/tmp/wsbench-agentfs-daemon-logs-20260102-111323/agentfs-daemon.log`
    - `agentfs-daemon` argv shows `--backstore-root /var/folders/.../agentfs-driver-PgDAUW/backstore` (run: `/tmp/wsbench-macos-backstore-daemon-20260102-111323/agentfs-smoke/run.json`)
  - Completed: published macOS results summary (note: AgentFS snapshot priming not enabled):
    - `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.results.md`
  - Completed: backstore propagation is now wired end-to-end (daemon mount request includes backstore mode/root/prefer-native-snapshots; interpose env rewrite forwards backstore + target env; `workspace_bench` aligns `AGENTFS_BACKSTORE_ROOT` with `--du-backstore`).
  - Completed: snapshot priming debug run with env propagation + spawn log succeeded but likely cached:
    - `/tmp/wsbench-debug-run-20260103-040202/prime.log`
    - `/tmp/wsbench-debug-run-20260103-040202/run.json`
  - Pending: fix HostFs backstore accounting (latest rerun still reported 0 bytes with `--du-backstore`); rerun disk-focused `--du-backstore` now that backstore propagation is wired; run provider matrix on a host with AgentFS/ZFS/Btrfs; add provider-native disk accounting (ZFS/Btrfs); produce final results table for README/demo; fix macOS AgentFS snapshot-seeded priming (`AH_WS_BENCH_AGENTFS_PRIME_SNAPSHOT=1`) which still fails (ring/ranlib ENOENT; interrupted artifacts: `/tmp/wsbench-macos-cow-vs-worktree-20251229-134901/agentfs-i1/prime-agentfs.log`; follow-up focused repro: `/private/tmp/wsbench-macos-snapshotprime-tracefcopy-i1-20251229-171336/agentfs-i1/prime-agentfs.log`; follow-up repro with daemon `Response::Error` surfaced: `/private/tmp/wsbench-snapshotprime-i1-20251230-052851/prime-agentfs.log`; follow-up spawn+trace: `/tmp/wsbench-macos-snapshotprime-20251230-081338/agentfs-i1/prime-agentfs.log`; follow-up fail-fast+trace+spawn-log: `/tmp/wsbench-macos-snapshotprime-error-20251230-173107/agentfs-i1/prime-agentfs.log`; follow-up env propagation: `/tmp/wsbench-macos-snapshotprime-propenv-20251230-205656/agentfs-i1/prime-agentfs.log`; follow-up non-SIP linker: `/tmp/wsbench-macos-snapshotprime-linker-20251230-212759/agentfs-i1/prime-agentfs.log`; follow-up linker spawn log: `/tmp/wsbench-macos-snapshotprime-linkerlog-20251230-213916/agentfs-i1/prime-agentfs.log`; follow-up clang + linker env log: `/tmp/wsbench-macos-snapshotprime-linkerclang-20251230-224639/agentfs-i1/prime-agentfs.log`; follow-up build-script exec logging: `/tmp/wsbench-macos-cow-vs-worktree-20251231-013949/agentfs-i1/prime-agentfs.log`; follow-up `__posix_spawn` hook + trace: `/tmp/wsbench-macos-cow-vs-worktree-20251231-015909/agentfs-i1/prime-agentfs.log`; follow-up `AH_SANDBOX_TOOLS_DIR` + expanded spawn targets: `/tmp/wsbench-macos-cow-vs-worktree-20251231-024238/agentfs-i1/prime-agentfs.log`; follow-up `-Wl,-v` linker trace: `/tmp/wsbench-macos-cow-vs-worktree-20251231-025808/agentfs-i1/prime-agentfs.log`; follow-up fail-fast+trace+spawn-log: `/tmp/wsbench-macos-cow-vs-worktree-20251231-053202/agentfs-i1/prime-agentfs.log`; follow-up Homebrew LLVM clang + lld link failed: `agentfs-interpose-shim` duplicate symbols, no prime log; follow-up build-script fingerprint failures (2025-12-31, 1 instance): `/tmp/wsbench-macos-cow-vs-worktree-20251231-095523/agentfs-i1/prime-agentfs.log` shows early `fd_open failed ... File not found in lower filesystem` for `target/debug/.fingerprint/*/run-build-script-build-script-build` and `.../build-script-build-script-build`, no create/rename/copyfile traces, only `posix_spawn` linker log for `clang` during `libsqlite3-sys`; follow-up 2026-01-02 repro: `/tmp/wsbench-macos-snapshotprime-20260102-040756/agentfs-i1/prime-agentfs.log` still fails with missing `build-script-build`/`bindgen.rs`; rerun 2026-01-02 `/tmp/wsbench-macos-cow-vs-worktree-20260102-071352/agentfs-i1/prime-agentfs.log` still fails with missing `out/bindgen.rs`).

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
