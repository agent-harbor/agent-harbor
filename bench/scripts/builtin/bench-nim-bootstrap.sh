#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Built-in benchmark: Nim compiler bootstrap.
#
# Recreates the upstream sequence from `build_all.sh` / `build_all.bat` so
# the bench measures the cost of each bootstrap phase under the test matrix
# (vanilla worktree, AH sandbox without snapshots, AH sandbox + AgentHarborFS
# snapshots).
#
# TERMINOLOGY (this header used to say "WinFSP-backed", which was wrong for
# half the matrix): the AgentHarborFS cells run under TWO different filesystem
# transports and this one script serves both --
#   * `agentharborfs-winfsp`    : the WinFsp kernel mount. The Windows
#                                 transport intended for end users, and the
#                                 one whose cost matters commercially.
#   * `agentharborfs-interpose` : Detours shim + FD forwarding. A measurement
#                                 instrument (it prices FsCore with no
#                                 transport in the data path), not a product
#                                 path.
# Do not use "WinFSP" as shorthand for "the AgentHarborFS sandbox" -- that
# habit is the documented origin of a wrong architectural conclusion. See
# specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md section 1.1.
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
# An optional AgentHarborFS snapshot is taken at the end of each phase via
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
# Keep the Nim cache on the logical workspace path so bootstrapped compiler
# artifacts record stable source identities instead of ephemeral AgentHarborFS
# backstore paths.
export HOME="$repo_root/.bench-home"
export XDG_CACHE_HOME="$repo_root/.bench-cache"
mkdir -p "$HOME"
# Windows uses a DIFFERENT variable for the same concept.  Nim's
# `compiler/options.nim:getOsCacheDir` is
#   posix: getEnv("XDG_CACHE_HOME", getHomeDir()/".cache")/"nim"
#   else : getHomeDir()/"nimcache"
# and `std/private/osappdirs.getHomeDir` on Windows reads `USERPROFILE`,
# NOT `HOME`.  Exporting only `HOME`+`XDG_CACHE_HOME` therefore relocated
# the cache on POSIX and left Windows writing to `%USERPROFILE%\nimcache`
# — outside the sandboxed workspace, where AgentHarborFS's
# outside-workspace write-deny (spec
# `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2:
# "Read-only passthrough … writes denied") correctly refuses it.
# Every `koch` invocation below passes an explicit `--nimcache`, so the
# gap only surfaced in the final stock-invocation sanity probe, which
# died with `cannot open 'C:\Users\<you>\nimcache\bench_smoke_d\*.c'`
# (or, when that directory did not exist yet, with `createDir`'s
# `A device attached to the system is not functioning.` — the shim's
# ERROR_GEN_FAILURE) AFTER all five measured phases had completed.
if [ -n "${USERPROFILE-}" ]; then
  if command -v cygpath >/dev/null 2>&1; then
    USERPROFILE="$(cygpath -w "$HOME")"
  else
    USERPROFILE="$HOME"
  fi
  export USERPROFILE
