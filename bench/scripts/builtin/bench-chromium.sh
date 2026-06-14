#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Built-in benchmark: Chromium build of one or more targets.
#
# Chromium's source tree is ~30 GB and a release build takes hours, so the
# default (single-target) run targets a single small binary (`base_unittests`)
# and uses `--no-history` to keep the gclient sync time bounded. Set
# AH_BENCH_CHROMIUM_TARGETS to a comma-separated list to drive the ensemble
# variant used by `just bench-chromium-multi` (chrome + content_shell +
# mini_installer + chromedriver) — each target becomes its own
# `build-<target>` phase so the harness can attribute incremental cost
# per target.
#
# Expect:
#   - default (base_unittests):   30–90 min + ~50 GB disk per worktree
#   - ensemble (4 chrome targets): 2–5 h    + ~80–150 GB disk per worktree
#
# The bench harness clones a small "starter" repo that just contains
# depot_tools (see bench/projects.toml: chromium-build / chromium-multi-target).
# We bootstrap depot_tools, run `fetch chromium`, `gclient runhooks`,
# `gn gen`, and `autoninja` for each chosen target.
#
# Phases:
#   1. depot-tools-bootstrap   one-time CIPD + bundled-Python seed,
#                              git.bat regeneration on Windows
#   2. fetch                   `fetch --nohooks --no-history chromium`
#   3. runhooks                `gclient runhooks`  (clang, sysroot, Win SDK glue, …)
#   4. gn-gen                  `gn gen out/Release --args=...`
#   5+. build (single mode) or build-<target> (multi-target) phases
#
# Snapshots between phases via lib-ah-snapshot.sh.
#
# Tunables (env vars, all optional):
#   AH_BENCH_CHROMIUM_TARGET    single ninja target (default: base_unittests)
#   AH_BENCH_CHROMIUM_TARGETS   comma-separated ensemble; wins over TARGET
#   AH_BENCH_CHROMIUM_OUT_ARGS  gn args override
#                               (default: is_debug=false symbol_level=1
#                                use_remoteexec=false treat_warnings_as_errors=false)
#   AH_BENCH_NPROC              autoninja `-j` override (default: ninja autodetect)
#   DEPOT_TOOLS_WIN_TOOLCHAIN   set to 0 to use the host MSVC instead of the
#                               Google-internal toolchain (recommended on
#                               non-Google machines; this script defaults it).
#   DEPOT_TOOLS_UPDATE          0 (default) skips depot_tools auto-update so
#                               the bench pin is honoured and the Windows
#                               scoop / git.bat regeneration race is avoided.
#
# NOTE: This script intentionally favours a *complete* recreation of the
# Chromium build flow over a minimum viable shell. If a real benchmark run
# is wanted but the disk/time budget is too tight, set AH_BENCH_CHROMIUM_TARGET
# to a smaller subtree (e.g. `base` for just the base/ library, or `gn` for
# just the generator itself).

set -euo pipefail

# Suppress lib-ah-snapshot.sh's per-phase `du -sb .` measurement. Chromium's
# fetch leaves ~30 GB and 4M+ files in the working tree, and a single
# `du -sb` over that tree takes 4–6 minutes — longer than depot-tools-
# bootstrap, gn-gen, runhooks, and the smaller build phases combined.
# The per-phase delta isn't load-bearing for this benchmark (the major
# disk-cost transitions are fetch + each build-<target>, both of which
# autoninja / gclient report directly in their own output). Users who
# want the figures can re-enable explicitly via `AH_BENCH_PHASE_DISK=1`.
export AH_BENCH_PHASE_DISK="${AH_BENCH_PHASE_DISK:-0}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
. "$SCRIPT_DIR/lib-ah-snapshot.sh"

repo_root=$(pwd)
echo "Chromium build benchmark in: $repo_root"

# Detect Windows so we can pick the right shell wrappers for depot_tools.
case "$(uname -s 2>/dev/null || echo Windows)" in
MINGW* | MSYS* | CYGWIN* | Windows*) is_windows=1 ;;
*) is_windows=0 ;;
esac

