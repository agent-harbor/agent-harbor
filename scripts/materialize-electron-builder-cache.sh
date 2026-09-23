#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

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
# The activated environment publishes every realized package's prefix as
# `REPRO_PREFIX_<PACKAGE>`, so this reads the answer instead of deriving it.
# It used to search PATH for a file each package was known to contain and
# then walk up a hard-coded number of directories — which was necessary
# because two of these four packages contain no program anywhere
# (`electron-builder-nsis-resources` is an NSIS plugin tree,
# `electron-builder-win-code-sign` is a signing bundle nested two levels
# down), so `command -v` could not find them at all. That encoded each
# package's internal layout here, where an upstream repackaging would have
# broken it silently.
set -euo pipefail

cache="${ELECTRON_BUILDER_CACHE:-}"
if [[ -z "${cache}" ]]; then
  echo "materialize-electron-builder-cache: ELECTRON_BUILDER_CACHE is unset." >&2
  echo "  The dev env sets it; run this inside 'repro exec'." >&2
  exit 2
fi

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
  local group="$1" dirname="$2" var="$3"
  local prefix="${!var:-}"
  if [[ -z "${prefix}" ]]; then
    echo "materialize-electron-builder-cache: ${var} is unset" >&2
    echo "  Is the package declared in repro.nim's uses: block?" >&2
    missing=1
    return
  fi
  if [[ ! -d "${prefix}" ]]; then
    echo "materialize-electron-builder-cache: ${var} points at ${prefix}," \
      "which is not a directory" >&2
    missing=1
    return
  fi
  link_entry "${group}" "${dirname}" "${prefix}"
}

echo "materializing ${cache}"
try_link wix wix-4.0.0.5512.2 REPRO_PREFIX_WIX
try_link nsis nsis-3.0.4.1 REPRO_PREFIX_ELECTRON_BUILDER_NSIS
try_link nsis nsis-resources-3.4.1 \
  REPRO_PREFIX_ELECTRON_BUILDER_NSIS_RESOURCES
try_link winCodeSign winCodeSign-2.6.0 REPRO_PREFIX_ELECTRON_BUILDER_WIN_CODE_SIGN

exit "${missing}"
