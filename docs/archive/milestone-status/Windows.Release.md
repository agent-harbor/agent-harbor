# Windows Release Status

## Overview

- Goal: deliver a Windows build of Agent Harbor (CLI, AgentHarborFS via WinFSP, Electron app).
- Methodology: mirror the status file structure used elsewhere in `specs/`, emphasizing concrete deliverables, automated verification, and companion manual testing utilities so engineers can iteratively validate Windows behavior.

### Outstanding Windows Tasks

- [x] W1. Windows development environment bootstrap
- [x] W2. Native build toolchain
- [x] W3. Windows packaging (CLI, AgentHarborFS, Electron)
- [ ] W4. End-to-end validation (automated + manual)

## W1. Windows development environment bootstrap

**Status:** Done — DIY project-local toolchain is the selected approach.

The DIY toolchain (`scripts/windows-devenv/`) installs pinned versions of
Rust, Node, Python, LLVM/Clang, and supporting tools from GitHub releases.
Versions are pinned in `scripts/windows-devenv/toolchain-versions.env`.
Two shell entrypoints are provided (PowerShell `env.ps1` and Git Bash
`scripts/windows-devenv/env.sh`). An autoenv hook (`ah-env`) is available
for Git Bash.

**Deliverables:**

- [x] DIY toolchain bootstrap scripts (`bootstrap-windows-devenv.sh`, `bootstrap-windows-diy.ps1`)
- [x] Shell environment entrypoints (`env.ps1`, `env.sh`)
- [x] Autoenv hook for Git Bash (`ah-env`)
- [x] `docs/contributors/getting-started-on-windows.md` guide
- [x] `just user-setup` creates a self-signed Authenticode certificate for local dev signing

**Verification:**

- [x] Smoke test: `cargo build --workspace` completes on Windows ARM64 after bootstrap
- [x] `just test-rust` passes (5130 tests, 55 platform-skipped)

## W2. Native build toolchain

**Status:** Done — resolved as native builds (no cross-compilation needed).

The project builds natively on Windows using MSVC + LLVM/Clang from the DIY
toolchain. Cross-compilation from Linux/macOS was evaluated and deemed
unnecessary since native Windows builds work and CI can use Windows runners.

**Deliverables:**

- [x] Native Rust compilation on Windows ARM64/x64 via MSVC + Clang
- [x] Electron packaging targets: `build-electron-windows-x64`, `build-electron-windows-nsis`, `build-electron-windows-msi`
      (2026-11-25: the NSIS installer and its `-nsis` recipes were dropped; the MSI
      is the only Windows installer, MSI1 (b), Zahary Karadjov)
- [x] CLI and AgentHarborFS WinFSP host binaries build natively

## W3. Windows packaging (CLI, AgentHarborFS, Electron)

**Status:** Done — the native CLI build, the NSIS + MSI installers, the
verification contract, and the tag-push CI release job all work.
`ah.exe`, `llm-api-proxy.exe`, `agentharborfs-winfsp-host.exe`, and
`ah_sandbox_interpose_shim.dll` build for `x86_64-pc-windows-msvc` via
`just build-cli-windows-x64`; `just build-electron-windows-nsis` produces
a 103 MB `Agent Harbor Setup <version>.exe` with the full CLI payload
bundled under `resources/cli/`.

**Deliverables:**

- [x] `electron-builder.yml` Windows section with NSIS and MSI targets
- [x] CLI extras declared in `extraResources`: `ah.exe`, `llm-api-proxy.exe`,
      `agentharborfs-winfsp-host.exe`, `ah_sandbox_interpose_shim.dll`
- [x] WinFsp dependency check (`build-resources/installer.nsh` referenced from
      `nsis.include`) — surfaces the official download URL when WinFsp is
      missing at install time
- [x] Local dev signing via `just user-setup` + `WIN_CSC_LINK`
      (already wired in electron-builder.yml; verified by
      `scripts/sign-windows-local.sh`)
- [x] Production signing via Azure Artifact Signing + `customSign.cjs`
      (applied in CI through a `--config.win.signtoolOptions.sign=...` CLI
      override — deliberately NOT hard-wired into electron-builder.yml,
      since that would disable native `WIN_CSC_LINK` local signing.
      `.cjs` because electron-app is an ESM package.)
- [x] `scripts/sign-windows-local.sh` for local signing pipeline
      (build → sign → verify, signs both installer and bundled extra
      resources, supports local self-signed and Azure modes)
- [x] Auto-update configuration for Windows
      (top-level `publish: { provider: github, ... }` block in
      electron-builder.yml — provider works cross-platform; NSIS/MSI
      auto-update use the same release assets)
- [x] Installer contract tests
      (`crates/ah-sandbox-windows-e2e-tests/tests/windows_packaging_contract_tests.rs`
      — 9 tests that lock in `electron-builder.yml`, `installer.nsh`,
      `customSign.cjs`, and Justfile contract; also validates the
      `win-unpacked/resources/cli/` payload when a real build exists)
- [x] CI workflow `build-windows` job in `.github/workflows/release.yml`
      (tag-push job: bootstraps the DIY env, builds NSIS + MSI installers,
      signs every binary inside electron-builder with Azure Artifact Signing
      when the secret is configured (post-build signing retired 2026-11-25, MSI4 (a)),
      uploads `electron-windows-x64`; wired into `publish` and
      `dry-run-summary`)
- [x] `ah.exe` actually compiles for `x86_64-pc-windows-msvc`
      (`ah-daemon`'s control-plane RPC was ported from `tokio::net::UnixStream`
      to the cross-platform `ah-ipc` crate — Unix domain sockets on unix,
      named pipes on Windows. `ah-fs-snapshots` was unblocked by a Windows
      `btrfs_stub` module parallel to the existing `zfs_stub`.
      `just build-cli-windows-x64` produces all four packaged artifacts.)

**Verification:**

- [x] `just sign-windows-local` builds and signs installer locally
- [x] `just verify-windows-signing` confirms valid Authenticode signature
- [x] `cargo test -p ah-sandbox-windows-e2e-tests --test windows_packaging_contract_tests`
      passes (9/9)
- [ ] CI produces signed Windows artifacts on tag push

## W4. End-to-end validation (automated + manual)

**Status:** Partially done — Rust tests pass, Electron e2e not yet ported.

**Deliverables:**

- [~] Rust test suite passes on Windows (`just test-rust`) — 8863/8879
  passing; the remaining 16 are live-agent integration tests
  (`acp-client-runs-scenario` / `launcher-commands-e2e`) under active
  repair (agent state-dir env-var handling on Windows).
- [ ] Port TUI snapshot tests to Windows
- [ ] Port recorder integration tests to Windows
- [ ] Electron e2e tests on Windows
- [ ] Manual smoke checklist for Windows release

**Verification:**

- [~] `just test-rust` — 8863/8879 tests pass, 55 platform-gated skips,
  16 live-agent tests still failing (tracked separately)
- [ ] Windows CI matrix covering CLI/unit/integration suites


---

Archived milestone status record. See the [Org successor](../../../milestones/2026-11-23-Version-0.7.0-Release.milestones.org) and the [migration inventory](README.md).
