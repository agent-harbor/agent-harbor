#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Built-in benchmark: Chromium build of a small target.
#
# Chromium's source tree is ~30 GB and a release build takes hours, so this
# benchmark targets a single small binary (`base_unittests` by default) and
# uses `--no-history` to keep the gclient sync time bounded. Even so, expect
# 30–90 minutes on a fast machine and 50+ GB of disk after `gclient sync`.
#
# The bench harness clones a small "starter" repo that just contains
# depot_tools as a submodule pointer (see bench/projects.toml: chromium-build).
# We bootstrap depot_tools, run `fetch chromium`, `gclient sync`, `gn gen`,
# and `autoninja` for the chosen target.
#
# Phases:
#   1. depot-tools-bootstrap   git clone depot_tools (idempotent), gclient first-run
#   2. fetch                   `fetch --nohooks --no-history chromium`
#   3. runhooks                `gclient runhooks`     (downloads Win toolchain, sysroots, etc.)
#   4. gn-gen                  `gn gen out/Release --args=...`
#   5. build                   `autoninja -C out/Release <target>`
#
# Snapshots between phases via lib-ah-snapshot.sh.
#
# Tunables (env vars, all optional):
#   AH_BENCH_CHROMIUM_TARGET    ninja target to build (default: base_unittests)
#   AH_BENCH_CHROMIUM_OUT_ARGS  gn args override
#                               (default: is_debug=false symbol_level=1)
#   DEPOT_TOOLS_WIN_TOOLCHAIN   set to 0 to use the host MSVC instead of the
#                               Google-internal toolchain (recommended on
#                               non-Google machines; this script defaults it).
#
# NOTE: This script intentionally favours a *complete* recreation of the
# Chromium build flow over a minimum viable shell. If a real benchmark run
# is wanted but the disk/time budget is too tight, set AH_BENCH_CHROMIUM_TARGET
# to a smaller subtree (e.g. `base` for just the base/ library, or `gn` for
# just the generator itself).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
. "$SCRIPT_DIR/lib-ah-snapshot.sh"

repo_root=$(pwd)
echo "Chromium build benchmark in: $repo_root"

# Detect Windows so we can pick the right shell wrappers for depot_tools.
case "$(uname -s 2>/dev/null || echo Windows)" in
  MINGW* | MSYS* | CYGWIN* | Windows*) is_windows=1 ;;
  *)                                    is_windows=0 ;;
esac

target="${AH_BENCH_CHROMIUM_TARGET:-base_unittests}"
gn_args="${AH_BENCH_CHROMIUM_OUT_ARGS:-is_debug=false symbol_level=1 use_remoteexec=false treat_warnings_as_errors=false}"
echo "Target: $target"
echo "GN args: $gn_args"

# On non-Google hosts, depot_tools' bundled MSVC is unavailable. Force the
# local toolchain.
export DEPOT_TOOLS_WIN_TOOLCHAIN="${DEPOT_TOOLS_WIN_TOOLCHAIN:-0}"
# Chromium's hooks invoke vpython/cipd which on a clean Windows box need a
# few extra env vars. Sensible defaults below — users can override.
export DEPOT_TOOLS_UPDATE="${DEPOT_TOOLS_UPDATE:-1}"

# --- Phase 1: depot_tools bootstrap ---------------------------------------

ah_phase_begin depot-tools-bootstrap
# If the bench harness cloned chromium/tools/depot_tools as the project repo,
# $repo_root *is* depot_tools — reuse it in place. Otherwise clone a sibling
# copy under ./depot_tools/. Detection: depot_tools always ships gclient.py
# at its root.
if [ -f "$repo_root/gclient.py" ]; then
  depot_tools_dir="$repo_root"
  echo "Using harness-cloned depot_tools at: $depot_tools_dir"
else
  depot_tools_dir="$repo_root/depot_tools"
  if [ ! -d "$depot_tools_dir/.git" ]; then
    # Upstream insists on "Extract All..." semantics so the .git folder survives.
    # `git clone` is the supported equivalent.
    git clone --depth 1 https://chromium.googlesource.com/chromium/tools/depot_tools.git "$depot_tools_dir"
  fi
