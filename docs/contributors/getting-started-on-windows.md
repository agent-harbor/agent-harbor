# Getting Started on Windows (Spack + Pixi + Winget)

This guide documents Windows (ARM64) setups that can build the repo without Nix. We provide four
paths:

- Spack (preferred when buildcache is available)
- Pixi (fast, pinned toolchain, but Windows/direnv caveats)
- Winget (fallback when you cannot use Spack/Pixi)
- DIY GitHub-release toolchain (project-local Rust/Node)

Shared version pins live in `scripts/windows-devenv/toolchain-versions.env`.
This file is consumed by DIY and winget scripts directly, and Pixi pins are mirrored to the
`PIXI_*` values in the same file.

## Bootstrap selector (recommended entrypoint)

Use `scripts/bootstrap-windows-devenv.sh` (or `scripts/bootstrap-windows-devenv.ps1`) and pick
the environment strategy explicitly:

```bash
# Git Bash
./scripts/bootstrap-windows-devenv.sh --devenv diy
./scripts/bootstrap-windows-devenv.sh --devenv pixi
./scripts/bootstrap-windows-devenv.sh --devenv spack
./scripts/bootstrap-windows-devenv.sh --devenv winget
```

```powershell
# PowerShell (invokes Git Bash bootstrap under the hood)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\bootstrap-windows-devenv.ps1 -Devenv diy
```

`diy` is the default when `--devenv` / `-Devenv` is omitted.

## Auto-load project env in Git Bash (`ah-env`)

The bootstrap script installs an opt-in autoenv hook in `~/.bashrc`. It does nothing until you
approve directories.

Approve this repo:

```bash
ah-env allow /c/Users/<you>/blocksense/agent-harbor
```

After approval, entering that directory auto-sources `scripts/windows-devenv/env.sh`.

Commands:

- `ah-env allow [path]` approve a directory root (defaults to current directory)
- `ah-env deny [path]` remove approval (defaults to current directory)
- `ah-env reload` force re-evaluate and re-source for current directory
- `ah-env list` show approved directory roots

## Current limitations and blockers by approach

- DIY (default): works today for pinned side-by-side Rust/Node/Python/LLVM, plus pinned
  Neovim and Windows Terminal. Remaining blocker: no straightforward native pinned-release path
  for `tmux`, `zellij`, and `kitty` on Windows ARM64.
- Pixi: lockfile and version pinning work, but on Windows ARM64 `clang`/`lld` are missing from
  conda-forge; external MSYS2 `clangarm64` is currently required.
- Spack: reproducible with `spack.lock`, but Windows ARM64 currently depends on a prepared
  buildcache mirror; source-only bootstrap is not yet reliable for the full stack.
- Winget: useful fallback for quick bootstrap, but it does not provide strong pinning and
  side-by-side version guarantees required for long-term reproducibility.

## Summary of what you will install

- Visual Studio Build Tools 2022 with **ARM64** C++ toolchain
- Windows 11 SDK 10.0.26100
- Python 3.12 (ARM64) for Spack
- Python 3.12.10 (DIY, uv-managed runtime)
- Rust 1.92.0 (Spack-managed, via buildcache)
- Node.js 24.13.0 (Spack-managed, via buildcache)
- cargo-nextest 0.9.124 via cargo
- Spack environment from `spack/spack.yaml`
- Pixi environment from `pixi.toml` (optional)
  - Pixi does not currently provide `just` or `cargo-nextest` on Windows ARM64.

## 0) Prerequisites

- Windows on ARM64
- Administrator privileges (to install/modify Visual Studio Build Tools)
- `winget` available in PowerShell
- Git for Windows (for Git Bash)

## 1) Install Visual Studio Build Tools 2022 (ARM64 toolchain)

1. Install Build Tools 2022:

```powershell
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget
```

2. Open **Visual Studio Installer** and click **Modify** on “Build Tools 2022”.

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

## 2) Install Python 3.12 (ARM64)

Spack’s `clingo` bootstrap fails on Python 3.13 on ARM64. Use Python 3.12.

```powershell
winget install --id Python.Python.3.12 -e --source winget
```

Confirm:

```powershell
py -0p
```

You should see a `Python312-arm64` entry.

## 3) Install Rust 1.92.0 (ARM64)

If you are using the Spack buildcache, **do not** install Rust via rustup.
Rust will be provided by Spack.

```powershell
rustup toolchain install 1.92.0
rustup default 1.92.0
```

Verify:

```powershell
$env:USERPROFILE\.cargo\bin\rustc.exe --version
```

## 4) Install Node.js 24.13.0 (ARM64 ZIP)

If you are using the Spack buildcache, **do not** install Node.js manually.
Node.js will be provided by Spack.

