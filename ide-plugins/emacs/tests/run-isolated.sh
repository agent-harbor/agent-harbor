#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run the Emacs plugin's ERT tests in batch Emacs:
#
#   ide-plugins/emacs/tests/run-isolated.sh [TEST_FILE...]
#
# With no argument it runs every tests/*-test.el. `emacs -Q --batch` already
# skips the user's init files; this also points HOME and the XDG base
# directories into a temporary root, removed on exit, so nothing a test or a
# library it loads writes can reach the real ones (the Neovim tests' runner,
# ide-plugins/nvim/tests/run-isolated.sh, does the same).
#
# AH_TEST_EMACS overrides the binary (default `emacs`). Test logs go to the
# caller's TMPDIR, outside the root, so they survive it.
set -euo pipefail

tests_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
plugin_dir="$(dirname "$tests_dir")"
emacs_bin="${AH_TEST_EMACS:-emacs}"

if [ "$#" -eq 0 ]; then
  set -- "$tests_dir"/*-test.el
fi

root="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/ah-ide-test.XXXXXX")" && pwd -P)"

# Emacs runs as a background child, not through `exec`: the EXIT trap must
# run to remove the root, and a SIGTERM or SIGINT to this script is forwarded
# to Emacs and waited for before the root it runs in is removed.
child=""
remove_root() {
  rm -rf "$root"
}
on_signal() {
  local signal="$1"
  if [ -n "$child" ]; then
    kill "-$signal" "$child" 2>/dev/null || true
    wait "$child" 2>/dev/null || true
  fi
  trap - EXIT "$signal"
  remove_root
  kill "-$signal" "$$"
}
trap remove_root EXIT
trap 'on_signal TERM' TERM
trap 'on_signal INT' INT
mkdir -p "$root/home" "$root/config" "$root/data" "$root/state" "$root/cache"
export AH_IDE_TEST_ISOLATED="$root"
export HOME="$root/home"
export XDG_CONFIG_HOME="$root/config"
export XDG_DATA_HOME="$root/data"
export XDG_STATE_HOME="$root/state"
export XDG_CACHE_HOME="$root/cache"

args=()
for file in "$@"; do
  args+=(-l "$(cd "$(dirname "$file")" && pwd -P)/$(basename "$file")")
done
cd "$plugin_dir"
"$emacs_bin" -Q --batch -L . -L tests -l ert "${args[@]}" -f ert-run-tests-batch-and-exit &
child=$!
status=0
wait "$child" || status=$?
child=""
exit "$status"
