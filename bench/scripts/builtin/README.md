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

| Axis               | Values                                                                                                                                                                                                                                                                                                    |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--sandbox`        | `no` (vanilla worktree) · `yes` (AH sandbox)                                                                                                                                                                                                                                                              |
| `--fs`             | `disable` (sandbox, no FS overlay) · `agentharborfs-winfsp` (CoW overlay via the WinFsp kernel mount — **the Windows transport that ships**; spelled `agentharborfs` / FUSE on Linux/macOS) · `agentharborfs-interpose` (Detours shim + FD forwarding — a **measurement instrument**, not a product path) |
| `--snapshot-modes` | `none` (no per-phase `ah agent fs snapshot`) · `taken` (snapshot after each phase)                                                                                                                                                                                                                        |

The full matrix runs each cell of `{sandbox} × {fs} × {snapshot-modes}` —
with `snapshot-modes=taken` skipped for any cell that can't snapshot
(vanilla, in-place, or sandbox-with-FS-disabled).

## Scripts

| File                     | Recipe                      | Phases                                                                                                                                              |
| ------------------------ | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bench-nim-bootstrap.sh` | `just bench-nim`            | csources-clone → csources-build → koch-compile → koch-boot → koch-tools                                                                             |
| `bench-llvm-subset.sh`   | `just bench-llvm-subset`    | cmake-configure → build-llvm-support → build-llc → build-clang-driver                                                                               |
| `bench-chromium.sh`      | `just bench-chromium`       | depot-tools-bootstrap → fetch → runhooks → gn-gen → build (single target, `base_unittests` by default)                                              |
| `bench-chromium.sh`      | `just bench-chromium-multi` | depot-tools-bootstrap → fetch → runhooks → gn-gen → build-chrome → build-content_shell → build-mini_installer → build-chromedriver (ensemble build) |
| `lib-ah-snapshot.sh`     | (sourced)                   | `ah_phase_begin` / `ah_phase_end` / `ah_snapshot`                                                                                                   |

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
  sandbox where there's no AgentHarborFS mount).

`ah_phase_end` calls `ah_snapshot` automatically, so the per-phase
snapshot is implicit in the phase structure of each script.

## Required tooling

All three benchmarks need `bash`, `git`, and `python3`. Additionally:

- `bench-nim`: `gcc` (the Nim csources hardcode it). On Windows DIY:
  `DIY_MINGW_GCC_VERSION` in `scripts/windows-devenv/toolchain-versions.env`.
- `bench-llvm-subset`: `cmake`, `ninja`, and a C/C++ compiler (clang-cl
  preferred on Windows so we get MSVC ABI, gcc/clang on Unix). On
  Windows DIY: `DIY_NINJA_VERSION`.

## Sandbox-isolation check

