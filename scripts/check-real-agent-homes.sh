#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Suite-level guard: no test may write the developer's real agent
# configuration.
#
#   check-real-agent-homes.sh snapshot > state
#   check-real-agent-homes.sh verify   < state
#
# `scripts/run-test-suite.sh` takes a snapshot before it runs the suite (kept
# in a shell variable, so nothing the suite cleans up can lose it) and
# verifies it when the suite exits, failing the run when a protected file was
# created, changed or removed in between.
#
# Why at the suite level: nextest runs every test in its own process, and the
# writes this guards against come from `ah` child processes those tests spawn
# (`--home-isolation host` resolves the home from the passwd database, not
# `$HOME`, so a test that redirects only `HOME` still hands the launcher the
# real home). No assertion inside one test can see what another test's child
# did; a before/after comparison around the whole run sees all of them, and it
# reads the real home without ever writing it.
#
# The protected homes are every home a test process could take for the real
# one: the passwd entry of the current user, `$HOME`, and `_AH_TEST_HOME` (the
# passwd-home stand-in tests use; a run under a scratch `_AH_TEST_HOME` and
# `HOME` therefore checks the scratch home, which is how the guard itself is
# exercised without touching the real one).
#
# The protected files are configuration the agents' own interactive use
# rarely rewrites, so a change during a test run points at the run (or at a
# concurrent test run on the same host), not at the operator:
#
# - `.grok/config.toml`: the Grok launcher wrote `--llm-api` endpoints there
#   (`[endpoints] models_base_url = "http://127.0.0.1:9/v1"` and per-model
#   `base_url`s from the sandbox-mode matrix), which broke every later `grok`
#   on the host and travelled into remote-mode sessions that link the file.
#
# Only paths and digests are recorded or printed, never file contents (the
# Grok config can hold `env_key`/`api_key` entries).

set -euo pipefail

PROTECTED_FILES=(
  ".grok/config.toml"
)

usage() {
  echo "usage: $0 snapshot > state | verify < state" >&2
  exit 2
}

[[ $# -eq 1 ]] || usage
mode="$1"

passwd_home() {
  local user
  user="$(id -un 2>/dev/null)" || return 0
  # Only a plain account name is expanded; `~name` reads the passwd entry
  # and ignores `$HOME`.
  [[ "$user" =~ ^[A-Za-z0-9._-]+$ ]] || return 0
  eval "printf '%s\n' ~$user" 2>/dev/null || true
}

digest() {
  local file="$1"
  if [[ ! -e "$file" && ! -L "$file" ]]; then
    printf 'absent'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum <"$file" | awk '{ print $1 }'
  else
    shasum -a 256 <"$file" | awk '{ print $1 }'
  fi
}

case "$mode" in
snapshot)
  homes=()
  for home in "$(passwd_home)" "${HOME:-}" "${_AH_TEST_HOME:-}"; do
    [[ -n "$home" && "$home" == /* && -d "$home" ]] || continue
    home="$(cd "$home" && pwd -P)"
    for seen in "${homes[@]+"${homes[@]}"}"; do
      [[ "$seen" == "$home" ]] && continue 2
    done
    homes+=("$home")
  done
  for home in "${homes[@]+"${homes[@]}"}"; do
    for relative in "${PROTECTED_FILES[@]}"; do
      printf '%s\t%s\n' "$home/$relative" "$(digest "$home/$relative")"
    done
  done
  ;;
verify)
  changed=0
  while IFS=$'\t' read -r file before; do
    [[ -n "$file" ]] || continue
    after="$(digest "$file")"
    [[ "$after" == "$before" ]] && continue
    if [[ "$before" == absent ]]; then
      what="created"
    elif [[ "$after" == absent ]]; then
      what="removed"
    else
      what="changed"
    fi
    if [[ $changed -eq 0 ]]; then
      echo "" >&2
      echo "==========================================================================" >&2
      echo "ERROR: the test run wrote the real agent configuration:" >&2
    fi
    echo "  $what: $file" >&2
    changed=1
  done
  if [[ $changed -ne 0 ]]; then
    echo "" >&2
    echo "  A test (or an \`ah\` child it spawned) resolved the real home. Give it" >&2
    echo "  a temporary HOME *and* _AH_TEST_HOME (--home-isolation host reads the" >&2
    echo "  passwd home, not \$HOME), or an isolated GROK_HOME. Another test run" >&2
    echo "  on this host at the same time can also be the writer." >&2
    echo "  See scripts/check-real-agent-homes.sh." >&2
    echo "==========================================================================" >&2
    exit 1
  fi
  ;;
*)
  usage
  ;;
esac
