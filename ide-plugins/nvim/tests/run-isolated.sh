#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The only way to run the Neovim plugin's headless specs (*_spec.lua) and its
# Vim 9 fallback scripts (*_vim9.vim):
#
#   ide-plugins/nvim/tests/run-isolated.sh [SPEC_OR_SCRIPT...]
#
# With no argument it runs every spec and script in this directory.
#
# Each run gets a fresh temporary root that HOME and the four XDG base
# directories point into, so the editor cannot read or write the real user
# configuration or data, whatever it is started with: a run once started
# `nvim` without `-u NONE`, and lazy.nvim cloned ~50 plugins into the real
# ~/.local/share/nvim. Neovim also runs with `--clean` and Vim with
# `-u NONE -N`. The root is removed on exit. The specs and scripts refuse to
# run unless AH_IDE_TEST_ISOLATED names the root their data paths are under,
# so starting one directly fails before any plugin code loads.
#
# AH_TEST_NVIM and AH_TEST_VIM override the binaries (default `nvim` and
# `vim`). `vim` must be Vim itself: on some hosts it is an alias of Neovim.
# Test logs go to the caller's TMPDIR, outside the root, so they survive it.
set -euo pipefail

tests_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
plugin_dir="$(dirname "$tests_dir")"
repo_root="$(cd "$plugin_dir/../.." && pwd -P)"
nvim_bin="${AH_TEST_NVIM:-nvim}"
vim_bin="${AH_TEST_VIM:-vim}"

if [ "$#" -eq 0 ]; then
  set -- "$tests_dir"/*_spec.lua "$tests_dir"/*_vim9.vim
fi

root="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/ah-ide-test.XXXXXX")" && pwd -P)"

# The editor runs as a background child so a SIGTERM or SIGINT to this
# script reaches it: the handler forwards the signal, waits for the editor to
# exit, and only then removes the root it runs in.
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
run_child() {
  "$@" &
  child=$!
  local child_status=0
  wait "$child" || child_status=$?
  child=""
  return "$child_status"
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
# Startup files and alternate config names an inherited environment could
# point at.
unset VIMINIT EXINIT MYVIMRC GVIMINIT NVIM_APPNAME NVIM_LOG_FILE

cd "$repo_root"
status=0
for target in "$@"; do
  case "$target" in
  *.lua)
    run_child "$nvim_bin" --clean --headless --cmd "set rtp^=$plugin_dir" -l "$target" || status=1
    echo
    ;;
  *.vim)
    if ! "$vim_bin" --version 2>/dev/null | head -n 1 | grep -q '^VIM - Vi IMproved'; then
      echo "run-isolated.sh: '$vim_bin' is not Vim (set AH_TEST_VIM to a Vim 9 binary)" >&2
      status=1
      continue
    fi
    log="$(mktemp "${TMPDIR:-/tmp}/ah-vim9-$(basename "$target" .vim).XXXXXX.log")"
    if run_child env AH_VIM9_LOG="$log" "$vim_bin" -es -u NONE -N -S "$target" && grep -q '^vim9 OK$' "$log"; then
      echo "$(grep -c '^ok' "$log") checks passed: $target"
      rm -f "$log"
    else
      echo "FAIL $target (log: $log, $(wc -c <"$log") bytes)"
      grep -v '^ok' "$log" || true
      status=1
    fi
    ;;
  *)
    echo "run-isolated.sh: not a spec or Vim script: $target" >&2
    status=1
    ;;
  esac
done
exit "$status"
