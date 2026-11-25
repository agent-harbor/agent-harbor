<!-- cspell:words Maketext -->

# Getting Started on Windows

This guide documents the Windows development environment for Agent Harbor.
Every toolchain the project needs — Rust, Node, Python, LLVM/Clang,
PostgreSQL, the coding-agent CLIs and the rest — is a Reprobuild package
declared in `repro.nim` and realized into a content-addressed store shared
across every checkout on the machine. There is no install root to manage,
no script to source, and no second bill of materials:
`scripts/windows-devenv/toolchain-versions.env` survives only for the
MSVC/SDK pins the recipe reads and the agent version ledger — see its
header.

## Prerequisites

- Windows on ARM64
- Administrator privileges (to install/modify Visual Studio Build Tools)
- `winget` available in PowerShell
- Git for Windows 2.31 or later (for Git Bash; the git hooks need git 2.31, see
  "How the git hooks are installed" in `how-to-fix-pre-commit-issues.md`)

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

## 2) Install Reprobuild

`repro` is the only thing you install by hand. Everything the project
builds and tests with comes from it.

Follow the install line in the Reprobuild README, then check it is on
`PATH`:

```bash
repro --version
```

### Using the environment

Everything runs inside the environment `repro.nim` declares. There is no
script to source and no install root to manage: the packages are realized
into a content-addressed store, shared across every checkout, and
substituted from the team's binary cache when someone has already built
them.

```bash
# Run one command inside it
repro exec -- cargo build
repro exec -- just test-rust

# Or open a shell with it active
repro shell

# `just` recipes activate it themselves, so this works from any shell
just test-rust
```

With direnv installed, `direnv allow` activates the environment on `cd` and
deactivates it on the way out; `.envrc` wires that up.

### One-time setup steps

Two things are installed from a committed lockfile rather than realized as
packages, because neither is a single pinned artifact. Run each once:

```bash
repro run setup-python-tools   # the hash-locked Python modules scripts import
repro run setup-agent-tools    # the npm-distributed agents (gemini, qwen, amp, claude-code-acp)
```

The environment tells you if either is missing rather than failing later
with a confusing error.

### What the environment does NOT provide

Two components are LOCATED on the host instead of provisioned, and both for
the same reason — they cannot live in a per-user content-addressed store:

- **The MSVC toolchain and Windows SDK.** Microsoft does not permit
  redistributing them. Install the "Desktop development with C++" workload;
  the versions the build accepts are pinned in
  `scripts/windows-devenv/toolchain-versions.env`, and the environment says
  precisely what is missing when it cannot find them.
- **WinFsp**, a kernel-mode filesystem driver, loaded by the OS from a
  signed machine-wide install. Get it from
  <https://github.com/winfsp/winfsp/releases>. Without it the AgentHarborFS
  WinFSP cases skip rather than run.

A third is needed on the host's `PATH` as well: **a Windows Perl**. The
SQLCipher link builds OpenSSL from source (`libsqlite3-sys` → `openssl-sys`),
and OpenSSL's `Configure` needs a native Perl; Git for Windows' MSYS `perl`
fails it ("Can't locate Locale/Maketext/Simple.pm in @INC"). Put Strawberry
Perl (what CI installs) or scoop's `perl` ahead of Git's on `PATH`.

### Notes

