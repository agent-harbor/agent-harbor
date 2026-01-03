# Handoff: WorkspaceBench on macOS (CoW vs Git Worktrees)

## Goal

Run the WorkspaceBench benchmark on macOS and record comparable results to the Linux run(s):

- **Git worktrees baseline** (competitor-style isolation)
- **AH AgentFS + CoW overlay** (if available on this Mac)

Metrics:

- Workspace setup time (“time to first thought”)
- Time to first test (“time to first test output”)
- Disk usage deltas (see caveats below)

The benchmark runner writes machine-readable artifacts under `test-runs/workspacebench/<timestamp>/` (gitignored).

## Before You Start (record these)

- macOS version + build
- Hardware: CPU model, core count, RAM
- Disk type + filesystem (APFS, etc.)
- `rustc -V` and `cargo -V`

## Build / Runner

The runner is `crates/ah-cli/src/bin/workspace_bench.rs`.

Smoke build:

```bash
cargo run -p ah-cli --bin workspace_bench -- --help
```

If you will exercise AgentFS provider selection:

```bash
cargo build -p ah-cli --features agentfs --bin workspace_bench
```

## Test Command (important for determinism)

Use single-threaded Rust tests to avoid known flakiness in `agent-browser-profiles` (tests mutate process-global env vars):

```bash
cargo test -j 1 -- --test-threads=1
```

If this host is headless (or terminal GUI dependencies aren’t available), set `CI=1` for the benchmark runs so terminal/kitty integration tests skip appropriately.

Also ensure you’re on `workspace-bench` branch (commit `0945eb6a` or newer) so `workspace_bench` uses a short per-run temp root under `/tmp` (avoids Unix socket path length failures).

## Current State (2025-12-26)

- Branch: `workspace-bench-mac`, HEAD `67dbd71a` (working tree clean; untracked `crm/` + `vendor/evals/` — do not commit).
- Git 5-instance HostFs no-du is green:
  - `/tmp/workspacebench/git-5-warm-hostfs-nodu-20251225-012924/summary.txt` (all instances `ok=yes`)
  - `/tmp/workspacebench/git-5-warm-hostfs-nodu-20251225-012924/run.json`
- AgentFS HostFs no-du is now green:
  - 1-instance: `/tmp/workspacebench/agentfs-1-warm-hostfs-nodu-20251226-071755/summary.txt` (`ok=yes`)
    - `/tmp/workspacebench/agentfs-1-warm-hostfs-nodu-20251226-071755/run.json`
  - 5-instance: `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-20251226-075757/summary.txt` (all instances `ok=yes`)
    - `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-20251226-075757/run.json`
- The previously failing `task::tests::integration_test_agent_start_with_screenshots` is now `ok` in all 5 instances (see `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-20251226-075757/instances/instance-*.log`), after:
  - `tui-testing` fixes (ephemeral IPC port + `/target/...` → `$CARGO_TARGET_DIR/...` resolution)
  - `mock-agent` fallback for missing `python` (shim to `python3`)
- Confirmed `ah` binary exists at `$CARGO_TARGET_DIR/debug/ah` in per-instance target dirs (examples: `/tmp/agentfs-backstore-wsbench-hostfs-20251226-043633/wsbench-target/0000019b59aa1eab0000000000000004/debug/ah`, `/tmp/agentfs-backstore-wsbench-hostfs-20251226-043633/wsbench-target/0000019b59aa1eab0000000000000005/debug/ah`).
- Interpretation vs expectations (HostFs backstore, full-suite, `--no-du`): AgentFS is slower than Git worktrees here and `statvfs()` “used bytes delta” is in the same ~60 GiB range. In these runs, `workspace_bench` redirects AgentFS to use per-branch `$CARGO_TARGET_DIR=$AGENTFS_BACKSTORE_ROOT/wsbench-target/<branch_id>`, so:
  - the `--prime-base` warm-up builds `repo/target`, but those artifacts are not reused by the per-branch target dirs
  - disk deltas are dominated by per-instance build artifacts under `wsbench-target/*` (not “working copy” storage where CoW should help)
  - validate CoW disk-savings with `--du-backstore` and/or explicitly measure + reset `wsbench-target/*` between runs
