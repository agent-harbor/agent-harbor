#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Built-in benchmark: Nim compiler bootstrap.
#
# Recreates the upstream sequence from `build_all.sh` / `build_all.bat` so
# the bench measures the cost of each bootstrap phase under the test matrix
# (vanilla worktree, AH sandbox without snapshots, AH sandbox + WinFSP-backed
# AgentFS snapshots).
#
# Phases:
#   1. csources-clone   git clone -b master --depth 1 nim-lang/csources_v3
#                       at the pinned commit from config/build_config.txt
#   2. csources-build   build the stage0 nim.exe from the pregenerated C
#                       (build.sh on POSIX, build.bat on Windows). Needs gcc.
#   3. koch-compile     stage0 nim builds koch (Nim's build orchestrator)
#   4. koch-boot        koch boot -d:release — bootstrap the real compiler
#   5. koch-tools       koch tools — build nimble, nimsuggest, testament, ...
#
# An optional AgentFS snapshot is taken at the end of each phase via
# bench/scripts/builtin/lib-ah-snapshot.sh (no-op outside a sandbox).
#
# The script is invoked by ah_bench.py's --run-script in the freshly cloned
# nim-lang/Nim worktree, so cwd is the Nim repo root.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
# When ah_bench.py runs us, $0 may resolve to a path on the host repo (not
# inside the project worktree). Source the helper relative to this script.
. "$SCRIPT_DIR/lib-ah-snapshot.sh"

repo_root=$(pwd)
echo "Nim bootstrap benchmark in: $repo_root"

# Keep compiler caches inside the measured workspace. The macOS sandbox permits
# workspace writes but intentionally does not grant broad write access to the
# user's home cache; Nim otherwise writes koch artifacts under ~/.cache/nim.
# Under AgentFS interpose, macOS compiler processes may not see overlay-only
# cache files, so place cache artifacts in the native prepared backstore.
export HOME="$repo_root/.bench-home"
cache_in_backstore=0
if [ -n "${AGENTFS_INTERPOSE_BACKSTORE_ROOT:-}" ] && [ -d "$AGENTFS_INTERPOSE_BACKSTORE_ROOT" ]; then
  export XDG_CACHE_HOME="$AGENTFS_INTERPOSE_BACKSTORE_ROOT/.bench-cache"
  cache_in_backstore=1
else
  export XDG_CACHE_HOME="$repo_root/.bench-cache"
fi
mkdir -p "$HOME"
if [ "$cache_in_backstore" = "1" ]; then
  env AGENTFS_INTERPOSE_ENABLED=0 AGENTFS_INTERPOSE_SOCKET= DYLD_INSERT_LIBRARIES= \
    bash -c 'cd "$1" && mkdir -p .bench-cache' bash "$AGENTFS_INTERPOSE_BACKSTORE_ROOT"
else
  mkdir -p "$XDG_CACHE_HOME"
fi

# The nix dev shell exports BASH_ENV to the repository's nix override shim.
# Compiler wrappers may spawn bash while this benchmark runs inside an AgentFS
# workspace rooted at the Nim checkout, where the Agent Harbor repo is outside
# the daemon namespace. The benchmark does not need per-shell nix overrides
# after launch, so keep child shells self-contained.
unset BASH_ENV

# --- Sanity checks ---------------------------------------------------------

if [ ! -f koch.nim ]; then
  echo "FATAL: expected Nim repo root (koch.nim missing) — got $(pwd)" >&2
  ls -la >&2
  exit 2
fi

# build_config.txt holds the csources commit pin; if upstream restructures
# this file we want a clean error, not a cryptic clone failure further down.
build_config="config/build_config.txt"
if [ ! -f "$build_config" ]; then
  echo "FATAL: $build_config not found — Nim layout changed?" >&2
  exit 2
fi

csources_url=$(grep -E '^nim_csourcesUrl=' "$build_config" | cut -d'=' -f2- | tr -d '"')
csources_branch=$(grep -E '^nim_csourcesBranch=' "$build_config" | cut -d'=' -f2- | tr -d '"')
csources_hash=$(grep -E '^nim_csourcesHash=' "$build_config" | cut -d'=' -f2- | tr -d '"')
csources_dir=$(grep -E '^nim_csourcesDir=' "$build_config" | cut -d'=' -f2- | tr -d '"')

