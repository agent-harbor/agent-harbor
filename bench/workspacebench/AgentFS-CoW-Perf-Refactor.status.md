### M1. Shared-Until-Write Inodes for `target/` — DONE

- **Deliverables**
  - Core API to determine whether a `target/` path is still shared/clean across branches.
  - FUSE mapping that returns shared inode IDs for clean `target/` artifacts.
  - Branch-scoped inode mapping only after a write-intent is detected.
  - Expected outcome: improves warm-base build times by preserving artifact identity so Cargo skips full rebuilds.

- **Verification**
  - [x] Define paths (example):
    - `MOUNT=/run/user/$(id -u)/agentfs`
    - `REPO="$MOUNT/agent-harbor-base"`
    - `test -e "$MOUNT/.agentfs/control"`
  - [x] `cargo test -p agentfs-fuse-host --features fuse`
  - [x] `cargo test -p agentfs-core`
  - [x] Manual inode check (pre-write, expect inode match):
    - `ah agent fs snapshots --json --mount "$MOUNT"`
    - `ah agent fs branch create "$SNAPSHOT_ID" --mount "$MOUNT"`
    - `ARTIFACT=$(rg --files -g 'dep-*' "$REPO/target" | head -n1)`
    - `stat -Lc 'inode=%i size=%s mtime=%Y' "$ARTIFACT"`
    - `ah agent fs branch exec "$BRANCH_ID" --mount "$MOUNT" -- stat -Lc 'inode=%i size=%s mtime=%Y' "$ARTIFACT"`

- **Implementation Status**
  - Completed: core clean-path API; FUSE inode selection for shared clean `target/` entries; dirty-path tracking.
  - Pending: none.
  - Notes: manual inode check now passes after snapshot reset; base inode 2485 vs branch inode 2485 pre-write (2025-12-22).
  - Notes: `cargo test -p agentfs-fuse-host --features fuse` and `cargo test -p agentfs-core` passed (2025-12-23).
  - Notes: pre-write inode check succeeded; base/branch inode matched (inode 29567, 2025-12-23).
  - Notes: post-prime snapshot 0000019b494baf850000000000000002; pre-write inode matched for dep-graph.bin (inode 52642 in base/branch, 2025-12-23).

### M2. Copy-Up + Inode Switch on Write for `target/` — DONE

- **Deliverables**
  - Detect write-intent (`open` with write, create, rename, setattrs) for `target/` paths.
  - Copy-up to branch upper and switch inode mapping to branch-scoped on first write.
  - Invalidate kernel cache entries for affected inodes when switching.
  - Expected outcome: improves warm-base build times by ensuring only modified artifacts diverge, not the full `target/`.

- **Verification**
  - [x] Manual inode check (post-write, expect inode diverges):
    - `ah agent fs branch exec "$BRANCH_ID" --mount "$MOUNT" -- truncate -s +1 "$ARTIFACT"`
    - `stat -Lc 'inode=%i size=%s mtime=%Y' "$ARTIFACT"`
    - `ah agent fs branch exec "$BRANCH_ID" --mount "$MOUNT" -- stat -Lc 'inode=%i size=%s mtime=%Y' "$ARTIFACT"`
  - [x] WorkspaceBench warm-base (prime-only then run):
    - `CARGO_TERM_COLOR=never CI=1 cargo run -p ah-cli --features agentfs --bin workspace_bench -- --prime-only --prime-fraction 0.5 -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1`
    - `CARGO_TERM_COLOR=never CI=1 cargo run -p ah-cli --features agentfs --bin workspace_bench -- --strategy ah --fs-snapshots agentfs --working-copy cow-overlay --instances 2 -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1`
    - Repeat with `--instances 5`.
    - `rg -n "memory map must have a non-zero length" test-runs/workspacebench/<run>/instances/instance-*.log`