- New macOS interpose improvement: `stackable-hooks` now rewrites SIP-protected `execve`/`posix_spawn*` targets (e.g. `/bin/*`, `/usr/bin/*`) to non-SIP equivalents under `AH_SANDBOX_TOOLS_DIR/bin/*` when available (commit `67dbd71a`). This is required for DYLD injection to propagate transitively through toolchain wrappers that live under SIP-protected paths.

### Suggested next steps

1. Run `--du-backstore` passes for both Git and AgentFS now that HostFs no-du is green.
2. Recheck “CoW should speed up builds” assumption on mac by running AgentFS with the in-workspace `target/`:
   - set `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1` (disables the per-branch `wsbench-target` redirect)
   - rerun 1-instance then 5-instance (`--no-du` first for timing)
3. If child-process DYLD injection still isn’t sticking, point `AH_SANDBOX_TOOLS_DIR` at a sandbox-tools directory (Nix-built `bin/*`) so SIP-protected toolchain processes don’t strip `DYLD_INSERT_LIBRARIES`, then rerun the `RUSTC_WRAPPER` capture.
4. If in-workspace `target/` is still too slow, consider a middle ground: keep per-branch `wsbench-target/<branch_id>` dirs but populate them from the primed base `target/` using APFS `clonefile()` (separate paths for parallelism, shared blocks for disk+warm-cache wins).
5. Optional hardening: add an `execvp` interpose hook to apply `resolve_cargo_target_dir_alias()` on the fork+exec path.

## Update (2025-12-27)

- Branch: `workspacebench-mac-rebased`, HEAD `b03c27d2`; working tree dirty with local changes in:
  - `crates/agentfs-core/src/storage.rs`
  - `crates/agentfs-core/src/vfs.rs`
  - `crates/ah-cli/src/agent/access_point.rs`
  - `crates/ah-cli/src/agent/start.rs`
  - `crates/ah-cli/src/bin/workspace_bench.rs`
  - `crates/ah-cli/src/task.rs`
  - Untracked: `crm/` (do not commit), `tests/tools/mock-tui-dashboard/Cargo.lock` (do not commit)
- In-workspace target rerun (AgentFS HostFs, `--no-du`, 1 instance, `cargo test -p ah-cli -j 1 -- --test-threads=1`) is now green:
  - `/tmp/workspacebench/agentfs-1-warm-hostfs-nodu-inws-ahcli-debug-20251227-105821/summary.txt` (`ok=yes`, `exit_ms` ~130s, `fs_used_bytes_delta` ~2.3 GiB)
- In-workspace target rerun (AgentFS HostFs, `--no-du`, 5 instances, `cargo test -p ah-cli -j 1 -- --test-threads=1`) is still not stable:
  - `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-inws-ahcli-20251227-110756/instances/instance-1.log` — `cargo` fails to parse `Cargo.lock` (`TOML parse error at line 6040`)
  - Other instances report `Blocking waiting for file lock on build directory` (expected if instances share the same underlying target lock file).
  - Hypothesis: macOS AgentFS interpose mode is still effectively sharing the same HostFs backstore across instances; eager upperization (copy-up on read) can race for repo-root files like `Cargo.lock`, and cargo’s build-lock file contention is shared across branches. Parallel “5 instance” runs likely need per-instance backstores and/or per-instance target dirs (ideally APFS `clonefile()`-seeded from the primed base).
- New critical finding (safety): running AgentFS interpose with the default `InMemory` backstore and a daemon `cwd` inside the repo can truncate repo files to 0 bytes via `agentfs-core` eager copy-up (`fd_open` → `std::fs::copy` to a relative `upper_path`). Observed: `Cargo.toml` and `.cargo/config.toml` were truncated.
- Mitigations implemented locally (to keep `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1` safe enough to benchmark):
  - Supervisor now spawns `agentfs-daemon` with `cwd=runtime.root` and defaults to a filesystem-backed backstore (`HostFs`) with an explicit `--backstore-root`.
  - `agentfs-daemon` HostFs mode now defaults `prefer_native_snapshots=false` (override via `AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS=1|true|yes|on`).
  - `workspace_bench` avoids `std::fs::copy(source, dest)` when `source==dest` (prevents self-copy truncation of `scripts/nix-env.sh` in path-stable AgentFS workspaces).