The bench harness (`bench/ah_bench.py`'s `run_sandboxed_script`) already runs
a post-cell `git status --porcelain --ignored` integrity check (the
`workspace_dirty` field in the report) for every non-`disable` configuration
when invoked through `just bench-chromium-multi` or `just bench-ah-run`. A
provider that silently passes writes through to the host source tree shows
up immediately in that field.

If you bypass the harness and invoke `ah agent sandbox` directly against a
project repo — e.g. `cd <project> && ah agent sandbox --fs-snapshots agentharborfs-winfsp -- bash bench-<x>.sh` —
no Python wrapper is in the loop, so the integrity check does NOT fire. Use
`bench/scripts/check-workspace-isolation.sh` to wrap the call:

```bash
./bench/scripts/check-workspace-isolation.sh both <workspace> -- \
  ah agent sandbox --fs-snapshots agentharborfs-winfsp -- bash bench-x.sh
```

The wrapper records `git status` before the sandbox starts, runs the
command, and re-runs `git status` after the sandbox exits — exit-nonzero +
unified diff if any path was created, modified, or hidden compared to the
baseline. Verified against the WinFSP-passthrough regression: catches a
single `touch leaked.txt` inside the sandbox in 2 seconds.

- `bench-chromium` / `bench-chromium-multi`: needs Visual Studio Build
  Tools (Windows SDK + C++ tools), plus 100+ GB of free disk. The
  Windows DIY env pins depot_tools via `DIY_DEPOT_TOOLS_COMMIT`. The
  script fails fast with a clear error message for each missing piece
  below, so the user doesn't burn fetch / runhooks wall-clock chasing
  a deferred failure.

  **Windows precondition checklist** (the script verifies each):
  1. **Long-path policy.** Chromium's runhooks step bootstraps gsutil
     by extracting a zip whose test-data tree contains paths > 260
     chars. Without long-path support, `zipfile.extractall` fails
     mid-extract:

     ```powershell
     # Run once from an elevated PowerShell. New processes pick it up
     # immediately — no reboot required.
     Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem' `
       -Name LongPathsEnabled -Value 1 -Type DWord
     ```

  2. **Visual Studio 2022 install** (BuildTools, Community, Professional,
     Enterprise, Preview, or Insiders edition). `chromium\src\build\
vs_toolchain.py`'s VS-2022 path table only looks under
     `%ProgramFiles%\Microsoft Visual Studio\2022\<edition>`; on hosts
     where VS is installed under `%ProgramFiles(x86)%\...` (legacy
     installer media, some winget templates) the script auto-detects
     and exports `vs2022_install` so gn-gen can pick it up.

  3. **Windows SDK 'Debugging Tools for Windows'** feature (dbghelp.dll
     under `<Windows Kits>\10\Debuggers\x64\`). Chromium's gn-gen calls
     `vs_toolchain.py copy_dlls`, which fails with "dbghelp.dll not
     found" if this optional SDK feature wasn't ticked at install time.
     Enable from an elevated shell:

     ```powershell
     # Use the previously-downloaded SDK installer, or rerun via VS Installer.
     & 'C:\ProgramData\Package Cache\{c0b93b80-d0a4-47fc-a4d1-21a4008a63ca}\winsdksetup.exe' `
       /features OptionId.WindowsDesktopDebuggers /quiet /norestart
     ```

     Or via the VS Installer → Modify → Individual Components →
     "Debugging Tools for Windows".

  4. **Git on PATH** (Git Bash's mingw64 git is fine). The script
     overwrites depot_tools' bootstrap-generated `git.bat` after the
     first run, sidestepping a depot_tools/scoop interaction where
     `bootstrap.py`'s `_traverse_to_git_root` produces a stub pointing
     at the non-existent `scoop\apps\git\cmd\git.exe`. Auto-update is
     also disabled (`DEPOT_TOOLS_UPDATE=0`) so the bad stub isn't
     regenerated on every depot_tools call.

## Cost

Approximate wall-clock for a single cold cell on modern hardware:

| Benchmark              | Cold per cell |
| ---------------------- | ------------- |
| `bench-nim`            | 5–15 minutes  |
| `bench-llvm-subset`    | 10–30 minutes |
| `bench-chromium`       | 30–90 minutes |
| `bench-chromium-multi` | 2–5 hours     |

The full matrix multiplies by 6 (3 configs × 2 snapshot modes minus the
unsnapshottable cells). `bench-builtin` runs the three lighter recipes
back-to-back; `bench-chromium-multi` is excluded from the bundle because
of its cost — invoke it explicitly when measuring full-tree behavior.

## Tunables

`bench-chromium.sh` honors:

- `AH_BENCH_CHROMIUM_TARGET=<target>` — single ninja target (legacy path).
  Default: `base_unittests`.
- `AH_BENCH_CHROMIUM_TARGETS=<a,b,c>` — comma-separated ensemble. Each
  target gets its own `build-<target>` phase so the harness can attribute
  incremental build cost. Wins over `AH_BENCH_CHROMIUM_TARGET` when both
  are set. Used by `bench-chromium-multi`.
- `AH_BENCH_CHROMIUM_OUT_ARGS` — gn args. Default:
  `is_debug=false symbol_level=1 use_remoteexec=false treat_warnings_as_errors=false`.
- `AH_BENCH_NPROC` — pin autoninja's `-j`. Default: ninja's autodetect.
