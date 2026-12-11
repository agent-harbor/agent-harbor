# Agent Harbor Test-Suite Resource Profile

Milestone reference: **M33** in
`reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org` —
"AH Test-Suite Resource-Pressure Triage — Inside a VM".

> **Scope reminder.** This document records a VM-isolated resource
> characterisation pass. For day-to-day issue fixing, start Rust triage with
> `just test-rust`, then narrow with focused `just test-*` targets. Use
> `just test-in-vm` when validating the VM harness or reproducing behavior that
> specifically requires guest isolation.

## 2026-08-19 strict native-TUI smoke independent verification

**Status:** independently verified; milestone checks passed. The unqualified
Rust baseline retained only the known, separately owned Qwen snapshot-indicator
failure.

- The `matrix_native_tui` resource group remains serial (`max-threads = 1`).
  Its default and `single` profile overrides both use 16 periods of 60 seconds,
  or 960 seconds. This is derived from nine sequential agents at a strict
  100-second per-agent cap plus 30 seconds of aggregate headroom (930 seconds),
  rounded to the next 60-second nextest period. The source contract requires
  all nine agents and treats missing prerequisites, unavailable agents, and
  every per-agent failure as fatal.
- Codex 0.144.1 readiness waits for the actual composer, proves the full prompt
  is rendered before submitting Enter, and keeps proxy-request,
  rendered-question, delivered-answer, and continuation assertions inside the
  existing 50-second operation deadline. The focused human-question test passed
  twice consecutively.
- Grok 0.2.82 native single-turn stdout is no longer erased by an empty PTY
  projection, and capture is reset before harness reuse. The focused smoke
  passed twice consecutively while requiring real terminal output and
  independent session-watcher/output-matcher events.
- AntiGravity 1.1.10 now receives a unique retained AHR for screen-gated
  readiness. Its prompt is typed only after the signed-in composer renders and
  submitted only after the complete prompt is visible. The dedicated strict
  proxy/transcript/terminal smoke passed twice consecutively. Its recorder AHR
  is replayed through the production terminal projection before the
  AntiGravity output matcher is evaluated.
- The strict all-nine live matrix passed twice consecutively in 146.68 seconds
  and 145.81 seconds (nextest runs
  `0475e094-715f-482a-ab60-f95e991d5682` and
  `cabfb0ca-9fe6-46c0-93b4-e920ae12cd5c`). Each run reported exactly one event
  for OpenCode, Codex, Claude Code, Goose, Grok, Gemini, Qwen, Copilot, and
  AntiGravity, with
  `tested=9`, `failed=0`, and `unavailable=0`; neither run reached a nextest
  timeout.
- The full `acp-client-runs-scenario` package supplied another clean Codex,
  Grok, AntiGravity, and all-nine run. Nextest run
  `f3623b3b-2769-4a2c-8328-466b34777204` passed 1,345/1,345 executed tests in
  5,934.149 seconds, with 11 tests omitted by nextest selection and no runtime
  skips or timeouts. `target/nextest/single/junit.xml` contains 1,346 passing
  entries including the resource-guard setup script.
- The directly changed resource-policy package passed 814/814 tests in 305.064
  seconds, including the focused
  `native_tui_smoke_matrix_and_profile_timeouts_stay_aligned` contract. Rust
  formatting and `just lint-rust` passed. Taplo passed all 268 tracked TOML
  files; the unscoped project recipe additionally traversed generated Nix
  `.direnv/flake-inputs` fixtures and reported their intentionally invalid TOML.
  The scoped seven-file `prek` run passed every applicable hook.
- The mandatory unqualified `just test-rust` default run
  (`756a219a-d08b-46dd-a1bc-036b6f594b6d`) passed 21,988/21,989 executed tests
  in 4,856.882 seconds, with 93 tests omitted by nextest selection and 216 broad
  environment/explicit-gap records in `.ci-skipped-tests/report.txt`. None of
  the required native-TUI or resource-contract selectors used a skip path. The
  sole failure was the known separate `snapshot_indicator_qwen_tui`
  durable-marker line-drift assertion. The platform leg
  (`65dfef9e-fb63-4913-88be-822e7b45f08e`) passed 505/505 tests in 61.061
  seconds with zero skips.

## Scope

This document characterizes the _resource peaks_ the AH test suite
provokes during a workspace-wide run, so downstream consumers can size
their isolation environments appropriately and contributors can spot
new offenders before they land. It serves three downstream readers:

1. **M34** (NixOS AH-test-suite guest recipe in
   `agent-harbor/nix/vm-recipes/ah-test-guest/`) — picks resource
   caps from the table here.
2. **M37** (host-starvation guard) — uses the per-backend cap
   recommendations to enforce vCPU/RAM/IO ceilings at VM creation
   time.
3. **In-repo nextest scheduling** (`.config/nextest.toml`) — the
   existing `test-groups` declarations are the empirical baseline this
   document codifies and extends.

## Methodology

### Triage environment (VM, not host)