if [ -z "$csources_url" ] || [ -z "$csources_hash" ] || [ -z "$csources_dir" ]; then
  echo "FATAL: failed to parse $build_config (url=$csources_url hash=$csources_hash dir=$csources_dir)" >&2
  cat "$build_config" >&2
  exit 2
fi

echo "csources: url=$csources_url branch=$csources_branch hash=$csources_hash dir=$csources_dir"

# Pick the right C compiler / build entrypoint for this host. The Nim
# csources_v* build.bat hardcodes `gcc` (MinGW) and build.sh defaults to
# `gcc` but honors $CC. We force gcc explicitly so the run is comparable
# across configs — silently switching to clang would change the numbers.
#
# On Windows we deliberately use `bash build.sh` instead of `sh
# build.sh`.  `sh` on a typical Win11 dev box resolves via PATH to
# `C:\Users\<user>\scoop\shims\sh.exe`, which is a 32-bit PE
# (`PE32 ... Intel i386`).  The AgentFS interpose shim DLL is 64-bit;
# Detours' fast-path `DetourCreateProcessWithDllsW` injection silently
# fails for cross-bitness targets, so every gcc/cc1/as/ld/collect2
# spawn cascading out of that 32-bit sh.exe runs with NO AgentFS
# coverage — the linker writes `../bin/nim` straight to NTFS, the
# AgentFS overlay never tracks it, and the post-build probe
# `[ -x bin/nim ]` fails because the file is host-only.  Routing
# through Git Bash's own 64-bit `bash.exe` (which is already the host
# of the bench process and already shim-loaded) avoids the bitness
# mismatch entirely — every spawn from there inherits AgentFS
# coverage via Detours child-propagation.  See
# `specs/Public/AgentFS/Windows-Interpose-Parity.milestones.org` and
# `crates/stackable-hooks/src/detours_windows.rs`'s fork-aware
# ``ensure_attached`` for the underlying Cygwin-fork DLL-injection
# fix that this `sh → bash` choice complements.  Tracked for proper
# 32-bit shim DLL + tup-style cross-bitness injection as a follow-up.
case "$(uname -s 2>/dev/null || echo Windows)" in
MINGW* | MSYS* | CYGWIN* | Windows*)
  is_windows=1
  # Use the POSIX build entrypoint even on Windows: interpose-mode
  # checkouts may live only in the overlay, and native cmd.exe directory
  # changes bypass the shim before it can resolve those overlay paths.
  # Force gcc so Git Bash's `cc` cannot resolve to MSVC cl.exe.
  csources_build_cmd="CC=gcc bash build.sh"
  ;;
*)
  is_windows=0
  csources_build_cmd="CC=cc bash build.sh"
  ;;
esac

