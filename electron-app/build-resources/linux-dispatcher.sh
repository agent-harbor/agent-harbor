#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The program an AppImage's AppRun starts. afterPack.cjs installs this script
# under the Linux executable's name and renames the Electron executable beside
# it to "<name>.bin" (specs/Agent-Harbor-GUI.md § "Background Process Login
# Start From an AppImage", Option 1).
#
# `<image> [--no-sandbox] --background-process [ARGS...]`, the login registration of an
# AppImage, starts the bundled Background Process from the image without
# starting Electron. Every other start reaches Electron with its arguments
# unchanged. The .deb and .rpm ship this script too; nothing registers the
# flag there.

# readlink -f: a .deb or .rpm starts this through a symlink in /usr/bin.
self=$(readlink -f -- "$0") || exit 1
here=$(dirname -- "$self") || exit 1
# electron-builder 26's AppRun runs `"$BIN" --no-sandbox "$@"` when no
# argument is --no-sandbox and `unshare -Ur true` fails, as it does where
# unprivileged user namespaces are restricted (Ubuntu since 23.10;
# specs/Agent-Harbor-GUI.md fact D6, change 5). So the login start can arrive
# as `--no-sandbox --background-process`; both flags are removed. In any other
# position --no-sandbox, like --background-process, is Electron's.
background=
if [ "${1-}" = --background-process ]; then
  background=1
  shift
elif [ "${1-}" = --no-sandbox ] && [ "${2-}" = --background-process ]; then
  background=1
  shift 2
fi
if [ -n "$background" ]; then
  # Only the login start needs these: APPIMAGELAUNCHER_DISABLE keeps
  # AppImageLauncher's dialog away (fact A13) and APPIMAGE_SILENT_INSTALL
  # AppRun's licence dialog (fact A15). The app the Background Process opens
  # must not inherit them, so it runs AppRun's licence check like every other
  # start. APPIMAGE_EXTRACT_AND_RUN and NO_CLEANUP stay (rule 6): that app
  # extracts too, and must not remove a directory another start runs from.
  unset APPIMAGELAUNCHER_DISABLE APPIMAGE_SILENT_INSTALL
  # Rule 6: the runtime extracted the image under a private TMPDIR; the
  # Background Process and the programs it starts get back the TMPDIR they
  # would have had. An empty value means there was none.
  if [ -n "${AH_BACKGROUND_OUTER_TMPDIR+set}" ]; then
    if [ -n "$AH_BACKGROUND_OUTER_TMPDIR" ]; then
      export TMPDIR="$AH_BACKGROUND_OUTER_TMPDIR"
    else
      unset TMPDIR
    fi
    unset AH_BACKGROUND_OUTER_TMPDIR
  fi
  if [ -n "${APPIMAGE-}" ]; then
    export AH_BACKGROUND_APP_BIN="$APPIMAGE"
  fi
  export AH_BACKGROUND_AH_BIN="$here/resources/cli/ah"
  exec "$here/resources/cli/ah-background" "$@"
fi
exec "$self.bin" "$@"