## Update (2025-12-27, later)

- Implemented macOS port of Linux STOP→bind(PID)→CONT launch shim and made 5-instance in-workspace target stable:
  - Added `wsbench_stop_exec` helper to avoid the macOS `Command::spawn()` deadlock when `SIGSTOP` is raised in `pre_exec`.
  - Parent now waits for STOP via `waitpid(..., WUNTRACED)` and binds each instance PID explicitly via the AgentFS socket (`branch_bind(branch_id, pid)`) before `SIGCONT`.
  - Delayed `DYLD_INSERT_LIBRARIES` until after PID bind (pass via `WSBENCH_DYLD_INSERT_LIBRARIES`, set it in the shim right before `exec`).

- AgentFS HostFs `--no-du` with in-workspace `target/` is now green:
  - 1-instance: `/tmp/workspacebench/agentfs-1-warm-hostfs-nodu-inws-ahcli-20251227-213924/summary.txt` (`ok=yes`, `first_test_ms` ~471s, `exit_ms` ~622s, `fs_used_bytes_delta_after_cleanup` ~11.4 GiB)
  - 5-instance: `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-inws-ahcli-locked-bypasslock-20251227-221907/summary.txt` (all instances `ok=yes`, `first_test_ms` ~380–382s, `exit_ms` ~648s, `fs_used_bytes_delta_after_cleanup` ~15.1 GiB)
    - `task::tests::integration_test_agent_start_with_screenshots` is `ok` in all 5 instances (see `.../instances/instance-*.log`); no `ENOENT` and no `Cargo.lock` parse errors.

- Benchmark interpretation (macOS):
  - The earlier “AgentFS should be faster + lower disk” assumption was broken primarily because macOS AgentFS multi-instance runs were not reliably bound to per-instance branches (interpose could start before bind) and because the default per-branch `$CARGO_TARGET_DIR=$AGENTFS_BACKSTORE_ROOT/wsbench-target/<branch_id>` prevented `--prime-base` from warming the same `target/` tree.
  - With `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1`, the 1→5 instance disk delta only grows by ~3.7 GiB (11.4→15.1 GiB), which is consistent with CoW sharing of a primed `target/` baseline.
  - For an apples-to-apples Git baseline, rerun Git worktrees with the same command used here (`cargo test -p ah-cli -j 1 -- --test-threads=1`).

- Temporary macOS-only mitigations used for the 5-instance run:
  - Force `cargo test` to run with `--locked` in multi-instance AgentFS runs to avoid concurrent lockfile updates (opt-out via `AH_WS_BENCH_ALLOW_CARGO_LOCKFILE_UPDATE=1`).
  - Bypass `Cargo.lock` through the AgentFS interpose path filter (treat repo-root `Cargo.lock` as host-owned shared input); remove once AgentFS macOS lockfile semantics are proven stable under concurrency.

## Update (2025-12-28)

- Fair Git vs AgentFS comparison (same command, 5 instances, `--no-du`, `--prime-base`, `--prime-fraction 0.5`):
  - Git worktrees (ok=yes): `/tmp/workspacebench/git-5-warm-hostfs-nodu-ahcli-lib-ahbin-20251228-024806/summary.txt`
    - `first_test_ms` ~528s, `exit_ms` ~554s, `fs_used_bytes_delta_before_cleanup` ~26.5 GiB
  - AgentFS + CoW overlay with in-workspace `target/` (ok=yes): `/tmp/workspacebench/agentfs-5-warm-hostfs-nodu-inws-ahcli-lib-ahbin-20251228-025925/summary.txt`
    - `first_test_ms` ~151s, `exit_ms` ~175s, `fs_used_bytes_delta_before_cleanup` ~2.1 GiB
  - Interpretation: in this workload, AgentFS is ~3.2× faster (exit) and ~12.7× lower disk growth (before cleanup) than Git worktrees.

