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

# The bundle is found from this file's own place, so follow $0 through every
# symbolic link first: the Homebrew cask links `ah` to this file, and a link
# may be relative or point to another link. `readlink` without -f, which older
# macOS lacks; at most 32 links, as a cycle has no end. A bare name is a file
# in the current folder when there is one, as the shell opened it, and
# otherwise the one found on PATH.
self="$0"
case "${self}" in
*/*) ;;
*)
  if [ ! -e "${self}" ]; then
    self="$(command -v -- "${self}")" || self="$0"
  fi
  ;;
esac
links=0
while [ -L "${self}" ]; do
  links=$((links + 1))
  if [ "${links}" -gt 32 ]; then
    printf 'agent-harbor launcher: too many symbolic links from %s\n' "$0" >&2
    exit 127
  fi
  target="$(readlink -- "${self}")"
  case "${target}" in
  /*) self="${target}" ;;
  *) self="$(dirname -- "${self}")/${target}" ;;
  esac
done

resources_dir="$(CDPATH= cd -P -- "$(dirname -- "${self}")/.." && pwd)"
if [ -x "${resources_dir}/cli/ah" ]; then
  exec "${resources_dir}/cli/ah" "$@"
fi

printf 'agent-harbor launcher: no activated or bundled ah payload found\n' >&2
exit 127