We use the official ZIP because winget does not provide 24.13.0.

```powershell
$url = "https://nodejs.org/dist/v24.13.0/node-v24.13.0-win-arm64.zip"
$zip = "$env:TEMP\node-v24.13.0-win-arm64.zip"
Invoke-WebRequest -Uri $url -OutFile $zip

$dest = "C:\Tools\node-v24.13.0"
New-Item -ItemType Directory -Path $dest -Force | Out-Null
Expand-Archive -Path $zip -DestinationPath $dest -Force
```

Node binary lives at:

```
C:\Tools\node-v24.13.0\node-v24.13.0-win-arm64\node.exe
```

## 5) Install cargo-nextest 0.9.124

cargo-nextest must be installed with `--locked`. On Windows ARM64, the `ring` crate in nextest requires a proper MSVC + Windows SDK environment, so we set include/lib paths explicitly.

```powershell
cmd /V:ON /c ^
"set VCROOT=C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207&& ^
 set WINSDK=C:\Program Files (x86)\Windows Kits\10&& ^
 set PATH=C:\Program Files\LLVM\bin;!VCROOT!\bin\Hostarm64\arm64;!PATH!&& ^
 set INCLUDE=!VCROOT!\include;!WINSDK!\include\10.0.26100.0\ucrt;!WINSDK!\include\10.0.26100.0\um;!WINSDK!\include\10.0.26100.0\shared;!WINSDK!\include\10.0.26100.0\winrt;!WINSDK!\include\10.0.26100.0\cppwinrt&& ^
 set LIB=!VCROOT!\lib\arm64;!WINSDK!\lib\10.0.26100.0\ucrt\arm64;!WINSDK!\lib\10.0.26100.0\um\arm64&& ^
 set CC=clang&& set CXX=clang++&& ^
 cargo install --locked cargo-nextest --version 0.9.124"
```

Verify:

```powershell
$env:USERPROFILE\.cargo\bin\cargo-nextest.exe --version
```

## 6) Install clingo for Spack (Python 3.12)

Spack requires `clingo` in its Python environment. Use Python 3.12 (ARM64) and run the Spack entrypoint with it:

```powershell
$py = "C:\Users\zahary\AppData\Local\Programs\Python\Python312-arm64\python.exe"
& $py "C:\spack\bin\spack" python -m pip install clingo
```

## 7) Spack environment setup

Use the repo’s Spack env:

```powershell
$py = "C:\Users\zahary\AppData\Local\Programs\Python\Python312-arm64\python.exe"
& $py C:\spack\bin\spack -e spack env activate -d spack
& $py C:\spack\bin\spack -e spack concretize -f
& $py C:\spack\bin\spack -e spack install
```

This generates `spack/spack.lock` and uses externals for Rust and Node.

### Local Spack repo overrides

We ship a local Spack repository to add newer versions needed by this repo:

- `spack/repo/spack_repo/agent_harbor/packages/node_js/package.py` (adds 24.13.0)
- `spack/repo/spack_repo/agent_harbor/packages/just/package.py` (adds 1.46.0)

## AgentFS WinFSP control path (Windows)

Windows AgentFS control-plane flows now use the WinFSP control file:

- `<mount-drive>:\.agentfs\control`

When testing provider-core behavior on Windows, set `AGENTFS_CONTROL_PATH` explicitly if the
current directory is not inside the AgentFS mount:

```powershell
$env:AGENTFS_CONTROL_PATH = "X:\.agentfs\control"
.\scripts\env.ps1 -Command "cargo test -p ah-fs-snapshots provider_core_behavior_agentfs_windows --no-default-features --features agentfs,git -- --nocapture"
```

If `AGENTFS_CONTROL_PATH` is unset, the test probes `<cwd>\.agentfs\control` and skips with a
clear message when no control file is present.

The environment includes this repo via `spack/spack.yaml`:

```
spack:
  repos:
  - ./repo/spack_repo/agent_harbor
```

### Binary cache (required on Windows ARM64)

Spack cannot build several dependencies on Windows ARM64 from source (Rust bootstrap and
autotools-based deps pulled by Node.js). To stay Spack-managed without externals, you must
consume a buildcache of prebuilt binaries.

#### Cache consumer setup

1. Add the mirror and install keys:

```powershell
$py = "C:\Users\zahary\AppData\Local\Programs\Python\Python312-arm64\python.exe"
& $py C:\spack\bin\spack mirror add ah-cache <mirror-url-or-path>
& $py C:\spack\bin\spack buildcache keys --install
```

2. Install from the cache:

```powershell
& $py C:\spack\bin\spack -e spack install
```

#### Cache producer setup

Use a Windows ARM64 builder with the same Spack repo:

