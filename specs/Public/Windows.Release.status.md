# Windows Release Status

## Overview

- Goal: deliver a Windows build of Agent Harbor (CLI, AgentFS via WinFSP, Electron app).
- Methodology: mirror the status file structure used elsewhere in `specs/Public/`, emphasizing concrete deliverables, automated verification, and companion manual testing utilities so engineers can iteratively validate Windows behavior.

### Outstanding Windows Tasks

- [x] W1. Windows development environment bootstrap
- [x] W2. Native build toolchain
- [ ] W3. Windows packaging (CLI, AgentFS, Electron)
- [ ] W4. End-to-end validation (automated + manual)

## W1. Windows development environment bootstrap

**Status:** Done — DIY project-local toolchain is the selected approach.

The DIY toolchain (`scripts/windows-devenv/`) installs pinned versions of
Rust, Node, Python, LLVM/Clang, and supporting tools from GitHub releases.
Versions are pinned in `scripts/windows-devenv/toolchain-versions.env`.
Two shell entrypoints are provided (PowerShell `scripts/env.ps1` and Git Bash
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
- [x] CLI and AgentFS WinFSP host binaries build natively

## W3. Windows packaging (CLI, AgentFS, Electron)

**Status:** In progress — electron-builder config done, code signing partially wired.

**Deliverables:**

- [x] `electron-builder.yml` Windows section with NSIS and MSI targets
- [x] CLI binary (`ah.exe`) and AgentFS WinFSP host bundled as extra resources
- [ ] Local dev signing via `just user-setup` + `WIN_CSC_LINK`
- [ ] Production signing via Azure Key Vault + `customSign.js`
- [ ] `scripts/sign-windows-local.sh` for local signing pipeline
- [ ] CI workflow `build-windows` job in `.github/workflows/release.yml`
- [ ] Auto-update configuration for Windows

**Verification:**

- [ ] `just sign-windows-local` builds and signs installer locally
- [ ] `just verify-windows-signing` confirms valid Authenticode signature
- [ ] CI produces signed Windows artifacts on tag push

## W4. End-to-end validation (automated + manual)

**Status:** Partially done — Rust tests pass, Electron e2e not yet ported.

**Deliverables:**

- [x] Rust test suite passes on Windows (`just test-rust`)
- [ ] Port TUI snapshot tests to Windows
- [ ] Port recorder integration tests to Windows
- [ ] Electron e2e tests on Windows
- [ ] Manual smoke checklist for Windows release

**Verification:**

- [x] `just test-rust` — 5130 tests pass, 55 skipped (platform-gated)
- [ ] Windows CI matrix covering CLI/unit/integration suites
