# Getting Started on Windows

This guide documents the Windows development environment for Agent Harbor.
The project uses a **DIY project-local toolchain** that installs pinned
versions of Rust, Node, Python, LLVM/Clang, and supporting tools from
GitHub releases. Versions are pinned in
`scripts/windows-devenv/toolchain-versions.env`.

## Prerequisites

- Windows on ARM64
- Administrator privileges (to install/modify Visual Studio Build Tools)
- `winget` available in PowerShell
- Git for Windows (for Git Bash)

## 1) Install Visual Studio Build Tools 2022 (ARM64 toolchain)

1. Install Build Tools 2022:

```powershell
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget
```

2. Open **Visual Studio Installer** and click **Modify** on "Build Tools 2022".

3. Select **Desktop development with C++**.

4. In **Individual components**, make sure these are checked:

- **MSVC v143 – VS 2022 C++ ARM64 build tools**
- **MSVC v143 – VS 2022 C++ ARM64EC build tools**
- **MSVC v143 – VS 2022 C++ x64/x86 build tools** (needed by some tools)
- **Windows 11 SDK (10.0.26100)**

5. Apply changes and let the installer finish.

### Verify ARM64 toolchain is present

```powershell
Test-Path "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\*\bin\Hostarm64\arm64\cl.exe"
Test-Path "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\*\lib\arm64\msvcrtd.lib"
```

Both should return `True`.

## 2) Bootstrap the DIY toolchain

The DIY toolchain keeps Rust, Node, Python, LLVM/Clang, and supporting
tools pinned and isolated under a shared install root. Two entrypoints
are provided — PowerShell for interactive use and Git Bash for shell
scripting.

### Quick start

```powershell
# PowerShell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\bootstrap-windows-devenv.ps1
```

```bash
# Git Bash
./scripts/bootstrap-windows-devenv.sh --devenv diy
```

### PowerShell usage

```powershell
# Source into current shell
. .\env.ps1

# Execute one command with the DIY environment
.\env.ps1 cargo build

# Force refresh downloads
.\env.ps1 --sync cargo --version

# Verify Python runtime
.\env.ps1 python --version

# Run garbage collection (keeps current + recent rollback versions)
.\env.ps1 --gc cargo --version
```

### Git Bash usage

```bash
# Source into current shell
source ./scripts/windows-devenv/env.sh

# Execute one command with the DIY environment
./scripts/windows-devenv/env.sh cargo build

# Force refresh downloads
./scripts/windows-devenv/env.sh --sync cargo --version

# Verify Python runtime
./scripts/windows-devenv/env.sh python --version

# Run garbage collection (keeps current + recent rollback versions)
./scripts/windows-devenv/env.sh --gc cargo --version
```

### Notes

- `cargo-nextest` and `just` are intentionally not installed by default in
  this path.
- DIY installs pinned `prek` from GitHub releases and puts it on `PATH` for
  hook workflows.
- DIY installs pinned Neovim (`nvim`) and Windows Terminal (`wt`) from
  official GitHub releases.
- Native pinned-release downloads are currently wired for tools with Windows
  assets available: Rust, Node, Python (uv-managed runtime), LLVM/Clang,
  prek, Neovim, Windows Terminal.
- Tools without suitable native Windows release assets remain external
  blockers for full mux parity (`tmux`, `zellij`, `kitty`).
- Windows hook config lives at
  `scripts/windows-devenv/pre-commit-config.yaml`. It mirrors the Nix hook
  intent with local/system hooks and is used by Windows `just` targets.
- DIY installs a pinned LLVM/Clang toolchain from upstream releases and
  prepends it to `PATH` (`CC`/`CXX` default to `clang-cl`).
- DIY installs the WinFsp driver (required for AgentHarborFS filesystem
  hosting). The MSI installation triggers a UAC elevation prompt.
- DIY installs the test-fixture services that the Nix dev-shell provides,
  so the same integration tests run on Windows:
  - `mailpit` (Email-Channel fixtures) and `ergo` (IRC-Channel fixtures)
  - `dendrite` / `generate-keys` / `generate-config` (Matrix-Channel
    fixtures, built from source with the pinned Go toolchain)
  - PostgreSQL server + client tools — `initdb`, `pg_ctl`, `psql`,
    `createdb` and friends are put on `PATH` from
    `$WINDOWS_DIY_INSTALL_ROOT\postgresql\<version>\pgsql\bin`. This is the
    official PostgreSQL community Windows x64 binary zip from EnterpriseDB
    (the headless counterpart of the interactive installer), pinned by
    `DIY_POSTGRESQL_VERSION` and verified by SHA256. It backs the
    multi-tenant development mode and the PostgreSQL cases in
    `crates/ah-local-db/tests/tenant_to_org_migration.rs`, which stand up
    their own ephemeral cluster. The major version is kept in lockstep with
    `pkgs.postgresql_16` in `nix/devshell.nix`; the pre-commit hook
    `verify-windows-toolchain-locks` fails if the two ever drift.