# Windows-only precondition: long path support must be enabled.
#
# Chromium's runhooks step bootstraps gsutil by extracting a zip whose
# internal test-data tree contains relative paths well over 200 characters
# (e.g. external_bin/gsutil/<tmp>/d/gsutil/third_party/google-auth-library-
# python/tests/data/<...>.json). Combined with even a moderate base path
# under tmp/bench-runtime, the absolute path easily exceeds Windows'
# legacy 260-character MAX_PATH limit and Python's zipfile.extractall
# throws FileNotFoundError without the `\\?\` prefix. The fix is the
# system-wide LongPathsEnabled policy under HKLM\SYSTEM\CurrentControlSet\
# Control\FileSystem, which is also documented as a chromium-build
# prerequisite in upstream's windows_build_instructions.md.
#
# We surface this *before* spending hours of fetch / runhooks wall-clock
# only to die during a deep zip extract.
if [ "$is_windows" = "1" ]; then
  _lpe=$(powershell.exe -NoProfile -Command \
    "(Get-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\FileSystem' -Name LongPathsEnabled -ErrorAction SilentlyContinue).LongPathsEnabled" \
    2>/dev/null | tr -d '\r\n[:space:]')
  if [ "${_lpe:-0}" != "1" ]; then
    echo "FATAL: Windows long path support is disabled (HKLM\\SYSTEM\\CurrentControlSet\\Control\\FileSystem\\LongPathsEnabled != 1)." >&2
    echo "       Chromium's runhooks step requires it — without it, gsutil's bootstrap zip extract fails on the first deeply-nested test-data file." >&2
    echo "       Enable from an elevated PowerShell:" >&2
    echo "         Set-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\FileSystem' -Name LongPathsEnabled -Value 1 -Type DWord" >&2
    echo "       New processes pick this up immediately; no reboot needed. Re-run the bench afterwards." >&2
    exit 6
  fi
fi