- **Implementation Status**
  - Completed: write-intent detection hooks; inode switch to branch-scoped on dirty; invalidation + direct I/O for shared inode writes.
  - Pending: none.
  - Notes: inode diverges after write (branch inode 3322) while base was 2485 (2025-12-22).
  - Notes: write-intent check failed with EIO on truncate/append to `target` artifact; AgentFS mount dropped and required daemon restart (2025-12-23).
  - Notes: re-adding base worktree under `/run/user/<uid>/agentfs` failed with I/O errors from `git worktree add` (2025-12-23).
  - Notes: root cause found: HostFs backend leaked file descriptors by caching every content handle; FUSE host hit `ulimit -n` (1024) during checkout, returning EIO on create. Fix: store weak handle refs to allow close on drop (2025-12-23).
  - Notes: warm-base wsbench (20251222-133209) still recompiles target crates; 2-instance run failed tests (reflink required check).
  - Notes: warm-base wsbench 5-instance (agentfs-cow-warm-i5-20251222-163212) completed in ~2h; all instances failed with missing .rmeta errors (e.g., ordered_multimap/zeroize), no `memory map must have a non-zero length` errors.
  - Notes: prime-only run used `target/debug/workspace_bench` with `--repo /run/user/1018/agentfs/agent-harbor-base` (run 20251223-032236) after `cargo run` inside mount failed with missing rlib errors (2025-12-23).
  - Notes: `cargo run -p ah-cli --features agentfs --bin workspace_bench -- --help` inside the mount still fails (ratatui-image missing `image`/`ratatui` crates; E0463), so continue using the prebuilt `target/debug/workspace_bench` binary (2025-12-23).
  - Notes: post-write inode diverged after truncate; base inode 52642 stayed, branch inode 163856 (size +1, 2025-12-23).
  - Notes: wsbench 2-instance run 20251223-034212 completed; instances ok; no `memory map must have a non-zero length` errors (2025-12-23).
  - Notes: wsbench 5-instance run 20251223-035447 completed; instances ok; no `memory map must have a non-zero length` errors (2025-12-23).

### M3. Selective FUSE Caching for Shared Clean Paths — DONE

- **Deliverables**
  - Keep attr/entry TTL at 0 for branch-scoped paths.
  - Allow small TTL for shared clean paths only.
  - Explicit invalidation on copy-up or metadata change for shared paths.
  - Expected outcome: improves warm-base build times by reducing metadata I/O overhead during Cargo freshness checks.

- **Verification**
  - [x] `cargo test -p agentfs-fuse-host --features fuse`
  - [x] WorkspaceBench warm base (post-prime runs):
    - Prime once: `CARGO_TERM_COLOR=never CI=1 cargo run -p ah-cli --features agentfs --bin workspace_bench -- --prime-only --prime-fraction 0.5 -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1`
    - Run 2 instances (no `--prime-base`): `CARGO_TERM_COLOR=never CI=1 cargo run -p ah-cli --features agentfs --bin workspace_bench -- --strategy ah --fs-snapshots agentfs --working-copy cow-overlay --instances 2 -- cargo test -j 1 -p agentfs-core -p ah-agents -p agent-browser-profiles --lib --tests --bins -- --test-threads=1`
    - Run 5 instances (no `--prime-base`): same as above with `--instances 5`.
    - `rg -n "Compiling (agentfs-core|ah-agents|agent-browser-profiles)" test-runs/workspacebench/<run>/instances/instance-*.log` should be empty or near-empty.

- **Implementation Status**
  - Completed: per-path TTL selection for shared clean `target/` entries; retained zero TTL for dirty paths.
  - Completed: warm-base rebuilds resolved by splitting prime into command packages vs extra packages (avoids feature unification + missing `.fingerprint` entries).
  - Pending: none.
  - Notes: root cause: prime ran all selected packages in one cargo invocation, producing feature-unified artifacts (missing `.fingerprint/*` for the command packages), so warm-base runs rebuilt agentfs-core/ah-agents/agent-browser-profiles.
  - Notes: fix: prime the command packages with command flags in a dedicated cargo invocation; prime extra packages separately (prime-extra log appended to prime log).
  - Notes: warm-base wsbench 2-instance run 20251223-055522 shows no Compiling lines for agentfs-core/ah-agents/agent-browser-profiles.
  - Notes: warm-base wsbench 5-instance run 20251223-055605 shows no Compiling lines for agentfs-core/ah-agents/agent-browser-profiles.
  - Notes: additional multi-instance regression (hardlink creation under `target/debug/build/*`) fixed by making FUSE `link` operate on the inode’s node id directly (`FsCore::link_node()`), avoiding inode→path ambiguity when a branch view is missing one hardlink name (2025-12-23).

### M4. Linux HostFs Reflink Support — DONE

- **Deliverables**
  - Detect reflink support on Linux (FICLONE) for HostFs backstore.
  - Use reflink when materializing snapshots/branches; fall back to copy otherwise.
  - Unit tests for reflink detection with graceful fallback.
  - Expected outcome: improves disk usage for warm-base runs by sharing blocks instead of copying artifacts.

- **Verification**
  - [x] `cargo test -p agentfs-core`
  - [x] Reflink-capable backstore: confirm branch creation logs `reflink=true` (`tmp/m4-reflink-zfs/agentfs-fuse-host.log`)
  - [x] Non-reflink backstore: confirm branch creation logs `reflink=false` (`tmp/m4-reflink-tmpfs.agentfs-fuse-host.log`)