- Notes:
  - Git worktrees require building `target/debug/ah` in each fresh worktree; otherwise many `ah-cli --lib` tests fail with `ENOENT` when spawning `ah`.
  - AgentFS runs require `AH_ENABLE_AGENTFS_PROVIDER=1` (to enable the experimental provider) and `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1` (so `--prime-base` warms the same `target/` tree used by instances).

## Update (2025-12-28, rebased rerun)

- Ran the macOS repro harness (using `just wsbench-macos-cow-vs-worktree`, `--no-du`, `--prime-base`, `--prime-fraction 0.5`) and captured 1-instance + 5-instance artifacts:
  - 1-instance: `/tmp/wsbench-mac-fair-i1-20251228-122407/agentfs-i1/summary.txt`, `/tmp/wsbench-mac-fair-i1-20251228-122407/git-i1/summary.txt`
    - Note: AgentFS is `ok=no` (12 failing `ah-cli --lib` tests, see instance log); timings are not comparable to Git `ok=yes`.
    - Result: Git is faster in this run (AgentFS `first_test_ms` ~715s / `exit_ms` ~729s vs Git ~478s / ~495s).
    - Disk deltas were inconsistent (`statvfs` “since prime” > “total”); treat these `fs_used_bytes_delta_*` numbers as noisy.
  - 5-instance: `/tmp/wsbench-mac-fair-i5-20251228-130754/agentfs-i5/summary.txt`, `/tmp/wsbench-mac-fair-i5-20251228-130754/git-i5/summary.txt`
    - Note: AgentFS is `ok=no` (same 12 failing `ah-cli --lib` tests in every instance log); timings are not comparable to Git `ok=yes`.
    - Result: Git median is faster (~498s to first test / ~518s exit), but had a single straggler (~1,229s / ~1,246s) due to cargo package-cache lock contention; AgentFS is slower but consistent (~696–700s / ~710–712s).
    - Disk delta metric broke entirely on this host (Git reported negative `fs_used_bytes_delta_*`), consistent with APFS purgeable-space churn.
- Observed multi-instance AgentFS stall: with in-workspace `CARGO_TARGET_DIR=<repo>/target`, cargo uses `target/.cargo-lock` to serialize; AgentFS branch isolation does not avoid this lock contention (see `Blocking waiting for file lock on build directory` in `/tmp/wsbench-mac-fair-i5-20251228-130754/agentfs-i5/instances/instance-*.log`).
- Runner note: AgentFS snapshot-based priming is now opt-in via `AH_WS_BENCH_AGENTFS_PRIME_SNAPSHOT=1` (default is hostfs priming), because AgentFS-interposed priming currently fails on macOS with `E0463` in large priming sets.

## Update (2025-12-29, HEAD rerun)

- Reran the repro harness on `workspacebench-mac-rebased` HEAD (`41f089d8`) with 1 instance:
  - Artifacts: `/tmp/wsbench-mac-head-i1-20251229-013004/agentfs-i1/summary.txt`, `/tmp/wsbench-mac-head-i1-20251229-013004/git-i1/summary.txt`
  - Result: Git is faster and AgentFS is still `ok=no` (same 12 failing `ah-cli --lib` tests; see `/tmp/wsbench-mac-head-i1-20251229-013004/agentfs-i1/instances/instance-0.log`).
  - Interpretation: this run is not comparable to the earlier “fair 5-instance” win (`/tmp/workspacebench/*20251228-02*/summary.txt`) because AgentFS is failing tests; also, 1-instance does not exercise the multi-instance disk duplication that drives large worktree deltas.

## Update (2025-12-29, PATH + /tmp fixes)

- Fixes applied locally (to make AgentFS `ok=yes` again):
  - macOS interpose: normalize `/tmp/...` to `/private/tmp/...` before forwarding, so AgentFS doesn’t treat the two spellings as different roots (fixes Cargo `ENOENT` when paths mix `/tmp` and `/private/tmp`).
  - `workspace_bench` (macOS): when the workload is `bash -lc ...`, write a `BASH_ENV` file that re-prepends the wsbench PATH prefix (`/tmp/.../shims` + CommandLineTools). This keeps `git/cc/clang` resolving to CommandLineTools binaries instead of SIP-protected `/usr/bin/*` wrappers (which can drop/ignore `DYLD_INSERT_LIBRARIES` and break AgentFS interpose for child processes).