- DIY bundles the AI coding-agent CLIs that the Nix dev-shell provides via
  `aiCodingAgents` so the same e2e tests run on Windows:
  - `opencode` / `opencode-local` (sst/opencode)
  - `codex` (openai/codex) plus `codex-acp` (zed-industries/codex-acp)
  - `claude` / `claude-code` (anthropics/claude-code) plus
    `claude-code-acp` / `claude-agent-acp`
    (@zed-industries/claude-code-acp via npm)
  - `goose` / `goose-local` (block/goose; x86_64 build, runs under x64
    emulation on Windows-on-ARM)
    Each tool is pinned in
    `scripts/windows-devenv/toolchain-versions.env` and verified by SHA256
    on every download. Native-binary agents (`opencode`, `codex`,
    `codex-acp`, `claude`, `goose`) and their `-local`/`-code` aliases are
    installed as real `.exe` files under `$WINDOWS_DIY_INSTALL_ROOT\bin` so
    the test harness's `which::which(...)` lookups in
    `tests/e2e-tests/acp-client-runs-scenario` and
    `tests/e2e-tests/launcher-commands` resolve to a process the test can
    spawn as a direct child — never through `cmd.exe`. Only the
    `claude-code-acp` / `claude-agent-acp` wrappers stay as `.cmd` shims
    because they have to invoke `node.exe` with the package's
    `dist/index.js` path. Routing the native agents through `cmd.exe`
    used to leave orphan grandchildren holding the test's stdio pipe
    write ends when `child.kill()` ran during cleanup, which hung the
    tokio runtime shutdown on a blocking stderr read and showed up as
    "test has been running for over 60 seconds" budget timeouts in the
    matrix / real-agent / session-format / agent-resume suites.
- Default install root is shared across worktrees:
  `%LOCALAPPDATA%\agent-harbor\windows-diy`.
- To use a non-default install root in PowerShell, set
  `WINDOWS_DIY_INSTALL_ROOT` before sourcing:
  `$env:WINDOWS_DIY_INSTALL_ROOT = 'D:\toolchains\agent-harbor-diy'`.
- First source auto-installs Rust/Node/Python if missing.
- After version bumps in `scripts/windows-devenv/toolchain-versions.env`,
  next source auto-installs new versions.
- Cleanup is usage-aware:
  `scripts/windows-devenv/windows-diy-gc.ps1` keeps pinned versions and
  recently used rollback candidates (defaults: keep 2 recent, prune versions
  unused for 14 days).
- Use uv for project packages/venv:
  `uv venv .venv --python 3.12.10`
  `uv pip install -r requirements.txt`
- On Windows ARM64, uv may fall back to `windows-x86_64-none` Python if
  native ARM64 runtime is unavailable for the pinned version.

## 3) Auto-load project env in Git Bash (`ah-env`)

The bootstrap script installs an opt-in autoenv hook in `~/.bashrc`. It does
nothing until you approve directories.

Approve this repo:

```bash
ah-env allow /c/Users/<you>/blocksense/agent-harbor
```

After approval, entering that directory auto-sources
`scripts/windows-devenv/env.sh`.

Commands:

- `ah-env allow [path]` approve a directory root (defaults to current
  directory)
- `ah-env deny [path]` remove approval (defaults to current directory)
- `ah-env reload` force re-evaluate and re-source for current directory
- `ah-env list` show approved directory roots

## 4) Direnv on Windows (Git Bash)

Direnv is designed around bash-style shells and loads `.envrc` in a bash
sub-shell. On Windows, PowerShell hooks are reported as unreliable, so use
Git Bash for the minimal, stable setup.

### Install direnv (binary)

1. Download the Windows binary from the direnv releases page and rename it
   to `direnv.exe`.
2. Place it in a directory on your `PATH` (e.g., `C:\tools\direnv`).

### Hook direnv into Git Bash

Add this to the end of your `~/.bashrc`:

```bash
eval "$(direnv hook bash)"
```

### Use in this repo

From Git Bash in the repo root:

```bash
direnv allow
```

On Windows, `.envrc` sources `scripts/windows-devenv/env.sh` which loads
the DIY toolchain.

## 5) AgentHarborFS WinFSP control path

Windows AgentHarborFS control-plane flows use the WinFSP control file:

- `<mount-drive>:\.agentharborfs\control`

When testing provider-core behavior on Windows, set
`AGENTHARBORFS_CONTROL_PATH` explicitly if the current directory is not inside
the AgentHarborFS mount:

```powershell
$env:AGENTHARBORFS_CONTROL_PATH = "X:\.agentharborfs\control"
.\env.ps1 -Command "cargo test -p ah-fs-snapshots provider_core_behavior_agentharborfs_windows --no-default-features --features agentharborfs,git -- --nocapture"
```

If `AGENTHARBORFS_CONTROL_PATH` is unset, the test probes
`<cwd>\.agentharborfs\control` and skips with a clear message when no control
file is present.

## 6) Run Rust tests

```powershell
just test-rust
```

## 7) Code signing setup

Run `just user-setup` to generate a self-signed Authenticode certificate
for local development builds. This creates a PFX file and writes the
`WIN_CSC_LINK` and `WIN_CSC_KEY_PASSWORD` environment variables to
`~/.config/agent-harbor-dev/env`, which is loaded automatically by
`.envrc` / `ah-env`.

```bash
just user-setup
```

After setup, `direnv reload` or `ah-env reload` picks up the new values.
electron-builder reads `WIN_CSC_LINK` and `WIN_CSC_KEY_PASSWORD` natively
and signs all `.exe` and `.msi` output during the build.

For production signing with a CA-issued certificate via Azure Key Vault,
see `docs/contributors/how-to-set-up-production-code-signing.md`.

## Troubleshooting

### cargo-nextest install fails on ring (missing vcruntime.h)

You are missing VC include paths for ARM64. Make sure the DIY toolchain
is sourced (it sets `INCLUDE` and `LIB` automatically).

### `VsDevCmd.bat` doesn't find `cl`

The VC tools are not installed (or ARM64 is missing). Re-check Visual
Studio Installer and ensure the ARM64 components are selected.