fi
# ── Build-cache mode (see `--cache-modes` in bench/ah_bench.py) ──────────
#
#   cold          (default, historical behaviour) The nimcache lives inside the
#                 workspace and is wiped first, so every run is a from-scratch
#                 build. Keeping it on the logical workspace path also means
#                 bootstrapped artifacts record stable source identities rather
#                 than ephemeral AgentHarborFS backstore paths.
#
#   warm-overlay  The harness created a HOST-side cache directory and handed it
#                 to the sandbox as `--overlay "$AH_BENCH_CACHE_DIR"`, so the
#                 same path reads through to the host copy while writes copy up
#                 into the session upper and are discarded at teardown. We point
#                 the nimcache there and pre-populate it ONCE, bracketed by
#                 ah_prepopulate_begin/end so the fill cost is excluded from the
#                 measurement. Subsequent runs reuse it, which is precisely the
#                 warm-build path the Overlay-backed cache class exists to serve.
ah_bench_cache_mode="${AH_BENCH_CACHE_MODE:-cold}"
case "$ah_bench_cache_mode" in
warm-overlay)
  if [ -z "${AH_BENCH_CACHE_DIR:-}" ]; then
    echo "FATAL: AH_BENCH_CACHE_MODE=warm-overlay but AH_BENCH_CACHE_DIR is unset" >&2
    exit 2
  fi
  nimcache_dir="$AH_BENCH_CACHE_DIR/nimcache"
  mkdir -p "$nimcache_dir"
  # Pre-populate only when the cache is empty; a populated overlay is the
  # whole point of re-running this mode.
  if [ -z "$(ls -A "$nimcache_dir" 2>/dev/null)" ]; then
    ah_prepopulate_begin
    # Compile a trivial program with the SAME flags the measured phases use,
    # so the cache lands the shared runtime objects the real build will hit.
    prepop_dir="$(mktemp -d)"
    printf 'echo "cache warm"\n' >"$prepop_dir/ah_bench_prepopulate.nim"
    if [ -x "$repo_root/bin/nim" ] || [ -x "$repo_root/bin/nim.exe" ]; then
      prepop_nim="$repo_root/bin/nim"
      [ -x "$prepop_nim" ] || prepop_nim="$repo_root/bin/nim.exe"
      "$prepop_nim" c --hints:off --skipUserCfg --skipParentCfg \
        --lib:"$repo_root/lib" --nimcache:"$nimcache_dir" \
        "$prepop_dir/ah_bench_prepopulate.nim" >/dev/null 2>&1 || true
    fi
    rm -rf "$prepop_dir"
    ah_prepopulate_end
  fi
  ;;
cold)
  rm -rf "$repo_root/.bench-cache"
  nimcache_dir="$repo_root/.bench-cache/nimcache"
  mkdir -p "$nimcache_dir"
  ;;
*)
  echo "FATAL: unknown AH_BENCH_CACHE_MODE='$ah_bench_cache_mode' (expected cold|warm-overlay)" >&2
  exit 2
  ;;
esac

# The nix dev shell exports BASH_ENV to the repository's nix override shim.
# Compiler wrappers may spawn bash while this benchmark runs inside an AgentHarborFS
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

ah_koch_commit() {
  local name="$1"
  local value
  value=$(grep -E "^  ${name} = " koch.nim | head -n 1 | cut -d'"' -f2)
  if [ -z "$value" ]; then
    echo "FATAL: failed to parse $name from koch.nim" >&2
    exit 2
  fi
  printf '%s\n' "$value"
}

nimble_hash=$(ah_koch_commit NimbleStableCommit)
atlas_hash=$(ah_koch_commit AtlasStableCommit)
checksums_hash=$(ah_koch_commit ChecksumsStableCommit)
sat_hash=$(ah_koch_commit SatStableCommit)

ah_git_init_fetch_checkout() {
  local dest="$1"
  local url="$2"
  local commit="$3"

  if [ -d "$dest/.git" ] && { [ ! -f "$dest/.git/HEAD" ] || [ ! -f "$dest/.git/config" ]; }; then
    echo "bench-nim-bootstrap.sh: removing incomplete dependency repo: $dest"
    rm -rf "$dest"
  fi

  local git_dest="$dest"

  mkdir -p "$git_dest"
  (
    cd "$git_dest" || exit 1
    git init -q
    if git remote get-url origin >/dev/null 2>&1; then
      git remote set-url origin "$url"
    else
      git remote add origin "$url"
    fi

    if [ "$commit" = "HEAD" ]; then
      git fetch -q --depth 1 origin HEAD || git fetch -q --depth 1 origin
      git checkout -q FETCH_HEAD
      exit 0
    fi

    if ! git cat-file -e "$commit^{commit}" >/dev/null 2>&1; then
      git fetch -q --depth 1 origin "$commit" ||
        git fetch -q --depth 1 origin '+refs/heads/*:refs/remotes/origin/*' '+refs/tags/*:refs/tags/*' ||
        git fetch -q origin
    fi
    if ! git cat-file -e "$commit^{commit}" >/dev/null 2>&1; then
      git fetch -q origin
    fi
    git checkout -q "$commit"
  )
}

