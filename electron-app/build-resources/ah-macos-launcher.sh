#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# macOS stable CLI launcher. The app bundle is package source; long-running
# daemons and session runners execute from the activated support-directory
# payload selected by current/current.json.

set -eu

store="${AH_ACTIVATION_STORE:-${HOME}/Library/Application Support/Agent Harbor}"

if [ -x "${store}/current/bin/ah" ]; then
  exec "${store}/current/bin/ah" "$@"
fi

if [ -f "${store}/current.json" ]; then
  current_version="$(
    sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
      "${store}/current.json" | head -n 1
  )"
  if [ -n "${current_version:-}" ] && [ -x "${store}/versions/${current_version}/bin/ah" ]; then
    exec "${store}/versions/${current_version}/bin/ah" "$@"
  fi
fi

resources_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
if [ -x "${resources_dir}/cli/ah" ]; then
  exec "${resources_dir}/cli/ah" "$@"
fi

printf 'agent-harbor launcher: no activated or bundled ah payload found\n' >&2
exit 127