- The Rust toolchain is the catalog's pinned release (currently 1.94.0:
  `rustc`, `cargo`, `rustfmt` and `clippy` from one archive). A rustup
  install beside it is fine, but note what cargo does with one: it looks
  for `cargo clippy`, `cargo fmt`, `cargo nextest` and other external
  subcommands in `%CARGO_HOME%\bin` _before_ PATH, unless PATH already
  lists that exact directory
  ([cargo docs](https://doc.rust-lang.org/cargo/reference/external-tools.html#custom-subcommands)),
  and rustup keeps proxies for its default toolchain there. The `dev-bin`
  `cargo` shims append that exact directory to the end of PATH so the pinned
  toolchain wins, and `just lint-rust`, `just fmt-rust-check` and the clippy
  hook refuse to run (via `scripts/check-cargo-subcommand-toolchain.sh`) if
  `cargo clippy` / `cargo fmt` would still reach a different tool. Invoking
  `cargo.exe` directly, bypassing the shims, bypasses that fix too.
- The store is shared across worktrees. Prefixes are content-addressed, so
  two checkouts of this repository — and any other project on the machine
  that declares the same package — use the same realized bytes. Reclaiming
  them is the engine's concern, not the project's; there is no per-project
  garbage collector here.
- Realizations are substituted from the team's binary cache before anything
  is downloaded from upstream, so a package someone else has already built
  arrives as one transfer rather than a build. The cache holds all 35 of
  this project's packages.
- The test-fixture services the Nix dev shell provides are packages here
  too, so the same integration tests run on Windows: `mailpit`
  (Email-Channel fixtures), `ergo` (IRC-Channel fixtures), `dendrite` with
  `generate-keys` / `generate-config` (Matrix-Channel fixtures, built from
  source with the pinned Go toolchain), and PostgreSQL — `postgres`,
  `initdb`, `pg_ctl`, `psql`, `createdb` and friends, from the community
  Windows x64 build, backing the multi-tenant development mode and the
  PostgreSQL cases in `crates/ah-local-db/tests/migration_policy.rs` and
  `legacy_database_recreation.rs`, which `scripts/with-ephemeral-postgres.sh`
  runs against an ephemeral cluster.
- The AI coding-agent CLIs are packages as well: `claude`, `codex`,
  `codex-acp`, `copilot`, `goose` and `opencode` are realized as real
  `.exe` files, which is what lets the harness's `which::which(...)` lookups
  in `tests/e2e-tests/acp-client-runs-scenario` and
  `tests/e2e-tests/launcher-commands` resolve to a process the test can
  spawn as a direct child — never through `cmd.exe`. Routing them through
  `cmd.exe` used to leave orphan grandchildren holding the test's stdio
  pipe write ends when `child.kill()` ran during cleanup, which hung the
  tokio runtime shutdown on a blocking stderr read and surfaced as "test
  has been running for over 60 seconds" budget timeouts across the matrix,
  real-agent, session-format and agent-resume suites. The npm-distributed
  agents (`gemini`, `qwen`, `amp`, `claude-code-acp`) come from
  `repro run setup-agent-tools` instead, for the reason given above.
- `clang` is realized with `CC` / `CXX` pointing at the MSVC `cl.exe` on
  x64 and at `clang-cl` on arm64, where aws-lc-sys needs clang to build its
  ARM assembly.
- Hook configuration is `.pre-commit-config.yaml`, the same file every
  platform uses. `prek` itself is a package, so `just prek` runs the same
  gate here that it runs on Linux and macOS.
- WinFsp's MSI triggers a UAC elevation prompt; it is a machine-wide signed
  driver install and cannot be otherwise.
- Use uv for project packages and virtual environments:
  `uv venv .venv --python 3.12.10` then
  `uv pip install -r requirements.txt`.
- On Windows ARM64, uv may fall back to a `windows-x86_64-none` Python if no
  native ARM64 runtime is published for the pinned version.

## 3) Auto-load the environment on `cd`

The `ah-env` autoenv hook is gone with the bootstrap script that installed
it. Use direnv, which does the same job and is what the POSIX side already
uses — see the next section.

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

On Windows, `.envrc` activates the Reprobuild dev environment — the same
environment `repro exec` and `repro shell` give you, applied to the shell
you are already in.

## 5) AgentHarborFS WinFSP control path

Windows AgentHarborFS control-plane flows use the WinFSP control file:

- `<mount-drive>:\.agentharborfs\control`

When testing provider-core behavior on Windows, set
`AGENTHARBORFS_CONTROL_PATH` explicitly if the current directory is not inside
the AgentHarborFS mount:

```powershell
$env:AGENTHARBORFS_CONTROL_PATH = "X:\.agentharborfs\control"
repro exec -- cargo test -p ah-fs-snapshots provider_core_behavior_agentharborfs_windows --no-default-features --features agentharborfs,git -- --nocapture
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
`.envrc`.

```bash
just user-setup
```

After setup, `direnv reload` picks up the new values.
electron-builder's signing hook (`electron-app/build-resources/customSign.cjs`)
then signs with that certificate during the build: every `.exe`, `.dll` and
`.node` before it is packed, then the installers
(`scripts/sign-windows-local.sh --sign-file` does each signature).

For production signing with a CA-issued certificate via Azure Key Vault,
see `docs/contributors/how-to-set-up-production-code-signing.md`.

## Troubleshooting

### cargo-nextest install fails on ring (missing vcruntime.h)

You are missing VC include paths for ARM64. Make sure the DIY toolchain
is sourced (it sets `INCLUDE` and `LIB` automatically).

### `VsDevCmd.bat` doesn't find `cl`

The VC tools are not installed (or ARM64 is missing). Re-check Visual
Studio Installer and ensure the ARM64 components are selected.