ah_remove_nested_git_dir() {
  local dest="$1"
  if [ -d "$dest/.git" ]; then
    echo "bench-nim-bootstrap.sh: removing nested git metadata: $dest/.git"
    rm -rf "$dest/.git"
  fi
}

ah_remove_nested_git_dirs_under() {
  local dest="$1"
  if [ -d "$dest" ]; then
    find "$dest" -type d -name .git -prune -exec rm -rf {} +
  fi
}

ah_preseed_git_submodules() {
  local root="$1"
  local inspect_root="$root"

  if [ ! -f "$inspect_root/.gitmodules" ]; then
    return
  fi

  git -C "$inspect_root" config -f .gitmodules --get-regexp '^submodule\..*\.path$' |
    while read -r key submodule_path; do
      local name="${key#submodule.}"
      name="${name%.path}"

      local url
      url=$(git -C "$inspect_root" config -f .gitmodules --get "submodule.${name}.url")
      if [ -z "$url" ]; then
        echo "FATAL: missing submodule URL for $name in $inspect_root/.gitmodules" >&2
        exit 2
      fi

      local commit
      commit=$(git -C "$inspect_root" ls-tree HEAD "$submodule_path" | awk '{print $3}')
      if [ -z "$commit" ]; then
        echo "FATAL: missing submodule commit for $submodule_path in $inspect_root" >&2
        exit 2
      fi

      ah_git_init_fetch_checkout "$root/$submodule_path" "$url" "$commit"
    done
}

ah_preseed_koch_boot_dependencies() {
  # checksums is treated as bundled by koch when a non-git dist/checksums tree
  # already exists. Seed sources at the pinned revision and then remove `.git`
  # so every filesystem mode exercises the same logical workspace behavior.
  ah_git_init_fetch_checkout dist/checksums https://github.com/nim-lang/checksums.git "$checksums_hash"
  ah_remove_nested_git_dir dist/checksums
}

ah_preseed_koch_tools_dependencies() {
  ah_git_init_fetch_checkout dist/c2nim https://github.com/nim-lang/c2nim.git HEAD
  ah_git_init_fetch_checkout dist/nimble https://github.com/nim-lang/nimble.git "$nimble_hash"
  ah_preseed_git_submodules dist/nimble
  ah_remove_nested_git_dirs_under dist/nimble
  ah_git_init_fetch_checkout dist/atlas https://github.com/nim-lang/atlas.git "$atlas_hash"
  ah_git_init_fetch_checkout dist/atlas/dist/sat https://github.com/nim-lang/sat.git "$sat_hash"
  ah_remove_nested_git_dir dist/atlas/dist/sat
  ah_remove_nested_git_dir dist/atlas
}

# Pick the right C compiler / build entrypoint for this host. The Nim
# csources_v* build.bat hardcodes `gcc` (MinGW) and build.sh defaults to
# `gcc` but honors $CC. We force gcc explicitly so the run is comparable
# across configs — silently switching to clang would change the numbers.
#
# On Windows we deliberately use `bash build.sh` instead of `sh
# build.sh`.  `sh` on a typical Win11 dev box resolves via PATH to
# `C:\Users\<user>\scoop\shims\sh.exe`, which is a 32-bit PE
# (`PE32 ... Intel i386`).  The AgentHarborFS interpose shim DLL is 64-bit;
# Detours' fast-path `DetourCreateProcessWithDllsW` injection silently
# fails for cross-bitness targets, so every gcc/cc1/as/ld/collect2
# spawn cascading out of that 32-bit sh.exe runs with NO AgentHarborFS
# coverage — the linker writes `../bin/nim` straight to NTFS, the
# AgentHarborFS overlay never tracks it, and the post-build probe
# `[ -x bin/nim ]` fails because the file is host-only.  Routing
# through Git Bash's own 64-bit `bash.exe` (which is already the host
# of the bench process and already shim-loaded) avoids the bitness
# mismatch entirely — every spawn from there inherits AgentHarborFS
# coverage via Detours child-propagation.  See
# `specs/Public/AgentHarborFS/Windows-Interpose-Parity.milestones.org` and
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
# The bench harness's between-cell reset does `git clean -fdx` at the
# outer nim-bootstrap level, which deliberately skips nested Git repos.
# Remove the generated csources repo explicitly so interrupted runs cannot
# leave checkout artifacts that collide with the next AgentHarborFS overlay run.
rm -rf "$csources_dir"