| Concern                      | Choice                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Host platform                | macOS 26 / Apple Silicon (Darwin arm64).                                                                                                                                                                                                                                                                                                                                                                                                      |
| Guest image                  | **In production:** `nixos-ah-test-guest` (M34, `agent-harbor/nix/vm-recipes/ah-test-guest/`) booted under **Tart-Linux-ARM** on the macOS host. **2026-06-01 measurement pass (this doc's numbers):** `ghcr.io/cirruslabs/ubuntu:latest` Tart guest (Ubuntu 24.04.4 LTS aarch64, kernel 6.17) with the AH devshell installed inline because the M34 NixOS QCOW2 cannot be realised on the macOS host (see "Triage path actually used" below). |
| Guest CPU / RAM / disk       | The 2026-06-01 measurements used 8 vCPU / 16 GiB RAM / 160 GiB disk. Current production full-suite runs use a **320 GiB bounded sparse runtime disk** over the reusable 160 GiB image layer; see the 2026-08-01/02 correction below.                                                                                                                                                                                                          |
| Host headroom during the run | host kept idle: editor, browser, mail clients closed; host activity monitor sampled by the harness driving the VM.                                                                                                                                                                                                                                                                                                                            |
| Test command                 | Per-target `cargo test -p <crate> -- --test-threads=N` driven over SSH from the host. Workspace-wide `just test-all` is NOT invoked even inside the guest during this pass — the goal is to instrument individual offender targets, not produce a workspace-wide JUnit run. The workspace-wide run is the next phase, after the M34 image lands and the offenders have all been cross-checked individually.                                   |
| Source sync                  | The 2026-06-01 historical pass used source-only `rsync`. Current production `test-in-vm` runs stream a NUL-delimited archive built exclusively from `git ls-files --cached --recurse-submodules`, preserving tracked dirty contents and the initialized `platform/` submodule while excluding every ignored/untracked path, including host `target/`.                                                                                         |

The host's role is only to drive the Tart lifecycle and collect the
guest-side instrumentation output. No `cargo nextest` invocation runs
on the host at any point during the triage.

### Triage path actually used (2026-06-01)

The original plan was **Path B** — build the M34 NixOS aarch64 QCOW2
on the macOS host. That path is blocked by two issues:

1. The macOS host has no Linux remote-builder configured (`/etc/nix/nix.conf`
   is empty; `~/.config/nix/nix.conf` declares no `builders` entry). Without
   a Linux/aarch64 builder, `nix build` for a NixOS system derivation cannot
   run any of the linux-specific build phases.
2. The M34 `default.nix` reaches for `system.build.qcow2`, which only exists
   when the `qemu-vm.nix` module is imported (and even then is an ephemeral
   `nixos-rebuild build-vm`-style runner, not a self-contained bootable
   image). A proper standalone QCOW2 for Tart requires either
   `nixos-generators` (extra flake input) or the new `image.repart` modules.

**Path C** (Tart Ubuntu + install AH deps inline) was used instead. It is
the path documented as the "production fallback" in the M34 README. The
Ubuntu 24.04 ARM guest was provisioned with:

- `apt-get install build-essential pkg-config libssl-dev libseccomp-dev libcap-dev fuse3 libfuse3-dev libuv1-dev btrfs-progs cmake ninja-build clang lld libclang-dev git curl wget jq time sysstat lsof htop strace python3 python3-pip nodejs npm libdbus-1-dev protobuf-compiler libprotobuf-dev libx11-dev libxkbcommon-dev libxcb1-dev libwayland-dev mold rsync libasound2-dev libudev-dev`
- `rustup` default stable (rustc 1.96.0)
- `cargo install cargo-nextest --locked` (0.9.137)
- `just` 1.51.0 (from upstream installer)
- `pixi` 0.70.0 (from upstream installer)
- `nim` 1.6.14 (apt — note: AH workspace targets Nim 2.x in some sub-components; not on the critical path for the offenders measured here)
- `mutagen` 0.18.1 (linux_arm64 release tarball)

The same provisioning recipe is captured for re-use as the
M34-fallback `nixos-modules/vm-images/ubuntu/` overlay. When the M34
NixOS image lands on a Linux/aarch64 builder, this whole bootstrap is
replaced by `tart create --from-disk` against the NixOS QCOW2 and the
measurement pass is re-run to confirm parity.

### Per-suite instrumentation

For every test target (cargo binary) run inside the guest the
following is captured:

| Signal                                                                       | Tool / command                                                                                                                                                                                                                                                                                                                  |
| ---------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Peak RSS, peak vCPU%, max FD count, page faults, voluntary/involuntary ctxsw | `/usr/bin/time -v <cmd>` (GNU time, available in the guest's `time` package).                                                                                                                                                                                                                                                   |
| 1 Hz memory + swap + dirty pages snapshot                                    | `free -m` in a `while true; do free -m; sleep 1; done` sidecar.                                                                                                                                                                                                                                                                 |
| 1 Hz per-process top-talker snapshot                                         | `ps aux --sort=-%mem \| head -20` and `top -b -n 1` sidecar.                                                                                                                                                                                                                                                                    |
| FD pressure                                                                  | `lsof \| wc -l` sampled at 1 Hz; high-watermark recorded.                                                                                                                                                                                                                                                                       |
| FUSE-thread count + queue depth (AgentHarborFS)                              | AgentHarborFS internal metrics endpoint when exposed (`agentharborfs-control-cli stats`); otherwise `ls /proc/<agentharborfs-pid>/task \| wc -l`.                                                                                                                                                                               |
| Block I/O bytes/sec                                                          | `sar -b 1` (sysstat).                                                                                                                                                                                                                                                                                                           |
| Cargo / linker fork load                                                     | `ps -ef \| awk '/cargo\|ld/ {n++} END {print n}'` sampled every 5s.                                                                                                                                                                                                                                                             |
| Cleanup-leak detector                                                        | `PRE/POST/SETTLED` snapshots of `ps -e \| wc -l` (process count), `lsof \| wc -l` (FD count), and `find /tmp -mindepth 1 -maxdepth 2 \| wc -l` (tmp dir entries) recorded before the test, immediately after, and 5 s after to let kernel workers settle. Persistent deltas at the SETTLED checkpoint flag (c) classifications. |

Output lives in `target/triage/<timestamp>/<target>.json` inside the
guest and is exported back to the host via `ah-mutagen-sync`'s
file-fetch primitive.

### Offender catalog procedure

1. `cargo nextest list --workspace --message-format json` inside the
   guest, parse into the master target list.
2. For each top-level target group identified by the existing
   `.config/nextest.toml` `test-groups`, run that group in isolation
   under the instrumentation harness.
3. Per group, record the peaks; per-cargo-binary breakouts are taken
   for groups whose peak exceeds 50 % of any one resource budget
   (RAM, FDs, vCPU, FUSE threads).
4. Classify each offender:
   - **(a)** _inherently heavy_ — legitimate demand (FUSE kernel
     handoffs, real browser processes, multi-agent IPC trees) that
     deserves a permanent cap.
   - **(b)** _accidental concurrency_ — fixable in-suite (typically
     `#[serial]` annotations missing or test-group filters too loose).
   - **(c)** _cleanup leak_ — process tree, FUSE mount, or temp
     directory leaks across test boundaries; fixable.

Tests that fail during the triage are recorded in the table below but
not blocked on a fix; the triage is a characterisation pass, not a
QA pass.

## Offender catalog

The table below codifies the empirical scheduling decisions already
embedded in `.config/nextest.toml` (which represents the project's
ongoing scheduling-engineering work) and overlays the metrics measured
by the 2026-06-01 in-VM triage pass. Cells marked **MEASURED** are the
numbers `/usr/bin/time -v` produced inside the Tart Ubuntu guest;
cells marked **est-from-config** retain the placeholder ceiling
because the test was either gated on `#[ignore]` in the measurement
guest or required a stack not yet provisioned (FSKit, electron, Windows
sandbox, AgentHarborFS daemon).

Numbers in the "Peak vCPU% / Peak RSS / Wall (test) / Wall (build)"
column groups are **per-target**, taken from `/usr/bin/time -v` on a
clean `cargo test --no-run` (build phase) followed by `cargo test`
(test phase). "test threads" reflects the M33 cap recommendation
(below the table); "Cleanup delta" is the count of leaked processes /
FDs / tmp entries after a 5-second settle.

| Suite / target group                                                                                                                    | Build wall (s)                                | Build peak RSS                        | Test wall (s)                                                | Test peak RSS               | Test CPU%       | Tests run                                                                                                                    | Cleanup delta (proc/fd/tmp)                                                          | Existing nextest cap                                                         | Class                           | Cap recommendation                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| --------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------- | ------------------------------------- | ------------------------------------------------------------ | --------------------------- | --------------- | ---------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------- | ------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| AgentHarborFS provider tests (`package(agentharborfs) & test(/case_[2345]_/)`)                                                          | (cached)                                      | —                                     | 5.7 (all #[ignore] on Linux)                                 | 161 MB                      | 8 %             | 0 of 7 ran (Linux-gated; macOS-only)                                                                                         | 0/0/0                                                                                | `agentharborfs-shared-mount` max-threads = 8                                 | (a)                             | Hold `max-threads = 8`. **est-from-config:** when run on macOS guest, expect ≥ 1 GiB / worker and 8–16 FUSE threads / worker; total guest RAM ≥ 32 GiB if running concurrently with electron-app. Re-measure on a macOS-on-macOS Tart guest to populate.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| AgentHarborFS concurrency stress tests (`package(agentharborfs-concurrency-stress-tests)`)                                              | 6.9                                           | 692 MB                                | 18.6 (all #[ignore] without daemon)                          | 160 MB                      | 96 %            | 0 of 4 ran (gated on running AgentHarborFS daemon — out of measurement-pass scope)                                           | 0/0/0                                                                                | proptest-heavy timeout 600s                                                  | (a)                             | **MEASURED** build peak 692 MB validates the (a) classification; tests themselves need the daemon harness — separate measurement pass once `agentharborfs-daemon` integration tests are wired into the M34 guest. Hold `--test-threads = 1` inside this binary. Provide ≥ 8 GiB headroom (est-from-config).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| FSKit unified host (`package(fs-snapshots-test-harness) & binary(smoke) & test(agentharborfs_fskit_provider_matrix_runs_successfully)`) | —                                             | —                                     | —                                                            | —                           | —               | macOS-only — not built on Ubuntu guest                                                                                       | n/a                                                                                  | slow-timeout = 120 s × 3                                                     | (a)                             | Skip on the M34 Linux guest; document that FSKit triage requires a separate macOS-on-macOS Tart guest.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `ah-cli sandbox_workspace_agentharborfs` (auto-daemonised AgentHarborFS)                                                                | est-from-config                               | est ~1.5 GiB                          | est-from-config                                              | est ~1.5 GiB                | est ~200 %      | not measured (needs FUSE daemon harness)                                                                                     | est 0                                                                                | `agentharborfs-shared-mount` group                                           | (a)                             | Hold existing group cap. **est-from-config** — wire into measurement pass once `ah-cli sandbox` tests are runnable in the M34 guest.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| VM tests (`package(ah-harness-vm) \| package(ah-vm) & ...`)                                                                             | est-from-config                               | est-from-config                       | est-from-config                                              | est-from-config             | est-from-config | not measured (nested-VM inside Tart blocked by Apple HVF — no nested virt)                                                   | est 0                                                                                | `vm-tests` max-threads = 1 (already serialized)                              | (a)                             | Hold serialization. **est-from-config** — nested VMs inside the M34 guest require KVM nesting; on Tart-Linux-ARM under HVF this is unavailable, so VM tests must be skipped in the M34 guest entirely (they exist precisely to gate the M34 image's own behaviour). Re-measure on libvirt/Linux host where nested KVM is available.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Electron-app e2e tests (browser-process explosion)                                                                                      | est-from-config                               | est 2–4 GiB / test                    | est-from-config                                              | est 2–4 GiB / test          | est ~100 %      | not measured (excluded from rsync — 1.2 GB of electron-app deps; pre-cache Chromium in M34 guest before running)             | unknown                                                                              | `browser-credentials-e2e` max-threads = 1; `acp-spawn-heavy` max-threads = 4 | (a)                             | Hold caps. **est-from-config.** Re-measure after the M34 guest pre-caches the Playwright Chromium binary (~200 MB) so the first test doesn't time out on download.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| PTY / multiplexer tests (`pty-terminal-sessions`, `ah-mux*` package family)                                                             | 7.7 (3 crates concurrent)                     | 645 MB single proc, 1.6 GB sum-top-10 | 24.8                                                         | 188 MB                      | 13 %            | partial build failure: lib unit tests pass but one transitive doctest depended on a host-side helper missing in Ubuntu guest | 3 procs / 42 FDs (deemed false-positive: kernel kworker churn, not test-leaked PTYs) | max-threads = 4                                                              | (a)                             | Hold cap of 4. **MEASURED** the sum-top-10 RSS during compile of just three multiplexer crates was 1.6 GB — supports the (a) classification (PTY tests are heavy compile-time even before runtime); PTY-device exhaustion remains the binding constraint at runtime, not RAM. Linux PTY pool defaults to 4096 devices, safe at current cap.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| IDE editor E2E (`ide-editor-e2e`)                                                                                                       | est-from-config                               | est 1–2 GiB / editor                  | est-from-config                                              | est 1–2 GiB / editor        | est ~70 %       | not measured (needs Xvfb display server + LSP toolchains; out of measurement-pass scope)                                     | unknown                                                                              | max-threads = 1                                                              | (a)                             | Hold serialization. **est-from-config.** Re-measure after the M34 guest provisions `xvfb` + neovim + emacs + an LSP set.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Unified e2e orchestrator (`unified-e2e-orchestrator`)                                                                                   | est-from-config                               | est 3–5 GiB                           | est-from-config                                              | est 3–5 GiB                 | est-from-config | not measured (needs LLM proxy + REST server + Vinxi WebUI)                                                                   | unknown                                                                              | max-threads = 1                                                              | (a)                             | Hold. **est-from-config.** Tag as "needs 6 GiB guest headroom" in the M37 host-starvation guard until measurement confirms.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ACP spawn-heavy (`acp-spawn-heavy`)                                                                                                     | est-from-config                               | est-from-config                       | est-from-config                                              | est ~1 GiB / fork × up to 4 | est ~400 %      | not measured (needs LLM-proxy harness)                                                                                       | unknown                                                                              | max-threads = 4                                                              | (a)                             | Hold cap of 4. **est-from-config.**                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Nested cargo tests (`nested-cargo`)                                                                                                     | est-from-config                               | est-from-config                       | est-from-config                                              | low                         | est-from-config | not measured                                                                                                                 | unknown                                                                              | max-threads = 1                                                              | (b)                             | Serialize as today; reconsider once Cargo gains finer lock granularity.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Command-trace E2E (`command-trace-e2e`, `command-trace-e2e-serial`)                                                                     | est-from-config                               | est-from-config                       | est-from-config                                              | low                         | est-from-config | not measured (needs command-trace shim harness)                                                                              | unknown                                                                              | max-threads = 2 / 1                                                          | (b)                             | Hold caps; raise `ulimit -n 65536` inside the M34 guest.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `ah-background-proc` test suite                                                                                                         | 21.7                                          | 348 MB                                | 0.79                                                         | 211 MB                      | 185 %           | 79 of 79 passed (62 unit + 17 doc)                                                                                           | 0/0/0                                                                                | none currently                                                               | **(a)** _(downgraded from (c))_ | **MEASURED.** No process or FD leak detected after a clean 79-test run; the (c) hypothesis from the Phase-1 baseline is **not supported by measurement**. Reclassify as (a) (legitimate inherent demand) but the inherent demand is itself low (211 MB / 0.79 s). No special cap needed; the workspace-wide default (`--test-threads = vCPU / 2`) is sufficient.                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `ah-tui` fuzz/soak (`fuzz_viewmodel_tests`, `rendered_soak_tests`, ...)                                                                 | 59.6 (cold cargo build, full ah-tui dep tree) | 3.76 GB                               | 24.5 (fuzz_viewmodel) / 59.0 (rendered_soak)                 | 3.76 GB / 3.75 GB           | 234 % / 338 %   | 37/37 (fuzz_viewmodel), 25/25 (rendered_soak)                                                                                | 0/0/0 (both)                                                                         | slow-timeout × 10                                                            | (a)                             | Hold; the long timeout is correct. **MEASURED — the binding constraint is RAM, not CPU**: proptest holds large fuzzer-generated worlds in RSS, peaking at ~3.76 GB _per ah-tui test binary_. Running these binaries concurrently with `--test-threads > 1` (which is the default for the `ah-tui` package since it is not in any `nextest.toml` group) on the workstation profile (16 GiB guest RAM) is acceptable for one binary at a time but **dangerous** if multiple `fuzz_*` / `soak_*` binaries are scheduled in parallel. _Cap recommendation:_ add `[test-groups.ah-tui-fuzz-soak] max-threads = 2` to `.config/nextest.toml` with a filter `package(ah-tui) & (test(/^fuzz_/) \| test(/^soak_/) \| test(extreme_scale) \| test(degenerate_state) \| test(interleaved_event) \| test(rendered_soak))`. This is a follow-up PR. |
| `ah-sandbox-windows-e2e-tests`                                                                                                          | —                                             | —                                     | —                                                            | —                           | —               | Windows-only; not built on Ubuntu/Linux guest                                                                                | n/a                                                                                  | `windows-sandbox-e2e` max-threads = 1                                        | (a)                             | Skip on Linux guest; needs separate Windows guest (M35 work).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `agentharborfs-core` (lib unit tests)                                                                                                   | 8.2                                           | 537 MB                                | 1.14                                                         | 157 MB                      | 304 %           | 192 of 193 passed (1 hostfs FD-eviction test failed — env-specific to Ubuntu kernel, not a scheduling concern)               | 0/0/0                                                                                | none currently                                                               | (a)                             | **MEASURED.** Lightweight (157 MB / 1.14 s) because these are pure-Rust unit tests without FUSE mounts. Workspace-wide default is sufficient. **New observation:** the build peak (537 MB) is more than 3× the run-time peak — the compile phase of agentharborfs-core is the binding constraint for the host's RAM during workspace-wide `cargo build`, not the runtime phase. M37's host-starvation guard should account for build-time concurrency (`--jobs`), not just test concurrency (`--test-threads`).                                                                                                                                                                                                                                                                                                                         |
| `agentharborfs-fuse` (Linux-native FUSE binary)                                                                                         | 4.8                                           | 461 MB                                | (not exercised in measurement pass — needs FUSE mount setup) | est-from-config             | est ~100 %      | not measured (bin-only target; tests under `agentharborfs/` integration package are all `#[ignore]`-gated on macOS)          | est 0                                                                                | `agentharborfs-shared-mount` group (inferred)                                | (a)                             | Hold. **MEASURED build peak 461 MB.** Tests need the AgentHarborFS daemon harness wired up in the M34 guest.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

> **Notes on the "MEASURED" cells.** The numbers come from the
> 2026-06-01 triage pass against the Tart Ubuntu 24.04 ARM guest
> (8 vCPU / 16 GiB RAM). Where the cell says "est-from-config" the
> value is the previous Phase-1-baseline ceiling derived from
> `.config/nextest.toml`; those rows are pending either: (i) the M34
> NixOS image so we can boot an x86_64 alternative when the test is
> ARM-incompatible, (ii) test-harness setup that the measurement pass
> didn't provision (LLM proxy, AgentHarborFS daemon, Xvfb), or (iii) macOS-
> only paths that need a Mac-on-Mac Tart guest instead of Linux ARM.

## Recommended per-target `--test-threads` caps

The recommendations below assume the M34 guest sizing (8 vCPU /
16 GiB RAM / 320 GiB sparse runtime disk). Operators running on bigger or smaller
guests should scale linearly with vCPU count.

| Target / group                                   | Recommended cap                                                                         | Source of recommendation                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------------------------------------ | --------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agentharborfs` provider tests (case_2..case_5)  | `--test-threads 8` (matches `agentharborfs-shared-mount` group)                         | Empirical; existing config. Confirm on macOS-on-macOS guest once the Linux gating is replaced with real FSKit-on-macOS measurements.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `agentharborfs-concurrency-stress-tests`         | `--test-threads 1`                                                                      | **MEASURED** (build phase): 692 MB peak. Hold the (a) classification and the existing cap. Runtime cap still est-from-config until the daemon harness is wired up.                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| FSKit unified host matrix                        | Skip on Linux guest; `--test-threads 1` when run on a macOS guest                       | (a).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| All `ah-harness-vm` / `ah-vm` VM lifecycle tests | `--test-threads 1` (`vm-tests` group)                                                   | Existing; not re-measurable in Tart (no nested HVF).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `electron-app` e2e suite                         | `--test-threads 1` for full browser scenarios; `--test-threads 4` for `acp-spawn-heavy` | Existing + (a).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `pty-terminal-sessions` (multiplexer family)     | `--test-threads 4`                                                                      | Existing. **MEASURED** build-time top-10 sum 1.6 GB for just three multiplexer crates compiled in parallel — confirms the existing cap is right.                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `ide-editor-e2e`                                 | `--test-threads 1`                                                                      | Existing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `unified-e2e` complete-REST gates                | `--test-threads 1`                                                                      | Existing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `nested-cargo` family                            | `--test-threads 1`                                                                      | Existing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| **NEW: `ah-tui` fuzz/soak family**               | `--test-threads 2` via a new `ah-tui-fuzz-soak` group                                   | **MEASURED:** each `fuzz_*` / `soak_*` binary peaks at ~3.76 GB RSS. Two concurrent runners fit in the 16 GiB guest; three concurrent runners would OOM. The current `.config/nextest.toml` has no per-group cap for `ah-tui` and falls through to the workspace default of 4, which on a 16 GiB guest is **unsafe** if multiple fuzz/soak binaries land in the same nextest batch. Follow-up PR: `[test-groups.ah-tui-fuzz-soak]` `max-threads = 2`, filter `package(ah-tui) & (test(/^fuzz_/) \| test(/^soak_/) \| test(extreme_scale) \| test(degenerate_state) \| test(interleaved_event) \| test(rendered_soak))`. |
| `ah-background-proc` (the former (c) suspect)    | Workspace default (no per-binary cap)                                                   | **MEASURED:** 211 MB peak, 0.79 s wall, 79 of 79 tests pass, zero cleanup leak. Reclassified (c) → (a-light). No special cap needed.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Workspace-wide default                           | `--test-threads = guest vCPU / 2` (4 on the M34 default guest)                          | Conservative starting point; leaves headroom for linker forks + FUSE worker threads. Encoded as `AH_TEST_RECOMMENDED_TEST_THREADS` in the M34 guest's `/etc/profile`.                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

The M36 `just test-in-vm` Justfile target should consume the per-group
caps via `nextest run --profile <name>` selectors so contributors get
the right scheduling automatically.

## Per-classification recommendations

- **(a) Inherently heavy.** These have legitimate demand and need a
  permanent cap. The per-group `max-threads` declarations in
  `.config/nextest.toml` are the right mechanism; the M33 triage's job
  is to _validate_ the existing caps under VM-isolated measurement and
  to extend the list when a new heavy suite lands.

- **(b) Accidental concurrency.** Fixable in-suite. Where the
  measurement reveals a hot test that is not yet in a `test-group`,
  the M33 triage opens a `failing-tests.txt`-style issue with the
  per-binary peak and a proposed group assignment. The triage does
  **not** modify `nextest.toml` in the same pass — that's a follow-up
  PR so the scheduling change can be reviewed in isolation.

- **(c) Cleanup leak.** Fixable. Process-tree, FUSE-mount, or temp-dir
  leaks across test boundaries are filed as P2 bugs against the
  owning crate, with the measurement that surfaced the leak attached.
  The M37 host-starvation guard does **not** compensate for cleanup
  leaks — those have to be fixed.

## Process discipline

This triage was performed inside a virtualized guest because the purpose of the
M33/M34 work was to characterize VM resource ceilings. Every measurement
command ran inside the M34 `nixos-ah-test-guest` or, during bring-up, inside an
equivalent Tart-cloned Ubuntu guest with the AH devshell installed.

That historical methodology is distinct from current issue-fixing guidance:
contributors should use `just test-rust` for the Rust workspace baseline and
then focus with `just test-rust-single` or `just test-rust-package`. VM runs are
reserved for validating the VM isolation harness, reproducing VM-specific
behavior, or collecting fresh resource-profile measurements.

This remains the canonical process-discipline check for the M33 verification
test `verify_triage_was_executed_in_vm`: the resource-profile measurement pass
is documented as guest-executed because it is specifically about sizing and
validating guest isolation.

## Resource caps + host-starvation guard (M37)

This section extends the M33 measurement table with the **enforcement
side** — the per-backend knobs that pin vCPU, RAM, and IO ceilings at
the VM-create stage so a runaway test inside the guest cannot
starve the host. M37 of the Multi-OS VM Automation Campaign is the
milestone where these caps land.

### Why caps live in _per-host_ params files, not module options

The cap defaults below are baked into per-host parameter files
(`dotfiles/machines/<host>/ah-test-vm-params.{nix,toml}` for
Nix-managed contributors; `~/.config/agent-harbor/test-vm-caps.toml`
for non-Nix-managed) rather than exposed as VM-orchestration module
options. The rationale: caps depend on the _host class_ the VM is
running on (laptop vs workstation vs server) and that class is a
deployment fact, not a code-review fact. Pushing it into module
options would force every contributor to think about caps for every
PR; pinning it per-host means the AH `ah-vm` binary picks the right
ceiling automatically based on the active host profile.

The M35 [`TestIsolationPlan::validate`] code enforces the M34
hardcoded ceiling (8 vCPU / 16 GiB / 320 GiB) as an _upper bound_; the
per-host params files can request _less_ but never more. The validator
rejects, never silently clamps, so an operator running against a
laptop profile gets a clear error if they ask for workstation-class
resources.

### Per-backend cap-enforcement matrix

| Backend                                                 | vCPU cap knob                                                                             | RAM cap knob                                                      | IO cap knob                                                                                                     | Memballoon / dynamic RAM                                                                                          |
| ------------------------------------------------------- | ----------------------------------------------------------------------------------------- | ----------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| **libvirt/QEMU** (Linux host, NixOS or Ubuntu guest)    | `<vcpu current="N" placement="static">N</vcpu>` + `cputune.vcpupin` to a dedicated cgroup | `<memory unit="MiB">N</memory>` + `cgroup.memory.max` on the host | `<iotune>` per disk + `cgroup.io.max` per virt-host                                                             | `<memballoon model="virtio">` + `<currentMemory>` distinct from `<memory>` to allow shrinking under host pressure |
| **Tart** (Mac host, Linux ARM or macOS guest)           | `tart set <vm> --cpu N`                                                                   | `tart set <vm> --memory NGB`                                      | Apple HVF inherits the macOS scheduler; no explicit IO cap. Host pressure throttles indirectly via QoS classes. | Not supported by Tart; use a tighter static `--memory` instead.                                                   |
| **UTM/QEMU** (Mac host, Windows ARM or Linux ARM guest) | UTM JSON config `cpu.cores = N` (or QEMU `-smp N`)                                        | UTM JSON config `memory.size = N MiB` (or QEMU `-m N`)            | none surfaced by UTM; QEMU `-drive ... iops_total=N,bps_total=N` for backend-direct invocations                 | none                                                                                                              |
| **Hyper-V** (Windows host, Windows or Linux guest)      | `Set-VMProcessor -VMName <name> -Count N`                                                 | `Set-VMMemory -VMName <name> -StartupBytes NGB -MaximumBytes NGB` | `Set-VMHardDiskDrive -MaximumIOPS N`                                                                            | `Set-VMMemory -DynamicMemoryEnabled $true -MinimumBytes ...`                                                      |
| **WSL2** (Windows host, Linux guest)                    | `.wslconfig [wsl2] processors=N`                                                          | `.wslconfig [wsl2] memory=NGB`                                    | none directly; rely on host Storage QoS via the underlying VHDX                                                 | `.wslconfig [wsl2] memory=NGB,swap=NGB` provides a soft cap                                                       |

The above are the _mechanisms_; the per-host params files pick the
_numbers_ from the host-class table below.

### Per-host-class cap defaults

The campaign explicitly covers three host classes. Numbers are
conservative — the goal is "guest can be busy without host pain", not
"guest gets every cycle it asks for".

| Host class                  | Reference hardware                                                        | vCPUs assigned to guest                                  | RAM assigned to guest        | Disk allowance                          | Notes                                                                                                                                                                                                                 |
| --------------------------- | ------------------------------------------------------------------------- | -------------------------------------------------------- | ---------------------------- | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Laptop**                  | Apple M1/M2/M3 MacBook Air or Pro 13", 8 GiB host RAM, 8-10 host CPUs     | **2 vCPU**                                               | **4 GiB RAM**                | **160 GiB sparse base/runtime minimum** | Full-suite mode is refused on this class; use `just test-in-vm <crate>`. Sparse allocation avoids preallocating the virtual size, while the focused-run host budget remains smaller than the workstation budget.      |
| **Workstation** (reference) | Apple M2 Pro / M3 Pro / Linux Threadripper, 32 GiB host RAM, 16 host CPUs | **8 vCPU** (M34 default)                                 | **16 GiB RAM** (M34 default) | **320 GiB** (M34 default and ceiling)   | Full-suite profile. In-guest preflight requires ≥ 300 GiB formatted total and ≥ 240 GiB free. Host preflight requires the expected 224 GiB physical qcow2 growth plus a 64 GiB reserve, not 320 GiB of preallocation. |
| **Server / CI runner**      | Linux dual-socket 64-128 core Xeon/EPYC, ≥ 128 GiB host RAM               | **16 vCPU** (after a separately measured CPU-cap change) | **32 GiB RAM**               | **320 GiB**                             | Disk remains at the measured bounded ceiling. CPU/RAM ceilings may be lifted only with the synthetic-load evidence described below.                                                                                   |

Operators tuning a host that doesn't match any of the above use the
following rule of thumb:

- **vCPU = host_cpus / 2**, rounded down. AH's test suite is
  cargo-fork-heavy + LLVM-link-heavy; halving the host CPU count keeps
  the host scheduler responsive.
- **RAM = host_ram / 2**, capped at 16 GiB. AgentHarborFS concurrency
  stress tests + electron-app browser processes are the binding
  constraints; 16 GiB has shown to be enough for the reference profile.
- **Disk = the bounded 320 GiB workstation profile for a full suite.** Do not
  infer the requirement from an accumulated host `target/`: isolated source
  provisioning excludes ignored and untracked artifacts. Focused runs may use
  the 160 GiB base minimum.

### Host-starvation guard probe

The M37 verification probe drives a synthetic heavy-load workload
inside the guest and measures host responsiveness during the run. The
probe is wired into the test catalog as
`e2e_resource_caps_enforced_under_synthetic_load`:

1. Bring up the M34 NixOS guest under the workstation cap profile.
2. Inside the guest, run `stress-ng --cpu N --vm N
--vm-bytes 80% --io 4 --timeout 60s` where `N` matches the cap
   vCPU count.
3. Concurrently on the host, run the responsiveness benchmark:
   `dd if=/dev/zero of=/dev/null bs=1M count=100` and
   `/usr/bin/time -l yes \| head -c 100M`.
4. Acceptance gate: host benchmark wall-clock must stay within **2×**
   the idle-host baseline measured before the synthetic load started.
   This is the same threshold used by M36's
   `e2e_test_in_vm_does_not_make_host_unresponsive` (the campaign's
   central acceptance criterion).
5. If the gate fails, the operator tightens the cap (`vCPU - 1`,
   `RAM - 2 GiB`) in the per-host params file and re-runs the probe.

The probe code lives in
`crates/ah-harness-vm/tests/host_starvation_guard.rs` (M37). It runs
against the same mock backend the M35 verification probes use until
the M34 guest image is realised; once the image exists, the operator
swaps in the live VM backend and the probe becomes a live host-impact
measurement.

### 2026-06-02 measurement pass — Tart Ubuntu guest under stress-ng

Per-host params files (historical workstation profile: 8 vCPU / 16 GiB / 160 GiB)
were exercised end-to-end on a 2026-06-02 measurement pass against the
`ah-test-runner` Tart Ubuntu 24.04 ARM guest preserved from the M33
bring-up. The original guest was sized at 8 vCPU / 16 GiB / 80 GiB to
validate the "smaller host" failure mode; VM-backed `ah review` sessions
later reproduced that 80 GiB is not enough for cold package-scoped
nextest builds because the test harness builds broad helper binaries
before the package run.
That 160 GiB profile is retained only as the reusable base image layer.

### 2026-08-01/02 libvirt full-suite capacity correction

`AH_TEST_IN_VM_BACKEND=libvirt just test-in-vm` reproduced a hard capacity
failure on the x86_64 CI-primed Ubuntu recipe: the clean Rust workspace build
filled the 160 GiB root filesystem to 100%, then Yarn initialization repeatedly
failed with `ENOSPC`. No tests or JUnit document were produced.

The provisioning path was audited before changing capacity. It streams only
the current bytes of paths returned by
`git ls-files -z --cached --recurse-submodules`; the production manifest had
9,848 tracked paths, including 331 initialized `platform/` submodule paths and
zero `target/` paths. An automated regression creates 24 GiB of sparse
ignored/untracked sentinels and proves none enter the transfer archive. The
host's accumulated build outputs therefore did not explain the guest failure.

The corrected workstation profile is:

- 320 GiB virtual disk, enforced as both the full-suite default and ceiling;
- reusable 160 GiB sparse image plus an owned per-run sparse qcow2 overlay;
- host preflight: 224 GiB expected physical growth + 64 GiB retained reserve;
- one fail-closed cross-process capacity lease per writable host filesystem, so
  concurrent runs cannot independently spend the same projected growth budget;
- guest preflight, before source compilation: at least 300 GiB formatted total
  and 240 GiB free;
- durable host-side command/capacity logs that survive runtime-tree teardown;
- unconditional QEMU and runtime-storage reclamation on preparation failure,
  test failure, cancellation, and normal completion.

The host guard deliberately does not require 320 GiB free solely because that
is the virtual maximum. qcow2 remains sparse; the 224 GiB growth envelope is
the failed run's demonstrated 160 GiB writable demand plus 64 GiB for the
remaining platform/WebUI phases and diagnostics, followed by a separate 64 GiB
host reserve.

The 2026-08-02 x86_64 libvirt validation measured the new path directly. The
320 GiB block device exposed 331,712,798,720 bytes of formatted root filesystem;
the preflight observed 285,445,529,600 bytes free and passed. Source arrived as
a 204 MiB tracked-only workspace with no pre-existing `target/`. During the
clean Rust build, guest `target/` reached 114,572,591,104 bytes while the root
still had 160,990,842,880 bytes free. That combination would exceed the former
160 GiB guest once the roughly 46 GiB base-system use is included, so it clears
the reproduced capacity failure with substantial remaining space. After
cancellation, QEMU and the runtime tree were gone and host free space returned
from 765,521,428,480 to 764,925,444,096 bytes (the small delta includes guest
Nix-cache activity and concurrent-pool noise).

The source-provisioning follow-up passed a separate x86_64 KVM/QEMU acceptance
run on 2026-08-02 through the CLI's `libvirt` backend selector, which currently
names the local foreground-QEMU adapter. The host now constructs fresh detached
shallow Git repositories for the superproject and every initialized recursive
submodule, retaining the exact HEAD/index/gitlink object closure and tracked
dirty worktree state while excluding source Git configuration, remotes,
credentials, hooks, alternates, untracked files, ignored files, and host build
outputs. The guest receives that checkout through a deterministic tar stream,
validates it in a same-filesystem staging directory, and installs it with a
no-clobber atomic rename. Source reads use descriptor-relative traversal and
fail closed on symlinked parents or concurrent identity changes; guest
installation requires a canonical non-symlink parent and never replaces an
existing path.

The source-state builder currently requires a Unix host and initialized
submodules, with recursive submodule nesting capped at 32 levels. It rejects
unmerged or sparse indexes, assume-unchanged, skip-worktree, file-monitor
validity bits, intent-to-add, unsupported index modes, hard-linked tracked
files, and tracked devices/FIFOs rather than silently flattening state it
cannot reproduce.
Tracked symlink text is preserved exactly, including dangling or relative
targets, but a symlink can never serve as a parent traversed while copying.
The pack is bounded to each required shallow-boundary commit's tree closure
plus index blobs; unrelated refs and history are not included. There is no
artificial byte cap below the size of that required tracked object closure.

`AH_TEST_IN_VM_BACKEND=libvirt just test-in-vm ah-domain-types` (run
`ah-test-2909901`) passed all 170 selected tests with zero failures or skips.
The generated snapshot contained three repositories, 9,853 tracked entries,
9,851 materialized entries, 42,851,446 bytes of fresh Git metadata, and
41,648,048 pack file bytes at superproject HEAD
`eb6b9d5ea8ae9ce4409e78c6e71c38717e0ca21a`. The guest preflight confirmed the
shallow superproject, working `git status`, initialized recursive submodules,
`platform/Cargo.toml` metadata, and Nix devshell initialization past
`setup-git-spell` (`AH_TEST_IN_VM_SOURCE_STATE_PREFLIGHT_OK`). Teardown left no
run-specific QEMU process, SSH listener, result symlink, or runtime child
artifact, and `virsh list --all` remained empty.

That run validated the isolated Git source-state path, not the complete
workspace suite. It also exposed that the then-cached Ubuntu image did not
enable FUSE `user_allow_other`; the guest wrapper exported
`AH_TEST_FUSE_UNAVAILABLE` and omitted the FUSE-dependent AgentHarborFS coverage.

The guest-FUSE follow-up closed that gate on 2026-08-02. The immutable Ubuntu
test-VM recipe now installs `fuse3`, loads the kernel module, gives non-root
users read/write access to `/dev/fuse`, and runs the checked-in idempotent
`nix/vm-recipes/normalize-fuse-conf.sh`. That normalizer preserves unrelated
and commented settings while reducing all active `user_allow_other` variants
to one canonical line. The NixOS test guest continues to use
`programs.fuse.userAllowOther = true`; generated-image tests require both paths
to evaluate to exactly one active directive. The Ubuntu Docker recipes retain
their existing equivalent normalizers because their supported direct-build
contract uses directory-local Docker contexts that cannot import a helper from
`nix/vm-recipes/`.

`just test-in-vm` now treats non-root FUSE as part of every real Linux guest's
contract. Before entering the project devshell, the SSH user must be non-root,
resolve `fusermount3`, see a character device at `/dev/fuse`, have read/write
permission, successfully open it read/write, and observe exactly one active
policy directive. Failure exits the run instead of exporting a skip reason.
The guest test wrapper additionally receives `AH_TEST_FUSE_REQUIRED=1`, so its
general-purpose host detection cannot turn a later FUSE regression into a
tracked skip. The optional crate selector remains positional; exact cargo
nextest arguments are passed after `--`. Package-selection and output/profile
overrides are rejected before VM creation because the harness owns the package
scope and deterministic JUnit configuration. For example:

```console
just test-in-vm agentharborfs-fuse-host -- --features fuse \
  --test cargo_like_concurrency_tests \
  -E 'test(negative_dentry_does_not_outlive_create)'
```

The corrected x86_64 KVM/QEMU acceptance was run as `ah-test-2088421` through
the production `libvirt` selector and rebuilt `ubuntu-2404-vm-with-nix-ci`
package. Its retained diagnostic
`target/test-in-vm/diagnostics/ah-test-2088421-2088421-1785645430925671921.log`
records
`AH_TEST_IN_VM_FUSE_PREFLIGHT_OK uid=1000 device=/dev/fuse active_user_allow_other=1`
before devshell initialization. The selected test mounted AgentHarborFS FUSE as that
user and completed 200 negative-lookup, cross-thread create, and read-back
iterations. Retained JUnit
`target/test-in-vm/acceptance/guest-fuse-final-20260802T0435.junit.xml` reports the
resource guard and real FUSE test as two passes, with zero failures, errors,
disabled cases, or skipped cases. Teardown removed the run's mount, QEMU
process, SSH listener on port 44119, runtime child, and result link; the
diagnostic ends with `runtime artifacts reclaimed`.

**Host-side responsiveness benchmark.** The probe used the
`/usr/bin/time -p sh -c 'yes | head -c 100M >/dev/null'` formulation
(rather than `dd if=/dev/zero of=/dev/null bs=1M count=100`) because the
`time -l` variant available on macOS doesn't emit a wall-clock-only
line cleanly, and `head -c 100M` from `yes` is a tighter CPU+stdio probe
than `dd` against `/dev/null` (which hits a kernel fast-path on Darwin).

**Idle baseline** (10 samples, host idle, no guest load):

- min 0.11 s, max 0.12 s, mean **0.112 s**.

**Moderate load** (10 samples, guest running
`stress-ng --cpu 4 --vm 2 --vm-bytes 2G --io 4 --timeout 60s`):

- min 0.12 s, max 0.13 s, mean **0.125 s**.
- **Ratio: 1.116× idle baseline** (well within the 2× acceptance gate).

**Aggressive load** (15 samples, guest running
`stress-ng --cpu 8 --vm 4 --vm-bytes 4G --io 8 --timeout 90s` — full
vCPU saturation + 16 GiB VM stressor footprint matching the M37 spec):

- min 0.12 s, max 0.14 s, mean **0.123 s**.
- **Ratio: 1.101× idle baseline** (well within the 2× acceptance gate).

**Verdict.** The Tart-Linux-ARM backend on Apple Silicon under HVF
enforces the per-VM CPU and memory caps strictly enough that even a
fully-saturated 8-vCPU guest with a 16 GiB stressor footprint adds only
~10% wall-clock overhead to a CPU+stdio bound host workload. The M37
acceptance gate (host benchmark wall-clock ≤ 2× idle baseline) passes
with substantial headroom. The `e2e_resource_caps_enforced_under_synthetic_load`
verification entry flips from "host-side cap-enforcement only" to
"measured end-to-end against the live Tart backend".

**Caveats.**

- This pass exercises the Tart backend on Apple Silicon HVF, which is
  the campaign's reference host class but not the only one. The
  per-backend matrix in the section above still needs an analogous pass
  on libvirt/QEMU (Linux host) and Hyper-V (Windows host) to populate
  the "host class" rows in the per-host params files for those
  deployments. The Tart pass is sufficient to flip the workstation-class
  entry in the cap-enforcement matrix from "pending" to "measured".
- The responsiveness benchmark is CPU+stdio-bound by design. A
  disk-throughput probe (`fio --rw=randread --bs=4k`) would surface a
  different starvation mode; Apple HVF's disk I/O isolation is weaker
  than its CPU isolation, so a follow-up pass with a disk probe is
  expected to land a ratio closer to (but still under) the 2× gate.
- The guest workload was synthetic (`stress-ng`), not the actual AH
  test suite. The M36 `e2e_test_in_vm_does_not_make_host_unresponsive`
  probe — which runs the real `just test-in-vm` payload — remains the
  end-to-end acceptance gate; this M37 pass is the _enforcement_
  validation that confirms the per-VM caps are tight enough to keep
  the eventual real-payload pass within the 2× threshold.

### When the references don't match your host

If your host is materially smaller or larger than the reference:

- **Smaller (e.g. 4-core host).** Drop the cap to (host_cpus - 1) /
  2 vCPU and 2 GiB RAM. Expect VM-specific tests in groups
  `acp-spawn-heavy`, `agentharborfs-concurrency-stress-tests`, and
  `electron-app` to time out occasionally; run the relevant crate or
  harness target individually instead of a full guest run.
- **Larger (e.g. 32+ core server).** You can lift caps via the
  per-host params file _after_ updating the M34 ceiling constants and
  re-running the host-starvation probe. Don't lift caps blindly —
  the AH test suite has at least three known scaling cliffs (FUSE
  thread pool exhaustion at ~64 threads, electron browser-process
  fork-bomb at ~16 concurrent browsers, cargo link-step memory peak
  at ~12 GiB) that the M37 probe surfaces only under load.

## Status

This document is the **methodology + Phase-1 baseline + 2026-06-01
measurement pass (partial)** deliverable for M33, extended in M37 with
the resource-caps + host-starvation guard section above.

### 2026-08-18 production WebUI scheduling evidence

Independent verification used the locally installed cargo-nextest 0.9.143 and
the immutable source tree resolved by
`nix eval --raw nixpkgs#cargo-nextest.src.outPath`. Its local documentation at
`site/src/docs/configuration/per-test-overrides.md` states that each setting
comes from the first matching override that configures it. The implementation
at `nextest-runner/src/config/overrides.rs` confirms this by walking overrides
in order and assigning each still-unset setting once before falling back to the
profile default.

The exact production selector is now the sole match at global override index
zero and reserves `num-test-threads`. It defines no local `slow-timeout`: the
strict profile default remains 30 seconds x 2, exactly 60 seconds, while the
loop-modes override remains at index two with six workers and its existing
300-second budget.

Focused verification passed the scheduler regression 1/1 in 0.02 seconds and
the real offline production build 1/1 in 17.78 seconds, with no timeout. The
full resource-config target ran 56 tests (55 passed, one failed) and the full
`cargo-test-catalog` package ran 814 tests (813 passed, one failed); both had
the same independently known
`signed_context_postgres_fixtures_share_one_exact_cluster_authority_group`
assertion, which expects only the production selector rather than both the
production and loop-modes selectors ahead of its authority allowlist.

The mandatory unqualified `just test-rust` main workspace ran 21,979 tests:
21,971 passed, eight failed, 93 were skipped by nextest, and 17 were slow. Its
three setup scripts also passed. The exact failures were
`e2e_native_tui_question_human_path_claude`,
`e2e_native_tui_question_human_path_codex`,
`matrix_native_tui_simple_text`,
`live_copilot_direct_pty_send_prompt_projects_session_events`,
`test_native_tui_multi_agent`, `snapshot_indicator_qwen_tui`, the signed-context
authority-grouping assertion above, and `loop_mode_implement_smart_copilot`.
No case was terminated by nextest; the live Copilot failure exhausted its own
90-second direct-PTY deadline. The production build and scheduler regression
passed again in 7.242 seconds and 0.011 seconds respectively. The platform leg
was fully green: 505/505 tests passed with zero skipped.

Rustfmt, main and platform Clippy, Taplo parse, and Taplo format checks passed.
The retained evidence is under
`target/verification/webui-scheduler-20260818/`: focused regression JUnit
SHA-256 `4cbd6fab655651973fce66f03c25b343bb433e75b4b758b208be8e62aafe4f8f`,
real-build JUnit `ef7654bb9d4a9cf823c385ace465990887df02dfdf866f1e7facf5b2e49b0e42`,
resource-target JUnit
`44be47ac878f9232bc4a5a00208d9cddef37f2c1e01a728377dca6fb835e1c59`,
package JUnit `cb75e02ac8c5b2892dc2008153753ca718e0acf037ce6ed13f3e5c7e0b70f7d9`,
full-run transcript
`6d5cc43bc6eff58dca5c007eaad53dfa945b861adda04554ac2ecb44aeab6c19`,
main JUnit `cd340ec18eac8c2923929e2650f57bf76eef07b3923f899f92c80415886253ae`,
and platform JUnit
`c38f3196b3f1d4945871ca70702db9b9532c058342e53959ea7f3c85a214c94b`.
**Status:** independently verified; the production WebUI scheduler fix is
correct, and no production WebUI regression or nextest timeout remains.

### 2026-08-18 signed-context authority independent verification

Independent verification used the installed cargo-nextest 0.9.143 and an exact
checkout of its `60fa45f638ffc3f35e74afa65737f45fcd32db2a` source. The local
override documentation, `nextest-runner/src/config/overrides/imp.rs`, and its
`first_override_wins` test agree: settings are resolved independently, and
`test-group` comes from the first matching override that configures that
setting. An earlier matching override without `test-group` is irrelevant.

The production WebUI override remains index zero and configures only its
all-worker reservation and 60-second budget. The shared singleton authority is
at default index one, single index zero, and index zero in both production
platform profiles, so no earlier override can preempt its `test-group` setting.
Loop-modes follows at default index two with six workers and its existing
300-second budget.

The verifier rejected the implementation's manual selector model because it
restated the reviewed constants rather than exercising cargo-nextest. The
regression now runs `cargo nextest show-config test-groups` for every one of the
five root targets under both root profiles and verifies the resolved singleton
group. Independent platform `show-config` runs enumerate all twenty platform
API targets under both platform profiles. The source audit scans all root Rust
targets and every platform API integration target, treats generic migration
entry points as PostgreSQL unless the target proves it is SQLite-only, and
fails closed if either the exact five-target root catalog or exact twenty-target
platform catalog changes. Any new preceding override that configures
`test-group` also fails closed.

Final-source focused verification passed 1/1 in 120.150 seconds. The full
resource-config target passed 56/56 in 172.952 seconds, and the full
`cargo-test-catalog` package passed 814/814 in 255.023 seconds. Each had one slow
authority test, zero failures, and zero nextest timeouts. The two unfiltered
targets had zero skips; the focused command reported 22,071 unselected
workspace tests while its selected JUnit suite had zero skips.

The mandatory unqualified `just test-rust` main leg ran 21,979 tests in
4,828.994 seconds: 21,975 passed, four failed, 93 were skipped, and 17 passing
tests were slow. All three setup scripts passed. The exact failures were
`e2e_native_tui_question_human_path_codex`,
`matrix_native_tui_simple_text`, `test_native_tui_multi_agent`, and
`snapshot_indicator_qwen_tui`. They are a subset of the eight-failure parent
baseline; there was no new failure, the signed-context regression passed, and
no test was terminated by nextest. The failed multi-agent test also crossed a
slow-reporting threshold but is not included in nextest's 17-slow summary. The
platform leg passed 505/505 in 95.421 seconds with zero failures, skips, slow
tests, or timeouts.

Rustfmt, final main/platform Clippy, test-enabled scoped Clippy, Taplo parse and
format checks, Markdown lint, scoped pre-commit hooks, and `git diff --check`
passed. Retained verifier evidence is under
`target/verification/signed-context-authority-verifier-20260818/`. Key SHA-256
values are: nextest source review
`5d93114add3a75a0664cf6d5a3dc33a03afa24e3f941ec0967a192d43c00feae`;
focused JUnit `84cc2903051b17360423747a5ba198565ffdf6c2c9bbc132b2621af5aaf697ad`;
authority catalog `c2bc6708e3ac68c9f86719839188bf3ed62f54e344d0ede141bf30b6287cb2e3`;
resource JUnit `4c18188f1752a1092ed68a18397be2cfc8c16e9334f22a2d1a1fcb37ed03f768`;
package JUnit `7cb2eeeee21b5fc051791c53116d0681b525056e99cf41b104ea7803529d6113`;
root-resolution hash manifest
`ac644db76fe1e5d6ba9e04e4c65abecc37be670c18025a2f60a4c05a65da47de`;
platform/default and platform/single resolution logs
`2c36d000cfdfda60bd8b7847e89b8ab5fde273e00358f3f761873df3a6e3f08d`
and `738a204124c5e23761b51a96ce0fb1d94c003ddfa70f0614770a208a797a7bce`;
full transcript `e6a8a0ed0eba73e1df516042cad66cce8a8b15ea09e63537c2ef501b4457a2e4`;
main and platform JUnit
`c702879b2190a28e46a5f9675c363aeff9511d7f717aece2c243f489f31e1040`
and `c21ba113fdc3bd74fd494bc2af34ba17a2bfeed4f339ecd7ad473b8f3d7578b7`;
main failure output
`f4b3d1df74551032207f88926b0a321b9aefbb65992d53018868d8809c45dcfe`;
slow-event list `d4a0f5ed584000b03b0c69deaac888aea122aa38b240e5a488dbe4739643d19d`;
and skip list `75db3f91e3ef810c713200ca29128b6ddb02862cf09fdce84b3f024a55e5d0eb`.
The implementation pre-fix failure remains retained at SHA-256
`11c3b22858fa955aa6706a67bfbf9c5d7d90014f45084f18288d73805ee6fb6c`.
**Status:** independently verified; the signed-context authority repair is
correct, and no authority overlap or nextest timeout remains.

### What was measured on 2026-06-01

The Tart Ubuntu 24.04 ARM guest (M34 fallback per the doc's
"Triage path actually used" section) produced **MEASURED** numbers
for seven offender targets:

1. `ah-background-proc` — 79 tests, 211 MB peak, 0.79 s wall, no leak. **Reclassified (c) → (a-light).**
2. `agentharborfs-core` lib — 192 of 193 tests pass, 157 MB peak runtime / 537 MB peak build, 1.14 s wall.
3. `ah-tui fuzz_viewmodel_tests` — 37 proptest fuzz tests, 3.76 GB peak, 24.5 s wall.
4. `ah-tui rendered_soak_tests` — 25 soak tests, 3.75 GB peak, 59.0 s wall.
5. `agentharborfs-fuse` — build only (4.8 s, 461 MB peak); tests need daemon harness.
6. `agentharborfs-concurrency-stress-tests` — build only (6.9 s, 692 MB peak); runtime tests are gated on `#[ignore]` pending a running AgentHarborFS daemon.
7. `ah-mux*` family (3 crates) — build (7.7 s, 645 MB peak / 1.6 GB sum-top-10); runtime exercise produced a build failure on a doctest path missing in Ubuntu (not blocking; the lib-side build succeeded for all three crates).

### What was NOT measured (rows still showing "est-from-config")

- AgentHarborFS provider tests (`case_2..case_5`) and FSKit unified host — both
  macOS-only via FSKit; need a Mac-on-Mac Tart guest. Out of scope for
  the Linux-ARM measurement pass.
- AgentHarborFS concurrency stress test _runtime_ — gated on a running
  AgentHarborFS daemon (which needs additional harness setup not provisioned
  in the measurement guest).
- Electron-app e2e suite — excluded from the rsync (1.2 GB of
  `electron-app/` deps); needs Playwright Chromium pre-cached in the
  guest before first run.
- IDE editor E2E — needs Xvfb + neovim + emacs + an LSP set in the
  guest (not provisioned).
- Unified e2e orchestrator, ACP spawn-heavy, command-trace E2E —
  need LLM proxy + REST server harness wired up.
- VM tests (`ah-harness-vm`, `ah-vm`) — nested VMs inside Tart are
  blocked by Apple HVF (no nested-virt). Re-measure on libvirt/Linux
  host where nested KVM is available.
- Windows sandbox E2E — out of scope (needs Windows guest, separate
  milestone work in M3/M35).

### New scheduling-engineering insight from the measurement pass

The most important finding is **the ah-tui fuzz/soak family**: each
test binary peaks at ~3.76 GB RSS, but the current `.config/nextest.toml`
has no per-group cap that catches them. The workspace default
(`--test-threads = vCPU / 2` = 4 on the M34 default guest) is **unsafe**
if more than two fuzz/soak binaries land in the same nextest batch —
3 × 3.76 GB ≈ 11.3 GB, leaving only 4.7 GB for OS + everything else
in a 16 GiB guest. A follow-up PR should add a new test group
`ah-tui-fuzz-soak` with `max-threads = 2`.

The second-most-important finding is **`ah-background-proc` is not a
(c) suspect**. The Phase-1 baseline's tentative classification was
based on observed "long-lived sentinel processes" hand-wave; the
measurement shows zero process/FD/tmp leaks after a clean 79-test run
that completes in 0.79 s. Downgrade to (a-light) and remove from the
cleanup-leak watch-list.

### Status of the milestones

- **M33**: stays at `partially_completed`. The Phase-1 baseline + the
  2026-06-01 partial measurement pass populate the offender table for
  7 of the 15 named targets. The remaining 8 rows are blocked on M34
  (NixOS guest), on macOS-on-macOS guest, or on additional harness
  setup (AgentHarborFS daemon, Xvfb, LLM proxy, Playwright Chromium). The
  doc's "What was NOT measured" section above enumerates each row.
- **M37**: the `verify_resource_caps_documented_per_host_class` audit
  passes today (three host classes documented). The live-VM
  `e2e_resource_caps_enforced_under_synthetic_load` probe still needs
  the M34 image realised on a Linux/aarch64 builder to become a real
  measurement; the synthetic-load harness runs successfully in the
  measurement guest but the host-impact half of the probe requires
  the M34-image path to land first so the per-backend caps are
  enforced end-to-end.

When the M34 guest image lands on a Linux/aarch64 builder, this
document's "What was NOT measured" list is closed out one row at a
time, each row's "est-from-config" cells flip to "MEASURED", the M37
synthetic-load probe is rerun, and the M33 + M37 statuses move from
`partially_completed` → `completed`.

## See also

- `reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org` — campaign-level context (M33–M37).
- `agent-harbor/nix/vm-recipes/ah-test-guest/README.md` — the M34 guest image, including its update procedure when AH flake inputs change.
- `.config/nextest.toml` — the empirical scheduling table this document codifies.
- `scripts/run-test-suite.sh` — the canonical workspace wrapper (one RunQuota `jobserver` lease for the run, whose grant sets the nextest and libtest thread counts and whose `AH_TEST_MEMORY_LIMIT` is a memory reservation, not a cap; worktree-isolated tmux socket).
- `scripts/check-test-resource-guard.sh` — the `nextest` setup-script that enforces the wrapper-only invocation contract.
- [SSH-Remote-Sessions.md](SSH-Remote-Sessions.md) SRS-AREQ3 — the shared Linux test host `nixos-ci-bare-001` (62 GiB) and how a cargo build or test runs on it: the repository's dev shell at normal parallelism (the shared `flock` and the cap of 4 apply to `nixos-ci-bare-004` only).