- Reruns (`bench/workspacebench/repro_macos_cow_vs_git_worktree.sh`, `--no-du`, `--prime-base`, `--prime-fraction 0.5`, `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1`):
  - 1-instance (all ok=yes):
    - AgentFS: `/tmp/wsbench-macos-fixpath-i1-20251229-082417/agentfs-i1/summary.txt`
    - Git: `/tmp/wsbench-macos-fixpath-i1-20251229-082417/git-i1/summary.txt`
    - Outcome: Git/AgentFS `exit_ms` ratio ~1.42; disk deltas similar (~13.3 GiB AgentFS vs ~12.2 GiB Git).
  - 5-instance (all ok=yes):
    - AgentFS: `/tmp/wsbench-macos-fixpath-i5-20251229-090140/agentfs-i5/summary.txt`
    - Git: `/tmp/wsbench-macos-fixpath-i5-20251229-090140/git-i5/summary.txt`
    - Outcome: Git/AgentFS disk delta ratio ~2.72 (Git ~36.5 GiB vs AgentFS ~13.4 GiB) and timing ratio ~1.50 (Git slower).

- Interpretation vs earlier “100x disk / 10x faster” expectations:
  - These reruns do not enable AgentFS snapshot-seeded priming (`AH_WS_BENCH_AGENTFS_PRIME_SNAPSHOT=1`), so `--prime-base` only warms the host base repo and instances still rebuild most of `target/`.
  - Next step to chase larger wins: enable `AH_WS_BENCH_AGENTFS_PRIME_SNAPSHOT=1` and rerun i=5 so the base snapshot is primed with build artifacts.

## Update (2025-12-31, snapshot priming debug)

- Killed stale `agentfs-daemon` from `/tmp/wsbench-macos-cow-vs-worktree-20251231-095523/` before analysis; `ah-fs-snapshots-daemon` is still running.
- Latest repro log: `/tmp/wsbench-macos-cow-vs-worktree-20251231-095523/agentfs-i1/prime-agentfs.log`.
  - Earliest errors are `fd_open` failures for `target/debug/.fingerprint/*/run-build-script-build-script-build` and `.../build-script-build-script-build` (flags `0x1000000`, no create).
  - No `open create`, `rename`, `copyfile`, or `fcopyfile` traces for these paths.
  - Only linker spawn log is `posix_spawn ... clang` during `libsqlite3-sys`, with handshake OK; still no `handshake ok exe=build-script-build`.
- Interrupted right after this log analysis. Next step is to rerun 1-instance snapshot priming with fail-fast+spawn log and add targeted tracing for the syscall that creates the build-script binary or fingerprint file (likely a missing hook variant or non-interposed linker).
  - Command used: `AGENTFS_INTERPOSE_FAIL_FAST=1 AGENTFS_INTERPOSE_TRACE_COPYFILE=1 AGENTFS_INTERPOSE_SPAWN_LOG=1 AH_SANDBOX_TOOLS_DIR=/Library/Developer/CommandLineTools/usr AH_WS_BENCH_AGENTFS_PRIME_SNAPSHOT=1 WSBENCH_INSTANCES=1 just wsbench-macos-cow-vs-worktree`

## Update (2026-01-02)

- Snapshot priming repro (1 instance, fail-fast + spawn/copyfile trace) still fails:
  - `/tmp/wsbench-macos-snapshotprime-20260102-040756/agentfs-i1/prime-agentfs.log` (exit 101); missing `build-script-build` and `.../out/bindgen.rs`.
- Fair 5-instance run (prime-base, no-du, in-workspace target) ok=yes:
  - AgentFS: `/tmp/wsbench-macos-fair-20260102-042123/agentfs-i5/summary.txt`
  - Git: `/tmp/wsbench-macos-fair-20260102-042123/git-i5/summary.txt`
  - Results: AgentFS `first_test_ms` ~363s vs Git ~555s (1.53x faster), `exit_ms` ~379s vs ~570s (1.50x faster), `fs_used_bytes_delta_before_cleanup` ~12.3 GiB vs ~35.8 GiB (~2.9x lower).
