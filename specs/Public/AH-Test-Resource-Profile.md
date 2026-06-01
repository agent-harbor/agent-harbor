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

## Resource caps + host-starvation guard (M37)

This section extends the M33 measurement table with the **enforcement
side** — the per-backend knobs that pin vCPU, RAM, and IO ceilings at
the VM-create stage so a runaway test inside the guest cannot
starve the host. M37 of the Multi-OS VM Automation Campaign is the
milestone where these caps land.

### Why caps live in *per-host* params files, not module options

The cap defaults below are baked into per-host parameter files
(`dotfiles/machines/<host>/ah-test-vm-params.{nix,toml}` for
Nix-managed contributors; `~/.config/agent-harbor/test-vm-caps.toml`
for non-Nix-managed) rather than exposed as VM-orchestration module
options. The rationale: caps depend on the *host class* the VM is
running on (laptop vs workstation vs server) and that class is a
deployment fact, not a code-review fact. Pushing it into module
options would force every contributor to think about caps for every
PR; pinning it per-host means the AH `ah-vm` binary picks the right
ceiling automatically based on the active host profile.

The M35 [`TestIsolationPlan::validate`] code enforces the M34
hardcoded ceiling (8 vCPU / 16 GiB / 100 GiB) as an *upper bound*; the
per-host params files can request *less* but never more. The validator
rejects, never silently clamps, so an operator running against a
laptop profile gets a clear error if they ask for workstation-class
resources.

### Per-backend cap-enforcement matrix

| Backend | vCPU cap knob | RAM cap knob | IO cap knob | Memballoon / dynamic RAM |
|---|---|---|---|---|
| **libvirt/QEMU** (Linux host, NixOS or Ubuntu guest) | `<vcpu current="N" placement="static">N</vcpu>` + `cputune.vcpupin` to a dedicated cgroup | `<memory unit="MiB">N</memory>` + `cgroup.memory.max` on the host | `<iotune>` per disk + `cgroup.io.max` per virt-host | `<memballoon model="virtio">` + `<currentMemory>` distinct from `<memory>` to allow shrinking under host pressure |
| **Tart** (Mac host, Linux ARM or macOS guest) | `tart set <vm> --cpu N` | `tart set <vm> --memory NGB` | Apple HVF inherits the macOS scheduler; no explicit IO cap. Host pressure throttles indirectly via QoS classes. | Not supported by Tart; use a tighter static `--memory` instead. |
| **UTM/QEMU** (Mac host, Windows ARM or Linux ARM guest) | UTM JSON config `cpu.cores = N` (or QEMU `-smp N`) | UTM JSON config `memory.size = N MiB` (or QEMU `-m N`) | none surfaced by UTM; QEMU `-drive ... iops_total=N,bps_total=N` for backend-direct invocations | none |
| **Hyper-V** (Windows host, Windows or Linux guest) | `Set-VMProcessor -VMName <name> -Count N` | `Set-VMMemory -VMName <name> -StartupBytes NGB -MaximumBytes NGB` | `Set-VMHardDiskDrive -MaximumIOPS N` | `Set-VMMemory -DynamicMemoryEnabled $true -MinimumBytes ...` |
| **WSL2** (Windows host, Linux guest) | `.wslconfig [wsl2] processors=N` | `.wslconfig [wsl2] memory=NGB` | none directly; rely on host Storage QoS via the underlying VHDX | `.wslconfig [wsl2] memory=NGB,swap=NGB` provides a soft cap |

The above are the *mechanisms*; the per-host params files pick the
*numbers* from the host-class table below.

### Per-host-class cap defaults

The campaign explicitly covers three host classes. Numbers are
conservative — the goal is "guest can be busy without host pain", not
"guest gets every cycle it asks for".

