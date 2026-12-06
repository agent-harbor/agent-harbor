#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Remove the work directories of FINISHED confirmation sessions on a fleet host, keeping any that hold
# work that exists nowhere else.
#
#   ssh <host> 'bash -s -- [--apply] <slug>...' < clean_session_dirs.sh
#
# A slug's directory ~/spec-review-filing/<slug> is removed only when every git repository inside it (any
# depth up to 6) is clean: no uncommitted or untracked change, no commit reachable from a local branch that
# no remote has, and no stash. A linked worktree (a `.git` file) is checked the same way, and when its
# repository lives outside the session directory the repository is pruned afterwards. Anything else is
# reported and kept.
# Without --apply it only reports. Slugs must be plain names; the caller names only sessions whose report
# was already collected, and never a live one. The session's Claude scratchpad under /tmp/claude-<uid>/ is
# removed with its directory.
set -uo pipefail
apply=0
[ "${1:-}" = "--apply" ] && {
  apply=1
  shift
}
base="$HOME/spec-review-filing"
freed=0
removed=0
kept=0
for slug in "$@"; do
  [[ "$slug" =~ ^[A-Za-z0-9_-]+$ ]] || {
    echo "skip $slug: not a plain name"
    continue
  }
  d="$base/$slug"
  [ -d "$d" ] || continue
  reason=""
  prune=""
  while IFS= read -r g; do
    repo=$(dirname "$g")
    if [ -f "$g" ]; then
      parent=$(sed -n 's/^gitdir: //p' "$g" | sed 's|/worktrees/[^/]*$||')
      case "$parent" in "$d"/*) ;; *) [ -n "$parent" ] && prune="$prune $parent" ;; esac
    fi
    if [ -n "$(git -C "$repo" status --porcelain 2>/dev/null)" ]; then
      reason="uncommitted change in $repo"
      break
    fi
    if [ -n "$(git -C "$repo" log --branches --not --remotes --oneline -1 2>/dev/null)" ]; then
      reason="unpushed commit in $repo"
      break
    fi
    if [ -n "$(git -C "$repo" stash list 2>/dev/null)" ]; then
      reason="stash in $repo"
      break
    fi
  done < <(find "$d" -maxdepth 6 -name .git 2>/dev/null)
  size=$(du -sk "$d" 2>/dev/null | cut -f1)
  if [ -n "$reason" ]; then
    echo "KEEP $slug ($((size / 1024)) MB): $reason"
    kept=$((kept + 1))
    continue
  fi
  if [ "$apply" = 1 ]; then
    rm -rf -- "$d"
    for r in $prune; do git --git-dir="$r" worktree prune 2>/dev/null; done
    for s in /tmp/claude-"$(id -u)"/-home-*-spec-review-filing-"$slug"; do [ -d "$s" ] && rm -rf -- "$s"; done
  fi
  freed=$((freed + size))
  removed=$((removed + 1))
  echo "$([ $apply = 1 ] && echo REMOVED || echo WOULD-REMOVE) $slug ($((size / 1024)) MB)"
done
echo "summary: $removed $([ $apply = 1 ] && echo removed || echo removable), $kept kept, $((freed / 1024 / 1024)) GB $([ $apply = 1 ] && echo freed || echo reclaimable)"