```powershell
$py = "C:\Users\zahary\AppData\Local\Programs\Python\Python312-arm64\python.exe"
& $py C:\spack\bin\spack mirror add ah-cache <mirror-url-or-path>
& $py C:\spack\bin\spack -e spack install
& $py C:\spack\bin\spack buildcache create --signed --only=package --specs-file spack\spack.lock
& $py C:\spack\bin\spack buildcache push -f ah-cache
& $py C:\spack\bin\spack buildcache keys --export
```

## 7b) Pixi environment setup (optional, in parallel with Spack)

Pixi is tracked in `pixi.toml` with a pinned `pixi.lock`.

### Install Pixi (ARM64)

Use the ARM64 Pixi binary. The x64 build reports `Platform: win-64` and cannot resolve `win-arm64`
packages. Download the ARM64 release ZIP and extract it:

```powershell
$pixiZip = "$env:TEMP\pixi-aarch64-pc-windows-msvc.zip"
Invoke-WebRequest -Uri "https://github.com/prefix-dev/pixi/releases/latest/download/pixi-aarch64-pc-windows-msvc.zip" -OutFile $pixiZip

$pixiDest = "C:\Tools\pixi-aarch64"
New-Item -ItemType Directory -Force -Path $pixiDest | Out-Null
Expand-Archive -Path $pixiZip -DestinationPath $pixiDest -Force

& "$pixiDest\pixi.exe" info
```

You should see `Platform: win-arm64` in the output.

### Install the Pixi environment

```powershell
& "C:\Tools\pixi-aarch64\pixi.exe" install --manifest-path pixi.toml
```

### Verify Pixi tools

```powershell
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-rust
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-node
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-ninja
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-openssl
```

### Install Clang on Windows ARM64 (MSYS2)

On Windows ARM64, conda-forge does not provide `clang`/`lld` packages, so Rust crates
that compile C/C++ (for example `ring`) need an external toolchain. MSYS2 provides an
ARM64 Clang toolchain under the `clangarm64` environment.

1. Install MSYS2 and open the `clangarm64.exe` shell.
2. Update package indexes:

```bash
pacman -Suy
```

3. Install the ARM64 Clang toolchain:

```bash
pacman -S mingw-w64-clang-aarch64-clang
```

4. Ensure `/clangarm64/bin` is on `PATH` in your shell before running `cargo build`.

### Install `just` and `cargo-nextest`

`just` is installed via cargo into `.pixi/bin/bin`. `cargo-nextest` is installed from a pinned
binary download (to avoid build-time LLVM/clang requirements on Windows ARM64).

```powershell
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml install-just
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml install-nextest
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml just-version
& "C:\Tools\pixi-aarch64\pixi.exe" run --manifest-path pixi.toml verify-nextest
```

To build with an external Clang toolchain:

```powershell
pixi run build-rust
```

### Run Rust tests (Pixi path)

Windows uses `./scripts/pixi-env.ps1` as the `just` shell to ensure the Pixi environment and
`.pixi/bin/bin` are on `PATH`.

### Pixi limitations on Windows ARM64

- `clang`/`lld` are not available from conda-forge on `win-arm64`. Use MSYS2 `clangarm64` instead.
- `pixi shell-hook` on Windows emits `PATH` in Windows format, which breaks Git Bash/direnv unless
  you post-process PATH in `.envrc` or avoid direnv entirely.

## 7c) Winget fallback (no pinning, no side-by-side)

Use this only if Spack/Pixi are not viable. Winget does not provide reliable version pinning or
side-by-side installs.

Run the helper:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\bootstrap-windows-winget.ps1
```

This installs Build Tools, Ninja, Node.js, Rust (via rustup), plus `just` and `cargo-nextest`
from pinned sources in `scripts/windows-devenv/toolchain-versions.env`.

## 7d) DIY project-local toolchain (GitHub releases)

This option keeps Rust and Node pinned and isolated under the repo while avoiding Spack/Pixi.
It uses one shared sync component plus shell-specific environment entrypoints.
Versions come from `scripts/windows-devenv/toolchain-versions.env`.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\bootstrap-windows-diy.ps1
```

PowerShell usage:

```powershell
# Source into current shell
. .\scripts\env.ps1

# Execute one command with the DIY environment
.\scripts\env.ps1 cargo build

# Force refresh downloads
.\scripts\env.ps1 --sync cargo --version

# Verify Python runtime
.\scripts\env.ps1 python --version

# Run garbage collection (keeps current + recent rollback versions)
.\scripts\env.ps1 --gc cargo --version
```

Git Bash usage:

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

Notes:

- `cargo-nextest` and `just` are intentionally not installed by default in this path.
- DIY installs pinned `prek` from GitHub releases and puts it on `PATH` for hook workflows.
- DIY installs pinned Neovim (`nvim`) and Windows Terminal (`wt`) from official GitHub releases.
- Native pinned-release downloads are currently wired for tools with Windows assets available:
  Rust, Node, Python (uv-managed runtime), LLVM/Clang, prek, Neovim, Windows Terminal.
- Tools without suitable native Windows release assets remain external blockers for full mux
  parity (`tmux`, `zellij`, `kitty`).
- Windows hook config lives at `scripts/windows-devenv/pre-commit-config.yaml`.
  It mirrors the Nix hook intent with local/system hooks and is used by Windows `just` targets.
- DIY installs a pinned LLVM/Clang toolchain from upstream releases and prepends it to `PATH`
  (`CC`/`CXX` default to `clang-cl`).
- Default install root is shared across worktrees:
  `%LOCALAPPDATA%\agent-harbor\windows-diy`.
- To use a non-default install root in PowerShell, set `WINDOWS_DIY_INSTALL_ROOT` before sourcing:
  `$env:WINDOWS_DIY_INSTALL_ROOT = 'D:\toolchains\agent-harbor-diy'`.
- First source auto-installs Rust/Node/Python if missing.
- After version bumps in `scripts/windows-devenv/toolchain-versions.env`, next source auto-installs new versions.
- Cleanup is usage-aware: `scripts/windows-devenv/windows-diy-gc.ps1` keeps pinned versions and recently used
  rollback candidates (defaults: keep 2 recent, prune versions unused for 14 days).
- Use uv for project packages/venv:
  `uv venv .venv --python 3.12.10`
  `uv pip install -r requirements.txt`
- On Windows ARM64, uv may fall back to `windows-x86_64-none` Python if native ARM64 runtime
  is unavailable for the pinned version.

## 8) Direnv on Windows (Git Bash)

Direnv is designed around bash-style shells and loads `.envrc` in a bash sub-shell. On Windows,
PowerShell hooks are reported as unreliable, so use Git Bash for the minimal, stable setup.

### Install direnv (binary)

1. Download the Windows binary from the direnv releases page and rename it to `direnv.exe`.
2. Place it in a directory on your `PATH` (e.g., `C:\tools\direnv`).

The direnv install docs describe using release binaries and putting the executable on `PATH`.

### Hook direnv into Git Bash

Add this to the end of your `~/.bashrc`:

```bash
eval "$(direnv hook bash)"
```

This is the official bash hook and is required for direnv to activate on each prompt.

### Use in this repo

From Git Bash in the repo root:

```bash
direnv allow
```

On Windows, `.envrc` uses Pixi instead of Nix and prepends the Pixi environment to `PATH`.
If you haven’t run Pixi yet, run:

```bash
pixi install --manifest-path pixi.toml
```

## 8a) Generate hook config with WSL Nix only

If native Windows is used for builds but you still want Nix-generated hook configuration,
use the lightweight hooks shell from WSL:

```bash
wsl bash -lc "cd /mnt/c/Users/<you>/blocksense/agent-harbor && nix develop .#hooks --accept-flake-config"
```

This shell is intentionally minimal and exists for hook setup only. It avoids loading the full
project dev shell and its heavier platform-specific dependencies.

## 8) Verify tool versions

```powershell
C:\Users\zahary\.cargo\bin\rustc.exe --version
C:\Tools\node-v24.13.0\node-v24.13.0-win-arm64\node.exe --version
C:\Users\zahary\.cargo\bin\cargo-nextest.exe --version
```

Expected:

- Rust: 1.92.0
- Node: 24.13.0
- cargo-nextest: 0.9.124

## 9) Run Rust tests

```powershell
just test-rust
```

## Troubleshooting

### Spack fails to concretize (clingo bootstrap error)

Ensure:

- Python 3.12 is installed (ARM64).
- You are invoking Spack through Python 3.12 directly.
- `clingo` is installed in Spack’s Python:

### Pixi PATH breaks Git Bash

If `ls` disappears or `PATH` flips to `C:\...;` after `direnv allow`, this is due to Windows
`direnv.exe` and/or `pixi shell-hook` emitting Windows-style PATH values. Use `pixi shell` or
`pixi run` directly, or post-process PATH in `.envrc`.

```powershell
& C:\Users\zahary\AppData\Local\Programs\Python\Python312-arm64\python.exe C:\spack\bin\spack python -m pip install clingo
```

### cargo-nextest install fails on ring (missing vcruntime.h)

You are missing VC include paths for ARM64. Re-run the install command in step 5 exactly to set `INCLUDE` and `LIB`.

### `VsDevCmd.bat` doesn’t find `cl`

The VC tools are not installed (or ARM64 is missing). Re-check Visual Studio Installer and ensure the ARM64 components are selected.
