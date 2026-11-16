#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Run a command (electron-builder) with its Windows toolsets taken from the
# Reprobuild store instead of downloaded.
#
# Usage: electron-builder-windows-toolsets.sh <command> [args...]
#
# electron-builder does not look at PATH for its Windows tools. electron-builder
# 25 read them from `<cache>/<name>/<name>-<version>/`, which this script used
# to populate with junctions. electron-builder 26 caches downloads as
# `<cache>/<release>/<file stem>-<URL hash>/` with a state file of its own, and
# names the toolsets through environment variables instead
# (app-builder-lib out/toolsets/windows.js; specs/Packaging.md § "The AppImage
# runtime and the electron-builder toolset", Other platforms):
#
#   ELECTRON_BUILDER_NSIS_DIR           electron-builder-nsis (nsis-3.0.4.1):
#                                       Bin/makensis.exe, run with
#                                       NSISDIR=<dir>, and elevate.exe
#   ELECTRON_BUILDER_NSIS_RESOURCES_DIR electron-builder-nsis-resources
#                                       (nsis-resources-3.4.1): plugins/
#   SIGNTOOL_PATH                       electron-builder-win-code-sign
#                                       (winCodeSign-2.6.0):
#                                       windows-10/x64/signtool.exe, the one
#                                       the default toolset ("0.0.0") picks
#
# 26.18.1 has no variable for WiX: its MSI target downloads
# wix-4.0.0.5512.2.7z into ELECTRON_BUILDER_CACHE and checks it against the
# SHA-256 built into MsiTarget.js. Its 7-Zip (`7zip@1.0.0`) is downloaded the
# same way unless ELECTRON_BUILDER_7ZIP_PATH names one.
#
# The activated environment publishes every realized package's prefix as
# `REPRO_PREFIX_<PACKAGE>` (repro.nim's `uses:` declares the three), so this
# reads the answer instead of deriving it. A prefix that is set but lacks the
# file electron-builder will look for is an error. A prefix that is unset (a
# shell outside `repro exec`, or a host the package is not realized for) is
# reported, and electron-builder then downloads that toolset itself and checks
# it against the SHA-256 built into it, as electron-builder 25 did whenever
# its cache had not been populated.
set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: electron-builder-windows-toolsets.sh <command> [args...]" >&2
  exit 2
fi

failed=0
# use_prefix <variable to export> <REPRO_PREFIX variable> <required file>
#   [<path below the prefix to export>]
use_prefix() {
  local target="$1" var="$2" required="$3" below="${4:-}"
  local prefix="${!var:-}"
  if [[ -z "${prefix}" ]]; then
    echo "electron-builder-windows-toolsets: ${var} is unset; electron-builder" \
      "will download that toolset and check it itself" >&2
    return 0
  fi
  if [[ ! -e "${prefix}/${required}" ]]; then
    echo "electron-builder-windows-toolsets: ${var} points at ${prefix}," \
      "which has no ${required}" >&2
    failed=1
    return 0
  fi
  export "${target}=${prefix}${below:+/${below}}"
}

use_prefix ELECTRON_BUILDER_NSIS_DIR REPRO_PREFIX_ELECTRON_BUILDER_NSIS \
  Bin/makensis.exe
use_prefix ELECTRON_BUILDER_NSIS_RESOURCES_DIR \
  REPRO_PREFIX_ELECTRON_BUILDER_NSIS_RESOURCES plugins
use_prefix SIGNTOOL_PATH REPRO_PREFIX_ELECTRON_BUILDER_WIN_CODE_SIGN \
  windows-10/x64/signtool.exe windows-10/x64/signtool.exe
if [[ "${failed}" -ne 0 ]]; then
  exit 2
fi
exec "$@"