# Windows DIY-toolchain PATH fixup.  env.ps1 / env.sh prepend the full
# WinLibs MinGW dir to PATH, but `bash -lc` re-init under MSYS/Git Bash
# moves `$AGENT_HARBOR_WINDOWS_DIY_INSTALL_ROOT/bin` (the DIY shim dir, which only
# contains a one-file `gcc.exe` copy without cc1.exe / lto-plugin.dll)
# AHEAD of the real MinGW bin dir, so `koch boot`'s linker step fails
# with `'-fuse-linker-plugin', but liblto_plugin.dll not found`.
# Re-prepend the real MinGW gcc dir here so it always wins.
if [ "$is_windows" = "1" ]; then
  diy_root="${AGENT_HARBOR_WINDOWS_DIY_INSTALL_ROOT:-/d/blocksense-dev-deps}"
  if command -v cygpath >/dev/null 2>&1 && [ -d "$diy_root" ]; then
    diy_root="$(cygpath -u "$diy_root" 2>/dev/null || echo "$diy_root")"
  fi
  shopt -s nullglob
  mingw_candidates=("$diy_root"/mingw-gcc/*/mingw64/bin/gcc.exe)
  shopt -u nullglob
  if [ ${#mingw_candidates[@]} -gt 0 ]; then
    mingw_bin="$(dirname "${mingw_candidates[0]}")"
    case ":$PATH:" in
    *":$mingw_bin:"*)
      # Already on PATH but possibly behind the shim — re-prepend to
      # guarantee primacy.
      PATH="$mingw_bin:$PATH"
      ;;
    *)
      PATH="$mingw_bin:$PATH"
      ;;
    esac
    export PATH
    echo "bench-nim-bootstrap.sh: prepended $mingw_bin to PATH so gcc has cc1/lto"
  fi
fi

if ! command -v gcc >/dev/null 2>&1; then
  echo "FATAL: gcc not on PATH (required to build Nim csources)." >&2
  echo "  On Windows DIY: ensure WinLibs MinGW is installed; see scripts/windows-devenv." >&2
  exit 3
fi

# --- Phase 1: csources clone ----------------------------------------------

ah_phase_begin csources-clone
csources_created=0
if [ ! -d "$csources_dir/.git" ]; then
  csources_created=1
  # WORKAROUND (interpose-mode-friendly): `git clone URL` (with or
  # without `-b BRANCH`) creates the repo with mingw's
  # `create_default_files` which calls
  # `_wopen(.../.git/HEAD, O_WRONLY|O_CREAT|O_TRUNC, 0666)` on a
  # path whose parent (`.git`) is still a freshly-created overlay
  # directory.  Some MSVCRT/path_conv pre-check inside _wopen bails
  # before CreateFileW reaches our shim, so HEAD never materialises
  # in the overlay and clone fails with "could not open '.git/HEAD'
  # for writing: No such file or directory".
  #
  # Replacing `git clone` with the equivalent
  # `git init` + `git remote add` + `git fetch` + `git checkout`
  # sidesteps the issue: `git init` writes HEAD via the lockfile
  # (HEAD.lock + rename) flow that the shim handles correctly, and
  # the subsequent fetch/checkout reuse the now-materialised HEAD.
  # The resulting working tree is byte-identical to a clone — same
  # commit checked out, same remote configured.  Tracked in the
  # M3+ milestones doc as "git clone HEAD-materialisation".
  mkdir -p "$csources_dir"
fi
(
  cd "$csources_dir" || exit 1
  git init -q
  if git remote get-url origin >/dev/null 2>&1; then
    git remote set-url origin "$csources_url"
  else
    git remote add origin "$csources_url"
  fi
)

# Fetch the pinned commit directly; fall back to fetching the named
# branch (and then unshallow) so that older git servers that refuse
# arbitrary-SHA fetches still work.  Use `cd` rather than `git -C` —
# the interpose shim's path resolution is more reliable in a fixed
# CWD context.
(
  cd "$csources_dir" || exit 1
  git fetch -q --depth 1 origin "$csources_hash" ||
    git fetch -q --depth 1 origin "$csources_branch" ||
    git fetch -q --unshallow origin || true
)
# Use `cd` rather than `git -C` (see note above re shim path resolution).
(
  cd "$csources_dir" || exit 1
  git checkout -q "$csources_hash"
  # Wipe stale build artifacts INSIDE the nested csources_v3 repo. The
  # bench harness's between-cell reset does `git clean -fdx` at the
  # outer nim-bootstrap level, which SKIPS nested git repositories
  # (csources_v3 is one). Without this, a previous interrupted run's
  # .o files corrupt the csources build.
  # A freshly initialized csources repo cannot contain stale build
  # artifacts yet, and skipping this avoids immediately traversing
  # backend-specific phantom directory entries in interpose-mode runs.
  if [ "$csources_created" = "0" ]; then
    git clean -fdx
  fi
)
ah_phase_end

# --- Phase 2: csources build (stage0 nim.exe) -----------------------------

ah_phase_begin csources-build
(
  csources_build_dir="$csources_dir"
  if [ -n "${AGENTFS_INTERPOSE_BACKSTORE_ROOT:-}" ] &&
    [ -d "$AGENTFS_INTERPOSE_BACKSTORE_ROOT/$csources_dir" ]; then
    csources_build_dir=$(cd "$AGENTFS_INTERPOSE_BACKSTORE_ROOT/$csources_dir" && pwd -P)
    env AGENTFS_INTERPOSE_ENABLED=0 AGENTFS_INTERPOSE_SOCKET= DYLD_INSERT_LIBRARIES= \
      bash -c 'cd "$1" && eval "$2"' bash "$csources_build_dir" "$csources_build_cmd"
  else
    cd "$csources_build_dir"
    eval "$csources_build_cmd"
  fi
)
# The build.sh entrypoint writes `../bin/nim` even under Git Bash/Windows.
# MSYS2 also exposes a `bin/nim.exe` view for executable probing, but launching
# that synthetic suffix can fail for freshly overlay-created files. Prefer the
# concrete build.sh output path and let MSYS2/Win32 execute the PE image there.
stage0_nim="bin/nim"
if [ -n "${AGENTFS_INTERPOSE_BACKSTORE_ROOT:-}" ] &&
  [ -d "$AGENTFS_INTERPOSE_BACKSTORE_ROOT/$csources_dir" ]; then
  backstore_stage0_dir=$(cd "$AGENTFS_INTERPOSE_BACKSTORE_ROOT/$csources_dir/bin" && pwd -P)
  stage0_nim="$backstore_stage0_dir/nim"
fi
if [ "${stage0_nim#/}" = "$stage0_nim" ] && [ ! -x "$stage0_nim" ]; then
  if [ "$is_windows" = "1" ] && [ -x "bin/nim.exe" ]; then
    stage0_nim="bin/nim.exe"
  else
    echo "FATAL: stage0 nim binary missing after csources build: $stage0_nim" >&2
    ls -la bin >&2 || true
    exit 4
  fi
fi
if [ "${stage0_nim#/}" = "$stage0_nim" ] && [ ! -x "$stage0_nim" ]; then
  echo "FATAL: stage0 nim binary not executable after csources build: $stage0_nim" >&2
  ls -la bin >&2 || true
  exit 4
fi
# `koch.exe` is compiled as a Windows binary and its `findNimImpl` probes
# `bin/nim.exe` on Windows.  The POSIX csources build writes the concrete PE
# image as `bin/nim`; create a real `.exe` sibling so koch does not depend on
# MSYS2's synthetic executable suffix view.
if [ "$is_windows" = "1" ] && [ "$stage0_nim" = "bin/nim" ] && [ ! -f "bin/nim.exe" ]; then
  cp -p "bin/nim" "bin/nim.exe"
fi
echo "stage0 nim: $stage0_nim"
ah_phase_end

# --- Phase 3: compile koch with stage0 nim --------------------------------

ah_phase_begin koch-compile
# Mirrors `bin/nim c --noNimblePath --skipUserCfg --skipParentCfg --hints:off koch`
# from build_all.sh. These flags isolate the build from per-user nimble/config
# state so timing isn't polluted by ambient state.
if [ "${stage0_nim#/}" = "$stage0_nim" ]; then
  stage0_cmd="./$stage0_nim"
else
  stage0_cmd="$stage0_nim"
fi
nim_cc_flags=(--cc:clang --clang.exe:cc --clang.linkerexe:cc --nimcache:"$XDG_CACHE_HOME/nimcache")
"$stage0_cmd" c --noNimblePath --skipUserCfg --skipParentCfg --hints:off "${nim_cc_flags[@]}" koch
ah_phase_end

if [ "$is_windows" = "1" ]; then
  koch_bin="./koch.exe"
else
  koch_bin="./koch"
fi
if [ ! -x "$koch_bin" ]; then
  echo "FATAL: koch binary not produced: $koch_bin" >&2
  exit 5
fi

# --- Phase 4: koch boot (real compiler) -----------------------------------

ah_phase_begin koch-boot
"$koch_bin" boot -d:release --skipUserCfg --skipParentCfg --hints:off "${nim_cc_flags[@]}"
ah_phase_end

# --- Phase 5: koch tools --------------------------------------------------

ah_phase_begin koch-tools
"$koch_bin" tools --skipUserCfg --skipParentCfg --hints:off "${nim_cc_flags[@]}"
ah_phase_end

# --- Sanity probe: does the freshly built compiler actually compile? ------
# Nim's module name rules forbid leading underscores, so the smoke file
# uses a regular identifier under tests/ (which Nim's bench-target rules
# don't touch).

echo 'echo "OK ", NimVersion' >bench_smoke.nim
if [ "$is_windows" = "1" ] && [ -x bin/nim.exe ] && [ ! -x bin/nim ]; then
  final_nim=bin/nim.exe
else
  final_nim=bin/nim
fi
"$final_nim" c -r --hints:off --skipUserCfg --skipParentCfg bench_smoke.nim
rm -f bench_smoke.nim bench_smoke bench_smoke.exe

echo "Nim bootstrap benchmark: SUCCESS"