fi
# depot_tools auto-updates on first invocation; trigger that now so the
# update time doesn't pollute the fetch phase.
PATH="$depot_tools_dir:$PATH"
export PATH
if [ "$is_windows" = "1" ]; then
  # depot_tools on Windows wraps everything in .bat files. Use cmd.exe for
  # the bootstrap (calls update_depot_tools.bat under the hood). The first
  # invocation triggers an internal `update_depot_tools` step that talks
  # to CIPD; on non-Google Windows hosts this download can fail with
  # "system cannot find the path specified" — that's an upstream
  # depot_tools issue, not ours, and the subsequent fetch phase still
  # works once the CIPD bootstrap succeeds. We swallow the rc so the
  # benchmark proceeds.
  cmd //c "\"$(cygpath -w "$depot_tools_dir/gclient.bat")\" --version" || true
else
  "$depot_tools_dir/gclient" --version || true
fi
ah_phase_end

# Resolve the right invocation for each depot_tools command. Build a
# function instead of a $VAR holding the command — bash word-splits an
# unquoted $VAR which breaks any path with a space (rare in the DIY env
# but routine for a user's $HOME). The function preserves the path as
# a single argument to cmd.exe.
if [ "$is_windows" = "1" ]; then
  _depot_run() {
    local bat="$1"; shift
    cmd //c "\"$(cygpath -w "$depot_tools_dir/$bat")\" $*"
  }
  GCLIENT()    { _depot_run gclient.bat    "$@"; }
  FETCH()      { _depot_run fetch.bat      "$@"; }
  GN()         { _depot_run gn.bat         "$@"; }
  AUTONINJA()  { _depot_run autoninja.bat  "$@"; }
else
  GCLIENT()    { "$depot_tools_dir/gclient"    "$@"; }
  FETCH()      { "$depot_tools_dir/fetch"      "$@"; }
  GN()         { "$depot_tools_dir/gn"         "$@"; }
  AUTONINJA()  { "$depot_tools_dir/autoninja"  "$@"; }
fi

# --- Phase 2: fetch (chromium sources) ------------------------------------

ah_phase_begin fetch
# Put chromium/ as a sibling to depot_tools/ when we cloned depot_tools
# into a subdir; otherwise put it next to repo_root (parent dir) since
# repo_root IS depot_tools.
if [ "$depot_tools_dir" = "$repo_root" ]; then
  chromium_parent="$repo_root/.chromium-bench-workspace"
else
  chromium_parent="$repo_root"
fi
mkdir -p "$chromium_parent/chromium"
cd "$chromium_parent/chromium"
if [ ! -f .gclient ]; then
  # --no-history saves an enormous amount of disk + network. --nohooks defers
  # the hook step into its own phase below so per-phase timings stay clean.
  FETCH --nohooks --no-history chromium
else
  # Re-running: gclient sync brings the worktree up to date relative to the
  # already-fetched .gclient solution.
  GCLIENT sync --nohooks --no-history --reset --delete_unversioned_trees
fi
cd "$repo_root"
ah_phase_end

# After `fetch`, the Chromium worktree sits under chromium/src/.
src_dir="$chromium_parent/chromium/src"
if [ ! -d "$src_dir" ]; then
  echo "FATAL: chromium/src/ missing after fetch" >&2
  ls -la "$repo_root/chromium" >&2 || true
  exit 4
fi

# --- Phase 3: runhooks (toolchain, sysroot, clang, ...) -------------------

ah_phase_begin runhooks
(
  cd "$src_dir"
  GCLIENT runhooks
)
ah_phase_end

# --- Phase 4: gn gen ------------------------------------------------------

ah_phase_begin gn-gen
(
  cd "$src_dir"
  GN gen out/Release "--args=$gn_args"
)
ah_phase_end

# --- Phase 5: build -------------------------------------------------------

ah_phase_begin build
(
  cd "$src_dir"
  if [ -n "${AH_BENCH_NPROC:-}" ]; then
    AUTONINJA -j "$AH_BENCH_NPROC" -C out/Release "$target"
  else
    AUTONINJA -C out/Release "$target"
  fi
)
ah_phase_end

# --- Sanity probe ---------------------------------------------------------

case "$(uname -s 2>/dev/null || echo Windows)" in
  MINGW* | MSYS* | CYGWIN* | Windows*) target_exe="$src_dir/out/Release/${target}.exe" ;;
  *)                                    target_exe="$src_dir/out/Release/${target}"     ;;
esac

if [ -e "$target_exe" ]; then
  echo "Built target: $target_exe ($(stat -c '%s' "$target_exe" 2>/dev/null || stat -f '%z' "$target_exe" 2>/dev/null || echo '?') bytes)"
else
  echo "WARNING: target binary missing at $target_exe — ninja reported success but no file?" >&2
fi

echo "Chromium benchmark: SUCCESS"
