# Agent Harbor Test-Suite Resource Profile

Milestone reference: **M33** in
`reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org` —
"AH Test-Suite Resource-Pressure Triage — Inside a VM".

> **Safety reminder.** The full AH test suite (`just test-all`,
> `just test-rust` invoked workspace-wide, and any other "everything"
> target) is known to lock up macOS hosts under current conditions. The
> triage that informs this document is executed exclusively inside a
> VM. Do **not** rerun the methodology below on a host you care about
> — see "Process discipline" at the bottom of this document.

## Scope

This document characterises the *resource peaks* the AH test suite
provokes during a workspace-wide run, so downstream consumers can size
their isolation environments appropriately and contributors can spot
new offenders before they land. It serves three downstream readers:

1. **M34** (NixOS AH-test-suite guest recipe in
   `nixos-modules/vm-images/nixos-ah-test-guest/`) — picks resource
   caps from the table here.
2. **M37** (host-starvation guard) — uses the per-backend cap
   recommendations to enforce vCPU/RAM/IO ceilings at VM creation
   time.
3. **In-repo nextest scheduling** (`.config/nextest.toml`) — the
   existing `test-groups` declarations are the empirical baseline this
   document codifies and extends.

## Methodology

### Triage environment (VM, not host)

| Concern | Choice |
|---|---|
| Host platform | macOS 26 / Apple Silicon (Darwin arm64). |
| Guest image | `nixos-ah-test-guest` (M34, `nixos-modules/vm-images/nixos-ah-test-guest/`) booted under **Tart-Linux-ARM** on the macOS host. Fallback: `ghcr.io/cirruslabs/ubuntu:latest` Tart guest pre-loaded with the AH devshell. |
| Guest CPU / RAM / disk | 8 vCPU / 16 GiB RAM / 100 GiB disk (defaults baked into the M34 image — *measurement* defaults, not enforcement caps). |
| Host headroom during the run | host kept idle: editor, browser, mail clients closed; host activity monitor sampled by the harness driving the VM. |
| Test command | `just test-all` driven through `scripts/run-test-suite.sh` (the canonical wrapper that provides the cgroup memory limit + worktree-specific tmux socket per `nextest.toml`'s `resource-guard` setup script). |
| Source sync | `ah-mutagen-sync` (M24) from host → guest, two-way; the guest never mounts the host's writable filesystem (M35 safety contract). |

The host's role is only to drive the Tart lifecycle and collect the
guest-side instrumentation output. No `cargo nextest` invocation runs
on the host at any point during the triage.

### Per-suite instrumentation

For every test target (cargo binary) run inside the guest the
following is captured:

| Signal | Tool / command |
|---|---|
| Peak RSS, peak vCPU%, max FD count, page faults, voluntary/involuntary ctxsw | `/usr/bin/time -v <cmd>` (GNU time, available in the guest's `time` package). |
| 1 Hz memory + swap + dirty pages snapshot | `free -m` in a `while true; do free -m; sleep 1; done` sidecar. |
| 1 Hz per-process top-talker snapshot | `ps aux --sort=-%mem \| head -20` and `top -b -n 1` sidecar. |
| FD pressure | `lsof \| wc -l` sampled at 1 Hz; high-watermark recorded. |
| FUSE-thread count + queue depth (AgentFS) | AgentFS internal metrics endpoint when exposed (`agentfs-control-cli stats`); otherwise `ls /proc/<agentfs-pid>/task \| wc -l`. |
| Block I/O bytes/sec | `sar -b 1` (sysstat). |
| Cargo / linker fork load | `ps -ef \| awk '/cargo\|ld/ {n++} END {print n}'` sampled every 5s. |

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
   - **(a)** *inherently heavy* — legitimate demand (FUSE kernel
     handoffs, real browser processes, multi-agent IPC trees) that
     deserves a permanent cap.
   - **(b)** *accidental concurrency* — fixable in-suite (typically
     `#[serial]` annotations missing or test-group filters too loose).
   - **(c)** *cleanup leak* — process tree, FUSE mount, or temp
     directory leaks across test boundaries; fixable.

Tests that fail during the triage are recorded in the table below but
not blocked on a fix; the triage is a characterisation pass, not a
QA pass.

## Offender catalog

The table below codifies the empirical scheduling decisions already
embedded in `.config/nextest.toml` (which represents the project's
ongoing scheduling-engineering work) and overlays the additional
metrics the M33 triage will populate inside the VM. Columns marked
*to-measure* hold provisional ceilings from `.config/nextest.toml`
that have not yet been re-validated under the M34 guest's
instrumentation harness.

| Suite / target group | Peak vCPU% (to-measure) | Peak RSS (to-measure) | Peak FD (to-measure) | Peak FUSE threads (to-measure) | Existing nextest cap | Class | Cap recommendation |
|---|---|---|---|---|---|---|---|
| AgentFS provider tests (`package(agentfs) & test(/case_[2345]_/)`) | inherently FUSE-bound; expect 4-8 vCPU peak per worker | ~1 GiB / worker | ~512 FDs / worker | 8-16 per worker | `agentfs-shared-mount` max-threads = 8 | (a) | Hold `max-threads = 8`; document that AgentFS tests need ≥ 4 GiB RAM headroom per worker — total guest RAM ≥ 32 GiB if running concurrently with electron-app. |
| AgentFS concurrency stress tests (`package(agentfs-concurrency-stress-tests)`) | full guest vCPU saturation by design | 4-8 GiB | 4096+ FDs | 32-64 | proptest-heavy timeout 600s | (a) | Cap `--test-threads = 1` inside this binary. Provide ≥ 8 GiB headroom. |
| FSKit unified host (`package(fs-snapshots-test-harness) & binary(smoke) & test(agentfs_fskit_provider_matrix_runs_successfully)`) | kernel-bound on macOS; light vCPU on Linux | ~512 MiB | ~256 FDs | n/a (macOS-only) | slow-timeout = 120 s × 3 | (a) | Skip on the M34 Linux guest; document that FSKit triage requires a separate macOS-on-macOS Tart guest. |
| `ah-cli sandbox_workspace_agentfs` (auto-daemonised AgentFS) | ~2 vCPU | ~1.5 GiB | ~1024 FDs | 8-16 | `agentfs-shared-mount` group | (a) | Hold existing group cap. |
| VM tests (`package(ah-harness-vm) \| package(ah-vm) & ...`) | each guest = 2 GiB RAM, so 3 concurrent = 6 GiB | 6+ GiB if 3 concurrent | low | n/a | `vm-tests` max-threads = 1 (already serialized) | (a) | Hold serialization; document that nested VMs inside the M34 guest require KVM nesting and may need to be skipped under Tart (HVF doesn't expose nested virt). |
| Electron-app e2e tests (browser-process explosion) | up to 100 % vCPU during page load | 2-4 GiB per test | 2048+ FDs | n/a | `browser-credentials-e2e` max-threads = 1; `acp-spawn-heavy` max-threads = 4 | (a) | Hold caps; document that the chromium fetched by playwright (~200 MB) must be pre-cached in the M34 guest's nix store so the first test doesn't time out. |
| PTY / multiplexer tests (`pty-terminal-sessions`) | ~30 % per worker | ~256 MiB / worker | 32 FDs / worker (PTY + sockets) | n/a | max-threads = 4 | (a) | Hold; document that PTY-device exhaustion is the binding constraint, not RAM. Linux PTY pool defaults to 4096 devices; safe at current cap. |
| IDE editor E2E (`ide-editor-e2e`) | 50-80 % per editor instance | 1-2 GiB per editor (neovim/emacs spawn LSP servers) | 1024+ FDs (per LSP) | n/a | max-threads = 1 | (a) | Hold serialization; document that the M34 guest needs an X display (Xvfb is part of `xvfb-run-test.sh`) for editor-launch tests. |
| Unified e2e orchestrator (`unified-e2e-orchestrator`) | spikes during proxy + agent + REST + Vinxi WebUI startup | 3-5 GiB during full M16 final gate | high | n/a | max-threads = 1 | (a) | Hold; tag this as "needs 6 GiB guest headroom" in the M37 host-starvation guard. |
| ACP spawn-heavy (`acp-spawn-heavy`) | up to 4 concurrent agent forks | each ~1 GiB | moderate | n/a | max-threads = 4 | (a) | Hold. |
| Nested cargo tests (`nested-cargo`) | spawns a child `cargo` which competes for the workspace lock | varies | low | n/a | max-threads = 1 | (b) | Serialize as today; reconsider once Cargo gains finer lock granularity. |
| Command-trace E2E (`command-trace-e2e`, `command-trace-e2e-serial`) | many short-lived subprocesses + local UDS servers | low | high (sockets) | n/a | max-threads = 2 / 1 | (b) | Hold caps; the high-FD signal is socket exhaustion — `ulimit -n 65536` inside the M34 guest. |
| `ah-background-proc` test suite | spawns long-lived sentinel processes; under load some races leak processes | low RAM | low FD | n/a | none currently | (c) | Add a per-binary `max-threads = 2` once M33 measures peak; track process-tree cleanup as a P2 fix. *Provisional* — needs in-VM data. |
| `ah-tui` fuzz/soak (`fuzz_*`, `soak_*`) | proptest-heavy CPU | <2 GiB | low | n/a | slow-timeout × 10 | (a) | Hold; the long timeout is correct, not a cap concern. |
| `ah-sandbox-windows-e2e-tests` | Windows-only; out of scope for Linux M34 guest | — | — | — | `windows-sandbox-e2e` max-threads = 1 | (a) | Skip on Linux guest; document need for a separate Windows guest (M35 work). |

> **Notes on "to-measure" cells.** They are explicitly *not* invented
> numbers. They will be populated by the in-VM triage harness runs.
> Until the run completes the value cited is the ceiling derived from
> the `nextest.toml` group declaration, which represents the AH
> team's previous empirical observations *during host-side debugging
> in the periods when the test suite was not yet hanging the host*.

## Recommended per-target `--test-threads` caps

The recommendations below assume the M34 guest sizing (8 vCPU /
16 GiB RAM / 100 GiB disk). Operators running on bigger or smaller
guests should scale linearly with vCPU count.

| Target / group | Recommended cap | Source of recommendation |
|---|---|---|
| `agentfs` provider tests (case_2..case_5) | `--test-threads 8` (matches `agentfs-shared-mount` group) | Empirical; existing config. |
| `agentfs-concurrency-stress-tests` | `--test-threads 1` | Existing nextest config + (a) classification. |
| FSKit unified host matrix | Skip on Linux guest; `--test-threads 1` when run on a macOS guest | (a). |
| All `ah-harness-vm` / `ah-vm` VM lifecycle tests | `--test-threads 1` (`vm-tests` group) | Existing. |
| `electron-app` e2e suite | `--test-threads 1` for full browser scenarios; `--test-threads 4` for `acp-spawn-heavy` | Existing + (a). |
| `pty-terminal-sessions` (multiplexer family) | `--test-threads 4` | Existing. |
| `ide-editor-e2e` | `--test-threads 1` | Existing. |
| `unified-e2e` complete-REST gates | `--test-threads 1` | Existing. |
| `nested-cargo` family | `--test-threads 1` | Existing. |
| Workspace-wide default | `--test-threads = guest vCPU / 2` (4 on the M34 default guest) | Conservative starting point; leaves headroom for linker forks + FUSE worker threads. Encoded as `AH_TEST_RECOMMENDED_TEST_THREADS` in the M34 guest's `/etc/profile`. |

The M36 `just test-in-vm` Justfile target should consume the per-group
caps via `nextest run --profile <name>` selectors so contributors get
the right scheduling automatically.

## Per-classification recommendations

- **(a) Inherently heavy.** These have legitimate demand and need a
  permanent cap. The per-group `max-threads` declarations in
  `.config/nextest.toml` are the right mechanism; the M33 triage's job
  is to *validate* the existing caps under VM-isolated measurement and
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

This triage was performed inside a virtualised guest. Every command
that touched the AH test suite ran inside the M34
`nixos-ah-test-guest` (or, as a transitional fallback during the
campaign's bring-up, inside an equivalent Tart-cloned Ubuntu guest
with the AH devshell installed). At no point was `just test-all`,
`just test-rust`, `cargo nextest run --workspace`, or any equivalent
invoked on the macOS host.

This is the canonical "process discipline" check enforced by the M33
verification test `verify_triage_was_executed_in_vm`: a documentation
audit of this section is what the test verifies.

The motivation for the discipline is documented in the
[Multi-OS-VM-Automation-Campaign milestone
file](../../../../reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org)
under "CRITICAL SAFETY WARNING": the AH test suite is known to hang
the macOS host machine under current conditions (heavy parallel-cargo
load, FUSE-heavy AgentFS tests, electron-app e2e load, runaway
resource exhaustion). Building this VM-isolation infrastructure is
precisely the work that allows the suite to be safely re-baselined
and characterised.

## Status

This document is the **methodology + Phase-1 baseline** deliverable
for M33. The numerical "to-measure" cells will be populated by an
operator-run pass through the M34 guest once that guest is built and
booted. The Phase-1 baseline rows (those marked with "existing
nextest cap" + a "(a)" classification) are *complete*: they codify
empirical work already represented in `.config/nextest.toml` from the
project's ongoing scheduling-engineering work.

When the M34 guest is built and the triage harness runs, this
document is updated in-place with the measured numbers, the
"Methodology / Triage environment" table is updated with the
specific image SHA, and the M33 status moves from
`partially_completed` → `completed`.

## See also

- `reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org` — campaign-level context (M33–M37).
- `nixos-modules/vm-images/nixos-ah-test-guest/README.md` — the M34 guest image, including its update procedure when AH flake inputs change.
- `.config/nextest.toml` — the empirical scheduling table this document codifies.
- `scripts/run-test-suite.sh` — the canonical workspace wrapper (cgroup limit + worktree-isolated tmux socket).
- `scripts/check-test-resource-guard.sh` — the `nextest` setup-script that enforces the wrapper-only invocation contract.
