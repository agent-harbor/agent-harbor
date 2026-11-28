#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Suite-level guard: no test may leave a Git worktree in the developer's real
# Agent Harbor cache.
#
#   check-real-git-worktrees.sh snapshot > state
#   check-real-git-worktrees.sh verify   < state
#
# `scripts/run-test-suite.sh` takes a snapshot before it runs the suite (kept
# in a shell variable, next to the `check-real-agent-homes.sh` one) and
# verifies it when the suite exits.
#
# The Git snapshot provider materializes a writable workspace as
# `<cache>/ah/git-worktrees/ah_<pid>_<nanos>_<n>_main` (`git worktree add
# --detach`, crates/ah-fs-snapshots/src/git.rs) and registers it in the
# repository it was prepared from. `<cache>` is `AH_CACHE_HOME`, else
# `XDG_CACHE_HOME`, else `~/.cache`. A test that prepares one without an
# isolated cache root and never cleans it up leaves a full checkout of its
# repository behind, registered in that repository's `git worktree list`;
# when the repository is the agent-harbor checkout itself, that is ~100 MB
# per run. The writer is usually an `ah` child of the test, so, as for the
# agent homes, only a before/after comparison around the whole run sees it.
#
# The protected caches are `$XDG_CACHE_HOME` (when the run inherits one) and
# `.cache` under every home a test process could take for the real one: the
# passwd entry, `$HOME` and `_AH_TEST_HOME`. A run under a scratch `HOME` and
# `_AH_TEST_HOME` therefore also checks the scratch cache, which is how the
# guard itself is exercised without touching the real one.
#
# The guard only reads: it never removes an entry, old or new.
#
# Other test runs on the same host (other checkouts, other sessions) write the
# same cache at the same time, and a live run's worktree exists for the
# duration of its test. So a new entry fails the run only when it is
# attributable to this run: registered in this checkout (the repository the
# wrapper runs in), or in a repository under this run's temp root
# (`AH_TEST_TMPDIR`, where the run's tests create their fixture repositories),
# or with no readable registration at all. A new entry registered in another
# repository is listed as a warning and does not fail the run.

set -euo pipefail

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

canonical_dir() {
  [[ -n "$1" && "$1" == /* && -d "$1" ]] || return 1
  (cd "$1" && pwd -P)
}

# The repository a worktree is registered in: its `.git` file names
# `<common dir>/worktrees/<name>`.
registered_gitdir() {
  local gitfile="$1/.git" line
  [[ -f "$gitfile" ]] || return 1
  IFS= read -r line <"$gitfile" || [[ -n "$line" ]] || return 1
  [[ "$line" == "gitdir: "* ]] || return 1
  printf '%s\n' "${line#gitdir: }"
}

case "$mode" in
snapshot)
  # Attribution roots: this checkout's common Git directory and this run's
  # temp root.
  if common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)"; then
    common="$(canonical_dir "$common" || printf '%s' "$common")"
    printf 'own\t%s\n' "$common"
  fi
  if tmp="$(canonical_dir "${AH_TEST_TMPDIR:-}")"; then
    printf 'own\t%s\n' "$tmp"
  fi
  caches=()
  [[ -n "${XDG_CACHE_HOME:-}" ]] && caches+=("$XDG_CACHE_HOME")
  for home in "$(passwd_home)" "${HOME:-}" "${_AH_TEST_HOME:-}"; do
    [[ -n "$home" ]] && caches+=("$home/.cache")
  done
  seen=()
  for cache in "${caches[@]+"${caches[@]}"}"; do
    [[ "$cache" == /* ]] || continue
    dir="$cache/ah/git-worktrees"
    # A cache that does not exist yet is still protected: record where it
    # would be, so entries created in it during the run are found.
    if resolved="$(canonical_dir "$dir")"; then
      dir="$resolved"
    elif parent="$(canonical_dir "$cache")"; then
      dir="$parent/ah/git-worktrees"
    fi
    for other in "${seen[@]+"${seen[@]}"}"; do
      [[ "$other" == "$dir" ]] && continue 2
    done
    seen+=("$dir")
    printf 'cache\t%s\n' "$dir"
    if [[ -d "$dir" ]]; then
      for entry in "$dir"/* "$dir"/.[!.]*; do
        [[ -e "$entry" || -L "$entry" ]] || continue
        printf 'entry\t%s\n' "$entry"
      done
    fi
  done
  ;;
verify)
  declare -A before=()
  owns=()
  caches=()
  while IFS=$'\t' read -r kind path; do
    case "$kind" in
    own) owns+=("$path") ;;
    cache) caches+=("$path") ;;
    entry) before["$path"]=1 ;;
    esac
  done
  ours=()
  foreign=()
  for dir in "${caches[@]+"${caches[@]}"}"; do
    [[ -d "$dir" ]] || continue
    for entry in "$dir"/* "$dir"/.[!.]*; do
      [[ -e "$entry" || -L "$entry" ]] || continue
      [[ -n "${before[$entry]:-}" ]] && continue
      if ! gitdir="$(registered_gitdir "$entry")"; then
        ours+=("$entry (no worktree registration)")
        continue
      fi
      repo="${gitdir%/worktrees/*}"
      if resolved="$(canonical_dir "$repo")"; then
        repo="$resolved"
      fi
      attributed=0
      for own in "${owns[@]+"${owns[@]}"}"; do
        if [[ "$repo" == "$own" || "$repo" == "$own"/* ]]; then
          attributed=1
          break
        fi
      done
      if [[ $attributed -eq 1 ]]; then
        ours+=("$entry (registered in $repo)")
      else
        foreign+=("$entry (registered in $repo)")
      fi
    done
  done
  if [[ ${#foreign[@]} -gt 0 ]]; then
    echo "" >&2
    echo "warning: Git worktrees appeared in the real Agent Harbor cache during this" >&2
    echo "run but are registered in another repository; another test run on this" >&2
    echo "host is the likely writer, so they do not fail this run:" >&2
    printf '  %s\n' "${foreign[@]}" >&2
  fi
  if [[ ${#ours[@]} -gt 0 ]]; then
    echo "" >&2
    echo "==========================================================================" >&2
    echo "ERROR: the test run left Git worktrees in the real Agent Harbor cache:" >&2
    printf '  %s\n' "${ours[@]}" >&2
    echo "" >&2
    echo "  A test (or an \`ah\` child it spawned) prepared a Git workspace without" >&2
    echo "  an isolated cache root and did not clean it up. Give it AH_CACHE_HOME" >&2
    echo "  (or XDG_CACHE_HOME) in a temporary directory, and remove the worktree" >&2
    echo "  on every exit path. Another test run in this checkout at the same time" >&2
    echo "  can also be the writer. Nothing was removed: once no process uses an" >&2
    echo "  entry, \`git worktree remove --force <path>\` in the repository named" >&2
    echo "  above deletes it. See scripts/check-real-git-worktrees.sh." >&2
    echo "==========================================================================" >&2
    exit 1
  fi
  ;;
*)
  usage
  ;;
esac
