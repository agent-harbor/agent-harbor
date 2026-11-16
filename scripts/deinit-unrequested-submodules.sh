#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Remove every submodule worktree from the checkout in the current directory,
# for a CI job whose checkout asks for no submodules.
#
# Usage: scripts/deinit-unrequested-submodules.sh
#
# On a persistent self-hosted runner the workspace is reused from job to job.
# actions/checkout without `submodules:` cleans and resets the superproject
# only (`git clean -ffdx`, `git reset --hard HEAD`; its
# git-directory-helper.ts, https://github.com/actions/checkout), so the
# submodule worktrees an earlier recursive-checkout job initialized stay at the
# commits that job left them. Then `git status` reports them as modified
# (` M platform`), and files read from them come from another commit
# (issues/2026-11-16-the-release-ref-check-fails-on-a-persistent-runner-whose-workspace-keeps-another-jobs-submodule-worktrees.org).
#
# `git submodule deinit --all --force` empties each worktree and unregisters
# it in .git/config, which leaves the checkout as a fresh clone without
# submodules leaves it (https://git-scm.com/docs/git-submodule#Documentation/git-submodule.txt-deinit-f--force--all--ltpathgt82308203).
# It keeps .git/modules/<name>, so a later job's recursive checkout in the
# same workspace still finds the submodule's objects there. It never touches
# the superproject's index or HEAD, so a gitlink that differs from the commit
# being checked out is still reported by `git status`.
#
# Run it right after the checkout and before anything that reads the tree.
# A job that needs a submodule checks it out (`submodules: recursive`), which
# resets it to its pin, and does not run this.
#
# Exit status: 0 when no submodule worktree remains, 1 otherwise.

set -euo pipefail

prog="deinit-unrequested-submodules"

top="$(git rev-parse --show-toplevel)" || {
  printf '%s: not inside a git work tree\n' "$prog" >&2
  exit 1
}
cd "$top"

git submodule deinit --all --force

# `git submodule status` marks a submodule that is not initialized with `-`.
# Anything else is a worktree that survived, which would make the job's
# result depend on the previous job again.
remaining="$(git submodule status | grep -v '^-' || true)"
if [[ -n "$remaining" ]]; then
  printf '%s: submodule worktrees remain after deinit:\n%s\n' "$prog" "$remaining" >&2
  exit 1
fi
