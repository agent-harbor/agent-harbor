#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Helpers for code that root runs on a developer's behalf.
#
# A process running as the developer can rewrite anything the developer owns:
# the checkout, its build directory, $HOME, a dev shell's PATH entries. So a
# sudoers rule that names such a file, or a root process that resolves a tool
# through such a directory, hands root to every one of those processes (build
# scripts, package hooks, coding agents, a malicious commit). The helpers here
# keep root's inputs on files and directories that only root can change:
#
#   - AH_ROOT_PATH_CANDIDATES / ah_root_path: a fixed PATH made of system
#     directories that root owns, never the caller's PATH;
#   - ah_root_owned_dir_chain_ok / ah_root_owned_file_ok: every directory from
#     the file up to / is root-owned and writable by root alone;
#   - ah_resolve_root_tool: resolve a tool on that PATH only;
#   - AH_ROOT_INSTALL_PREFIX: where the sudoers drop-ins' root-owned copies are
#     installed (scripts/manage-agent-iteration-sudoers.sh,
#     scripts/manage-bpf-debug-sudoers.sh);
#   - ah_sudoers_word_ok: a value that is safe to splice into a sudoers line.
#
# specs/Privileged-Session-Prerequisites.md states the rule this enforces: a
# caller-selected or developer-writable artifact never runs as host root.
#
# Linux and macOS (GNU or BSD stat). Sourcing it has no side effects.

# System directories root's tools come from, in lookup order. NixOS first:
# its setuid wrappers (sudo, mount, umount, fusermount3) live in
# /run/wrappers/bin and its system profile in /run/current-system/sw/bin; the
# rest is the usual FHS root PATH, plus OpenZFS's macOS directory. Nothing
# here is per-user, per-checkout or per-shell. ah_root_path drops the entries
# that do not exist on this host or that someone other than root could write
# (a Homebrew /usr/local/bin owned by the user, for one).
AH_ROOT_PATH_CANDIDATES="/run/wrappers/bin:/run/current-system/sw/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/zfs/bin"

# Root-owned directory that holds the installed copies the sudoers drop-ins
# name. Each drop-in gets one subdirectory per worktree.
AH_ROOT_INSTALL_PREFIX="/usr/local/libexec/agent-harbor"

# Print "<uid> <octal mode>" for PATH, without following a final symlink.
# GNU stat first, BSD/macOS stat second. The stat binary itself comes from
# the fixed candidate PATH, so a stat planted on the caller's PATH cannot vouch
# for a directory.
ah_stat_uid_mode() {
  local path="$1"
  PATH="$AH_ROOT_PATH_CANDIDATES" stat -c '%u %a' -- "$path" 2>/dev/null ||
    PATH="$AH_ROOT_PATH_CANDIDATES" stat -f '%u %Lp' -- "$path" 2>/dev/null
}