- **Implementation Status**
  - Completed: Linux reflink detection in HostFs backstore; FICLONE support in HostFs backstore + HostFs storage backend.
  - Completed: `apply_materialization()` reports reflink usage based on `can_reflink(backstore_root)` instead of `mode==CloneEager` (prevents false positives in logs/metrics).

### M5. Optional: Shared Artifact Cache Mount (Lower Shared + Upper Per-Branch) — TODO

- **Deliverables**
  - Configurable shared `target/` lower root with per-branch upper layer.
  - Mount layout that isolates writes while reusing shared artifacts.
  - Documentation for new mount/config options.
  - Expected outcome: improves warm-base build times and disk usage by maximizing reuse of compiled artifacts.

- **Verification**
  - [ ] WorkspaceBench warm base: after prime-only, 2/5 instance runs show minimal rebuilds.
  - [ ] Disk delta after warm 5-instance run is significantly lower than git worktrees.

- **Implementation Status**
  - Completed: none
  - Pending: config schema; mount wiring; docs; perf validation.

### M6. Optional: FUSE Passthrough for Clean Lower Paths (Linux >= 6.9) — DONE

- **Deliverables**
  - Enable `FUSE_PASSTHROUGH` for clean shared read-only handles where safe.
  - Fallback to normal FUSE path for write-intent, branch-local, or dirty paths.
  - Expected outcome: improves warm-base build times by reducing FUSE overhead on shared clean reads.

