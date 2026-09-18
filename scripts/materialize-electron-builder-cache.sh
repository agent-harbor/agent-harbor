#!/usr/bin/env bash
# Populate ELECTRON_BUILDER_CACHE from the Reprobuild store.
#
# electron-builder does not look at PATH. Its MSI and NSIS targets resolve
# four archives through `getBinFromUrl`, which reads
# `<cache>/<name>/<name>-<version>/` and DOWNLOADS the archive when that
# directory is absent. Measured on Windows: an empty cache costs four
# downloads and 9.8 MB; a populated one costs none.
#
# So the four packages are realized by the dev env, and this script links
# each realized prefix into the layout electron-builder expects. Junctions
# rather than copies: the trees total ~50 MB and the store already holds
# them, and a junction keeps the content-addressed original as the single
# source of truth.
#
# Locating a realized prefix
# --------------------------
# There is no helper that resolves a declared package to its prefix, so this
# searches PATH for a file each package is known to contain. That works
# because a realized prefix contributes the directory CONTAINING its
# declared `executablePath`:
#
#   wix                                candle.exe          at the prefix root
#   electron-builder-nsis              Bin/makensis.exe    -> parent of Bin
#   electron-builder-nsis-resources    plugins/x86-unicode/nsis7z.dll
#   electron-builder-win-code-sign     windows-10/x64/signtool.exe
#
# The last two have no program in them and no program near them, which is
# why this cannot simply use `command -v`.
set -euo pipefail

cache="${ELECTRON_BUILDER_CACHE:-}"
if [[ -z "${cache}" ]]; then
  echo "materialize-electron-builder-cache: ELECTRON_BUILDER_CACHE is unset." >&2
  echo "  The dev env sets it; run this inside 'repro exec'." >&2
  exit 2
fi

# Find the directory on PATH that holds $1, then walk up $2 levels.
find_prefix() {
  local needle="$1" up="$2" dir candidate
  local IFS=':'
  for dir in ${PATH}; do
    [[ -n "${dir}" ]] || continue
    candidate="${dir}/${needle}"
    if [[ -e "${candidate}" ]]; then
      local prefix="${dir}"
      local i
      for ((i = 0; i < up; i++)); do
        prefix="$(dirname "${prefix}")"
      done
      printf '%s\n' "${prefix}"
      return 0
    fi
  done
  return 1
}

link_entry() {
  local group="$1" dirname="$2" prefix="$3"
  local target="${cache}/${group}/${dirname}"
  if [[ -e "${target}" ]]; then
    return 0
  fi
  mkdir -p "${cache}/${group}"
  # A directory junction needs no privilege on Windows; a symlink does.
  if command -v cmd.exe >/dev/null 2>&1; then
    cmd.exe //c mklink //J "$(cygpath -w "${target}")" \
      "$(cygpath -w "${prefix}")" >/dev/null
  else
    ln -s "${prefix}" "${target}"
  fi
  echo "  linked ${group}/${dirname}"
}

missing=0
try_link() {
  local group="$1" dirname="$2" needle="$3" up="$4" prefix
  if prefix="$(find_prefix "${needle}" "${up}")"; then
    link_entry "${group}" "${dirname}" "${prefix}"
  else
    echo "materialize-electron-builder-cache: no prefix on PATH contains ${needle}" >&2
    echo "  Is the package declared in repro.nim's uses: block?" >&2
    missing=1
  fi
}

echo "materializing ${cache}"
try_link wix  wix-4.0.0.5512.2       "candle.exe"                       0
try_link nsis nsis-3.0.4.1           "makensis.exe"                     1
try_link nsis nsis-resources-3.4.1   "nsis7z.dll"                       2
try_link winCodeSign winCodeSign-2.6.0 "signtool.exe"                   2

exit "${missing}"