# Succeed when DIR, after resolving symlinks, and every directory above it are
# owned by uid 0 and writable by root alone. An ancestor may be group- or
# world-writable only when it is sticky (/tmp-style, e.g. /nix/store): others
# can then add entries there but cannot replace root's. DIR itself must never
# be writable by anyone else, sticky or not, or anyone could add a tool to it.
ah_root_owned_dir_chain_ok() {
  local resolved current meta uid mode
  resolved="$(cd -P -- "$1" 2>/dev/null && pwd -P)" || return 1
  current="$resolved"
  while :; do
    meta="$(ah_stat_uid_mode "$current")" || return 1
    uid="${meta%% *}"
    mode="${meta##* }"
    [ "$uid" = "0" ] || return 1
    if ((8#$mode & 8#022)); then
      [ "$current" != "$resolved" ] || return 1
      ((8#$mode & 8#1000)) || return 1
    fi
    [ "$current" = "/" ] && break
    current="${current%/*}"
    [ -n "$current" ] || current="/"
  done
}

# Succeed when FILE is a regular file (symlinks resolved) owned by uid 0,
# writable by root alone, in a directory that passes
# ah_root_owned_dir_chain_ok. Also checks each symlink hop's directory, so a
# root-owned file reached through a developer-owned symlink is refused.
ah_root_owned_file_ok() {
  local path="$1" dir base meta hops=0
  while :; do
    dir="${path%/*}"
    [ -n "$dir" ] || dir="/"
    base="${path##*/}"
    ah_root_owned_dir_chain_ok "$dir" || return 1
    dir="$(cd -P -- "$dir" && pwd -P)" || return 1
    path="${dir%/}/$base"
    [ -L "$path" ] || break
    hops=$((hops + 1))
    [ "$hops" -le 16 ] || return 1
    local target
    target="$(PATH="$AH_ROOT_PATH_CANDIDATES" readlink -- "$path")" || return 1
    case "$target" in
    /*) path="$target" ;;
    *) path="$dir/$target" ;;
    esac
  done
  [ -f "$path" ] || return 1
  meta="$(ah_stat_uid_mode "$path")" || return 1
  [ "${meta%% *}" = "0" ] || return 1
  ((8#${meta##* } & 8#022)) && return 1
  return 0
}

# Print the fixed root PATH for this host: the candidates that exist and pass
# ah_root_owned_dir_chain_ok, in order. Never includes the caller's PATH.
ah_root_path() {
  local entry out="" IFS=:
  for entry in $AH_ROOT_PATH_CANDIDATES; do
    [ -d "$entry" ] || continue
    ah_root_owned_dir_chain_ok "$entry" || continue
    out="${out:+$out:}$entry"
  done
  printf '%s\n' "$out"
}

# Print the absolute path under which NAME is found on the fixed root PATH,
# as found (not symlink-resolved, so /run/current-system/sw/bin/bash stays
# valid across NixOS generations), when it passes ah_root_owned_file_ok.
# Fails when the tool is missing or something other than root could change it.
ah_resolve_root_tool() {
  local name="$1" root_path found
  case "$name" in
  */* | "") return 1 ;;
  esac
  root_path="$(ah_root_path)"
  [ -n "$root_path" ] || return 1
  found="$(PATH="$root_path" command -v -- "$name" 2>/dev/null)" || return 1
  case "$found" in
  /*) ;;
  *) return 1 ;;
  esac
  ah_root_owned_file_ok "$found" || return 1
  printf '%s\n' "$found"
}

# Succeed when VALUE can be spliced into a sudoers line as a user name,
# command path component or alias suffix without quoting: letters, digits,
# dot, underscore and hyphen, not starting with a hyphen. Sudoers gives
# meaning to , : = \ ! % # " ( ) and white space, and a user name of ALL would
# grant every user.
ah_sudoers_word_ok() {
  local value="$1"
  [[ "$value" =~ ^[A-Za-z0-9_.][A-Za-z0-9_.-]*$ ]] || return 1
  [ "$value" != "ALL" ]
}

# ---------------------------------------------------------------------------
# Installing a sudoers drop-in and the root-owned copies it names.
#
# These run as the developer and escalate each step with ah_sudo (sudo asks
# for the password once). Root never reads a file by a path the developer
# controls: the developer reads each source and streams it to root, and root
# writes only inside directories it has just created. A staged file that the
# developer's other processes could swap for a symlink is never handed to root.
# ---------------------------------------------------------------------------

# Run COMMAND [ARG...] as root on the fixed root PATH. sudo starts /bin/sh by
# its absolute path, and that shell sets PATH to ah_root_path before it looks
# COMMAND up. Where sudoers sets no secure_path (macOS, some distributions),
# a bare `sudo sh` or `sudo install` is looked up on the caller's PATH, and in
# a dev shell that starts with directories the developer can write (the
# checkout's dev-bin, node_modules/.bin): whatever another process put there
# would run as root.
ah_sudo() {
  local root_path
  root_path="$(ah_root_path)"
  if [ -z "$root_path" ]; then
    echo "ERROR: found no root-owned tool directory for a root step." >&2
    return 1
  fi
  # shellcheck disable=SC2016 # expanded by that shell
  sudo -- /bin/sh -c 'PATH=$1; export PATH; shift; exec "$@"' sh "$root_path" "$@"
}

# Write stdin to the root-owned file DEST with MODE (octal).
ah_root_write() {
  local dest="$1" mode="$2"
  # shellcheck disable=SC2016 # expanded by root's shell
  ah_sudo sh -c 'umask 077 && cat >"$1" && chmod "$2" "$1"' sh "$dest" "$mode"
}

# Install the sudoers fragment TEXT as DROP_IN (/etc/sudoers.d/<name>). Root
# writes it under a name `@includedir` skips (it starts with a dot), checks it
# with visudo, and renames it into place, so sudo never reads a half-written
# or invalid rule.
ah_install_sudoers_drop_in() {
  local drop_in="$1" text="$2"
  local tmp="${drop_in%/*}/.${drop_in##*/}.new"
  ah_sudo install -d -m 0750 -o root -g root "${drop_in%/*}"
  printf '%s\n' "$text" | ah_root_write "$tmp" 0440
  if ! ah_sudo visudo -cf "$tmp" >/dev/null; then
    ah_sudo rm -f -- "$tmp"
    echo "ERROR: the sudoers fragment for $drop_in failed visudo validation." >&2
    return 1
  fi
  ah_sudo mv -f -- "$tmp" "$drop_in"
}

# Remove DROP_IN, then INSTALL_DIR (which must sit directly under
# AH_ROOT_INSTALL_PREFIX and be a real, root-owned directory), then the prefix
# when nothing else is left in it. The rule goes first so it never names a
# half-removed copy.
ah_uninstall_root_owned() {
  local drop_in="$1" install_dir="$2"
  case "$install_dir" in
  "$AH_ROOT_INSTALL_PREFIX"/*/* | "$AH_ROOT_INSTALL_PREFIX"/) return 1 ;;
  "$AH_ROOT_INSTALL_PREFIX"/?*) ;;
  *) return 1 ;;
  esac
  if ah_sudo test -e "$drop_in"; then
    ah_sudo rm -f -- "$drop_in"
    echo "Removed: $drop_in"
  else
    echo "Nothing to remove at $drop_in"
  fi
  if ah_sudo test -L "$install_dir"; then
    echo "ERROR: $install_dir is a symlink; remove it by hand after checking it." >&2
    return 1
  fi
  if ah_sudo test -d "$install_dir"; then
    if ! ah_root_owned_dir_chain_ok "$install_dir"; then
      echo "ERROR: $install_dir is not root-owned; remove it by hand after checking it." >&2
      return 1
    fi
    ah_sudo rm -rf --one-file-system -- "$install_dir"
    echo "Removed: $install_dir"
  fi
  if ah_sudo test -d "$AH_ROOT_INSTALL_PREFIX"; then
    ah_sudo rmdir -- "$AH_ROOT_INSTALL_PREFIX" 2>/dev/null || true
  fi
}

# Create INSTALL_DIR afresh (root:root) and fill it. Each further argument is
# "<relative destination>|<mode>|<source file>", or "<relative destination>|
# <mode>|var:<NAME>" for generated content held in the shell variable NAME
# (written with a trailing newline). Content hashes are taken by root
# from the installed copies and must equal what the developer read; they are
# kept in INSTALL_DIR/SHA256SUMS. On a mismatch everything is removed again.
ah_install_root_owned_tree() {
  local install_dir="$1"
  shift
  ah_sudo mkdir -p -- "$AH_ROOT_INSTALL_PREFIX"
  if ! ah_root_owned_dir_chain_ok "$AH_ROOT_INSTALL_PREFIX"; then
    echo "ERROR: $AH_ROOT_INSTALL_PREFIX or a directory above it is not root-owned or is writable by others." >&2
    return 1
  fi
  ah_sudo mkdir -m 0700 -- "$install_dir"

  local spec dest mode src sum expected="" text_var
  for spec in "$@"; do
    dest="${spec%%|*}"
    mode="${spec#*|}"
    src="${mode#*|}"
    mode="${mode%%|*}"
    ah_sudo mkdir -p -- "$install_dir/$(dirname "$dest")"
    if [[ "$src" == var:* ]]; then
      text_var="${src#var:}"
      sum="$(printf '%s\n' "${!text_var}" | sha256sum)"
      printf '%s\n' "${!text_var}" | ah_root_write "$install_dir/$dest" "$mode"
    else
      sum="$(sha256sum <"$src")"
      ah_root_write "$install_dir/$dest" "$mode" <"$src"
    fi
    expected+="${sum%% *}  ./$dest"$'\n'
  done

  local installed
  # shellcheck disable=SC2016 # expanded by root's shell
  installed="$(ah_sudo sh -c 'cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum' sh "$install_dir")"
  if [ "$installed" != "$(printf '%s' "$expected" | LC_ALL=C sort -k2)" ]; then
    echo "ERROR: the copies installed in $install_dir do not match their sources; removing them." >&2
    ah_sudo rm -rf --one-file-system -- "$install_dir"
    return 1
  fi
  printf '%s\n' "$installed" | ah_root_write "$install_dir/SHA256SUMS" 0444
  ah_sudo find "$install_dir" -type d -exec chmod 0755 {} +
}

# Report whether sudo loads DROP_IN and applies NOPASSWD to COMMAND. A naive
# `sudo -nl <cmd>` check is fooled by broad rules like `(ALL : ALL) SETENV:
# ALL` (which permit the command but still require a password); this confirms
# the drop-in appears as a rule source and that its options include
# `!authenticate`. Prints the NixOS hint and fails otherwise.
ah_report_drop_in_loaded() {
  local drop_in="$1" command="$2" rules
  rules="$(sudo -nll 2>/dev/null || true)"
  if printf '%s\n' "$rules" | grep -qF "Sudoers entry: $drop_in" &&
    printf '%s\n' "$rules" | awk -v p="$command" '
            index($0, "Sudoers entry: ") == 1 { next }
            /Options:.*!authenticate/ { auth_off=1 }
            index($0, p) { in_block=1 }
            END { exit !(auth_off && in_block) }
         '; then
    echo "Verified: drop-in is loaded by sudo and NOPASSWD applies."
    return 0
  fi
  echo "WARNING: drop-in installed but NOT picked up by sudo on this host."
  echo
  echo "  This usually means /etc/sudoers does not contain"
  echo "      @includedir /etc/sudoers.d"
  echo "  (or the older spelling \`#includedir\`).  On NixOS the file is"
  echo "  generated from configuration.nix, so add this to your config:"
  echo
  echo "      security.sudo.extraConfig = ''"
  echo "        @includedir /etc/sudoers.d"
  echo "      '';"
  echo
  echo "  …then \`sudo nixos-rebuild switch\` and re-run this target."
  echo "  Inspect live rules with: sudo -ll"
  return 1
}
