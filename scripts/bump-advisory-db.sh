#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# `just bump-advisory-db [sha]` (specs/Dependency-Advisories.md):
# move the pinned RustSec advisory database to a commit (default: the tip of
# its main branch), in flake.nix and in flake.lock (that input only), and
# print the commit message the bump lands with. Then run
# `just check-cargo-deny` in the reloaded dev shell: an advisory the new
# snapshot adds fails it until it is resolved or accepted with a reason of its
# own.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
url=https://github.com/rustsec/advisory-db

rev="${1:-}"
if [[ -z $rev ]]; then
  rev="$(git ls-remote "$url" HEAD | cut -f1)"
fi
if [[ ! $rev =~ ^[0-9a-f]{40}$ ]]; then
  echo "bump-advisory-db: not a full commit sha: '$rev'" >&2
  exit 2
fi

pattern='url = "github:rustsec/advisory-db/[0-9a-f]{40}";'
if [[ $(grep -cE "$pattern" flake.nix) -ne 1 ]]; then
  echo "bump-advisory-db: flake.nix does not pin rustsec-advisory-db exactly once" >&2
  exit 1
fi
old="$(grep -oE "$pattern" flake.nix)"
pin="url = \"github:rustsec/advisory-db/$rev\";"
sed -i -E "s|$pattern|$pin|" flake.nix
if ! nix flake update rustsec-advisory-db; then
  sed -i -E "s|$pin|$old|" flake.nix
  echo "bump-advisory-db: flake.lock was not updated; flake.nix is back at its old pin" >&2
  exit 1
fi

date="$(nix flake metadata --json | python3 -c '
import datetime, json, sys
node = json.load(sys.stdin)["locks"]["nodes"]["rustsec-advisory-db"]["locked"]
print(datetime.datetime.fromtimestamp(node["lastModified"], datetime.timezone.utc).date())
')"
echo "Reload the dev shell, then run: just check-cargo-deny"
echo "Commit flake.nix and flake.lock on their own with this message:"
echo
echo "  rustsec-advisory-db: snapshot $rev ($date)"