# Target selection.
#
# Two env vars drive the target list, in priority order:
#
#   AH_BENCH_CHROMIUM_TARGETS   comma-separated list of ninja targets. When set,
#                               each target gets its own build-<target> phase so
#                               the harness can attribute incremental build cost
#                               per target. Use this for the "ambitious" ensemble
#                               build (e.g. chrome,content_shell,mini_installer,
#                               chromedriver).
#
#   AH_BENCH_CHROMIUM_TARGET    single target (legacy / sanity build). Produces
#                               one `build` phase. Default: base_unittests.
#
# If both are set, AH_BENCH_CHROMIUM_TARGETS wins.
if [ -n "${AH_BENCH_CHROMIUM_TARGETS:-}" ]; then
  # Split on comma into the array `targets`. Strip surrounding whitespace so
  # `chrome, content_shell` is tolerated. Skip empty entries from leading or
  # trailing commas.
  IFS=',' read -r -a _raw_targets <<<"$AH_BENCH_CHROMIUM_TARGETS"
  targets=()
  for t in "${_raw_targets[@]}"; do
    t="${t# }"
    t="${t% }"
    [ -n "$t" ] && targets+=("$t")
  done
  if [ ${#targets[@]} -eq 0 ]; then
    echo "FATAL: AH_BENCH_CHROMIUM_TARGETS is set but contains no usable target names." >&2
    exit 2
  fi
else
  targets=("${AH_BENCH_CHROMIUM_TARGET:-base_unittests}")
fi
gn_args="${AH_BENCH_CHROMIUM_OUT_ARGS:-is_debug=false symbol_level=1 use_remoteexec=false treat_warnings_as_errors=false}"
echo "Targets: ${targets[*]}"
echo "GN args: $gn_args"

# On non-Google hosts, depot_tools' bundled MSVC is unavailable. Force the
# local toolchain.
export DEPOT_TOOLS_WIN_TOOLCHAIN="${DEPOT_TOOLS_WIN_TOOLCHAIN:-0}"

# Help chromium's `src/build/vs_toolchain.py` find VS 2022 BuildTools.
#
# vs_toolchain.py's MSVC_LOCATION table assumes VS 2022 lives under
# %ProgramFiles% (the 64-bit "C:\Program Files"). On dev boxes where the
# user installed VS 2022 BuildTools to the legacy x86 location
# (C:\Program Files (x86)\Microsoft Visual Studio\2022\<edition>) — the
# default for older installer media and what `winget install
# Microsoft.VisualStudio.2022.BuildTools` produces on some hosts — the
# auto-detection raises "No supported Visual Studio can be found".
# Probing both Program Files trees and exporting `vs2022_install` makes
# vs_toolchain.py honour the actual install path without requiring the
# user to set the env var globally.
if [ "$is_windows" = "1" ] && [ -z "${vs2022_install:-}" ]; then
  for _pf in "C:/Program Files" "C:/Program Files (x86)"; do
    for _edition in BuildTools Enterprise Professional Community Preview Insiders; do
      _candidate="$_pf/Microsoft Visual Studio/2022/$_edition"
      if [ -d "$_candidate/VC" ]; then
        export vs2022_install="$_candidate"
        echo "Detected VS 2022 install: $vs2022_install"
        break 2
      fi
    done
  done
  if [ -z "${vs2022_install:-}" ]; then
    echo "WARNING: VS 2022 not found under Program Files or Program Files (x86). gn-gen will likely fail with 'No supported Visual Studio can be found' — install VS 2022 BuildTools or point vs2022_install at the actual install root." >&2
  fi
fi

# Chromium's `vs_toolchain.py copy_dlls` step copies dbghelp.dll out of
# the Windows SDK Debugging Tools subdir to the build output. The
# Debugging Tools are an OPTIONAL Windows 10/11 SDK feature that's not
# selected by the default SDK installer; chromium's build fails at gn-gen
# with "dbghelp.dll not found in <SDK>\Debuggers\x64\dbghelp.dll" if it
# wasn't enabled. Detect this here so the user doesn't burn the runhooks
# wall-clock only to fail at gn-gen. Probe both Program Files trees: SDK
# install location follows the same x64/x86 split as VS itself.
if [ "$is_windows" = "1" ]; then
  _dbg_found=0
  for _kits_root in "C:/Program Files (x86)/Windows Kits/10/Debuggers" "C:/Program Files/Windows Kits/10/Debuggers"; do
    if [ -f "$_kits_root/x64/dbghelp.dll" ]; then
      _dbg_found=1
      break
    fi
  done
  if [ "$_dbg_found" = "0" ]; then
    echo "FATAL: Windows SDK 'Debugging Tools for Windows' feature is not installed (dbghelp.dll missing from <Windows Kits>\\10\\Debuggers\\x64\\)." >&2
    echo "       Chromium's gn-gen calls vs_toolchain.py copy_dlls which needs this." >&2
    echo "       Install via one of:" >&2
    echo "         winget install Microsoft.WindowsSDK.10.0.26100 --override \"/features OptionId.DebuggingTools\"" >&2
    echo "       or rerun the Windows SDK installer (sdksetup.exe) and tick 'Debugging Tools for Windows'." >&2
    echo "       (Also available via the VS Installer → Modify → Individual components → 'Debugging Tools for Windows'.)" >&2
    exit 7
  fi
fi

# MSVC ATL (Active Template Library) headers — `base/win/atl_throw.h`
# includes <atldef.h>. ATL is an OPTIONAL VS BuildTools component that's
# not in the default "Desktop development with C++" workload; without it
# every chromium target that pulls in win/atl_throw.h fails at compile
# with "fatal error: 'atldef.h' file not found". The component lives at
# <VS root>\VC\Tools\MSVC\<msvc-version>\atlmfc\include\atldef.h.
if [ "$is_windows" = "1" ] && [ -n "${vs2022_install:-}" ]; then
  _atl_found=0
  # Convert vs2022_install (which we may have stored with / separators)
  # to a POSIX-style path for the loop below.
  _vs_root_posix="${vs2022_install//\\//}"
  if compgen -G "$_vs_root_posix/VC/Tools/MSVC/*/atlmfc/include/atldef.h" >/dev/null 2>&1; then
    _atl_found=1
  fi
  if [ "$_atl_found" = "0" ]; then
    echo "FATAL: MSVC ATL (Active Template Library) headers not installed under $vs2022_install\\VC\\Tools\\MSVC\\<ver>\\atlmfc\\include\\atldef.h." >&2
    echo "       Chromium's base/win/atl_throw.h pulls in <atldef.h>; without ATL the build fails on every TU that links base." >&2
    echo "       Install via the Visual Studio Installer:" >&2
    echo "         & 'C:\\Program Files (x86)\\Microsoft Visual Studio\\Installer\\setup.exe' modify \\" >&2
    echo "           --installPath '$vs2022_install' \\" >&2
    echo "           --add Microsoft.VisualStudio.Component.VC.ATL \\" >&2
    echo "           --quiet --norestart" >&2
    echo "       Or interactively: VS Installer → Modify → Individual components → 'C++ ATL for latest v143 build tools (x86 & x64)'." >&2
    exit 8
  fi
fi
# Disable depot_tools' own auto-update by default during a benchmark run.
# Reasons:
#   1. Reproducibility: the harness pins depot_tools to a specific commit;
#      letting it self-update mid-run changes the version we're measuring.
#   2. Reliability on Windows: depot_tools' bootstrap.py walks PATH for a
#      `git.exe` outside depot_tools and traverses up to a directory literally
#      named "git", which mishandles scoop's "git/<version>/cmd/git.exe"
#      layout and produces a stub `git.bat` pointing at the non-existent
#      "git/cmd/git.exe". Letting auto-update regenerate that stub on every
#      depot_tools command invocation breaks the entire fetch / runhooks /
#      build chain. We do an explicit one-time bootstrap below and then
#      overwrite git.bat with a working stub for the rest of the run.
export DEPOT_TOOLS_UPDATE="${DEPOT_TOOLS_UPDATE:-0}"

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
  # depot_tools on Windows wraps everything in .bat files. We invoke them
  # directly via Git Bash's Win32 launcher rather than `cmd //c "..."`
  # because MSYS2 escapes embedded double-quotes when building the cmd /c
  # command string, which mangles any later `--args="..."`-style argument:
  # cmd sees backslash-quote literals, the .bat passes them verbatim via
  # %*, and gn.exe's MSVC-CRT argv parser then splits the value on internal
  # spaces because the outer quotes are no longer quote tokens. Direct
  # invocation lets MSYS2's Win32 spawner handle the argv-roundtripping
  # correctly — verified against `arg=[<a b>]` echo .bats with
  # `gn gen "--args=foo bar"`.
  #
  # Pin auto-update off (see DEPOT_TOOLS_UPDATE above) and explicitly
  # touch the kill-switch file too, so any cipd_bin_setup / bootstrap
  # call that ignores the env var (some sub-scripts do) still bails out.
  touch "$depot_tools_dir/.disable_auto_update"
  # One-time CIPD + bundled-Python bootstrap. depot_tools downloads its
  # own Python bundle and CIPD client into this directory on first use;
  # without this, vpython3.bat / gclient.py / fetch.py have nothing to
  # run on. We swallow the rc and emit diagnostics rather than aborting:
  # the bundle may have been seeded by a previous run, in which case
  # the script-internal "system cannot find the path specified" chatter
  # is harmless.
  "$depot_tools_dir/cipd_bin_setup.bat" >/dev/null 2>&1 || true
  "$depot_tools_dir/bootstrap/win_tools.bat" >/dev/null 2>&1 || true
  # Overwrite depot_tools' generated git.bat with a stub that just forwards
  # to the system git.exe. depot_tools' bootstrap.py's PATH-walk-then-
  # _traverse_to_git_root logic produces a broken stub for scoop's
  # versioned layout ("scoop\apps\git\<version>\..." → walks up to
  # "scoop\apps\git\" → writes "scoop\apps\git\cmd\git.exe" which does
  # not exist). With DEPOT_TOOLS_UPDATE=0 above, this stub survives for
  # the rest of the run.
  #
  # `command -v git.exe` is the right resolver here: depot_tools' wrapper
  # is named `git.bat`, so requiring the `.exe` extension naturally skips
  # it without an explicit substring filter and yields the first real git
  # binary on PATH (Git Bash's mingw64\git.exe on a typical dev box).
  #
  # We prefer Git for Windows' `cmd\git.exe` over `mingw64\bin\git.exe`
  # when both are present: the `cmd\git.exe` shim sets up the DLL
  # search path so child invocations of git's helper tools (git-ls-files,
  # git-rev-list, …) find their dependent DLLs. Calling `mingw64\bin\
  # git.exe` directly out of a depot_tools sub-script context observed
  # to hit `STATUS_DLL_INIT_FAILED` (0xC0000142) on `git ls-files` during
  # `gclient sync` of nested submodules.
  _real_git="$(command -v git.exe 2>/dev/null)"
  if [ -n "$_real_git" ]; then
    # If the resolved path is under .../mingw64/bin, try to substitute
    # the sibling cmd\git.exe — Git for Windows' "frontend" git that
    # configures the runtime environment correctly. Falls back to the
    # original mingw64 path if no cmd sibling exists.
    case "$_real_git" in
    */mingw64/bin/git.exe | */mingw64/bin/git)
      _git_root="${_real_git%/mingw64/bin/git.exe}"
      _git_root="${_git_root%/mingw64/bin/git}"
      if [ -x "$_git_root/cmd/git.exe" ]; then
        _real_git="$_git_root/cmd/git.exe"
      fi
      ;;
    esac
  fi
  if [ -n "$_real_git" ] && [ -x "$_real_git" ]; then
    _real_git_win=$(cygpath -w "$_real_git")
    # Heredoc with literal $ so cmd's %~dp0 / %* don't get expanded by bash.
    cat >"$depot_tools_dir/git.bat" <<EOF
@echo off
setlocal
if not defined EDITOR set EDITOR=notepad
set "NoDefaultCurrentDirectoryInExePath=1"
"$_real_git_win" %*
EOF
    echo "Re-wrote depot_tools/git.bat → $_real_git_win"
  else
    echo "WARNING: could not find a working git.exe on PATH; depot_tools' bootstrap-generated git.bat (which may be broken on scoop / versioned-layout systems) will be used as-is" >&2
  fi
  # Sanity probe: confirm that depot_tools' gclient.py is at least invokable.
  # Use `gclient help` (a real subcommand) instead of `--version` because
  # gclient.py exits non-zero on `--version` (it doesn't recognise the
  # flag and prints help). `gclient help` exits zero on success.
  "$depot_tools_dir/gclient.bat" help >/dev/null 2>&1 || true
else
  "$depot_tools_dir/gclient" --version || true
fi
ah_phase_end

# Resolve the right invocation for each depot_tools command. Invoke the
# .bat / shell wrapper directly so bash's "$@" preserves each argument
# verbatim — including the `--args="..."` payload that gn gen needs.
if [ "$is_windows" = "1" ]; then
  GCLIENT() { "$depot_tools_dir/gclient.bat" "$@"; }
  FETCH() { "$depot_tools_dir/fetch.bat" "$@"; }
  GN() { "$depot_tools_dir/gn.bat" "$@"; }
  AUTONINJA() { "$depot_tools_dir/autoninja.bat" "$@"; }
else
  GCLIENT() { "$depot_tools_dir/gclient" "$@"; }
  FETCH() { "$depot_tools_dir/fetch" "$@"; }
  GN() { "$depot_tools_dir/gn" "$@"; }
  AUTONINJA() { "$depot_tools_dir/autoninja" "$@"; }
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

# --- Phase 5+: build (one phase per target) -------------------------------
#
# Single-target mode (the only mode before the multi-target ensemble was
# added) keeps a single `build` phase name for back-compat with existing
# bench result JSON. Multi-target mode emits one `build-<target>` phase
# per target so the harness reports each target's incremental cost.

if [ ${#targets[@]} -eq 1 ]; then
  phase_label="build"
else
  phase_label="build-multi"
fi

for t in "${targets[@]}"; do
  if [ ${#targets[@]} -eq 1 ]; then
    ah_phase_begin "$phase_label"
  else
    # Sanitize target name into a phase-safe slug. ninja allows ':' and '/'
    # in target names (e.g. //chrome:chrome) but the harness's analyze
    # regex assumes word-friendly phase names.
    slug="${t//[^A-Za-z0-9_.-]/_}"
    ah_phase_begin "build-$slug"
  fi
  (
    cd "$src_dir"
    if [ -n "${AH_BENCH_NPROC:-}" ]; then
      AUTONINJA -j "$AH_BENCH_NPROC" -C out/Release "$t"
    else
      AUTONINJA -C out/Release "$t"
    fi
  )
  ah_phase_end
done

# --- Sanity probe ---------------------------------------------------------
#
# Walk every requested target and confirm the corresponding build output
# exists. Some targets (mini_installer) drop a non-.exe file; some are
# group targets without a single binary. We treat a missing output as a
# warning rather than a hard failure so a single edge-case target doesn't
# blank the whole multi-build measurement.

case "$(uname -s 2>/dev/null || echo Windows)" in
MINGW* | MSYS* | CYGWIN* | Windows*) target_suffix=".exe" ;;
*) target_suffix="" ;;
esac

probe_failed=0
for t in "${targets[@]}"; do
  candidate="$src_dir/out/Release/${t}${target_suffix}"
  # mini_installer produces mini_installer.exe; chrome → chrome.exe;
  # content_shell → content_shell.exe; chromedriver → chromedriver.exe.
  # If none of those exist, also probe the bare target name (no suffix)
  # for non-executable / group-target cases.
  if [ -e "$candidate" ]; then
    size=$(stat -c '%s' "$candidate" 2>/dev/null || stat -f '%z' "$candidate" 2>/dev/null || echo '?')
    echo "Built target: $candidate ($size bytes)"
  elif [ -e "$src_dir/out/Release/$t" ]; then
    echo "Built target: $src_dir/out/Release/$t (no $target_suffix variant)"
  else
    echo "WARNING: target binary for '$t' missing at $candidate — ninja reported success but no file?" >&2
    probe_failed=1
  fi
done

if [ "$probe_failed" = "1" ]; then
  echo "Chromium benchmark: SUCCESS (with sanity-probe warnings, see above)"
else
  echo "Chromium benchmark: SUCCESS"
fi