- Disk-focused run with `--du-backstore` (2 instances) completed:
  - AgentFS: `/tmp/wsbench-macos-disk-20260102-045951/agentfs-i2/summary.txt` (`backstore_apparent_bytes_delta_* = 0`, `fs_used_bytes_delta_before_cleanup` ~12.1 GiB)
  - Git: `/tmp/wsbench-macos-disk-20260102-045951/git-i2/summary.txt` (`fs_used_bytes_delta_before_cleanup` ~21.1 GiB; after cleanup ~8.7 GiB)
  - Backstore dir `/tmp/wsbench-macos-disk-20260102-045951/agentfs-backstore` remains empty (`du -sk = 0`).
- Published macOS results summary (snapshot priming not enabled): `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.results.md`
- Interpose env propagation updated so child processes inherit AgentFS interpose/backstore/target settings (spawn bind, runtime dir, backstore root/mode, cargo target dir); rerun snapshot priming to confirm build-script outputs appear.
- `workspace_bench` now sets `AGENTFS_BACKSTORE_ROOT` from `--du-backstore` and defaults `AGENTFS_BACKSTORE_MODE=HostFs` if unset; rerun disk pass to confirm non-zero backstore deltas.
- Snapshot priming rerun (2026-01-02, 1 instance) still fails after env propagation:
  - `/tmp/wsbench-macos-cow-vs-worktree-20260102-071352/agentfs-i1/prime-agentfs.log` (`libsqlite3-sys` missing `out/bindgen.rs`).
- Disk-focused rerun with `--du-backstore` (2026-01-02, 2 instances) still reports 0 bytes:
  - AgentFS: `/tmp/wsbench-macos-disk-20260102-085548/agentfs-i2/summary.txt` (`backstore_apparent_bytes_delta_* = 0`, backstore dir `du -sk = 0`)
  - Git: `/tmp/wsbench-macos-disk-20260102-085548/git-i2/summary.txt`
- Snapshot priming with spawn+interpose logs (2026-01-02, 1 instance) still fails; no `handshake ok exe=build-script-build` observed and `fd_open` fails for `run-build-script-build`:
  - `/tmp/wsbench-macos-cow-vs-worktree-20260102-100037/agentfs-i1/prime-agentfs.log`
- Backstore smoke run (`agentfs-interpose-test-helper basic-open`, `AGENTFS_INTERPOSE_LOG=1`) still shows empty backstore root:
  - `/tmp/wsbench-macos-backstore-smoke-20260102-111014/agentfs-smoke/summary.txt` (backstore `du -sk` still 0)
- Daemon log capture run confirms agentfs-daemon uses runtime backstore root (not `--du-backstore` path):
  - `/tmp/wsbench-agentfs-daemon-logs-20260102-111323/ah-fs-snapshots-daemon.log`
  - `/tmp/wsbench-agentfs-daemon-logs-20260102-111323/agentfs-daemon.log`
  - `agentfs-daemon` argv shows `--backstore-root /var/folders/.../agentfs-driver-PgDAUW/backstore` (see `/tmp/wsbench-macos-backstore-daemon-20260102-111323/agentfs-smoke/run.json`)

## Update (2026-01-03)

- Interpose fixes: `fclonefileat` now opens the destination via the daemon and copies from the source FD; `realpath` hooks now consult AgentFS for AgentFS paths (INODE64 variants intentionally not hooked on macOS due to missing symbols).
- Backstore propagation wired end-to-end (daemon mount request carries backstore mode/root/prefer-native-snapshots; daemonctl populates; interpose env rewrite forwards backstore + target env; `workspace_bench` aligns `AGENTFS_BACKSTORE_ROOT` with `--du-backstore`).
- Snapshot priming debug run succeeded but likely hit cached build artifacts:
  - `/tmp/wsbench-debug-run-20260103-040202/prime.log`
  - `/tmp/wsbench-debug-run-20260103-040202/run.json`
  - Spawn log shows `handshake ok exe=build-script-main` but still no `handshake ok exe=build-script-build`.
- Next actions:
  - Rerun snapshot priming on a cold target to validate `build-script-build` handshake and ensure outputs land under AgentFS.
  - Rerun disk-focused `--du-backstore` pass to confirm non-zero backstore deltas; if still zero, capture daemon logs to confirm the selected backstore root/mode.

