# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Keep a Windows test run's PATH searchable by cmd.exe.
#
# Source this file (`. scripts/lib/windows-search-path.sh`) to get:
#
#   ah_windows_search_path_normalize PATH [ROOT]
#       print PATH (MSYS `:` form) without duplicate entries and without
#       entries naming no existing directory, except those under ROOT
#   AH_CMD_EXE_MAX_SEARCHABLE_PATH_CHARS   8191
#
# WHY
# ---
# cmd.exe caps a command line and a variable expansion at 8191 characters
# (https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/command-line-string-limitation),
# and once PATH is longer its command search fails ENTIRELY: every bare name,
# `ping` in System32 included, reports "is not recognized as an internal or
# external command". Measured 2026-10-13 on the Windows dev host: an
# 8191-character PATH resolves `ping`, an 8192-character one does not.
#
# A test run's PATH is the user's PATH (HKCU + HKLM), plus the `repro exec`
# development environment's ~40 tool directories, plus what Git Bash's
# profile prepends again in every nested login shell, plus what nextest
# prepends for each test (the target dir, `deps/`, every build script's
# native-library `out/` dir and the rustc sysroot — ~830 characters there).
# On that host it reached 8402 characters, so every sandboxed `cmd /c`
# script in `sandbox_backstore_lifecycle_windows` failed to find `ping`
# (agent-harbor-pm `issues/2026-10-12-the-backstore-lifecycle-tests-sandboxed-
# cmd-cannot-find-ping-under-nextest.md`). 2452 of those characters were
# entries naming no directory — mostly fixture prefixes other test suites had
# registered in `HKCU:\Environment` and never removed — and ~200 were
# duplicates.
#
# WHAT IS REMOVED, AND WHY LOOKUPS DO NOT CHANGE
# ----------------------------------------------
# * A duplicate entry — the same directory as Windows' search compares it
#   (case-insensitive, `/` = `\`, trailing separators ignored) — is removed.
#   The search stops at the first occurrence, so a later one can never
#   resolve anything.
# * An entry naming no existing directory resolves nothing either, and is
#   removed — EXCEPT under ROOT (the checkout), whose own tool directories
#   (`node_modules/.bin`, …) a step of the run may still create.
#
# The result keeps the original order and the original (MSYS) spelling of
# every surviving entry. Never truncate PATH blindly: dropping its tail drops
# System32 and the Windows directories with it.

# shellcheck shell=bash

AH_CMD_EXE_MAX_SEARCHABLE_PATH_CHARS=8191

# One backslash. Kept in a variable so no pattern below has to escape it.
_AH_WSP_BS='\'

# _ah_windows_search_path_key <windows-entry>
#
# Sets _AH_WSP_KEY to the form under which Windows' search treats two entries
# as one directory: lower-cased, `/` -> `\`, trailing `\` removed unless that
# would leave a bare `X:` (drive-RELATIVE, a different entry from `X:\`) or
# nothing. A variable rather than stdout: a command substitution per entry
# would fork once per PATH entry, which is slow under MSYS.
_ah_windows_search_path_key() {
  local bs="$_AH_WSP_BS"
  local key="${1//\//$bs}"
  key="${key,,}"
  while [[ "$key" == *"$bs" && -n "${key%"$bs"}" && "${key%"$bs"}" != *: ]]; do
    key="${key%"$bs"}"
  done
  _AH_WSP_KEY="$key"
}

# ah_windows_search_path_normalize <msys-path-list> [<keep-missing-root>]
#
# Prints the normalized list on stdout, and one `dropped <reason> <entry>`
# line per removed entry on stderr. Entries at or under <keep-missing-root>
# (an MSYS or Windows path) are kept even when missing. When `cygpath` is
# unavailable or the list cannot be mapped entry-for-entry, prints the input
# unchanged.
ah_windows_search_path_normalize() {
  local posix_list="$1"
  local keep_root="${2:-}"
  # A drive-qualified root (`D:/x`, what `git rev-parse --show-toplevel`
  # prints on Windows) is already a Windows path, and its `:` would split it
  # in a `cygpath -p` list. An MSYS-form root rides along in the same
  # `cygpath` call as the list: starting a process costs seconds on a loaded
  # Windows host.
  local keep_key="" convert="$posix_list" root_in_list=0
  if [[ "$keep_root" =~ ^[A-Za-z]:[/\\] ]]; then
    _ah_windows_search_path_key "$keep_root"
    keep_key="$_AH_WSP_KEY"
  elif [[ -n "$keep_root" ]]; then
    convert+=":$keep_root"
    root_in_list=1
  fi
  local win_list
  if ! command -v cygpath >/dev/null 2>&1 ||
    ! win_list="$(cygpath -w -p "$convert" 2>/dev/null)"; then
    printf '%s\n' "$posix_list"
    return 0
  fi

  local -a posix_entries=() win_entries=()
  IFS=':' read -r -a posix_entries <<<"$posix_list"
  IFS=';' read -r -a win_entries <<<"$win_list"
  if ((root_in_list && ${#win_entries[@]} > 0)); then
    _ah_windows_search_path_key "${win_entries[-1]}"
    keep_key="$_AH_WSP_KEY"
    unset 'win_entries[-1]'
  fi
  if ((${#posix_entries[@]} != ${#win_entries[@]})); then
    # An entry that maps to zero or several Windows entries (a stray
    # separator in a name): no safe pairing, so change nothing.
    printf '%s\n' "$posix_list"
    return 0
  fi

  local -A seen=()
  local -a kept=()
  local i key
  for i in "${!posix_entries[@]}"; do
    _ah_windows_search_path_key "${win_entries[$i]}"
    key="$_AH_WSP_KEY"
    if [[ -z "$key" ]]; then
      # An empty entry searches nothing on Windows; keep the list's shape.
      kept+=("${posix_entries[$i]}")
      continue
    fi
    if [[ -n "${seen[$key]:-}" ]]; then
      printf 'dropped duplicate %s\n' "${win_entries[$i]}" >&2
      continue
    fi
    seen[$key]=1
    if [[ ! -d "${posix_entries[$i]}" ]] &&
      ! [[ -n "$keep_key" && ("$key" == "$keep_key" || "$key" == "$keep_key$_AH_WSP_BS"*) ]]; then
      printf 'dropped missing %s\n' "${win_entries[$i]}" >&2
      continue
    fi
    kept+=("${posix_entries[$i]}")
  done

  (
    IFS=':'
    printf '%s\n' "${kept[*]}"
  )
}
