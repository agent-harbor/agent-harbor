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
case "$(uname -s 2>/dev/null || echo Windows)" in
MINGW* | MSYS* | CYGWIN* | Windows*)
  is_windows=1
  # `cmd /c <name>` does NOT look in cwd unless the name carries a path
  # prefix — even though interactive `cmd.exe` does. Without `.\` the
  # batch file is silently "not recognized" with non-zero exit. The
  # double-slash is the Git Bash idiom that prevents MSYS from
  # mangling `/c` into a Windows path.
  csources_build_cmd='cmd //c ".\\build.bat"'
  ;;
*)
  is_windows=0
  csources_build_cmd="sh build.sh"
  ;;
esac

if ! command -v gcc >/dev/null 2>&1; then
  echo "FATAL: gcc not on PATH (required to build Nim csources)." >&2
  echo "  On Windows DIY: ensure WinLibs MinGW is installed; see scripts/windows-devenv." >&2
  exit 3
fi

# --- Phase 1: csources clone ----------------------------------------------

ah_phase_begin csources-clone
if [ ! -d "$csources_dir/.git" ]; then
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
  (
    cd "$csources_dir" || exit 1
    git init -q
    git remote add origin "$csources_url"
  )
fi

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
  git clean -fdx
)
ah_phase_end

# --- Phase 2: csources build (stage0 nim.exe) -----------------------------

ah_phase_begin csources-build
(
  cd "$csources_dir"
  # Build the stage0 nim binary into ../bin (which is $repo_root/bin).
  eval "$csources_build_cmd"
)
# csources build outputs to ../bin/nim on POSIX and ..\bin\nim.exe on Windows.
if [ "$is_windows" = "1" ]; then
  stage0_nim="bin/nim.exe"
else
  stage0_nim="bin/nim"
fi
if [ ! -x "$stage0_nim" ]; then
  echo "FATAL: stage0 nim binary missing after csources build: $stage0_nim" >&2
  ls -la bin >&2 || true
  exit 4
fi
echo "stage0 nim: $stage0_nim"
ah_phase_end

# --- Phase 3: compile koch with stage0 nim --------------------------------

ah_phase_begin koch-compile
# Mirrors `bin/nim c --noNimblePath --skipUserCfg --skipParentCfg --hints:off koch`
# from build_all.sh. These flags isolate the build from per-user nimble/config
# state so timing isn't polluted by ambient state.
"./$stage0_nim" c --noNimblePath --skipUserCfg --skipParentCfg --hints:off koch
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
"$koch_bin" boot -d:release --skipUserCfg --skipParentCfg --hints:off
ah_phase_end

# --- Phase 5: koch tools --------------------------------------------------

ah_phase_begin koch-tools
"$koch_bin" tools --skipUserCfg --skipParentCfg --hints:off
ah_phase_end

# --- Sanity probe: does the freshly built compiler actually compile? ------
# Nim's module name rules forbid leading underscores, so the smoke file
# uses a regular identifier under tests/ (which Nim's bench-target rules
# don't touch).

echo 'echo "OK ", NimVersion' >bench_smoke.nim
if [ "$is_windows" = "1" ]; then
  bin/nim.exe c -r --hints:off --skipUserCfg --skipParentCfg bench_smoke.nim
else
  bin/nim c -r --hints:off --skipUserCfg --skipParentCfg bench_smoke.nim
fi
rm -f bench_smoke.nim bench_smoke bench_smoke.exe

echo "Nim bootstrap benchmark: SUCCESS"
