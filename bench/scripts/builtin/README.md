<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Built-in compilation benchmarks

<!-- cspell:words csources runhooks unsnapshottable -->

Three benchmarks for measuring Agent Harbor's overhead on a long-running
compilation workload (rather than the agent-driven scenarios under
`bench/scenarios/`). They are driven by `python3 bench/ah_bench.py
--run-script` over a 3-way matrix:

| Axis               | Values                                                                                               |
| ------------------ | ---------------------------------------------------------------------------------------------------- |
| `--sandbox`        | `no` (vanilla worktree) · `yes` (AH sandbox)                                                         |
| `--fs`             | `disable` (sandbox, no FS overlay) · `agentfs` (CoW overlay; WinFSP on Windows, FUSE on Linux/macOS) |
| `--snapshot-modes` | `none` (no per-phase `ah agent fs snapshot`) · `taken` (snapshot after each phase)                   |

The full matrix runs each cell of `{sandbox} × {fs} × {snapshot-modes}` —
with `snapshot-modes=taken` skipped for any cell that can't snapshot
(vanilla, in-place, or sandbox-with-FS-disabled).

## Scripts

| File                     | Recipe                   | Phases                                                                  |
| ------------------------ | ------------------------ | ----------------------------------------------------------------------- |
| `bench-nim-bootstrap.sh` | `just bench-nim`         | csources-clone → csources-build → koch-compile → koch-boot → koch-tools |
| `bench-llvm-subset.sh`   | `just bench-llvm-subset` | cmake-configure → build-llvm-support → build-llc → build-clang-driver   |
| `bench-chromium.sh`      | `just bench-chromium`    | depot-tools-bootstrap → fetch → runhooks → gn-gen → build               |
| `lib-ah-snapshot.sh`     | (sourced)                | `ah_phase_begin` / `ah_phase_end` / `ah_snapshot`                       |

Each script emits `AH_BENCH_PHASE_START=<name>` and
`AH_BENCH_PHASE_END=<name> elapsed=<seconds>` markers on stdout; the
harness's `analyze.extract_phases_from_log` already understands these
and surfaces them in `bench-results-detailed.json` under each cell's
`phases:` map.

## Snapshot behavior

`lib-ah-snapshot.sh` defines `ah_snapshot <label>` which:

- is a no-op unless `AH_BENCH_TAKE_SNAPSHOTS=1` (set automatically by
  the harness for the `taken` mode);
- calls `ah agent fs snapshot --label <label>` when enabled;
- swallows snapshot errors so a benchmark run never aborts just
  because the snapshot couldn't be created (e.g. running outside a
  sandbox where there's no AgentFS mount).

`ah_phase_end` calls `ah_snapshot` automatically, so the per-phase
snapshot is implicit in the phase structure of each script.

## Required tooling

All three benchmarks need `bash`, `git`, and `python3`. Additionally:

- `bench-nim`: `gcc` (the Nim csources hardcode it). On Windows DIY:
  `DIY_MINGW_GCC_VERSION` in `scripts/windows-devenv/toolchain-versions.env`.
- `bench-llvm-subset`: `cmake`, `ninja`, and a C/C++ compiler (clang-cl
  preferred on Windows so we get MSVC ABI, gcc/clang on Unix). On
  Windows DIY: `DIY_NINJA_VERSION`.
- `bench-chromium`: a full Visual Studio Build Tools install (the
  Windows SDK and the C++ tools), plus 100+ GB of free disk. The
  Windows DIY env installs `depot_tools` via `DIY_DEPOT_TOOLS_COMMIT`.

## Cost

Approximate wall-clock for a single cold cell on modern hardware:

| Benchmark           | Cold per cell |
| ------------------- | ------------- |
| `bench-nim`         | 5–15 minutes  |
| `bench-llvm-subset` | 10–30 minutes |
| `bench-chromium`    | 30–90 minutes |

The full matrix multiplies by 6 (3 configs × 2 snapshot modes minus the
unsnapshottable cells). `bench-builtin` runs all three back-to-back.
