#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Remove the shared test-filesystem cache ($HOME/.cache/agent-harbor) even
# when root-owned leftovers stop a plain removal
# (scripts/cleanup-test-filesystems.sh).
#
# $HOME/.cache and everything in it belong to the developer, so any process
# running as the developer can put a symlink at either path component, also
# while sudo waits for the password. A root `rm -rf "$HOME/.cache/agent-harbor"`
# resolves the path when it runs: with $HOME/.cache pointing at /etc it removes
# /etc/agent-harbor, with it pointing at /var/lib, /var/lib/agent-harbor. A
# check of the path as text, before the password prompt, stops none of that.
# So the removal as root:
#   - only ever removes exactly `$HOME/.cache/<one name>`;
#   - refuses when $HOME/.cache or the cache directory is a symlink, or when
#     $HOME/.cache does not resolve to the `.cache` of the physical $HOME;
#   - repeats those checks as root after changing into that resolved
#     directory, which pins it for everything after, and then removes the
#     entry relative to it: `rm` unlinks a symlink it is handed and never
#     follows one inside the tree, so nothing swapped in later leads outside;
#   - runs sudo by its absolute, root-owned path (ah_sudo_command), and /bin/sh
#     with a PATH of root-owned directories (ah_root_path), never a tool found
#     on the caller's PATH.
# A removal as the developer is tried first and needs none of this. When the
# caller is already root, as under an automation wrapper's sudo with the
# developer's $HOME, that plain removal would be root's, so it goes through
# the checked removal directly.
#
# Needs ah_root_path and ah_sudo_command (scripts/lib/root-owned-install.sh),
# sourced here when the caller has not.

if ! declare -F ah_root_path >/dev/null 2>&1; then
  # shellcheck source=root-owned-install.sh
  source "$(dirname "${BASH_SOURCE[0]}")/root-owned-install.sh"
fi

# The root side, as one /bin/sh script: $1 the physical $HOME/.cache, $2 the
# entry's name, $3 the PATH to use. Exit 3 means it refused.
# shellcheck disable=SC2016 # expanded by that shell, not here
AH_CACHE_DIR_ROOT_REMOVAL='
PATH=$3
export PATH
cd -P -- "$1" || exit 3
if [ "$(pwd -P)" != "$1" ]; then
  echo "ERROR: $1 changed before the removal (now $(pwd -P)); removed nothing." >&2
  exit 3
fi
if [ -L "$2" ]; then
  echo "ERROR: $1/$2 became a symlink before the removal; removed nothing." >&2
  exit 3
fi
if rm --version >/dev/null 2>&1; then
  exec rm -rf --one-file-system -- "./$2"
fi
exec rm -rf -- "./$2"
'

# ah_remove_cache_dir CACHE_DIR: remove CACHE_DIR, which must be
# "$HOME/.cache/<name>", escalating through sudo only for what a removal as
# the developer leaves behind. Returns non-zero, with a message, when it
# refuses or the removal fails.
ah_remove_cache_dir() {
  local cache_dir="$1"
  local cache_parent name home_physical parent_physical root_path

  if [ "$(id -u)" != "0" ]; then
    rm -rf -- "$cache_dir" 2>/dev/null && return 0
  fi

  cache_parent="${cache_dir%/*}"
  name="${cache_dir##*/}"
  if [ "$cache_parent" != "$HOME/.cache" ] || [ "$name" = "." ] || [ "$name" = ".." ] ||
    [[ ! "$name" =~ ^[A-Za-z0-9._-]+$ ]]; then
    echo "ERROR: refusing a root removal of anything but \$HOME/.cache/<name>: $cache_dir" >&2
    return 1
  fi
  # Nothing there (through whatever the path resolves to): nothing to do.
  [ -e "$cache_dir" ] || [ -L "$cache_dir" ] || return 0
  if [ -L "$cache_parent" ]; then
    echo "ERROR: refusing a root removal of $cache_dir: $cache_parent is a symlink. Remove $cache_dir yourself." >&2
    return 1
  fi
  if [ -L "$cache_dir" ]; then
    echo "ERROR: refusing a root removal of $cache_dir: it is a symlink. Remove it yourself." >&2
    return 1
  fi
  if ! home_physical="$(cd -P -- "$HOME" && pwd -P)" ||
    ! parent_physical="$(cd -P -- "$cache_parent" && pwd -P)"; then
    echo "ERROR: cannot resolve $cache_parent; removed nothing." >&2
    return 1
  fi
  if [ "$parent_physical" != "${home_physical%/}/.cache" ]; then
    echo "ERROR: refusing a root removal of $cache_dir: $cache_parent resolves to $parent_physical, not ${home_physical%/}/.cache. Remove $cache_dir yourself." >&2
    return 1
  fi
  root_path="$(ah_root_path)"
  if [ -z "$root_path" ]; then
    echo "ERROR: no root-owned tool directory found for the removal of $cache_dir." >&2
    return 1
  fi

  if [ "$(id -u)" = "0" ]; then
    /bin/sh -c "$AH_CACHE_DIR_ROOT_REMOVAL" sh "$parent_physical" "$name" "$root_path"
  else
    # sudo by its absolute, root-owned path (ah_sudo_command): one planted
    # first on the caller's PATH would be handed the developer's password.
    local sudo_bin
    sudo_bin="$(ah_sudo_command)" || return 1
    echo "  $cache_dir holds root-owned leftovers from another worktree; removing with sudo..."
    "$sudo_bin" -- /bin/sh -c "$AH_CACHE_DIR_ROOT_REMOVAL" sh "$parent_physical" "$name" "$root_path"
  fi
}