- **Verification**
  - [x] `AGENTFS_FUSE_PASSTHROUGH=1` with kernel >= 6.9: kernel accepts `FUSE_PASSTHROUGH` (logged as “Passthrough capability negotiated with kernel”).
  - [x] Passthrough attempts are visible in logs (metrics snapshot logged on disable/drop).
    - Provider-matrix run: `/tmp/wsbench-matrix-20251224-101211/agentfs-fuse-host.log` shows `open_backing` failing with EPERM and a metrics snapshot (`attempts=15282`, `ioctl_failed=1`, `successes=0`).
  - [x] Perf harness baseline (no passthrough): `logs/fuse-performance-20251224-124404/summary.json` still fails thresholds (seq_write ≈ 0.31×, seq_read ≈ 0.32×, metadata ≈ 0.29×, concurrent_write ≈ 0.33×).
  - [x] Verify `open_backing` succeeds: `logs/fuse-performance-20251225-065253/agentfs-fuse-host.log` shows a metrics snapshot with `attempts=1`, `successes=1`, `ioctl_failed=0`.
  - [x] Update/extend `just test-fuse-performance` to exercise **clean shared** reads by snapshotting after `seq_write`, creating a branch, and binding the `seq_read` process to that branch.
  - [x] Perf harness (passthrough + clean shared read): `logs/fuse-performance-20251225-065253/summary.json` shows seq_read ratio ≈ 0.98× (baseline was ≈ 0.32×).
  - [x] Perf harness (passthrough + writable passthrough on dirty opens): `logs/fuse-performance-20251225-111643/summary.json` shows seq_write ratio ≈ 0.94×, seq_read ratio ≈ 1.02×, concurrent_write ratio ≈ 2.0×, metadata ratio ≈ 0.35×.
    - Notes: writable passthrough requires routing writes through `open` (not `create`), so the harness pre-creates the output files.
    - Notes: the kernel currently rejects enabling `FUSE_PASSTHROUGH` together with `FUSE_WRITEBACK_CACHE`, so writeback cache must remain disabled when passthrough is enabled.
  - [x] Perf harness (median-of-3 reps, longer concurrent_write): `logs/fuse-performance-20251225-121207/summary.json` shows seq_write ratio ≈ 0.90×, seq_read ratio ≈ 0.98×, concurrent_write ratio ≈ 0.89×, metadata ratio ≈ 0.21×.
    - Notes: `concurrent_write` is no longer dominated by 0.01s wall-time quantization (now ~0.3s per run at 4×1GiB).
  - [x] Perf harness (create/mkdir by-id fast path): `logs/fuse-performance-20251225-143350/summary.json` shows metadata ratio ≈ 0.29× (up from ≈ 0.21× on the earlier median-of-3 run).
  - [x] Perf harness (lookup + create/mkdir by-id, reduced allocations): `logs/fuse-performance-20251225-153743/summary.json` shows metadata ratio ≈ 0.24× (up from ≈ 0.21× on `logs/fuse-performance-20251225-121207/summary.json`).
    - Notes: keep inode/path mappings after `FORGET` to avoid intermittent ENOENT when the kernel later reuses parent inodes.
  - [x] Perf harness (METADATA_ENTRIES=20000, kernel `default_permissions` + cached `/proc` identities): `logs/fuse-performance-20251226-033942/summary.json` shows seq_write ratio ≈ 0.92×, seq_read ratio ≈ 0.98×, concurrent_write ratio ≈ 1.36×, metadata ratio ≈ 0.38×.
  - [x] Perf harness (registration cache + negative entry TTL + cache TTLs=2000ms): `logs/fuse-performance-20251226-043930/summary.json` shows seq_write ratio ≈ 0.90×, seq_read ratio ≈ 0.98×, concurrent_write ratio ≈ 0.97×, metadata ratio ≈ 0.40×.
  - [x] Rerun warm-base WorkspaceBench and compare `first_test_ms`.
    - Baseline (pre-passthrough): `/tmp/wsbench-cow-vs-worktree-20251224-010009/agentfs-i5/run.json` median `t_first_test_ms` = 12 311 ms (`git_head=97fa216718378320a6ff7e75556ab1158170330a`).
    - Passthrough-enabled mount: `/tmp/wsbench-agentfs-passthrough-20251226-061010/agentfs-i5/run.json` median `t_first_test_ms` = 1 380 ms (`git_head=97fa216718378320a6ff7e75556ab1158170330a`).
  - [x] Perf harness (disable create-path passthrough; keep open-path passthrough): `logs/fuse-performance-20260206-105510/summary.json` shows seq_write ratio ≈ 0.90×, seq_read ratio ≈ 0.97×, concurrent_write ratio ≈ 0.82×, metadata ratio ≈ 0.54×.
    - Notes: removing passthrough from `create` eliminated ~60k `open_backing` ioctl attempts during the metadata subtest (`attempts=18`, `successes=18` in `logs/fuse-performance-20260206-105510/agentfs-fuse-host.log`).
    - Notes: metadata is more stable than prior runs but still below 0.75× in current environment (latest medians ranged ~0.26×–0.56× depending baseline variance).
  - [x] Async write regression coverage (create + write with `AGENTFS_FUSE_ASYNC_WRITES=1`): `cargo test -p agentfs-fuse-host --features fuse --test kernel_cache_tests test_async_writes_create_then_write_roundtrip -- --nocapture`.
  - [x] Perf harness rerun (sync writes): `logs/fuse-performance-20260206-121223/summary.json` shows seq_write ratio ≈ 0.96×, seq_read ratio ≈ 0.95×, concurrent_write ratio ≈ 1.00×, metadata ratio ≈ 0.39×.
  - [x] Perf harness rerun (async writes enabled): `logs/fuse-performance-20260206-121313/summary.json` shows seq_write ratio ≈ 0.97×, seq_read ratio ≈ 0.98×, concurrent_write ratio ≈ 1.07×, metadata ratio ≈ 0.37×.
    - Notes: restoring handle tracking for `create` resolved async-write `EIO` on create+write workflows (`logs/fuse-performance-20260206-114916/performance.log` captured the prior failure mode).
  - [x] Hard-link overlay fallback regression fix: lower-only inodes in `link(2)` now fall back to path-based resolution instead of returning `EIO`.
    - Commit: `a41f59034` (`fix(fuse-host): Fallback hard-link path for lower-only inodes`).
    - Verification: `cargo test -p agentfs-fuse-host --features fuse` passes after the patch.

- **Implementation Status**
  - Completed: passthrough capability negotiation; passthrough open routing for shared clean read-only handles; safe fallback for write-intent and branch-local/dirty streams.
  - Completed: removed create-path passthrough attempts to avoid per-file `open_backing` overhead on metadata-heavy workloads; passthrough remains on `open`.
  - Completed: restored `create()` handle tracking on all success paths so async writes can locate per-handle write state; added FUSE regression test for async create+write roundtrip.
  - Completed: restored `link(2)` fallback behavior for lower-only overlay inodes by routing through path-based `core.link(...)` when no NodeId mapping exists.
  - Completed: set FUSE passthrough `max_stack_depth` during init so `open_backing` succeeds; perf harness now measures clean shared reads and shows improved `seq_read` ratio.
  - Completed: add optional writable passthrough (`AGENTFS_FUSE_PASSTHROUGH_WRITABLE=1`) for dirty, branch-local opens; guard against passthrough+writeback cache incompatibility.
  - Completed: warm-base WorkspaceBench rerun (5 instances) shows median `t_first_test_ms` improving from 12.3s → 1.38s (paths above).
  - Pending: none.
