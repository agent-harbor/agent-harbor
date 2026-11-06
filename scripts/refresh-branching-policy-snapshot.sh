#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Refresh the pinned snapshot of the Metacraft branching policy
# (`just refresh-branching-policy-snapshot [<checkout>]`).
#
# The `agents-branch-workflow` practice restates the policy in hand-written
# prompt text (ah-lib/extensions/agents-branch-workflow/). Its agreement test,
# `e2e_practices_branching_policy_agreement`, reads only this snapshot, so it
# needs no metacraft-dev-guidelines checkout and runs the same in CI
# (specs/Enabled-Practices.md, "Branching practices"). Refreshing the snapshot
# is therefore an explicit, reviewed change: this script copies both policy
# documents from a checkout of `latest` and rewrites SOURCE.toml with the
# repository URL, branch, commit and a SHA-256 per file. A policy change then
# fails the agreement test until the fragment follows it.
#
# Usage: refresh-branching-policy-snapshot.sh [<checkout> [<destination>]]
#   <checkout>     a metacraft-dev-guidelines checkout (default
#                  ../metacraft-dev-guidelines, relative to the current
#                  directory, which `just` sets to the repository root)
#   <destination>  the snapshot directory (default
#                  fixtures/metacraft-branching-policy under the repository root)
#
# Refuses, writing nothing, a checkout that is not on `latest` (a detached HEAD
# included) or that has uncommitted or untracked changes: the snapshot must be
# exactly the files of the commit it records.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHECKOUT="${1:-../metacraft-dev-guidelines}"
DEST="${2:-$REPO_ROOT/fixtures/metacraft-branching-policy}"
BRANCH="latest"
# Source path in the checkout -> file name in the snapshot.
FILES=(
  "policies/branching-policy.md:branching-policy.md"
  "policies/how-to-promote-agents-to-dev.md:how-to-promote-agents-to-dev.md"
)

die() {
  echo "refresh-branching-policy-snapshot: $*" >&2
  exit 1
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

[ -d "$CHECKOUT" ] || die "no checkout at '$CHECKOUT'"
git -C "$CHECKOUT" rev-parse --is-inside-work-tree >/dev/null 2>&1 ||
  die "'$CHECKOUT' is not a git checkout"

current="$(git -C "$CHECKOUT" symbolic-ref --quiet --short HEAD || true)"
[ "$current" = "$BRANCH" ] ||
  die "'$CHECKOUT' is on '${current:-a detached HEAD}', not '$BRANCH'; check out '$BRANCH' first"

dirty="$(git -C "$CHECKOUT" status --porcelain --untracked-files=normal)"
[ -z "$dirty" ] ||
  die "'$CHECKOUT' has uncommitted or untracked changes; the snapshot must match a commit:
$dirty"

commit="$(git -C "$CHECKOUT" rev-parse HEAD)"
repository="$(git -C "$CHECKOUT" remote get-url origin 2>/dev/null || true)"
[ -n "$repository" ] || die "'$CHECKOUT' has no 'origin' remote to record as the source repository"
repository="${repository%.git}"

for entry in "${FILES[@]}"; do
  source_path="${entry%%:*}"
  [ -f "$CHECKOUT/$source_path" ] || die "'$CHECKOUT' has no '$source_path'"
done

mkdir -p "$DEST"
manifest="$(mktemp "$DEST/.SOURCE.toml.XXXXXX")"
trap 'rm -f "$manifest"' EXIT
{
  echo "# Copyright 2026 Schelling Point Labs Inc"
  echo "# SPDX-License-Identifier: AGPL-3.0-only"
  echo "#"
  echo "# Provenance of the pinned Metacraft branching-policy snapshot that the"
  echo "# agents-branch-workflow practice is tested against. Written by"
  echo "# \`just refresh-branching-policy-snapshot\`; do not edit by hand."
  echo ""
  echo "repository = \"$repository\""
  echo "branch = \"$BRANCH\""
  echo "commit = \"$commit\""
  for entry in "${FILES[@]}"; do
    source_path="${entry%%:*}"
    name="${entry##*:}"
    cp "$CHECKOUT/$source_path" "$DEST/$name"
    echo ""
    echo "[[files]]"
    echo "path = \"$name\""
    echo "source = \"$source_path\""
    echo "sha256 = \"$(sha256_of "$DEST/$name")\""
  done
} >"$manifest"
chmod 644 "$manifest"
mv "$manifest" "$DEST/SOURCE.toml"
trap - EXIT
echo "refreshed $DEST from $repository@$commit ($BRANCH)"
