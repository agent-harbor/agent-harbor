#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The program an AppImage's AppRun starts. afterPack.cjs installs this script
# under the Linux executable's name and renames the Electron executable beside
# it to "<name>.bin" (specs/Agent-Harbor-GUI.md § "Background Process Login
# Start From an AppImage", Option 1).
#
# `<image> --background-process [ARGS...]`, the login registration of an
# AppImage, starts the bundled Background Process from the image without
# starting Electron. Every other start reaches Electron with its arguments
# unchanged. The .deb and .rpm ship this script too; nothing registers the
# flag there.

# readlink -f: a .deb or .rpm starts this through a symlink in /usr/bin.
self=$(readlink -f -- "$0") || exit 1
here=$(dirname -- "$self") || exit 1
if [ "${1-}" = --background-process ]; then
  shift
  # Only the login start needs it (fact A13); the app the Background Process
  # opens must not inherit it.
  unset APPIMAGELAUNCHER_DISABLE
  if [ -n "${APPIMAGE-}" ]; then
    export AH_BACKGROUND_APP_BIN="$APPIMAGE"
  fi
  export AH_BACKGROUND_AH_BIN="$here/resources/cli/ah"
  exec "$here/resources/cli/ah-background" "$@"
fi
exec "$self.bin" "$@"