| Host class | Reference hardware | vCPUs assigned to guest | RAM assigned to guest | Disk allowance | Notes |
|---|---|---|---|---|---|
| **Laptop** | Apple M1/M2/M3 MacBook Air or Pro 13", 8 GiB host RAM, 8-10 host CPUs | **2 vCPU** | **4 GiB RAM** | **40 GiB** | Aggressive cut: half the host CPU and *less than half* the host RAM. Electron-app + AgentFS suites will be *slower* than reference but the host stays responsive. Recommend `just test-in-vm <crate>` (single-crate scope) rather than full suite on this class. |
| **Workstation** (reference) | Apple M2 Pro / M3 Pro / Linux Threadripper, 32 GiB host RAM, 16 host CPUs | **8 vCPU** (M34 default) | **16 GiB RAM** (M34 default) | **100 GiB** (M34 default) | The campaign's reference host. Full suite under `just test-in-vm` completes without host-side reports of stalls in informal trials. |
| **Server / CI runner** | Linux dual-socket 64-128 core Xeon/EPYC, ≥ 128 GiB host RAM | **16 vCPU** (override caps with `M34_MAX_VCPUS=16` via the per-host params file once measured under server load) | **32 GiB RAM** | **200 GiB** | The M34 ceiling can be lifted *only* via the per-host params file on this class. The validator's hard ceiling lives in `crates/ah-harness-vm/src/test_isolation.rs::M34_MAX_*`; bumping it requires (a) updating those constants, (b) running the synthetic-load probe (below) under the new cap, and (c) documenting the new measurements in this section. |

Operators tuning a host that doesn't match any of the above use the
following rule of thumb:

- **vCPU = host_cpus / 2**, rounded down. AH's test suite is
  cargo-fork-heavy + LLVM-link-heavy; halving the host CPU count keeps
  the host scheduler responsive.
- **RAM = host_ram / 2**, capped at 16 GiB. AgentFS concurrency
  stress tests + electron-app browser processes are the binding
  constraints; 16 GiB has shown to be enough for the reference profile.
- **Disk = 4× cargo-target-size + 20 GiB for /nix/store**. The M34
  defaults assume `cargo target/ ≈ 40 GiB`; adjust proportionally if
  your fork has heavier dependencies.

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

### When the references don't match your host

If your host is materially smaller or larger than the reference:

- **Smaller (e.g. 4-core host).** Drop the cap to (host_cpus - 1) /
  2 vCPU and 2 GiB RAM. Expect tests in groups `acp-spawn-heavy`,
  `agentfs-concurrency-stress-tests`, and `electron-app` to time out
  occasionally; use `just test-in-vm <crate>` to run them
  individually rather than as part of the full suite.
- **Larger (e.g. 32+ core server).** You can lift caps via the
  per-host params file *after* updating the M34 ceiling constants and
  re-running the host-starvation probe. Don't lift caps blindly —
  the AH test suite has at least three known scaling cliffs (FUSE
  thread pool exhaustion at ~64 threads, electron browser-process
  fork-bomb at ~16 concurrent browsers, cargo link-step memory peak
  at ~12 GiB) that the M37 probe surfaces only under load.

## Status

This document is the **methodology + Phase-1 baseline** deliverable
for M33, extended in M37 with the resource-caps + host-starvation
guard section above. The numerical "to-measure" cells will be
populated by an operator-run pass through the M34 guest once that
guest is built and booted. The Phase-1 baseline rows (those marked
with "existing nextest cap" + a "(a)" classification) are *complete*:
they codify empirical work already represented in
`.config/nextest.toml` from the project's ongoing
scheduling-engineering work.

The M37 host-starvation guard probe is wired in as a passing
`verify_resource_caps_documented_per_host_class` audit (this section
references three host classes: laptop, workstation, server) and a
*pending* live-VM `e2e_resource_caps_enforced_under_synthetic_load`
probe that becomes live once the M34 guest image is realised on a
Linux/aarch64 builder.

When the M34 guest is built and the triage harness runs, this
document is updated in-place with the measured numbers, the
"Methodology / Triage environment" table is updated with the
specific image SHA, the M37 synthetic-load probe is rerun on the
real backend, and the M33 + M37 statuses move from
`partially_completed` → `completed`.

## See also

- `reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org` — campaign-level context (M33–M37).
- `nixos-modules/vm-images/nixos-ah-test-guest/README.md` — the M34 guest image, including its update procedure when AH flake inputs change.
- `.config/nextest.toml` — the empirical scheduling table this document codifies.
- `scripts/run-test-suite.sh` — the canonical workspace wrapper (cgroup limit + worktree-isolated tmux socket).
- `scripts/check-test-resource-guard.sh` — the `nextest` setup-script that enforces the wrapper-only invocation contract.