ah_git_init_fetch_checkout "$csources_dir" "$csources_url" "$csources_hash"
mkdir -p "$csources_dir"
ah_phase_end

# --- Phase 2: csources build (stage0 nim.exe) -----------------------------

ah_phase_begin csources-build
(
  csources_build_dir="$csources_dir"
  cd "$csources_build_dir"
  eval "$csources_build_cmd"
)
# The build.sh entrypoint writes `../bin/nim` even under Git Bash/Windows.
# MSYS2 also exposes a `bin/nim.exe` view for executable probing, but launching
# that synthetic suffix can fail for freshly overlay-created files. Prefer the
# concrete build.sh output path and let MSYS2/Win32 execute the PE image there.
stage0_nim="bin/nim"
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
# Point Nim at a C compiler backend matching the wrapped host compiler. Nim
# adds backend-specific flags such as Clang's `-ferror-limit` and GCC's
# `-fmax-errors`; selecting the wrong backend makes either compiler reject the
# other's flags. See Nim's compiler-selection documentation:
# https://nim-lang.org/docs/nimc.html#compiler-usage-compiler-selection
#
# Windows MinGW has no `cc.exe`, only `gcc.exe`, so use Nim's GCC backend
# there. On POSIX, preserve the Nix/system `cc` wrapper because invoking its
# underlying compiler directly can lose libc include and linker paths. Detect
# the wrapper's compiler from its predefined macros, then use that same
# absolute wrapper path for compilation and linking.
if [ "$is_windows" = "1" ]; then
  nim_cc_flags=(--lib:"$repo_root/lib" --cc:gcc --nimcache:"$nimcache_dir")
else
  if ! nim_host_cc=$(command -v cc) || [ ! -x "$nim_host_cc" ]; then
    echo "FATAL: cc not on PATH (required to build Nim on POSIX)." >&2
    exit 3
  fi
  if ! nim_cc_predefines=$("$nim_host_cc" -dM -E - </dev/null); then
    echo "FATAL: failed to inspect host C compiler: $nim_host_cc" >&2
    exit 3
  fi
  if grep -q '^#define __clang__ ' <<<"$nim_cc_predefines"; then
    nim_cc_flags=(--lib:"$repo_root/lib" --cc:clang --clang.exe:"$nim_host_cc" --clang.linkerexe:"$nim_host_cc" --nimcache:"$nimcache_dir")
  elif grep -q '^#define __GNUC__ ' <<<"$nim_cc_predefines"; then
    nim_cc_flags=(--lib:"$repo_root/lib" --cc:gcc --gcc.exe:"$nim_host_cc" --gcc.linkerexe:"$nim_host_cc" --nimcache:"$nimcache_dir")
  else
    echo "FATAL: unsupported host C compiler wrapper: $nim_host_cc" >&2
    exit 3
  fi
fi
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

ah_preseed_koch_boot_dependencies
ah_phase_begin koch-boot
"$koch_bin" boot -d:release --skipUserCfg --skipParentCfg --hints:off "${nim_cc_flags[@]}"
ah_phase_end

# --- Phase 5: koch tools --------------------------------------------------

ah_preseed_koch_tools_dependencies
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