## Recommended runner invocation (avoid “hangs”)

Prefer running the built binary directly and logging to a file:

```bash
OUT_DIR="test-runs/workspacebench/<name>-$(date -u +%Y%m%d-%H%M%S)"
mkdir -p "$OUT_DIR"
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench <args...> \
  >"$OUT_DIR/runner.log" 2>&1 &
echo $! >"$OUT_DIR/runner.pid"
tail -n 50 "$OUT_DIR/runner.log"
```

## Run: Git Worktrees (baseline)

### Recommended fair workload (stable on this host)

This avoids the flaky `crates/ah-cli/tests/*` ACP integration tests by running `ah-cli --lib`, but still exercises the real `task::*` and `sandbox::*` paths.

```bash
CARGO_TERM_COLOR=never \
  target/debug/workspace_bench \
  --strategy git-worktree \
  --instances 5 \
  --no-du \
  --prime-base \
  --prime-fraction 0.5 \
  -- bash -lc 'cargo build --locked -p llm-api-proxy -j 1 && cargo build --locked -p ah-cli --bin ah --features agentfs -j 1 && cargo test --locked -p ah-cli --lib -j 1 -- --test-threads=1'
```

### 2-instance smoke

```bash
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench \
  --strategy git-worktree \
  --instances 2 \
  --prime-base \
  --prime-fraction 0.5 \
  -- cargo test -j 1 -- --test-threads=1
```

### 5-instance headline

```bash
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench \
  --strategy git-worktree \
  --instances 5 \
  --prime-base \
  --prime-fraction 0.5 \
  -- cargo test -j 1 -- --test-threads=1
```

## Run: Agent Harbor (AgentFS + CoW overlay)

### Prerequisite

Ensure an AgentFS-capable FS snapshots provider is available on this Mac (see `specs/Public/CLI.md` “ah agent start” options for `--fs-snapshots agentfs`).

WorkspaceBench requires `AH_ENABLE_AGENTFS_PROVIDER=1` to enable the experimental AgentFS provider.

If a daemon is required on this host, start it the same way as on Linux:

```bash
just start-ah-fs-snapshots-daemon
```

Optional (disk-usage validation): use a HostFs backstore so upper-layer bytes are on disk and not just in memory.

```bash
AGENTFS_BACKSTORE_MODE=HostFs \
AGENTFS_BACKSTORE_ROOT="/tmp/agentfs-backstore-wsbench" \
AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS=false \
  just start-ah-fs-snapshots-daemon
```

If you hit FUSE permission errors, consult the Linux notes in:

- `bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md`

### 2-instance smoke

```bash
CI=1 CARGO_TERM_COLOR=never \
  target/debug/workspace_bench \
  --strategy ah \
  --fs-snapshots agentfs \
  --working-copy cow-overlay \
  --instances 2 \
  --prime-base \
  --prime-fraction 0.5 \
  -- cargo test -j 1 -- --test-threads=1
```

### 5-instance headline

Use the fair workload above (recommended) with:

- `AH_ENABLE_AGENTFS_PROVIDER=1`
- `AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1`

and `--instances 5`.

## Disk usage caveat (AgentFS)

On the Linux host, `statvfs()` deltas on the AgentFS mount reported `0`, so the runner currently cannot produce meaningful “filesystem used bytes” deltas for AgentFS.

If this happens on macOS too, note it in your report and also record disk usage from the underlying backing store (if you know where it lives) using:

```bash
du -sk <backing-store-root>
df -k <backing-store-root>
```

## Known harness limitation (AgentFS multi-instance)

On Linux, multi-instance AgentFS runs showed build-directory contention (`Blocking waiting for file lock on build directory`), consistent with branch selection being bound to the harness process rather than each spawned instance process.

If you see this, include:

- The `summary.txt`
- The `instances/instance-*.log` excerpt showing the lock

## What to send back

For each run directory under `test-runs/workspacebench/<timestamp>/`:

- `summary.txt`
- `run.json`
- `prime.log` (if priming enabled)
- `instances/instance-*.log` (only if failures/oddities; otherwise just note the path)
